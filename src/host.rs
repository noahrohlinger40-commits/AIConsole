// 41. The background session host
//
// With app.sessionHost on in aiconsole.json, a pane's terminal is not started by the window
// but by `aiconsole host`, a hidden background copy of this program. The host owns the
// terminal, keeps the last few megabytes of what it printed, and lets the window attach to
// it over 127.0.0.1. Closing the window only lets go: the program keeps running, and the
// next start attaches to the same one again (the same process id) and gets the kept output
// replayed first, so the scrollback is still there.
//
// What it costs: one extra process while any session lives, and nothing at all while the
// setting is off (the default). The host stops by itself 20 seconds after its last session
// ended and its last window went away.
//
// The host reads its port and token from nothing: it writes them to %APPDATA%\AIConsole\
// host.json (private to the user, like the port files) and checks the token on every request.
// Anyone who can read that file could already run programs as the user.
//
// The same protocol runs over a pipe with `aiconsole relay` (see 42), which is how a host on
// another machine is reached.
//
// 41.1 Frames and requests, 41.2 The host, 41.3 The window's side, 41.4 Commands, 41.5 Tests.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_channel::Receiver;
use portable_pty::{ChildKiller, MasterPty, PtySize, native_pty_system};
use serde_json::{Value, json};

use crate::{COLS, Hidden, ROWS, Ring, config};

/// How much output a session keeps for the next window to see.
const RING_CAP: usize = 4 << 20;

/// How long the host stays up with nothing to do.
const IDLE: Duration = Duration::from_secs(20);

/// After a program ends, the reader gets this long without output (and at most `EXIT_GRACE`)
/// to take what is left before windows hear that it ended.
const EXIT_QUIET: Duration = Duration::from_millis(100);
const EXIT_GRACE: Duration = Duration::from_secs(2);

/// An ended session nobody came back for is dropped after this long.
const DEAD_KEPT: Duration = Duration::from_secs(600);

// 41.1 Frames and requests

/// The kinds of frame after an attach. From the host: output and exit. From the window:
/// typed bytes and a new size.
pub const OUT: u8 = b'O';
pub const EXIT: u8 = b'X';
pub const DATA: u8 = b'D';
pub const SIZE: u8 = b'R';

/// The most one frame may carry, so a broken peer can't ask for gigabytes.
const FRAME_MAX: usize = 16 << 20;

pub fn write_frame(out: &mut dyn Write, kind: u8, payload: &[u8]) -> std::io::Result<()> {
    let mut frame = Vec::with_capacity(payload.len() + 5);
    frame.push(kind);
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(payload);
    out.write_all(&frame)?;
    out.flush()
}

pub fn read_frame(from: &mut dyn Read) -> std::io::Result<(u8, Vec<u8>)> {
    let mut head = [0u8; 5];
    from.read_exact(&mut head)?;
    let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if len > FRAME_MAX {
        return Err(std::io::Error::other("frame too long"));
    }
    let mut payload = vec![0u8; len];
    from.read_exact(&mut payload)?;
    Ok((head[0], payload))
}

pub fn size_payload(rows: u16, cols: u16) -> [u8; 4] {
    let (r, c) = (rows.to_le_bytes(), cols.to_le_bytes());
    [r[0], r[1], c[0], c[1]]
}

fn size_of_payload(bytes: &[u8]) -> Option<(u16, u16)> {
    let bytes: [u8; 4] = bytes.try_into().ok()?;
    Some((
        u16::from_le_bytes([bytes[0], bytes[1]]),
        u16::from_le_bytes([bytes[2], bytes[3]]),
    ))
}

/// What the host wrote to say where it listens.
#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    pub port: u16,
    pub token: String,
    pub pid: u32,
}

fn info_file(settings: &Path) -> PathBuf {
    settings.join("host.json")
}

pub fn read_info(settings: &Path) -> Option<Info> {
    let text = std::fs::read_to_string(info_file(settings)).ok()?;
    let json: Value = serde_json::from_str(&text).ok()?;
    Some(Info {
        port: u16::try_from(json["port"].as_u64()?).ok()?,
        token: json["token"].as_str()?.to_string(),
        pid: u32::try_from(json["pid"].as_u64()?).ok()?,
    })
}

/// A connection to a host, over a socket or over the pipes of `aiconsole relay`.
pub struct Link {
    reader: BufReader<Box<dyn Read + Send>>,
    writer: Box<dyn Write + Send>,
    /// Sent with every request when the far side is the host itself; a relay adds its own.
    token: Option<String>,
    /// The program behind a pipe link, ended with the link.
    child: Option<std::process::Child>,
}

