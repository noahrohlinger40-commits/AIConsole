// 36. The right sidebar (the dock): files, find, sessions, feed, task manager, vault, todo, inbox
//
// cmux has a right-hand sidebar with panels in it. This is the same idea: a column on the
// right of the panes, with one panel on show and a tab for each panel. dock.json says which
// panels have a tab and in what order. The drawing is in dockview.rs (37).
//
//   Files      the folder of the pane with the keys, as a tree; a click previews a file
//   Find       one box that searches the folder's files, every pane's scrollback and the
//              transcripts of past agent sessions
//   Sessions   the conversations: every pane of every workspace with its status
//   Feed       the notifications, newest first
//   Tasks      the task manager: programs per pane, the app, the web pages' helpers
//   Vault      search past Claude and Codex sessions by what was said; click or drag to resume
//   Todo       a list per workspace folder, kept in todos.json
//   Inbox      what agents wait on you for, and messages other agents left
//
// dock.json is looked for in .aiconsole\ of the pane's folder and each folder above it, then
// in %APPDATA%\AIConsole. It holds {"panels": ["files", "vault"], "width": 360}. A panel not
// listed still opens from its own key; it gets a tab while it is on show.
//
// Contents:
//   36.1 The file dock.json
//   36.2 The files tree
//   36.3 Past agent sessions on disk
//   36.4 The task manager's numbers
//   36.5 The todo list
//   36.6 What the dock remembers
//   36.7 Showing, typing and searching
//   36.8 Resuming a session
//   36.9 Tests

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use gpui::{Context, Keystroke, SharedString};
use serde_json::{Value, json};

use crate::{AiConsole, comforts, folder_name, home_folder, session, settings_folder};

// 36.1 The file dock.json

/// A panel of the dock.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Panel {
    Files,
    Find,
    Sessions,
    Feed,
    Tasks,
    Vault,
    Todo,
    Inbox,
}

impl Panel {
    pub const ALL: [Panel; 8] = [
        Panel::Files,
        Panel::Find,
        Panel::Sessions,
        Panel::Feed,
        Panel::Tasks,
        Panel::Vault,
        Panel::Todo,
        Panel::Inbox,
    ];

    /// The name dock.json uses.
    pub fn id(self) -> &'static str {
        match self {
            Panel::Files => "files",
            Panel::Find => "find",
            Panel::Sessions => "sessions",
            Panel::Feed => "feed",
            Panel::Tasks => "tasks",
            Panel::Vault => "vault",
            Panel::Todo => "todo",
            Panel::Inbox => "inbox",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Panel::Files => "Files",
            Panel::Find => "Find",
            Panel::Sessions => "Sessions",
            Panel::Feed => "Feed",
            Panel::Tasks => "Tasks",
            Panel::Vault => "Vault",
            Panel::Todo => "Todo",
            Panel::Inbox => "Inbox",
        }
    }

    /// A panel by its dock.json name, or by the name cmux gives it.
    pub fn from_id(name: &str) -> Option<Panel> {
        let name = name.trim().to_lowercase();
        let found = Panel::ALL.iter().find(|panel| panel.id() == name);
        found.copied().or(match name.as_str() {
            "conversations" => Some(Panel::Sessions),
            "notifications" => Some(Panel::Feed),
            "task-manager" | "top" => Some(Panel::Tasks),
            "search" => Some(Panel::Find),
            _ => None,
        })
    }

    /// Whether the panel has a box to type in.
    pub fn types(self) -> bool {
        matches!(self, Panel::Find | Panel::Vault | Panel::Todo)
    }
}

/// What the file says.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub panels: Vec<Panel>,
    pub width: f32,
    pub problems: Vec<String>,
}

const DEFAULT_PANELS: [Panel; 4] = [Panel::Files, Panel::Find, Panel::Sessions, Panel::Feed];
const DEFAULT_WIDTH: f32 = 340.;

impl Default for Config {
    fn default() -> Self {
        Self {
            panels: DEFAULT_PANELS.to_vec(),
            width: DEFAULT_WIDTH,
            problems: Vec::new(),
        }
    }
}

/// Read dock.json's text. A name nobody knows is left out and named in `problems`; a file with
/// no panels left shows the default four.
pub fn parse_config(text: &str) -> Config {
    let mut config = Config::default();
    let all = match crate::config::read_json(text) {
        Ok(all) => all,
        Err(err) => {
            config.problems.push(format!("dock.json: {err}"));
            return config;
        }
    };

    if let Some(names) = all["panels"].as_array() {
        let mut panels: Vec<Panel> = Vec::new();
        for name in names.iter().filter_map(Value::as_str) {
            match Panel::from_id(name) {
                Some(panel) if !panels.contains(&panel) => panels.push(panel),
                Some(_) => {}
                None => config
                    .problems
                    .push(format!("dock.json: no panel named {name}")),
            }
        }
        if !panels.is_empty() {
            config.panels = panels;
        }
    }
    if let Some(width) = all["width"].as_f64() {
        config.width = (width as f32).clamp(240., 640.);
    }
    config
}

/// Where dock.json is for a pane's folder: the nearest .aiconsole\dock.json going up, else the
/// one in the settings folder.
pub fn config_file(folder: &Path, settings: &Path) -> Option<PathBuf> {
    let near = folder
        .ancestors()
        .map(|dir| dir.join(".aiconsole").join("dock.json"));
    near.chain([settings.join("dock.json")])
        .find(|file| file.is_file())
}

pub fn load_config(folder: &Path, settings: &Path) -> Config {
    match config_file(folder, settings) {
        Some(file) => parse_config(&std::fs::read_to_string(file).unwrap_or_default()),
        None => Config::default(),
    }
}

// 36.2 The files tree

/// One line of the tree.
#[derive(Clone, Debug, PartialEq)]
pub struct FileRow {
    pub path: PathBuf,
    pub depth: usize,
    pub dir: bool,
    pub open: bool,
}

