//! The second SSH channel that samples system information while the browser panel is open.
//! Runs as its own task: it never blocks the terminal and never ends the session.
//!
//! Every path must keep draining the channel (russh delivers all channels from one connection
//! loop, so an unread queue would stall the terminal) and must close what it opens.

use crate::sysinfo::{self, Previous, MARK};
use guac_protocol::Instruction;
use guac_session::SessionTx;
use russh::client::{self, Msg};
use russh::{Channel, ChannelMsg};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::{timeout, timeout_at, Instant};

/// Runs under `sh` (dash, BusyBox). It reaches the login shell first, which may be fish or csh,
/// so it stays on one line and uses no `!`, backslash or single quote. One request line on stdin
/// (`all`, or `core` to leave out `df`) yields one sample; EOF ends it. Nothing is written to
/// disk and no process list or command line is read.
///
/// `df` only ever sees local filesystems (`-l`, or for BusyBox the local types in
/// `/proc/mounts`) so an unreachable NFS server cannot hang it, and runs under `timeout` when
/// available.
const SCRIPT: &str = concat!(
    "export LC_ALL=C; ",
    r#"if [ "$(uname -s 2>/dev/null)" = Linux ] && [ -r /proc/stat ]; then :; "#,
    "else echo @@cracamole:unsupported; exit 0; fi; ",
    r#"m() { echo; echo "@@cracamole:$1"; }; "#,
    r#"T=; if timeout 3 true >/dev/null 2>&1; then T="timeout 3"; fi; "#,
    "while read -r want; do ",
    "m begin; ",
    "m hostname; uname -n; ",
    "m kernel; uname -r; ",
    "m arch; uname -m; ",
    "m os; cat /etc/os-release 2>/dev/null || cat /usr/lib/os-release 2>/dev/null; ",
    "m uptime; cat /proc/uptime; ",
    "m loadavg; cat /proc/loadavg; ",
    r#"m stat; grep "^cpu" /proc/stat; "#,
    "m meminfo; cat /proc/meminfo; ",
    "m net; cat /proc/net/dev; ",
    "m df; ",
    r#"if [ "$want" = all ]; then "#,
    "if $T df -kPl / >/dev/null 2>&1; then $T df -kPl 2>/dev/null; else set --; ",
    "while read -r dev dir type rest; do case $type in ",
    "ext2|ext3|ext4|xfs|btrfs|f2fs|vfat|exfat|ntfs|ntfs3|zfs|overlay|ubifs|jffs2) ",
    r#"set -- "$@" "$dir";; esac; done </proc/mounts; "#,
    r#"if [ $# -gt 0 ]; then $T df -kP "$@" 2>/dev/null; fi; "#,
    "fi; fi; ",
    "m end; ",
    "done",
);

fn command() -> String {
    format!("exec sh -c '{SCRIPT}'")
}

const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
const SAMPLE_TIMEOUT: Duration = Duration::from_secs(10);
/// Delay before the second sample, which makes CPU and network rates available quickly.
const SECOND_SAMPLE: Duration = Duration::from_secs(1);
const INTERVAL: Duration = Duration::from_secs(5);
/// Output limit for one sample, including anything the server sends while idle.
const MAX_OUTPUT: usize = 256 * 1024;

#[derive(Debug, Clone, Copy)]
enum Unavailable {
    Unsupported,
    Refused,
    Timeout,
    Failed,
}

impl Unavailable {
    fn as_str(self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::Refused => "refused",
            Self::Timeout => "timeout",
            Self::Failed => "failed",
        }
    }
}

/// Why sampling on one channel stopped.
enum End {
    Unavailable(Unavailable),
    /// `df` hung: the rest of the sample was delivered, continue on a new channel without it.
    SkipFilesystems,
}

impl From<Unavailable> for End {
    fn from(u: Unavailable) -> Self {
        Self::Unavailable(u)
    }
}

type Opening = Pin<Box<dyn Future<Output = Result<Channel<Msg>, russh::Error>> + Send>>;

/// State of one opening of the panel.
#[derive(Default)]
struct Run {
    previous: Option<(Previous, Instant)>,
    samples: u32,
    skip_df: bool,
}

struct Collector<H: client::Handler> {
    handle: Arc<client::Handle<H>>,
    tx: SessionTx,
    channel: Option<Channel<Msg>>,
    /// An open request that has not been answered. It is kept (never dropped) after a timeout or
    /// a closed panel: dropping it would leave a late approval open on the server.
    opening: Option<Opening>,
}

/// Close without waiting for the peer. The read half goes first so that pending messages cannot
/// block the connection loop we are asking to send the close.
pub(crate) async fn close(channel: Channel<Msg>) {
    let (read, write) = channel.split();
    drop(read);
    let _ = timeout(Duration::from_secs(2), async {
        let _ = write.eof().await;
        let _ = write.close().await;
    })
    .await;
}

