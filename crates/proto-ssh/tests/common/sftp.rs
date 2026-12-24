//! An in-memory SFTP v3 server working on raw bytes, so that it can offer what a typed server
//! library cannot: non-UTF-8 names, early end of file, missing extensions and failing renames.
//! Also a bridge to a real OpenSSH `sftp-server` process.

use russh::server::Msg;
use russh::ChannelStream;
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// What the SSH server does with the `sftp` subsystem.
#[derive(Clone, Default)]
pub enum Subsystem {
    #[default]
    Refused,
    Fake(Fs),
    /// Accepted, then silent.
    Silent,
    /// The channel itself is approved only after this long.
    LateOpen(Duration),
    Process {
        program: PathBuf,
        dir: PathBuf,
    },
}

impl Subsystem {
    pub fn open_delay(&self) -> Option<Duration> {
        match self {
            Self::LateOpen(d) => Some(*d),
            _ => None,
        }
    }

    pub fn accepts(&self) -> bool {
        match self {
            Self::Refused => false,
            Self::Fake(fs) => !fs.lock().refuse,
            _ => true,
        }
    }

    pub fn serve(&self, mut stream: ChannelStream<Msg>) {
        match self.clone() {
            Self::Fake(fs) => {
                tokio::spawn(fs.serve(stream));
            }
            Self::Silent => {
                tokio::spawn(async move {
                    let mut buf = [0; 1024];
                    while stream.read(&mut buf).await.is_ok_and(|n| n > 0) {}
                });
            }
            Self::Process { program, dir } => {
                tokio::spawn(async move {
                    let mut child = tokio::process::Command::new(program)
                        .current_dir(dir)
                        .stdin(std::process::Stdio::piped())
                        .stdout(std::process::Stdio::piped())
                        .kill_on_drop(true)
                        .spawn()
                        .expect("start sftp-server");
                    let mut pipe =
                        tokio::io::join(child.stdout.take().unwrap(), child.stdin.take().unwrap());
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut pipe).await;
                });
            }
            Self::Refused | Self::LateOpen(_) => {}
        }
    }
}

#[derive(Clone)]
pub enum Node {
    Dir,
    File(Vec<u8>),
    /// Generated content, so that a large file costs no memory.
    Synthetic(u64),
    /// Uploaded data that was only counted and hashed.
    Sunk(u64, Sha1),
    Link(Vec<u8>),
    Fifo,
}

#[derive(Clone)]
pub struct Entry {
    pub node: Node,
    pub mode: u32,
    pub mtime: u32,
}

/// Byte `i` of a synthetic file.
pub fn synthetic(i: u64) -> u8 {
    (i.wrapping_mul(2_654_435_761) >> 13) as u8 ^ i as u8
}

#[derive(Default)]
pub struct State {
    pub nodes: BTreeMap<Vec<u8>, Entry>,
    /// Refuse the subsystem request.
    pub refuse: bool,
    pub no_posix_rename: bool,
    /// Rename requests (counted from 1) that fail.
    pub failing_renames: HashSet<usize>,
    pub renames: usize,
    /// Reads at or beyond this offset report the end of the file.
    pub eof_at: Option<u64>,
    /// Reads at or beyond this offset fail.
    pub error_at: Option<u64>,
    pub read_delay: Duration,
    pub write_delay: Duration,
    /// Keep only size and hash of written data.
    pub sink: bool,
    pub open_handles: usize,
    handles: HashMap<u32, Handle>,
    next_handle: u32,
}

enum Handle {
    File(Vec<u8>),
    Dir(Vec<(Vec<u8>, Entry)>),
}

const NO_FILE: u32 = 2;
const FAILURE: u32 = 4;
const UNSUPPORTED: u32 = 8;
const EOF: u32 = 1;
pub const HOME: &str = "/home/alice";

#[derive(Clone)]
pub struct Fs(Arc<Mutex<State>>);

impl Default for Fs {
    fn default() -> Self {
        let mut state = State::default();
        for dir in ["/", "/home", HOME] {
            state.nodes.insert(dir.into(), entry(Node::Dir, 0o755));
        }
        Self(Arc::new(Mutex::new(state)))
    }
}

fn entry(node: Node, mode: u32) -> Entry {
    Entry {
        node,
        mode,
        mtime: 1_700_000_000,
    }
}

fn parent(path: &[u8]) -> &[u8] {
    match path.iter().rposition(|&b| b == b'/') {
        Some(0) | None => b"/",
        Some(i) => &path[..i],
    }
}

