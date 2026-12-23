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
use std::time::{Duration, Instant};

use gpui::{Context, Div, Keystroke, div, prelude::*, px, relative, rgb};
use serde_json::{Value, json};

use super::agentcli;
use super::browser::{self, Later};
use super::cmds;
use super::{
    AiConsole, CLAUDE, CODEX, Dir, MAX_CHATS, Node, Status, TOOLS, Tool, chat_command,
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
    let mut line = first;

    loop {
        let (reply, answer) = mpsc::channel();
        if calls.send_blocking(Call { line, reply }).is_err() {
            return;
        }

        // The window thread may be busy for a moment; a stuck one gets an error, not a hang.
        // A browser command may wait up to a minute for its page (see 20.7).
        let text = answer
            .recv_timeout(Duration::from_secs(60))
            .unwrap_or_else(|_| failure(&Value::Null, "the app did not answer"));
        if writeln!(rest.get_mut(), "{text}").is_err() {
            return;
        }

        // A client may idle between requests, but each line is capped in size.
        match super::read_line_within(&mut rest, Duration::from_secs(600)) {
            Some(next) => line = next,
            None => return,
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
    let heard = sent
        .as_ref()
        .and_then(|request| request.get("token")?.as_str());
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

pub(crate) fn failure(id: &Value, message: &str) -> String {
    json!({ "id": id, "ok": false, "error": message }).to_string()
}

pub(crate) fn success(id: &Value, result: Value) -> String {
    json!({ "id": id, "ok": true, "result": result }).to_string()
}

/// A parameter that must be there, as text.
pub(crate) fn text_param<'a>(params: &'a Value, name: &str) -> Result<&'a str, String> {
    params
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing param: {name}"))
}

/// The chat or workspace a request is about: a number, or a number in quotes.
pub(crate) fn number_param(params: &Value, name: &str) -> Result<u64, String> {
    let value = params
        .get(name)
        .ok_or_else(|| format!("missing param: {name}"))?;

    // cmux names things like "surface:3"; the number after the colon is the id here.
    let plain = |text: &str| text.rsplit(':').next().unwrap_or(text).trim().parse().ok();
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(plain))
        .ok_or_else(|| format!("param {name} must be a number"))
}

/// The status named on a command line, like "needs-you".
fn status_named(name: &str) -> Option<Status> {
    match name.to_lowercase().replace([' ', '_'], "-").as_str() {
        "ready" => Some(Status::Ready),
        "idle" => Some(Status::Idle),
        "working" | "running" => Some(Status::Working),
        "needs-you" | "needs-input" => Some(Status::NeedsYou),
        "done" => Some(Status::Done),
        "error" => Some(Status::Error),
        _ => None,
    }
}

impl AiConsole {
    /// Answer one request on the window thread.
    pub fn api_call(&mut self, call: Call, cx: &mut Context<Self>) {
        let token = self.token.clone();

        // A browser command may answer later, when its page does (see 20.7).
        let id = parse_request(&call.line)
            .map(|(id, ..)| id)
            .unwrap_or_default();
        let mut later = Some(Later {
            id,
            reply: call.reply.clone(),
        });

        let reply = answer(&call.line, &token, |method, params| {
            if let Some(name) = method.strip_prefix("browser.") {
                return self.browser_method(name, params, &mut later, cx);
            }
            let (method, params) = normalize(method, params);
            self.run_method(&method, &params, cx)
        });
        if later.is_some() {
            let _ = call.reply.send(reply);
        }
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

            // cmux's send types the text; here both go through the paste path, which
            // brackets it only when the program asked for that.
            "chat.send_text" | "chat.paste" => {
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
                let mut rows: Vec<String> = if params["scrollback"] == true {
                    chat.history_lines()
                } else {
                    chat.screen
                        .iter()
                        .map(|row| row.text.trim_end().to_string())
                        .collect()
                };
                let text = last_lines(&mut rows, params.get("lines"));
                Ok(json!({ "text": text }))
            }

            "notify" => {
                let id = self.known_chat(params)?;
                let title = text_param(params, "title")?;
                let body = params
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let subtitle = params
                    .get("subtitle")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let body = match subtitle.is_empty() {
                    true => body.to_string(),
                    false => format!("{subtitle}: {body}"),
                };
                self.notify_chat(id, title.to_string(), body);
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
            // With a `folder`, the workspace opens in it (cmux's Open folder).
            "workspace.new" => {
                let id = self.next_id;
                match given(params, "folder") {
                    Some(_) => {
                        let folder = PathBuf::from(text_param(params, "folder")?);
                        if !folder.is_dir() {
                            return Err(format!("not a folder: {}", folder.display()));
                        }
                        self.new_workspace_at(folder, cx);
                    }
                    None => self.new_workspace(cx),
                }
                Ok(json!({ "workspace": id }))
            }

            // A workspace whose panes run ssh to a host, and a file copied to it (see ssh.rs).
            "workspace.ssh" => self.ssh_call(params, cx),

            // A file's preview or a folder's git diff, as a new tab (see 28).
            "preview.open" | "diff.open" => self.panel_call(method, params, cx),

            // A picture drawn in a terminal by kitty graphics (see 27).
            "chat.image" => {
                let path = text_param(params, "path")?;
                let side = |name: &str| {
                    number_param(params, name)
                        .ok()
                        .map(|n| n.clamp(1, 500) as u32)
                };
                let (cols, rows) = (side("cols"), side("rows"));
                let chat = self.chat_mut(params)?;
                let (bytes, id) = chat.inline_images.picture(Path::new(path), cols, rows)?;
                chat.feed(&bytes);

                // The command prints this many lines, so the shell lands below the picture.
                let lines = chat.reader.pics.rows_of(id).unwrap_or(1);
                Ok(json!({ "rows": lines }))
            }

            "chat.upload" => {
                let id = self.known_chat(params)?;
                let file = text_param(params, "path")?;
                self.upload(id, vec![PathBuf::from(file)], cx)?;
                Ok(json!({}))
            }

            "workspace.select" => {
                let id = number_param(params, "workspace")?;
                let index = self.workspace_index(id);
                let index = index.ok_or_else(|| format!("no workspace {id}"))?;
                self.switch_to(index);
                Ok(json!({}))
            }

            // Tabs and equal splits (see 14.1b).
            "surface.list"
            | "pane.surfaces"
            | "surface.new"
            | "surface.rename"
            | "surface.move"
            | "surface.reorder"
            | "surface.drag_to_split"
            | "workspace.equalize" => self.surface_call(method, params, cx),

            // Workspace groups (see groups.rs).
            group if group.starts_with("workspace_group.") => self.group_call(group, params, cx),

            // Panes between workspaces (see sidebar.rs).
            pane if matches!(pane, "pane.break" | "pane.join" | "pane.swap") => {
                self.pane_call(pane, params)
            }

            // Agent messages, sessions, forks and resume bindings (see 35). Agent sleep and
            // wake are cmds.rs's (see 33).
            agent if agentcli::METHODS.contains(&agent) => self.agent_method(agent, params, cx),

            // tmux and zellij sessions as workspaces (see 43).
            mux if mux.starts_with("mux.") => self.mux_method(mux, params, cx),

            // Windows, the URL scheme and full screen (see 22).
            window if window.starts_with("window.") => self.window_method(window, params, cx),

            _ => self.cmux_method(method, params, cx),
        }
    }

    pub(crate) fn known_chat(&self, params: &Value) -> Result<u64, String> {
        let id = number_param(params, "chat")?;
        let is_pane = self.chats.iter().any(|chat| chat.id == id)
            || self.web.get(id).is_some()
            || self.panels.get(id).is_some();
        if is_pane {
            return Ok(id);
        }
        Err(format!("no chat {id}"))
    }

    pub(crate) fn chat_mut(&mut self, params: &Value) -> Result<&mut super::LiveChat, String> {
        let id = self.known_chat(params)?;
        self.chats
            .iter_mut()
            .find(|chat| chat.id == id)
            .ok_or_else(|| format!("no chat {id}"))
    }

    /// Every terminal, then every browser.
    fn chat_list(&self) -> Value {
        let ids = self.chats.iter().map(|chat| chat.id);
        let ids = ids.chain(self.web.list.iter().map(|browser| browser.id));
        let ids = ids.chain(self.panels.list.iter().map(|panel| panel.id));
        let rows = ids.filter_map(|id| {
            let mut row = self.pane_json(id)?;
            row["workspace"] = json!(self.workspace_of(id).map(|at| self.workspaces[at].id));
            Some(row)
        });
        Value::Array(rows.collect())
    }

    fn workspace_list(&self) -> Value {
        Value::Array(
            (0..self.workspaces.len())
                .map(|index| self.workspace_json(index))
                .collect(),
        )
    }

    /// A new chat in the workspace on screen: a model starts Claude or Codex, a command
    /// starts that program, and neither starts a plain terminal, as + Terminal does
    /// (where a typed `claude` goes through the shim).
    pub(crate) fn chat_new(
        &mut self,
        params: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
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
                    let name = tool
                        .models
                        .iter()
                        .find(|name| name.eq_ignore_ascii_case(model));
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
// A surface is a tab in a pane (see 8d), named by its chat's id, so the chat methods
// (focus, close, send, read-screen, flash, the sidebar) take a surface, and normalize turns
// cmux's surface.focus and the like into them. A pane is named by any tab in it, and is
// listed by the tab it shows. Left off, the surface is the tab that has the keys.

/// A parameter that was given and isn't null.
pub(crate) fn given<'a>(params: &'a Value, name: &str) -> Option<&'a Value> {
    params.get(name).filter(|value| !value.is_null())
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
                let index = self.workspace_at(params)?;
                Ok(self.surface_rows(self.workspaces[index].chats()))
            }

            "pane.surfaces" => {
                let (index, pane) = self.place_of(self.pane_param(params)?)?;
                Ok(self.surface_rows(self.workspaces[index].tabs_of(pane)))
            }

            // A plain terminal as a new tab, like Ctrl+Shift+T in that pane, or with cmux's
            // `--type browser` a page (see 20).
            "surface.new" => {
                let pane = self.pane_param(params)?;
                self.focus_chat(pane);
                if given(params, "type").and_then(Value::as_str) == Some("browser") {
                    let url = params.get("url").and_then(Value::as_str);
                    let url = url.and_then(browser::address_for).unwrap_or_default();
                    return Ok(json!({ "surface": self.open_browser_tab(&url)? }));
                }
                let made = self.new_tab(cx);
                Ok(json!({ "surface": self.started(made)? }))
            }

            // An empty title gives the tab back its terminal's title.
            "surface.rename" => {
                let id = self.surface_param(params, "chat")?;
                let title = text_param(params, "title")?;
                self.rename_tab(id, title.trim());
                Ok(json!({}))
            }

            "surface.move" => {
                let id = self.surface_param(params, "chat")?;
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
                let id = self.surface_param(params, "chat")?;
                let to = usize::try_from(number_param(params, "index")?).unwrap_or(usize::MAX);
                let (index, _) = self.place_of(id)?;
                if !self.workspaces[index].reorder_tab(id, to) {
                    return Err("its pane has no other tabs".into());
                }
                Ok(json!({}))
            }

            // Move a tab out into a new pane beside `pane` (its own pane when left off).
            "surface.drag_to_split" => {
                let id = self.surface_param(params, "chat")?;
                let pane = match given(params, "pane") {
                    Some(_) => self.surface_param(params, "pane")?,
                    None => id,
                };
                let dir = direction_named(text_param(params, "direction")?)?;
                let (index, _) = self.place_of(id)?;
                if !self.workspaces[index].split_tab(id, pane, dir) {
                    return Err("it can't split off there".into());
                }
                self.focus_chat(id);
                Ok(json!({}))
            }

            "workspace.equalize" => {
                let index = self.workspace_at(params)?;
                self.workspaces[index].equalize();
                Ok(json!({}))
            }

            _ => Err(format!("unknown method: {method}")),
        }
    }

    /// The surface a parameter names, or the one that has the keys when it is left off.
    pub(crate) fn surface_param(&self, params: &Value, name: &str) -> Result<u64, String> {
        let id = match given(params, name) {
            Some(_) => number_param(params, name)?,
            None => self.focused.ok_or("no surface has the keys")?,
        };
        self.place_of(id).map(|_| id)
    }

    /// The pane a request names by any of its tabs: `pane`, else `chat`, else the one that
    /// has the keys.
    pub(crate) fn pane_param(&self, params: &Value) -> Result<u64, String> {
        let name = if given(params, "pane").is_some() {
            "pane"
        } else {
            "chat"
        };
        self.surface_param(params, name)
    }

    /// The workspace (by its place in the list) and the pane (by its shown tab) of a surface.
    pub(crate) fn place_of(&self, id: u64) -> Result<(usize, u64), String> {
        self.workspaces
            .iter()
            .enumerate()
            .find_map(|(index, workspace)| Some((index, workspace.shown_of(id)?)))
            .ok_or_else(|| format!("no surface {id}"))
    }

    /// The id of a terminal a request opened, or why it didn't open.
    pub(crate) fn started(&self, made: Option<u64>) -> Result<u64, String> {
        let why = self.problem.as_ref().map(ToString::to_string);
        made.ok_or_else(|| why.unwrap_or_else(|| "could not start the terminal".into()))
    }

    /// One row per surface: its id, name, pane, place among the pane's tabs, and state.
    fn surface_rows(&self, ids: Vec<u64>) -> Value {
        let rows = ids.into_iter().filter_map(|id| {
            let row = self.pane_json(id)?;
            let (index, pane) = self.place_of(id).ok()?;
            let tabs = self.workspaces[index].tabs_of(id);

            Some(json!({
                "id": id,
                "kind": row["kind"],
                "title": row["name"],
                "workspace": self.workspaces[index].id,
                "pane": pane,
                "index": tabs.iter().position(|&tab| tab == id),
                "shown": pane == id,
                "focused": self.focused == Some(id),
                "unread": row["unread"],
            }))
        });
        Value::Array(rows.collect())
    }
}

// 14.2 Port files

/// Where an app records its port: <settings>\ports\<process id>-<window number>.txt, one
/// file for each of its windows.
fn ports_folder(settings: &Path) -> PathBuf {
    settings.join("ports")
}

/// The current user's SID as an SDDL string ("S-1-5-21-..."), for a rule naming only them.
fn user_sid_text() -> std::io::Result<String> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let other = |err: windows::core::Error| std::io::Error::other(err.to_string());
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).map_err(other)?;
        let mut size = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut size);
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        let room = Some(buffer.as_mut_ptr().cast());
        let got = GetTokenInformation(token, TokenUser, room, size, &mut size);
        let _ = CloseHandle(token);
        got.map_err(other)?;

        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        let mut text = windows::core::PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut text).map_err(other)?;
        let sid = text
            .to_string()
            .map_err(|err| std::io::Error::other(err.to_string()));
        let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        sid
    }
}

/// Make `file` readable and writable by the current user alone. A new file inherits its
/// folder's rules, which on this PC include other accounts such as the Codex sandbox's.
fn owner_only(file: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1, SE_FILE_OBJECT,
        SetNamedSecurityInfoW,
    };
    use windows::Win32::Security::{
        ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    };

    let other = |err: windows::core::Error| std::io::Error::other(err.to_string());
    let rule = format!("D:P(A;;FA;;;{})", user_sid_text()?);
    let rule: Vec<u16> = rule.encode_utf16().chain([0]).collect();
    let name: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            windows::core::PCWSTR(rule.as_ptr()),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )
        .map_err(other)?;

        let (mut present, mut defaulted) = (windows::core::BOOL(0), windows::core::BOOL(0));
        let mut acl: *mut ACL = std::ptr::null_mut();
        let got = GetSecurityDescriptorDacl(descriptor, &mut present, &mut acl, &mut defaulted);
        let set = got.map_err(other).and_then(|()| {
            // Protected: nothing is inherited from the folder.
            let info = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
            let code = SetNamedSecurityInfoW(
                windows::core::PCWSTR(name.as_ptr()),
                SE_FILE_OBJECT,
                info,
                None,
                None,
                Some(acl),
                None,
            );
            code.ok().map_err(other)
        });
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        set
    }
}

