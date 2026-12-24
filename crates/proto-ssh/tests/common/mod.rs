//! In-process SSH server (russh) used to exercise the client plugin.
#![allow(dead_code)]

pub mod sftp;

use russh::keys::{Algorithm, PrivateKey, PublicKey};
use russh::server::{self, Auth, Msg, Server as _, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId, MethodKind, MethodSet, Pty};
use std::borrow::Cow;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How the server treats the system information channel.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum Monitor {
    #[default]
    Linux,
    RefuseOpen,
    /// Approve the second channel only after this long.
    LateOpen(Duration),
    RefuseExec,
    Silent,
    Huge,
    NotLinux,
    /// Each reply arrives in two stdout packets, cut inside the end marker, with stderr between.
    SplitByStderr,
    /// `df` never returns: an `all` request stops after the `df` marker.
    DfHangs,
}

/// One reply of the remote script. `hung` stops it inside `df`, before the end marker.
fn sample(n: usize, with_df: bool, hung: bool) -> String {
    let m = "@@cracamole:";
    let busy = 100 + n * 100;
    let rx = 1000 + n * 5000;
    let mut s = format!(
        "\n{m}begin\n\n{m}hostname\nfixture\n\n{m}kernel\n6.1.0\n\n{m}arch\nx86_64\n\
         \n{m}os\nPRETTY_NAME=\"Test Linux\"\n\n{m}uptime\n42.0 1.0\n\n{m}loadavg\n0.1 0.2 0.3 1/2 3\n\
         \n{m}stat\ncpu {busy} 0 0 {busy} 0 0 0 0\ncpu0 {busy} 0 0 {busy} 0 0 0 0\n\
         \n{m}meminfo\nMemTotal: 1000 kB\nMemAvailable: 500 kB\nSwapTotal: 0 kB\nSwapFree: 0 kB\n\
         \n{m}net\n eth0: {rx} 0 0 0 0 0 0 0 {rx} 0 0 0 0 0 0 0\n\n{m}df\n"
    );
    if with_df && !hung {
        s.push_str(
            "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/a 10 5 5 50% /\n\n",
        );
    }
    if !hung {
        s.push_str(&format!("\n{m}end\n"));
    }
    s
}

#[derive(Default, Debug, Clone)]
pub struct Recorded {
    /// Session channels the client asked for.
    pub channels_requested: usize,
    /// Commands that started a system information channel.
    pub monitor_execs: Vec<String>,
    /// Request lines received on those channels.
    pub monitor_requests: Vec<String>,
    /// Extra channels the client has closed.
    pub channels_closed: usize,
    pub sftp_started: usize,
    pub auth_methods_tried: Vec<String>,
    pub auth_user: Option<String>,
    pub pty: Option<(String, u32, u32)>,
    pub modes: Vec<(Pty, u32)>,
    pub env: Vec<(String, String)>,
    pub window_changes: Vec<(u32, u32)>,
    pub exec: Option<String>,
    pub shell: bool,
    pub received: Vec<u8>,
    pub kbd_answers: Vec<String>,
}

#[derive(Clone)]
pub struct Behaviour {
    pub password: Option<(String, String)>,
    pub authorized_keys: Vec<PublicKey>,
    /// Keyboard-interactive: prompt text, echo flag, expected answer.
    pub kbd: Option<Vec<(String, bool, String)>>,
    pub refuse_pty: bool,
    /// Greeting written after the shell starts.
    pub greeting: String,
    pub raw_greeting: Vec<(bool, Vec<u8>)>,
    /// Which auth methods to advertise.
    pub methods: Vec<MethodKind>,
    pub allow_none: bool,
    pub monitor: Monitor,
    pub sftp: sftp::Subsystem,
}