impl<H: client::Handler + 'static> Collector<H> {
    /// Wait for the panel switch to change, closing any channel that is approved meanwhile.
    /// `false` when the client is gone.
    async fn idle(&mut self, switch: &mut watch::Receiver<bool>) -> bool {
        loop {
            let late = async {
                match &mut self.opening {
                    Some(f) => f.await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                changed = switch.changed() => return changed.is_ok(),
                result = late => {
                    self.opening = None;
                    if let Ok(channel) = result {
                        close(channel).await;
                    }
                }
            }
        }
    }

    async fn open(&mut self) -> Result<(), Unavailable> {
        let handle = &self.handle;
        let opening = self.opening.get_or_insert_with(|| {
            let handle = handle.clone();
            Box::pin(async move { handle.channel_open_session().await })
        });
        let result = timeout(OPEN_TIMEOUT, opening)
            .await
            .map_err(|_| Unavailable::Timeout)?;
        self.opening = None;
        let channel = result.map_err(|e| match e {
            russh::Error::ChannelOpenFailure(_) => Unavailable::Refused,
            _ => Unavailable::Failed,
        })?;
        let channel = self.channel.insert(channel);
        timeout(REPLY_TIMEOUT, async {
            channel
                .exec(true, command())
                .await
                .map_err(|_| Unavailable::Failed)?;
            loop {
                match channel.wait().await {
                    Some(ChannelMsg::Success) => return Ok(()),
                    Some(ChannelMsg::Failure) => return Err(Unavailable::Refused),
                    Some(ChannelMsg::Close) | None => return Err(Unavailable::Failed),
                    Some(_) => {}
                }
            }
        })
        .await
        .map_err(|_| Unavailable::Timeout)?
    }

    fn emit(&self, run: &mut Run, output: &[u8], requested: Instant) {
        let text = String::from_utf8_lossy(output);
        let previous = run
            .previous
            .as_ref()
            .map(|(p, at)| (p, requested.duration_since(*at)));
        let (sample, counters) = sysinfo::parse(&text, previous);
        run.previous = Some((counters, requested));
        run.samples = run.samples.saturating_add(1);
        // A congested output queue drops the sample rather than delaying anything.
        self.tx
            .try_send(Instruction::new("sysinfo", [sample.to_json()]));
    }

    /// Sample on a fresh channel until something ends it.
    async fn sample(&mut self, run: &mut Run) -> Result<std::convert::Infallible, End> {
        self.open().await?;
        let end = format!("\n{MARK}end\n").into_bytes();
        let unsupported = format!("{MARK}unsupported\n").into_bytes();
        let df = format!("\n{MARK}df\n").into_bytes();
        let mut exit = None;
        let mut output = Vec::new();
        loop {
            let requested = Instant::now();
            let deadline = requested + SAMPLE_TIMEOUT;
            let Some(channel) = self.channel.as_mut() else {
                return Err(Unavailable::Failed.into());
            };
            output.clear();
            // stderr is only counted: mixing it in would split stdout markers and numbers.
            let mut ignored = 0;
            let request: &[u8] = if run.skip_df { b"core\n" } else { b"all\n" };
            // A send error is not final: the reason (e.g. the unsupported marker) is queued.
            let _ = timeout_at(deadline, channel.data_bytes(request.to_vec())).await;
            let complete = loop {
                // A server that keeps sending must not postpone the deadline.
                if Instant::now() >= deadline {
                    break false;
                }
                let message = match timeout_at(deadline, channel.wait()).await {
                    Ok(message) => message,
                    Err(_) => break false,
                };
                match message {
                    Some(ChannelMsg::Data { data }) => {
                        if output.len() + ignored + data.len() > MAX_OUTPUT {
                            return Err(Unavailable::Failed.into());
                        }
                        output.extend_from_slice(&data);
                        if output.ends_with(&end) {
                            break true;
                        }
                        if output.ends_with(&unsupported) {
                            return Err(Unavailable::Unsupported.into());
                        }
                    }
                    Some(ChannelMsg::ExtendedData { data, .. }) => {
                        ignored += data.len();
                        if output.len() + ignored > MAX_OUTPUT {
                            return Err(Unavailable::Failed.into());
                        }
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => exit = Some(exit_status),
                    Some(ChannelMsg::Close) | None => {
                        // 127: the remote has no `sh`, so it is not a Linux system we can read.
                        return Err(match exit {
                            Some(127) => Unavailable::Unsupported,
                            _ => Unavailable::Failed,
                        }
                        .into());
                    }
                    Some(_) => {}
                }
            };
            if !complete {
                let at = output.windows(df.len()).position(|w| w == df);
                if let (false, Some(at)) = (run.skip_df, at) {
                    // Cut at the df marker: a partial listing must not look complete.
                    output.truncate(at);
                    self.emit(run, &output, requested);
                    return Err(End::SkipFilesystems);
                }
                return Err(Unavailable::Timeout.into());
            }
            self.emit(run, &output, requested);

            let delay = if run.samples == 1 {
                SECOND_SAMPLE
            } else {
                INTERVAL
            };
            let next = requested + delay;
            let mut unsolicited = 0;
            let Some(channel) = self.channel.as_mut() else {
                return Err(Unavailable::Failed.into());
            };
            while let Ok(message) = timeout_at(next, channel.wait()).await {
                match message {
                    Some(ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. }) => {
                        unsolicited += data.len();
                        if unsolicited > MAX_OUTPUT {
                            return Err(Unavailable::Failed.into());
                        }
                    }
                    Some(ChannelMsg::Close) | None => return Err(Unavailable::Failed.into()),
                    Some(_) => {}
                }
                if Instant::now() >= next {
                    break;
                }
            }
        }
    }

    /// One opening of the panel: returns only when sampling failed.
    async fn attempt(&mut self) -> Unavailable {
        let mut run = Run::default();
        loop {
            match self.sample(&mut run).await {
                Ok(never) => match never {},
                Err(End::Unavailable(reason)) => return reason,
                Err(End::SkipFilesystems) => {
                    run.skip_df = true;
                    if let Some(channel) = self.channel.take() {
                        close(channel).await;
                    }
                }
            }
        }
    }
}