/// Write a file that holds a token so that only the current user can read it: it is made
/// empty, locked, and only then filled.
pub fn write_private(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::File::create(file)?;
    owner_only(file)?;
    std::fs::write(file, bytes)
}

/// Record a window's port and token (two lines) and its number (a third) so a CLI run
/// outside it can find the window. The file is in the person's own settings folder, which
/// other users can't read.
pub fn write_port_file(
    settings: &Path,
    port: u16,
    token: &str,
    window: u32,
) -> std::io::Result<()> {
    let folder = ports_folder(settings);
    std::fs::create_dir_all(&folder)?;
    let file = folder.join(format!("{}-{window}.txt", std::process::id()));
    write_private(&file, format!("{port}\n{token}\n{window}").as_bytes())
}

/// Take one window's file away, as it closes.
pub fn remove_window_port_file(settings: &Path, window: u32) {
    let file = ports_folder(settings).join(format!("{}-{window}.txt", std::process::id()));
    let _ = std::fs::remove_file(file);
}

/// Take away every file of this app, as it ends.
pub fn remove_port_file(settings: &Path) {
    let mine = format!("{}-", std::process::id());
    let files = std::fs::read_dir(ports_folder(settings))
        .into_iter()
        .flatten()
        .flatten();
    for file in files {
        if file.file_name().to_string_lossy().starts_with(&mine) {
            let _ = std::fs::remove_file(file.path());
        }
    }
}

/// A window that answers: its number, port and token.
pub(crate) struct Window {
    pub number: u32,
    pub port: u16,
    pub token: String,
}

/// Every window that still answers, newest file first. A file left by a crashed app is
/// deleted: when its process is gone (its port may now belong to a stranger, who would
/// be sent the token) or when nothing answers on its port.
pub(crate) fn live_windows(settings: &Path) -> Vec<Window> {
    let mut files: Vec<_> = std::fs::read_dir(ports_folder(settings))
        .map(|dir| dir.flatten().collect())
        .unwrap_or_default();
    files.sort_by_key(|file| file.metadata().and_then(|meta| meta.modified()).ok());

    let running: Vec<u32> = if files.is_empty() {
        Vec::new()
    } else {
        crate::process_pairs()
            .into_iter()
            .map(|(pid, _)| pid)
            .collect()
    };

    let mut found = Vec::new();
    for file in files.iter().rev() {
        let text = std::fs::read_to_string(file.path()).unwrap_or_default();
        let mut lines = text.lines();
        let port = lines
            .next()
            .and_then(|port| port.trim().parse::<u16>().ok());
        let token = lines.next().unwrap_or_default().trim().to_string();
        let number = lines
            .next()
            .and_then(|number| number.trim().parse().ok())
            .unwrap_or(1);

        // The file is named <process id>-<window>.txt.
        let name = file.file_name().to_string_lossy().into_owned();
        let owner = name
            .split(['-', '.'])
            .next()
            .and_then(|pid| pid.parse::<u32>().ok());
        let alive = owner.is_some_and(|pid| running.contains(&pid));

        match port.filter(|&port| alive && connect(port).is_ok()) {
            Some(port) => found.push(Window {
                number,
                port,
                token,
            }),
            None => {
                let _ = std::fs::remove_file(file.path());
            }
        }
    }
    found
}

/// The port and token to use: the pane's own AICONSOLE_PORT and AICONSOLE_TOKEN, else the
/// newest window that still answers, or window AICONSOLE_WINDOW when that is set.
pub(crate) fn find_port(settings: &Path) -> Result<(u16, String), String> {
    find_port_for(settings, &Target::default())
}

/// Which window or port the options before the command name (see `take_globals`).
#[derive(Default, Debug, PartialEq)]
pub(crate) struct Target {
    pub window: Option<u32>,
    pub socket: Option<u16>,
}

/// `find_port`, when `--window N` or `--socket PORT` was given. A window asked for by number
/// is looked up whatever pane the command is typed in.
pub(crate) fn find_port_for(settings: &Path, target: &Target) -> Result<(u16, String), String> {
    if let Some(port) = target.socket {
        let from_env = std::env::var("AICONSOLE_TOKEN").ok();
        let known = || {
            live_windows(settings)
                .into_iter()
                .find(|window| window.port == port)
        };
        let token = from_env.or_else(|| known().map(|window| window.token));
        return token
            .map(|token| (port, token))
            .ok_or_else(|| format!("no token is known for port {port} (set AICONSOLE_TOKEN)"));
    }

    if target.window.is_none() {
        let port = std::env::var("AICONSOLE_PORT")
            .ok()
            .and_then(|port| port.parse().ok());
        if let (Some(port), Ok(token)) = (port, std::env::var("AICONSOLE_TOKEN")) {
            return Ok((port, token));
        }
    }

    let from_env = std::env::var("AICONSOLE_WINDOW")
        .ok()
        .and_then(|number| number.parse().ok());
    let wanted = target.window.or(from_env);
    let windows = live_windows(settings);
    let pick = windows
        .into_iter()
        .find(|window| wanted.is_none_or(|n: u32| n == window.number));
    match (pick, wanted) {
        (Some(window), _) => Ok((window.port, window.token)),
        (None, Some(number)) => Err(format!("window {number} is not open")),
        (None, None) => Err("AIConsole is not running".into()),
    }
}

pub(crate) fn connect(port: u16) -> std::io::Result<TcpStream> {
    let address = ([127, 0, 0, 1], port).into();
    TcpStream::connect_timeout(&address, Duration::from_secs(2))
}

// 14.3 The command line

/// A command's name, its arguments and what it does.
pub(crate) type Entry = (&'static str, &'static str, &'static str);

/// Every command: its name, its arguments, and what it does. `--help` prints this, the
/// completion script lists it, and `is_command` reads it, so a command is added in one place.
pub(crate) const HELP: &[Entry] = &[
    ("ping", "", "check that the app answers"),
    ("capabilities", "", "list the methods the app understands"),
    (
        "identify",
        "",
        "say which workspace, pane and tab this is, and which has the keys",
    ),
    (
        "tree",
        "",
        "show every workspace with its split layout, panes and tabs",
    ),
    ("list", "", "list every tab of every workspace"),
    (
        "list-panels",
        "[--workspace N]",
        "list the tabs (surfaces) of a workspace",
    ),
    (
        "list-panes",
        "[--workspace N]",
        "list the panes of a workspace, with their tabs",
    ),
    (
        "list-pane-surfaces",
        "[--pane N]",
        "list the tabs of a pane",
    ),
    (
        "new",
        "[--folder F] [--model M] [--command C]",
        "start a pane",
    ),
    (
        "new-split",
        "left|right|up|down [--command C]",
        "split this pane and start a terminal",
    ),
    (
        "new-surface",
        "[--pane N] [--type browser --url U]",
        "open a new tab in a pane",
    ),
    ("focus", "[N]", "show a tab and give it the keys"),
    (
        "focus-pane",
        "[N | left|right|up|down]",
        "same as focus, or go to the pane that way",
    ),
    ("focus-panel", "[N]", "same as focus"),
    (
        "close",
        "[--chat N]",
        "close a tab; its pane's last tab closes the pane",
    ),
    ("close-surface", "[--chat N]", "same as close"),
    (
        "rename-tab",
        "TITLE [--surface N]",
        "name a tab; no title gives back its own",
    ),
    (
        "move-surface",
        "--pane N [--before N] [--surface N]",
        "move a tab into another pane",
    ),
    (
        "reorder-surface",
        "--index N [--surface N]",
        "move a tab to a place in its pane",
    ),
    (
        "drag-surface-to-split",
        "left|right|up|down [--pane N]",
        "move a tab out to a new pane",
    ),
    (
        "equalize-splits",
        "[--workspace N]",
        "give every pane the same room",
    ),
    ("send", "[--paste] TEXT", "type text into a pane"),
    ("paste", "TEXT", "paste text into a pane"),
    (
        "send-key",
        "KEY",
        "press a key in a pane, like enter or ctrl+c",
    ),
    (
        "read-screen",
        "[--scrollback] [--lines N]",
        "print what a pane shows",
    ),
    (
        "notify",
        "--title T [--subtitle S] [--body B]",
        "raise a notification",
    ),
    ("list-notifications", "", "list the notifications"),
    (
        "clear-notifications",
        "",
        "remove every notification and mark all read",
    ),
    (
        "mark-notification-read",
        "[--chat N]",
        "mark a pane's (or every) notification read",
    ),
    (
        "jump-to-unread",
        "",
        "focus the pane with the newest unread notification",
    ),
    (
        "trigger-flash",
        "[--chat N]",
        "light a pane's border for a moment",
    ),
    (
        "set-status",
        "KEY VALUE [--icon I] [--color C] [--priority N]",
        "put a pill on the row",
    ),
    ("clear-status", "KEY", "remove a pill from the row"),
    ("list-status", "", "list the row's pills"),
    (
        "set-progress",
        "0.0-1.0 [--label L]",
        "show a progress bar on the row",
    ),
    ("clear-progress", "", "remove the progress bar"),
    (
        "log",
        "[--level L] [--source S] MESSAGE",
        "add a line to the row's log",
    ),
    ("list-log", "[--limit N]", "list the row's log"),
    ("clear-log", "", "empty the row's log"),
    (
        "sidebar-state",
        "[--workspace N]",
        "dump the sidebar: status, progress, log, git, ports",
    ),
    ("list-workspaces", "", "list the workspaces"),
    ("current-workspace", "", "show the workspace on screen"),
    (
        "new-workspace",
        "[--folder F]",
        "start a workspace, in a folder if one is given",
    ),
    (
        "break-pane",
        "[--pane N]",
        "move a pane (with its tabs) out to a workspace of its own",
    ),
    (
        "join-pane",
        "--workspace N [--pane N]",
        "move a pane (with its tabs) into another workspace",
    ),
    ("swap-pane", "--with N [--pane N]", "swap two panes' places"),
    (
        "ssh",
        "USER@HOST [-p PORT] [-i KEYFILE] [--name N]",
        "start a workspace of ssh panes",
    ),
    (
        "upload",
        "FILE [--chat N]",
        "copy a file to the host of an SSH pane",
    ),
    ("select-workspace", "N", "bring a workspace on screen"),
    (
        "close-workspace",
        "N",
        "close a workspace and end its programs",
    ),
    (
        "workspace-group",
        concat!(
            "list|create [NAME]|rename G NAME|collapse G|expand G|add G --workspace N|",
            "remove N|delete G [--close-workspaces]|new-workspace G",
        ),
        "sidebar groups of workspaces",
    ),
    ("list-windows", "", "list the open windows"),
    ("new-window", "", "open another window"),
    (
        "focus-window",
        "[--window] N",
        "bring a window to the front",
    ),
    (
        "toggle-fullscreen",
        "",
        "put the window in or out of full screen",
    ),
    (
        "install",
        "",
        "register the aiconsole:// links and put the aiconsole command on PATH",
    ),
    ("uninstall", "", "take the links and the PATH entry away"),
    (
        "check-update",
        "",
        "ask GitHub whether a newer release is out",
    ),
    (
        "update",
        "[check|install] [--channel stable|nightly]",
        "check for a newer release, or download it, check its hash and swap it in",
    ),
    (
        "default-terminal",
        "on|off|status",
        "make AIConsole the default terminal, or put it back",
    ),
    (
        "host",
        "run|status|list|stop",
        "the background host that keeps pane programs alive after the window closes",
    ),
    (
        "relay",
        "",
        "reach this machine's session host over standard input, for ssh",
    ),
    (
        "attach",
        "[--via CMD] [--key K] [-- PROGRAM]",
        "attach this terminal to a kept session; Ctrl+] detaches",
    ),
    (
        "mux",
        "list|open [--tool tmux|zellij] [--host H] [--via CMD]",
        "open tmux or zellij sessions as workspaces",
    ),
    (
        "rename-workspace",
        "NAME [--workspace N]",
        "rename a workspace",
    ),
    (
        "browser",
        "[surface:N] COMMAND [ARGS]",
        "drive a browser: open, navigate, click, ...",
    ),
    (
        "image",
        "FILE [--cols N] [--rows N]",
        "draw a picture in a pane (kitty graphics)",
    ),
    (
        "preview",
        "FILE",
        "show a text file (line numbers) or a picture in a new tab",
    ),
    (
        "diff",
        "[FOLDER]",
        "show the git diff of a folder, staged and unstaged, in a new tab",
    ),
    (
        "agent",
        "message --to N TEXT|inbox [--peek]|sessions|sleep|wake [--chat N]",
        "leave a message for another pane's agent, read yours, list sessions; stop an agent \
         to save memory, or start it again",
    ),
    ("sessions", "", "list every agent session by pane"),
    (
        "session",
        "export FILE|import FILE|move --to N|list",
        "save the open workspaces, open a saved file, continue a session in another pane",
    ),
    (
        "fork",
        "[right|down|left|up]",
        "continue this pane's agent session as a copy in a new split",
    ),
    (
        "handoff",
        "[--to AGENT]",
        "start another agent on this pane's work, with notes",
    ),
    (
        "surface",
        "resume set|show|clear|run [--checkpoint C --shell CMD --kind K]",
        "what this pane starts again with after a restart",
    ),
    (
        "hooks",
        "setup|uninstall [AGENT]",
        "add the hooks that show an agent's status here",
    ),
    (
        "skills",
        "install|uninstall|list",
        "teach Claude and Codex the aiconsole commands",
    ),
    (
        "completion",
        "powershell",
        "print the PowerShell tab-completion script",
    ),
    (
        "help",
        "[COMMAND]",
        "print this list, or one command's usage",
    ),
];

/// The words that mean "run a command", not "open the window".
pub fn is_command(word: &str) -> bool {
    matches!(word, "--help" | "-h") || every_command().any(|(name, ..)| *name == word)
}

/// Every command, the older table first, then the ones in cmds.rs.
pub(crate) fn every_command() -> impl Iterator<Item = &'static Entry> {
    HELP.iter().chain(cmds::HELP.iter())
}

/// What `aiconsole help COMMAND` and `aiconsole COMMAND --help` print.
pub fn command_help(name: &str) -> Option<String> {
    let (name, usage, what) = every_command().find(|(known, ..)| *known == name)?;
    let line = if usage.is_empty() {
        name.to_string()
    } else {
        format!("{name} {usage}")
    };
    let (line, what) = (
        wrapped(&format!("aiconsole {line}"), 4),
        wrapped(&format!("  {what}"), 2),
    );
    Some(format!("{line}\n{what}\n\n{}", options_text()))
}

/// The widest a line of help gets, so it fits a normal pane.
const HELP_COLUMNS: usize = 80;

/// `text` cut on its spaces to fit HELP_COLUMNS, each further line indented by `hang`.
fn wrapped(text: &str, hang: usize) -> String {
    let (mut out, mut column) = (String::new(), 0);
    for (at, word) in text.split(' ').enumerate() {
        let width = word.chars().count();
        if at > 0 && !word.is_empty() && column + 1 + width > HELP_COLUMNS {
            out.push('\n');
            out.push_str(&" ".repeat(hang));
            column = hang;
        } else if at > 0 {
            out.push(' ');
            column += 1;
        }
        out.push_str(word);
        column += width;
    }
    out
}