impl Default for Behaviour {
    fn default() -> Self {
        Self {
            password: Some(("alice".into(), "secret".into())),
            authorized_keys: vec![],
            kbd: None,
            refuse_pty: false,
            greeting: "Welcome\r\n$ ".into(),
            raw_greeting: Vec::new(),
            methods: vec![
                MethodKind::Password,
                MethodKind::PublicKey,
                MethodKind::KeyboardInteractive,
            ],
            allow_none: false,
            monitor: Monitor::Linux,
            sftp: sftp::Subsystem::default(),
        }
    }
}

pub struct TestServer {
    pub addr: SocketAddr,
    pub rec: Arc<Mutex<Recorded>>,
    pub host_key: PrivateKey,
    _task: tokio::task::JoinHandle<()>,
}

struct Srv {
    beh: Behaviour,
    rec: Arc<Mutex<Recorded>>,
    kbd_step: usize,
    /// The first channel is the terminal; every later one is an extra.
    terminal: Option<ChannelId>,
    monitors: Vec<ChannelId>,
    /// Extra channels not yet claimed by a subsystem, and those that were.
    spare: std::collections::HashMap<ChannelId, Channel<Msg>>,
    subsystems: Vec<ChannelId>,
}

impl server::Server for Srv {
    type Handler = Self;
    fn new_client(&mut self, _: Option<SocketAddr>) -> Self {
        Self {
            beh: self.beh.clone(),
            rec: self.rec.clone(),
            kbd_step: self.kbd_step,
            terminal: self.terminal,
            monitors: self.monitors.clone(),
            spare: Default::default(),
            subsystems: self.subsystems.clone(),
        }
    }
}

impl server::Handler for Srv {
    type Error = russh::Error;