/// Folders that hold what other tools made; the tree leaves them out.
fn hidden_name(name: &str) -> bool {
    matches!(
        name,
        ".git" | "node_modules" | "target" | ".vs" | "__pycache__"
    )
}

/// What is in a folder: folders first, then files, each by name without regard to case.
fn children(dir: &Path) -> Vec<(PathBuf, bool)> {
    let mut found: Vec<(PathBuf, bool)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| !hidden_name(&entry.file_name().to_string_lossy()))
        .map(|entry| {
            let path = entry.path();
            let dir = path.is_dir();
            (path, dir)
        })
        .collect();
    found.sort_by_key(|(path, dir)| (!dir, folder_name(path).to_lowercase()));
    found
}

/// The lines of the tree under `root`: a folder shows what is in it when `expanded` has it.
/// At most `cap` lines, so a huge folder cannot make the dock slow.
pub fn file_rows(root: &Path, expanded: &HashSet<PathBuf>, cap: usize) -> Vec<FileRow> {
    fn walk(
        dir: &Path,
        depth: usize,
        expanded: &HashSet<PathBuf>,
        cap: usize,
        out: &mut Vec<FileRow>,
    ) {
        for (path, dir_flag) in children(dir) {
            if out.len() >= cap {
                return;
            }
            let open = dir_flag && expanded.contains(&path);
            out.push(FileRow {
                path: path.clone(),
                depth,
                dir: dir_flag,
                open,
            });
            if open {
                walk(&path, depth + 1, expanded, cap, out);
            }
        }
    }

    let mut rows = Vec::new();
    walk(root, 0, expanded, cap, &mut rows);
    rows
}

/// The tree as last read: it is read again when the folder or an opened folder changes, or
/// after a few seconds, so a draw never waits on the disk.
#[derive(Default)]
pub struct FilesCache {
    root: PathBuf,
    open: usize,
    at: Option<Instant>,
    rows: Vec<FileRow>,
}

const FILES_CAP: usize = 600;
const FILES_STALE: Duration = Duration::from_secs(4);

impl FilesCache {
    pub fn rows(&mut self, root: &Path, expanded: &HashSet<PathBuf>) -> Vec<FileRow> {
        let fresh = self.at.is_some_and(|at| at.elapsed() < FILES_STALE);
        if !(fresh && self.root == root && self.open == expanded.len()) {
            self.rows = file_rows(root, expanded, FILES_CAP);
            self.root = root.to_path_buf();
            self.open = expanded.len();
            self.at = Some(Instant::now());
        }
        self.rows.clone()
    }
}

// 36.3 Past agent sessions on disk

/// One session found on disk: Claude keeps each as projects\<folder>\<id>.jsonl, Codex as
/// sessions\<year>\<month>\<day>\rollout-<time>-<id>.jsonl.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub agent: &'static str,
    pub id: String,
    pub file: PathBuf,
    pub folder: String,
    pub title: String,
    pub modified: SystemTime,
}

/// A session whose words matched, and some of them.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionHit {
    pub found: Found,
    pub snippet: String,
}

type TranscriptFile = (PathBuf, &'static str, SystemTime);

/// Every transcript under the home folder, newest first.
pub fn transcript_files(home: &Path) -> Vec<TranscriptFile> {
    let mut files: Vec<TranscriptFile> = Vec::new();
    let modified = |path: &Path| std::fs::metadata(path).and_then(|m| m.modified()).ok();

    // Claude: one folder per project, the sessions straight in it (subagents sit deeper).
    let projects = std::fs::read_dir(home.join(".claude").join("projects"));
    for project in projects.into_iter().flatten().flatten() {
        for entry in std::fs::read_dir(project.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "jsonl")
                && let Some(time) = modified(&path)
            {
                files.push((path, "claude", time));
            }
        }
    }

    // Codex: dated folders, three deep.
    fn codex(dir: &Path, depth: usize, files: &mut Vec<TranscriptFile>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() && depth < 4 {
                codex(&path, depth + 1, files);
            } else if path.extension().is_some_and(|ext| ext == "jsonl")
                && let Ok(time) = entry.metadata().and_then(|m| m.modified())
            {
                files.push((path, "codex", time));
            }
        }
    }
    codex(&home.join(".codex").join("sessions"), 0, &mut files);

    files.sort_by_key(|(_, _, time)| std::cmp::Reverse(*time));
    files
}