/// The options every command takes.
fn options_text() -> String {
    let lines = [
        "Options for any command:",
        "  --json               print the raw JSON result",
        "  --chat N             the pane to act on (also --surface, --panel; N may be surface:N)",
        "  --workspace N        the workspace to act on",
        "  --window N           the window to ask (see list-windows)",
        concat!(
            "  --socket PORT        talk to this port directly (the token comes from ",
            "AICONSOLE_TOKEN or the window's port file)"
        ),
        "  --id-format F        accepted for cmux scripts; ids are always plain numbers",
        "A pane's own number and workspace are the default inside a pane.",
    ];
    lines.map(|line| wrapped(line, 23)).join("\n")
}

/// Flags that stand alone; every other `--name` takes the next word as its value.
const SWITCHES: [&str; 9] = [
    "json",
    "scrollback",
    "paste",
    "all",
    "close-workspaces",
    "force",
    "content",
    "dry-run",
    "peek",
];

/// The text `aiconsole --help` prints.
pub fn help_text() -> String {
    let mut lines = vec![
        "aiconsole COMMAND [options]   (also runs as cmux)".to_string(),
        String::new(),
    ];
    for (name, usage, what) in every_command() {
        lines.push(wrapped(&format!("  {name:<24} {what}"), 27));
        if !usage.is_empty() {
            lines.push(wrapped(&format!("      {name} {usage}"), 8));
        }
    }
    lines.push(String::new());
    lines.push(options_text());
    lines.push("`aiconsole help COMMAND` prints one command's usage.".into());
    lines.join("\n")
}

/// A PowerShell script that completes command names and the global options.
pub fn completion_script() -> String {
    let names: Vec<String> = every_command()
        .map(|(name, ..)| format!("'{name}'"))
        .collect();
    let flags = [
        "--json",
        "--chat",
        "--surface",
        "--workspace",
        "--window",
        "--help",
    ];
    let flags: Vec<String> = flags.iter().map(|flag| format!("'{flag}'")).collect();

    format!(
        "Register-ArgumentCompleter -Native -CommandName aiconsole, cmux -ScriptBlock {{\n\
         \x20   param($word, $ast, $cursor)\n\
         \x20   $commands = @({})\n\
         \x20   $flags = @({})\n\
         \x20   $pool = if ($ast.CommandElements.Count -le 2) {{ $commands }} else {{ $flags }}\n\
         \x20   $pool | Where-Object {{ $_ -like \"$word*\" }} | ForEach-Object {{\n\
         \x20       $type = 'ParameterValue'\n\
         \x20       [System.Management.Automation.CompletionResult]::new($_, $_, $type, $_)\n\
         \x20   }}\n\
         }}\n",
        names.join(", "),
        flags.join(", ")
    )
}

/// A path as the app should read it: one typed relative to `folder` (where the command ran)
/// is joined to it, since the app's own folder is somewhere else.
fn from_folder(folder: &str, typed: &str) -> String {
    let typed = typed.trim_matches('"');
    let path = std::path::Path::new(typed);
    if path.is_absolute() || folder.is_empty() {
        return typed.to_string();
    }
    std::path::Path::new(folder)
        .join(path)
        .display()
        .to_string()
}

/// Drop the null values of a params object, so a flag left off is simply absent.
fn compact(params: Value) -> Value {
    match params {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .filter(|(_, value)| !value.is_null())
                .collect(),
        ),
        other => other,
    }
}

/// What `split_args` finds: the words, the flags and whether `--json` was there.
pub(crate) type Split<'a> = (Vec<&'a str>, serde_json::Map<String, Value>, bool);

/// The words of a command line, its `--name value` pairs (or `--name=value`) and whether
/// `--json` was there. `--json` and the other switches stand alone; every other `--name`
/// takes the next word.
pub(crate) fn split_args(rest: &[String]) -> Result<Split<'_>, String> {
    let mut flags = serde_json::Map::new();
    let mut words: Vec<&str> = Vec::new();
    let mut want_json = false;
    let mut rest = rest.iter();
    while let Some(arg) = rest.next() {
        let Some(name) = arg.strip_prefix("--") else {
            words.push(arg);
            continue;
        };

        if name == "json" {
            want_json = true;
        } else if SWITCHES.contains(&name) {
            flags.insert(name.to_string(), json!(true));
        } else if let Some((name, value)) = name.split_once('=') {
            flags.insert(name.to_string(), json!(value));
        } else {
            let value = rest
                .next()
                .ok_or_else(|| format!("--{name} needs a value"))?;
            flags.insert(name.to_string(), json!(value));
        }
    }
    Ok((words, flags, want_json))
}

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
    if command == "browser" {
        return browser::build_call(rest, chat, folder);
    }

    let (words, flags, want_json) = split_args(rest)?;
    let flag = |name: &str| flags.get(name).cloned();

    // cmux calls a pane a surface or a panel; any of them names the chat.
    let named = || {
        ["chat", "surface", "panel", "pane"]
            .iter()
            .find_map(|name| flag(name))
    };
    let own = || named().or_else(|| chat.map(|chat| json!(chat)));
    let target = || own().ok_or_else(|| "which chat? use --chat N".to_string());
    let first_or_target = || {
        named()
            .or_else(|| words.first().map(|word| json!(word)))
            .or_else(|| chat.map(|chat| json!(chat)))
            .ok_or_else(|| "which chat? use --chat N".to_string())
    };
    let said = words.join(" ");
    let workspace = || {
        flag("workspace")
            .or_else(|| words.first().map(|word| json!(word)))
            .ok_or("which workspace? use --workspace N")
    };
    let rest_words = || words.iter().skip(1).copied().collect::<Vec<_>>().join(" ");
    let word = || words.first().map(|word| json!(word));
    // A tab a tab command moves: named by --chat, --surface or --panel, as --pane says
    // where it goes.
    let surface = || {
        ["chat", "surface", "panel"]
            .iter()
            .find_map(|name| flag(name))
            .or_else(|| chat.map(|chat| json!(chat)))
    };

    // The commands of cmds.rs (it reads the same words and flags).
    if let Some(call) = cmds::build(command, &words, &flags, chat) {
        let (method, params) = call?;
        return Ok((method, compact(params), want_json));
    }

    let (method, params) = match command.as_str() {
        "ping" => ("system.ping", json!({})),
        "capabilities" => ("system.capabilities", json!({})),
        "identify" => ("system.identify", json!({ "chat": own() })),
        "tree" => ("system.tree", json!({ "chat": own() })),
        "list" => ("chat.list", json!({})),
        "list-panels" => (
            "surface.list",
            json!({ "workspace": flag("workspace"), "chat": own() }),
        ),
        "list-panes" => (
            "pane.list",
            json!({ "workspace": flag("workspace"), "chat": own() }),
        ),
        "new" => {
            let folder = folder_flag(flag("folder"), folder)?.unwrap_or_else(|| folder.to_string());
            let model = flag("model");
            let params = json!({ "folder": folder, "model": model, "command": flag("command") });
            ("chat.new", params)
        }
        "new-split" => {
            let direction = words.first().copied().unwrap_or_default();
            direction_named(direction)?;
            let params = json!({
                "direction": direction, "command": flag("command"), "chat": own(),
            });
            ("pane.split", params)
        }
        "focus" | "focus-pane" | "focus-panel" => {
            ("chat.focus", json!({ "chat": first_or_target()? }))
        }
        "close" | "close-surface" => ("chat.close", json!({ "chat": target()? })),
        "send" if flag("paste").is_some() => {
            ("chat.paste", json!({ "chat": target()?, "text": said }))
        }
        "send" => ("chat.send_text", json!({ "chat": target()?, "text": said })),
        "paste" => ("chat.paste", json!({ "chat": target()?, "text": said })),
        "send-key" => {
            let sendable = Keystroke::parse(&said).is_ok_and(|key| crate::key_is_known(&key.key));
            if !said.is_empty() && !sendable {
                return Err(format!(
                    "{said} is not a key that can be sent (try enter, ctrl-c, up, f5)"
                ));
            }
            ("chat.send_key", json!({ "chat": target()?, "key": said }))
        }
        "read-screen" => {
            let not_a_number =
                |n: &Value| n.as_str().is_none_or(|n| n.trim().parse::<u64>().is_err());
            if flag("lines").as_ref().is_some_and(not_a_number) {
                return Err("--lines takes a number".into());
            }

            let params = json!({
                "chat": target()?, "scrollback": flag("scrollback"), "lines": flag("lines"),
            });
            ("chat.read_screen", params)
        }
        "notify" => {
            let title = flag("title").unwrap_or_else(|| json!(said));
            let params = json!({
                "chat": target()?, "title": title, "subtitle": flag("subtitle"),
                "body": flag("body"),
            });
            ("notify", params)
        }
        "list-notifications" => ("notification.list", json!({})),
        "clear-notifications" => ("notification.clear", json!({})),
        "mark-notification-read" => ("notification.mark_read", json!({ "chat": named() })),
        "jump-to-unread" => ("notification.jump_to_unread", json!({})),
        "trigger-flash" => ("pane.trigger_flash", json!({ "chat": target()? })),

        // Old form: `set-status TEXT --state working` sets the pane's one status line. New
        // form, as in cmux: `set-status KEY VALUE` puts a pill on the row.
        "set-status" if flag("state").is_some() || words.len() < 2 => {
            let params = json!({ "chat": target()?, "text": said, "state": flag("state") });
            ("status.set", params)
        }
        "set-status" => {
            let params = json!({
                "chat": target()?, "key": words[0], "value": rest_words(),
                "icon": flag("icon"), "color": flag("color"), "priority": flag("priority"),
            });
            ("sidebar.set_status", params)
        }
        "clear-status" => {
            let key = words.first().ok_or("which status? give its key")?;
            (
                "sidebar.clear_status",
                json!({ "chat": target()?, "key": key }),
            )
        }
        "list-status" => ("sidebar.list_status", json!({ "chat": target()? })),
        "set-progress" => {
            let value = words.first().ok_or("how far? give a number from 0 to 1")?;
            let params = json!({ "chat": target()?, "value": value, "label": flag("label") });
            ("sidebar.set_progress", params)
        }
        "clear-progress" => ("sidebar.clear_progress", json!({ "chat": target()? })),
        "log" => {
            let params = json!({
                "chat": target()?, "message": said, "level": flag("level"),
                "source": flag("source"),
            });
            ("sidebar.log", params)
        }
        "list-log" => (
            "sidebar.list_log",
            json!({ "chat": target()?, "limit": flag("limit") }),
        ),
        "clear-log" => ("sidebar.clear_log", json!({ "chat": target()? })),
        "sidebar-state" => (
            "sidebar.state",
            json!({ "workspace": flag("workspace"), "chat": own() }),
        ),

        "list-workspaces" => ("workspace.list", json!({})),
        "current-workspace" => ("workspace.current", json!({})),
        "new-workspace" => {
            let folder = folder_flag(flag("folder"), folder)?;
            ("workspace.new", json!({ "folder": folder }))
        }
        "break-pane" => ("pane.break", json!({ "pane": flag("pane").or_else(own) })),
        "join-pane" => {
            let params = json!({ "pane": flag("pane").or_else(own), "workspace": workspace()? });
            ("pane.join", params)
        }
        "swap-pane" => {
            let with = flag("with")
                .or_else(word)
                .ok_or("swap with which pane? use --with N")?;
            (
                "pane.swap",
                json!({ "pane": flag("pane").or_else(own), "with": with }),
            )
        }
        "ssh" => (
            "workspace.ssh",
            json!({ "args": words, "name": flag("name") }),
        ),
        "upload" => ("chat.upload", json!({ "chat": target()?, "path": said })),
        "image" => {
            if words.is_empty() {
                return Err("which picture? give its path".into());
            }
            let params = json!({
                "chat": target()?, "path": from_folder(folder, &said),
                "cols": flag("cols"), "rows": flag("rows"),
            });
            ("chat.image", params)
        }
        "preview" => {
            if words.is_empty() {
                return Err("which file? give its path".into());
            }
            (
                "preview.open",
                json!({ "path": from_folder(folder, &said), "chat": own() }),
            )
        }
        "diff" => {
            let at = if said.is_empty() {
                folder.to_string()
            } else {
                from_folder(folder, &said)
            };
            ("diff.open", json!({ "folder": at, "chat": own() }))
        }
        // `select-workspace 3` or `select-workspace --workspace 3`.
        "select-workspace" => ("workspace.select", json!({ "workspace": workspace()? })),
        "close-workspace" => ("workspace.close", json!({ "workspace": workspace()? })),
        "workspace-group" => return group_call_line(&words, &flags, want_json),
        "agent" | "sessions" | "session" | "fork" | "handoff" | "surface" => {
            return agentcli::call_line(command, &words, &flags, chat, folder, want_json);
        }

        // The windows commands that are not about all windows at once run in main (see 22).
        "new-window" => ("window.new", json!({})),
        "toggle-fullscreen" => ("window.fullscreen", json!({})),
        "rename-workspace" => {
            let name = flag("name").map_or(said.clone(), |name| name.to_string());
            let params = json!({ "workspace": flag("workspace"), "chat": own(), "name": name });
            ("workspace.rename", params)
        }

        // Tabs (cmux's surfaces). A surface left off is the pane's own, else the app takes
        // the one that has the keys. A plain word fills the one value a command needs.
        "list-pane-surfaces" => (
            "pane.surfaces",
            json!({ "pane": flag("pane"), "chat": own() }),
        ),
        "new-surface" => {
            let (kind, url) = (flag("type"), flag("url"));
            let params = json!({ "pane": flag("pane"), "chat": own(), "type": kind, "url": url });
            ("surface.new", params)
        }
        "rename-tab" => {
            let title = flag("title").unwrap_or_else(|| json!(said));
            (
                "surface.rename",
                json!({ "chat": surface(), "title": title }),
            )
        }
        "move-surface" => {
            let pane = flag("pane")
                .or_else(word)
                .ok_or("which pane? use --pane N")?;
            let params = json!({ "chat": surface(), "pane": pane, "before": flag("before") });
            ("surface.move", params)
        }
        "reorder-surface" => {
            let index = flag("index")
                .or_else(word)
                .ok_or("which place? use --index N")?;
            (
                "surface.reorder",
                json!({ "chat": surface(), "index": index }),
            )
        }
        "drag-surface-to-split" => {
            let direction = words.first().copied().unwrap_or_default();
            direction_named(direction)?;
            let params = json!({
                "chat": surface(), "pane": flag("pane"), "direction": direction,
            });
            ("surface.drag_to_split", params)
        }
        "equalize-splits" => (
            "workspace.equalize",
            json!({ "workspace": flag("workspace"), "chat": own() }),
        ),
        other => return Err(format!("unknown command: {other}")),
    };

    // A call whose one required word was left off fails here, not with a quiet "ok".
    let missing = REQUIRED
        .iter()
        .find(|(want, name)| *want == method && params[*name].as_str().is_some_and(str::is_empty));
    if let Some((_, name)) = missing {
        return Err(needs(command, name));
    }
    Ok((method, compact(params), want_json))
}

/// The methods that do nothing without this param, which the command line fills in as an
/// empty string when its word is left off.
const REQUIRED: [(&str, &str); 6] = [
    ("chat.send_text", "text"),
    ("chat.paste", "text"),
    ("chat.send_key", "key"),
    ("status.set", "text"),
    ("notify", "title"),
    ("sidebar.log", "message"),
];

