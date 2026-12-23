//! System information: the second channel, its switches and its failures.

mod common;

use common::{start_server, Behaviour, Monitor, TestServer};
use guac_protocol::Instruction;
use guac_session::*;
use guac_testkit::SimClient;
use proto_ssh::SshPlugin;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::duplex;

struct Rig {
    client: SimClient,
    server: tokio::task::JoinHandle<Result<(), SessionError>>,
    /// Every `sysinfo` argument received so far.
    seen: Vec<Value>,
    frames: usize,
}

async fn connect(srv: &TestServer, enable: &str, capable: bool) -> Rig {
    let port = srv.addr.port().to_string();
    let key = srv.host_key.public_key().to_openssh().unwrap();
    let values = [
        ("hostname", "127.0.0.1"),
        ("port", port.as_str()),
        ("host-key", key.as_str()),
        ("username", "alice"),
        ("password", "secret"),
        ("enable-system-info", enable),
    ];
    let plugin: Arc<dyn ProtocolPlugin> = Arc::new(SshPlugin);
    let (c, s) = duplex(1 << 20);
    let server = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(s);
        let mut reader = InstructionReader::new(r);
        reader.read().await?;
        let hs = handshake(
            &mut reader,
            &mut w,
            plugin.arg_names(),
            "$t",
            HANDSHAKE_TIMEOUT,
        )
        .await?;
        let cfg = SessionConfig {
            shutdown_grace: Duration::from_secs(5),
            ..Default::default()
        };
        run_session(reader, w, hs, plugin, cfg, None).await
    });
    let mut client = SimClient::new(c);
    client.sysinfo = capable;
    client.handshake("ssh", &values, 800, 480).await;
    let mut rig = Rig {
        client,
        server,
        seen: vec![],
        frames: 0,
    };
    let rec = srv.rec.clone();
    rig.until("shell", move |_| rec.lock().unwrap().shell).await;
    rig
}

impl Rig {
    async fn pump(&mut self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            let Some(i) = self.client.recv_within(left).await else {
                return;
            };
            match i.opcode.as_str() {
                "sync" => {
                    self.frames += 1;
                    self.client
                        .send(Instruction::new("sync", [i.args[0].clone()]))
                        .await
                        .unwrap();
                }
                "sysinfo" => {
                    assert_eq!(i.args.len(), 1);
                    self.seen.push(serde_json::from_str(&i.args[0]).unwrap());
                }
                "error" => panic!("session failed: {:?}", i.args),
                _ => {}
            }
        }
    }

    async fn until<F: Fn(&Rig) -> bool>(&mut self, what: &str, f: F) {
        for _ in 0..400 {
            if f(self) {
                return;
            }
            self.pump(50).await;
        }
        panic!("timed out waiting for: {what}");
    }

    async fn panel(&mut self, open: &str) {
        self.client
            .send(Instruction::new("sysinfo", [open]))
            .await
            .unwrap();
    }

    /// The terminal still carries input to the server and echoes it back.
    async fn terminal_works(&mut self, srv: &TestServer) {
        let before = srv.rec.lock().unwrap().received.len();
        let frames = self.frames;
        for p in ["1", "0"] {
            self.client
                .send(Instruction::new("key", ["120", p]))
                .await
                .unwrap();
        }
        let rec = srv.rec.clone();
        self.until("keystroke echoed", move |r| {
            rec.lock().unwrap().received.len() > before && r.frames > frames
        })
        .await;
    }

    async fn unavailable(&mut self, reason: &str) {
        self.until(reason, |r| !r.seen.is_empty()).await;
        assert_eq!(
            self.seen,
            [json!({"state": "unavailable", "reason": reason})]
        );
    }

    async fn finish(mut self) {
        self.client
            .send(Instruction::new("disconnect", Vec::<String>::new()))
            .await
            .unwrap();
        let started = Instant::now();
        while self
            .client
            .recv_within(Duration::from_secs(5))
            .await
            .is_some_and(|i| i.opcode != "disconnect")
        {}
        assert!(self.server.await.unwrap().is_ok());
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "monitoring delayed the end of the session"
        );
    }
}

