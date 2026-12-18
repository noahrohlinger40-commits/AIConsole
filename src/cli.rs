// 14. Commands, the CLI and the shims
//
// Other programs drive the app over the same local port the hooks use. A connection whose
// first line starts with "{" is a command channel: one JSON line per request,
// {"id","method","params"}, answered by one line {"id","ok","result"} or {"id","ok":false,
// "error"}. `aiconsole list`, `aiconsole send` and the rest are the same requests typed on a
// command line. To add a command: one arm in `run_method`, one arm in `build_call`, and one
// in `render`.
//
// The shims (claude.cmd, codex.cmd) sit first on every pane's PATH, so a `claude` typed in a
// plain terminal still gets the hook settings.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use gpui::{Context, Keystroke};
use serde_json::{Value, json};

use super::{
    AiConsole, CLAUDE, CODEX, Dir, MAX_CHATS, Status, TOOLS, Tool, chat_command,
    settings_folder, shell_command, short,
};

/// A request from a connection, and where its answer goes.
pub struct Call {
    pub line: String,
    pub reply: mpsc::Sender<String>,
}

// 14.1 The command channel

/// Serve a connection whose first line is already read: answer each line until it closes.
/// Runs on its own thread, so a slow client never holds up the hooks.
pub fn serve(first: String, rest: BufReader<TcpStream>, calls: async_channel::Sender<Call>) {
    let mut rest = rest;
    let _ = rest.get_ref().set_read_timeout(Some(Duration::from_secs(600)));
    let mut line = first;

    loop {
        let (reply, answer) = mpsc::channel();
        if calls.send_blocking(Call { line, reply }).is_err() {
            return;
        }

        // The window thread may be busy for a moment; a stuck one gets an error, not a hang.
        let text = answer
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|_| failure(&Value::Null, "the app did not answer"));
        if writeln!(rest.get_mut(), "{text}").is_err() {
            return;
        }

        line = String::new();
        if !matches!(rest.read_line(&mut line), Ok(n) if n > 0) {
            return;
        }
    }
}

/// A new secret for this run of the app: 256 bits from the operating system's random
/// source, which std seeds every RandomState from. Without it any program on this PC could
/// type into the chats.
pub fn new_token() -> String {
    use std::hash::{BuildHasher, Hasher};

    (0..4)
        .map(|_| {
            let seed = std::collections::hash_map::RandomState::new();
            format!("{:016x}", seed.build_hasher().finish())
        })
        .collect()
}

/// Read one request line into its id, method and params.
pub fn parse_request(line: &str) -> Result<(Value, String, Value), (Value, String)> {
    let request: Value =
        serde_json::from_str(line).map_err(|err| (Value::Null, format!("not JSON: {err}")))?;
    let id = request.get("id").cloned().unwrap_or(Value::Null);

    let Some(method) = request.get("method").and_then(Value::as_str) else {
        return Err((id, "missing method".into()));
    };
    let params = request.get("params").cloned().unwrap_or_else(|| json!({}));

    Ok((id, method.to_string(), params))
}

/// The reply line for a request line, given what runs the method.
/// A request without this run's token is refused before anything runs.
fn answer(
    line: &str,
    token: &str,
    run: impl FnOnce(&str, &Value) -> Result<Value, String>,
) -> String {
    let sent = serde_json::from_str::<Value>(line).ok();
    let heard = sent.as_ref().and_then(|request| request.get("token")?.as_str());
    if sent.is_some() && heard != Some(token) {
        let id = sent.as_ref().and_then(|request| request.get("id")).cloned();
        return failure(&id.unwrap_or_default(), "missing or wrong token");
    }

    match parse_request(line) {
        Err((id, message)) => failure(&id, &message),
        Ok((id, method, params)) => match run(&method, &params) {
            Ok(result) => success(&id, result),
            Err(message) => failure(&id, &message),
        },
    }
}

fn failure(id: &Value, message: &str) -> String {
    json!({ "id": id, "ok": false, "error": message }).to_string()
}

fn success(id: &Value, result: Value) -> String {
    json!({ "id": id, "ok": true, "result": result }).to_string()
}

/// A parameter that must be there, as text.
fn text_param<'a>(params: &'a Value, name: &str) -> Result<&'a str, String> {
    params
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing param: {name}"))
}

/// The chat or workspace a request is about: a number, or a number in quotes.
fn number_param(params: &Value, name: &str) -> Result<u64, String> {
    let value = params.get(name).ok_or_else(|| format!("missing param: {name}"))?;

    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
        .ok_or_else(|| format!("param {name} must be a number"))
}

/// The status named on a command line, like "needs-you".
fn status_named(name: &str) -> Option<Status> {
    match name.to_lowercase().replace([' ', '_'], "-").as_str() {
        "ready" | "idle" => Some(Status::Ready),
        "working" | "running" => Some(Status::Working),
        "needs-you" | "needs-input" => Some(Status::NeedsYou),
        "done" => Some(Status::Done),
        _ => None,
    }
}

impl AiConsole {
    /// Answer one request on the window thread.
    pub fn api_call(&mut self, call: Call, cx: &mut Context<Self>) {
        let token = self.token.clone();
        let reply = answer(&call.line, &token, |method, params| {
            self.run_method(method, params, cx)
        });
        let _ = call.reply.send(reply);
        cx.notify();
    }