impl Link {
    pub fn tcp(info: &Info) -> Result<Link, String> {
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], info.port));
        // Loopback answers at once or not at all: a host that left its host.json behind
        // refuses, and Windows takes about 2 s to say so unless we stop waiting sooner.
        let stream = TcpStream::connect_timeout(&addr, Duration::from_millis(300))
            .map_err(|err| err.to_string())?;
        let _ = stream.set_nodelay(true);
        let read = stream.try_clone().map_err(|err| err.to_string())?;
        Ok(Link {
            reader: BufReader::new(Box::new(read)),
            writer: Box::new(stream),
            token: Some(info.token.clone()),
            child: None,
        })
    }

    /// Start `words` and talk to it through its input and output: `aiconsole relay`, alone or
    /// behind `ssh host`.
    pub fn command(words: &[String]) -> Result<Link, String> {
        let (program, args) = words
            .split_first()
            .ok_or("no command to reach the host with")?;
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| format!("could not start {program}: {err}"))?;
        let stdin = child.stdin.take().ok_or("no input pipe")?;
        let stdout = child.stdout.take().ok_or("no output pipe")?;
        Ok(Link {
            reader: BufReader::new(Box::new(stdout)),
            writer: Box::new(stdin),
            token: None,
            child: Some(child),
        })
    }

    /// One request and its one-line answer. An answer with ok false is an error.
    pub fn request(&mut self, mut request: Value) -> Result<Value, String> {
        if let Some(token) = &self.token {
            request["token"] = json!(token);
        }
        let mut line = request.to_string();
        line.push('\n');
        self.writer
            .write_all(line.as_bytes())
            .map_err(|err| err.to_string())?;
        self.writer.flush().map_err(|err| err.to_string())?;

        let mut answer = String::new();
        let n = self
            .reader
            .read_line(&mut answer)
            .map_err(|err| err.to_string())?;
        if n == 0 {
            return Err("the host closed the connection".into());
        }
        let answer: Value = serde_json::from_str(&answer).map_err(|err| err.to_string())?;
        match answer["ok"].as_bool() {
            Some(true) => Ok(answer),
            _ => Err(answer["error"]
                .as_str()
                .unwrap_or("the host refused")
                .to_string()),
        }
    }

    /// After an attach: the way in and the way out of the session's frames.
    pub fn into_parts(
        mut self,
    ) -> (
        Box<dyn Read + Send>,
        Box<dyn Write + Send>,
        Option<std::process::Child>,
    ) {
        let none: Box<dyn Read + Send> = Box::new(std::io::empty());
        let reader = std::mem::replace(&mut self.reader, BufReader::new(none));
        let writer = std::mem::replace(&mut self.writer, Box::new(std::io::sink()));
        (Box::new(reader), writer, self.child.take())
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

// 41.2 The host

enum Msg {
    Out(Vec<u8>),
    Exit(Option<u32>),
}

struct State {
    ring: Vec<u8>,
    subs: Vec<mpsc::Sender<Msg>>,
    /// Some once the program ended: its exit code if Windows gave one.
    exit: Option<Option<u32>>,
    ended: Option<Instant>,
    /// When the reader last took output, so the exit can wait until the last of it is in.
    last_out: Instant,
}

struct Session {
    id: u64,
    key: String,
    pid: u32,
    state: Mutex<State>,
    writer: Mutex<Box<dyn Write + Send>>,
    /// None once the program ended: letting go of it is what ends the reader thread, since
    /// the pseudo console gives no end of file while it is open.
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
}

impl Session {
    fn alive(&self) -> bool {
        self.state
            .lock()
            .map(|state| state.exit.is_none())
            .unwrap_or(false)
    }
}

/// Keep the newest `cap` bytes, starting at a line so a replay never begins mid-escape.
pub fn trim_ring(ring: &mut Vec<u8>, cap: usize) {
    if ring.len() <= cap {
        return;
    }
    let mut cut = ring.len() - cap;
    if let Some(at) = ring[cut..]
        .iter()
        .take(4096)
        .position(|&byte| byte == b'\n')
    {
        cut += at + 1;
    }
    ring.drain(..cut);
}

struct Host {
    token: String,
    sessions: Mutex<HashMap<u64, Arc<Session>>>,
    next: AtomicU64,
    connections: AtomicUsize,
    stop: AtomicBool,
}

impl Host {
    fn find(&self, id: u64) -> Option<Arc<Session>> {
        self.sessions.lock().ok()?.get(&id).cloned()
    }

    fn spawn(&self, request: &Value) -> Result<Arc<Session>, String> {
        let words: Vec<String> = request["words"]
            .as_array()
            .map(|list| {
                list.iter()
                    .filter_map(|w| w.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let folder = PathBuf::from(request["folder"].as_str().ok_or("no folder")?);
        if !folder.is_dir() {
            return Err(format!("{} isn't a folder", folder.display()));
        }
        let env: Vec<(String, String)> = request["env"]
            .as_array()
            .map(|list| {
                list.iter()
                    .filter_map(|pair| Some((pair[0].as_str()?.into(), pair[1].as_str()?.into())))
                    .collect()
            })
            .unwrap_or_default();
        let env_refs: Vec<(&str, String)> = env
            .iter()
            .map(|(name, value)| (name.as_str(), value.clone()))
            .collect();
        let rows = request["rows"]
            .as_u64()
            .map_or(ROWS, |n| n.clamp(2, 500) as u16);
        let cols = request["cols"]
            .as_u64()
            .map_or(COLS, |n| n.clamp(2, 500) as u16);

        let pair = native_pty_system()
            .openpty(PtySize {
                rows,
                cols,
                ..Default::default()
            })
            .map_err(|err| format!("could not open a terminal: {err}"))?;
        let (command, name) = crate::pty_command(&words, &folder, &env_refs)?;
        let mut program = pair
            .slave
            .spawn_command(command)
            .map_err(|err| format!("could not start {name}: {err}"))?;
        drop(pair.slave);
        let killer = program.clone_killer();
        let pid = program.process_id().unwrap_or(0);
        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|err| err.to_string())?;
        let writer = pair.master.take_writer().map_err(|err| err.to_string())?;

        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let session = Arc::new(Session {
            id,
            key: request["key"].as_str().unwrap_or_default().to_string(),
            pid,
            state: Mutex::new(State {
                ring: Vec::new(),
                subs: Vec::new(),
                exit: None,
                ended: None,
                last_out: Instant::now(),
            }),
            writer: Mutex::new(writer),
            master: Mutex::new(Some(pair.master)),
            killer: Mutex::new(killer),
        });

        let from = Arc::clone(&session);
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let Ok(mut state) = from.state.lock() else {
                    break;
                };
                state.last_out = Instant::now();
                state.ring.extend_from_slice(&buf[..n]);
                trim_ring(&mut state.ring, RING_CAP);
                state
                    .subs
                    .retain(|sub| sub.send(Msg::Out(buf[..n].to_vec())).is_ok());
            }
        });
        let from = Arc::clone(&session);
        std::thread::spawn(move || {
            let code = program.wait().ok().map(|status| status.exit_code());

            // The program's last words may still be on their way to the reader: wait until
            // none has come for a moment, so no window is told "ended" before it has them.
            let ended = Instant::now();
            loop {
                let last = from
                    .state
                    .lock()
                    .map_or(ended, |state| state.last_out.max(ended));
                if last.elapsed() >= EXIT_QUIET || ended.elapsed() >= EXIT_GRACE {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }

            if let Ok(mut state) = from.state.lock() {
                state.exit = Some(code);
                state.ended = Some(Instant::now());
                for sub in state.subs.drain(..) {
                    let _ = sub.send(Msg::Exit(code));
                }
            }
            if let Ok(mut master) = from.master.lock() {
                master.take();
            }
        });

        self.sessions
            .lock()
            .map_err(|_| "host state broken")?
            .insert(id, Arc::clone(&session));
        Ok(session)
    }

    fn remove(&self, id: u64) {
        let gone = self
            .sessions
            .lock()
            .ok()
            .and_then(|mut all| all.remove(&id));
        if let Some(session) = gone
            && let Ok(mut killer) = session.killer.lock()
        {
            let _ = killer.kill();
        }
    }

    fn list(&self) -> Vec<Value> {
        let all = self
            .sessions
            .lock()
            .map(|all| all.values().cloned().collect())
            .unwrap_or_default();
        let mut all: Vec<Arc<Session>> = all;
        all.sort_by_key(|session| session.id);
        all.iter()
            .map(|s| json!({ "id": s.id, "key": s.key, "pid": s.pid, "alive": s.alive() }))
            .collect()
    }

    /// Drop sessions that ended long ago, and say whether anything keeps the host up.
    fn sweep(&self) -> bool {
        let Ok(mut all) = self.sessions.lock() else {
            return true;
        };
        all.retain(|_, s| {
            let ended = s.state.lock().ok().and_then(|state| state.ended);
            ended.is_none_or(|at| at.elapsed() < DEAD_KEPT)
        });
        all.values().any(|session| session.alive()) || self.connections.load(Ordering::Relaxed) > 0
    }
}

/// The one line an answer goes out as: its fields plus `ok`, or `ok` false and the error.
pub fn reply_line(answer: Result<Value, String>) -> String {
    match answer {
        Ok(mut result) => {
            result["ok"] = json!(true);
            result.to_string()
        }
        Err(error) => json!({ "ok": false, "error": error }).to_string(),
    }
}

/// One connection: requests until an attach, then frames until it closes.
fn serve(host: &Host, reader: Box<dyn Read + Send>, mut writer: Box<dyn Write + Send>) {
    let mut reader = BufReader::new(reader);
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            let _ = writeln!(writer, r#"{{"ok":false,"error":"not json"}}"#);
            return;
        };
        if request["token"].as_str() != Some(host.token.as_str()) {
            let _ = writeln!(writer, r#"{{"ok":false,"error":"wrong token"}}"#);
            return;
        }

        let answer = match request["op"].as_str().unwrap_or_default() {
            "ping" => {
                Ok(json!({ "pid": std::process::id(), "version": env!("CARGO_PKG_VERSION") }))
            }
            "list" => Ok(json!({ "sessions": host.list() })),
            "spawn" => host
                .spawn(&request)
                .map(|session| json!({ "id": session.id, "pid": session.pid })),
            "kill" => {
                host.remove(request["id"].as_u64().unwrap_or(0));
                Ok(json!({}))
            }
            "shutdown" => {
                let ids: Vec<u64> = host
                    .sessions
                    .lock()
                    .map(|a| a.keys().copied().collect())
                    .unwrap_or_default();
                ids.into_iter().for_each(|id| host.remove(id));
                host.stop.store(true, Ordering::Relaxed);
                Ok(json!({}))
            }
            "attach" => {
                let session = request["id"].as_u64().and_then(|id| host.find(id));
                let Some(session) = session else {
                    let _ = writeln!(writer, r#"{{"ok":false,"error":"no such session"}}"#);
                    continue;
                };
                attach_session(&session, &request, reader, writer);
                return;
            }
            other => Err(format!("unknown op: {other}")),
        };

        if writeln!(writer, "{}", reply_line(answer))
            .and_then(|()| writer.flush())
            .is_err()
        {
            return;
        }
    }
}

/// Replay what the session kept, then pass its output on and its input in until the window
/// lets go. Letting go never ends the program.
fn attach_session(
    session: &Arc<Session>,
    request: &Value,
    mut reader: BufReader<Box<dyn Read + Send>>,
    mut writer: Box<dyn Write + Send>,
) {
    if let (Some(rows), Some(cols)) = (request["rows"].as_u64(), request["cols"].as_u64()) {
        resize(session, rows as u16, cols as u16);
    }

    let (tx, rx) = mpsc::channel();
    {
        let Ok(mut state) = session.state.lock() else {
            return;
        };
        if !state.ring.is_empty() {
            let _ = tx.send(Msg::Out(state.ring.clone()));
        }
        match state.exit {
            Some(code) => {
                let _ = tx.send(Msg::Exit(code));
            }
            None => state.subs.push(tx),
        }
    }

    let hello = json!({ "ok": true, "pid": session.pid, "alive": session.alive() });
    if writeln!(writer, "{hello}")
        .and_then(|()| writer.flush())
        .is_err()
    {
        return;
    }

    std::thread::spawn(move || {
        for message in rx {
            let sent = match message {
                Msg::Out(bytes) => write_frame(&mut writer, OUT, &bytes),
                Msg::Exit(code) => {
                    write_frame(&mut writer, EXIT, &code.unwrap_or(u32::MAX).to_le_bytes())
                }
            };
            if sent.is_err() {
                break;
            }
        }
    });

    while let Ok((kind, payload)) = read_frame(&mut reader) {
        match kind {
            DATA => {
                if let Ok(mut out) = session.writer.lock() {
                    let _ = out.write_all(&payload).and_then(|()| out.flush());
                }
            }
            SIZE => {
                if let Some((rows, cols)) = size_of_payload(&payload) {
                    resize(session, rows, cols);
                }
            }
            _ => {}
        }
    }
}

fn resize(session: &Session, rows: u16, cols: u16) {
    if let Ok(master) = session.master.lock()
        && let Some(master) = master.as_ref()
    {
        let _ = master.resize(PtySize {
            rows: rows.max(2),
            cols: cols.max(2),
            ..Default::default()
        });
    }
}

/// A token nobody can guess: the clock and the process id through the hasher's random keys.
fn new_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut text = String::new();
    for round in 0..2u32 {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u32(round ^ std::process::id());
        hasher.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
        );
        text.push_str(&format!("{:016x}", hasher.finish()));
    }
    text
}