/// Follow the panel switch for the life of the session. The owner aborts this task when the
/// session ends; dropping the connection closes whatever is still open.
pub(crate) async fn run<H: client::Handler + 'static>(
    handle: Arc<client::Handle<H>>,
    tx: SessionTx,
) {
    let mut switch = tx.sysinfo_switch();
    let mut collector = Collector {
        handle,
        tx,
        channel: None,
        opening: None,
    };
    loop {
        while !*switch.borrow_and_update() {
            if !collector.idle(&mut switch).await {
                return;
            }
        }
        let failure = tokio::select! {
            // Also completes when the client is gone.
            _ = switch.wait_for(|on| !*on) => None,
            reason = collector.attempt() => Some(reason),
        };
        if let Some(channel) = collector.channel.take() {
            close(channel).await;
        }
        if let Some(reason) = failure {
            tracing::debug!("system information unavailable: {}", reason.as_str());
            let json = format!(
                r#"{{"state":"unavailable","reason":"{}"}}"#,
                reason.as_str()
            );
            let _ = timeout(
                Duration::from_secs(5),
                collector.tx.send(Instruction::new("sysinfo", [json])),
            )
            .await;
            // No automatic retry: wait until the panel is closed or reopened.
            if !collector.idle(&mut switch).await {
                return;
            }
        } else if switch.has_changed().is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};

    #[test]
    fn script_survives_any_login_shell() {
        for forbidden in ['\'', '\\', '!', '\n'] {
            assert!(!SCRIPT.contains(forbidden), "{forbidden:?}");
        }
        assert!(command().starts_with("exec sh -c '"));
    }

    /// Run the real script with whatever POSIX shells exist here.
    fn run_shell(program: &str, script: &str, input: &str) -> Option<String> {
        let mut child = Command::new(program)
            .args(["-c", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        child.stdin.take()?.write_all(input.as_bytes()).ok()?;
        let out = child.wait_with_output().ok()?;
        assert!(out.status.success(), "{program}: {:?}", out.status);
        Some(String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"))
    }

    #[test]
    fn script_runs_in_local_shells() {
        let mut ran = false;
        for shell in ["sh", "dash"] {
            // Through the outer quoting, as the SSH server's login shell would run it.
            let Some(real) = run_shell(shell, &command(), "all\n") else {
                eprintln!("SKIP: {shell} not available");
                continue;
            };
            ran = true;
            // Pretend to be Linux so the sample body also runs on other hosts with /proc.
            let fake =
                format!("uname() {{ case $1 in -s) echo Linux;; *) echo fake;; esac; }}; {SCRIPT}");
            let out = run_shell(shell, &fake, "all\ncore\n").unwrap();
            if out.contains("@@cracamole:unsupported") {
                eprintln!("SKIP: {shell} has no /proc/stat");
                continue;
            }
            assert_eq!(out.matches("@@cracamole:begin\n").count(), 2);
            assert!(out.ends_with("\n@@cracamole:end\n"));
            let first = &out[..out.find("@@cracamole:end").unwrap()];
            let sample = sysinfo::parse(first, None).0;
            assert_eq!(sample.hostname.as_deref(), Some("fake"));
            // MSYS emulates only part of /proc (no MemAvailable), so assert what it has.
            assert!(sample.swap.is_some() && sample.cpu_count.is_some());
            assert!(sample.filesystems.is_some(), "df listing");
            let second = &out[out.find("@@cracamole:end").unwrap() + 1..];
            assert_eq!(sysinfo::parse(second, None).0.filesystems, None);
            assert!(
                real.contains("@@cracamole:begin") || real == "@@cracamole:unsupported\n",
                "{real}"
            );
        }
        if !ran {
            eprintln!("SKIP: no POSIX shell");
        }
    }
}