/// What was said in one line of a transcript, as (role, text) pieces.
fn spoken(line: &Value) -> Vec<(String, String)> {
    let pieces = |role: &str, content: &Value| -> Vec<(String, String)> {
        match content {
            Value::String(text) => vec![(role.to_string(), text.clone())],
            Value::Array(parts) => parts
                .iter()
                .filter_map(|part| part["text"].as_str())
                .map(|text| (role.to_string(), text.to_string()))
                .collect(),
            _ => Vec::new(),
        }
    };

    match line["type"].as_str() {
        // Claude.
        Some(role @ ("user" | "assistant")) => pieces(role, &line["message"]["content"]),
        // Codex.
        Some("response_item") if line["payload"]["type"] == "message" => {
            let role = line["payload"]["role"].as_str().unwrap_or("");
            match role {
                "user" | "assistant" => pieces(role, &line["payload"]["content"]),
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

/// The first line of what he asked, for a session's title: not the system text an agent adds
/// (it starts with "<").
fn title_of(text: &str) -> Option<String> {
    let first = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    if first.starts_with('<') {
        return None;
    }
    Some(first.chars().take(120).collect())
}

/// A session's id, folder and title, from the start of its file.
pub fn read_head(file: &Path, agent: &'static str, modified: SystemTime) -> Option<Found> {
    use std::io::Read;

    let mut bytes = Vec::new();
    std::fs::File::open(file)
        .ok()?
        .take(256 * 1024)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = String::from_utf8_lossy(&bytes);

    let stem = file.file_stem()?.to_string_lossy().to_string();
    let mut id = (agent == "claude").then(|| stem.clone());
    let mut folder = String::new();
    let mut title = None;

    for line in text.lines() {
        let Ok(line) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if line["type"] == "session_meta" {
            id = line["payload"]["id"].as_str().map(String::from).or(id);
            folder = line["payload"]["cwd"]
                .as_str()
                .unwrap_or_default()
                .to_string();
        }
        if folder.is_empty()
            && let Some(cwd) = line["cwd"].as_str()
        {
            folder = cwd.to_string();
        }
        if title.is_none() {
            title = spoken(&line)
                .into_iter()
                .filter(|(role, _)| role == "user")
                .find_map(|(_, text)| title_of(&text));
        }
        if !folder.is_empty() && title.is_some() {
            break;
        }
    }

    // A Codex file name ends in the session's id (a UUID, 36 letters).
    let id = id.or_else(|| stem.get(stem.len().saturating_sub(36)..).map(String::from))?;
    Some(Found {
        agent,
        id,
        file: file.to_path_buf(),
        folder,
        title: title.unwrap_or_default(),
        modified,
    })
}

/// A few words around the first place `query` (lowercase) is in `text`.
pub fn snippet_of(text: &str, query: &str) -> Option<String> {
    let at = text.to_lowercase().find(query)?;
    let before = text.to_lowercase()[..at].chars().count();
    let flat: String = text
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect();
    let start = before.saturating_sub(40);
    Some(
        flat.chars()
            .skip(start)
            .take(140)
            .collect::<String>()
            .trim()
            .to_string(),
    )
}

const FILE_MAX: u64 = 32 * 1024 * 1024;

/// Sessions whose words have `query`, newest first, one hit a session. It stops at `limit`
/// hits or when `time` is up.
pub fn search_sessions(
    files: &[TranscriptFile],
    query: &str,
    limit: usize,
    time: Duration,
) -> Vec<SessionHit> {
    let query = query.trim().to_lowercase();
    let started = Instant::now();
    let mut hits = Vec::new();
    if query.is_empty() {
        return hits;
    }

    for (file, agent, modified) in files {
        if hits.len() >= limit || started.elapsed() > time {
            break;
        }
        if std::fs::metadata(file).map_or(true, |meta| meta.len() > FILE_MAX) {
            continue;
        }
        let Ok(bytes) = std::fs::read(file) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);

        let mut snippet = None;
        for line in text.lines() {
            // Quick look first: parsing a line costs far more than looking for the words.
            if !line.to_lowercase().contains(&query) {
                continue;
            }
            let Ok(line) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            snippet = spoken(&line)
                .iter()
                .find_map(|(_, said)| snippet_of(said, &query));
            if snippet.is_some() {
                break;
            }
        }
        if let (Some(snippet), Some(found)) = (snippet, read_head(file, agent, *modified)) {
            hits.push(SessionHit { found, snippet });
        }
    }
    hits
}

/// The lines of `text` that have `query`, as (line number from 1, the line), at most `limit`.
pub fn lines_with(text: &str, query: &str, limit: usize) -> Vec<(usize, String)> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    text.lines()
        .enumerate()
        .filter(|(_, line)| line.to_lowercase().contains(&query))
        .take(limit)
        .map(|(at, line)| (at + 1, line.trim().to_string()))
        .collect()
}

// 36.4 The task manager's numbers

/// One program in the task manager.
#[derive(Clone, Debug, PartialEq)]
pub struct ProcRow {
    pub pid: u32,
    pub name: String,
    pub cpu_ms: u64,
    pub memory: u64,
    /// Of one core, since the last look; zero at the first look.
    pub percent: f32,
    pub depth: usize,
}

/// One pane and its programs.
#[derive(Clone, Debug, PartialEq)]
pub struct PaneRow {
    pub chat: u64,
    pub name: String,
    pub workspace: String,
    pub agent: Option<String>,
    pub procs: Vec<ProcRow>,
}

impl PaneRow {
    pub fn memory(&self) -> u64 {
        self.procs.iter().map(|proc| proc.memory).sum()
    }

    pub fn percent(&self) -> f32 {
        self.procs.iter().map(|proc| proc.percent).sum()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub panes: Vec<PaneRow>,
    pub app: Option<ProcRow>,
    pub webviews: Vec<ProcRow>,
}

/// What the manager asks about one pane.
#[derive(Clone, Debug)]
pub struct Target {
    pub chat: u64,
    pub name: String,
    pub workspace: String,
    pub pid: Option<u32>,
    pub agent: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sort {
    Order,
    Memory,
    Cpu,
}

/// CPU used between two looks, as a percent of one core.
pub fn percent_of(before_ms: u64, now_ms: u64, elapsed: Duration) -> f32 {
    let ms = elapsed.as_secs_f32() * 1000.;
    if ms <= 0. {
        return 0.;
    }
    now_ms.saturating_sub(before_ms) as f32 / ms * 100.
}

/// Take the numbers. `before` is the CPU time of each program at the last look (program id to
/// milliseconds), and `elapsed` how long ago that was.
pub fn take_snapshot(
    targets: &[Target],
    before: &HashMap<u32, u64>,
    elapsed: Duration,
) -> Snapshot {
    use crate::cmds::{descendants, process_table, usage_of};

    let table = process_table();
    let row = |proc: &crate::cmds::Proc, depth: usize| {
        let (cpu_ms, memory) = usage_of(proc.pid);
        let percent = before
            .get(&proc.pid)
            .map_or(0., |&was| percent_of(was, cpu_ms, elapsed));
        ProcRow {
            pid: proc.pid,
            name: proc.name.clone(),
            cpu_ms,
            memory,
            percent,
            depth,
        }
    };

    let panes = targets
        .iter()
        .map(|target| {
            let found = target
                .pid
                .map(|pid| descendants(pid, &table))
                .unwrap_or_default();
            let procs = found
                .iter()
                .map(|proc| {
                    // How deep: how many of the others it descends from.
                    let mut depth = 0;
                    let mut at = proc.parent;
                    while found.iter().any(|other| other.pid == at) && depth < 12 {
                        depth += 1;
                        at = found
                            .iter()
                            .find(|other| other.pid == at)
                            .map_or(0, |o| o.parent);
                    }
                    row(proc, depth)
                })
                .collect();
            PaneRow {
                chat: target.chat,
                name: target.name.clone(),
                workspace: target.workspace.clone(),
                agent: target.agent.clone(),
                procs,
            }
        })
        .collect();

    // The web pages' helper programs belong to the app itself.
    let own = std::process::id();
    let webviews = descendants(own, &table)
        .into_iter()
        .filter(|proc| proc.name.to_lowercase().contains("msedgewebview2"))
        .map(|proc| row(proc, 0))
        .collect();
    let app = table
        .iter()
        .find(|proc| proc.pid == own)
        .map(|proc| row(proc, 0));

    Snapshot {
        panes,
        app,
        webviews,
    }
}

/// Every program's CPU time in a snapshot, for the next look's percent.
pub fn cpu_times(snapshot: &Snapshot) -> HashMap<u32, u64> {
    let all = snapshot
        .panes
        .iter()
        .flat_map(|pane| pane.procs.iter())
        .chain(snapshot.webviews.iter())
        .chain(snapshot.app.iter());
    all.map(|proc| (proc.pid, proc.cpu_ms)).collect()
}

/// Panes in the order asked for.
pub fn sorted(mut panes: Vec<PaneRow>, how: Sort) -> Vec<PaneRow> {
    match how {
        Sort::Order => {}
        Sort::Memory => panes.sort_by_key(|pane| std::cmp::Reverse(pane.memory())),
        Sort::Cpu => panes.sort_by(|a, b| b.percent().total_cmp(&a.percent())),
    }
    panes
}

/// End one program. The caller only passes programs of the last snapshot, never this app.
pub fn end_process(pid: u32) -> Result<(), String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};

    if pid == std::process::id() || pid == 0 || pid == 4 {
        return Err("that program is not one to end".into());
    }
    let process = unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) }
        .map_err(|err| format!("could not open it: {err}"))?;
    let ended = unsafe { TerminateProcess(process, 1) };
    let _ = unsafe { CloseHandle(process) };
    ended.map_err(|err| format!("could not end it: {err}"))
}