fn child(dir: &[u8], name: &[u8]) -> Vec<u8> {
    let mut p = dir.to_vec();
    if !p.ends_with(b"/") {
        p.push(b'/');
    }
    p.extend_from_slice(name);
    p
}

impl State {
    /// Canonical path, following links everywhere (and at the end when `last`).
    fn resolve(&self, path: &[u8], last: bool) -> Option<Vec<u8>> {
        let mut done = if path.starts_with(b"/") {
            b"/".to_vec()
        } else {
            HOME.into()
        };
        let mut todo: Vec<Vec<u8>> = path
            .split(|&b| b == b'/')
            .rev()
            .map(<[u8]>::to_vec)
            .collect();
        let mut hops = 0;
        while let Some(part) = todo.pop() {
            match part.as_slice() {
                b"" | b"." => continue,
                b".." => {
                    done = parent(&done).to_vec();
                    continue;
                }
                _ => {}
            }
            let next = child(&done, &part);
            match self.nodes.get(&next).map(|e| &e.node) {
                Some(Node::Link(target)) if last || !todo.is_empty() => {
                    hops += 1;
                    if hops > 16 {
                        return None;
                    }
                    if target.starts_with(b"/") {
                        done = b"/".to_vec();
                    }
                    todo.extend(target.split(|&b| b == b'/').rev().map(<[u8]>::to_vec));
                }
                _ => done = next,
            }
        }
        Some(done)
    }

    fn get(&self, path: &[u8], follow: bool) -> Option<&Entry> {
        self.nodes.get(&self.resolve(path, follow)?)
    }

    fn open_handle(&mut self, handle: Handle) -> u32 {
        self.next_handle += 1;
        self.open_handles += 1;
        self.handles.insert(self.next_handle, handle);
        self.next_handle
    }
}

fn size(node: &Node) -> u64 {
    match node {
        Node::File(d) => d.len() as u64,
        Node::Synthetic(n) | Node::Sunk(n, _) => *n,
        _ => 0,
    }
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn put_str(out: &mut Vec<u8>, s: &[u8]) {
    put_u32(out, s.len() as u32);
    out.extend_from_slice(s);
}

fn put_attrs(out: &mut Vec<u8>, e: &Entry) {
    let kind = match e.node {
        Node::Dir => 0o040000,
        Node::Link(_) => 0o120000,
        Node::Fifo => 0o010000,
        _ => 0o100000,
    };
    put_u32(out, 0x1 | 0x4 | 0x8);
    out.extend_from_slice(&size(&e.node).to_be_bytes());
    put_u32(out, kind | e.mode);
    put_u32(out, e.mtime);
    put_u32(out, e.mtime);
}

struct Packet<'a>(&'a [u8]);

impl<'a> Packet<'a> {
    fn take(&mut self, n: usize) -> &'a [u8] {
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        a
    }
    fn u32(&mut self) -> u32 {
        u32::from_be_bytes(self.take(4).try_into().unwrap())
    }
    fn u64(&mut self) -> u64 {
        u64::from_be_bytes(self.take(8).try_into().unwrap())
    }
    fn str(&mut self) -> &'a [u8] {
        let n = self.u32() as usize;
        self.take(n)
    }
    fn permissions(&mut self) -> Option<u32> {
        let flags = self.u32();
        if flags & 1 != 0 {
            self.u64();
        }
        if flags & 2 != 0 {
            self.u64();
        }
        (flags & 4 != 0).then(|| self.u32())
    }
}

enum Reply {
    Status(u32),
    Handle(u32),
    Data(Vec<u8>),
    Names(Vec<(Vec<u8>, Entry)>),
    Attrs(Entry),
}

impl Fs {
    pub fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    pub fn add(&self, path: impl AsRef<[u8]>, node: Node, mode: u32) {
        self.lock()
            .nodes
            .insert(path.as_ref().to_vec(), entry(node, mode));
    }

    pub fn file(&self, path: &str, data: &[u8]) {
        self.add(path, Node::File(data.to_vec()), 0o644);
    }

    pub fn data(&self, path: &str) -> Option<Vec<u8>> {
        match &self.lock().nodes.get(path.as_bytes())?.node {
            Node::File(d) => Some(d.clone()),
            _ => None,
        }
    }

    pub fn mode(&self, path: &str) -> u32 {
        self.lock().nodes[path.as_bytes()].mode
    }