/// Run the host: listen, write host.json, and stay until idle or told to stop. Returns the
/// exit code.
pub fn run(settings: &Path) -> i32 {
    if let Some(info) = read_info(settings)
        && Link::tcp(&info)
            .and_then(|mut link| link.request(json!({ "op": "ping" })))
            .is_ok()
    {
        eprintln!("aiconsole: a host is already running (pid {})", info.pid);
        return 1;
    }
    let Ok(listener) = TcpListener::bind("127.0.0.1:0") else {
        eprintln!("aiconsole: could not listen");
        return 1;
    };
    let port = listener.local_addr().map_or(0, |addr| addr.port());
    let host = Arc::new(Host {
        token: new_token(),
        sessions: Mutex::new(HashMap::new()),
        next: AtomicU64::new(1),
        connections: AtomicUsize::new(0),
        stop: AtomicBool::new(false),
    });

    let _ = std::fs::create_dir_all(settings);
    let info = json!({ "port": port, "token": host.token, "pid": std::process::id() });
    if crate::cli::write_private(&info_file(settings), info.to_string().as_bytes()).is_err() {
        eprintln!("aiconsole: could not write host.json");
        return 1;
    }

    // The watcher ends the process when nothing is left to keep.
    let watched = Arc::clone(&host);
    let folder = settings.to_path_buf();
    std::thread::spawn(move || {
        let mut idle_since = Instant::now();
        loop {
            std::thread::sleep(Duration::from_secs(1));
            if watched.sweep() {
                idle_since = Instant::now();
            }
            if watched.stop.load(Ordering::Relaxed) || idle_since.elapsed() > IDLE {
                if read_info(&folder).is_some_and(|info| info.pid == std::process::id()) {
                    let _ = std::fs::remove_file(info_file(&folder));
                }
                std::process::exit(0);
            }
        }
    });

    for stream in listener.incoming().flatten() {
        let host = Arc::clone(&host);
        std::thread::spawn(move || {
            let Ok(read) = stream.try_clone() else { return };
            host.connections.fetch_add(1, Ordering::Relaxed);
            serve(&host, Box::new(read), Box::new(stream));
            host.connections.fetch_sub(1, Ordering::Relaxed);
        });
    }
    0
}

