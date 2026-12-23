// SSH workspaces (cmux's `cmux ssh user@host`).
//
// A workspace can belong to a host. Each of its panes runs Windows' own ssh.exe to that host,
// and a split or a new tab in it opens on the same host:
//
// 1. Notifications. OSC 777, 99 and 9 that a remote program prints travel through ssh as
//    plain output, so the same scanner as for a local pane turns them into notices. For
//    `aiconsole notify` and Claude's hooks on the host, the pane also opens a tunnel and
//    installs a small helper there (see 4).
// 2. Reconnect. ssh ends with code 255 when the connection fails or drops. The pane says so
//    and starts ssh again by itself after 2, 4, 8, 16 and then every 30 seconds, or at once
//    on Enter. Any other exit code (a normal logout) closes the pane, like a local shell.
// 3. Upload. Dropping files on an SSH pane copies each with scp.exe into the remote's
//    current folder. That folder is known only when the remote shell sends OSC 7 (a prompt
//    hook that prints the working folder); without it files land in the remote home folder.
//    scp has no shared connection on Windows, so it needs a key or an agent, never a
//    password prompt (BatchMode makes it fail fast instead of hanging).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{Context, Keystroke};
use serde_json::{Value, json};

use super::{AiConsole, Hidden, PtySize, Status, Workspace, home_folder};

/// ssh ends with this code when it could not connect or lost the connection.
const LOST: u32 = 255;

/// A connection that lasted this long was a good one, so the next drop starts the waits over.
const STABLE: Duration = Duration::from_secs(30);

/// A host to connect to: `user@host`, and the port and key file if the default is not wanted.
#[derive(Clone, PartialEq, Debug)]
pub struct Remote {
    pub target: String,
    pub port: Option<u16>,
    pub identity: Option<String>,
}

impl Remote {
    /// Read `user@host [-p PORT] [-i KEYFILE]`. The host may not start with a dash (ssh would
    /// take it for an option) or hold spaces or control characters.
    pub fn parse(words: &[String]) -> Result<Self, String> {
        let mut remote = Self {
            target: String::new(),
            port: None,
            identity: None,
        };
        let mut words = words.iter();

        while let Some(word) = words.next() {
            match word.as_str() {
                "-p" => {
                    let port = words.next().ok_or("-p needs a port number")?;
                    remote.port = Some(port.parse().map_err(|_| format!("bad port: {port}"))?);
                }
                "-i" => {
                    let file = words.next().ok_or("-i needs a key file")?;
                    remote.identity = Some(file.clone());
                }
                _ if remote.target.is_empty() => remote.target = word.clone(),
                _ => return Err(format!("unexpected word: {word}")),
            }
        }

        let plain = |c: char| c.is_alphanumeric() || "@.-_:[]%".contains(c);
        if remote.target.is_empty() || remote.target.starts_with('-') {
            return Err("give a host, like user@host".into());
        }
        if !remote.target.chars().all(plain) {
            return Err(format!("not a host name: {}", remote.target));
        }
        Ok(remote)
    }

    /// The words that give this back through `parse`, for the saved session.
    pub fn to_words(&self) -> Vec<String> {
        let mut words = vec![self.target.clone()];
        if let Some(port) = self.port {
            words.extend(["-p".into(), port.to_string()]);
        }
        if let Some(file) = &self.identity {
            words.extend(["-i".into(), file.clone()]);
        }
        words
    }

    /// The program and arguments for a pane. The keep-alive makes a dead connection end in
    /// about 45 seconds instead of hanging, which is what lets the pane reconnect.
    #[cfg(test)]
    pub fn ssh_words(&self) -> Vec<String> {
        self.ssh_words_with(None)
    }

    /// `ssh_words`, with the tunnel and the helper's start when a `relay` is given.
    pub fn ssh_words_with(&self, relay: Option<&Relay>) -> Vec<String> {
        let program = std::env::var("AICONSOLE_SSH").unwrap_or_else(|_| "ssh".into());
        let mut words = vec![
            program,
            "-o".into(),
            "ServerAliveInterval=15".into(),
            "-o".into(),
            "ServerAliveCountMax=3".into(),
        ];
        if let Some(port) = self.port {
            words.extend(["-p".into(), port.to_string()]);
        }
        if let Some(file) = &self.identity {
            words.extend(["-i".into(), file.clone()]);
        }
        if let Some(relay) = relay {
            words.extend(["-t".into(), "-R".into(), relay.forward()]);
        }
        words.push(self.target.clone());
        if let Some(relay) = relay {
            words.push(relay.remote_command());
        }
        words
    }

    /// ssh as a SOCKS proxy on this machine's `port` that comes out at the host, for a browser
    /// pane in this workspace. It asks nothing (BatchMode) and ends if the forward fails.
    pub fn tunnel_args(&self, port: u16) -> Vec<String> {
        let forward = format!("127.0.0.1:{port}");
        let mut args: Vec<String> = ["-N", "-D", &forward].map(String::from).into();
        let options = [
            "ExitOnForwardFailure=yes",
            "BatchMode=yes",
            "ServerAliveInterval=15",
            "ServerAliveCountMax=3",
        ];
        for option in options {
            args.extend(["-o".into(), option.into()]);
        }
        if let Some(port) = self.port {
            args.extend(["-p".into(), port.to_string()]);
        }
        if let Some(file) = &self.identity {
            args.extend(["-i".into(), file.clone()]);
        }
        args.push(self.target.clone());
        args
    }