    /// The command table.
    fn run_method(
        &mut self,
        method: &str,
        params: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        match method {
            "system.ping" => Ok(json!({ "pong": true })),

            "chat.list" => Ok(self.chat_list()),

            "chat.new" => self.chat_new(params, cx),

            "chat.focus" => {
                let id = self.known_chat(params)?;
                self.focus_chat(id);
                Ok(json!({}))
            }

            "chat.close" => {
                let id = self.known_chat(params)?;
                self.close_chat(id, cx);
                Ok(json!({}))
            }

            "chat.send_text" => {
                let text = text_param(params, "text")?;
                self.chat_mut(params)?.paste(text);
                Ok(json!({}))
            }

            "chat.send_key" => {
                let name = text_param(params, "key")?;
                let mut keystroke =
                    Keystroke::parse(name).map_err(|_| format!("unknown key: {name}"))?;

                // A plain letter carries its own text, like a real key press does.
                let plain = !keystroke.modifiers.control && !keystroke.modifiers.alt;
                if plain && keystroke.key.chars().count() == 1 {
                    keystroke.key_char = Some(keystroke.key.clone());
                }
                self.chat_mut(params)?.send_key(&keystroke);
                Ok(json!({}))
            }

            "chat.read_screen" => {
                let chat = self.chat_mut(params)?;
                let rows: Vec<&str> = chat.screen.iter().map(|row| row.text.trim_end()).collect();
                let text = rows.join("\n");
                Ok(json!({ "text": text.trim_end() }))
            }

            "notify" => {
                let id = self.known_chat(params)?;
                let title = text_param(params, "title")?;
                let body = params.get("body").and_then(Value::as_str).unwrap_or_default();
                self.notify_chat(id, title.to_string(), body.to_string());
                Ok(json!({}))
            }

            "status.set" => {
                let text = text_param(params, "text")?;
                let state = params.get("state").and_then(Value::as_str);
                let chat = self.chat_mut(params)?;

                if let Some(state) = state {
                    chat.status =
                        status_named(state).ok_or_else(|| format!("unknown state: {state}"))?;
                }
                chat.last = short(text).into();
                Ok(json!({}))
            }

            "workspace.list" => Ok(self.workspace_list()),

            // A new workspace comes on screen with one terminal, like Ctrl+Shift+N.
            "workspace.new" => {
                let id = self.next_id;
                self.new_workspace(cx);
                Ok(json!({ "workspace": id }))
            }

            "workspace.select" => {
                let id = number_param(params, "workspace")?;
                let index = self.workspace_index(id);
                let index = index.ok_or_else(|| format!("no workspace {id}"))?;
                self.switch_to(index);
                Ok(json!({}))
            }

            // Tabs and equal splits (see 14.1b).
            "surface.list" | "pane.surfaces" | "surface.focus" | "surface.new" | "surface.close"
            | "surface.rename" | "surface.move" | "surface.reorder" | "surface.split"
            | "surface.drag_to_split" | "surface.send_text" | "surface.send_key"
            | "workspace.equalize" => self.surface_call(method, params, cx),

            _ => Err(format!("unknown method: {method}")),
        }
    }

    fn known_chat(&self, params: &Value) -> Result<u64, String> {
        let id = number_param(params, "chat")?;
        if self.chats.iter().any(|chat| chat.id == id) {
            return Ok(id);
        }
        Err(format!("no chat {id}"))
    }

    fn chat_mut(&mut self, params: &Value) -> Result<&mut super::LiveChat, String> {
        let id = self.known_chat(params)?;
        self.chats
            .iter_mut()
            .find(|chat| chat.id == id)
            .ok_or_else(|| format!("no chat {id}"))
    }

    fn chat_list(&self) -> Value {
        let chats = self.chats.iter().map(|chat| {
            json!({
                "id": chat.id,
                "name": chat.label().as_ref(),
                "folder": chat.info.folder.display().to_string(),
                "status": chat.status.label(),
                "focused": self.focused == Some(chat.id),
            })
        });
        Value::Array(chats.collect())
    }

    fn workspace_list(&self) -> Value {
        let rows = self.workspaces.iter().enumerate().map(|(index, workspace)| {
            json!({
                "id": workspace.id,
                "name": workspace.title().as_ref(),
                "folder": workspace.folder.display().to_string(),
                "active": index == self.active,
                "panes": workspace.panes(),
                "unread": self.unread_in(workspace),
            })
        });
        Value::Array(rows.collect())
    }

    /// A new chat in the workspace on screen: a model starts Claude or Codex, a command
    /// starts that program, and neither starts a plain terminal, as + Terminal does
    /// (where a typed `claude` goes through the shim).
    fn chat_new(&mut self, params: &Value, cx: &mut Context<Self>) -> Result<Value, String> {
        let folder = PathBuf::from(text_param(params, "folder")?);
        let model = params.get("model").and_then(Value::as_str);
        let command = params.get("command").and_then(Value::as_str);
        let id = self.next_id;

        if self.workspaces[self.active].panes().len() >= MAX_CHATS {
            return Err(format!("this workspace already has {MAX_CHATS} panes"));
        }

        if let Some(model) = model {
            let (tool, name) = TOOLS
                .iter()
                .find_map(|tool| {
                    let name = tool.models.iter().find(|name| name.eq_ignore_ascii_case(model));
                    name.map(|name| (*tool, *name))
                })
                .ok_or_else(|| format!("unknown model: {model}"))?;
            self.start_chat(folder, tool, name, cx);
        } else {
            let (words, label) = match command {
                Some(command) => {
                    let words = command.split_whitespace().map(String::from).collect();
                    (words, "Terminal")
                }
                None => shell_command(),
            };
            let name = super::folder_name(&folder).into();
            if let Some(chat) = self.open_box(&words, &folder, name, label, None, cx) {
                chat.shown = true;
            }
        }

        if self.next_id == id {
            let why = self.problem.as_ref().map(ToString::to_string);
            return Err(why.unwrap_or_else(|| "could not start the chat".into()));
        }
        Ok(json!({ "chat": id }))
    }
}

// 14.1b Tabs (cmux's surfaces)
//
// A surface is a tab in a pane (see 8d), named by its chat's id. Left off, `surface_id` is
// the tab that has the keys. A pane is named by any tab in it, as workspace.list names each
// pane by the tab it shows.

/// A parameter that was given and isn't null.
fn given<'a>(params: &'a Value, name: &str) -> Option<&'a Value> {
    params.get(name).filter(|value| !value.is_null())
}