// 41.3 The window's side

/// Whether panes keep their sessions in the background host: app.sessionHost in
/// aiconsole.json, off unless it says true. A separate copy (see shell::separate) never uses
/// it: it is window 1 too, so its panes would share the main copy's session keys.
pub fn enabled() -> bool {
    let text = std::fs::read_to_string(crate::settings_file()).unwrap_or_default();
    enabled_in(&text, crate::shell::separate())
}

fn enabled_in(text: &str, separate: bool) -> bool {
    let on = config::read_json(text).unwrap_or_default()["app"]["sessionHost"].as_bool();
    on == Some(true) && !separate
}

/// The key the next pane to start is known by, set by open_box and taken by the terminal's
/// start. A key is the window number and the pane's name, which restore gives back.
static OFFER: Mutex<Option<String>> = Mutex::new(None);

/// Whether the last session started was an old one attached again.
static ATTACHED: AtomicBool = AtomicBool::new(false);

/// Set when the window goes away for good: a pane closed after this lets its program live.
static LEAVING: AtomicBool = AtomicBool::new(false);

pub fn offer(key: String) {
    if enabled()
        && let Ok(mut slot) = OFFER.lock()
    {
        *slot = Some(key);
    }
}

pub fn take_offer() -> Option<String> {
    ATTACHED.store(false, Ordering::Relaxed);
    OFFER.lock().ok().and_then(|mut slot| slot.take())
}