/// The usage error for a command that was given too little.
fn needs(command: &str, what: &str) -> String {
    let found = every_command().find(|(name, ..)| *name == command);
    let usage = found.map_or("", |(_, usage, _)| usage);
    format!("{command} needs {what}: aiconsole {command} {usage}")
}

/// The folder a --folder names, as a full path. One that does not exist is an error: the app
/// would start the pane in the home folder and say nothing.
fn folder_flag(typed: Option<Value>, from: &str) -> Result<Option<String>, String> {
    let Some(typed) = typed else {
        return Ok(None);
    };
    let typed = typed.as_str().unwrap_or_default();
    let path = from_folder(from, typed);
    match std::path::Path::new(&path).is_dir() {
        true => Ok(Some(path)),
        false => Err(format!("no folder {typed}")),
    }
}

/// A result as plain text for the person at the console.
pub fn render(method: &str, result: &Value) -> String {
    if method.starts_with("browser.") {
        return browser::render(method, result);
    }
    match method {
        "system.ping" => "pong".into(),
        "chat.new" | "pane.split" => format!("chat {}", result["chat"]),
        "chat.read_screen" => result["text"].as_str().unwrap_or_default().to_string(),
        "chat.list" | "pane.list" => {
            let rows = result.as_array().map(Vec::as_slice).unwrap_or_default();
            let lines: Vec<String> = rows
                .iter()
                .map(|chat| {
                    let mark = if chat["focused"] == true { "*" } else { " " };
                    let field = |name: &str| chat[name].as_str().unwrap_or_default().to_string();
                    let id = &chat["id"];
                    let (name, status, folder) = (field("name"), field("status"), field("folder"));
                    let line = format!("{mark} {id}  {name}  {status}  {folder}");

                    let tabs = chat["tabs"]
                        .as_array()
                        .map(Vec::as_slice)
                        .unwrap_or_default();
                    if tabs.len() < 2 {
                        return line;
                    }
                    let tabs: Vec<String> = tabs.iter().map(ToString::to_string).collect();
                    format!("{line}  tabs {}", tabs.join(","))
                })
                .collect();
            lines.join("\n")
        }
        "workspace.new" => format!("workspace {}", result["workspace"]),
        "chat.image" => {
            let rows = result["rows"].as_u64().unwrap_or(1) as usize;
            "\n".repeat(rows.saturating_sub(1))
        }
        "surface.new" | "preview.open" | "diff.open" => format!("surface {}", result["surface"]),
        "surface.list" | "pane.surfaces" => {
            let rows = result.as_array().map(Vec::as_slice).unwrap_or_default();
            let lines: Vec<String> = rows
                .iter()
                .map(|tab| {
                    let mark = if tab["focused"] == true { "*" } else { " " };
                    let title = tab["title"].as_str().unwrap_or_default();
                    let place = tab["index"].as_u64().unwrap_or_default() + 1;
                    let hidden = if tab["shown"] == true {
                        ""
                    } else {
                        " (hidden)"
                    };
                    let (id, pane, unread) = (&tab["id"], &tab["pane"], &tab["unread"]);
                    let tab = format!("tab {place}{hidden}");
                    format!("{mark} {id}  {title}  pane {pane}  {tab}  {unread} unread")
                })
                .collect();
            lines.join("\n")
        }
        "workspace_group.list" => group_lines(result),
        "workspace_group.create" => format!("group {}", result["group"]),
        "workspace.list" => {
            workspace_lines(result.as_array().map(Vec::as_slice).unwrap_or_default())
        }
        "workspace.current" => workspace_lines(std::slice::from_ref(result)),
        "system.capabilities" => capabilities_text(result),
        "system.identify" => {
            let place = |who: &Value| match who.is_null() {
                true => "none".to_string(),
                false => format!(
                    "workspace {}  pane {}  surface {}",
                    who["workspace"], who["pane"], who["surface"]
                ),
            };
            format!(
                "focused  {}\ncaller   {}",
                place(&result["focused"]),
                place(&result["caller"])
            )
        }
        "system.tree" => tree_text(result),
        "notification.list" => notification_lines(result),
        "notification.jump_to_unread" => match result["jumped"] == true {
            true => format!("chat {}", result["chat"]),
            false => "nothing unread".into(),
        },
        "sidebar.list_status" => status_lines(result),
        "sidebar.list_log" => log_lines(result),
        "sidebar.state" => state_text(result),
        _ => cmds::render(method, result)
            .or_else(|| agentcli::render(method, result))
            .unwrap_or_else(|| "ok".into()),
    }
}

/// `workspace-group SUB ...` as a method and its params. The group is `--group G` or the
/// word after SUB; the workspace is `--workspace N`, or the word after the group.
fn group_call_line(
    words: &[&str],
    flags: &serde_json::Map<String, Value>,
    want_json: bool,
) -> Result<(&'static str, Value, bool), String> {
    let sub = words.first().copied().unwrap_or("list");
    let rest = &words[words.len().min(1)..];
    let flag = |name: &str| flags.get(name).cloned();
    let group = || flag("group").or_else(|| rest.first().map(|word| json!(word)));
    let need = || group().ok_or("which group? use --group G");
    // The workspace: its flag, else the word after the group (or the only word, for remove).
    let workspace = |after_group: bool| {
        flag("workspace").or_else(|| rest.get(usize::from(after_group)).map(|word| json!(word)))
    };

    let call = match sub {
        "list" => ("workspace_group.list", json!({})),
        "create" => {
            let said = rest.join(" ");
            let name = flag("name").or_else(|| (!said.is_empty()).then(|| json!(said)));
            (
                "workspace_group.create",
                json!({ "name": name, "workspace": flag("workspace") }),
            )
        }
        "rename" => {
            let name = flag("name").or_else(|| Some(json!(rest.get(1..)?.join(" "))));
            (
                "workspace_group.rename",
                json!({ "group": need()?, "name": name }),
            )
        }
        "collapse" => ("workspace_group.collapse", json!({ "group": need()? })),
        "expand" => ("workspace_group.expand", json!({ "group": need()? })),
        "add" => {
            let workspace = workspace(true).ok_or("which workspace? use --workspace N")?;
            (
                "workspace_group.add",
                json!({ "group": need()?, "workspace": workspace }),
            )
        }
        "remove" => {
            let workspace = workspace(false).ok_or("which workspace? use --workspace N")?;
            ("workspace_group.remove", json!({ "workspace": workspace }))
        }
        "delete" => {
            let close = flag("close-workspaces").is_some().then(|| json!(true));
            (
                "workspace_group.delete",
                json!({ "group": need()?, "close_workspaces": close }),
            )
        }
        "new-workspace" => ("workspace_group.new_workspace", json!({ "group": need()? })),
        "pin" => (
            "workspace_group.pin",
            json!({ "group": need()?, "pinned": true }),
        ),
        "unpin" => (
            "workspace_group.pin",
            json!({ "group": need()?, "pinned": false }),
        ),
        "color" => {
            let color = flag("color").or_else(|| rest.get(1).map(|word| json!(word)));
            let color = color.ok_or("which color? use #rrggbb or none")?;
            (
                "workspace_group.color",
                json!({ "group": need()?, "color": color }),
            )
        }
        other => return Err(format!("unknown workspace-group command: {other}")),
    };
    Ok((call.0, compact(call.1), want_json))
}

/// One line per group: "  3  Work  folded  2 workspaces".
fn group_lines(result: &Value) -> String {
    let rows = result.as_array().map(Vec::as_slice).unwrap_or_default();
    let lines: Vec<String> = rows
        .iter()
        .map(|group| {
            let name = group["name"].as_str().unwrap_or_default();
            let fold = if group["collapsed"] == true {
                "folded"
            } else {
                "open"
            };
            let pin = if group["pinned"] == true {
                "  pinned"
            } else {
                ""
            };
            let count = group["workspaces"].as_array().map_or(0, Vec::len);
            format!("  {}  {name}  {fold}{pin}  {count} workspaces", group["id"])
        })
        .collect();
    lines.join("\n")
}

