// 19. Session restore
//
// Like cmux, the app writes what is open to %APPDATA%\AIConsole\session.json and opens it
// again on the next start: the window's place and size, the sidebar, the workspaces, each
// workspace's grid or split tree (with zoom, focus and font zoom), each pane's tabs (see 8d),
// and each tab's kind, folder, name, title, the name given by hand and, for a shell, its
// scrollback text (best effort, capped). A browser tab keeps its address and opens it
// again (see 20). A Claude or Codex pane also
// remembers the agent's session id from its hooks, so it starts again as
// `claude --resume <id>` or `codex resume <id>`, and so does an agent typed in a plain
// shell. A shell starts fresh in its saved folder.
//
// The file is read by hand (serde_json::Value) so a future field is ignored, and one bad
// pane drops that pane only. A file that can't be read at all is renamed session.bad.json
// and the app starts empty. Turn the agent resume off with aiconsole.json:
// {"terminal":{"autoResumeAgentSessions":false}}, as in cmux.
//
// To save a new kind of pane or add a field to one, change `pane_to_json`, `pane_from_json`
// (the file), `pane_save` and `restore_pane` (the app). Nothing else knows what a pane holds.
// A pane here is one terminal, so one tab; a pane of the layout is a `TabsSave`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ghostty_vt::Terminal;
use ghostty_vt::fmt::{Formatter, FormatterOptions};
use gpui::{Bounds, Context, Window, WindowBounds, point, px, size};
use serde_json::{Value, json};

use super::{
    AiConsole, CLAUDE, CODEX, Layout, Node, Tool, Workspace, chat_command, folder_name,
    home_folder, settings_file, settings_folder, shell_command,
};
use crate::agentcli::Binding;
use crate::shell;
use crate::ssh::Remote;

/// How often a change is looked for. A change is on disk within this long.
const SAVE_EVERY: Duration = Duration::from_secs(2);

/// The most scrollback kept per shell: its last lines, and at most this many bytes.
const SCROLLBACK_LINES: usize = 300;
const SCROLLBACK_BYTES: usize = 32 * 1024;

// 19.1 What is saved