    /// Temporary and backup files left behind.
    pub fn leftovers(&self) -> Vec<String> {
        self.lock()
            .nodes
            .keys()
            .map(|k| String::from_utf8_lossy(k).into_owned())
            .filter(|k| k.contains("/.cracamole-"))
            .collect()
    }

    async fn serve(self, mut stream: ChannelStream<Msg>) {
        loop {
            let Ok(len) = stream.read_u32().await else {
                return;
            };
            let mut body = vec![0; len as usize];
            if stream.read_exact(&mut body).await.is_err() {
                return;
            }
            let mut p = Packet(&body);
            let kind = p.take(1)[0];
            let mut out = Vec::new();
            if kind == 1 {
                out.push(2);
                put_u32(&mut out, 3);
                if !self.lock().no_posix_rename {
                    put_str(&mut out, b"posix-rename@openssh.com");
                    put_str(&mut out, b"1");
                }
            } else {
                let id = p.u32();
                let delay = {
                    let s = self.lock();
                    match kind {
                        5 => s.read_delay,
                        6 => s.write_delay,
                        _ => Duration::ZERO,
                    }
                };
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                encode(&mut out, id, self.handle(kind, p));
            }
            let mut framed = Vec::with_capacity(out.len() + 4);
            put_str(&mut framed, &out);
            if stream.write_all(&framed).await.is_err() {
                return;
            }
        }
    }

    fn handle(&self, kind: u8, mut p: Packet) -> Reply {
        let mut s = self.lock();
        let handle_id = |p: &mut Packet| u32::from_be_bytes(p.str().try_into().unwrap());
        match kind {
            // open
            3 => {
                let path = p.str().to_vec();
                let flags = p.u32();
                let mode = p.permissions();
                let Some(real) = s.resolve(&path, true) else {
                    return Reply::Status(NO_FILE);
                };
                if flags & 8 != 0 {
                    if flags & 32 != 0 && s.nodes.contains_key(&real) {
                        return Reply::Status(FAILURE);
                    }
                    if !matches!(s.nodes.get(parent(&real)).map(|e| &e.node), Some(Node::Dir)) {
                        return Reply::Status(NO_FILE);
                    }
                    let node = if s.sink {
                        Node::Sunk(0, Sha1::new())
                    } else {
                        Node::File(Vec::new())
                    };
                    s.nodes
                        .insert(real.clone(), entry(node, mode.unwrap_or(0o644)));
                } else if !s.nodes.contains_key(&real) {
                    return Reply::Status(NO_FILE);
                }
                Reply::Handle(s.open_handle(Handle::File(real)))
            }
            // close
            4 => {
                let id = handle_id(&mut p);
                match s.handles.remove(&id) {
                    Some(_) => {
                        s.open_handles -= 1;
                        Reply::Status(0)
                    }
                    None => Reply::Status(FAILURE),
                }
            }
            // read
            5 => {
                let id = handle_id(&mut p);
                let (offset, len) = (p.u64(), p.u32() as u64);
                let Some(Handle::File(path)) = s.handles.get(&id) else {
                    return Reply::Status(FAILURE);
                };
                if s.error_at.is_some_and(|at| offset >= at) {
                    return Reply::Status(FAILURE);
                }
                if s.eof_at.is_some_and(|at| offset >= at) {
                    return Reply::Status(EOF);
                }
                let Some(e) = s.nodes.get(path) else {
                    return Reply::Status(FAILURE);
                };
                let total = size(&e.node);
                if offset >= total {
                    return Reply::Status(EOF);
                }
                let end = total.min(offset + len);
                Reply::Data(match &e.node {
                    Node::File(d) => d[offset as usize..end as usize].to_vec(),
                    _ => (offset..end).map(synthetic).collect(),
                })
            }
            // write
            6 => {
                let id = handle_id(&mut p);
                let offset = p.u64();
                let data = p.str();
                let Some(Handle::File(path)) = s.handles.get(&id) else {
                    return Reply::Status(FAILURE);
                };
                let path = path.clone();
                match s.nodes.get_mut(&path).map(|e| &mut e.node) {
                    Some(Node::File(d)) => {
                        let end = offset as usize + data.len();
                        if d.len() < end {
                            d.resize(end, 0);
                        }
                        d[offset as usize..end].copy_from_slice(data);
                        Reply::Status(0)
                    }
                    Some(Node::Sunk(n, hash)) if offset == *n => {
                        hash.update(data);
                        *n += data.len() as u64;
                        Reply::Status(0)
                    }
                    _ => Reply::Status(FAILURE),
                }
            }
            // lstat, stat
            7 | 17 => match s.get(p.str(), kind == 17) {
                Some(e) => Reply::Attrs(e.clone()),
                None => Reply::Status(NO_FILE),
            },
            // fstat
            8 => {
                let id = handle_id(&mut p);
                match s.handles.get(&id) {
                    Some(Handle::File(path)) => Reply::Attrs(s.nodes[path].clone()),
                    _ => Reply::Status(FAILURE),
                }
            }
            // fsetstat
            10 => {
                let id = handle_id(&mut p);
                let mode = p.permissions();
                let Some(Handle::File(path)) = s.handles.get(&id) else {
                    return Reply::Status(FAILURE);
                };
                let path = path.clone();
                if let (Some(mode), Some(e)) = (mode, s.nodes.get_mut(&path)) {
                    e.mode = mode & 0o7777;
                }
                Reply::Status(0)
            }
            // opendir
            11 => {
                let Some(dir) = s.resolve(p.str(), true) else {
                    return Reply::Status(NO_FILE);
                };
                if !matches!(s.nodes.get(&dir).map(|e| &e.node), Some(Node::Dir)) {
                    return Reply::Status(NO_FILE);
                }
                let dots = [".", ".."]
                    .map(|n| (n.as_bytes().to_vec(), entry(Node::Dir, 0o755)))
                    .into_iter();
                let entries = dots
                    .chain(
                        s.nodes
                            .iter()
                            .filter(|(k, _)| **k != dir && parent(k) == dir.as_slice())
                            .map(|(k, e)| {
                                let at = k.iter().rposition(|&b| b == b'/').unwrap();
                                (k[at + 1..].to_vec(), e.clone())
                            }),
                    )
                    .collect();
                Reply::Handle(s.open_handle(Handle::Dir(entries)))
            }
            // readdir
            12 => {
                let id = handle_id(&mut p);
                match s.handles.get_mut(&id) {
                    Some(Handle::Dir(rest)) if rest.is_empty() => Reply::Status(EOF),
                    Some(Handle::Dir(rest)) => {
                        Reply::Names(rest.drain(..rest.len().min(100)).collect())
                    }
                    _ => Reply::Status(FAILURE),
                }
            }
            // remove
            13 => match s.nodes.remove(p.str()) {
                Some(_) => Reply::Status(0),
                None => Reply::Status(NO_FILE),
            },
            // realpath
            16 => match s.resolve(p.str(), true) {
                Some(real) => Reply::Names(vec![(real, entry(Node::Dir, 0o755))]),
                None => Reply::Status(NO_FILE),
            },
            // rename, refusing an existing destination like OpenSSH
            18 => {
                let (from, to) = (p.str().to_vec(), p.str().to_vec());
                Reply::Status(rename(&mut s, &from, to, false))
            }
            // extended
            200 => {
                if p.str() != b"posix-rename@openssh.com" || s.no_posix_rename {
                    return Reply::Status(UNSUPPORTED);
                }
                let (from, to) = (p.str().to_vec(), p.str().to_vec());
                Reply::Status(rename(&mut s, &from, to, true))
            }
            _ => Reply::Status(UNSUPPORTED),
        }
    }
}