pub fn was_attached() -> bool {
    ATTACHED.load(Ordering::Relaxed)
}

/// The app is closing its last window or quitting: sessions in the host stay alive.
pub fn leaving() {
    LEAVING.store(true, Ordering::Relaxed);
}

const NO_HOST: &str = "no session host is running";

/// A link to the running host, starting it first when `start` is set.
pub fn connect(settings: &Path, start: bool) -> Result<Link, String> {
    let reach = |info: &Info| {
        let mut link = Link::tcp(info)?;
        link.request(json!({ "op": "ping" })).map(|_| link)
    };
    if let Some(link) = read_info(settings).and_then(|info| reach(&info).ok()) {
        return Ok(link);
    }
    if !start {
        return Err(NO_HOST.into());
    }

    start_host()?;
    let until = Instant::now() + Duration::from_secs(8);
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(60));
        if let Some(link) = read_info(settings).and_then(|info| reach(&info).ok()) {
            return Ok(link);
        }
    }
    Err("the session host did not start".into())
}

/// Start `aiconsole host` with no window, away from this run's job and console so it outlives
/// the app. Where the job forbids leaving, it stays with the app.
fn start_host() -> Result<(), String> {
    use std::os::windows::process::CommandExt;

    const DETACHED: u32 = 0x0000_0008;
    const NEW_GROUP: u32 = 0x0000_0200;
    const BREAKAWAY: u32 = 0x0100_0000;

    let exe = std::env::current_exe().map_err(|err| err.to_string())?;
    let launch = |flags: u32| {
        Command::new(&exe)
            .arg("host")
            .env_remove("AICONSOLE_PORT")
            .env_remove("AICONSOLE_TOKEN")
            .env_remove("AICONSOLE_CHAT")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(flags)
            .spawn()
    };
    launch(DETACHED | NEW_GROUP | BREAKAWAY)
        .or_else(|_| launch(DETACHED | NEW_GROUP))
        .map(|_| ())
        .map_err(|err| format!("could not start the host: {err}"))
}

/// Start (or find, by key) the pane's session in the host and attach to it. Gives the same
/// pieces as a terminal of the window's own.
pub fn start(
    words: &[String],
    folder: &Path,
    env: &[(&str, String)],
    key: &str,
) -> Result<(Hidden, Receiver<Ring>), String> {
    let settings = crate::settings_folder();
    let mut link = connect(&settings, true)?;

    // One that is still running under this key is the one to go back to.
    let found = link.request(json!({ "op": "list" }))?["sessions"]
        .as_array()
        .and_then(|all| {
            all.iter()
                .find(|s| s["key"] == key && s["alive"] == true)
                .and_then(|s| s["id"].as_u64())
        });

    ATTACHED.store(found.is_some(), Ordering::Relaxed);
    let id = match found {
        Some(id) => id,
        None => {
            // The old window's port and token mean nothing to a program that outlives it.
            let env: Vec<Value> = env
                .iter()
                .filter(|(name, _)| !matches!(*name, "AICONSOLE_PORT" | "AICONSOLE_TOKEN"))
                .map(|(name, value)| json!([name, value]))
                .collect();
            let made = link.request(json!({
                "op": "spawn", "words": words, "folder": folder.display().to_string(),
                "env": env, "rows": ROWS, "cols": COLS, "key": key,
            }))?;
            made["id"].as_u64().ok_or("the host gave no session")?
        }
    };

    attach_hidden(link, id, ROWS, COLS)
}