// 36.5 The todo list

#[derive(Clone, Debug, PartialEq)]
pub struct Todo {
    pub text: String,
    pub done: bool,
    /// The workspace folder it belongs to.
    pub folder: String,
}

pub fn todos_file(settings: &Path) -> PathBuf {
    settings.join("todos.json")
}

pub fn load_todos(file: &Path) -> Vec<Todo> {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            Some(Todo {
                text: item["text"].as_str()?.to_string(),
                done: item["done"].as_bool().unwrap_or(false),
                folder: item["folder"].as_str().unwrap_or_default().to_string(),
            })
        })
        .collect()
}

pub fn save_todos(file: &Path, todos: &[Todo]) -> std::io::Result<()> {
    let items: Vec<Value> = todos
        .iter()
        .map(|todo| json!({ "text": todo.text, "done": todo.done, "folder": todo.folder }))
        .collect();
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::write(
        file,
        serde_json::to_string_pretty(&items).unwrap_or_default(),
    )
}

// 36.6 What the dock remembers

/// A box with typed words and what its last search found.
#[derive(Default)]
pub struct Typed {
    pub text: String,
    /// What was asked for in the search that is running or ran last.
    pub asked: Option<String>,
    pub busy: bool,
}

/// A line of a pane's scrollback that matched.
#[derive(Clone, Debug, PartialEq)]
pub struct PaneHit {
    pub chat: u64,
    pub name: String,
    pub line: usize,
    pub text: String,
}

#[derive(Default)]
pub struct FindState {
    pub typed: Typed,
    pub root: PathBuf,
    pub files: Vec<comforts::Hit>,
    pub panes: Vec<PaneHit>,
    pub sessions: Vec<SessionHit>,
}

#[derive(Default)]
pub struct VaultState {
    pub typed: Typed,
    pub hits: Vec<SessionHit>,
    /// The newest sessions, read when the vault first shows.
    pub recent: Vec<Found>,
    pub loaded: bool,
}

pub struct State {
    pub open: bool,
    pub panel: Panel,
    /// The keys go to the panel's box until Escape or a click on a pane.
    pub typing: bool,
    pub config: Config,
    pub expanded: HashSet<PathBuf>,
    pub files: RefCell<FilesCache>,
    pub find: FindState,
    pub vault: VaultState,
    pub todo: String,
    pub todos: Vec<Todo>,
    pub todos_loaded: bool,
    pub snapshot: Option<(Snapshot, Instant)>,
    pub sort: Sort,
    pub watching: bool,
    pub note: Option<SharedString>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            open: false,
            panel: Panel::Files,
            typing: false,
            config: Config::default(),
            expanded: HashSet::new(),
            files: RefCell::default(),
            find: FindState::default(),
            vault: VaultState::default(),
            todo: String::new(),
            todos: Vec::new(),
            todos_loaded: false,
            snapshot: None,
            sort: Sort::Order,
            watching: false,
            note: None,
        }
    }
}

impl State {
    /// The tabs: the panels dock.json lists, and the one on show when it is not listed.
    pub fn tabs(&self) -> Vec<Panel> {
        let mut tabs = self.config.panels.clone();
        if !tabs.contains(&self.panel) {
            tabs.push(self.panel);
        }
        tabs
    }

    /// The width the dock takes from the window; none while it is closed.
    pub fn width(&self) -> f32 {
        if self.open { self.config.width } else { 0. }
    }