fn server(monitor: Monitor) -> Behaviour {
    Behaviour {
        monitor,
        ..Default::default()
    }
}

#[tokio::test]
async fn sysinfo_stays_on_one_channel_unless_enabled_capable_and_open() {
    // (parameter, capability, panel opened)
    for (enable, capable, open) in [
        ("", true, true),
        ("false", true, true),
        ("TRUE", true, true),
        ("true", false, true),
        ("true", true, false),
    ] {
        let srv = start_server(Behaviour::default()).await;
        let mut rig = connect(&srv, enable, capable).await;
        if open {
            rig.panel("1").await;
        }
        rig.pump(700).await;
        rig.terminal_works(&srv).await;
        assert!(rig.seen.is_empty(), "{enable} {capable} {open}");
        assert_eq!(
            srv.rec.lock().unwrap().channels_requested,
            1,
            "{enable} {capable} {open}"
        );
        rig.finish().await;
    }
}

#[tokio::test]
async fn sysinfo_samples_while_open_and_closes_when_stopped() {
    let srv = start_server(Behaviour::default()).await;
    let mut rig = connect(&srv, "true", true).await;
    let started = Instant::now();
    rig.panel("1").await;
    rig.until("two samples", |r| r.seen.len() >= 2).await;
    assert!(started.elapsed() < Duration::from_secs(4));
    let (first, second) = (rig.seen[0].clone(), rig.seen[1].clone());
    assert_eq!(first["state"], "ok");
    assert_eq!(first["hostname"], "fixture");
    assert_eq!(first["os"], "Test Linux");
    assert_eq!(first["cpuPercent"], Value::Null);
    assert_eq!(first["network"], Value::Null);
    assert_eq!(first["filesystems"][0]["mount"], "/");
    assert_eq!(second["cpuPercent"], json!(50.0));
    assert!(second["network"][0]["rxBytesPerSecond"].as_f64().unwrap() > 0.0);
    rig.terminal_works(&srv).await;

    rig.panel("0").await;
    let rec = srv.rec.clone();
    rig.until("channel closed", move |_| {
        rec.lock().unwrap().channels_closed == 1
    })
    .await;
    let count = rig.seen.len();
    let requests = srv.rec.lock().unwrap().monitor_requests.len();
    rig.pump(1500).await;
    assert_eq!(rig.seen.len(), count);
    assert_eq!(srv.rec.lock().unwrap().monitor_requests.len(), requests);

    // Reopening starts over: a new channel and no rates on its first sample.
    rig.panel("1").await;
    rig.until("sample after reopening", |r| r.seen.len() > count)
        .await;
    assert_eq!(rig.seen[count]["cpuPercent"], Value::Null);
    {
        let rec = srv.rec.lock().unwrap();
        assert_eq!((rec.channels_requested, rec.monitor_execs.len()), (3, 2));
        assert!(rec.monitor_execs[0].starts_with("exec sh -c '"));
    }
    // Ending the session with the panel open must not wait for the collector.
    rig.finish().await;
}

#[tokio::test]
async fn sysinfo_failures_are_reported_once_and_leave_the_terminal_alone() {
    for (monitor, reason) in [
        (Monitor::RefuseOpen, "refused"),
        (Monitor::RefuseExec, "refused"),
        (Monitor::Huge, "failed"),
        (Monitor::NotLinux, "unsupported"),
    ] {
        let srv = start_server(server(monitor)).await;
        let mut rig = connect(&srv, "true", true).await;
        rig.panel("1").await;
        rig.unavailable(reason).await;
        rig.terminal_works(&srv).await;
        rig.pump(1200).await;
        assert_eq!(rig.seen.len(), 1, "no automatic retry ({reason})");
        assert_eq!(srv.rec.lock().unwrap().channels_requested, 2);
        // A channel the server closed itself is not reported back to its handler.
        if matches!(monitor, Monitor::RefuseExec | Monitor::Huge) {
            let rec = srv.rec.clone();
            rig.until(&format!("failed channel closed ({reason})"), move |_| {
                rec.lock().unwrap().channels_closed == 1
            })
            .await;
        }
        // Closing and reopening the panel is the retry.
        rig.panel("0").await;
        rig.panel("1").await;
        rig.until("retry", |r| r.seen.len() == 2).await;
        assert_eq!(rig.seen[1]["reason"], reason);
        rig.finish().await;
    }
}