#[derive(Clone, PartialEq, Debug)]
pub struct Session {
    pub window: Option<WindowSave>,
    pub sidebar_open: bool,
    /// The workspace on screen, by its place in the list.
    pub active: usize,
    pub workspaces: Vec<WorkspaceSave>,
    /// The sidebar's workspace groups, in order (see groups.rs).
    pub groups: Vec<GroupSave>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct GroupSave {
    pub name: String,
    pub collapsed: bool,
    pub pinned: bool,
    pub color: Option<u32>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct WindowSave {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub maximized: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub struct WorkspaceSave {
    pub name: Option<String>,
    pub folder: String,
    /// The host of an SSH workspace, as `Remote::to_words` gives it; empty for none.
    pub remote: Vec<String>,
    pub layout: LayoutSave,
    /// The zoomed and the focused pane, by their place in `layout.panes()`.
    pub zoomed: Option<usize>,
    pub focused: Option<usize>,
    /// Its font zoom in points (see 15b); 0 is none.
    pub zoom: f32,
    /// Its color, pin, description and status lane (see 8e).
    pub look: crate::RowLook,
    /// Its place in `Session.groups`, when it is in a group.
    pub group: Option<usize>,
}

#[derive(Clone, PartialEq, Debug)]
pub enum LayoutSave {
    Grid(Vec<TabsSave>),
    Splits(NodeSave),
}

#[derive(Clone, PartialEq, Debug)]
pub enum NodeSave {
    Pane(TabsSave),
    Split {
        across: bool,
        share: f32,
        first: Box<NodeSave>,
        second: Box<NodeSave>,
    },
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Claude,
    Codex,
    Shell,
    Browser,
    /// A file's preview and a folder's diff: the path is in `folder` (see 28).
    Preview,
    Diff,
}

#[derive(Clone, PartialEq, Debug)]
pub struct PaneSave {
    pub kind: Kind,
    /// A chat's model; a shell's program.
    pub model: String,
    /// Where it is now (OSC 7), else where it started.
    pub folder: String,
    pub name: String,
    /// The agent that ran in it last, by its tool's program ("claude") and its session id.
    pub agent: Option<(String, String)>,
    pub scrollback: Option<String>,
    /// Its tab's name from its terminal's title, and the one given by hand.
    pub title: Option<String>,
    pub renamed: Option<String>,
    /// A browser's address.
    pub url: Option<String>,
    /// What it starts again with after a restart (see 35): resume bindings, as saved.
    pub resume: Vec<Value>,
}

/// One pane of the layout: its tabs in order, and which one it shows.
#[derive(Clone, PartialEq, Debug)]
pub struct TabsSave {
    pub tabs: Vec<PaneSave>,
    pub shown: usize,
}

impl LayoutSave {
    /// Every pane, in the order `Layout` lists them.
    pub fn panes(&self) -> Vec<&TabsSave> {
        match self {
            LayoutSave::Grid(panes) => panes.iter().collect(),
            LayoutSave::Splits(node) => node.panes(),
        }
    }
}

impl NodeSave {
    fn panes(&self) -> Vec<&TabsSave> {
        match self {
            NodeSave::Pane(pane) => vec![pane],
            NodeSave::Split { first, second, .. } => {
                let mut panes = first.panes();
                panes.extend(second.panes());
                panes
            }
        }
    }
}

// 19.2 The file

/// The pane's whole description in the file.
fn pane_to_json(pane: &PaneSave) -> Value {
    let kind = match pane.kind {
        Kind::Claude => "claude",
        Kind::Codex => "codex",
        Kind::Shell => "shell",
        Kind::Browser => "browser",
        Kind::Preview => "preview",
        Kind::Diff => "diff",
    };
    let mut json = json!({
        "kind": kind,
        "model": pane.model,
        "folder": pane.folder,
        "name": pane.name,
    });

    if let Some((tool, id)) = &pane.agent {
        json["agent"] = json!({ "tool": tool, "id": id });
    }
    if let Some(text) = &pane.scrollback {
        json["scrollback"] = json!(text);
    }
    if let Some(title) = &pane.title {
        json["title"] = json!(title);
    }
    if let Some(renamed) = &pane.renamed {
        json["renamed"] = json!(renamed);
    }
    if let Some(url) = &pane.url {
        json["url"] = json!(url);
    }
    if !pane.resume.is_empty() {
        json["resume"] = json!(pane.resume);
    }
    json
}

/// Read a pane back. None for a kind this version doesn't know, which drops that pane only.
fn pane_from_json(json: &Value) -> Option<PaneSave> {
    let text = |name: &str| json.get(name).and_then(Value::as_str).map(String::from);

    let kind = match json.get("kind")?.as_str()? {
        "claude" => Kind::Claude,
        "codex" => Kind::Codex,
        "shell" => Kind::Shell,
        "browser" => Kind::Browser,
        "preview" => Kind::Preview,
        "diff" => Kind::Diff,
        _ => return None,
    };
    let agent = json.get("agent").and_then(|agent| {
        let tool = agent.get("tool")?.as_str()?;
        let id = agent.get("id")?.as_str()?;
        valid_id(id).then(|| (tool.to_string(), id.to_string()))
    });

    Some(PaneSave {
        kind,
        model: text("model").unwrap_or_default(),
        folder: text("folder").unwrap_or_default(),
        name: text("name").unwrap_or_default(),
        agent,
        scrollback: text("scrollback"),
        title: text("title"),
        renamed: text("renamed"),
        url: text("url"),
        resume: json
            .get("resume")
            .and_then(Value::as_array)
            .map(|list| {
                let readable = list.iter().filter(|one| Binding::from_json(one).is_some());
                readable.cloned().collect()
            })
            .unwrap_or_default(),
    })
}

/// A pane with one tab is written as that tab alone, as before tabs; one with more is
/// `{"tabs": [...], "shown": n}`.
fn tabs_to_json(pane: &TabsSave) -> Value {
    match pane.tabs.as_slice() {
        [tab] => pane_to_json(tab),
        tabs => {
            let tabs: Vec<Value> = tabs.iter().map(pane_to_json).collect();
            json!({ "tabs": tabs, "shown": pane.shown })
        }
    }
}

/// A pane's tabs; one without a tab list (an older file) is one tab. A tab that can't be
/// read is dropped, and a pane with none left is None.
fn tabs_from_json(json: &Value) -> Option<TabsSave> {
    let Some(list) = json.get("tabs").and_then(Value::as_array) else {
        let tab = pane_from_json(json)?;
        return Some(TabsSave {
            tabs: vec![tab],
            shown: 0,
        });
    };

    let read: Vec<Option<PaneSave>> = list.iter().map(pane_from_json).collect();
    let shown = json.get("shown").and_then(Value::as_u64).unwrap_or(0) as usize;

    // The shown tab keeps its place among the tabs that could be read.
    let shown = read.iter().take(shown).flatten().count();
    let tabs: Vec<PaneSave> = read.into_iter().flatten().collect();
    let shown = shown.min(tabs.len().checked_sub(1)?);
    Some(TabsSave { tabs, shown })
}

fn node_to_json(node: &NodeSave) -> Value {
    match node {
        NodeSave::Pane(pane) => json!({ "pane": tabs_to_json(pane) }),
        NodeSave::Split {
            across,
            share,
            first,
            second,
        } => json!({
            "across": across,
            "share": share,
            "first": node_to_json(first),
            "second": node_to_json(second),
        }),
    }
}

/// A split with one unreadable side becomes the other side.
fn node_from_json(json: &Value) -> Option<NodeSave> {
    if let Some(pane) = json.get("pane") {
        return tabs_from_json(pane).map(NodeSave::Pane);
    }

    let first = json.get("first").and_then(node_from_json);
    let second = json.get("second").and_then(node_from_json);
    match (first, second) {
        (Some(first), Some(second)) => {
            let share = json.get("share").and_then(Value::as_f64).unwrap_or(0.5) as f32;
            Some(NodeSave::Split {
                across: json.get("across").and_then(Value::as_bool).unwrap_or(true),
                share: share.clamp(0.05, 0.95),
                first: Box::new(first),
                second: Box::new(second),
            })
        }
        (one, other) => one.or(other),
    }
}

pub(crate) fn workspace_to_json(workspace: &WorkspaceSave) -> Value {
    let layout = match &workspace.layout {
        LayoutSave::Grid(panes) => {
            json!({ "grid": panes.iter().map(tabs_to_json).collect::<Vec<_>>() })
        }
        LayoutSave::Splits(node) => json!({ "splits": node_to_json(node) }),
    };
    json!({
        "name": workspace.name,
        "folder": workspace.folder,
        "remote": workspace.remote,
        "zoomed": workspace.zoomed,
        "focused": workspace.focused,
        "zoom": workspace.zoom,
        "layout": layout,
        "color": workspace.look.color,
        "pinned": workspace.look.pinned,
        "note": workspace.look.note,
        "lane": workspace.look.lane.map(crate::Lane::label),
        "group": workspace.group,
    })
}

pub(crate) fn workspace_from_json(json: &Value) -> Option<WorkspaceSave> {
    let layout = json.get("layout")?;
    let layout = match (layout.get("grid"), layout.get("splits")) {
        (Some(panes), _) => {
            let panes = panes.as_array()?.iter().filter_map(tabs_from_json);
            LayoutSave::Grid(panes.collect())
        }
        (None, Some(node)) => LayoutSave::Splits(node_from_json(node)?),
        _ => return None,
    };
    let index = |name: &str| json.get(name).and_then(Value::as_u64).map(|i| i as usize);

    Some(WorkspaceSave {
        name: json.get("name").and_then(Value::as_str).map(String::from),
        folder: json
            .get("folder")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        remote: json
            .get("remote")
            .and_then(Value::as_array)
            .map(|words| {
                words
                    .iter()
                    .filter_map(|w| w.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default(),
        layout,
        zoomed: index("zoomed"),
        focused: index("focused"),
        zoom: json.get("zoom").and_then(Value::as_f64).unwrap_or(0.) as f32,
        look: crate::RowLook {
            color: json
                .get("color")
                .and_then(Value::as_u64)
                .map(|color| color as u32),
            pinned: json.get("pinned").and_then(Value::as_bool).unwrap_or(false),
            note: json
                .get("note")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            lane: json
                .get("lane")
                .and_then(Value::as_str)
                .and_then(crate::Lane::from_label),
        },
        group: index("group"),
    })
}

impl Session {
    pub fn to_json(&self) -> String {
        let window = self
            .window
            .as_ref()
            .map(|w| json!({ "x": w.x, "y": w.y, "w": w.w, "h": w.h, "maximized": w.maximized }));
        let workspaces: Vec<Value> = self.workspaces.iter().map(workspace_to_json).collect();

        let groups: Vec<Value> = (self.groups.iter())
            .map(|group| {
                json!({
                    "name": group.name, "collapsed": group.collapsed,
                    "pinned": group.pinned, "color": group.color,
                })
            })
            .collect();

        let session = json!({
            "version": 1,
            "groups": groups,
            "window": window,
            "sidebar_open": self.sidebar_open,
            "active": self.active,
            "workspaces": workspaces,
        });
        serde_json::to_string_pretty(&session).unwrap_or_default()
    }

    /// Read a file's text. An error says why it can't be used.
    pub fn from_json(text: &str) -> Result<Session, String> {
        let json: Value = serde_json::from_str(text).map_err(|err| err.to_string())?;
        json.get("version")
            .and_then(Value::as_u64)
            .ok_or("it has no version")?;

        let workspaces: Vec<WorkspaceSave> = json
            .get("workspaces")
            .and_then(Value::as_array)
            .ok_or("it has no workspaces")?
            .iter()
            .filter_map(workspace_from_json)
            .collect();
        if workspaces.is_empty() {
            return Err("it has no workspace that can be read".into());
        }

        let groups = json.get("groups").and_then(Value::as_array).map(|list| {
            let one = |group: &Value| {
                Some(GroupSave {
                    name: group.get("name")?.as_str()?.to_string(),
                    collapsed: group
                        .get("collapsed")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    pinned: group
                        .get("pinned")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    color: group
                        .get("color")
                        .and_then(Value::as_u64)
                        .map(|color| color as u32),
                })
            };
            list.iter().filter_map(one).collect::<Vec<_>>()
        });

        let number = |value: Option<&Value>| value.and_then(Value::as_f64).map(|n| n as f32);
        let window = json.get("window").and_then(|w| {
            Some(WindowSave {
                x: number(w.get("x"))?,
                y: number(w.get("y"))?,
                w: number(w.get("w"))?,
                h: number(w.get("h"))?,
                maximized: w.get("maximized").and_then(Value::as_bool).unwrap_or(false),
            })
        });

        Ok(Session {
            window,
            sidebar_open: json
                .get("sidebar_open")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            active: json.get("active").and_then(Value::as_u64).unwrap_or(0) as usize,
            workspaces,
            groups: groups.unwrap_or_default(),
        })
    }
}

/// Window 1 keeps session.json, as it always did; window N keeps session-N.json.
pub fn session_file_for(number: u32) -> PathBuf {
    file_in(&settings_folder(), number)
}

fn file_in(folder: &Path, number: u32) -> PathBuf {
    match number {
        1 => folder.join("session.json"),
        n => folder.join(format!("session-{n}.json")),
    }
}

/// The window numbers that have a saved session in `folder`, lowest first.
pub fn saved_numbers(folder: &Path) -> Vec<u32> {
    let mut numbers = Vec::new();
    let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
    for file in files {
        let name = file.file_name().to_string_lossy().into_owned();
        let number = match name.as_str() {
            "session.json" => Some(1),
            other => other
                .strip_prefix("session-")
                .and_then(|rest| rest.strip_suffix(".json"))
                .and_then(|n| n.parse::<u32>().ok())
                .filter(|&n| n > 1),
        };
        numbers.extend(number);
    }
    numbers.sort_unstable();
    numbers
}

/// Write to a temp file, then rename it over the real one, so a crash never leaves half a
/// file behind.
pub fn save_to(file: &Path, text: &str) -> std::io::Result<()> {
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let temp = file.with_extension("json.tmp");
    std::fs::write(&temp, text)?;
    std::fs::rename(&temp, file)
}

/// Read the last session. No file is no session. A file that can't be used is logged and
/// renamed to session.bad.json (kept to look at), and the app starts empty.
pub fn load_from(file: &Path) -> Option<Session> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => {
            log(
                file.parent().unwrap_or(Path::new("")),
                &format!("session file not read: {err}"),
            );
            return None;
        }
    };

    match Session::from_json(&text) {
        Ok(session) => Some(session),
        Err(why) => {
            let note = format!("session file not used ({why}); moved to session.bad.json");
            log(file.parent().unwrap_or(Path::new("")), &note);
            let _ = std::fs::rename(file, file.with_file_name("session.bad.json"));
            None
        }
    }
}

/// The log is moved aside to session.log.old once it grows past this, so a failure that
/// repeats for days cannot fill the disk.
const LOG_LIMIT: u64 = 256 * 1024;

/// One line in session.log beside the session file (the release app has no console).
pub(crate) fn log(folder: &Path, line: &str) {
    use std::io::Write;

    eprintln!("aiconsole: {line}");
    let file = folder.join("session.log");
    if std::fs::metadata(&file).is_ok_and(|meta| meta.len() > LOG_LIMIT) {
        let _ = std::fs::rename(&file, folder.join("session.log.old"));
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
    {
        let _ = writeln!(file, "{line}");
    }
}

/// Whether a save result is worth a log line: a failure that differs from the one last
/// logged, or success after a failure. `last` holds the failure now standing.
fn is_news(last: &mut Option<String>, error: Option<&str>) -> bool {
    let news = last.as_deref() != error;
    *last = error.map(String::from);
    news
}

// 19.3 Agents

/// A session id goes into a command line typed in a shell, so only plain ids are kept. It
/// starts with a letter or digit, so a program never reads it as a flag.
pub fn valid_id(id: &str) -> bool {
    id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id.len() <= 100
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The agent a hook's news is about, with its session id. Claude's hook JSON carries
/// session_id; Codex's notify carries thread-id.
pub fn hook_session(json: &str) -> Option<(Tool, String)> {
    let news: Value = serde_json::from_str(json).ok()?;
    let field = |name: &str| news.get(name).and_then(Value::as_str);

    // News the agent-hook bridge passed on names its agent (see 34).
    let (tool, id) = if let Some(kind) = field("agent_kind") {
        (crate::agentkit::tool_of(kind)?, field("session_id")?)
    } else if field("hook_event_name").is_some() {
        (CLAUDE, field("session_id")?)
    } else if field("type").is_some() {
        (CODEX, field("thread-id").or_else(|| field("session_id"))?)
    } else {
        return None;
    };
    valid_id(id).then(|| (tool, id.to_string()))
}

/// The words a pane starts with to continue session `id`: Claude gets `--resume <id>` after
/// its name, Codex gets `resume <id>` after its options. Words that aren't the tool's own
/// (AICONSOLE_CMD swapping in another program) are left alone.
pub fn resume_words(tool: Tool, mut words: Vec<String>, id: &str) -> Vec<String> {
    if words.first().map(String::as_str) != Some(tool.program) || !valid_id(id) {
        return words;
    }

    if tool == CLAUDE {
        words.splice(1..1, ["--resume".to_string(), id.to_string()]);
    } else {
        words.extend(["resume".to_string(), id.to_string()]);
    }
    words
}

/// What is typed into a shell to continue session `id`. The shim in the shell's PATH adds
/// the hook settings, as for any typed `claude`.
pub fn resume_line(tool: Tool, id: &str) -> Option<String> {
    if !valid_id(id) {
        return None;
    }
    if tool != CLAUDE && tool != CODEX {
        return crate::agentkit::resume_line(tool, id);
    }
    Some(if tool == CLAUDE {
        format!("{} --resume {id}\r", tool.program)
    } else {
        format!("{} resume {id}\r", tool.program)
    })
}

/// Whether agents start again on restore: on unless aiconsole.json turns it off, as in cmux.
pub fn auto_resume(config: &str) -> bool {
    crate::config::read_json(config)
        .ok()
        .and_then(|config| config["terminal"]["autoResumeAgentSessions"].as_bool())
        .unwrap_or(true)
}

// 19.4 Scrollback

/// Everything a terminal holds as plain text, cut to its last lines and bytes. None when it
/// is blank or can't be read.
pub fn scrollback_of(terminal: &Terminal) -> Option<String> {
    let options = FormatterOptions::new().with_unwrap(true).with_trim(true);
    let bytes = Formatter::new(terminal, options)
        .ok()?
        .format_alloc()
        .ok()?;
    cap_scrollback(&String::from_utf8_lossy(&bytes))
}

/// The last scrollback read of one shell, and how much output the shell had printed then. A
/// shell that printed nothing since is not read again: reading the whole terminal (up to
/// about 10 MB for a long one) every few seconds cost more than any save.
#[derive(Default)]
pub struct ScrollbackCache {
    seen: Option<u64>,
    text: Option<String>,
}

impl ScrollbackCache {
    /// The text for `count` pieces of output: the last one read if `count` is the same,
    /// else a fresh read.
    pub fn get(&mut self, count: u64, read: impl FnOnce() -> Option<String>) -> Option<String> {
        if self.seen != Some(count) {
            self.text = read();
            self.seen = Some(count);
        }
        self.text.clone()
    }
}

fn cap_scrollback(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    let lines = &lines[lines.len().saturating_sub(SCROLLBACK_LINES)..];
    let mut text = lines.join("\n");

    // Keep the end, and never cut a letter in half.
    if text.len() > SCROLLBACK_BYTES {
        let mut from = text.len() - SCROLLBACK_BYTES;
        while !text.is_char_boundary(from) {
            from += 1;
        }
        text = text[from..].to_string();
    }

    let text = text.trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Saved text as terminal bytes: one line per row, and no escape sequence can get in.
fn scrollback_bytes(text: &str) -> Vec<u8> {
    let clean: String = text
        .chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .collect();
    (clean.replace('\n', "\r\n") + "\r\n").into_bytes()
}

// 19.5 In the app

impl AiConsole {
    /// What is open now, as it would be saved.
    pub fn snapshot(&self, window: &Window) -> Session {
        let window = match window.window_bounds() {
            WindowBounds::Maximized(b) => Some((b, true)),
            WindowBounds::Windowed(b) | WindowBounds::Fullscreen(b) => Some((b, false)),
        };
        let window = window.map(|(b, maximized)| WindowSave {
            x: f32::from(b.origin.x),
            y: f32::from(b.origin.y),
            w: f32::from(b.size.width),
            h: f32::from(b.size.height),
            maximized,
        });

        let mut workspaces: Vec<WorkspaceSave> = self
            .workspaces
            .iter()
            .enumerate()
            .map(|(index, workspace)| self.workspace_save(workspace, index == self.active))
            .collect();

        // A workspace names its group by its place in the saved list of groups.
        for (saved, workspace) in workspaces.iter_mut().zip(&self.workspaces) {
            saved.group = self
                .groups
                .iter()
                .position(|group| Some(group.id) == workspace.group);
        }
        let groups = (self.groups.iter())
            .map(|group| GroupSave {
                name: group.name.to_string(),
                collapsed: group.collapsed,
                pinned: group.pinned,
                color: group.color,
            })
            .collect();

        Session {
            window,
            sidebar_open: self.sidebar_open,
            active: self.active,
            workspaces,
            groups,
        }
    }

    pub(crate) fn workspace_save(&self, workspace: &Workspace, on_screen: bool) -> WorkspaceSave {
        // The setup box and any tab that can't be saved are left out of the layout.
        let mut kept = workspace.clone();
        let mut saves = std::collections::HashMap::new();
        for id in workspace.chats() {
            match self.pane_save(id) {
                Some(save) => {
                    saves.insert(id, save);
                }
                None => {
                    kept.remove(id);
                }
            }
        }

        // Zoom and focus name a pane by its shown tab, which a removed tab may have changed.
        let order = kept.panes();
        let place = |id: Option<u64>| {
            let shown = kept.shown_of(id?)?;
            order.iter().position(|&pane| pane == shown)
        };
        let focused = if on_screen {
            self.focused
        } else {
            workspace.focused
        };

        // A pane is named by its shown tab; its save holds every tab.
        let pane = |id: u64| {
            let tabs = kept.tabs_of(id);
            TabsSave {
                shown: tabs.iter().position(|&tab| tab == id).unwrap_or(0),
                tabs: tabs.iter().map(|tab| saves[tab].clone()).collect(),
            }
        };
        let layout = match &kept.layout {
            Layout::Grid(ids) => LayoutSave::Grid(ids.iter().map(|&id| pane(id)).collect()),
            Layout::Splits(node) => LayoutSave::Splits(node_save(node, &pane)),
        };

        WorkspaceSave {
            name: workspace.saved_name().map(|name| name.to_string()),
            folder: workspace.folder.display().to_string(),
            remote: workspace
                .remote
                .as_ref()
                .map(Remote::to_words)
                .unwrap_or_default(),
            layout,
            zoomed: place(kept.zoomed),
            focused: place(focused),
            zoom: self.term.zooms.get(&workspace.id).copied().unwrap_or(0.),
            look: workspace.look.clone(),
            group: None,
        }
    }

    /// Keep a workspace that is about to close, with its panes, so Reopen can bring it back.
    /// An empty one is not worth keeping.
    pub fn remember_closed(&mut self, index: usize) {
        let workspace = &self.workspaces[index];
        if workspace.panes().is_empty() {
            return;
        }

        let saved = self.workspace_save(workspace, index == self.active);
        self.closed.push(saved);
        if self.closed.len() > 10 {
            self.closed.remove(0);
        }
    }

    /// Keep a tab that is about to close, so Reopen can bring it back: its folder, name, page
    /// or agent (see 8f). A tab that can't be saved, like the setup box, is not kept.
    pub fn remember_tab(&mut self, id: u64) {
        let workspace = self.workspaces.iter().find(|w| w.chats().contains(&id));
        let (Some(workspace), Some(saved)) = (workspace, self.pane_save(id)) else {
            return;
        };

        self.closed_tabs.push((workspace.id, saved));
        if self.closed_tabs.len() > crate::panes::CLOSED_TABS {
            self.closed_tabs.remove(0);
        }
    }

    /// Bring the tab closed last back as a new tab of the pane that has the keys, in the
    /// workspace it was closed in when that is still there. An agent resumes as at start up.
    pub fn reopen_tab(&mut self, cx: &mut Context<Self>) {
        let Some((workspace, saved)) = self.closed_tabs.pop() else {
            return;
        };
        if let Some(index) = self.workspace_index(workspace) {
            self.switch_to(index);
        }
        let config = std::fs::read_to_string(settings_folder().join("aiconsole.json"));
        let resume = auto_resume(&config.unwrap_or_default());

        self.opening_tab = self.focused_pane();
        let started = self.restore_pane(&saved, resume, cx);
        self.opening_tab = None;
        if let Some(id) = started {
            self.focus_chat(id);
        }
    }

    /// Close every tab of the focused pane but the shown one. Tabs whose agent is working
    /// stay when the app warns before closing such a pane, and a line says so.
    pub fn close_other_tabs(&mut self, cx: &mut Context<Self>) {
        let Some(pane) = self.focused_pane() else {
            return;
        };
        let warns = crate::note_settings().warn_close;
        let busy = |chat: &crate::LiveChat| warns && crate::mid_turn(chat.status);

        let mut kept = 0;
        for tab in self.workspaces[self.active].tabs_of(pane) {
            let working = self.chats.iter().any(|chat| chat.id == tab && busy(chat));
            if tab == pane {
                continue;
            }
            if working {
                kept += 1;
            } else {
                self.close_chat(tab, cx);
            }
        }
        if kept > 0 {
            self.problem = Some(format!("Kept {kept} tab(s) whose agent is still working").into());
        }
    }

    /// Open the workspace closed last, at the end of the list, with its panes started again
    /// (agents resume as at start up). A blank workspace left by closing the last one makes
    /// way for it.
    pub fn reopen_workspace(&mut self, cx: &mut Context<Self>) {
        let Some(saved) = self.closed.pop() else {
            return;
        };
        let config = std::fs::read_to_string(settings_folder().join("aiconsole.json"));
        let resume = auto_resume(&config.unwrap_or_default());
        let blank = self.workspaces.len() == 1 && self.workspaces[0].panes().is_empty();

        self.restore_workspaces(&[saved], resume, cx);
        if blank {
            self.workspaces.remove(0);
            self.active = 0;
        }
        self.focused = self.workspaces[self.active].pane_for_keys();
        self.workspaces[self.active].focused = None;
    }

    /// One pane's save. None for a pane that isn't kept (the setup box).
    fn pane_save(&self, id: u64) -> Option<PaneSave> {
        if let Some(browser) = self.web.get(id) {
            return Some(PaneSave {
                kind: Kind::Browser,
                model: String::new(),
                folder: String::new(),
                name: String::new(),
                agent: None,
                scrollback: None,
                title: None,
                renamed: None,
                url: Some(browser.url()),
                resume: Vec::new(),
            });
        }
        if let Some(panel) = self.panels.get(id) {
            return Some(PaneSave {
                kind: match panel.body {
                    crate::panel::Body::Diff(_) => Kind::Diff,
                    _ => Kind::Preview,
                },
                model: String::new(),
                folder: panel.path().display().to_string(),
                name: String::new(),
                agent: None,
                scrollback: None,
                title: None,
                renamed: None,
                url: None,
                resume: Vec::new(),
            });
        }
        let chat = self.chats.iter().find(|chat| chat.id == id)?;
        let kind = match chat.tool {
            Some(tool) if tool == CLAUDE => Kind::Claude,
            Some(_) => Kind::Codex,
            None if self.setup == Some(id) => return None,
            None => Kind::Shell,
        };

        // Agents redraw their own screen and are continued by id; only a shell keeps text.
        let scrollback = (kind == Kind::Shell)
            .then(|| {
                let mut cache = chat.scrollback.borrow_mut();
                cache.get(chat.output_count, || scrollback_of(&chat.terminal))
            })
            .flatten();
        let agent = chat
            .agent
            .as_ref()
            .map(|(tool, id)| (tool.program.to_string(), id.clone()));

        Some(PaneSave {
            kind,
            model: chat.model.to_string(),
            folder: chat.info.folder.display().to_string(),
            name: chat.name.to_string(),
            agent,
            scrollback,
            title: chat.title.as_ref().map(ToString::to_string),
            renamed: chat.renamed.as_ref().map(ToString::to_string),
            url: None,
            resume: chat
                .agent_state
                .bindings
                .iter()
                .map(Binding::to_json)
                .collect(),
        })
    }

    /// Start a pane from its save, in the workspace on screen. None when it can't start.
    fn restore_pane(
        &mut self,
        pane: &PaneSave,
        resume: bool,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        // A browser opens its address again, as a tab where `opening_tab` says. Only a web
        // address does: a tampered file must not load javascript: or file: pages.
        if pane.kind == Kind::Browser {
            let url = pane
                .url
                .as_deref()
                .filter(|url| crate::browser::is_web_address(url));
            return self.open_browser(None, url.unwrap_or_default()).ok();
        }

        // A preview or a diff opens its file or folder again as a tab, if it is still there.
        if matches!(pane.kind, Kind::Preview | Kind::Diff) {
            let at = PathBuf::from(&pane.folder);
            let tab_of = self.opening_tab.take();
            return match pane.kind {
                Kind::Preview => self.open_preview(&at, tab_of).ok(),
                _ => self.open_diff(&at, tab_of, cx).ok(),
            };
        }

        // A folder that is gone starts in the workspace's folder, or home, never nowhere.
        let spare = self.workspaces[self.active].folder.clone();
        let folder = [PathBuf::from(&pane.folder), spare, home_folder()]
            .into_iter()
            .find(|folder| folder.is_dir())?;
        let name = if pane.name.is_empty() {
            folder_name(&folder)
        } else {
            pane.name.clone()
        };

        // The saved agent stays on the pane, so the next save still has it.
        let agent = pane.agent.as_ref().and_then(|(program, id)| {
            let tool = crate::agentkit::tool_named(program)?;
            valid_id(id).then(|| (tool, id.clone()))
        });

        let (chat, agent) = if pane.kind == Kind::Shell {
            let (words, shell) = match &self.workspaces[self.active].remote {
                Some(remote) => (self.ssh_command(remote, self.next_id), "ssh"),
                None => shell_command(),
            };
            let chat = self.open_box(&words, &folder, name.into(), shell, None, cx)?;

            // A shell the host kept brings its own scrollback and is still running, so
            // neither the saved text nor the resume line is used (see 41).
            let kept = crate::host::was_attached();
            if let Some(text) = pane.scrollback.as_ref().filter(|_| !kept) {
                chat.feed(&scrollback_bytes(text));
            }

            // The saved agent starts again by a line typed into the fresh shell.
            let typed = agent.as_ref().filter(|_| resume && !kept);
            if let Some(line) = typed.and_then(|(tool, id)| resume_line(*tool, id)) {
                let _ = std::io::Write::write_all(&mut chat.hidden.writer, line.as_bytes());
            }
            (chat, agent)
        } else {
            let tool = if pane.kind == Kind::Claude {
                CLAUDE
            } else {
                CODEX
            };
            let model = tool
                .models
                .iter()
                .find(|model| model.eq_ignore_ascii_case(&pane.model))
                .unwrap_or(&tool.models[0]);

            let test_program = std::env::var("AICONSOLE_CMD").ok();
            let mut words = chat_command(test_program, tool, model, &super::app_path());
            let agent = agent.filter(|(saved, _)| *saved == tool);
            if let Some((_, id)) = agent.as_ref().filter(|_| resume) {
                words = resume_words(tool, words, id);
            }

            let chat = self.open_box(&words, &folder, name.into(), model, Some(tool), cx)?;
            (chat, agent)
        };

        chat.shown = true;
        chat.agent = agent;

        // What he told the pane to start with: a binding starts by itself only when approved
        // for this folder; the rest wait for `surface resume run`.
        let config = std::fs::read_to_string(settings_file()).unwrap_or_default();
        let powershell = chat.model.contains("pwsh");
        for one in pane.resume.iter().filter_map(Binding::from_json) {
            if resume && one.trusted(&config, &chat.info.folder) {
                chat.paste_line(&one.line(powershell));
            }
            chat.agent_state.bindings.push(one);
        }
        chat.title = pane.title.clone().map(Into::into);
        chat.renamed = pane.renamed.clone().map(Into::into);
        Some(chat.id)
    }

    /// Open the saved workspaces and panes. Runs once at start up, before the first draw.
    pub fn restore_session(&mut self, session: Session, cx: &mut Context<Self>) {
        let config = std::fs::read_to_string(settings_folder().join("aiconsole.json"));
        let resume = auto_resume(&config.unwrap_or_default());

        self.workspaces.clear();
        self.restore_workspaces(&session.workspaces, resume, cx);
        self.restore_groups(&session);

        if self.workspaces.is_empty() {
            self.workspaces
                .push(Workspace::new(self.next_id, home_folder()));
            self.next_id += 1;
        }

        self.active = session.active.min(self.workspaces.len() - 1);
        self.sidebar_open = session.sidebar_open;
        self.focused = self.workspaces[self.active].pane_for_keys();
        self.workspaces[self.active].focused = None;
        self.saved = session.to_json();
    }

    /// Add each saved workspace at the end of the list, with its panes started, and leave the
    /// last one on screen.
    pub(crate) fn restore_workspaces(
        &mut self,
        list: &[WorkspaceSave],
        resume: bool,
        cx: &mut Context<Self>,
    ) {
        for saved in list {
            let id = self.next_id;
            self.next_id += 1;

            let folder = PathBuf::from(&saved.folder);
            let folder = if folder.is_dir() {
                folder
            } else {
                home_folder()
            };
            let mut workspace = Workspace::new(id, folder);
            workspace.name = saved.name.clone().map(Into::into);
            workspace.remote = Remote::parse(&saved.remote).ok();
            workspace.look = saved.look.clone();
            self.workspaces.push(workspace);
            self.active = self.workspaces.len() - 1;
            if saved.zoom != 0. {
                self.term.zooms.insert(id, saved.zoom);
            }

            // Panes start in the saved order, each pane's first tab tiling and the rest
            // joining it as tabs. A pane none of whose tabs start gets an id no pane has,
            // and is taken out of the layout after.
            let mut ids = Vec::new();
            for (n, pane) in saved.layout.panes().into_iter().enumerate() {
                let (mut first, mut shown) = (None, None);
                for (at, tab) in pane.tabs.iter().enumerate() {
                    self.opening_tab = first;
                    let started = self.restore_pane(tab, resume, cx);
                    self.opening_tab = None;

                    first = first.or(started);
                    if at == pane.shown {
                        shown = started;
                    }
                }
                ids.push(shown.or(first).unwrap_or(u64::MAX - n as u64));
            }

            let mut taken = ids.iter().copied();
            let layout = match &saved.layout {
                LayoutSave::Grid(_) => Layout::Grid(ids.clone()),
                LayoutSave::Splits(node) => Layout::Splits(node_layout(node, &mut taken)),
            };
            let workspace = &mut self.workspaces[self.active];
            workspace.layout = layout;

            let live = |at: Option<usize>| at.and_then(|at| ids.get(at)).copied();
            workspace.zoomed = live(saved.zoomed);
            workspace.focused = live(saved.focused);
            for (n, id) in ids.iter().enumerate() {
                if *id == u64::MAX - n as u64 {
                    workspace.remove(*id);
                }
            }
        }
    }

    /// Write the session if it changed since the last write. Each window has its own file.
    pub fn save_session(&mut self, window: &Window) {
        // A copy started on its own (see 22.3b) leaves the saved session alone.
        if shell::separate() {
            return;
        }
        let text = self.snapshot(window).to_json();
        if text == self.saved {
            return;
        }

        // Saving is tried again every few seconds, so a failure that stays is logged once.
        match save_to(&session_file_for(self.number), &text) {
            Ok(()) => {
                self.saved = text;
                if is_news(&mut self.last_save_error, None) {
                    log(&settings_folder(), "session saving works again");
                }
            }
            Err(err) => {
                let err = err.to_string();
                if is_news(&mut self.last_save_error, Some(&err)) {
                    log(
                        &settings_folder(),
                        &format!("could not save the session: {err}"),
                    );
                }
            }
        }
    }

    /// Look for a change every few seconds and save it. Typing in a shell changes its
    /// scrollback, so a busy shell is written about once per tick.
    pub fn watch_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(SAVE_EVERY).await;
                let saved = this.update_in(cx, |console, window, _| console.save_session(window));
                if saved.is_err() {
                    return;
                }
            }
        })
        .detach();
    }
}

fn node_save(node: &Node, pane: &dyn Fn(u64) -> TabsSave) -> NodeSave {
    match node {
        Node::Pane(id) => NodeSave::Pane(pane(*id)),
        Node::Split {
            across,
            share,
            first,
            second,
        } => NodeSave::Split {
            across: *across,
            share: *share,
            first: Box::new(node_save(first, pane)),
            second: Box::new(node_save(second, pane)),
        },
    }
}

/// The tree with new pane ids, taken one by one in the saved order.
fn node_layout(node: &NodeSave, ids: &mut impl Iterator<Item = u64>) -> Node {
    match node {
        NodeSave::Pane(_) => Node::Pane(ids.next().unwrap_or(u64::MAX)),
        NodeSave::Split {
            across,
            share,
            first,
            second,
        } => {
            let first = Box::new(node_layout(first, ids));
            let second = Box::new(node_layout(second, ids));
            Node::Split {
                across: *across,
                share: *share,
                first,
                second,
            }
        }
    }
}

/// Where the window opens: the saved place if it is still on a screen, else None.
pub fn saved_window(
    session: &Session,
    on_screens: &[Bounds<gpui::Pixels>],
) -> Option<WindowBounds> {
    let saved = session.window.as_ref()?;
    let bounds = Bounds {
        origin: point(px(saved.x), px(saved.y)),
        size: size(px(saved.w.max(600.)), px(saved.h.max(400.))),
    };

    // Its title bar's corner must be on some screen, or it would open out of reach.
    let corner = point(px(saved.x + 64.), px(saved.y + 16.));
    if !on_screens.iter().any(|screen| screen.contains(&corner)) {
        return None;
    }
    Some(if saved.maximized {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    })
}

// 19.6 Tests

#[cfg(test)]
mod tests {
    #[test]
    fn a_big_log_is_rotated() {
        let folder = std::env::temp_dir().join(format!("aic-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("session.log"), vec![b'x'; 300 * 1024]).unwrap();

        super::log(&folder, "after");

        assert!(folder.join("session.log.old").exists());
        let fresh = std::fs::read_to_string(folder.join("session.log")).unwrap();
        assert_eq!(fresh.trim(), "after");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_repeated_save_error_is_logged_once() {
        let mut last = None;
        let answers = [Some("A"), Some("A"), Some("B"), None, None, Some("A")];
        let news: Vec<bool> = answers
            .iter()
            .map(|now| super::is_news(&mut last, *now))
            .collect();
        assert_eq!(news, [true, false, true, true, false, true]);
    }

    #[test]
    fn a_session_id_cannot_start_like_a_flag() {
        assert!(super::valid_id("abc-123_x"));
        assert!(super::valid_id("0f3a"));
        assert!(!super::valid_id("--yolo"));
        assert!(!super::valid_id("-r"));
        assert!(!super::valid_id("_x"));
    }

    use super::*;
    use ghostty_vt::TerminalOptions;

    fn shell(folder: &str, text: &str) -> PaneSave {
        PaneSave {
            kind: Kind::Shell,
            model: "pwsh".into(),
            folder: folder.into(),
            name: "work".into(),
            agent: None,
            scrollback: Some(text.into()),
            title: None,
            renamed: None,
            url: None,
            resume: Vec::new(),
        }
    }

    fn claude(folder: &str, id: &str) -> PaneSave {
        PaneSave {
            kind: Kind::Claude,
            model: "Fable".into(),
            folder: folder.into(),
            name: "site".into(),
            agent: Some(("claude".into(), id.into())),
            scrollback: None,
            title: None,
            renamed: None,
            url: None,
            resume: Vec::new(),
        }
    }

    fn browser(url: &str) -> PaneSave {
        PaneSave {
            kind: Kind::Browser,
            model: String::new(),
            folder: String::new(),
            name: String::new(),
            agent: None,
            scrollback: None,
            title: None,
            renamed: None,
            url: Some(url.into()),
            resume: Vec::new(),
        }
    }

    /// A pane with one tab.
    fn one(tab: PaneSave) -> TabsSave {
        TabsSave {
            tabs: vec![tab],
            shown: 0,
        }
    }

    /// A pane with four tabs, the second one shown: a Claude chat, a shell its program
    /// titled, a shell named by hand, and a browser.
    fn three_tabs() -> TabsSave {
        let mut titled = shell("C:\\a", "make");
        titled.title = Some("build".into());
        let mut renamed = shell("C:\\a", "");
        renamed.renamed = Some("logs".into());
        let page = browser("https://example.com/");
        TabsSave {
            tabs: vec![claude("C:\\a", "z"), titled, renamed, page],
            shown: 1,
        }
    }

    /// Two workspaces: a grid of two, and splits (a right split, then the right half split
    /// down), the second one zoomed.
    fn two_workspaces() -> Session {
        let split = NodeSave::Split {
            across: true,
            share: 0.3,
            first: Box::new(NodeSave::Pane(one(claude("C:\\a", "abc-123")))),
            second: Box::new(NodeSave::Split {
                across: false,
                share: 0.65,
                first: Box::new(NodeSave::Pane(one(shell("D:\\b c", "line 1\nline é2")))),
                second: Box::new(NodeSave::Pane(three_tabs())),
            }),
        };
        Session {
            window: Some(WindowSave {
                x: 40.,
                y: 30.5,
                w: 1200.,
                h: 700.,
                maximized: false,
            }),
            sidebar_open: false,
            active: 1,
            workspaces: vec![
                WorkspaceSave {
                    name: None,
                    folder: "C:\\a".into(),
                    remote: vec!["me@lab".into(), "-p".into(), "22".into()],
                    layout: LayoutSave::Grid(vec![one(shell("C:\\a", "hi")), three_tabs()]),
                    zoomed: None,
                    focused: Some(1),
                    zoom: 0.,
                    look: Default::default(),
                    group: None,
                },
                WorkspaceSave {
                    name: Some("Docs".into()),
                    folder: "D:\\b c".into(),
                    remote: Vec::new(),
                    layout: LayoutSave::Splits(split),
                    zoomed: Some(2),
                    focused: Some(0),
                    zoom: 2.,
                    look: crate::RowLook {
                        color: Some(0xf85149),
                        pinned: true,
                        note: "Waiting on review".into(),
                        lane: Some(crate::Lane::Doing),
                    },
                    group: Some(0),
                },
            ],
            groups: vec![GroupSave {
                name: "Work \"2\"".into(),
                collapsed: true,
                pinned: true,
                color: Some(0xa371f7),
            }],
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("aic-session-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn a_two_workspace_split_layout_survives_a_save_and_load() {
        let folder = scratch("round");
        let file = folder.join("session.json");
        let session = two_workspaces();

        save_to(&file, &session.to_json()).unwrap();
        let back = load_from(&file).expect("the file should load");

        assert_eq!(back, session);
        assert!(
            !file.with_extension("json.tmp").exists(),
            "the temp file is renamed away"
        );

        // Writing again over the old file works too.
        save_to(&file, &session.to_json()).unwrap();
        assert_eq!(load_from(&file), Some(session));
    }

    #[test]
    fn a_corrupt_file_is_moved_aside_and_the_app_starts_empty() {
        let folder = scratch("bad");
        let file = folder.join("session.json");

        for junk in [
            "{ not json",
            "[]",
            "{\"version\":1}",
            "{\"version\":1,\"workspaces\":[]}",
        ] {
            std::fs::write(&file, junk).unwrap();
            assert_eq!(load_from(&file), None, "{junk}");
            assert!(!file.exists(), "{junk}");
            assert_eq!(
                std::fs::read_to_string(folder.join("session.bad.json")).unwrap(),
                junk
            );
        }
        assert_eq!(load_from(&file), None, "no file at all is just no session");
    }

    #[test]
    fn unknown_future_fields_and_pane_kinds_are_ignored() {
        let mut json: Value = serde_json::from_str(&two_workspaces().to_json()).unwrap();
        json["version"] = json!(7);
        json["tabs_of_the_future"] = json!([1, 2]);
        json["workspaces"][0]["layout"]["grid"][0]["emoji"] = json!("x");
        json["workspaces"][0]["layout"]["grid"][1] = json!({ "kind": "hologram", "url": "x" });

        let back = Session::from_json(&json.to_string()).expect("a newer file still loads");

        // The hologram pane this version can't open is dropped; everything else is kept.
        assert_eq!(
            back.workspaces[0].layout,
            LayoutSave::Grid(vec![one(shell("C:\\a", "hi"))])
        );
        assert_eq!(back.workspaces[1], two_workspaces().workspaces[1]);
    }

    #[test]
    fn a_split_with_one_unreadable_side_becomes_the_other_side() {
        let json = json!({
            "across": true, "share": 0.5,
            "first": { "pane": { "kind": "vr-headset" } },
            "second": { "pane": pane_to_json(&shell("C:\\", "")) },
        });
        assert_eq!(
            node_from_json(&json),
            Some(NodeSave::Pane(one(shell("C:\\", ""))))
        );
    }

    #[test]
    fn tabs_their_names_and_the_font_zoom_are_written_and_read() {
        let session = two_workspaces();
        let json: Value = serde_json::from_str(&session.to_json()).unwrap();

        // A pane with one tab is written as before tabs; one with more lists them.
        let grid = &json["workspaces"][0]["layout"]["grid"];
        assert_eq!(grid[0]["kind"], "shell");
        assert_eq!(grid[1]["shown"], 1);
        assert_eq!(grid[1]["tabs"][1]["title"], "build");
        assert_eq!(grid[1]["tabs"][2]["renamed"], "logs");
        assert_eq!(grid[1]["tabs"][3]["kind"], "browser");
        assert_eq!(grid[1]["tabs"][3]["url"], "https://example.com/");
        assert_eq!(json["workspaces"][1]["zoom"], 2.);
        assert_eq!(Session::from_json(&session.to_json()).unwrap(), session);

        // A file from before tabs: each pane is one tab, and there is no font zoom.
        let old = json!({ "version": 1, "workspaces": [{ "folder": "C:\\a", "layout": {
            "grid": [pane_to_json(&shell("C:\\a", "hi"))] } }] });
        let back = Session::from_json(&old.to_string()).unwrap();
        assert_eq!(
            back.workspaces[0].layout,
            LayoutSave::Grid(vec![one(shell("C:\\a", "hi"))])
        );
        assert_eq!(back.workspaces[0].zoom, 0.);

        // An unreadable tab is dropped and the shown one keeps its place; a pane with no
        // readable tab is dropped.
        let mut pane = tabs_to_json(&three_tabs());
        pane["tabs"][0] = json!({ "kind": "hologram" });
        let back = tabs_from_json(&pane).unwrap();
        assert_eq!(back.tabs.len(), 3);
        assert_eq!(back.tabs[back.shown].title.as_deref(), Some("build"));
        assert_eq!(
            tabs_from_json(&json!({ "tabs": [{ "kind": "hologram" }] })),
            None
        );
    }

    #[test]
    fn the_resume_command_line_uses_the_saved_session() {
        let app = "C:/app.exe";
        let words = chat_command(None, CLAUDE, "fable", app);
        let resumed = resume_words(CLAUDE, words.clone(), "abc-123");
        assert_eq!(resumed[..3], ["claude", "--resume", "abc-123"]);
        assert_eq!(
            resumed[3..],
            words[1..],
            "same model and hook settings as a new chat"
        );
        assert!(resumed.contains(&"--settings".to_string()));

        let words = chat_command(None, CODEX, "gpt-6-sol", app);
        let resumed = resume_words(CODEX, words.clone(), "0199-aa");
        assert_eq!(resumed[resumed.len() - 2..], ["resume", "0199-aa"]);
        assert_eq!(
            resumed[..words.len()],
            words[..],
            "its options stay before resume"
        );

        // A test program swapped in by AICONSOLE_CMD is not given Claude's flags.
        let other = vec!["pwsh".to_string()];
        assert_eq!(resume_words(CLAUDE, other.clone(), "abc"), other);

        assert_eq!(
            resume_line(CLAUDE, "abc-123").as_deref(),
            Some("claude --resume abc-123\r")
        );
        assert_eq!(
            resume_line(CODEX, "0199-aa").as_deref(),
            Some("codex resume 0199-aa\r")
        );
        assert_eq!(
            resume_line(CLAUDE, "x; calc"),
            None,
            "an id is never run as a command"
        );
    }

    #[test]
    fn hooks_carry_the_session_id() {
        let claude = r#"{"hook_event_name":"Stop","session_id":"abc-123","cwd":"C:\\x"}"#;
        let codex = r#"{"type":"agent-turn-complete","thread-id":"0199-aa","turn-id":"t"}"#;

        assert_eq!(hook_session(claude), Some((CLAUDE, "abc-123".to_string())));
        assert_eq!(hook_session(codex), Some((CODEX, "0199-aa".to_string())));
        assert_eq!(hook_session(r#"{"hook_event_name":"Stop"}"#), None);
        assert_eq!(
            hook_session(r#"{"hook_event_name":"Stop","session_id":"a b"}"#),
            None
        );
        assert_eq!(hook_session("not json"), None);
    }

    #[test]
    fn config_can_turn_agent_resume_off() {
        assert!(auto_resume(""));
        assert!(auto_resume("{}"));
        assert!(auto_resume(
            r#"{"terminal":{"autoResumeAgentSessions":true}}"#
        ));
        assert!(!auto_resume(
            r#"{"terminal":{"autoResumeAgentSessions":false}}"#
        ));
        // The file may have comments and trailing commas, like cmux's (see 15).
        assert!(!auto_resume(
            "// mine\n{\"terminal\":{\"autoResumeAgentSessions\":false,},}"
        ));
    }

    #[test]
    fn scrollback_keeps_the_end_and_is_capped() {
        let terminal = Terminal::new(TerminalOptions {
            cols: 40,
            rows: 5,
            ..Default::default()
        })
        .unwrap();
        let mut lines = String::new();
        for n in 1..=50 {
            lines += &format!("line {n}\r\n");
        }
        let mut terminal = terminal;
        terminal.vt_write(lines.as_bytes());

        let text = scrollback_of(&terminal).expect("there is text");
        assert!(
            text.contains("line 1\n"),
            "scrolled-off lines are kept: {text}"
        );
        assert!(text.ends_with("line 50"), "{text}");

        let many = (0..2000)
            .map(|n| format!("row {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let capped = cap_scrollback(&many).unwrap();
        assert_eq!(capped.lines().count(), SCROLLBACK_LINES);
        assert!(capped.ends_with("row 1999"));

        let wide = "é".repeat(SCROLLBACK_BYTES);
        assert!(cap_scrollback(&wide).unwrap().len() <= SCROLLBACK_BYTES);
        assert_eq!(cap_scrollback("  \n \n"), None);
    }

    #[test]
    fn an_idle_shell_is_not_read_again() {
        let reads = std::cell::Cell::new(0);
        let read = || {
            reads.set(reads.get() + 1);
            Some(format!("read {}", reads.get()))
        };
        let mut cache = ScrollbackCache::default();

        assert_eq!(cache.get(5, read).as_deref(), Some("read 1"));
        // Nothing printed since: the same text, and no second read.
        assert_eq!(cache.get(5, read).as_deref(), Some("read 1"));
        assert_eq!(reads.get(), 1);
        // New output: read again.
        assert_eq!(cache.get(6, read).as_deref(), Some("read 2"));
        assert_eq!(reads.get(), 2);
    }

    /// Run on its own: `cargo test scrollback_cost -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn scrollback_cost() {
        let size = TerminalOptions {
            cols: 120,
            rows: 40,
            ..Default::default()
        };
        let mut terminal = Terminal::new(size).unwrap();
        for n in 0..200_000 {
            let line = format!("line {n} of a long scrollback with some text\r\n");
            terminal.vt_write(line.as_bytes());
        }
        let start = std::time::Instant::now();
        let text = scrollback_of(&terminal);
        let kept = text.map_or(0, |text| text.len());
        eprintln!(
            "scrollback_of took {:?} ({kept} bytes kept)",
            start.elapsed()
        );
    }

    #[test]
    fn every_window_has_its_own_session_file() {
        let folder = scratch("windows");
        assert_eq!(file_in(&folder, 1), folder.join("session.json"));
        assert_eq!(file_in(&folder, 3), folder.join("session-3.json"));

        assert!(saved_numbers(&folder).is_empty());
        for number in [3, 1, 2] {
            std::fs::write(file_in(&folder, number), "{}").unwrap();
        }
        // Other files in the folder are not sessions.
        for other in [
            "session.bad.json",
            "session-x.json",
            "session-1.json",
            "session.log",
        ] {
            std::fs::write(folder.join(other), "").unwrap();
        }
        assert_eq!(saved_numbers(&folder), vec![1, 2, 3]);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn saved_text_cannot_carry_escape_sequences() {
        let bytes = scrollback_bytes("a\n\u{1b}[2Jb\u{7}");
        assert_eq!(bytes, b"a\r\n[2Jb\r\n");
    }

    #[test]
    fn the_window_opens_only_where_a_screen_is() {
        let screen = Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(1920.), px(1080.)),
        };
        let session = two_workspaces();

        let at = saved_window(&session, &[screen]).expect("on screen");
        assert_eq!(
            at,
            WindowBounds::Windowed(Bounds {
                origin: point(px(40.), px(30.5)),
                size: size(px(1200.), px(700.)),
            })
        );

        let mut away = session;
        away.window.as_mut().unwrap().x = 5000.;
        assert_eq!(saved_window(&away, &[screen]), None);
    }
}

// Property tests (proptest).
#[cfg(test)]
mod props {
    use super::*;
    use proptest::prelude::*;

    fn text() -> impl Strategy<Value = String> {
        "[a-zA-Z0-9 _:.\\\\-]{0,12}"
    }

    fn pane() -> impl Strategy<Value = PaneSave> {
        (
            prop::sample::select(vec![
                Kind::Claude,
                Kind::Codex,
                Kind::Shell,
                Kind::Browser,
                Kind::Preview,
                Kind::Diff,
            ]),
            (text(), text(), text()),
            prop::option::of((text(), "[a-zA-Z0-9][a-zA-Z0-9_-]{0,19}")),
            prop::option::of("[a-z \n]{0,30}"),
            (
                prop::option::of(text()),
                prop::option::of(text()),
                prop::option::of(text()),
            ),
        )
            .prop_map(
                |(kind, (model, folder, name), agent, scrollback, (title, renamed, url))| {
                    let resume = Vec::new();
                    PaneSave {
                        kind,
                        model,
                        folder,
                        name,
                        agent,
                        scrollback,
                        title,
                        renamed,
                        url,
                        resume,
                    }
                },
            )
    }

    fn tabs() -> impl Strategy<Value = TabsSave> {
        prop::collection::vec(pane(), 1..4).prop_flat_map(|tabs| {
            let n = tabs.len();
            (Just(tabs), 0..n).prop_map(|(tabs, shown)| TabsSave { tabs, shown })
        })
    }

    fn node() -> impl Strategy<Value = NodeSave> {
        tabs()
            .prop_map(NodeSave::Pane)
            .prop_recursive(3, 8, 2, |inner| {
                (any::<bool>(), 0.1f32..0.9, inner.clone(), inner).prop_map(
                    |(across, share, first, second)| NodeSave::Split {
                        across,
                        share,
                        first: Box::new(first),
                        second: Box::new(second),
                    },
                )
            })
    }

    fn workspace() -> impl Strategy<Value = WorkspaceSave> {
        let layout = prop_oneof![
            prop::collection::vec(tabs(), 1..4).prop_map(LayoutSave::Grid),
            node().prop_map(LayoutSave::Splits),
        ];
        (prop::option::of(text()), text(), layout, 0f32..4.).prop_map(
            |(name, folder, layout, zoom)| {
                let n = layout.panes().len();
                WorkspaceSave {
                    name,
                    folder,
                    remote: Vec::new(),
                    layout,
                    zoomed: (n > 1).then_some(n - 1),
                    focused: Some(0),
                    zoom: (zoom * 4.).round() / 4.,
                    look: Default::default(),
                    group: None,
                }
            },
        )
    }

    fn session() -> impl Strategy<Value = Session> {
        (
            prop::option::of((
                0f32..2000.,
                0f32..2000.,
                100f32..3000.,
                100f32..3000.,
                any::<bool>(),
            )),
            any::<bool>(),
            prop::collection::vec(workspace(), 1..4),
        )
            .prop_map(|(window, sidebar_open, workspaces)| Session {
                window: window.map(|(x, y, w, h, maximized)| WindowSave {
                    x,
                    y,
                    w,
                    h,
                    maximized,
                }),
                sidebar_open,
                active: 0,
                workspaces,
                groups: Vec::new(),
            })
    }

    proptest! {
        #[test]
        fn a_session_survives_the_json_round_trip(session in session()) {
            let back = Session::from_json(&session.to_json());
            prop_assert_eq!(back, Ok(session));
        }

        #[test]
        fn any_text_loads_or_is_refused_never_panics(text in "\\PC{0,300}") {
            let _ = Session::from_json(&text);
        }

        #[test]
        fn a_damaged_session_file_never_panics(session in session(), at in 0usize..4000, byte: u8) {
            let mut bytes = session.to_json().into_bytes();
            if !bytes.is_empty() {
                let at = at % bytes.len();
                bytes[at] = byte;
            }
            let _ = Session::from_json(&String::from_utf8_lossy(&bytes));
        }
    }
}