    /// The arguments of one scp that copies `name` (a file in the folder scp starts in) into
    /// `dir` on the host, or the remote home folder when `dir` is None.
    pub fn scp_args(&self, name: &str, dir: Option<&str>) -> Vec<String> {
        let mut args = vec![
            "-q".into(),
            "-r".into(),
            "-o".into(),
            "BatchMode=yes".into(),
        ];
        if let Some(port) = self.port {
            args.extend(["-P".into(), port.to_string()]);
        }
        if let Some(file) = &self.identity {
            args.extend(["-i".into(), file.clone()]);
        }

        // A name that starts with a dash would pass for an option.
        let name = if name.starts_with('-') {
            format!("./{name}")
        } else {
            name.to_string()
        };
        let dir = dir
            .map(|dir| format!("{}/", dir.trim_end_matches('/')))
            .unwrap_or_default();
        args.push(name);
        args.push(format!("{}:{dir}", self.target));
        args
    }
}

/// How long to wait before the next try: 2, 4, 8, 16, then 30 seconds.
pub fn reconnect_wait(tries: u32) -> Duration {
    Duration::from_secs(match tries {
        0 => 2,
        1 => 4,
        2 => 8,
        3 => 16,
        _ => 30,
    })
}

/// The remote folder in an OSC 7 report (`file://host/home/me/My%20Folder`). Folders with
/// control characters are dropped.
pub fn remote_dir(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let path = super::unescape_uri(&rest[rest.find('/')?..])?;
    (path.starts_with('/') && !path.chars().any(char::is_control)).then_some(path)
}

/// What an SSH pane remembers between connections.
#[derive(Default)]
pub struct Link {
    /// The remote shell's folder, from its OSC 7.
    pub dir: Option<String>,
    /// Drops in a row since the connection last held.
    pub tries: u32,
    /// A reconnect is on its way, started by a timer or by Enter.
    pub waiting: bool,
    pub since: Option<Instant>,
}

/// Where a program is found: AICONSOLE_<name> when set (for tests), else the PATH Windows has.
fn find_program(name: &str) -> Result<PathBuf, String> {
    if let Ok(file) = std::env::var(format!("AICONSOLE_{}", name.to_uppercase())) {
        return Ok(file.into());
    }
    let path = super::fresh_path().unwrap_or_default();
    super::find_in(&path, name).ok_or_else(|| {
        format!(
            "{name}.exe was not found. Install the OpenSSH client: Windows Settings, \
             System, Optional features, OpenSSH Client."
        )
    })
}

/// Run scp once for each path, each from its own folder, and say what happened in a line.
fn copy_files(remote: &Remote, dir: Option<&str>, paths: &[PathBuf]) -> Result<String, String> {
    use std::os::windows::process::CommandExt;

    let scp = find_program("scp")?;
    for path in paths {
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("odd file name")?;

        let done = std::process::Command::new(&scp)
            .args(remote.scp_args(name, dir))
            .current_dir(parent)
            .creation_flags(0x0800_0000)
            .output()
            .map_err(|err| format!("could not start scp: {err}"))?;

        if !done.status.success() {
            let said = String::from_utf8_lossy(&done.stderr);
            let said = said.lines().next().unwrap_or("scp failed");
            return Err(format!("{name}: {said}"));
        }
    }

    let (target, dir) = (&remote.target, dir.unwrap_or("~"));
    Ok(format!("{} file(s) to {target}:{dir}", paths.len()))
}

// 4. Notifications from the host
//
// A chat on the host reaches the app through a tunnel that ssh opens with the pane:
// `-R <host port>:127.0.0.1:<app port>` makes the app's hook port appear on the host's own
// loopback. The pane starts the host's shell through a short command that
//   1. writes a small helper into ~/.aiconsole on the host (base64 in the command line, so
//      no quote reaches the host's shell),
//   2. sets AICONSOLE_CHAT, AICONSOLE_REMOTE_PORT and AICONSOLE_TOKEN for the shell, and
//   3. puts ~/.aiconsole/bin first on PATH, then starts the login shell.
// The helper is `aiconsole notify` and `aiconsole hook`, plus claude and codex wrappers that
// add the hook settings, as the shims do on this PC. It talks to the tunnel with bash's
// /dev/tcp or nc, so the host needs neither a binary nor Python.
// The token is not the app's own: it is a second secret that opens notices and hook news
// only, never the commands that type into panes, since any user on the host can reach the
// tunnel's port.

/// The chats that were given a relay, so a pane that is on a host. The listener trusts the
/// relay token for these chats only.
pub type RelayChats = Arc<Mutex<HashSet<u64>>>;

/// The first host port tried; a pane's port is this plus a number below 1000.
const RELAY_BASE: u16 = 47000;

/// The same notice from the same host is shown once in this long.
const COOLDOWN: Duration = Duration::from_secs(10);

/// What a pane's ssh needs to open the tunnel and tell the host's helper where it is.
#[derive(Clone, PartialEq, Debug)]
pub struct Relay {
    pub chat: u64,
    /// The app's hook port on this PC.
    pub local_port: u16,
    /// The port the host listens on.
    pub remote_port: u16,
    pub token: String,
}

impl Relay {
    /// A pane's tunnel. `salt` changes the host's port after a drop, because the host may
    /// still hold the old one until it notices the connection is gone. `window` keeps two
    /// windows' panes with the same chat id off the same port.
    pub fn new(chat: u64, window: u32, local_port: u16, token: &str, salt: u32) -> Self {
        let spread = (chat * 7 + u64::from(window) * 131 + u64::from(salt)) % 1000;
        let remote_port = RELAY_BASE + u16::try_from(spread).unwrap_or(0);
        Self {
            chat,
            local_port,
            remote_port,
            token: token.to_string(),
        }
    }

    /// The `-R` setting: the host's port on its own loopback leads to the app's.
    pub fn forward(&self) -> String {
        format!("{}:127.0.0.1:{}", self.remote_port, self.local_port)
    }