/// "left", "right", "up" or "down".
fn direction(params: &Value) -> Result<Dir, String> {
    match text_param(params, "direction")? {
        "left" => Ok(Dir::Left),
        "right" => Ok(Dir::Right),
        "up" => Ok(Dir::Up),
        "down" => Ok(Dir::Down),
        other => Err(format!("unknown direction: {other}")),
    }
}

impl AiConsole {
    fn surface_call(
        &mut self,
        method: &str,
        params: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        match method {
            "surface.list" => {
                let index = match given(params, "workspace") {
                    Some(_) => {
                        let id = number_param(params, "workspace")?;
                        self.workspace_index(id).ok_or_else(|| format!("no workspace {id}"))?
                    }
                    None => self.active,
                };
                Ok(self.surface_rows(self.workspaces[index].chats()))
            }

            "pane.surfaces" => {
                let pane = self.surface_param(params, "pane")?;
                let (index, _) = self.place_of(pane)?;
                Ok(self.surface_rows(self.workspaces[index].tabs_of(pane)))
            }

            "surface.focus" => {
                let id = self.surface_param(params, "surface_id")?;
                self.focus_chat(id);
                Ok(json!({}))
            }

            // A plain terminal as a new tab, like Ctrl+Shift+T in that pane.
            "surface.new" => {
                let pane = self.surface_param(params, "pane")?;
                self.focus_chat(pane);
                let id = self.next_id;
                self.new_tab(cx);
                self.started(id)
            }

            "surface.close" => {
                let id = self.surface_param(params, "surface_id")?;
                self.close_chat(id, cx);
                Ok(json!({}))
            }

            // An empty title gives the tab back its terminal's title.
            "surface.rename" => {
                let id = self.surface_param(params, "surface_id")?;
                let title = text_param(params, "title")?;
                self.rename_tab(id, title.trim());
                Ok(json!({}))
            }

            "surface.move" => {
                let id = self.surface_param(params, "surface_id")?;
                let pane = self.surface_param(params, "pane")?;
                let before = match given(params, "before") {
                    Some(_) => Some(number_param(params, "before")?),
                    None => None,
                };
                let (index, _) = self.place_of(id)?;
                if !self.workspaces[index].move_tab(id, pane, before) {
                    return Err("it can't move there".into());
                }
                self.focus_chat(id);
                Ok(json!({}))
            }

            "surface.reorder" => {
                let id = self.surface_param(params, "surface_id")?;
                let to = usize::try_from(number_param(params, "index")?).unwrap_or(usize::MAX);
                let (index, _) = self.place_of(id)?;
                if !self.workspaces[index].reorder_tab(id, to) {
                    return Err("its pane has no other tabs".into());
                }
                Ok(json!({}))
            }

            // A new terminal in a new pane beside this surface's pane.
            "surface.split" => {
                let id = self.surface_param(params, "surface_id")?;
                let dir = direction(params)?;
                self.focus_chat(id);
                let new = self.next_id;
                self.open_terminal(Some(dir.across()), cx);

                // A split puts the new pane right or below; left and up swap the two.
                if self.next_id != new && !dir.forward() {
                    self.workspaces[self.active].layout.swap(id, new);
                }
                self.started(new)
            }

            // Move a tab out into a new pane beside `pane` (its own pane when left off).
            "surface.drag_to_split" => {
                let id = self.surface_param(params, "surface_id")?;
                let pane = match given(params, "pane") {
                    Some(_) => self.surface_param(params, "pane")?,
                    None => id,
                };
                let dir = direction(params)?;
                let (index, _) = self.place_of(id)?;
                if !self.workspaces[index].split_tab(id, pane, dir) {
                    return Err("it can't split off there".into());
                }
                self.focus_chat(id);
                Ok(json!({}))
            }

            // chat.send_text and chat.send_key, with the surface for the chat.
            "surface.send_text" | "surface.send_key" => {
                let id = self.surface_param(params, "surface_id")?;
                let mut params = params.as_object().cloned().unwrap_or_default();
                params.insert("chat".into(), json!(id));
                let method = method.replace("surface.", "chat.");
                self.run_method(&method, &Value::Object(params), cx)
            }

            "workspace.equalize" => {
                let index = match given(params, "workspace") {
                    Some(_) => {
                        let id = number_param(params, "workspace")?;
                        self.workspace_index(id).ok_or_else(|| format!("no workspace {id}"))?
                    }
                    None => self.active,
                };
                self.workspaces[index].equalize();
                Ok(json!({}))
            }

            _ => Err(format!("unknown method: {method}")),
        }
    }

    /// The surface a parameter names, or the one that has the keys when it is left off.
    fn surface_param(&self, params: &Value, name: &str) -> Result<u64, String> {
        let id = match given(params, name) {
            Some(_) => number_param(params, name)?,
            None => self.focused.ok_or("no surface has the keys")?,
        };
        self.place_of(id).map(|_| id)
    }

    /// The workspace (by its place in the list) and the pane (by its shown tab) of a surface.
    fn place_of(&self, id: u64) -> Result<(usize, u64), String> {
        self.workspaces
            .iter()
            .enumerate()
            .find_map(|(index, workspace)| Some((index, workspace.shown_of(id)?)))
            .ok_or_else(|| format!("no surface {id}"))
    }

    /// The answer to a request that opened a terminal with this id, or why it didn't open.
    fn started(&self, id: u64) -> Result<Value, String> {
        if self.next_id == id {
            let why = self.problem.as_ref().map(ToString::to_string);
            return Err(why.unwrap_or_else(|| "could not start the terminal".into()));
        }
        Ok(json!({ "surface": id }))
    }

    /// One row per surface: its id, name, pane, place among the pane's tabs, and state.
    fn surface_rows(&self, ids: Vec<u64>) -> Value {
        let rows = ids.into_iter().filter_map(|id| {
            let chat = self.chats.iter().find(|chat| chat.id == id)?;
            let (index, pane) = self.place_of(id).ok()?;
            let tabs = self.workspaces[index].tabs_of(id);

            Some(json!({
                "id": id,
                "title": chat.label().as_ref(),
                "workspace": self.workspaces[index].id,
                "pane": pane,
                "index": tabs.iter().position(|&tab| tab == id),
                "shown": pane == id,
                "focused": self.focused == Some(id),
                "unread": chat.unread,
            }))
        });
        Value::Array(rows.collect())
    }
}