/// One line per workspace: "* 3  Notes  2 panes  0 unread  C:\b".
fn workspace_lines(rows: &[Value]) -> String {
    let lines: Vec<String> = rows
        .iter()
        .map(|workspace| {
            let mark = if workspace["active"] == true {
                "*"
            } else {
                " "
            };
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

fn capabilities_text(result: &Value) -> String {
    let methods = result["methods"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let names: Vec<&str> = methods.iter().filter_map(Value::as_str).collect();
    format!(
        "{} protocol {}\n{}",
        result["name"].as_str().unwrap_or_default(),
        result["protocol"],
        names.join("\n")
    )
}

/// The tree: each workspace, then its splits indented, then a line per pane.
fn tree_text(result: &Value) -> String {
    let mut lines = Vec::new();
    let workspaces = result["workspaces"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();

    for workspace in workspaces {
        let mark = if workspace["active"] == true {
            " [active]"
        } else {
            ""
        };
        let name = workspace["name"].as_str().unwrap_or_default();
        lines.push(format!("workspace {} \"{name}\"{mark}", workspace["id"]));

        let panes = workspace["panes"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        tree_node(
            &workspace["layout"],
            panes,
            &result["caller"],
            1,
            &mut lines,
        );
    }
    lines.join("\n")
}

fn tree_node(node: &Value, panes: &[Value], caller: &Value, depth: usize, out: &mut Vec<String>) {
    let pad = "  ".repeat(depth);

    if let Some(id) = node.get("pane") {
        let pane = panes
            .iter()
            .find(|pane| pane["id"] == *id)
            .unwrap_or(&Value::Null);
        let words = |tab: &Value| {
            let focus = if tab["focused"] == true {
                " [focused]"
            } else {
                ""
            };
            let here = if caller["surface"] == tab["id"] {
                " <- you"
            } else {
                ""
            };
            let name = tab["name"].as_str().unwrap_or_default();
            let status = tab["status"].as_str().unwrap_or_default();
            format!("{name}  {status}{focus}{here}")
        };

        // A pane with more than one tab gets a line for each, the shown one marked.
        let tabs = pane["tabs"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        if tabs.len() < 2 {
            out.push(format!("{pad}pane {id}  {}", words(pane)));
            return;
        }
        out.push(format!("{pad}pane {id}  {} tabs", tabs.len()));
        for tab in tabs {
            let shown = if tab["id"] == *id { " [shown]" } else { "" };
            out.push(format!("{pad}  tab {}  {}{shown}", tab["id"], words(tab)));
        }
    } else if node.get("split").is_some() {
        out.push(format!(
            "{pad}split {}",
            node["split"].as_str().unwrap_or_default()
        ));
        tree_node(&node["first"], panes, caller, depth + 1, out);
        tree_node(&node["second"], panes, caller, depth + 1, out);
    }
}

fn notification_lines(result: &Value) -> String {
    let rows = result.as_array().map(Vec::as_slice).unwrap_or_default();
    let lines: Vec<String> = rows
        .iter()
        .map(|note| {
            let mark = if note["unread"] == true { "*" } else { " " };
            let field = |name: &str| note[name].as_str().unwrap_or_default();
            let ago = super::ago(note["seconds_ago"].as_u64().unwrap_or(0));
            let (title, body) = (field("title"), field("body"));
            format!(
                "{mark} {}  chat {}  {title}  {body}  {ago}",
                note["index"], note["chat"]
            )
        })
        .collect();
    lines.join("\n")
}

fn status_lines(result: &Value) -> String {
    let rows = result.as_array().map(Vec::as_slice).unwrap_or_default();
    let lines: Vec<String> = rows
        .iter()
        .map(|pill| {
            let field = |name: &str| pill[name].as_str().unwrap_or_default();
            let (key, value) = (field("key"), field("value"));
            let (icon, color) = (field("icon"), field("color"));
            format!(
                "{key}={value} icon={icon} color={color} priority={}",
                pill["priority"]
            )
        })
        .collect();
    lines.join("\n")
}

fn log_lines(result: &Value) -> String {
    let rows = result.as_array().map(Vec::as_slice).unwrap_or_default();
    let lines: Vec<String> = rows
        .iter()
        .map(|line| {
            let field = |name: &str| line[name].as_str().unwrap_or_default();
            let source = match field("source") {
                "" => String::new(),
                source => format!("[{source}] "),
            };
            format!("{}: {source}{}", field("level"), field("message"))
        })
        .collect();
    lines.join("\n")
}

/// The sidebar dump: for each pane its folder, branch, ports, status, progress and log.
fn state_text(result: &Value) -> String {
    let mut lines = vec![format!("workspace {}", result["workspace"])];
    let panes = result["panes"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();

    for pane in panes {
        let field = |name: &str| pane[name].as_str().unwrap_or_default();
        lines.push(format!(
            "pane {}  {}  {}",
            pane["id"],
            field("name"),
            field("status")
        ));
        lines.push(format!("  cwd {}", field("folder")));
        if let Some(branch) = pane["branch"].as_str() {
            lines.push(format!("  git {branch}"));
        }
        let ports: Vec<String> = pane["ports"].as_array().map_or(Vec::new(), |ports| {
            ports.iter().map(|port| format!(":{port}")).collect()
        });
        if !ports.is_empty() {
            lines.push(format!("  ports {}", ports.join(" ")));
        }
        for line in status_lines(&pane["status_pills"]).lines() {
            lines.push(format!("  status {line}"));
        }
        if let Some(value) = pane["progress"]["value"].as_f64() {
            let label = pane["progress"]["label"].as_str().unwrap_or_default();
            lines.push(format!("  progress {value} {label}").trim_end().to_string());
        }
        for line in log_lines(&pane["log"]).lines() {
            lines.push(format!("  log {line}"));
        }
    }
    lines.join("\n")
}

/// Send one request and read the answer line.
pub(crate) fn ask(port: u16, token: &str, method: &str, params: &Value) -> Result<Value, String> {
    let mut stream = connect(port).map_err(|err| format!("could not reach the app: {err}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(65)));

    let request = json!({ "id": 1, "token": token, "method": method, "params": params });
    writeln!(stream, "{request}").map_err(|err| err.to_string())?;

    let mut line = String::new();
    BufReader::new(stream)
        .read_line(&mut line)
        .map_err(|err| err.to_string())?;
    let answer: Value = serde_json::from_str(&line).map_err(|_| "no answer from the app")?;

    if answer["ok"] == true {
        return Ok(answer["result"].clone());
    }
    Err(answer["error"]
        .as_str()
        .unwrap_or("the app refused")
        .to_string())
}

/// The options that say where a command goes, which may stand before the command or after.
const GLOBALS: [&str; 3] = ["--window", "--socket", "--id-format"];

/// Put the leading global options after the command, so `--window 2 list` reads as
/// `list --window 2` and the command word comes first.
pub fn lift_globals(args: Vec<String>) -> Vec<String> {
    let mut at = 0;
    while at < args.len() && GLOBALS.contains(&args[at].as_str()) && at + 1 < args.len() {
        at += 2;
    }
    if at == 0 || at >= args.len() {
        return args;
    }
    let mut lifted = args[at..].to_vec();
    lifted.extend_from_slice(&args[..at]);
    lifted
}

/// Take --window, --socket and --id-format out of a command line. `--id-format` only has to
/// be accepted: ids here are always plain numbers. move-workspace-to-window keeps its
/// --window, since there it names the window the workspace goes to.
pub(crate) fn take_globals(args: &[String]) -> Result<(Vec<String>, Target), String> {
    let keep_window = args.iter().any(|arg| arg == "move-workspace-to-window");
    let (mut rest, mut target) = (Vec::new(), Target::default());
    let mut args = args.iter();

    while let Some(arg) = args.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_string())),
            None => (arg.as_str(), None),
        };
        if !GLOBALS.contains(&name) || (name == "--window" && keep_window) {
            rest.push(arg.clone());
            continue;
        }

        let value = inline.or_else(|| args.next().cloned());
        let value = value.ok_or_else(|| format!("{name} needs a value"))?;
        match name {
            "--window" => {
                let number = value.trim().rsplit(':').next().and_then(|n| n.parse().ok());
                target.window = Some(number.ok_or("--window takes a window number")?);
            }
            "--socket" => {
                target.socket = Some(value.trim().parse().map_err(|_| "--socket takes a port")?);
            }
            _ => {}
        }
    }
    Ok((rest, target))
}

/// Run a command line. Returns the exit code.
pub fn run(args: &[String]) -> i32 {
    let (mut out, mut err) = outputs();
    let (args, target) = match take_globals(args) {
        Ok(taken) => taken,
        Err(message) => {
            let _ = writeln!(err, "aiconsole: {message}");
            return 1;
        }
    };
    let args = &args[..];

    // Help and completion need no app.
    let first = args.first().map(String::as_str).unwrap_or_default();
    let named = args.get(1).map(String::as_str);
    let wants_help = args.iter().skip(1).any(|arg| arg == "--help") || named == Some("-h");
    let local = match first {
        "help" | "--help" | "-h" => match named.filter(|_| first == "help") {
            Some(name) => command_help(name).ok_or(format!("no command called {name}")),
            None => Ok(help_text()),
        },
        _ if wants_help && is_command(first) => command_help(first).ok_or("no such command".into()),
        "completion" if named == Some("powershell") => Ok(completion_script()),
        _ => Err(String::new()),
    };
    match local {
        Ok(text) => {
            let _ = writeln!(out, "{text}");
            return 0;
        }
        Err(message) if !message.is_empty() => {
            let _ = writeln!(err, "aiconsole: {message}");
            return 1;
        }
        Err(_) => {}
    }

    let chat = std::env::var("AICONSOLE_CHAT")
        .or_else(|_| std::env::var("CMUX_SURFACE_ID"))
        .ok();
    let folder = std::env::current_dir()
        .unwrap_or_default()
        .display()
        .to_string();

    // Commands that read files or reach more than one window run on this side (see cmds.rs).
    let json = args.iter().any(|arg| arg == "--json");
    let shown = |method: &str, result: Value| match json {
        true => result.to_string(),
        false => render(method, &result),
    };
    let outcome = match cmds::cli_side(args, &target, &settings_folder()) {
        Some(done) => done.map(|(method, result)| shown(method, result)),
        None => build_call(args, chat.as_deref(), &folder).and_then(|(method, params, json)| {
            let (port, token) = find_port_for(&settings_folder(), &target)?;
            let result = ask(port, &token, method, &params)?;

            Ok(if json {
                result.to_string()
            } else {
                render(method, &result)
            })
        }),
    };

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
pub(crate) fn outputs() -> (Box<dyn Write>, Box<dyn Write>) {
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
        // $PATH: searches the folders on PATH only; a plain `where` tries the current one first.
        format!("for /f \"delims=\" %%F in ('where $PATH:{program} 2^>nul') do ("),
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
pub(crate) fn cli_shim_text(app: &str) -> String {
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
    // `cmux` runs the same CLI, so scripts and habits from cmux work.
    std::fs::write(folder.join("cmux.cmd"), cli_shim_text(app))?;
    std::fs::write(folder.join("aiconsole.cmd"), cli_shim_text(app))?;

    // The copy `aiconsole install` put on PATH (see 33.7) keeps pointing at this app.
    let on_path = folder.with_file_name(cmds::CLI_FOLDER);
    if on_path.is_dir() {
        cmds::write_cli_shims(&on_path, app)?;
    }
    Ok(())
}

// 14.5 cmux's methods: sidebar state, notifications, tree and panes

/// How long `trigger-flash` lights a pane.
pub const FLASH: Duration = Duration::from_millis(900);

/// A pane's row keeps this many log lines.
const LOG_KEPT: usize = 100;

const LEVELS: [&str; 5] = ["info", "progress", "success", "warning", "error"];

/// Every method the app answers, cmux's names and the older ones, for `capabilities`.
const METHODS: &[&str] = &[
    "system.ping",
    "system.capabilities",
    "system.identify",
    "system.tree",
    "chat.list",
    "chat.new",
    "chat.focus",
    "chat.close",
    "chat.send_text",
    "chat.paste",
    "chat.send_key",
    "chat.read_screen",
    "status.set",
    "pane.list",
    "pane.focus",
    "pane.close",
    "pane.split",
    "pane.trigger_flash",
    "pane.surfaces",
    "surface.list",
    "surface.focus",
    "surface.new",
    "surface.close",
    "surface.rename",
    "surface.move",
    "surface.reorder",
    "surface.split",
    "surface.drag_to_split",
    "surface.send_text",
    "surface.send_key",
    "workspace.equalize",
    "notify",
    "notification.create",
    "notification.list",
    "notification.clear",
    "notification.mark_read",
    "notification.jump_to_unread",
    "sidebar.set_status",
    "sidebar.clear_status",
    "sidebar.list_status",
    "sidebar.set_progress",
    "sidebar.clear_progress",
    "sidebar.log",
    "sidebar.list_log",
    "sidebar.clear_log",
    "sidebar.state",
    "workspace.list",
    "workspace.current",
    "workspace.new",
    "workspace.create",
    "workspace.select",
    "workspace.close",
    "workspace.rename",
    "workspace.ssh",
    "chat.upload",
    "workspace_group.list",
    "workspace_group.create",
    "workspace_group.rename",
    "workspace_group.collapse",
    "workspace_group.expand",
    "workspace_group.add",
    "workspace_group.remove",
    "workspace_group.delete",
    "workspace_group.new_workspace",
    "preview.open",
    "diff.open",
    "chat.image",
    "workspace_group.pin",
    "workspace_group.color",
    "pane.break",
    "pane.join",
    "pane.swap",
    "window.info",
    "window.new",
    "window.show",
    "window.fullscreen",
    "window.url",
];

/// cmux's names for a method or a param, as ours: `workspace.create` is `workspace.new`,
/// and `workspace_id` or `surface_id` in params name the workspace or the tab (`chat`).
fn normalize(method: &str, params: &Value) -> (String, Value) {
    let method = match method {
        "workspace.create" => "workspace.new",
        "notification.create" => "notify",
        "pane.focus" | "surface.focus" => "chat.focus",
        "pane.close" | "surface.close" => "chat.close",
        "surface.send_text" => "chat.send_text",
        "surface.send_key" => "chat.send_key",
        "surface.split" => "pane.split",
        other => other,
    };

    let mut params = params.clone();
    if let Some(map) = params.as_object_mut() {
        // A pane is named by any of its tabs, so `pane_id` names a tab too when no other
        // is given; surface.move takes both.
        if let Some(pane) = map.get("pane_id").cloned() {
            map.entry("pane").or_insert(pane);
        }
        let names = [
            ("workspace_id", "workspace"),
            ("surface_id", "chat"),
            ("group_id", "group"),
            ("panel_id", "chat"),
            ("pane_id", "chat"),
        ];
        for (from, to) in names {
            if let Some(value) = map.remove(from) {
                map.entry(to).or_insert(value);
            }
        }
    }
    (method.to_string(), params)
}

/// The side a split goes.
pub(crate) fn direction_named(name: &str) -> Result<Dir, String> {
    match name {
        "right" => Ok(Dir::Right),
        "left" => Ok(Dir::Left),
        "down" => Ok(Dir::Down),
        "up" => Ok(Dir::Up),
        _ => Err("direction must be left, right, up or down".into()),
    }
}

/// The text of a screen: blank rows at the end dropped, then only the last `lines`.
fn last_lines(rows: &mut Vec<String>, lines: Option<&Value>) -> String {
    while rows.last().is_some_and(|row| row.trim().is_empty()) {
        rows.pop();
    }

    let wanted = lines.and_then(|n| n.as_u64().or_else(|| n.as_str()?.trim().parse().ok()));
    if let Some(wanted) = wanted {
        let skip = rows.len().saturating_sub(wanted as usize);
        rows.drain(..skip);
    }
    rows.join("\n")
}

/// A number given as a number or as text.
pub(crate) fn float_param(params: &Value, name: &str) -> Option<f64> {
    let value = params.get(name)?;
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
}

/// A color word or #rrggbb, as the number gpui paints with.
pub(crate) fn parse_color(name: &str) -> Option<u32> {
    if let Some(hex) = name.strip_prefix('#') {
        return (hex.len() == 6)
            .then(|| u32::from_str_radix(hex, 16).ok())
            .flatten();
    }

    let color = match name.to_lowercase().as_str() {
        "red" => 0xf85149,
        "green" => 0x3fb950,
        "yellow" => 0xd29922,
        "blue" => 0x58a6ff,
        "orange" => 0xdb6d28,
        "purple" => 0xbc8cff,
        "cyan" => 0x39c5cf,
        "gray" | "grey" => 0x8b949e,
        "white" => 0xe6edf3,
        _ => return None,
    };
    Some(color)
}

/// A status pill on a pane's row: `set-status build ok --icon hammer --color green`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Pill {
    key: String,
    value: String,
    icon: String,
    color: String,
    priority: i64,
}

impl Pill {
    /// A plain pill: a key and its words.
    pub(crate) fn new(key: &str, value: &str) -> Self {
        let (icon, color) = (String::new(), String::new());
        Self {
            key: key.into(),
            value: value.into(),
            icon,
            color,
            priority: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Progress {
    value: f64,
    label: String,
}

#[derive(Clone, Debug, PartialEq)]
struct LogLine {
    level: String,
    source: String,
    message: String,
}

/// What scripts put on a pane's sidebar row: pills, a progress bar and a short log.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct SideState {
    pills: Vec<Pill>,
    progress: Option<Progress>,
    log: Vec<LogLine>,
}

impl SideState {
    /// A pill with a key already here replaces it, so a script can keep updating one.
    pub(crate) fn set_status(&mut self, pill: Pill) {
        match self.pills.iter_mut().find(|old| old.key == pill.key) {
            Some(old) => *old = pill,
            None => self.pills.push(pill),
        }
    }

    /// Says whether there was one.
    fn clear_status(&mut self, key: &str) -> bool {
        let before = self.pills.len();
        self.pills.retain(|pill| pill.key != key);
        self.pills.len() != before
    }

    fn push_log(&mut self, line: LogLine) {
        self.log.push(line);
        if self.log.len() > LOG_KEPT {
            self.log.remove(0);
        }
    }

    /// Highest priority first; equal ones stay in the order they were set.
    fn sorted_pills(&self) -> Vec<&Pill> {
        let mut pills: Vec<&Pill> = self.pills.iter().collect();
        pills.sort_by_key(|pill| std::cmp::Reverse(pill.priority));
        pills
    }

    fn pills_json(&self) -> Value {
        let pills = self.sorted_pills().into_iter().map(|pill| {
            json!({
                "key": pill.key, "value": pill.value, "icon": pill.icon,
                "color": pill.color, "priority": pill.priority,
            })
        });
        Value::Array(pills.collect())
    }

    fn progress_json(&self) -> Value {
        match &self.progress {
            Some(progress) => json!({ "value": progress.value, "label": progress.label }),
            None => Value::Null,
        }
    }

    fn log_json(&self, limit: Option<usize>) -> Value {
        let skip = limit.map_or(0, |limit| self.log.len().saturating_sub(limit));
        let lines = self.log.iter().skip(skip).map(
            |line| json!({ "level": line.level, "source": line.source, "message": line.message }),
        );
        Value::Array(lines.collect())
    }
}

/// The pill a set-status request describes, refused when its color is unknown.
fn pill_from(params: &Value) -> Result<Pill, String> {
    let text = |name: &str| {
        params
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let key = text_param(params, "key")?.to_string();

    let color = text("color");
    if !color.is_empty() && parse_color(&color).is_none() {
        return Err(format!("unknown color: {color}"));
    }
    let priority = float_param(params, "priority").map_or(0, |number| number as i64);

    Ok(Pill {
        key,
        value: text("value"),
        icon: text("icon"),
        color,
        priority,
    })
}

/// How a pane's row shows its pills, progress bar and last log line. None when it has none.
pub fn side_view(side: &SideState, cx: &gpui::App) -> Option<Div> {
    if side.pills.is_empty() && side.progress.is_none() && side.log.is_empty() {
        return None;
    }
    let mut column = div().flex().flex_col().gap_1().mt_1();

    if !side.pills.is_empty() {
        let pills = side.sorted_pills().into_iter().map(|pill| {
            // A short icon (an emoji or a letter) shows as it is, and a known name (hammer,
            // checkmark...) as its sign; any other name is left out.
            let icon = super::sidebar::icon_glyph(&pill.icon);
            let shown = format!("{icon} {}: {}", pill.key, pill.value);
            let room = px(super::row_text_width() - 8.);
            let shown = super::ellipsized(shown.trim(), room, super::SMALL, cx);
            let color = parse_color(&pill.color).unwrap_or(0xc9d1d9);
            div()
                .px_1()
                .rounded_sm()
                .bg(rgb(0x0d1117))
                .text_xs()
                .text_color(rgb(color))
                .whitespace_nowrap()
                .child(shown)
        });
        column = column.child(div().flex().flex_wrap().gap_1().children(pills));
    }

    if let Some(progress) = &side.progress {
        let fill = div()
            .h_full()
            .w(relative(progress.value as f32))
            .rounded_full()
            .bg(rgb(0x58a6ff));
        let bar = div()
            .w_full()
            .h(px(4.))
            .rounded_full()
            .bg(rgb(0x0d1117))
            .child(fill);
        column = column.child(bar);
        if !progress.label.is_empty() {
            let room = px(super::row_text_width());
            let words = super::ellipsized(&progress.label, room, super::SMALL, cx);
            let label = div().text_xs().text_color(rgb(0x8b949e)).child(words);
            column = column.child(label);
        }
    }

    if let Some(line) = side.log.last() {
        let color = match line.level.as_str() {
            "error" => 0xf85149,
            "warning" => 0xd29922,
            "success" => 0x3fb950,
            "progress" => 0x58a6ff,
            _ => 0x8b949e,
        };
        let words = super::ellipsized(&line.message, px(super::row_text_width()), super::SMALL, cx);
        let text = div().text_xs().text_color(rgb(color)).child(words);
        column = column.child(text);
    }
    Some(column)
}

/// A split tree as JSON: `{"pane": id}` or `{"split": "across"|"down", first, second}`.
fn layout_json(node: &Node) -> Value {
    match node {
        Node::Pane(id) => json!({ "pane": id }),
        Node::Split {
            across,
            share,
            first,
            second,
        } => json!({
            "split": if *across { "across" } else { "down" },
            "share": share,
            "first": layout_json(first),
            "second": layout_json(second),
        }),
    }
}

impl AiConsole {
    /// The methods that cmux has and the first ones did not.
    fn cmux_method(
        &mut self,
        method: &str,
        params: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        match method {
            "system.capabilities" => {
                let methods =
                    [METHODS, &browser::METHODS, cmds::METHODS, agentcli::METHODS].concat();
                Ok(json!({
                    "name": "aiconsole", "protocol": 1, "transport": "tcp+token",
                    "methods": methods,
                }))
            }
            "system.identify" => self.identify(params),
            "system.tree" => self.tree(params),

            "workspace.current" => Ok(self.workspace_json(self.active)),
            "workspace.close" => {
                let id = number_param(params, "workspace")?;
                let index = self
                    .workspace_index(id)
                    .ok_or_else(|| format!("no workspace {id}"))?;
                self.close_workspace(index, cx);
                Ok(json!({}))
            }
            "workspace.rename" => {
                let name = text_param(params, "name")?.trim();
                if name.is_empty() {
                    return Err("the name is empty".into());
                }
                let index = self.workspace_at(params)?;
                self.workspaces[index].name = Some(name.to_string().into());
                Ok(json!({}))
            }

            // One row per pane, by the tab it shows, with its tabs in order.
            "pane.list" => {
                let workspace = &self.workspaces[self.workspace_at(params)?];
                let rows = workspace.panes().into_iter().filter_map(|pane| {
                    let mut row = self.pane_json(pane)?;
                    row["tabs"] = json!(workspace.tabs_of(pane));
                    Some(row)
                });
                Ok(Value::Array(rows.collect()))
            }
            "pane.split" => self.pane_split(params, cx),
            "pane.trigger_flash" => {
                let id = self.known_chat(params)?;
                if let Some(chat) = self.chats.iter_mut().find(|chat| chat.id == id) {
                    chat.flashed = Some(Instant::now());
                }
                // Draw once more when the flash ends, so the border goes back.
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(FLASH).await;
                    let _ = this.update(cx, |_, cx| cx.notify());
                })
                .detach();
                Ok(json!({}))
            }

            "notification.list" => Ok(self.notification_list()),
            "notification.clear" => {
                let cleared = self.notes.len();
                self.notes.clear();
                self.chats.iter_mut().for_each(|chat| chat.unread = 0);
                Ok(json!({ "cleared": cleared }))
            }
            "notification.mark_read" => {
                match self.opt_chat(params)? {
                    Some(id) => self.mark_read(id),
                    None => self.chats.iter_mut().for_each(|chat| chat.unread = 0),
                }
                Ok(json!({}))
            }
            "notification.jump_to_unread" => Ok(match self.jump_to_unread() {
                Some(chat) => json!({ "jumped": true, "chat": chat }),
                None => json!({ "jumped": false }),
            }),

            "sidebar.set_status" => {
                let pill = pill_from(params)?;
                self.chat_mut(params)?.side.set_status(pill);
                Ok(json!({}))
            }
            "sidebar.clear_status" => {
                let key = text_param(params, "key")?;
                let cleared = self.chat_mut(params)?.side.clear_status(key);
                Ok(json!({ "cleared": cleared }))
            }
            "sidebar.list_status" => Ok(self.chat_mut(params)?.side.pills_json()),
            "sidebar.set_progress" => {
                let value = float_param(params, "value").ok_or("missing param: value")?;
                if !(0.0..=1.0).contains(&value) {
                    return Err("progress must be between 0 and 1".into());
                }
                let label = params
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let progress = Progress {
                    value,
                    label: label.to_string(),
                };
                self.chat_mut(params)?.side.progress = Some(progress);
                Ok(json!({}))
            }
            "sidebar.clear_progress" => {
                self.chat_mut(params)?.side.progress = None;
                Ok(json!({}))
            }
            "sidebar.log" => {
                let message = text_param(params, "message")?.trim().to_string();
                if message.is_empty() {
                    return Err("the message is empty".into());
                }
                let word = |name: &str| params.get(name).and_then(Value::as_str);
                let level = word("level").unwrap_or("info").to_string();
                if !LEVELS.contains(&level.as_str()) {
                    return Err(format!("level must be one of {}", LEVELS.join(", ")));
                }
                let source = word("source").unwrap_or_default().to_string();
                self.chat_mut(params)?.side.push_log(LogLine {
                    level,
                    source,
                    message,
                });
                Ok(json!({}))
            }
            "sidebar.list_log" => {
                let limit = float_param(params, "limit").map(|limit| limit as usize);
                Ok(self.chat_mut(params)?.side.log_json(limit))
            }
            "sidebar.clear_log" => {
                self.chat_mut(params)?.side.log.clear();
                Ok(json!({}))
            }
            "sidebar.state" => self.sidebar_state(params),

            // Everything else cmux has that is in cmds.rs.
            _ => self.more_method(method, params, cx),
        }
    }

    /// The pane named by `chat`, if the request names one.
    pub(crate) fn opt_chat(&self, params: &Value) -> Result<Option<u64>, String> {
        match params.get("chat") {
            None | Some(Value::Null) => Ok(None),
            Some(_) => self.known_chat(params).map(Some),
        }
    }

    /// The workspace a request is about, by place in the list: the one named by
    /// `workspace`, else the one holding the pane `chat`, else the one on screen.
    pub(crate) fn workspace_at(&self, params: &Value) -> Result<usize, String> {
        if params
            .get("workspace")
            .is_some_and(|value| !value.is_null())
        {
            let id = number_param(params, "workspace")?;
            return self
                .workspace_index(id)
                .ok_or_else(|| format!("no workspace {id}"));
        }
        match self.opt_chat(params)? {
            Some(chat) => self
                .workspace_of(chat)
                .ok_or_else(|| format!("no chat {chat}")),
            None => Ok(self.active),
        }
    }

    pub(crate) fn workspace_of(&self, chat: u64) -> Option<usize> {
        self.workspaces
            .iter()
            .position(|workspace| workspace.chats().contains(&chat))
    }

    /// Which workspace, pane and tab have the keys, and which tab asked.
    pub(crate) fn identify(&self, params: &Value) -> Result<Value, String> {
        let caller = self.opt_chat(params)?;
        let place = |chat: u64| {
            let (workspace, pane) = match self.place_of(chat) {
                Ok((index, pane)) => (Some(self.workspaces[index].id), Some(pane)),
                Err(_) => (None, None),
            };
            json!({ "workspace": workspace, "pane": pane, "surface": chat })
        };

        Ok(json!({
            "app": "aiconsole",
            "version": env!("CARGO_PKG_VERSION"),
            "focused": self.focused.map(place),
            "caller": caller.map(place),
        }))
    }

    /// A tab's row: a terminal's, or a browser's with its page's address where a terminal
    /// has its folder (see 20). None for an id that is neither.
    fn pane_json(&self, id: u64) -> Option<Value> {
        let focused = self.focused == Some(id);
        if let Some(browser) = self.web.get(id) {
            return Some(json!({
                "id": id,
                "kind": "browser",
                "name": browser.label().as_ref(),
                "status": "Browser",
                "focused": focused,
                "unread": 0,
                "folder": browser.url(),
                "url": browser.url(),
            }));
        }

        if let Some(panel) = self.panels.get(id) {
            let is_diff = matches!(panel.body, crate::panel::Body::Diff(_));
            let kind = if is_diff { "diff" } else { "preview" };
            return Some(json!({
                "id": id,
                "kind": kind,
                "name": panel.label().as_ref(),
                "status": kind,
                "focused": focused,
                "unread": 0,
                "folder": panel.path().display().to_string(),
            }));
        }

        let chat = self.chats.iter().find(|chat| chat.id == id)?;
        Some(json!({
            "id": id,
            "kind": "terminal",
            "name": chat.label().as_ref(),
            "status": chat.status.label(),
            "focused": focused,
            "unread": chat.unread,
            "folder": chat.info.folder.display().to_string(),
            "branch": chat.info.branch,
        }))
    }

    /// Every workspace with its split layout, its panes and their tabs, and which tab asked.
    fn tree(&self, params: &Value) -> Result<Value, String> {
        let identity = self.identify(params)?;
        let workspaces = self
            .workspaces
            .iter()
            .enumerate()
            .map(|(index, workspace)| {
                let json_of = |id: u64| self.pane_json(id);
                let panes = workspace.panes().into_iter().filter_map(|pane| {
                    let mut row = json_of(pane)?;
                    let tabs = workspace.tabs_of(pane).into_iter().filter_map(json_of);
                    row["tabs"] = Value::Array(tabs.collect());
                    Some(row)
                });
                json!({
                    "id": workspace.id,
                    "name": workspace.title().as_ref(),
                    "active": index == self.active,
                    "zoomed": workspace.zoomed,
                    "layout": workspace.as_splits().map(|node| layout_json(&node)),
                    "panes": panes.collect::<Vec<_>>(),
                })
            });
        Ok(json!({ "caller": identity["caller"], "workspaces": workspaces.collect::<Vec<_>>() }))
    }

    pub(crate) fn workspace_json(&self, index: usize) -> Value {
        let workspace = &self.workspaces[index];
        json!({
            "id": workspace.id,
            "name": workspace.title().as_ref(),
            "folder": workspace.folder.display().to_string(),
            "active": index == self.active,
            "panes": workspace.panes(),
            "unread": self.unread_in(workspace),
            "group": workspace.group,
        })
    }

    fn notification_list(&self) -> Value {
        let notes = self.notes.iter().enumerate().map(|(index, note)| {
            let workspace = self
                .workspace_of(note.chat)
                .map(|at| self.workspaces[at].id);
            json!({
                "index": index,
                "chat": note.chat,
                "chat_name": note.chat_name.as_ref(),
                "workspace": workspace,
                "title": note.title.as_ref(),
                "body": note.body.as_ref(),
                "seconds_ago": note.at.elapsed().as_secs(),
                "unread": self.chats.iter().any(|chat| chat.id == note.chat && chat.unread > 0),
            })
        });
        Value::Array(notes.collect())
    }

    /// Everything the sidebar shows for a workspace's panes.
    fn sidebar_state(&self, params: &Value) -> Result<Value, String> {
        let index = self.workspace_at(params)?;
        let workspace = &self.workspaces[index];
        let ids = workspace.chats();

        let panes = ids.into_iter().filter_map(|id| {
            let mut pane = self.pane_json(id)?;
            if let Some(chat) = self.chats.iter().find(|chat| chat.id == id) {
                pane["ports"] = json!(chat.info.ports);
                pane["status_pills"] = chat.side.pills_json();
                pane["progress"] = chat.side.progress_json();
                pane["log"] = chat.side.log_json(None);
            }
            Some(pane)
        });
        Ok(json!({ "workspace": workspace.id, "panes": panes.collect::<Vec<_>>() }))
    }

    /// Split a pane toward `direction` and start a terminal in the new half, in whichever
    /// workspace holds the pane, without bringing that workspace on screen.
    pub(crate) fn pane_split(
        &mut self,
        params: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let dir = direction_named(text_param(params, "direction")?)?;
        let target = match self.opt_chat(params)? {
            Some(chat) => chat,
            None => self.focused.ok_or("no pane to split")?,
        };
        // A hidden tab splits the pane that holds it.
        let (index, target) = self.place_of(target)?;
        if self.workspaces[index].panes().len() >= MAX_CHATS {
            return Err(format!("this workspace already has {MAX_CHATS} panes"));
        }

        // The terminal opens in the workspace on screen, so point that at the pane's own
        // for a moment. It starts in the workspace's folder, or in `folder` when given.
        let (was_active, was_focused) = (self.active, self.focused);
        self.active = index;
        self.focused = Some(target);
        let folder = params
            .get("folder")
            .and_then(Value::as_str)
            .map(PathBuf::from);
        let folder = folder.filter(|folder| folder.is_dir());
        let home =
            folder.map(|folder| std::mem::replace(&mut self.workspaces[index].folder, folder));
        let made = self.open_terminal_at(Some((dir.across(), !dir.forward())), cx);
        if let Some(home) = home {
            self.workspaces[index].folder = home;
        }

        let command = params.get("command").and_then(Value::as_str);
        if let (Some(id), Some(command)) = (made, command)
            && let Some(chat) = self.chats.iter_mut().find(|chat| chat.id == id)
        {
            chat.paste(command);
            let _ = chat.hidden.writer.write_all(b"\r");
        }

        if index != was_active {
            self.active = was_active;
            self.focused = was_focused;
            self.workspaces[index].focused = made;
        }

        let id = self.started(made)?;
        Ok(json!({ "chat": id, "workspace": self.workspaces[index].id }))
    }
}

// 14.6 Tests

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::printed;
    use crate::{fresh_path, listen_for_hooks, start_hidden_terminal};

    /// The SID text of each entry in a file's access list.
    fn file_entries(file: &Path) -> Vec<String> {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Security::Authorization::{
            ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT,
        };
        use windows::Win32::Security::{
            ACCESS_ALLOWED_ACE, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
            DACL_SECURITY_INFORMATION, GetAce, GetAclInformation, PSECURITY_DESCRIPTOR, PSID,
        };
        let name: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
        let mut entries = Vec::new();
        unsafe {
            let mut acl: *mut ACL = std::ptr::null_mut();
            let mut descriptor = PSECURITY_DESCRIPTOR::default();
            let code = GetNamedSecurityInfoW(
                windows::core::PCWSTR(name.as_ptr()),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(&mut acl),
                None,
                &mut descriptor,
            );
            assert!(code.is_ok(), "{code:?}");
            let mut info = ACL_SIZE_INFORMATION::default();
            let size = std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32;
            let room = (&mut info as *mut ACL_SIZE_INFORMATION).cast();
            GetAclInformation(acl, room, size, AclSizeInformation).unwrap();
            for at in 0..info.AceCount {
                let mut ace = std::ptr::null_mut();
                GetAce(acl, at, &mut ace).unwrap();
                let sid = PSID((&raw mut (*ace.cast::<ACCESS_ALLOWED_ACE>()).SidStart).cast());
                let mut text = windows::core::PWSTR::null();
                ConvertSidToStringSidW(sid, &mut text).unwrap();
                entries.push(text.to_string().unwrap());
            }
        }
        entries
    }

    #[test]
    fn a_token_file_is_readable_by_the_current_user_alone() {
        let settings = std::env::temp_dir().join(format!("aic-private-{}", std::process::id()));
        write_port_file(&settings, 4000, "secret", 1).unwrap();

        let file = ports_folder(&settings).join(format!("{}-1.txt", std::process::id()));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "4000\nsecret\n1");
        assert_eq!(
            file_entries(&file),
            [user_sid_text().unwrap()],
            "who may open it"
        );
        let _ = std::fs::remove_dir_all(&settings);
    }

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
        assert_eq!(
            (ok["id"].clone(), ok["ok"].clone()),
            (json!(5), json!(true))
        );
        assert_eq!(ok["result"]["pong"], true);

        // The chat can be a number or a number in quotes.
        let send = r#"{"id":1,"method":"chat.send_text","params":{"chat":"3","text":"dir"}}"#;
        let sent = reply(send);
        assert_eq!(sent["result"], json!({ "chat": 3, "text": "dir" }));

        // Each refusal says why, and keeps the request's id when it has one.
        let unknown = reply(r#"{"id":2,"method":"nope"}"#);
        assert_eq!(
            (unknown["ok"].clone(), unknown["id"].clone()),
            (json!(false), json!(2))
        );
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

        assert_eq!(
            build("send hi", None).unwrap_err(),
            "which chat? use --chat N"
        );
        assert_eq!(
            build("focus --chat", None).unwrap_err(),
            "--chat needs a value"
        );
        assert!(is_command("read-screen") && !is_command("notifyy"));

        // Workspaces: listed, made, and picked by a plain number or --workspace.
        assert_eq!(build("list-workspaces", None).unwrap().0, "workspace.list");
        assert_eq!(build("new-workspace", None).unwrap().0, "workspace.new");
        let (method, params, _) = build("select-workspace 4", None).unwrap();
        assert_eq!(
            (method, params),
            ("workspace.select", json!({ "workspace": "4" }))
        );
        let (_, params, _) = build("select-workspace --workspace 5", None).unwrap();
        assert_eq!(params, json!({ "workspace": "5" }));
        let missing = build("select-workspace", None).unwrap_err();
        assert_eq!(missing, "which workspace? use --workspace N");
        assert!(is_command("select-workspace"));
    }

    #[test]
    fn a_call_with_a_word_missing_or_wrong_is_a_usage_error() {
        let line = |text: &str| -> Vec<String> { text.split(' ').map(String::from).collect() };
        let build = |text: &str| build_call(&line(text), Some("1"), r"C:\here");

        for bare in ["send", "send-key", "set-status", "paste", "log"] {
            let said = build(bare).unwrap_err();
            assert!(
                said.starts_with(&format!("{bare} needs ")),
                "{bare}: {said}"
            );
        }
        assert!(
            build("notify --body B")
                .unwrap_err()
                .starts_with("notify needs title")
        );
        assert!(build("notify --title T").is_ok());

        for bad in ["notakey", "ctrl+"] {
            let said = build(&format!("send-key {bad}")).unwrap_err();
            assert!(said.contains("not a key"), "{bad}: {said}");
        }
        for good in ["enter", "ctrl-c", "up", "f5", "a", "shift-tab"] {
            assert!(build(&format!("send-key {good}")).is_ok(), "{good}");
        }

        assert_eq!(
            build("read-screen --lines abc").unwrap_err(),
            "--lines takes a number"
        );
        assert!(build("read-screen --lines 20").is_ok());

        let nowhere = std::env::temp_dir().join("aic-no-such-folder");
        let said = build(&format!("new --folder {}", nowhere.display())).unwrap_err();
        assert!(said.starts_with("no folder "), "{said}");
        let there = std::env::temp_dir();
        assert!(build(&format!("new --folder {}", there.display())).is_ok());
    }

    #[test]
    fn help_fits_a_pane_of_80_columns() {
        let widest = |text: &str| {
            text.lines()
                .map(|line| line.chars().count())
                .max()
                .unwrap_or(0)
        };
        assert!(widest(&help_text()) <= 80, "{}", widest(&help_text()));
        for (name, ..) in every_command() {
            let help = command_help(name).unwrap();
            assert!(widest(&help) <= 80, "{name}: {}", widest(&help));
        }
    }

    #[test]
    fn tab_commands_become_requests() {
        let line = |text: &str| -> Vec<String> { text.split(' ').map(String::from).collect() };
        let build = |text: &str, chat: Option<&str>| build_call(&line(text), chat, r"C:\here");

        // cmux's names. A surface is a tab, named like any chat; a surface left off is the
        // pane's own, else the app takes the one with the keys.
        let (method, params, _) = build("list-panels", Some("7")).unwrap();
        assert_eq!((method, params), ("surface.list", json!({ "chat": "7" })));
        let (method, params, _) = build("focus-panel --panel 4", None).unwrap();
        assert_eq!((method, params), ("chat.focus", json!({ "chat": "4" })));
        let (method, params, _) = build("rename-tab --title build", Some("7")).unwrap();
        assert_eq!(params, json!({ "chat": "7", "title": "build" }));
        assert_eq!(method, "surface.rename");
        let (_, params, _) = build("rename-tab my build", None).unwrap();
        assert_eq!(params, json!({ "title": "my build" }));
        let (method, params, _) = build("close-surface", Some("7")).unwrap();
        assert_eq!((method, params), ("chat.close", json!({ "chat": "7" })));

        // --pane says where a tab goes, so it never names the tab that moves.
        let (method, params, _) = build("move-surface --pane 2", Some("5")).unwrap();
        let want = json!({ "chat": "5", "pane": "2" });
        assert_eq!((method, params), ("surface.move", want));
        let (_, params, _) = build("move-surface --surface 5 --pane 2 --before 3", None).unwrap();
        assert_eq!(params, json!({ "chat": "5", "pane": "2", "before": "3" }));
        let (_, params, _) = build("reorder-surface 0", Some("3")).unwrap();
        assert_eq!(params, json!({ "chat": "3", "index": "0" }));
        let (method, params, _) = build("drag-surface-to-split up --pane 2", Some("3")).unwrap();
        let want = json!({ "chat": "3", "pane": "2", "direction": "up" });
        assert_eq!((method, params), ("surface.drag_to_split", want));
        assert!(build("drag-surface-to-split in", Some("3")).is_err());
        let (method, params, _) = build("list-pane-surfaces --pane 4", None).unwrap();
        assert_eq!(
            (method, params),
            ("pane.surfaces", json!({ "pane": "4", "chat": "4" }))
        );
        assert_eq!(
            build("equalize-splits", None).unwrap().0,
            "workspace.equalize"
        );
        assert_eq!(build("new-surface", None).unwrap().0, "surface.new");

        // A split goes to any of four sides of the pane, whichever tab names it.
        let (method, params, _) = build("new-split left", Some("3")).unwrap();
        let want = json!({ "chat": "3", "direction": "left" });
        assert_eq!((method, params), ("pane.split", want));

        // cmux's socket names for tabs reach the chat methods; pane_id names a pane.
        assert_eq!(normalize("surface.focus", &json!({})).0, "chat.focus");
        assert_eq!(normalize("surface.close", &json!({})).0, "chat.close");
        assert_eq!(normalize("surface.split", &json!({})).0, "pane.split");
        let (method, params) = normalize("surface.send_text", &json!({ "surface_id": 4 }));
        assert_eq!(
            (method.as_str(), params),
            ("chat.send_text", json!({ "chat": 4 }))
        );
        let both = json!({ "surface_id": 4, "pane_id": 2 });
        assert_eq!(
            normalize("surface.move", &both).1,
            json!({ "chat": 4, "pane": 2 })
        );
        let pane = normalize("pane.focus", &json!({ "pane_id": 2 })).1;
        assert_eq!(pane, json!({ "chat": 2, "pane": 2 }));

        // `send --surface` reaches the same chat as --chat.
        let (_, params, _) = build("send --surface 6 ls", None).unwrap();
        assert_eq!(params, json!({ "chat": "6", "text": "ls" }));

        assert_eq!(
            build("move-surface", None).unwrap_err(),
            "which pane? use --pane N"
        );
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
        assert_eq!(
            render("surface.new", &json!({ "surface": 12 })),
            "surface 12"
        );

        // A pane lists its tabs after its line; a pane with one tab reads as before.
        let panes = json!([
            { "id": 4, "name": "build", "status": "Ready", "folder": "C:\\b", "focused": true,
              "tabs": [1, 4, 9] },
            { "id": 2, "name": "git", "status": "Ready", "folder": "C:\\b", "focused": false,
              "tabs": [2] },
        ]);
        let want = "* 4  build  Ready  C:\\b  tabs 1,4,9\n  2  git  Ready  C:\\b";
        assert_eq!(render("pane.list", &panes), want);

        // The tree gives a pane with tabs a line per tab, the shown one and the caller marked.
        let tab = |id: u64, name: &str| json!({ "id": id, "name": name, "status": "Ready", "focused": id == 4 });
        let tree = json!({
            "caller": { "workspace": 0, "pane": 4, "surface": 9 },
            "workspaces": [{
                "id": 0, "name": "w", "active": true, "layout": { "pane": 4 },
                "panes": [{ "id": 4, "name": "build", "status": "Ready", "focused": true,
                    "tabs": [tab(4, "build"), tab(9, "tests")] }],
            }],
        });
        let want = "workspace 0 \"w\" [active]\n  pane 4  2 tabs\n    \
                    tab 4  build  Ready [focused] [shown]\n    tab 9  tests  Ready <- you";
        assert_eq!(render("system.tree", &tree), want);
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
        assert_eq!(
            render("workspace.new", &json!({ "workspace": 7 })),
            "workspace 7"
        );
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
        let (port, ..) = listen_for_hooks(TOKEN).unwrap();
        write_port_file(&settings, port, "tok", 1).unwrap();
        assert_eq!(find_port(&settings), Ok((port, "tok".to_string())));

        remove_port_file(&settings);
        let _ = std::fs::remove_dir_all(&settings);
    }

    #[test]
    fn a_port_file_of_a_dead_process_is_deleted() {
        let settings = std::env::temp_dir().join(format!("aic-dead-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&settings);
        std::fs::create_dir_all(ports_folder(&settings)).unwrap();

        // The port still accepts connections (a stranger may own it now), but no process
        // has that id, so its file is not trusted with a token.
        let stranger = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = stranger.local_addr().unwrap().port();
        let file = ports_folder(&settings).join("4294967295-1.txt");
        std::fs::write(&file, format!("{port}\ntok\n1")).unwrap();

        assert_eq!(
            find_port(&settings),
            Err("AIConsole is not running".to_string())
        );
        assert!(!file.exists());
        let _ = std::fs::remove_dir_all(&settings);
    }

    #[test]
    fn a_flood_of_connections_cannot_starve_the_listener() {
        let (port, _news, calls) = listen_for_hooks(TOKEN).unwrap();
        std::thread::spawn(move || {
            while let Ok(call) = calls.recv_blocking() {
                let _ = call.reply.send(answer(&call.line, TOKEN, fake_table));
            }
        });

        use std::io::Read;

        // 200 clients connect and say nothing. Past the limit the listener closes them at
        // once; the others wait for a first line, which they never send.
        let idle: Vec<TcpStream> = (0..200)
            .map(|_| TcpStream::connect(("127.0.0.1", port)).unwrap())
            .collect();
        std::thread::sleep(Duration::from_millis(500));

        let mut closed = 0;
        for mut stream in &idle {
            stream
                .set_read_timeout(Some(Duration::from_millis(20)))
                .unwrap();
            let mut byte = [0u8; 1];
            if stream.read(&mut byte).is_ok_and(|n| n == 0) {
                closed += 1;
            }
        }
        assert!(
            closed >= 200 - crate::MAX_CONNECTIONS,
            "only {closed} were closed"
        );

        // Once the idle ones are gone a client with the token is answered.
        drop(idle);
        std::thread::sleep(Duration::from_millis(500));
        let ping = ask(port, TOKEN, "system.ping", &json!({}));
        assert_eq!(ping, Ok(json!({ "pong": true })));
    }

    #[test]
    fn each_window_has_its_own_port_file() {
        let settings = std::env::temp_dir().join(format!("aic-windows-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&settings);

        // Two windows of this run, each with a live listener.
        let (one, ..) = listen_for_hooks(TOKEN).unwrap();
        let (two, ..) = listen_for_hooks(TOKEN).unwrap();
        write_port_file(&settings, one, "a", 1).unwrap();
        write_port_file(&settings, two, "b", 2).unwrap();

        let mut numbers: Vec<u32> = live_windows(&settings).iter().map(|w| w.number).collect();
        numbers.sort_unstable();
        assert_eq!(numbers, [1, 2]);

        // Closing window 2 takes only its file away.
        remove_window_port_file(&settings, 2);
        let left: Vec<u32> = live_windows(&settings).iter().map(|w| w.number).collect();
        assert_eq!(left, [1]);

        // Ending the app takes the rest.
        remove_port_file(&settings);
        assert!(live_windows(&settings).is_empty());
        let _ = std::fs::remove_dir_all(&settings);
    }

    #[test]
    fn commands_reach_the_app_over_tcp() {
        let (port, news, calls) = listen_for_hooks(TOKEN).unwrap();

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
        assert_eq!(
            first,
            json!({ "id": 1, "ok": true, "result": { "pong": true } })
        );
        assert_eq!(second["error"], "unknown method: bogus");
        let third: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(third["error"], "missing or wrong token");

        // The same listener still takes a hook afterwards.
        let mut hook = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(hook, "4 {TOKEN}\n{{\"hook_event_name\":\"Stop\"}}").unwrap();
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
    fn a_slow_client_does_not_block_the_others() {
        let (port, _news, calls) = listen_for_hooks(TOKEN).unwrap();
        std::thread::spawn(move || {
            while let Ok(call) = calls.recv_blocking() {
                let _ = call.reply.send(answer(&call.line, TOKEN, fake_table));
            }
        });

        // This client sends half a line and stops; it holds its own thread only.
        let mut stuck = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stuck.write_all(b"{\"id\":1,").unwrap();

        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        writeln!(stream, "{}", signed(r#"{"id":2,"method":"system.ping"}"#)).unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        assert!(line.contains("pong"), "{line}");
    }

    #[test]
    fn a_hook_without_the_token_is_dropped() {
        let (port, news, _calls) = listen_for_hooks(TOKEN).unwrap();

        let mut bare = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(bare, "4\n{{\"hook_event_name\":\"Stop\"}}").unwrap();
        drop(bare);
        let mut wrong = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(wrong, "4 nope\n{{\"hook_event_name\":\"Stop\"}}").unwrap();
        drop(wrong);

        // The one with the token arrives, and it is the first thing that does.
        let mut real = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(real, "5 {TOKEN}\n{{\"hook_event_name\":\"Stop\"}}").unwrap();
        drop(real);
        assert_eq!(news.recv_blocking().unwrap().0, 5);
    }

    #[test]
    fn shims_carry_the_hook_settings() {
        let app = "C:/Apps/aiconsole.exe";

        let claude = shim_text(CLAUDE, app);
        assert!(claude.contains("where $PATH:claude"), "{claude}");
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
        let path = std::env::join_paths(dirs)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let env = [("PATH", path)];

        let words = ["cmd.exe", "/c", "claude", "hello"].map(String::from);
        let (mut hidden, output) = start_hidden_terminal(&words, &root, &env).unwrap();
        let text = printed(&mut hidden, &output);
        assert!(text.contains("REAL[--settings]"), "{text}");
        assert!(text.contains(r#"claude-hooks.json][hello]"#), "{text}");
        let _ = std::fs::remove_dir_all(&root);
    }

    fn call(text: &str, chat: Option<&str>) -> (&'static str, Value) {
        let args: Vec<String> = text.split(' ').map(String::from).collect();
        let (method, params, _) = build_call(&args, chat, r"C:\here").unwrap();
        (method, params)
    }

    #[test]
    fn sidebar_commands_become_requests() {
        let (method, params) = call("set-status build ok --color green --icon hammer", Some("4"));
        assert_eq!(method, "sidebar.set_status");
        let want = json!({
            "chat": "4", "key": "build", "value": "ok", "color": "green", "icon": "hammer",
        });
        assert_eq!(params, want);

        // The old form, `set-status TEXT --state S`, still sets the one status line.
        let (method, params) = call("set-status Building --state working", Some("4"));
        assert_eq!(method, "status.set");
        assert_eq!(
            params,
            json!({ "chat": "4", "text": "Building", "state": "working" })
        );
        // Its states are cmux's agent states, Idle and Error included (see 11b).
        let (method, params) = call("set-status Rate limited --state error", Some("4"));
        assert_eq!((method, &params["state"]), ("status.set", &json!("error")));
        assert_eq!(status_named("error"), Some(Status::Error));
        assert_eq!(status_named("Idle"), Some(Status::Idle));
        assert_eq!(status_named("needs_input"), Some(Status::NeedsYou));

        let (method, params) = call("set-progress 0.4 --label half", Some("4"));
        assert_eq!(method, "sidebar.set_progress");
        assert_eq!(
            params,
            json!({ "chat": "4", "value": "0.4", "label": "half" })
        );

        let (method, params) = call("log --level error --source ci step 2 failed", Some("4"));
        assert_eq!(method, "sidebar.log");
        let want = json!({
            "chat": "4", "message": "step 2 failed", "level": "error", "source": "ci",
        });
        assert_eq!(params, want);

        assert_eq!(
            call("clear-status build", Some("4")).0,
            "sidebar.clear_status"
        );
        assert_eq!(call("list-status", Some("4")).0, "sidebar.list_status");
        assert_eq!(
            call("clear-progress", Some("4")).0,
            "sidebar.clear_progress"
        );
        assert_eq!(call("list-log --limit 3", Some("4")).1["limit"], "3");
        assert_eq!(call("clear-log", Some("4")).0, "sidebar.clear_log");
        assert_eq!(
            call("sidebar-state --workspace 2", None).1,
            json!({ "workspace": "2" })
        );
    }

    #[test]
    fn cmux_options_and_commands_are_understood() {
        // --surface, --panel and --chat=N all name the pane.
        assert_eq!(call("send-key --surface 9 enter", None).1["chat"], "9");
        assert_eq!(call("send-key --chat=8 enter", None).1["chat"], "8");
        assert_eq!(call("focus-pane 5", None).1, json!({ "chat": "5" }));

        // A switch stands alone and does not eat the next word.
        let (method, params) = call("read-screen --scrollback --lines 20", Some("1"));
        assert_eq!(method, "chat.read_screen");
        assert_eq!(
            params,
            json!({ "chat": "1", "scrollback": true, "lines": "20" })
        );
        assert_eq!(call("send --paste hello there", Some("1")).0, "chat.paste");
        assert_eq!(call("paste hi", Some("1")).0, "chat.paste");

        let (method, params) = call("new-split left --command dir", Some("3"));
        assert_eq!(method, "pane.split");
        assert_eq!(
            params,
            json!({ "direction": "left", "command": "dir", "chat": "3" })
        );
        let args = ["new-split".to_string(), "sideways".to_string()];
        assert!(
            build_call(&args, None, "")
                .unwrap_err()
                .contains("left, right, up or down")
        );

        assert_eq!(
            call("notify --title T --subtitle S", Some("2")).1["subtitle"],
            "S"
        );
        assert_eq!(call("list-notifications", None).0, "notification.list");
        assert_eq!(call("clear-notifications", None).0, "notification.clear");
        assert_eq!(
            call("mark-notification-read", None).0,
            "notification.mark_read"
        );
        assert_eq!(
            call("jump-to-unread", None).0,
            "notification.jump_to_unread"
        );
        assert_eq!(call("trigger-flash", Some("6")).1, json!({ "chat": "6" }));

        assert_eq!(call("capabilities", None).0, "system.capabilities");
        assert_eq!(call("identify", Some("6")).1, json!({ "chat": "6" }));
        assert_eq!(call("tree", None).1, json!({}));
        assert_eq!(call("current-workspace", None).0, "workspace.current");
        assert_eq!(
            call("close-workspace 3", None).1,
            json!({ "workspace": "3" })
        );
        let (method, params) = call("rename-workspace My Work", Some("6"));
        assert_eq!(method, "workspace.rename");
        assert_eq!(params, json!({ "chat": "6", "name": "My Work" }));
        assert_eq!(call("list-panes", Some("6")).0, "pane.list");
    }

    #[test]
    fn workspace_group_commands_name_their_group_and_workspace() {
        let call = |line: &str| {
            let args: Vec<String> = line.split(' ').map(String::from).collect();
            let (method, params, _) = build_call(&args, None, "").unwrap();
            (method, params)
        };
        assert_eq!(call("workspace-group list").0, "workspace_group.list");
        assert_eq!(
            call("workspace-group create Big Plan"),
            ("workspace_group.create", json!({ "name": "Big Plan" }))
        );
        assert_eq!(
            call("workspace-group rename 4 New name"),
            (
                "workspace_group.rename",
                json!({ "group": "4", "name": "New name" })
            )
        );
        assert_eq!(
            call("workspace-group add 4 --workspace 9"),
            (
                "workspace_group.add",
                json!({ "group": "4", "workspace": "9" })
            )
        );
        assert_eq!(
            call("workspace-group add 4 9").1,
            json!({ "group": "4", "workspace": "9" })
        );
        assert_eq!(
            call("workspace-group remove 9"),
            ("workspace_group.remove", json!({ "workspace": "9" }))
        );
        assert_eq!(
            call("workspace-group delete 4 --close-workspaces").1,
            json!({ "group": "4", "close_workspaces": true })
        );
        assert_eq!(call("workspace-group delete 4").1, json!({ "group": "4" }));
        assert!(build_call(&["workspace-group".into(), "fold".into()], None, "").is_err());
        assert!(build_call(&["workspace-group".into(), "collapse".into()], None, "").is_err());
    }

    #[test]
    fn every_command_is_listed_and_every_method_is_advertised() {
        // Each help entry builds a request (given the words it needs), and the method it
        // names is one capabilities reports.
        for (name, ..) in every_command() {
            // `browser` takes a browser command first (see 20.8).
            let words = match *name {
                "browser" => "url",
                "workspace-group" => "list",
                "agent" => "sleep 1",
                "jump-to-prompt" => "up",
                "send-key" => "left",
                _ => "left 1",
            };
            let text = format!("{name} {words}");
            let args: Vec<String> = text.split(' ').map(String::from).collect();
            // These run on this side, with no app to ask (see 22).
            let local = [
                "list-windows",
                "focus-window",
                "install",
                "uninstall",
                "check-update",
                "update",
                "default-terminal",
                // These run before the app is asked anything (see 41 to 44).
                "host",
                "relay",
                "attach",
                "mux",
                // These need a word after them; agentcli.rs tests their calls.
                "agent",
                "session",
                "surface",
                "hooks",
                "skills",
            ];
            if matches!(*name, "help" | "completion") || local.contains(name) {
                continue;
            }
            // These run on the command line's side too (see cmds.rs).
            if cmds::is_cli_side(name) {
                continue;
            }
            let built = build_call(&args, Some("1"), "");
            let (method, ..) = built.unwrap_or_else(|e| panic!("{name}: {e}"));
            let known = METHODS.contains(&method)
                || browser::METHODS.contains(&method)
                || cmds::METHODS.contains(&method)
                || agentcli::METHODS.contains(&method);
            assert!(known, "{name} -> {method} is not in METHODS");
            assert!(is_command(name));
        }
        assert!(is_command("--help") && is_command("completion") && !is_command("nope"));

        let help = help_text();
        for (name, ..) in every_command() {
            assert!(help.contains(name), "--help lacks {name}");
        }

        // Every method name appears once.
        let mut sorted = METHODS.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), METHODS.len());
    }

    #[test]
    fn completion_names_every_command() {
        let script = completion_script();
        assert!(script.contains("Register-ArgumentCompleter"));
        assert!(script.contains("'aiconsole', cmux") || script.contains("aiconsole, cmux"));
        for (name, ..) in every_command() {
            assert!(script.contains(&format!("'{name}'")), "{name}");
        }
    }

    #[test]
    fn cmux_names_map_to_ours() {
        let (method, params) = normalize("workspace.create", &json!({}));
        assert_eq!(method, "workspace.new");
        assert_eq!(params, json!({}));

        let (method, _) = normalize("notification.create", &json!({ "title": "x" }));
        assert_eq!(method, "notify");
        assert_eq!(normalize("pane.focus", &json!({})).0, "chat.focus");

        let (_, params) = normalize("workspace.select", &json!({ "workspace_id": "3" }));
        assert_eq!(params, json!({ "workspace": "3" }));
        let (_, params) = normalize("chat.send_text", &json!({ "surface_id": 7, "text": "a" }));
        assert_eq!(params, json!({ "chat": 7, "text": "a" }));

        // An id already in our name wins over the alias.
        let (_, params) = normalize("x", &json!({ "chat": 1, "surface_id": 2 }));
        assert_eq!(params["chat"], 1);
    }

    #[test]
    fn row_state_is_kept_and_checked() {
        let mut side = SideState::default();
        let pill = |key: &str, value: &str, priority: i64| Pill {
            key: key.into(),
            value: value.into(),
            icon: String::new(),
            color: "green".into(),
            priority,
        };

        // A key set twice is one pill; higher priority sorts first; clearing says if it hit.
        side.set_status(pill("build", "running", 0));
        side.set_status(pill("tests", "ok", 5));
        side.set_status(pill("build", "ok", 0));
        let keys: Vec<&str> = side.sorted_pills().iter().map(|p| p.key.as_str()).collect();
        assert_eq!(keys, ["tests", "build"]);
        assert_eq!(side.pills_json()[1]["value"], "ok");
        assert!(side.clear_status("tests") && !side.clear_status("tests"));

        // The log keeps its newest lines only.
        for n in 0..LOG_KEPT + 5 {
            let (level, source) = ("info".to_string(), String::new());
            side.push_log(LogLine {
                level,
                source,
                message: n.to_string(),
            });
        }
        assert_eq!(side.log.len(), LOG_KEPT);
        assert_eq!(side.log[0].message, "5");
        assert_eq!(side.log_json(Some(2)).as_array().unwrap().len(), 2);
        assert_eq!(
            side.log_json(Some(2))[1]["message"],
            (LOG_KEPT + 4).to_string()
        );
        assert_eq!(side.progress_json(), Value::Null);

        // Colors: names and #rrggbb; anything else is refused with its name.
        assert_eq!(parse_color("Green"), Some(0x3fb950));
        assert_eq!(parse_color("#ff8800"), Some(0xff8800));
        assert_eq!(parse_color("#ff88"), None);
        let bad = pill_from(&json!({ "key": "k", "value": "v", "color": "mauve" }));
        assert_eq!(bad.unwrap_err(), "unknown color: mauve");
        let good = pill_from(&json!({ "key": "k", "value": "v", "priority": "3" })).unwrap();
        assert_eq!(good.priority, 3);
        assert_eq!(
            pill_from(&json!({ "value": "v" })).unwrap_err(),
            "missing param: key"
        );
    }

    #[test]
    fn a_split_goes_to_the_side_asked() {
        let order = |across, before| {
            let mut node = Node::Pane(1);
            node.split_at(1, 2, across, before);
            (node.panes(), layout_json(&node)["split"].clone())
        };
        assert_eq!(order(true, false), (vec![1, 2], json!("across")));
        assert_eq!(order(true, true), (vec![2, 1], json!("across")));
        assert_eq!(order(false, false), (vec![1, 2], json!("down")));
        assert_eq!(order(false, true), (vec![2, 1], json!("down")));

        // Left and up put the new pane before (`!forward`), across or stacked.
        let side = |name| direction_named(name).map(|dir| (dir.across(), !dir.forward()));
        assert_eq!(side("left"), Ok((true, true)));
        assert_eq!(side("up"), Ok((false, true)));
        assert_eq!(side("right"), Ok((true, false)));
        assert_eq!(side("down"), Ok((false, false)));
        assert!(direction_named("in").is_err());
    }

    #[test]
    fn screens_are_cut_to_the_last_lines() {
        let rows = || ["a", "b", "c", "", ""].map(String::from).to_vec();
        assert_eq!(last_lines(&mut rows(), None), "a\nb\nc");
        assert_eq!(last_lines(&mut rows(), Some(&json!("2"))), "b\nc");
        assert_eq!(last_lines(&mut rows(), Some(&json!(9))), "a\nb\nc");
    }

    #[test]
    fn new_results_read_as_plain_text() {
        let tree = json!({
            "caller": { "workspace": 0, "surface": 2 },
            "workspaces": [{
                "id": 0, "name": "merge", "active": true,
                "layout": { "split": "across", "share": 0.5,
                    "first": { "pane": 2 }, "second": { "pane": 1 } },
                "panes": [
                    { "id": 1, "name": "a", "status": "Ready", "focused": false },
                    { "id": 2, "name": "b", "status": "Working", "focused": true },
                ],
            }],
        });
        let want = "workspace 0 \"merge\" [active]\n  split across\n    \
                    pane 2  b  Working [focused] <- you\n    pane 1  a  Ready";
        assert_eq!(render("system.tree", &tree), want);

        let who = json!({
            "focused": { "workspace": 0, "pane": 2, "surface": 5 }, "caller": null,
        });
        let want = "focused  workspace 0  pane 2  surface 5\ncaller   none";
        assert_eq!(render("system.identify", &who), want);

        let notes = json!([{
            "index": 0, "chat": 3, "title": "Done", "body": "all green",
            "seconds_ago": 5, "unread": true,
        }]);
        assert_eq!(
            render("notification.list", &notes),
            "* 0  chat 3  Done  all green  5s ago"
        );
        assert_eq!(render("notification.list", &json!([])), "");

        let pills = json!([{
            "key": "build", "value": "ok", "icon": "", "color": "green", "priority": 0,
        }]);
        assert_eq!(
            render("sidebar.list_status", &pills),
            "build=ok icon= color=green priority=0"
        );
        let log = json!([{ "level": "info", "source": "ci", "message": "step 2" }]);
        assert_eq!(render("sidebar.list_log", &log), "info: [ci] step 2");

        let methods = ["system.ping", "notify"];
        let caps = json!({ "name": "aiconsole", "protocol": 1, "methods": methods });
        let want = "aiconsole protocol 1\nsystem.ping\nnotify";
        assert_eq!(render("system.capabilities", &caps), want);
        let nothing = json!({ "jumped": false });
        assert_eq!(
            render("notification.jump_to_unread", &nothing),
            "nothing unread"
        );
        assert_eq!(render("pane.split", &json!({ "chat": 4 })), "chat 4");

        let state = json!({
            "workspace": 0,
            "panes": [{
                "id": 1, "name": "a", "status": "Ready", "folder": "C:\\x", "branch": "main",
                "ports": [3000], "status_pills": pills, "progress": { "value": 0.4, "label": "" },
                "log": log,
            }],
        });
        let text = render("sidebar.state", &state);
        let parts = [
            "cwd C:\\x",
            "git main",
            "ports :3000",
            "status build=ok",
            "progress 0.4",
        ];
        for part in parts.into_iter().chain(["log info: [ci] step 2"]) {
            assert!(text.contains(part), "{part} in {text}");
        }
    }

    #[test]
    fn a_cmux_shim_runs_the_same_cli() {
        let folder = std::env::temp_dir().join(format!("aic-cmux-shim-{}", std::process::id()));
        write_shims(&folder, "C:/Apps/aiconsole.exe").unwrap();
        let cmux = std::fs::read_to_string(folder.join("cmux.cmd")).unwrap();
        let own = std::fs::read_to_string(folder.join("aiconsole.cmd")).unwrap();
        assert_eq!(cmux, own);
        let _ = std::fs::remove_dir_all(&folder);
    }
}

// Property tests (proptest).
#[cfg(test)]
mod props {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn request_lines_never_panic(line in "\\PC{0,200}") {
            let _ = parse_request(&line);
            let _ = answer(&line, "tok", |_, _| Ok(json!({})));
        }

        #[test]
        fn command_lines_never_panic(
            words in prop::collection::vec(
                prop_oneof![
                    "\\PC{0,12}",
                    prop::sample::select(vec![
                        "new", "split", "send", "read-screen", "list", "focus", "tab", "browser",
                        "--json", "--name", "--right", "--dir", "--", "-", "--x=y", "notify",
                    ]).prop_map(String::from),
                ],
                0..8,
            ),
            chat in prop::option::of("[0-9a-z]{0,4}"),
        ) {
            let _ = build_call(&words, chat.as_deref(), "C:/x");
            let mut with_browser = vec!["browser".to_string()];
            with_browser.extend(words);
            let _ = build_call(&with_browser, chat.as_deref(), "C:/x");
        }

        #[test]
        fn cli_colors_never_panic(text in "\\PC{0,20}") {
            let _ = parse_color(&text);
        }
    }
}