#[tokio::test]
async fn sysinfo_silent_server_times_out() {
    let srv = start_server(server(Monitor::Silent)).await;
    let mut rig = connect(&srv, "true", true).await;
    rig.panel("1").await;
    rig.pump(500).await;
    rig.terminal_works(&srv).await;
    rig.unavailable("timeout").await;
    let rec = srv.rec.clone();
    rig.until("channel closed", move |_| {
        rec.lock().unwrap().channels_closed == 1
    })
    .await;
    rig.terminal_works(&srv).await;
    rig.finish().await;
}

#[tokio::test]
async fn sysinfo_channel_approved_after_the_timeout_is_closed() {
    let srv = start_server(server(Monitor::LateOpen(Duration::from_secs(12)))).await;
    let mut rig = connect(&srv, "true", true).await;
    rig.panel("1").await;
    rig.unavailable("timeout").await;
    rig.terminal_works(&srv).await;
    let rec = srv.rec.clone();
    rig.until("late channel closed", move |_| {
        rec.lock().unwrap().channels_closed == 1
    })
    .await;
    assert!(srv.rec.lock().unwrap().monitor_execs.is_empty());
    rig.finish().await;
}

#[tokio::test]
async fn sysinfo_session_ends_promptly_while_a_channel_open_is_pending() {
    let srv = start_server(server(Monitor::LateOpen(Duration::from_secs(60)))).await;
    let mut rig = connect(&srv, "true", true).await;
    rig.panel("1").await;
    rig.pump(300).await;
    // Closing and reopening reuses the pending request instead of piling up new ones.
    rig.panel("0").await;
    rig.pump(100).await;
    rig.panel("1").await;
    rig.pump(300).await;
    assert_eq!(srv.rec.lock().unwrap().channels_requested, 2);
    rig.finish().await;
}

#[tokio::test]
async fn sysinfo_stderr_between_stdout_packets_does_not_cut_the_sample() {
    let srv = start_server(server(Monitor::SplitByStderr)).await;
    let mut rig = connect(&srv, "true", true).await;
    rig.panel("1").await;
    rig.until("two samples", |r| r.seen.len() >= 2).await;
    for v in &rig.seen {
        assert_eq!(v["state"], "ok");
        assert_eq!(v["filesystems"][0]["mount"], "/");
    }
    assert_eq!(rig.seen[1]["cpuPercent"], json!(50.0));
    rig.finish().await;
}

#[tokio::test]
async fn sysinfo_hung_df_still_delivers_everything_else() {
    let srv = start_server(server(Monitor::DfHangs)).await;
    let mut rig = connect(&srv, "true", true).await;
    rig.panel("1").await;
    rig.until("samples after giving up on df", |r| r.seen.len() >= 2)
        .await;
    for v in &rig.seen {
        assert_eq!(v["state"], "ok");
        assert_eq!(v["filesystems"], Value::Null);
        assert_eq!(v["memory"]["totalBytes"], 1_024_000);
    }
    assert!(!rig.seen[1]["cpuPercent"].is_null());
    {
        let rec = srv.rec.lock().unwrap();
        assert_eq!(rec.monitor_requests[..2], ["all", "core"]);
        assert_eq!(rec.channels_closed, 1);
    }
    rig.terminal_works(&srv).await;
    rig.finish().await;
}