    /// The box the keys type into, for the panel on show.
    fn input(&mut self) -> Option<&mut String> {
        match self.panel {
            Panel::Find => Some(&mut self.find.typed.text),
            Panel::Vault => Some(&mut self.vault.typed.text),
            Panel::Todo => Some(&mut self.todo),
            _ => None,
        }
    }
}

/// A key typed into a box: Backspace takes a letter back, other plain keys add theirs.
pub fn edit(text: &mut String, keystroke: &Keystroke) -> bool {
    let plain = !keystroke.modifiers.control && !keystroke.modifiers.alt;
    match keystroke.key.as_str() {
        "backspace" => {
            text.pop();
            true
        }
        "space" if plain => {
            text.push(' ');
            true
        }
        _ if plain => match keystroke.key_char.as_deref() {
            Some(typed) if !typed.chars().any(char::is_control) => {
                text.push_str(typed);
                true
            }
            _ => false,
        },
        _ => false,
    }
}

// 36.7 Showing, typing and searching

impl AiConsole {
    /// Ctrl+Alt+D, or a panel's own key: show the dock with that panel, or hide the dock.
    /// A panel's key pressed while its panel shows hides the dock.
    pub fn dock_run(&mut self, panel: Option<Panel>, cx: &mut Context<Self>) {
        let open = self.dock.open;
        match panel {
            None => self.dock.open = !open,
            // Its key again takes the keys back to its box; once more hides the dock.
            Some(panel)
                if open && self.dock.panel == panel && panel.types() && !self.dock.typing =>
            {
                self.dock.typing = true;
                return;
            }
            Some(panel) if open && self.dock.panel == panel => self.dock.open = false,
            Some(panel) => {
                self.dock.open = true;
                self.dock.panel = panel;
            }
        }
        if !self.dock.open {
            self.dock.typing = false;
            return;
        }
        self.dock_opened(cx);
    }

    /// A tab was picked, or a key showed a panel: read what the panel needs.
    pub fn dock_show(&mut self, panel: Panel, cx: &mut Context<Self>) {
        self.dock.open = true;
        self.dock.panel = panel;
        self.dock_opened(cx);
    }

    fn dock_opened(&mut self, cx: &mut Context<Self>) {
        let folder = self.diff_folder();
        self.dock.config = load_config(&folder, &settings_folder());
        if let Some(problem) = self.dock.config.problems.first() {
            self.dock.note = Some(problem.clone().into());
        }
        self.dock.typing = self.dock.panel.types();

        match self.dock.panel {
            Panel::Tasks => {
                self.watch_tasks(cx);
                self.refresh_tasks(cx);
            }
            Panel::Vault => self.load_recent(cx),
            Panel::Todo if !self.dock.todos_loaded => {
                self.dock.todos = load_todos(&todos_file(&settings_folder()));
                self.dock.todos_loaded = true;
            }
            _ => {}
        }
    }

    /// Keys while a panel's box has them. Everything is taken, so a letter never reaches a
    /// program by mistake; Escape gives the keys back.
    pub fn dock_key(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) -> bool {
        if !(self.dock.open && self.dock.typing && self.dock.panel.types()) {
            return false;
        }

        if keystroke.modifiers.control && keystroke.key == "v" {
            let pasted = cx.read_from_clipboard().and_then(|item| item.text());
            let one_line = pasted.map(|text| text.lines().next().unwrap_or_default().to_string());
            if let (Some(line), Some(input)) = (one_line, self.dock.input()) {
                input.push_str(&line);
            }
            return true;
        }

        match keystroke.key.as_str() {
            "escape" => self.dock.typing = false,
            "enter" => self.dock_enter(cx),
            _ => {
                if let Some(input) = self.dock.input() {
                    edit(input, keystroke);
                }
            }
        }
        true
    }

    fn dock_enter(&mut self, cx: &mut Context<Self>) {
        match self.dock.panel {
            Panel::Find => self.search_everywhere(cx),
            Panel::Vault => self.search_vault(cx),
            Panel::Todo => self.add_todo(),
            _ => {}
        }
    }