    /// What the host runs instead of a bare login shell. Nothing in it needs quotes: the
    /// helper travels as base64, and the values are digits and hex.
    pub fn remote_command(&self) -> String {
        let script = base64(install_script().as_bytes());
        format!(
            "echo {script} | base64 -d 2>/dev/null | sh 2>/dev/null; \
             export AICONSOLE_CHAT={} AICONSOLE_REMOTE_PORT={} AICONSOLE_TOKEN={} \
             TERM_PROGRAM=aiconsole PATH=$HOME/.aiconsole/bin:$PATH; exec $SHELL -l",
            self.chat, self.remote_port, self.token
        )
    }
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64, which every host's `base64 -d` reads.
pub fn base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | (u32::from(b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// What `base64` made of it. None when the text is not base64 or not text.
pub fn unbase64(text: &str) -> Option<String> {
    let (mut bits, mut have, mut out) = (0u32, 0, Vec::new());
    for letter in text.bytes().filter(|&letter| letter != b'=') {
        let value = ALPHABET.iter().position(|&known| known == letter)?;
        bits = (bits << 6) | value as u32;
        have += 6;
        if have >= 8 {
            have -= 8;
            out.push((bits >> have) as u8);
            bits &= (1 << have) - 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The helper that runs on the host as `aiconsole`. It does nothing outside a pane that
/// came from AIConsole (no AICONSOLE_REMOTE_PORT), so a hook never shows an error there.
/// `send` copies standard input to the tunnel and closes it; `esc` makes a line of JSON text
/// (control characters go, quotes and backslashes are escaped); `hook` takes Claude's news on
/// standard input and Codex's as the last word. It has no comments of its own because the
/// whole script travels in one command line, and cmd.exe's limit is 8191 letters.
const HELPER: &str = r#"#!/bin/sh
port=$AICONSOLE_REMOTE_PORT token=$AICONSOLE_TOKEN chat=$AICONSOLE_CHAT
[ -n "$port" ] && [ -n "$token" ] || exit 0
case $chat in ''|*[!0-9]*) exit 0 ;; esac

send() {
  if command -v bash >/dev/null 2>&1; then
    bash -c 'exec 3<>/dev/tcp/127.0.0.1/$0 && cat >&3' "$port" 2>/dev/null
  elif command -v nc >/dev/null 2>&1; then
    nc -w 2 127.0.0.1 "$port" >/dev/null 2>&1
  fi
}

esc() { printf '%s' "$1" | tr -d '\000-\037' | sed 's/\\/\\\\/g; s/"/\\"/g'; }

case $1 in
  notify)
    shift; title= sub= body=
    while [ $# -gt 0 ]; do
      case $1 in
        --title) title=$2; shift; [ $# -gt 0 ] && shift ;;
        --subtitle) sub=$2; shift; [ $# -gt 0 ] && shift ;;
        --body) body=$2; shift; [ $# -gt 0 ] && shift ;;
        *) if [ -z "$title" ]; then title=$1; else body=$1; fi; shift ;;
      esac
    done
    [ -n "$title" ] || title=Notification
    printf '{"id":1,"token":"%s","method":"notify","params":{"chat":%s,"title":"%s","subtitle":"%s","body":"%s"}}\n' \
      "$token" "$chat" "$(esc "$title")" "$(esc "$sub")" "$(esc "$body")" | send
    ;;
  hook)
    shift
    case $1 in '{'*) news=$1 ;; *) news=$(cat) ;; esac
    printf '%s %s\n%s' "$chat" "$token" "$news" | send
    ;;
  *)
    echo "usage: aiconsole notify [--title T] [--subtitle S] [--body B] | hook" >&2
    exit 2
    ;;
esac
"#;

/// A wrapper named after a tool (`claude`, `codex`): it finds the real one further down PATH
/// and runs it with the hook settings. `{tool}` and `{args}` are filled in per tool.
const WRAPPER: &str = r#"#!/bin/sh
here=$(cd "$(dirname "$0")" && pwd)
real=
IFS=:
for dir in $PATH; do
  [ "$dir" = "$here" ] && continue
  if [ -x "$dir/{tool}" ]; then real=$dir/{tool}; break; fi
done
unset IFS
[ -n "$real" ] || { echo "aiconsole: could not find the real {tool} on PATH" >&2; exit 127; }
exec "$real" {args} "$@"
"#;

/// Claude's hook settings on the host: every event runs the helper. `$HOME` is read by the
/// shell Claude runs the hook in.
pub fn host_hooks() -> String {
    let command = "\"$HOME/.aiconsole/bin/aiconsole\" hook";
    let hook = json!([{ "hooks": [{ "type": "command", "command": command, "async": true }] }]);
    let events = super::CLAUDE_EVENTS.map(|event| (event.to_string(), hook.clone()));
    json!({ "hooks": serde_json::Map::from_iter(events) }).to_string()
}

/// The script the host runs once per connection: it writes the helper, the two wrappers and
/// the hook settings into ~/.aiconsole. Each file is written beside its place and moved in,
/// so two panes connecting together never leave half a file.
pub fn install_script() -> String {
    let claude = WRAPPER.replace("{tool}", "claude").replace(
        "{args}",
        "--settings \"$HOME/.aiconsole/claude-hooks.json\"",
    );
    let codex = WRAPPER.replace("{tool}", "codex").replace(
        "{args}",
        "-c \"notify=['$HOME/.aiconsole/bin/aiconsole','hook']\"",
    );

    let files = [
        ("bin/aiconsole", HELPER.to_string(), true),
        ("bin/claude", claude, true),
        ("bin/codex", codex, true),
        ("claude-hooks.json", host_hooks(), false),
    ];

    let mut script = String::from("d=$HOME/.aiconsole; mkdir -p \"$d/bin\" || exit 0\n");
    for (name, text, runs) in files {
        script.push_str(&format!(
            "cat > \"$d/{name}.$$\" <<'AICONSOLE_EOF'\n{text}\nAICONSOLE_EOF\n"
        ));
        if runs {
            script.push_str(&format!("chmod +x \"$d/{name}.$$\"\n"));
        }
        script.push_str(&format!("mv \"$d/{name}.$$\" \"$d/{name}\"\n"));
    }
    script
}