// 14.2 Port files

/// Where an app records its port: <settings>\ports\<process id>.txt.
fn ports_folder(settings: &Path) -> PathBuf {
    settings.join("ports")
}

/// Record this app's port and token (two lines) so a CLI run outside it can find the app.
/// The file is in the person's own settings folder, which other users can't read.
pub fn write_port_file(settings: &Path, port: u16, token: &str) -> std::io::Result<()> {
    let folder = ports_folder(settings);
    std::fs::create_dir_all(&folder)?;
    let file = folder.join(format!("{}.txt", std::process::id()));
    std::fs::write(file, format!("{port}\n{token}"))
}

pub fn remove_port_file(settings: &Path) {
    let file = ports_folder(settings).join(format!("{}.txt", std::process::id()));
    let _ = std::fs::remove_file(file);
}

/// The port and token to use: the pane's own AICONSOLE_PORT and AICONSOLE_TOKEN, else the
/// newest recorded port that still answers. A file left by a crashed app is deleted when
/// it doesn't.
fn find_port(settings: &Path) -> Result<(u16, String), String> {
    let port = std::env::var("AICONSOLE_PORT").ok().and_then(|port| port.parse().ok());
    if let (Some(port), Ok(token)) = (port, std::env::var("AICONSOLE_TOKEN")) {
        return Ok((port, token));
    }

    let mut files: Vec<_> = std::fs::read_dir(ports_folder(settings))
        .map(|dir| dir.flatten().collect())
        .unwrap_or_default();
    files.sort_by_key(|file| file.metadata().and_then(|meta| meta.modified()).ok());

    for file in files.iter().rev() {
        let text = std::fs::read_to_string(file.path()).unwrap_or_default();
        let mut lines = text.lines();
        let port = lines.next().and_then(|port| port.trim().parse::<u16>().ok());
        let token = lines.next().unwrap_or_default().trim().to_string();

        let alive = port.filter(|&port| connect(port).is_ok()).map(|port| (port, token));
        match alive {
            Some(port) => return Ok(port),
            None => {
                let _ = std::fs::remove_file(file.path());
            }
        }
    }
    Err("AIConsole is not running".into())
}

fn connect(port: u16) -> std::io::Result<TcpStream> {
    let address = ([127, 0, 0, 1], port).into();
    TcpStream::connect_timeout(&address, Duration::from_secs(2))
}

// 14.3 The command line

/// The words that mean "run a command", not "open the window".
pub fn is_command(word: &str) -> bool {
    COMMANDS.contains(&word) || SURFACE_COMMANDS.contains(&word)
}

const COMMANDS: [&str; 13] = [
    "ping", "list", "new", "focus", "close", "send", "send-key", "read-screen", "notify",
    "set-status", "list-workspaces", "new-workspace", "select-workspace",
];

/// Turn a command line into a method and its params. `chat` is the pane's own chat,
/// used when --chat is left off.
pub fn build_call(
    args: &[String],
    chat: Option<&str>,
    folder: &str,
) -> Result<(&'static str, Value, bool), String> {
    let Some((command, rest)) = args.split_first() else {
        return Err("no command".into());
    };

    // `--name value` pairs, `--json` alone, and everything else is a plain word.
    let mut flags = serde_json::Map::new();
    let mut words: Vec<&str> = Vec::new();
    let mut want_json = false;
    let mut rest = rest.iter();
    while let Some(arg) = rest.next() {
        match arg.strip_prefix("--") {
            Some("json") => want_json = true,
            Some(name) => {
                let value = rest.next().ok_or_else(|| format!("--{name} needs a value"))?;
                flags.insert(name.to_string(), json!(value));
            }
            None => words.push(arg),
        }
    }
    let flag = |name: &str| flags.get(name).cloned();
    let target = || {
        flag("chat")
            .or_else(|| flag("surface"))
            .or_else(|| chat.map(|chat| json!(chat)))
            .ok_or_else(|| "which chat? use --chat N".to_string())
    };
    let said = words.join(" ");

    let (method, params) = match command.as_str() {
        "ping" => ("system.ping", json!({})),
        "list" => ("chat.list", json!({})),
        "new" => {
            let folder = flag("folder").unwrap_or_else(|| json!(folder));
            let model = flag("model");
            let params = json!({ "folder": folder, "model": model, "command": flag("command") });
            ("chat.new", params)
        }
        "focus" => ("chat.focus", json!({ "chat": target()? })),
        "close" => ("chat.close", json!({ "chat": target()? })),
        "send" => ("chat.send_text", json!({ "chat": target()?, "text": said })),
        "send-key" => ("chat.send_key", json!({ "chat": target()?, "key": said })),
        "read-screen" => ("chat.read_screen", json!({ "chat": target()? })),
        "notify" => {
            let title = flag("title").unwrap_or_else(|| json!(said));
            let params = json!({ "chat": target()?, "title": title, "body": flag("body") });
            ("notify", params)
        }
        "set-status" => {
            let params = json!({ "chat": target()?, "text": said, "state": flag("state") });
            ("status.set", params)
        }
        "list-workspaces" => ("workspace.list", json!({})),
        "new-workspace" => ("workspace.new", json!({})),
        // `select-workspace 3` or `select-workspace --workspace 3`.
        "select-workspace" => {
            let workspace = flag("workspace").or_else(|| words.first().map(|word| json!(word)));
            let workspace = workspace.ok_or("which workspace? use --workspace N")?;
            ("workspace.select", json!({ "workspace": workspace }))
        }
        other if SURFACE_COMMANDS.contains(&other) => {
            surface_command(other, &flags, &words, chat)?
        }
        other => return Err(format!("unknown command: {other}")),
    };
    Ok((method, params, want_json))
}