    /// Search the folder's files, every pane's scrollback and the past sessions' transcripts.
    /// The scrollback is read here (it is quick and the terminals live on this thread); the
    /// files and the transcripts are read in the background.
    pub fn search_everywhere(&mut self, cx: &mut Context<Self>) {
        let query = self.dock.find.typed.text.trim().to_string();
        let find = &mut self.dock.find;
        find.files.clear();
        find.panes.clear();
        find.sessions.clear();
        find.typed.asked = Some(query.clone());
        if query.is_empty() {
            return;
        }

        let mut panes = Vec::new();
        for chat in &self.chats {
            let text = chat
                .scrollback
                .borrow_mut()
                .get(chat.output_count, || session::scrollback_of(&chat.terminal));
            let name = chat.label().to_string();
            for (line, text) in lines_with(&text.unwrap_or_default(), &query, 4) {
                panes.push(PaneHit {
                    chat: chat.id,
                    name: name.clone(),
                    line,
                    text,
                });
            }
            if panes.len() >= 40 {
                break;
            }
        }
        let root = self.diff_folder();
        let find = &mut self.dock.find;
        find.panes = panes;
        find.root = root.clone();
        find.typed.busy = true;

        let asked = query.clone();
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move {
                    let files = comforts::search_folder(&root, &asked, 80, Duration::from_secs(3));
                    let all = transcript_files(&home_folder());
                    let sessions = search_sessions(&all, &asked, 30, Duration::from_secs(4));
                    (files, sessions)
                })
                .await;
            let _ = this.update(cx, |console, cx| {
                let find = &mut console.dock.find;
                // An answer to an older question is thrown away.
                if find.typed.asked.as_deref() == Some(query.as_str()) {
                    (find.files, find.sessions) = found;
                    find.typed.busy = false;
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The vault's search: past sessions whose words have the text.
    pub fn search_vault(&mut self, cx: &mut Context<Self>) {
        let query = self.dock.vault.typed.text.trim().to_string();
        let vault = &mut self.dock.vault;
        vault.hits.clear();
        vault.typed.asked = Some(query.clone());
        if query.is_empty() {
            vault.typed.busy = false;
            return;
        }
        vault.typed.busy = true;

        let asked = query.clone();
        cx.spawn(async move |this, cx| {
            let hits = cx
                .background_executor()
                .spawn(async move {
                    let all = transcript_files(&home_folder());
                    search_sessions(&all, &asked, 60, Duration::from_secs(6))
                })
                .await;
            let _ = this.update(cx, |console, cx| {
                let vault = &mut console.dock.vault;
                if vault.typed.asked.as_deref() == Some(query.as_str()) {
                    vault.hits = hits;
                    vault.typed.busy = false;
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The newest sessions, for the vault before anything is typed.
    fn load_recent(&mut self, cx: &mut Context<Self>) {
        if self.dock.vault.loaded {
            return;
        }
        self.dock.vault.loaded = true;
        cx.spawn(async move |this, cx| {
            let recent = cx
                .background_executor()
                .spawn(async move {
                    let all = transcript_files(&home_folder());
                    let heads = all
                        .iter()
                        .take(60)
                        .filter_map(|(file, agent, time)| read_head(file, agent, *time));
                    heads.collect::<Vec<Found>>()
                })
                .await;
            let _ = this.update(cx, |console, cx| {
                console.dock.vault.recent = recent;
                cx.notify();
            });
        })
        .detach();
    }

    /// The panes the manager looks at: every pane of every workspace.
    fn task_targets(&self) -> Vec<Target> {
        let mut targets = Vec::new();
        for workspace in &self.workspaces {
            for id in workspace.chats() {
                let Some(chat) = self.chats.iter().find(|chat| chat.id == id) else {
                    continue;
                };
                targets.push(Target {
                    chat: id,
                    name: chat.label().to_string(),
                    workspace: workspace.title().to_string(),
                    pid: chat.info.pid,
                    agent: chat.agent.as_ref().map(|(tool, _)| tool.name.to_string()),
                });
            }
        }
        targets
    }

    /// Look at the programs now, in the background.
    pub fn refresh_tasks(&mut self, cx: &mut Context<Self>) {
        let targets = self.task_targets();
        let (before, elapsed) = match &self.dock.snapshot {
            Some((snapshot, at)) => (cpu_times(snapshot), at.elapsed()),
            None => (HashMap::new(), Duration::ZERO),
        };

        cx.spawn(async move |this, cx| {
            let snapshot = cx
                .background_executor()
                .spawn(async move { take_snapshot(&targets, &before, elapsed) })
                .await;
            let _ = this.update(cx, |console, cx| {
                console.dock.snapshot = Some((snapshot, Instant::now()));
                cx.notify();
            });
        })
        .detach();
    }

    /// Every two seconds while the task manager shows, look again. When it does not show, the
    /// timer wakes, sees that, and sleeps again: nothing is read.
    fn watch_tasks(&mut self, cx: &mut Context<Self>) {
        if self.dock.watching {
            return;
        }
        self.dock.watching = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let alive = this.update(cx, |console, cx| {
                    if console.dock.open && console.dock.panel == Panel::Tasks {
                        console.refresh_tasks(cx);
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// End a program the manager lists.
    pub fn end_listed(&mut self, pid: u32, cx: &mut Context<Self>) {
        let listed = self.dock.snapshot.as_ref().is_some_and(|(snapshot, _)| {
            let all = snapshot.panes.iter().flat_map(|pane| pane.procs.iter());
            all.chain(snapshot.webviews.iter())
                .any(|proc| proc.pid == pid)
        });
        let result = if listed {
            end_process(pid)
        } else {
            Err("it is not in the list".into())
        };
        if let Err(why) = result {
            self.problem = Some(why.into());
        }
        self.refresh_tasks(cx);
    }

    /// Add what is typed to the workspace's todos.
    fn add_todo(&mut self) {
        let text = self.dock.todo.trim().to_string();
        if text.is_empty() {
            return;
        }
        let folder = self.workspaces[self.active].folder.display().to_string();
        self.dock.todos.push(Todo {
            text,
            done: false,
            folder,
        });
        self.dock.todo.clear();
        self.save_todos_now();
    }

    pub fn save_todos_now(&mut self) {
        if let Err(err) = save_todos(&todos_file(&settings_folder()), &self.dock.todos) {
            self.problem = Some(format!("Could not save the todo list: {err}").into());
        }
    }
}

// 36.8 Resuming a session

impl AiConsole {
    /// Continue a past session. With `into` (a terminal with no agent in it) the resume line is
    /// typed there; otherwise a new terminal opens in the session's folder and gets it.
    pub fn resume_found(
        &mut self,
        agent: &str,
        id: &str,
        folder: &str,
        into: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let Some(tool) = crate::agentkit::tool_of(agent) else {
            return;
        };
        let Some(line) = session::resume_line(tool, id) else {
            self.problem = Some("that session's id can't be typed into a shell".into());
            return;
        };

        // A plain terminal with nothing running in it takes the line.
        let free = into.filter(|pane| {
            self.chats
                .iter()
                .any(|chat| chat.id == *pane && chat.tool.is_none() && chat.agent.is_none())
        });
        if let Some(pane) = free
            && let Some(chat) = self.chats.iter_mut().find(|chat| chat.id == pane)
        {
            chat.agent = Some((tool, id.to_string()));
            chat.paste_line(&line);
            self.focus_chat(pane);
            return;
        }

        let there = PathBuf::from(folder);
        let there = if there.is_dir() {
            there
        } else {
            self.workspaces[self.active].folder.clone()
        };
        let (words, shell) = crate::shell_command();
        let name = format!("{} {}", tool.name, folder_name(&there));
        if let Some(chat) = self.open_box(&words, &there, name.into(), shell, None, cx) {
            chat.shown = true;
            chat.agent = Some((tool, id.to_string()));
            chat.paste_line(&line);
            let pane = chat.id;
            self.focus_chat(pane);
        }
    }

    /// A session dropped on a pane.
    pub fn resume_dropped(&mut self, dropped: &DraggedSession, pane: u64, cx: &mut Context<Self>) {
        self.resume_found(dropped.agent, &dropped.id, &dropped.folder, Some(pane), cx);
    }
}

/// A session being dragged from the vault.
#[derive(Clone)]
pub struct DraggedSession {
    pub agent: &'static str,
    pub id: String,
    pub folder: String,
    pub title: SharedString,
}

// 36.9 Tests

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of its own under the system's temp folder, empty.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("aic-dock-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn dock_json_picks_and_orders_the_panels() {
        let config =
            parse_config(r#"{ "panels": ["vault", "files", "vault", "top"], "width": 400 }"#);
        assert_eq!(config.panels, [Panel::Vault, Panel::Files, Panel::Tasks]);
        assert_eq!(config.width, 400.);
        assert!(config.problems.is_empty());

        // An unknown name is named, the rest stays; a huge width is held in.
        let config = parse_config(r#"{ "panels": ["files", "nope"], "width": 9000 }"#);
        assert_eq!(config.panels, [Panel::Files]);
        assert_eq!(config.width, 640.);
        assert_eq!(config.problems.len(), 1);

        // Nothing usable is the default four. Comments are allowed, as in aiconsole.json.
        assert_eq!(parse_config("{ \"panels\": [] }").panels, DEFAULT_PANELS);
        assert_eq!(parse_config("// none\n{}").panels, DEFAULT_PANELS);
        assert!(!parse_config("{ broken").problems.is_empty());
    }

    #[test]
    fn the_nearest_dock_json_wins_over_the_settings_one() {
        let root = scratch("config");
        let settings = root.join("settings");
        let project = root.join("work").join("app");
        write(&settings.join("dock.json"), r#"{"panels":["feed"]}"#);
        std::fs::create_dir_all(&project).unwrap();
        assert_eq!(load_config(&project, &settings).panels, [Panel::Feed]);

        write(
            &root.join("work").join(".aiconsole").join("dock.json"),
            r#"{"panels":["todo"]}"#,
        );
        assert_eq!(load_config(&project, &settings).panels, [Panel::Todo]);
        assert_eq!(
            load_config(&root.join("nowhere"), &root.join("none")).panels,
            DEFAULT_PANELS
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_tree_lists_folders_first_and_opens_only_what_is_expanded() {
        let root = scratch("tree");
        write(&root.join("b.txt"), "b");
        write(&root.join("A.txt"), "a");
        write(&root.join("src").join("main.rs"), "m");
        write(&root.join(".git").join("config"), "g");
        write(&root.join("target").join("x"), "t");

        let names = |rows: &[FileRow]| {
            rows.iter()
                .map(|r| folder_name(&r.path))
                .collect::<Vec<_>>()
        };
        let closed = file_rows(&root, &HashSet::new(), 100);
        assert_eq!(names(&closed), ["src", "A.txt", "b.txt"]);

        let open: HashSet<PathBuf> = [root.join("src")].into();
        let rows = file_rows(&root, &open, 100);
        assert_eq!(names(&rows), ["src", "main.rs", "A.txt", "b.txt"]);
        assert_eq!((rows[1].depth, rows[0].open), (1, true));
        assert_eq!(file_rows(&root, &open, 2).len(), 2);
        let _ = std::fs::remove_dir_all(root);
    }

    /// Fake transcripts, as Claude and Codex write them.
    fn fake_home(name: &str) -> PathBuf {
        let home = scratch(name);
        let claude = home.join(".claude").join("projects").join("c--work-app");
        let user = |text: &str| {
            json!({ "type": "user", "cwd": "C:\\work\\app", "sessionId": "abc-123",
                    "message": { "role": "user", "content": text } })
        };
        write(
            &claude.join("abc-123.jsonl"),
            &format!(
                "{}\n{}\n{}\n",
                json!({ "type": "file-history-snapshot" }),
                user("<command-name>/clear</command-name>"),
                user("Why does the zebra parser drop the last line?"),
            ),
        );
        // A subagent's file sits deeper and is no session of its own.
        write(
            &claude
                .join("abc-123")
                .join("subagents")
                .join("agent-1.jsonl"),
            "{}",
        );

        let codex = home
            .join(".codex")
            .join("sessions")
            .join("2026")
            .join("10")
            .join("14");
        write(
            &codex.join("rollout-2026-10-14T09-47-28-01a13aab-021b-7cb1-bb45-eee9f6819fd9.jsonl"),
            &format!(
                "{}\n{}\n{}\n",
                json!({ "type": "session_meta", "payload": { "id": "01a13aab-021b-7cb1-bb45-eee9f6819fd9", "cwd": "C:\\work\\site" } }),
                json!({ "type": "response_item", "payload": { "type": "message", "role": "developer",
                        "content": [{ "type": "input_text", "text": "hidden setup text" }] } }),
                json!({ "type": "response_item", "payload": { "type": "message", "role": "user",
                        "content": [{ "type": "input_text", "text": "Fix the navbar spacing" }] } }),
            ),
        );
        home
    }

    #[test]
    fn past_sessions_are_found_by_what_was_said() {
        let home = fake_home("vault");
        let files = transcript_files(&home);
        assert_eq!(files.len(), 2, "the subagent file is no session");

        let hits = search_sessions(&files, "ZEBRA parser", 10, Duration::from_secs(5));
        assert_eq!(hits.len(), 1);
        let found = &hits[0].found;
        assert_eq!((found.agent, found.id.as_str()), ("claude", "abc-123"));
        assert_eq!(found.folder, "C:\\work\\app");
        assert_eq!(found.title, "Why does the zebra parser drop the last line?");
        assert!(hits[0].snippet.contains("zebra parser"));

        // Codex: the id is the one in the file; setup text said by the developer is not searched.
        let hits = search_sessions(&files, "navbar", 10, Duration::from_secs(5));
        assert_eq!(hits[0].found.id, "01a13aab-021b-7cb1-bb45-eee9f6819fd9");
        assert_eq!(hits[0].found.folder, "C:\\work\\site");
        assert!(search_sessions(&files, "hidden setup", 10, Duration::from_secs(5)).is_empty());
        assert!(search_sessions(&files, "   ", 10, Duration::from_secs(5)).is_empty());
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn a_found_session_continues_with_its_agents_own_words() {
        let home = fake_home("resume");
        let files = transcript_files(&home);
        let hits = search_sessions(&files, "navbar", 10, Duration::from_secs(5));
        let tool = crate::agentkit::tool_of(hits[0].found.agent).unwrap();
        let line = session::resume_line(tool, &hits[0].found.id).unwrap();
        assert_eq!(line, "codex resume 01a13aab-021b-7cb1-bb45-eee9f6819fd9\r");
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn scrollback_lines_and_snippets_cut_on_letters() {
        let lines = lines_with("one\nTwo Words\nthree words", "words", 5);
        assert_eq!(
            lines,
            [(2, "Two Words".to_string()), (3, "three words".to_string())]
        );
        assert_eq!(lines_with("a\nb", "", 5), []);
        assert_eq!(lines_with("a\na\na", "a", 2).len(), 2);

        // Letters of more than one byte do not cut a snippet in the middle of a letter.
        let said = format!("{}needle after", "é".repeat(70));
        assert!(
            snippet_of(&said, "needle")
                .unwrap()
                .contains("needle after")
        );
        assert_eq!(snippet_of("none here", "needle"), None);
    }

    #[test]
    fn cpu_percent_is_the_time_used_over_the_time_passed() {
        assert_eq!(percent_of(100, 600, Duration::from_millis(1000)), 50.);
        assert_eq!(percent_of(600, 100, Duration::from_millis(1000)), 0.);
        assert_eq!(percent_of(0, 100, Duration::ZERO), 0.);
    }

    #[test]
    fn the_snapshot_finds_this_app_and_a_started_program_under_a_pane() {
        // A real child: the pane's program. cmd stays up while it waits on ping.
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "ping", "-n", "6", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let target = Target {
            chat: 7,
            name: "pane".into(),
            workspace: "w".into(),
            pid: Some(child.id()),
            agent: None,
        };
        let snapshot = take_snapshot(&[target], &HashMap::new(), Duration::ZERO);
        let _ = child.kill();
        let _ = child.wait();

        assert_eq!(
            snapshot.app.as_ref().map(|app| app.pid),
            Some(std::process::id())
        );
        let procs = &snapshot.panes[0].procs;
        assert!(
            procs
                .iter()
                .any(|proc| proc.name.eq_ignore_ascii_case("cmd.exe")),
            "{procs:?}"
        );
        assert!(snapshot.panes[0].memory() > 0);
        assert_eq!(procs[0].depth, 0);

        // The app and the system are never ended from the manager.
        assert!(end_process(std::process::id()).is_err());
        assert!(end_process(4).is_err());
    }

    #[test]
    fn panes_sort_by_memory_or_cpu() {
        let pane = |chat, memory, percent| PaneRow {
            chat,
            name: String::new(),
            workspace: String::new(),
            agent: None,
            procs: vec![ProcRow {
                pid: 1,
                name: String::new(),
                cpu_ms: 0,
                memory,
                percent,
                depth: 0,
            }],
        };
        let panes = vec![pane(1, 10, 5.), pane(2, 30, 1.), pane(3, 20, 9.)];
        let ids = |panes: Vec<PaneRow>| panes.iter().map(|p| p.chat).collect::<Vec<_>>();
        assert_eq!(ids(sorted(panes.clone(), Sort::Order)), [1, 2, 3]);
        assert_eq!(ids(sorted(panes.clone(), Sort::Memory)), [2, 3, 1]);
        assert_eq!(ids(sorted(panes, Sort::Cpu)), [3, 1, 2]);
    }

    #[test]
    fn todos_survive_a_save_and_a_bad_file_is_empty() {
        let dir = scratch("todo");
        let file = todos_file(&dir);
        assert!(load_todos(&file).is_empty());

        let todos = vec![
            Todo {
                text: "ship it".into(),
                done: false,
                folder: "C:\\a".into(),
            },
            Todo {
                text: "test \"quotes\"".into(),
                done: true,
                folder: "C:\\b".into(),
            },
        ];
        save_todos(&file, &todos).unwrap();
        assert_eq!(load_todos(&file), todos);

        write(&file, "not json");
        assert!(load_todos(&file).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn typing_adds_plain_keys_and_leaves_ctrl_keys_alone() {
        let mut text = String::new();
        let key = |keys: &str, typed: Option<&str>| {
            let mut keystroke = Keystroke::parse(keys).unwrap();
            keystroke.key_char = typed.map(String::from);
            keystroke
        };
        assert!(edit(&mut text, &key("a", Some("a"))));
        assert!(edit(&mut text, &key("space", None)));
        assert!(edit(&mut text, &key("b", Some("b"))));
        assert!(!edit(&mut text, &key("ctrl-x", Some("x"))));
        assert!(!edit(&mut text, &key("up", None)));
        assert_eq!(text, "a b");
        assert!(edit(&mut text, &key("backspace", None)));
        assert_eq!(text, "a ");
    }

    #[test]
    fn a_panel_not_listed_gets_a_tab_while_it_shows() {
        let mut state = State::default();
        assert_eq!(state.tabs(), DEFAULT_PANELS);
        state.panel = Panel::Vault;
        assert_eq!(state.tabs().last(), Some(&Panel::Vault));
        assert_eq!(state.width(), 0.);
        state.open = true;
        assert_eq!(state.width(), DEFAULT_WIDTH);
    }
}