/// A notice from a host's helper, as the listener reads it: a JSON request with the relay
/// token that asks for `notify`. It becomes hook news the window reads with `notice_in`.
/// None for anything else, which goes on to the command channel and its own token check.
pub fn relayed_notice(
    line: &str,
    relay_token: &str,
    on_host: &dyn Fn(u64) -> bool,
) -> Option<(u64, String)> {
    let request: Value = serde_json::from_str(line).ok()?;
    if relay_token.is_empty() || request.get("token")?.as_str()? != relay_token {
        return None;
    }
    if request.get("method")?.as_str()? != "notify" {
        return None;
    }

    let params = request.get("params")?;
    let chat = params.get("chat")?.as_u64()?;
    if !on_host(chat) {
        return None;
    }
    let text = |name: &str| params.get(name).and_then(Value::as_str).unwrap_or_default();
    let (title, subtitle, body) = (text("title"), text("subtitle"), text("body"));
    let body = if subtitle.is_empty() {
        body.to_string()
    } else {
        format!("{subtitle}: {body}")
    };

    let news =
        json!({ "hook_event_name": NOTICE, "title": short_text(title), "body": short_text(&body) });
    Some((chat, news.to_string()))
}

/// The hook event name a relayed notice travels under.
const NOTICE: &str = "AIConsoleNotice";

/// A notice's words cut to a size a row and a toast can hold.
fn short_text(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(500).collect()
}