fn rename(s: &mut State, from: &[u8], to: Vec<u8>, replace: bool) -> u32 {
    s.renames += 1;
    if s.failing_renames.contains(&s.renames) || (!replace && s.nodes.contains_key(&to)) {
        return FAILURE;
    }
    match s.nodes.remove(from) {
        Some(e) => {
            s.nodes.insert(to, e);
            0
        }
        None => NO_FILE,
    }
}

fn encode(out: &mut Vec<u8>, id: u32, reply: Reply) {
    let kind = match reply {
        Reply::Status(_) => 101,
        Reply::Handle(_) => 102,
        Reply::Data(_) => 103,
        Reply::Names(_) => 104,
        Reply::Attrs(_) => 105,
    };
    out.push(kind);
    put_u32(out, id);
    match reply {
        Reply::Status(code) => {
            put_u32(out, code);
            put_str(out, b"server text with /secret/path");
            put_str(out, b"en");
        }
        Reply::Handle(h) => put_str(out, &h.to_be_bytes()),
        Reply::Data(d) => put_str(out, &d),
        Reply::Names(names) => {
            put_u32(out, names.len() as u32);
            for (name, e) in names {
                put_str(out, &name);
                put_str(out, b"");
                put_attrs(out, &e);
            }
        }
        Reply::Attrs(e) => put_attrs(out, &e),
    }
}