/// cmux's commands for tabs (surfaces) and equal splits.
const SURFACE_COMMANDS: [&str; 11] = [
    "list-panels", "list-pane-surfaces", "focus-panel", "new-surface", "close-surface",
    "rename-tab", "move-surface", "reorder-surface", "new-split", "drag-surface-to-split",
    "equalize-splits",
];

/// A tab command's method and params. A surface left off is the pane's own (`chat`), else
/// the app takes the one that has the keys. A plain word fills the one value a command needs.
fn surface_command(
    command: &str,
    flags: &serde_json::Map<String, Value>,
    words: &[&str],
    chat: Option<&str>,
) -> Result<(&'static str, Value), String> {
    let flag = |name: &str| flags.get(name).cloned();
    let word = || words.first().map(|word| json!(word));
    let surface = flag("surface").or_else(|| chat.map(|chat| json!(chat)));
    let needed = |value: Option<Value>, what: &str| value.ok_or(format!("which {what}"));

    let call = match command {
        "list-panels" => ("surface.list", json!({ "workspace": flag("workspace") })),
        "list-pane-surfaces" => ("pane.surfaces", json!({ "pane": flag("pane") })),
        "focus-panel" => {
            let panel = flag("panel").or_else(|| flag("surface")).or_else(word);
            ("surface.focus", json!({ "surface_id": needed(panel, "panel? use --panel N")? }))
        }
        "new-surface" => ("surface.new", json!({ "pane": flag("pane") })),
        "close-surface" => ("surface.close", json!({ "surface_id": surface })),
        "rename-tab" => {
            let title = flag("title").unwrap_or_else(|| json!(words.join(" ")));
            ("surface.rename", json!({ "surface_id": surface, "title": title }))
        }
        "move-surface" => {
            let pane = needed(flag("pane").or_else(word), "pane? use --pane N")?;
            let params = json!({ "surface_id": surface, "pane": pane, "before": flag("before") });
            ("surface.move", params)
        }
        "reorder-surface" => {
            let index = needed(flag("index").or_else(word), "place? use --index N")?;
            ("surface.reorder", json!({ "surface_id": surface, "index": index }))
        }
        "new-split" => {
            let direction = needed(word(), "direction? left, right, up or down")?;
            ("surface.split", json!({ "surface_id": surface, "direction": direction }))
        }
        "drag-surface-to-split" => {
            let direction = needed(word(), "direction? left, right, up or down")?;
            let params = json!({ "surface_id": surface, "pane": flag("pane"),
                "direction": direction });
            ("surface.drag_to_split", params)
        }
        "equalize-splits" => ("workspace.equalize", json!({ "workspace": flag("workspace") })),
        other => return Err(format!("unknown command: {other}")),
    };
    Ok(call)
}

/// A result as plain text for the person at the console.
pub fn render(method: &str, result: &Value) -> String {
    match method {
        "system.ping" => "pong".into(),
        "chat.new" => format!("chat {}", result["chat"]),
        "chat.read_screen" => result["text"].as_str().unwrap_or_default().to_string(),
        "chat.list" => {
            let rows = result.as_array().map(Vec::as_slice).unwrap_or_default();
            let lines: Vec<String> = rows
                .iter()
                .map(|chat| {
                    let mark = if chat["focused"] == true { "*" } else { " " };
                    let field = |name: &str| chat[name].as_str().unwrap_or_default().to_string();
                    let id = &chat["id"];
                    let (name, status, folder) = (field("name"), field("status"), field("folder"));
                    format!("{mark} {id}  {name}  {status}  {folder}")
                })
                .collect();
            lines.join("\n")
        }
        "workspace.new" => format!("workspace {}", result["workspace"]),
        "surface.new" | "surface.split" => format!("surface {}", result["surface"]),
        "surface.list" | "pane.surfaces" => {
            let rows = result.as_array().map(Vec::as_slice).unwrap_or_default();
            let lines: Vec<String> = rows
                .iter()
                .map(|tab| {
                    let mark = if tab["focused"] == true { "*" } else { " " };
                    let title = tab["title"].as_str().unwrap_or_default();
                    let place = tab["index"].as_u64().unwrap_or_default() + 1;
                    let hidden = if tab["shown"] == true { "" } else { " (hidden)" };
                    let (id, pane, unread) = (&tab["id"], &tab["pane"], &tab["unread"]);
                    let tab = format!("tab {place}{hidden}");
                    format!("{mark} {id}  {title}  pane {pane}  {tab}  {unread} unread")
                })
                .collect();
            lines.join("\n")
        }
        "workspace.list" => {
            let rows = result.as_array().map(Vec::as_slice).unwrap_or_default();
            let lines: Vec<String> = rows
                .iter()
                .map(|workspace| {
                    let mark = if workspace["active"] == true { "*" } else { " " };
                    let id = &workspace["id"];
                    let name = workspace["name"].as_str().unwrap_or_default();
                    let folder = workspace["folder"].as_str().unwrap_or_default();
                    let panes = workspace["panes"].as_array().map_or(0, Vec::len);
                    let unread = &workspace["unread"];
                    format!("{mark} {id}  {name}  {panes} panes  {unread} unread  {folder}")
                })
                .collect();
            lines.join("\n")
        }
        _ => "ok".into(),
    }
}