    async fn auth_none(&mut self, _user: &str) -> Result<Auth, Self::Error> {
        self.rec
            .lock()
            .unwrap()
            .auth_methods_tried
            .push("none".into());
        if self.beh.allow_none {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        let mut r = self.rec.lock().unwrap();
        r.auth_methods_tried.push("password".into());
        r.auth_user = Some(user.to_string());
        match &self.beh.password {
            Some((u, p)) if u == user && p == password => Ok(Auth::Accept),
            _ => Ok(Auth::reject()),
        }
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        let mut r = self.rec.lock().unwrap();
        r.auth_methods_tried.push("publickey".into());
        r.auth_user = Some(user.to_string());
        let offered: &PublicKey = key.public_key;
        if self
            .beh
            .authorized_keys
            .iter()
            .any(|k| k.key_data() == offered.key_data())
        {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn auth_keyboard_interactive<'a>(
        &'a mut self,
        user: &str,
        _submethods: &str,
        response: Option<server::Response<'a>>,
    ) -> Result<Auth, Self::Error> {
        let Some(prompts) = self.beh.kbd.clone() else {
            return Ok(Auth::reject());
        };
        if self.kbd_step == 0 {
            self.rec
                .lock()
                .unwrap()
                .auth_methods_tried
                .push("keyboard-interactive".into());
            self.rec.lock().unwrap().auth_user = Some(user.to_string());
        }
        match response {
            None => {
                self.kbd_step = 0;
                Ok(Auth::Partial {
                    name: Cow::Borrowed("test"),
                    instructions: Cow::Borrowed(""),
                    prompts: Cow::Owned(
                        prompts
                            .iter()
                            .map(|(p, e, _)| (Cow::Owned(p.clone()), *e))
                            .collect(),
                    ),
                })
            }
            Some(resp) => {
                let answers: Vec<String> = resp
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .collect();
                self.rec.lock().unwrap().kbd_answers = answers.clone();
                let ok = answers.len() == prompts.len()
                    && answers
                        .iter()
                        .zip(&prompts)
                        .all(|(a, (_, _, want))| a == want);
                Ok(if ok { Auth::Accept } else { Auth::reject() })
            }
        }
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.rec.lock().unwrap().channels_requested += 1;
        if self.terminal.is_none() {
            self.terminal = Some(channel.id());
        } else {
            if let Some(delay) = self.beh.sftp.open_delay() {
                tokio::spawn(async move {
                    let _channel = channel;
                    tokio::time::sleep(delay).await;
                    reply.accept().await;
                    std::future::pending::<()>().await;
                });
                return Ok(());
            }
            match self.beh.monitor {
                Monitor::RefuseOpen => {
                    reply
                        .reject(russh::ChannelOpenFailure::AdministrativelyProhibited)
                        .await;
                    return Ok(());
                }
                Monitor::LateOpen(delay) => {
                    // Off the connection loop, so the terminal keeps working meanwhile.
                    tokio::spawn(async move {
                        tokio::time::sleep(delay).await;
                        reply.accept().await;
                    });
                    return Ok(());
                }
                _ => {}
            }
            self.spare.insert(channel.id(), channel);
        }
        reply.accept().await;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let wanted = name == "sftp" && self.beh.sftp.accepts();
        // A refused channel stays open: closing it is the client's job.
        let stream = wanted
            .then(|| self.spare.remove(&channel))
            .flatten()
            .map(Channel::into_stream);
        match stream {
            Some(stream) => {
                self.rec.lock().unwrap().sftp_started += 1;
                self.subsystems.push(channel);
                session.channel_success(channel)?;
                self.beh.sftp.serve(stream);
            }
            _ => session.channel_failure(channel)?,
        }
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        term: &str,
        col_width: u32,
        row_height: u32,
        _pw: u32,
        _ph: u32,
        modes: &[(Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.beh.refuse_pty {
            session.channel_failure(channel)?;
            return Ok(());
        }
        let mut r = self.rec.lock().unwrap();
        r.pty = Some((term.to_string(), col_width, row_height));
        r.modes = modes.to_vec();
        session.channel_success(channel)?;
        Ok(())
    }

    async fn env_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        value: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.rec
            .lock()
            .unwrap()
            .env
            .push((name.to_string(), value.to_string()));
        session.channel_success(channel)?;
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.rec.lock().unwrap().shell = true;
        session.channel_success(channel)?;
        if self.beh.raw_greeting.is_empty() {
            session.data(channel, self.beh.greeting.clone().into_bytes())?;
        } else {
            for (extended, data) in &self.beh.raw_greeting {
                if *extended {
                    session.extended_data(channel, 1, data.clone())?;
                } else {
                    session.data(channel, data.clone())?;
                }
            }
        }
        Ok(())
    }

    async fn channel_close(
        &mut self,
        channel: ChannelId,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.terminal != Some(channel) {
            self.rec.lock().unwrap().channels_closed += 1;
        }
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let cmd = String::from_utf8_lossy(data).into_owned();
        if cmd.contains("@@cracamole:") {
            self.rec.lock().unwrap().monitor_execs.push(cmd);
            if self.beh.monitor == Monitor::RefuseExec {
                session.channel_failure(channel)?;
                return Ok(());
            }
            self.monitors.push(channel);
            session.channel_success(channel)?;
            if self.beh.monitor == Monitor::NotLinux {
                session.data(channel, b"@@cracamole:unsupported\n".to_vec())?;
                session.exit_status_request(channel, 0)?;
                session.eof(channel)?;
                session.close(channel)?;
            }
            return Ok(());
        }
        self.rec.lock().unwrap().exec = Some(cmd.clone());
        session.channel_success(channel)?;
        session.data(channel, format!("ran: {cmd}\r\n").into_bytes())?;
        session.exit_status_request(channel, 0)?;
        session.eof(channel)?;
        session.close(channel)?;
        Ok(())
    }

    async fn window_change_request(
        &mut self,
        _channel: ChannelId,
        col_width: u32,
        row_height: u32,
        _pw: u32,
        _ph: u32,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.rec
            .lock()
            .unwrap()
            .window_changes
            .push((col_width, row_height));
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.subsystems.contains(&channel) {
            return Ok(());
        }
        if self.monitors.contains(&channel) {
            let line = String::from_utf8_lossy(data).trim().to_string();
            let n = {
                let mut r = self.rec.lock().unwrap();
                r.monitor_requests.push(line.clone());
                r.monitor_requests.len()
            };
            match self.beh.monitor {
                Monitor::Silent | Monitor::NotLinux => {}
                Monitor::Huge => {
                    for _ in 0..10 {
                        session.data(channel, vec![b'x'; 32 * 1024])?;
                    }
                }
                Monitor::SplitByStderr => {
                    let reply = sample(n, line == "all", false).into_bytes();
                    let cut = reply.len() - 4;
                    session.data(channel, reply[..cut].to_vec())?;
                    session.extended_data(channel, 1, b"warning: noise\n".to_vec())?;
                    session.data(channel, reply[cut..].to_vec())?;
                }
                Monitor::DfHangs if line == "all" => {
                    session.data(channel, sample(n, true, true).into_bytes())?;
                }
                _ => {
                    session.data(channel, sample(n, line == "all", false).into_bytes())?;
                }
            }
            return Ok(());
        }
        let done = {
            let mut r = self.rec.lock().unwrap();
            r.received.extend_from_slice(data);
            r.received.ends_with(b"exit\r")
        };
        // echo like a tty
        session.data(channel, data.to_vec())?;
        if done {
            session.data(channel, b"logout\r\n".to_vec())?;
            session.exit_status_request(channel, 0)?;
            session.eof(channel)?;
            session.close(channel)?;
        }
        Ok(())
    }
}

pub fn host_key() -> PrivateKey {
    PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).expect("generate host key")
}

pub async fn start_server(beh: Behaviour) -> TestServer {
    let host_key = host_key();
    let methods = MethodSet::from(&beh.methods[..]);
    let config = server::Config {
        keys: vec![host_key.clone()],
        methods,
        auth_rejection_time: Duration::from_millis(5),
        auth_rejection_time_initial: Some(Duration::from_millis(0)),
        inactivity_timeout: Some(Duration::from_secs(60)),
        ..Default::default()
    };
    let rec = Arc::new(Mutex::new(Recorded::default()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut srv = Srv {
        beh,
        rec: rec.clone(),
        kbd_step: 0,
        terminal: None,
        monitors: vec![],
        spare: Default::default(),
        subsystems: vec![],
    };
    let cfg = Arc::new(config);
    let task = tokio::spawn(async move {
        let _ = srv.run_on_socket(cfg, &listener).await;
    });
    TestServer {
        addr,
        rec,
        host_key,
        _task: task,
    }
}

/// Generate an OpenSSH key pair with the real `ssh-keygen`; `None` if the tool is unavailable.
pub fn keygen(kind: &str, bits: Option<&str>, passphrase: &str) -> Option<(String, PublicKey)> {
    let dir = std::env::temp_dir().join(format!(
        "cracamole-keygen-{}-{}-{}",
        std::process::id(),
        kind,
        rand_suffix()
    ));
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join("id");
    let mut cmd = std::process::Command::new("ssh-keygen");
    cmd.args(["-q", "-t", kind, "-N", passphrase, "-f"])
        .arg(&path);
    if let Some(b) = bits {
        cmd.args(["-b", b]);
    }
    let ok = cmd.status().ok()?.success();
    if !ok {
        return None;
    }
    let private = std::fs::read_to_string(&path).ok()?;
    let public = std::fs::read_to_string(path.with_extension("pub")).ok()?;
    let _ = std::fs::remove_dir_all(&dir);
    let pk = PublicKey::from_openssh(public.trim()).ok()?;
    Some((private, pk))
}

fn rand_suffix() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .subsec_nanos() as u64
        ^ (std::thread::current().id().as_u64_hack())
}

trait ThreadIdHack {
    fn as_u64_hack(&self) -> u64;
}
impl ThreadIdHack for std::thread::ThreadId {
    fn as_u64_hack(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.hash(&mut h);
        h.finish()
    }
}