/// What an attach gives: output, input and the session's process id.
type Attached = (Box<dyn Read + Send>, Box<dyn Write + Send>, u32);

/// Attach `link` to session `id` and wrap it as the pieces of a hidden terminal.
fn attach_pieces(mut link: Link, id: u64, rows: u16, cols: u16) -> Result<Attached, String> {
    let reply = link.request(json!({ "op": "attach", "id": id, "rows": rows, "cols": cols }))?;
    let pid = reply["pid"].as_u64().unwrap_or(0) as u32;
    let (reader, writer, _child) = link.into_parts();
    Ok((reader, writer, pid))
}

pub fn attach_hidden(
    link: Link,
    id: u64,
    rows: u16,
    cols: u16,
) -> Result<(Hidden, Receiver<Ring>), String> {
    let (mut reader, writer, pid) = attach_pieces(link, id, rows, cols)?;
    let shared: Shared = Arc::new(Mutex::new(writer));
    let (doorbell, output) = async_channel::unbounded();

    std::thread::spawn(move || {
        loop {
            match read_frame(&mut reader) {
                Ok((OUT, bytes)) => {
                    if doorbell.send_blocking(Ring::Output(bytes)).is_err() {
                        return;
                    }
                }
                Ok((EXIT, code)) => {
                    let code: Option<u32> = code
                        .try_into()
                        .ok()
                        .map(u32::from_le_bytes)
                        .filter(|&n| n != u32::MAX);
                    let _ = doorbell.send_blocking(Ring::Ended(code));
                    return;
                }
                Ok(_) => {}
                // The host went away under the pane: the program is gone too.
                Err(_) => {
                    let _ = doorbell.send_blocking(Ring::Ended(None));
                    return;
                }
            }
        }
    });

    let hidden = Hidden {
        pty: Box::new(HostPty {
            out: Arc::clone(&shared),
            size: Mutex::new((rows, cols)),
        }),
        writer: Box::new(HostWriter(Arc::clone(&shared))),
        killer: Box::new(HostKiller { id }),
        pid: Some(pid),
    };
    Ok((hidden, output))
}

type Shared = Arc<Mutex<Box<dyn Write + Send>>>;

struct HostPty {
    out: Shared,
    size: Mutex<(u16, u16)>,
}

impl MasterPty for HostPty {
    fn resize(&self, size: PtySize) -> Result<(), anyhow::Error> {
        if let Ok(mut known) = self.size.lock() {
            *known = (size.rows, size.cols);
        }
        let mut out = self
            .out
            .lock()
            .map_err(|_| anyhow::anyhow!("host link broken"))?;
        write_frame(&mut *out, SIZE, &size_payload(size.rows, size.cols))?;
        Ok(())
    }

    fn get_size(&self) -> Result<PtySize, anyhow::Error> {
        let (rows, cols) = self.size.lock().map(|size| *size).unwrap_or((ROWS, COLS));
        Ok(PtySize {
            rows,
            cols,
            ..Default::default()
        })
    }

    fn try_clone_reader(&self) -> Result<Box<dyn Read + Send>, anyhow::Error> {
        Err(anyhow::anyhow!("the host sends output on its own"))
    }

    fn take_writer(&self) -> Result<Box<dyn Write + Send>, anyhow::Error> {
        Err(anyhow::anyhow!("the host sends input on its own"))
    }
}

struct HostWriter(Shared);

impl Write for HostWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let mut out = self
            .0
            .lock()
            .map_err(|_| std::io::Error::other("host link broken"))?;
        write_frame(&mut *out, DATA, bytes)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Closing a pane ends its program, as with a terminal of the window's own. Leaving the
/// window for good only lets go (see `leaving`).
#[derive(Debug)]
struct HostKiller {
    id: u64,
}

impl ChildKiller for HostKiller {
    fn kill(&mut self) -> std::io::Result<()> {
        if LEAVING.load(Ordering::Relaxed) {
            return Ok(());
        }
        let mut link = connect(&crate::settings_folder(), false).map_err(std::io::Error::other)?;
        link.request(json!({ "op": "kill", "id": self.id }))
            .map(|_| ())
            .map_err(std::io::Error::other)
    }

    fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
        Box::new(HostKiller { id: self.id })
    }
}

// 41.4 Commands