/// Send one request and read the answer line.
fn ask(port: u16, token: &str, method: &str, params: &Value) -> Result<Value, String> {
    let mut stream = connect(port).map_err(|err| format!("could not reach the app: {err}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));

    let request = json!({ "id": 1, "token": token, "method": method, "params": params });
    writeln!(stream, "{request}").map_err(|err| err.to_string())?;

    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).map_err(|err| err.to_string())?;
    let answer: Value = serde_json::from_str(&line).map_err(|_| "no answer from the app")?;

    if answer["ok"] == true {
        return Ok(answer["result"].clone());
    }
    Err(answer["error"].as_str().unwrap_or("the app refused").to_string())
}

/// Run a command line. Returns the exit code.
pub fn run(args: &[String]) -> i32 {
    let (mut out, mut err) = outputs();
    let chat = std::env::var("AICONSOLE_CHAT").ok();
    let folder = std::env::current_dir().unwrap_or_default().display().to_string();

    let outcome = build_call(args, chat.as_deref(), &folder).and_then(|(method, params, json)| {
        let (port, token) = find_port(&settings_folder())?;
        let result = ask(port, &token, method, &params)?;

        Ok(if json { result.to_string() } else { render(method, &result) })
    });

    match outcome {
        Ok(text) => {
            let _ = writeln!(out, "{text}");
            0
        }
        Err(message) => {
            let _ = writeln!(err, "aiconsole: {message}");
            1
        }
    }
}

/// Where to print. The release app has no console of its own, so it borrows the one it
/// was started from; with output redirected there is nothing to borrow.
fn outputs() -> (Box<dyn Write>, Box<dyn Write>) {
    #[cfg(windows)]
    {
        use windows::Win32::System::Console::{
            ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE,
        };

        let has_output = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }
            .is_ok_and(|handle| !handle.is_invalid() && !handle.0.is_null());

        if !has_output && unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_ok() {
            let console = std::fs::OpenOptions::new().write(true).open("CONOUT$");
            if let Ok(console) = console {
                let twin = console.try_clone();
                if let Ok(twin) = twin {
                    return (Box::new(console), Box::new(twin));
                }
            }
        }
    }
    (Box::new(std::io::stdout()), Box::new(std::io::stderr()))
}

// 14.4 Shims

/// The folder that goes first on every pane's PATH.
pub fn shim_folder(settings: &Path) -> PathBuf {
    settings.join("bin")
}

/// A shim that finds the real program further down PATH (never itself) and runs it with
/// the hook settings added. `call` lets it run an .exe or an npm .cmd alike.
pub fn shim_text(tool: Tool, app: &str) -> String {
    // The words after "program --flag model" are the hook settings chat_command adds.
    let hook_args: Vec<String> = chat_command(None, tool, "", app)
        .into_iter()
        .skip(3)
        .map(|word| format!("\"{word}\""))
        .collect();
    let program = tool.program;

    let lines = [
        "@echo off".to_string(),
        format!("rem AIConsole shim: runs the real {program} with the hook settings added."),
        "setlocal".to_string(),
        "set \"REAL=\"".to_string(),
        format!("for /f \"delims=\" %%F in ('where {program} 2^>nul') do ("),
        "  if not defined REAL if /i not \"%%~dpF\"==\"%~dp0\" (".to_string(),
        "    for %%X in (.exe .cmd .bat .com) do if /i \"%%~xF\"==\"%%X\" set \"REAL=%%F\"".into(),
        "  )".to_string(),
        ")".to_string(),
        "if not defined REAL (".to_string(),
        format!("  echo aiconsole: could not find the real {program} on PATH 1>&2"),
        "  exit /b 9009".to_string(),
        ")".to_string(),
        format!("call \"%REAL%\" {} %*", hook_args.join(" ")),
        "exit /b %ERRORLEVEL%".to_string(),
    ];
    lines.join("\r\n") + "\r\n"
}

/// `aiconsole` typed in a pane waits for the app's answer, which a console shell won't do
/// for a program without a console.
fn cli_shim_text(app: &str) -> String {
    let app = app.replace('/', "\\");
    format!("@echo off\r\nstart \"\" /wait /b \"{app}\" %*\r\nexit /b %ERRORLEVEL%\r\n")
}

/// Write claude.cmd, codex.cmd and aiconsole.cmd, fresh at every start so they name
/// this copy of the app.
pub fn write_shims(folder: &Path, app: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)?;

    for tool in [CLAUDE, CODEX] {
        let file = folder.join(format!("{}.cmd", tool.program));
        std::fs::write(file, shim_text(tool, app))?;
    }
    std::fs::write(folder.join("aiconsole.cmd"), cli_shim_text(app))
}

