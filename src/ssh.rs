// SSH workspaces (cmux's `cmux ssh user@host`).
//
// A workspace can belong to a host. Each of its panes runs Windows' own ssh.exe to that host,
// and a split or a new tab in it opens on the same host. Nothing runs on the remote side:
//
// 1. Notifications. OSC 777, 99 and 9 that a remote program prints travel through ssh as
//    plain output, so the same scanner as for a local pane turns them into notices. No
//    extra code; a test below feeds the bytes through a pane started the way ssh panes are.
// 2. Reconnect. ssh ends with code 255 when the connection fails or drops. The pane says so
//    and starts ssh again by itself after 2, 4, 8, 16 and then every 30 seconds, or at once
//    on Enter. Any other exit code (a normal logout) closes the pane, like a local shell.
// 3. Upload. Dropping files on an SSH pane copies each with scp.exe into the remote's
//    current folder. That folder is known only when the remote shell sends OSC 7 (a prompt
//    hook that prints the working folder); without it files land in the remote home folder.
//    scp has no shared connection on Windows, so it needs a key or an agent, never a
//    password prompt (BatchMode makes it fail fast instead of hanging).

use std::path::{Path, PathBuf};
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
        let mut remote = Self { target: String::new(), port: None, identity: None };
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
    pub fn ssh_words(&self) -> Vec<String> {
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
        words.push(self.target.clone());
        words
    }

    /// The arguments of one scp that copies `name` (a file in the folder scp starts in) into
    /// `dir` on the host, or the remote home folder when `dir` is None.
    pub fn scp_args(&self, name: &str, dir: Option<&str>) -> Vec<String> {
        let mut args = vec!["-q".into(), "-r".into(), "-o".into(), "BatchMode=yes".into()];
        if let Some(port) = self.port {
            args.extend(["-P".into(), port.to_string()]);
        }
        if let Some(file) = &self.identity {
            args.extend(["-i".into(), file.clone()]);
        }

        // A name that starts with a dash would pass for an option.
        let name = if name.starts_with('-') { format!("./{name}") } else { name.to_string() };
        let dir = dir.map(|dir| format!("{}/", dir.trim_end_matches('/'))).unwrap_or_default();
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
        let name = path.file_name().and_then(|name| name.to_str()).ok_or("odd file name")?;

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

impl AiConsole {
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
        self.workspaces.push(workspace);
        self.switch_to(self.workspaces.len() - 1);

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
                if console.chats.iter().any(|chat| chat.id == id && chat.ssh.waiting) {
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

        let started = super::start_hidden_terminal(&remote.ssh_words(), &folder, &env);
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
            .map(|words| words.iter().filter_map(|w| w.as_str().map(String::from)).collect())
            .unwrap_or_default();
        let name = params.get("name").and_then(Value::as_str).map(String::from);

        let id = self.open_ssh_workspace(Remote::parse(&words)?, name, cx)?;
        Ok(json!({ "workspace": id }))
    }
}

/// Give a new connection the size of the screen it will fill, as `fit` does for the first.
fn resize_like(hidden: &Hidden, chat: &super::LiveChat) {
    let cols = chat.terminal.cols().unwrap_or(super::COLS);
    let rows = chat.terminal.rows().unwrap_or(super::ROWS);
    let _ = hidden.pty.resize(PtySize { rows, cols, ..Default::default() });
}

/// Whether a program that ended with this exit code was a connection that dropped.
pub fn is_drop(code: Option<u32>) -> bool {
    code == Some(LOST)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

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
        for bad in ["", "-oProxyCommand=x", "a b;c", "host -p x", "host -p", "a@b extra"] {
            assert!(Remote::parse(&words(bad)).is_err(), "{bad}");
        }
        assert!(Remote::parse(&["x\ny".into()]).is_err());
        assert!(Remote::parse(&words("[::1]")).is_ok());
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
        assert_eq!(remote_dir("file://box/home/me/My%20Dir"), Some("/home/me/My Dir".into()));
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
        assert_eq!(titles, ["Build|All green", "Tests passed|", "|Done"], "{text:?}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