/// The title and body of a relayed notice, if this hook news is one.
pub fn notice_in(json: &str) -> Option<(String, String)> {
    let news: Value = serde_json::from_str(json).ok()?;
    if news.get("hook_event_name")?.as_str()? != NOTICE {
        return None;
    }
    let text = |name: &str| {
        news.get(name)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    Some((text("title"), text("body")))
}

/// The last notice from each host, so a flaky connection that repeats itself is heard once.
#[derive(Default)]
pub struct Cooldown {
    last: HashMap<String, (String, Instant)>,
}

impl Cooldown {
    /// Whether this notice from `host` is a repeat of the one just before it.
    pub fn repeated(&mut self, host: &str, text: &str, now: Instant) -> bool {
        let before = self.last.get(host);
        if before.is_some_and(|(said, at)| said == text && now.duration_since(*at) < COOLDOWN) {
            return true;
        }
        self.last.insert(host.to_string(), (text.to_string(), now));
        false
    }
}

static COOLED: Mutex<Option<Cooldown>> = Mutex::new(None);

/// `Cooldown::repeated` for the one every window shares.
pub fn repeated(host: &str, title: &str, body: &str) -> bool {
    let mut cooled = COOLED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cooled.get_or_insert_with(Cooldown::default).repeated(
        host,
        &format!("{title}\n{body}"),
        Instant::now(),
    )
}

impl AiConsole {
    /// The program and arguments for pane `chat` on `remote`, with the tunnel for its
    /// notifications when the app is listening.
    pub fn ssh_command(&self, remote: &Remote, chat: u64) -> Vec<String> {
        let salt = self
            .chats
            .iter()
            .find(|live| live.id == chat)
            .map_or(0, |live| live.ssh.tries);
        let relay = self
            .port
            .map(|port| Relay::new(chat, self.number, port, &self.relay_token, salt));
        if relay.is_some()
            && let Ok(mut known) = self.relay_chats.lock()
        {
            known.insert(chat);
        }
        remote.ssh_words_with(relay.as_ref())
    }

    /// The host of the workspace this pane is in.
    pub fn remote_of(&self, chat: u64) -> Option<Remote> {
        let workspace = self.workspaces.iter().find(|w| w.chats().contains(&chat))?;
        workspace.remote.clone()
    }

    /// A workspace whose panes run ssh to `remote`, with one pane started. Its row shows the
    /// host (or `name`).
    pub fn open_ssh_workspace(
        &mut self,
        remote: Remote,
        name: Option<String>,
        cx: &mut Context<Self>,
    ) -> Result<u64, String> {
        find_program("ssh")?;

        let id = self.next_id;
        self.next_id += 1;
        let mut workspace = Workspace::new(id, home_folder());
        workspace.name = Some(name.unwrap_or_else(|| remote.target.clone()).into());
        workspace.remote = Some(remote);
        let at = self.add_workspace(workspace);
        self.switch_to(at);

        if self.open_terminal_at(None, cx).is_none() {
            let why = self.problem.as_ref().map(ToString::to_string);
            return Err(why.unwrap_or_else(|| "could not start ssh".into()));
        }
        Ok(id)
    }

    /// Whether a program that ended with `code` was a connection that dropped.
    pub fn ssh_dropped(&self, chat: u64, code: Option<u32>) -> bool {
        is_drop(code) && self.remote_of(chat).is_some()
    }

    /// The pane says the connection is gone and schedules the next try.
    pub fn ssh_lost(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(chat) = self.chats.iter_mut().find(|chat| chat.id == id) else {
            return;
        };
        if chat.ssh.since.is_some_and(|since| since.elapsed() > STABLE) {
            chat.ssh.tries = 0;
        }
        let wait = reconnect_wait(chat.ssh.tries);
        chat.ssh.tries += 1;
        chat.ssh.waiting = true;
        chat.ssh.since = None;

        let line = format!(
            "\r\n\x1b[33m[ssh: no connection. Reconnecting in {}s. Press Enter to try now.]\
             \x1b[0m\r\n",
            wait.as_secs()
        );
        chat.feed(line.as_bytes());
        chat.last = "No connection, reconnecting".into();
        chat.status = Status::Ended;

        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |console, cx| {
                // Enter may have reconnected already.
                if console
                    .chats
                    .iter()
                    .any(|chat| chat.id == id && chat.ssh.waiting)
                {
                    console.reconnect(id, cx);
                }
            });
        })
        .detach();
    }

    /// Start ssh again in a pane whose connection is gone.
    pub fn reconnect(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(remote) = self.remote_of(id) else {
            return;
        };
        let Some(chat) = self.chats.iter().find(|chat| chat.id == id) else {
            return;
        };
        let folder = Some(chat.info.folder.clone()).filter(|folder| folder.is_dir());
        let folder = folder.unwrap_or_else(home_folder);
        let workspace = self.workspaces.iter().find(|w| w.chats().contains(&id));
        let env = self.pane_env(id, workspace.map_or(0, |w| w.id));

        let started = super::start_hidden_terminal(&self.ssh_command(&remote, id), &folder, &env);
        let chat = self.chats.iter_mut().find(|chat| chat.id == id);
        let Some(chat) = chat else {
            return;
        };

        match started {
            Ok((hidden, output)) => {
                resize_like(&hidden, chat);
                chat.hidden = hidden;
                chat.ssh.waiting = false;
                chat.ssh.since = Some(Instant::now());
                chat.status = Status::Ready;
                chat.last = "".into();
                self.watch_chat(id, output, cx);
            }
            Err(problem) => {
                chat.feed(format!("\r\n[ssh: {problem}]\r\n").as_bytes());
                self.ssh_lost(id, cx);
            }
        }
        cx.notify();
    }

    /// Enter in a pane that waits to reconnect does it now. True when the key was used.
    pub fn reconnect_on_key(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) -> bool {
        let waiting = self.chats.iter().find(|chat| Some(chat.id) == self.focused);
        let waiting = waiting.is_some_and(|chat| chat.ssh.waiting);
        if !waiting || keystroke.key != "enter" {
            return false;
        }
        if let Some(id) = self.focused {
            self.reconnect(id, cx);
        }
        true
    }

    /// Copy dropped files to the host of an SSH pane, in the folder its shell reported.
    /// The answer comes back as a notice on that pane.
    pub fn upload(
        &mut self,
        id: u64,
        paths: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let remote = self.remote_of(id).ok_or("this pane is not on a host")?;
        let chat = self.chats.iter().find(|chat| chat.id == id);
        let dir = chat.and_then(|chat| chat.ssh.dir.clone());

        cx.spawn(async move |this, cx| {
            let sent = cx
                .background_executor()
                .spawn(async move { copy_files(&remote, dir.as_deref(), &paths) })
                .await;
            let _ = this.update(cx, |console, cx| {
                let (title, body) = match sent {
                    Ok(done) => ("Uploaded", done),
                    Err(why) => ("Upload failed", why),
                };
                console.notify_chat(id, title.into(), body);
                cx.notify();
            });
        })
        .detach();
        Ok(())
    }

    /// The JSON method `workspace.ssh`: `args` are the words of `Remote::parse`.
    pub fn ssh_call(&mut self, params: &Value, cx: &mut Context<Self>) -> Result<Value, String> {
        let words: Vec<String> = params["args"]
            .as_array()
            .map(|words| {
                words
                    .iter()
                    .filter_map(|w| w.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let name = params.get("name").and_then(Value::as_str).map(String::from);

        let id = self.open_ssh_workspace(Remote::parse(&words)?, name, cx)?;
        Ok(json!({ "workspace": id }))
    }
}

/// Give a new connection the size of the screen it will fill, as `fit` does for the first.
pub(crate) fn resize_like(hidden: &Hidden, chat: &super::LiveChat) {
    let cols = chat.terminal.cols().unwrap_or(super::COLS);
    let rows = chat.terminal.rows().unwrap_or(super::ROWS);
    let _ = hidden.pty.resize(PtySize {
        rows,
        cols,
        ..Default::default()
    });
}

/// Whether a program that ended with this exit code was a connection that dropped.
pub fn is_drop(code: Option<u32>) -> bool {
    code == Some(LOST)
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::process::Command;
    use std::str::FromStr;

    use async_channel::Receiver;

    use super::super::Ring;
    use super::*;

    fn words(text: &str) -> Vec<String> {
        text.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn a_host_with_port_and_key_reads_and_comes_back() {
        let remote = Remote::parse(&words("me@lab.local -p 2222 -i C:/keys/id")).unwrap();
        assert_eq!(remote.target, "me@lab.local");
        assert_eq!(remote.port, Some(2222));
        assert_eq!(Remote::parse(&remote.to_words()), Ok(remote.clone()));

        let ssh = remote.ssh_words();
        assert!(ssh.contains(&"ServerAliveInterval=15".to_string()));
        assert_eq!(ssh.last().unwrap(), "me@lab.local");
    }

    #[test]
    fn bad_hosts_are_refused() {
        for bad in [
            "",
            "-oProxyCommand=x",
            "a b;c",
            "host -p x",
            "host -p",
            "a@b extra",
        ] {
            assert!(Remote::parse(&words(bad)).is_err(), "{bad}");
        }
        assert!(Remote::parse(&["x\ny".into()]).is_err());
        assert!(Remote::parse(&words("[::1]")).is_ok());
    }

    #[test]
    fn the_browser_tunnel_is_a_quiet_socks_proxy_to_the_host() {
        let remote = Remote::parse(&["me@box".to_string(), "-p".into(), "2222".into()]).unwrap();
        let args = remote.tunnel_args(5555);
        assert_eq!(&args[..3], ["-N", "-D", "127.0.0.1:5555"]);
        assert!(args.windows(2).any(|pair| pair == ["-o", "BatchMode=yes"]));
        assert!(
            args.windows(2)
                .any(|pair| pair == ["-o", "ExitOnForwardFailure=yes"])
        );
        assert!(args.windows(2).any(|pair| pair == ["-p", "2222"]));
        assert_eq!(args.last().map(String::as_str), Some("me@box"));
    }

    #[test]
    fn scp_goes_to_the_reported_folder_or_home() {
        let remote = Remote::parse(&words("me@lab -p 22")).unwrap();
        let args = remote.scp_args("a.txt", Some("/home/me/My Folder/"));
        assert_eq!(args.last().unwrap(), "me@lab:/home/me/My Folder/");
        assert!(args.windows(2).any(|pair| pair == ["-P", "22"]));
        assert!(args.contains(&"BatchMode=yes".to_string()));

        assert_eq!(remote.scp_args("-x", None)[args.len() - 2], "./-x");
        assert_eq!(remote.scp_args("a", None).last().unwrap(), "me@lab:");
    }

    #[test]
    fn waits_grow_and_stop_at_thirty_seconds() {
        let waits: Vec<u64> = (0..7).map(|n| reconnect_wait(n).as_secs()).collect();
        assert_eq!(waits, [2, 4, 8, 16, 30, 30, 30]);
    }

    #[test]
    fn only_code_255_is_a_dropped_connection() {
        assert!(is_drop(Some(255)));
        assert!(!is_drop(Some(0)));
        assert!(!is_drop(None));
    }

    #[test]
    fn the_remote_folder_comes_from_osc_7() {
        assert_eq!(
            remote_dir("file://box/home/me/My%20Dir"),
            Some("/home/me/My Dir".into())
        );
        assert_eq!(remote_dir("file://box/a%0Ab"), None);
        assert_eq!(remote_dir("https://box/home"), None);
    }

    /// What a program prints until it ends, and the code it ended with.
    fn run_to_the_end(hidden: &mut Hidden, output: &Receiver<Ring>) -> (String, Option<u32>) {
        let mut text = Vec::new();
        let mut code = None;
        let mut end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            match output.try_recv() {
                Ok(Ring::Output(bytes)) => {
                    // ConPTY asks where the cursor is and waits for the answer.
                    if bytes.windows(4).any(|part| part == b"\x1b[6n") {
                        let _ = hidden.writer.write_all(b"\x1b[1;1R");
                    }
                    text.extend(bytes);
                }
                // The last lines can still arrive just after the program ends.
                Ok(Ring::Ended(ended)) => {
                    code = ended;
                    end = end.min(Instant::now() + Duration::from_millis(500));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        (String::from_utf8_lossy(&text).into_owned(), code)
    }

    /// A fake ssh that prints the three notification escapes a remote program can send, then
    /// ends with 255 like a dropped connection. The bytes go through a pane started with the
    /// ssh words, and come out as notices with no ssh-specific code.
    #[test]
    fn remote_notifications_arrive_through_an_ssh_pane() {
        let root = std::env::temp_dir().join(format!("aic-fake-ssh-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let script = "$e=[char]27;$b=[char]7;\
            [Console]::Out.Write(\"${e}]777;notify;Build;All green${b}\");\
            [Console]::Out.Write(\"${e}]99;;Tests passed${e}\\\");\
            [Console]::Out.Write(\"${e}]9;Done${b}\");exit 255";
        std::fs::write(root.join("fake.ps1"), script).unwrap();
        let shim = "@echo off\r\npwsh -NoProfile -File \"%~dp0fake.ps1\"\r\n\
                    exit /b %errorlevel%\r\n";
        std::fs::write(root.join("fake-ssh.cmd"), shim).unwrap();

        let remote = Remote::parse(&words("me@lab")).unwrap();
        let mut ssh = remote.ssh_words();
        ssh[0] = root.join("fake-ssh.cmd").display().to_string();
        let (mut hidden, output) = super::super::start_hidden_terminal(&ssh, &root, &[]).unwrap();
        let (text, code) = run_to_the_end(&mut hidden, &output);
        assert_eq!(code, Some(255), "{text:?}");

        let mut scan = super::super::OscScan::new();
        let titles: Vec<String> = scan
            .scan(text.as_bytes())
            .into_iter()
            .map(|notice| format!("{}|{}", notice.title, notice.body))
            .collect();
        assert_eq!(
            titles,
            ["Build|All green", "Tests passed|", "|Done"],
            "{text:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn base64_matches_the_standard_examples() {
        for (plain, coded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
        ] {
            assert_eq!(base64(plain.as_bytes()), coded, "{plain}");
        }
        assert_eq!(base64(&[0xfb, 0xff, 0xfe]), "+//+");

        // And back, including text that is not ASCII.
        for plain in ["", "f", "fo", "foo", "foob", "Build \u{2713} done"] {
            assert_eq!(unbase64(&base64(plain.as_bytes())).as_deref(), Some(plain));
        }
        assert_eq!(unbase64("not base64!"), None);
    }

    #[test]
    fn a_kitty_notice_may_be_base64() {
        let mut scan = super::super::OscScan::new();
        let heard = scan.scan(b"\x1b]99;e=1;QnVpbGQ=\x1b\\\x1b]99;e=1:p=body;ZG9uZQ==\x1b\\");
        let words: Vec<String> = heard
            .into_iter()
            .map(|n| format!("{}|{}", n.title, n.body))
            .collect();
        assert_eq!(words, ["Build|", "|done"]);
    }

    #[test]
    fn a_pane_with_a_relay_opens_the_tunnel_and_installs_the_helper() {
        let remote = Remote::parse(&words("me@lab -p 2222")).unwrap();
        let relay = Relay::new(3, 1, 51234, "ab12", 0);
        let ssh = remote.ssh_words_with(Some(&relay));

        // The tunnel, a terminal for the remote command, the host, then the command.
        let at = ssh.iter().position(|word| word == "-R").unwrap();
        assert_eq!(
            ssh[at + 1],
            format!("{}:127.0.0.1:51234", relay.remote_port)
        );
        assert!(ssh.contains(&"-t".to_string()));
        assert_eq!(ssh[ssh.len() - 2], "me@lab");

        // No quote or line break in it: Windows would mangle a quote on the way to ssh.
        let command = ssh.last().unwrap();
        assert!(!command.contains(['"', '\'', '\n']), "{command}");
        assert!(command.contains("export AICONSOLE_CHAT=3 "), "{command}");
        assert!(command.contains(&format!("AICONSOLE_REMOTE_PORT={}", relay.remote_port)));
        assert!(command.ends_with("exec $SHELL -l"), "{command}");
        // A fake ssh run through cmd.exe, and some real hosts, cap a command line near 8 KB.
        assert!(command.len() < 7000, "{}", command.len());

        // Without a relay the words are what they were.
        assert_eq!(remote.ssh_words_with(None), remote.ssh_words());
        assert!(!remote.ssh_words().contains(&"-R".to_string()));
    }

    #[test]
    fn each_pane_and_each_reconnect_gets_its_own_host_port() {
        let port = |chat, salt| Relay::new(chat, 1, 1, "t", salt).remote_port;
        assert_ne!(port(1, 0), port(2, 0));
        let other_window = Relay::new(1, 2, 1, "t", 0).remote_port;
        assert_ne!(port(1, 0), other_window, "two windows, one chat id");
        assert_ne!(port(1, 0), port(1, 1));
        for chat in [0, 1, 999, 123_456] {
            assert!((RELAY_BASE..RELAY_BASE + 1000).contains(&port(chat, 5)));
        }
    }

    #[test]
    fn the_host_hooks_name_every_event() {
        let hooks: Value = serde_json::from_str(&host_hooks()).unwrap();
        for event in crate::CLAUDE_EVENTS {
            let command = hooks["hooks"][event][0]["hooks"][0]["command"]
                .as_str()
                .unwrap();
            assert!(command.contains("aiconsole\" hook"), "{event}: {command}");
        }
    }

    #[test]
    fn only_a_notify_with_the_relay_token_is_a_relayed_notice() {
        let line = |token: &str, method: &str| {
            let params = json!({ "chat": 7, "title": "Build", "subtitle": "ci", "body": "ok" });
            json!({ "id": 1, "token": token, "method": method, "params": params }).to_string()
        };

        let (chat, news) = relayed_notice(&line("relay", "notify"), "relay", &|_| true).unwrap();
        assert_eq!(chat, 7);
        assert_eq!(notice_in(&news), Some(("Build".into(), "ci: ok".into())));

        // The app's own token, a guess, another method and an empty relay token are all out.
        let any = |_| true;
        assert_eq!(relayed_notice(&line("main", "notify"), "relay", &any), None);
        assert_eq!(
            relayed_notice(&line("relay", "pane.send"), "relay", &any),
            None
        );
        assert_eq!(relayed_notice(&line("", "notify"), "", &any), None);
        assert_eq!(relayed_notice("{broken", "relay", &any), None);

        // A chat that is not on a host is out, whatever the token.
        assert_eq!(
            relayed_notice(&line("relay", "notify"), "relay", &|_| false),
            None
        );

        // Ordinary hook news is not a notice.
        assert_eq!(notice_in(r#"{"hook_event_name":"Stop"}"#), None);
    }

    #[test]
    fn the_same_notice_twice_in_ten_seconds_is_heard_once() {
        let mut cooled = Cooldown::default();
        let start = Instant::now();
        assert!(!cooled.repeated("lab", "a", start));
        assert!(cooled.repeated("lab", "a", start + Duration::from_secs(3)));
        // Other words, another host, or a long enough wait are not repeats.
        assert!(!cooled.repeated("lab", "b", start + Duration::from_secs(4)));
        assert!(!cooled.repeated("box", "b", start + Duration::from_secs(4)));
        assert!(!cooled.repeated("lab", "b", start + Duration::from_secs(20)));
    }

    /// bash from Git for Windows, which the helper needs (WSL's bash would be a different
    /// computer). None when it is not installed.
    fn git_bash() -> Option<PathBuf> {
        let files = [
            "C:/Program Files/Git/bin/bash.exe",
            "C:/Program Files (x86)/Git/bin/bash.exe",
        ];
        files.iter().map(PathBuf::from).find(|file| file.is_file())
    }

    /// Wait for `count` pieces of hook news to arrive, in any order.
    fn news_arrives(news: &Receiver<(u64, String)>, count: usize) -> Vec<(u64, String)> {
        let end = Instant::now() + Duration::from_secs(15);
        let mut heard = Vec::new();
        while heard.len() < count && Instant::now() < end {
            match news.try_recv() {
                Ok(one) => heard.push(one),
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        heard
    }

    /// The host is faked on this PC: a script that stands for ssh runs the command the pane
    /// sends, as the host's shell would, with HOME in a scratch folder and the tunnel's host
    /// port set to the app's own. The helper it installs then talks to the real listener.
    #[test]
    fn the_host_helper_reaches_the_app() {
        let Some(bash) = git_bash() else {
            eprintln!("skipped: Git for Windows' bash is not installed");
            return;
        };
        let root = std::env::temp_dir().join(format!("aic-fake-host-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (home, bin, out) = (root.join("home"), root.join("bin"), root.join("out"));
        for folder in [&home, &bin, &out] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let fwd = |path: &Path| path.display().to_string().replace('\\', "/");

        // The tools on the host, and what its shell does once it starts.
        for tool in ["claude", "codex"] {
            std::fs::write(bin.join(tool), "#!/bin/sh\necho \"$@\"\n").unwrap();
        }
        let shell = "#!/bin/sh\n\
            aiconsole notify --title Build --body 'All \"green\" \\ ok'\n\
            printf '{\"hook_event_name\":\"Stop\",\"last_assistant_message\":\"done\"}' | aiconsole hook\n\
            claude hello > \"$OUT/claude.txt\"\n\
            codex hello > \"$OUT/codex.txt\"\n";
        std::fs::write(root.join("shell.sh"), shell).unwrap();
        let fake = "#!/bin/bash\nprintf '%s\\n' \"$@\" > \"$OUT/ssh-args.txt\"\n\
                    exec bash -c \"${@: -1}\"\n";
        std::fs::write(root.join("fake-ssh.sh"), fake).unwrap();

        // The real listener, with a relay token the host is given.
        let (port, news, _calls) =
            super::super::listen_with_relay("the-main-token", "the-relay-token", hosts(&[7]))
                .unwrap();
        let mut relay = Relay::new(7, 1, port, "the-relay-token", 0);
        relay.remote_port = port;

        let remote = Remote::parse(&words("me@lab")).unwrap();
        let ssh = remote.ssh_words_with(Some(&relay));
        let path = format!(
            "{}:{}",
            fwd(&bin),
            std::env::var("PATH").unwrap_or_default()
        );
        let done = Command::new(&bash)
            .arg(fwd(&root.join("fake-ssh.sh")))
            .args(&ssh[1..])
            .env("HOME", fwd(&home))
            .env("SHELL", fwd(&root.join("shell.sh")))
            .env("OUT", fwd(&out))
            .env("PATH", path)
            .output()
            .unwrap();
        assert!(
            done.status.success(),
            "{}",
            String::from_utf8_lossy(&done.stderr)
        );

        // The notice arrives with its quotes and backslash intact, and the hook with its chat.
        let heard = news_arrives(&news, 2);
        assert_eq!(heard.len(), 2, "{heard:?}");
        assert!(heard.iter().all(|(chat, _)| *chat == 7));
        let notice = heard.iter().find_map(|(_, json)| notice_in(json));
        assert_eq!(notice, Some(("Build".into(), "All \"green\" \\ ok".into())));
        assert!(
            heard
                .iter()
                .any(|(_, json)| json.contains("last_assistant_message")),
            "{heard:?}"
        );

        // claude and codex ran with the hook settings the helper wrote.
        // (bash writes HOME its own way, as /tmp/... for the scratch folder, so only the
        // part under it is compared.)
        let claude = std::fs::read_to_string(out.join("claude.txt")).unwrap();
        assert!(claude.starts_with("--settings "), "{claude}");
        assert!(
            claude
                .trim()
                .ends_with("/home/.aiconsole/claude-hooks.json hello"),
            "{claude}"
        );
        let codex = std::fs::read_to_string(out.join("codex.txt")).unwrap();
        assert!(codex.starts_with("-c notify=['"), "{codex}");
        assert!(
            codex
                .trim()
                .ends_with("/home/.aiconsole/bin/aiconsole','hook'] hello"),
            "{codex}"
        );
        let settings = std::fs::read_to_string(home.join(".aiconsole/claude-hooks.json")).unwrap();
        assert!(Value::from_str(&settings).is_ok());

        // The tunnel the pane asked ssh for is in the arguments the fake saw.
        let args = std::fs::read_to_string(out.join("ssh-args.txt")).unwrap();
        assert!(args.contains(&format!("{port}:127.0.0.1:{port}")), "{args}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_listener_drops_hook_news_with_a_wrong_token() {
        let (port, news, _calls) =
            super::super::listen_with_relay("main", "relay", hosts(&[7])).unwrap();
        for first in ["7 guess\n", "7 relay\n", "7 main\n"] {
            let mut tell = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            let _ = write!(tell, "{first}{{\"hook_event_name\":\"Stop\"}}");
        }
        // Two of the three arrive; the guess does not.
        assert_eq!(news_arrives(&news, 3).len(), 2);
    }

    fn hosts(chats: &[u64]) -> RelayChats {
        std::sync::Arc::new(Mutex::new(chats.iter().copied().collect()))
    }

    #[test]
    fn the_relay_token_opens_news_only_for_a_chat_that_has_a_host() {
        let (port, news, _calls) =
            super::super::listen_with_relay("main", "relay", hosts(&[7])).unwrap();
        // Chat 8 is a local pane: the relay token must not speak for it. The app's own
        // token still does.
        for first in ["8 relay\n", "7 relay\n", "8 main\n"] {
            let mut tell = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            let _ = write!(tell, "{first}{{\"hook_event_name\":\"Stop\"}}");
        }
        let heard: Vec<u64> = news_arrives(&news, 3)
            .iter()
            .map(|(chat, _)| *chat)
            .collect();
        assert_eq!(heard.len(), 2, "{heard:?}");
        assert!(heard.contains(&7) && heard.contains(&8));
    }
}