// 14.5 Tests

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::printed;
    use crate::{fresh_path, listen_for_hooks, start_hidden_terminal};

    /// A stand-in for the window's command table: ping works, a chat needs its number.
    fn fake_table(method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "system.ping" => Ok(json!({ "pong": true })),
            "chat.send_text" => {
                let chat = number_param(params, "chat")?;
                let text = text_param(params, "text")?;
                Ok(json!({ "chat": chat, "text": text }))
            }
            _ => Err(format!("unknown method: {method}")),
        }
    }

    const TOKEN: &str = "s3cret";

    /// A request line with the right token added.
    fn signed(line: &str) -> String {
        match line.strip_prefix('{') {
            Some(rest) => format!("{{\"token\":\"{TOKEN}\",{rest}"),
            None => line.to_string(),
        }
    }

    fn reply(line: &str) -> Value {
        serde_json::from_str(&answer(&signed(line), TOKEN, fake_table)).unwrap()
    }

    #[test]
    fn a_missing_or_wrong_token_is_refused() {
        let ran = std::cell::Cell::new(false);
        let table = |method: &str, params: &Value| {
            ran.set(true);
            fake_table(method, params)
        };
        let ping = r#"{"id":9,"method":"system.ping"}"#;
        let wrong = r#"{"id":9,"token":"guess","method":"system.ping"}"#;
        let number = r#"{"id":9,"token":5,"method":"system.ping"}"#;

        for line in [ping, wrong, number] {
            let said: Value = serde_json::from_str(&answer(line, TOKEN, table)).unwrap();
            assert_eq!(said["ok"], false, "{line}");
            assert_eq!(said["error"], "missing or wrong token", "{line}");
            assert_eq!(said["id"], 9);
        }
        assert!(!ran.get(), "a refused request must not run anything");

        // The right one runs, and two runs never share a token.
        let right = signed(ping);
        assert!(answer(&right, TOKEN, fake_table).contains("pong"));
        assert_ne!(new_token(), new_token());
        assert_eq!(new_token().len(), 64);
    }

    #[test]
    fn requests_are_answered_or_refused() {
        let ok = reply(r#"{"id":5,"method":"system.ping"}"#);
        assert_eq!((ok["id"].clone(), ok["ok"].clone()), (json!(5), json!(true)));
        assert_eq!(ok["result"]["pong"], true);

        // The chat can be a number or a number in quotes.
        let send = r#"{"id":1,"method":"chat.send_text","params":{"chat":"3","text":"dir"}}"#;
        let sent = reply(send);
        assert_eq!(sent["result"], json!({ "chat": 3, "text": "dir" }));

        // Each refusal says why, and keeps the request's id when it has one.
        let unknown = reply(r#"{"id":2,"method":"nope"}"#);
        assert_eq!((unknown["ok"].clone(), unknown["id"].clone()), (json!(false), json!(2)));
        assert_eq!(unknown["error"], "unknown method: nope");

        let missing = reply(r#"{"id":3,"method":"chat.send_text","params":{"chat":1}}"#);
        assert_eq!(missing["error"], "missing param: text");
        let no_chat = reply(r#"{"id":4,"method":"chat.send_text","params":{"text":"x"}}"#);
        assert_eq!(no_chat["error"], "missing param: chat");

        let no_method = reply(r#"{"id":6}"#);
        assert_eq!(no_method["error"], "missing method");
        let junk = reply("not json");
        assert_eq!(junk["ok"], false);
        assert_eq!(junk["id"], Value::Null);
    }

    #[test]
    fn command_lines_become_requests() {
        let line = |text: &str| -> Vec<String> { text.split(' ').map(String::from).collect() };
        let build = |text: &str, chat: Option<&str>| build_call(&line(text), chat, r"C:\here");

        let (method, params, json) = build("send --chat 3 dir /w", None).unwrap();
        assert_eq!((method, json), ("chat.send_text", false));
        assert_eq!(params, json!({ "chat": "3", "text": "dir /w" }));

        // A pane's own chat is the default, and --json asks for raw output.
        let (method, params, json) = build("send-key enter --json", Some("7")).unwrap();
        assert_eq!((method, json), ("chat.send_key", true));
        assert_eq!(params, json!({ "chat": "7", "key": "enter" }));

        let (_, params, _) = build("notify --title T --body B", Some("2")).unwrap();
        assert_eq!(params, json!({ "chat": "2", "title": "T", "body": "B" }));

        // New defaults to the folder the command was typed in.
        let (_, params, _) = build("new", None).unwrap();
        assert_eq!(params["folder"], r"C:\here");

        assert_eq!(build("send hi", None).unwrap_err(), "which chat? use --chat N");
        assert_eq!(build("focus --chat", None).unwrap_err(), "--chat needs a value");
        assert!(is_command("read-screen") && !is_command("notifyy"));

        // Workspaces: listed, made, and picked by a plain number or --workspace.
        assert_eq!(build("list-workspaces", None).unwrap().0, "workspace.list");
        assert_eq!(build("new-workspace", None).unwrap().0, "workspace.new");
        let (method, params, _) = build("select-workspace 4", None).unwrap();
        assert_eq!((method, params), ("workspace.select", json!({ "workspace": "4" })));
        let (_, params, _) = build("select-workspace --workspace 5", None).unwrap();
        assert_eq!(params, json!({ "workspace": "5" }));
        let missing = build("select-workspace", None).unwrap_err();
        assert_eq!(missing, "which workspace? use --workspace N");
        assert!(is_command("select-workspace"));
    }

    #[test]
    fn tab_commands_become_requests() {
        let line = |text: &str| -> Vec<String> { text.split(' ').map(String::from).collect() };
        let build = |text: &str, chat: Option<&str>| build_call(&line(text), chat, r"C:\here");

        // cmux's names. A surface left off is the pane's own, else the one with the keys.
        let (method, params, _) = build("list-panels", None).unwrap();
        assert_eq!((method, params), ("surface.list", json!({ "workspace": null })));
        let (method, params, _) = build("focus-panel --panel 4", None).unwrap();
        assert_eq!((method, params), ("surface.focus", json!({ "surface_id": "4" })));
        let (method, params, _) = build("rename-tab --title build", Some("7")).unwrap();
        assert_eq!(params, json!({ "surface_id": "7", "title": "build" }));
        assert_eq!(method, "surface.rename");
        let (_, params, _) = build("close-surface", None).unwrap();
        assert_eq!(params, json!({ "surface_id": null }));

        let (method, params, _) = build("move-surface --surface 5 --pane 2", None).unwrap();
        let want = json!({ "surface_id": "5", "pane": "2", "before": null });
        assert_eq!((method, params), ("surface.move", want));
        let (_, params, _) = build("reorder-surface 0", Some("3")).unwrap();
        assert_eq!(params, json!({ "surface_id": "3", "index": "0" }));
        let (method, params, _) = build("new-split left", Some("3")).unwrap();
        let want = json!({ "surface_id": "3", "direction": "left" });
        assert_eq!((method, params), ("surface.split", want));
        assert_eq!(build("equalize-splits", None).unwrap().0, "workspace.equalize");
        assert_eq!(build("new-surface", None).unwrap().0, "surface.new");

        // `send --surface` reaches the same chat as --chat.
        let (_, params, _) = build("send --surface 6 ls", None).unwrap();
        assert_eq!(params, json!({ "chat": "6", "text": "ls" }));

        assert_eq!(build("move-surface", None).unwrap_err(), "which pane? use --pane N");
        assert!(is_command("list-pane-surfaces") && is_command("drag-surface-to-split"));
    }

    #[test]
    fn tab_lists_read_as_plain_text() {
        let tabs = json!([
            { "id": 4, "title": "build", "pane": 4, "index": 0, "shown": true,
              "focused": true, "unread": 0 },
            { "id": 9, "title": "tests", "pane": 4, "index": 1, "shown": false,
              "focused": false, "unread": 2 },
        ]);
        let text = render("pane.surfaces", &tabs);
        let first = "* 4  build  pane 4  tab 1  0 unread";
        let want = format!("{first}\n  9  tests  pane 4  tab 2 (hidden)  2 unread");
        assert_eq!(text, want);
        assert_eq!(render("surface.new", &json!({ "surface": 12 })), "surface 12");
    }

    #[test]
    fn results_read_as_plain_text() {
        let chats = json!([
            { "id": 0, "name": "Notes", "folder": r"C:\b", "status": "Working", "focused": true },
            { "id": 1, "name": "Geo", "folder": r"C:\g", "status": "Ready", "focused": false },
        ]);
        let text = render("chat.list", &chats);
        assert_eq!(text, "* 0  Notes  Working  C:\\b\n  1  Geo  Ready  C:\\g");
        assert_eq!(render("chat.read_screen", &json!({ "text": "hi" })), "hi");

        let workspaces = json!([
            { "id": 0, "name": "merge", "folder": r"C:\m", "active": false, "panes": [1, 2],
              "unread": 1 },
            { "id": 3, "name": "Notes", "folder": r"C:\b", "active": true, "panes": [4],
              "unread": 0 },
        ]);
        let text = render("workspace.list", &workspaces);
        let want = "  0  merge  2 panes  1 unread  C:\\m\n* 3  Notes  1 panes  0 unread  C:\\b";
        assert_eq!(text, want);
        assert_eq!(render("workspace.new", &json!({ "workspace": 7 })), "workspace 7");
    }

    #[test]
    fn port_files_are_found_and_stale_ones_dropped() {
        let settings = std::env::temp_dir().join(format!("aic-ports-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&settings);

        // A dead app's file (nothing listens on that port) is deleted, not used.
        let stale = ports_folder(&settings).join("99999.txt");
        std::fs::create_dir_all(ports_folder(&settings)).unwrap();
        let closed = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let gone = closed.local_addr().unwrap().port();
        drop(closed);
        std::fs::write(&stale, gone.to_string()).unwrap();
        assert!(find_port(&settings).is_err());
        assert!(!stale.exists());

        // A live listener's file is found.
        let (port, ..) = listen_for_hooks().unwrap();
        write_port_file(&settings, port, "tok").unwrap();
        assert_eq!(find_port(&settings), Ok((port, "tok".to_string())));

        remove_port_file(&settings);
        let _ = std::fs::remove_dir_all(&settings);
    }

    #[test]
    fn commands_reach_the_app_over_tcp() {
        let (port, news, calls) = listen_for_hooks().unwrap();

        // The window's side: answer each request the way the table does.
        std::thread::spawn(move || {
            while let Ok(call) = calls.recv_blocking() {
                let _ = call.reply.send(answer(&call.line, TOKEN, fake_table));
            }
        });

        // Two requests on one connection, as `ask` and scripts send them.
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        writeln!(stream, "{}", signed(r#"{"id":1,"method":"system.ping"}"#)).unwrap();
        writeln!(stream, "{}", signed(r#"{"id":2,"method":"bogus"}"#)).unwrap();
        writeln!(stream, r#"{{"id":3,"method":"system.ping"}}"#).unwrap();
        let mut lines = BufReader::new(stream).lines();
        let first: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        let second: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(first, json!({ "id": 1, "ok": true, "result": { "pong": true } }));
        assert_eq!(second["error"], "unknown method: bogus");
        let third: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(third["error"], "missing or wrong token");

        // The same listener still takes a hook afterwards.
        let mut hook = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(hook, "4\n{{\"hook_event_name\":\"Stop\"}}").unwrap();
        drop(hook);
        assert_eq!(news.recv_blocking().unwrap().0, 4);

        // And the CLI's own client gets the same answer.
        let ping = ask(port, TOKEN, "system.ping", &json!({}));
        assert_eq!(ping, Ok(json!({ "pong": true })));
        let nope = ask(port, TOKEN, "nope", &json!({}));
        assert_eq!(nope, Err("unknown method: nope".to_string()));
        let guess = ask(port, "guess", "system.ping", &json!({}));
        assert_eq!(guess, Err("missing or wrong token".to_string()));
    }

    #[test]
    fn shims_carry_the_hook_settings() {
        let app = "C:/Apps/aiconsole.exe";

        let claude = shim_text(CLAUDE, app);
        assert!(claude.contains("where claude"), "{claude}");
        assert!(claude.contains(r#""--settings" ""#), "{claude}");
        assert!(claude.contains(r#"claude-hooks.json" %*"#), "{claude}");

        let codex = shim_text(CODEX, app);
        let notify = r#"call "%REAL%" "-c" "notify=['C:/Apps/aiconsole.exe','notify']" %*"#;
        assert!(codex.contains(notify), "{codex}");
    }

    #[test]
    fn a_typed_claude_gets_the_hooks() {
        let root = std::env::temp_dir().join(format!("aic-typed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (bin, real) = (root.join("bin"), root.join("real tools"));
        std::fs::create_dir_all(&real).unwrap();

        // The shim under test, and a stand-in for the real claude further down PATH.
        write_shims(&bin, "C:/Apps/aiconsole.exe").unwrap();
        let fake = "@echo off\r\necho REAL[%~1][%~2][%~3]\r\n";
        std::fs::write(real.join("claude.cmd"), fake).unwrap();

        // A pane's PATH: the shims first, then the real one, then Windows' own.
        let mut dirs = vec![bin.clone(), real];
        dirs.extend(std::env::split_paths(&fresh_path().unwrap()));
        let path = std::env::join_paths(dirs).unwrap().to_string_lossy().into_owned();
        let env = [("PATH", path)];

        let words = ["cmd.exe", "/c", "claude", "hello"].map(String::from);
        let (mut hidden, output) = start_hidden_terminal(&words, &root, &env).unwrap();
        let text = printed(&mut hidden, &output);
        assert!(text.contains("REAL[--settings]"), "{text}");
        assert!(text.contains(r#"claude-hooks.json][hello]"#), "{text}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