/// `aiconsole host [run|status|list|stop]`.
pub fn command(args: &[String]) -> i32 {
    let settings = crate::settings_folder();
    let what = args.get(1).map_or("run", String::as_str);
    let json = args.iter().any(|arg| arg == "--json");
    if what == "run" {
        return run(&settings);
    }

    let mut link = match connect(&settings, false) {
        Ok(link) => link,
        Err(_) if what == "status" => {
            let said = if json {
                json!({ "running": false }).to_string()
            } else {
                NO_HOST.into()
            };
            println!("{said}");
            return 0;
        }
        Err(error) => {
            eprintln!("aiconsole: {error}");
            return 1;
        }
    };
    let result = match what {
        "status" => link.request(json!({ "op": "ping" })).map(|r| match json {
            true => {
                json!({ "running": true, "pid": r["pid"], "version": r["version"] }).to_string()
            }
            false => format!("session host pid {} version {}", r["pid"], r["version"]),
        }),
        "list" => link.request(json!({ "op": "list" })).map(|r| match json {
            true => r["sessions"].to_string(),
            false => session_lines(&r),
        }),
        "stop" => link
            .request(json!({ "op": "shutdown" }))
            .map(|_| match json {
                true => json!({ "stopped": true }).to_string(),
                false => "session host stopped".to_string(),
            }),
        other => Err(format!(
            "unknown host command: {other} (run, status, list, stop)"
        )),
    };
    match result {
        Ok(text) => {
            println!("{text}");
            0
        }
        Err(error) => {
            eprintln!("aiconsole: {error}");
            1
        }
    }
}

fn session_lines(list: &Value) -> String {
    let all = list["sessions"].as_array().cloned().unwrap_or_default();
    if all.is_empty() {
        return "no sessions".into();
    }
    let lines: Vec<String> = all
        .iter()
        .map(|s| {
            let state = if s["alive"] == true {
                "running"
            } else {
                "ended"
            };
            format!(
                "session {}  pid {}  {state}  {}",
                s["id"],
                s["pid"],
                s["key"].as_str().unwrap_or("")
            )
        })
        .collect();
    lines.join("\n")
}

// 41.5 Tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_comes_out_as_it_went_in() {
        let mut wire = Vec::new();
        write_frame(&mut wire, DATA, b"dir\r").unwrap();
        write_frame(&mut wire, SIZE, &size_payload(30, 100)).unwrap();

        let mut from = std::io::Cursor::new(wire);
        assert_eq!(read_frame(&mut from).unwrap(), (DATA, b"dir\r".to_vec()));
        let (kind, payload) = read_frame(&mut from).unwrap();
        assert_eq!((kind, size_of_payload(&payload)), (SIZE, Some((30, 100))));
        assert!(read_frame(&mut from).is_err());
    }

    #[test]
    fn a_host_that_left_its_file_behind_is_given_up_on_at_once() {
        // A port nothing listens on, as a host.json that outlived its host names.
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let gone = Info {
            port,
            token: "x".into(),
            pid: 0,
        };

        let started = Instant::now();
        assert!(Link::tcp(&gone).is_err());
        let waited = started.elapsed();
        assert!(waited < Duration::from_millis(1000), "waited {waited:?}");
    }

    #[test]
    fn a_frame_cannot_ask_for_gigabytes() {
        let mut wire = vec![DATA];
        wire.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(read_frame(&mut std::io::Cursor::new(wire)).is_err());
    }

    #[test]
    fn the_kept_output_is_capped_and_starts_on_a_line() {
        let mut ring: Vec<u8> = b"first line\nsecond line\nthird line\n".to_vec();
        trim_ring(&mut ring, 20);
        assert_eq!(ring, b"third line\n");
        // Under the cap nothing changes.
        let mut small = b"abc".to_vec();
        trim_ring(&mut small, 20);
        assert_eq!(small, b"abc");
    }

    /// A host on a socket of its own, in a scratch folder. Returns its info.
    fn loopback_host() -> (Arc<Host>, Info) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let host = Arc::new(Host {
            token: "secret".into(),
            sessions: Mutex::new(HashMap::new()),
            next: AtomicU64::new(1),
            connections: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
        });
        let serving = Arc::clone(&host);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let host = Arc::clone(&serving);
                std::thread::spawn(move || {
                    let read = stream.try_clone().unwrap();
                    serve(&host, Box::new(read), Box::new(stream));
                });
            }
        });
        (
            host,
            Info {
                port,
                token: "secret".into(),
                pid: 0,
            },
        )
    }

    /// Read output frames until `word` shows or the time is up. Windows' terminal host asks
    /// where the cursor is and prints nothing until answered, as Ghostty does in the app.
    fn read_until(
        reader: &mut Box<dyn Read + Send>,
        writer: &mut Box<dyn Write + Send>,
        word: &str,
    ) -> String {
        let mut seen = String::new();
        let until = Instant::now() + Duration::from_secs(20);
        while !seen.contains(word) && Instant::now() < until {
            match read_frame(reader) {
                Ok((OUT, bytes)) => {
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    if text.contains("\x1b[6n") {
                        write_frame(writer, DATA, b"\x1b[1;1R").unwrap();
                    }
                    seen.push_str(&text);
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        seen
    }

    #[test]
    fn a_session_outlives_its_window_and_replays_what_it_printed() {
        let (host, info) = loopback_host();
        let folder = std::env::temp_dir();

        let mut link = Link::tcp(&info).unwrap();
        let made = link
            .request(json!({
                "op": "spawn", "key": "w1:Test", "folder": folder.display().to_string(),
                "words": ["cmd", "/d", "/q", "/k", "echo hello-from-host"], "env": [],
            }))
            .unwrap();
        let id = made["id"].as_u64().unwrap();
        let pid = made["pid"].as_u64().unwrap();

        // The first window sees the output, then goes away.
        let (mut reader, mut writer, attached_pid) = attach_pieces(link, id, 30, 100).unwrap();
        assert_eq!(attached_pid as u64, pid);
        assert!(
            read_until(&mut reader, &mut writer, "hello-from-host").contains("hello-from-host")
        );
        drop((reader, writer));

        // The program is still running, with the same process id.
        let mut again = Link::tcp(&info).unwrap();
        let list = again.request(json!({ "op": "list" })).unwrap();
        assert_eq!(list["sessions"][0]["pid"].as_u64(), Some(pid));
        assert_eq!(list["sessions"][0]["alive"], true);

        // The next window gets the scrollback replayed, and can still type to it.
        let (mut reader, mut writer, same_pid) = attach_pieces(again, id, 30, 100).unwrap();
        assert_eq!(same_pid as u64, pid);
        assert!(
            read_until(&mut reader, &mut writer, "hello-from-host").contains("hello-from-host")
        );
        write_frame(&mut writer, DATA, b"echo second-word\r").unwrap();
        assert!(read_until(&mut reader, &mut writer, "second-word").contains("second-word"));

        host.remove(id);
        assert!(host.list().is_empty());
    }

    /// Everything a live window is shown of a session until it hears the program ended.
    fn shown_until_exit(info: &Info, words: &[&str]) -> (String, u64) {
        let mut link = Link::tcp(info).unwrap();
        let made = link
            .request(json!({
                "op": "spawn", "key": "w1:Quick", "folder": std::env::temp_dir().display().to_string(),
                "words": words, "env": [],
            }))
            .unwrap();
        let id = made["id"].as_u64().unwrap();
        let (mut reader, mut writer, _) = attach_pieces(link, id, 30, 100).unwrap();

        let mut seen = String::new();
        let until = Instant::now() + Duration::from_secs(20);
        while Instant::now() < until {
            match read_frame(&mut reader) {
                Ok((OUT, bytes)) => {
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    if text.contains("\x1b[6n") {
                        write_frame(&mut writer, DATA, b"\x1b[1;1R").unwrap();
                    }
                    seen.push_str(&text);
                }
                Ok((EXIT, _)) | Err(_) => break,
                Ok(_) => {}
            }
        }
        (seen, id)
    }

    #[test]
    fn a_program_that_prints_and_exits_at_once_is_shown_before_it_is_ended() {
        let (host, info) = loopback_host();
        let mut missed = 0;
        for _ in 0..10 {
            let (seen, id) = shown_until_exit(&info, &["cmd", "/d", "/c", "echo QUICKWORD"]);
            missed += usize::from(!seen.contains("QUICKWORD"));
            host.remove(id);
        }
        assert_eq!(missed, 0, "runs that saw Exit before the output");
    }

    #[test]
    fn an_ended_session_lets_go_of_its_reader_thread() {
        let (host, info) = loopback_host();
        let (_, id) = shown_until_exit(&info, &["cmd", "/d", "/c", "echo done"]);

        // Once the host forgets it, nothing may still hold the session.
        let session = Arc::downgrade(&host.find(id).unwrap());
        host.remove(id);
        let until = Instant::now() + Duration::from_secs(10);
        while session.upgrade().is_some() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            session.upgrade().is_none(),
            "the reader thread still holds the session"
        );
    }

    #[test]
    fn a_wrong_token_is_refused() {
        let (_host, mut info) = loopback_host();
        info.token = "guess".into();
        let mut link = Link::tcp(&info).unwrap();
        assert!(link.request(json!({ "op": "list" })).is_err());
    }

    #[test]
    fn the_host_stays_off_unless_the_setting_says_true() {
        assert!(!enabled_in("", false));
        assert!(!enabled_in(r#"{"app": {"sessionHost": false}}"#, false));
        assert!(!enabled_in(r#"{"app": {"sessionHost": "yes"}}"#, false));
        assert!(enabled_in(
            "{\"app\": {\"sessionHost\": true, // on\n}}",
            false
        ));
        // A separate copy does not share the host, whatever the setting says.
        assert!(!enabled_in("{\"app\": {\"sessionHost\": true}}", true));
    }
}
