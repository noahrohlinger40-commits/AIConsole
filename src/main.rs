// AIConsole: many AI chats, all on screen. The + button asks for a folder (from a list
// file) and a model (Claude's or OpenAI's), then starts Claude Code or Codex there in its
// own hidden Windows terminal (ConPTY). Up to 8 chats sit in a grid, and each one's
// terminal shrinks to fit its box. Each chat has a reader thread that rings its doorbell
// (an async channel) when the program prints, and the window wakes up, feeds that chat's
// Ghostty engine, and draws. On open, the app asks each tool whether it is signed in; when
// none is, a setup box (PowerShell plus a short guide) opens so the person can connect one.
// Claude's hooks (and Codex's notify) run `aiconsole notify`, which tells the app what each
// chat is doing, so its sidebar row shows Working, Needs you or Done with Claude's last
// words. When the window is in the background, a Windows popup (toast) says so, and
// clicking it brings the window up on that chat.
//
// Contents (search for the number, like "// 2.", to jump there):
//   1. Sidebar
//   2. Folder list
//   3. Tools and models
//   4. Hidden terminal and reader thread
//   5. Ghostty screen
//   6. Keys
//   7. One chat
//   8. Grid
//   9. Window
//   10. Hooks
//   11. Toasts
//   11a. Notices
//   12. Start up
//   13. Tests
//   14. Commands, the CLI and the shims (cli.rs)

// Release builds open no black console window next to the app. Debug builds keep
// it, because that is where error messages show while building.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod cli;

use std::cell::Cell;
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender};
use ghostty_vt::key::{self, Action, Encoder, Key, Mods};
use ghostty_vt::{mouse, paste};
use ghostty_vt::render::{CellIterator, RenderState, RowIterator};
use ghostty_vt::screen::CellWide;
use ghostty_vt::style::RgbColor;
use ghostty_vt::terminal::{Mode, ScrollViewport};
use ghostty_vt::{Event, Terminal, TerminalOptions};
use gpui::{
    AnyElement, App, Application, Bounds, ClipboardItem, Context, Div, ElementId, FocusHandle,
    FontStyle, FontWeight, KeyDownEvent, Keystroke, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PathPromptOptions, Pixels, Point, ScrollWheelEvent, SharedString, Stateful,
    StrikethroughStyle, StyledText, TextRun, TitlebarOptions, UnderlineStyle, Window,
    WindowBounds, WindowOptions, canvas, div, font, prelude::*, px, rgb, size,
};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
use windows::core::{HSTRING, IInspectable};

/// A new chat starts at this size; the grid then fits it to its box.
const COLS: u16 = 120;
const ROWS: u16 = 36;

/// The most chats on screen at once.
const MAX_CHATS: usize = 8;

/// Text size, and the height of one terminal row (a normal terminal's spacing for 14 px).
const FONT_SIZE: f32 = 14.;
const ROW_HEIGHT: f32 = 18.;

/// The terminal font, and the normal text and background colors (0xRRGGBB).
const FONT: &str = "Cascadia Mono";
const TEXT: u32 = 0xe6edf3;
const BACKGROUND: u32 = 0x0d1117;
/// The background of selected letters.
const SELECTED: u32 = 0x264f78;
/// The blue of cmux's unread ring and badge.
const RING: u32 = 0x58a6ff;

/// Sidebar widths, open and closed.
const SIDEBAR_OPEN: f32 = 260.;
const SIDEBAR_CLOSED: f32 = 48.;

// 1. Sidebar

/// Where a chat is at, as its sidebar row shows it. The hooks set most of these (see 10).
#[derive(Clone, Copy, PartialEq, Debug)]
enum Status {
    /// Waiting for a first message, or stopped with Escape.
    Ready,
    Working,
    NeedsYou,
    Done,
    /// The program closed.
    Ended,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Status::Ready => "Ready",
            Status::Working => "Working",
            Status::NeedsYou => "Needs you",
            Status::Done => "Done",
            Status::Ended => "Ended",
        }
    }

    fn color(self) -> u32 {
        match self {
            Status::Ready => 0x8b949e,
            Status::Working => 0x6cb6ff,
            Status::NeedsYou => 0xf5c542,
            Status::Done => 0x7ee787,
            Status::Ended => 0x484f58,
        }
    }

    /// Some keys change the status where no hook would:
    /// Escape or Ctrl+C stops Claude or Codex in the middle of a turn, and no hook says so.
    /// Enter or an answer's number answers a "Needs you" question, so the chat gets back
    /// to work. Arrows and typing a note only move around in the question.
    /// Codex has no hook for a new message, so its Enter means it starts working.
    /// A program that ended can't start again, so no key changes Ended.
    fn after_key(self, key: &str, codex: bool) -> Status {
        let answers = key == "enter" || (key.len() == 1 && key.as_bytes()[0].is_ascii_digit());
        match (self, key) {
            (Status::Ended, _) => Status::Ended,
            (Status::Working | Status::NeedsYou, "escape" | "ctrl-c") => Status::Ready,
            (Status::NeedsYou, _) if answers => Status::Working,
            (_, "enter") if codex => Status::Working,
            _ => self,
        }
    }
}

fn row_background(focused: bool) -> u32 {
    if focused { 0x30363d } else { 0x21262d }
}

/// The open sidebar shows each chat as a row.
fn chat_row(chat: &LiveChat, focused: bool) -> Div {
    let badge = (chat.unread > 0).then(|| unread_badge(chat.unread));
    let status = div()
        .text_sm()
        .text_color(rgb(chat.status.color()))
        .child(chat.status.label());

    let row = div()
        .flex()
        .flex_col()
        .p_2()
        .rounded_md()
        .bg(rgb(row_background(focused)))
        .text_color(rgb(0xe6edf3))
        .child(div().flex().justify_between().child(chat.name.clone()).children(badge))
        .child(status)
        .children(row_details(&chat.info));

    // The last thing Claude said comes from the hooks, two lines at most.
    if chat.last.is_empty() {
        return row;
    }

    let last = div()
        .text_sm()
        .line_clamp(2)
        .text_color(rgb(0x8b949e))
        .child(chat.last.clone());

    row.child(last)
}

/// The closed sidebar shows each chat as a dot in its status color, over its first letter.
fn chat_dot(chat: &LiveChat, focused: bool) -> Div {
    let dot = div()
        .w(px(10.))
        .h(px(10.))
        .rounded_full()
        .bg(rgb(chat.status.color()));

    let letter: String = chat.name.chars().take(1).collect();

    div()
        .flex()
        .flex_col()
        .items_center()
        .gap_1()
        .py_2()
        .rounded_md()
        .bg(rgb(row_background(focused)))
        .text_color(rgb(0xe6edf3))
        .child(dot)
        .child(letter)
        .children((chat.unread > 0).then(|| unread_badge(chat.unread)))
}

/// A clickable line of text: the sidebar buttons and every row in the pickers.
fn button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id)
        .px_3()
        .py_2()
        .rounded_md()
        .bg(rgb(0x21262d))
        .text_color(rgb(0xe6edf3))
        .cursor_pointer()
        .hover(|style| style.bg(rgb(0x30363d)))
        .child(label.into())
}

// 2. Folder list

/// The app's settings folder: %APPDATA%\AIConsole.
fn settings_folder() -> PathBuf {
    let app_data = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_default();

    app_data.join("AIConsole")
}

/// The folder list: %APPDATA%\AIConsole\folders.txt, one folder per line.
/// Anyone can write it by hand, and the "Other folder…" row adds to it.
fn folders_file() -> PathBuf {
    settings_folder().join("folders.txt")
}

/// Read the folder list. No file yet means no folders yet.
fn read_folders(file: &Path) -> Vec<PathBuf> {
    let text = std::fs::read_to_string(file).unwrap_or_default();

    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// Windows treats C:\Work and c:\work\ as one folder, so the list does too.
fn same_folder(a: &Path, b: &Path) -> bool {
    let words = |folder: &Path| -> Vec<String> {
        folder
            .components()
            .map(|part| part.as_os_str().to_string_lossy().to_lowercase())
            .collect()
    };

    words(a) == words(b)
}

/// Add a folder to the list, unless it is already there.
fn add_folder(file: &Path, folder: &Path) -> std::io::Result<()> {
    let mut folders = read_folders(file);
    if folders.iter().any(|known| same_folder(known, folder)) {
        return Ok(());
    }
    folders.push(folder.to_path_buf());

    if let Some(settings) = file.parent() {
        std::fs::create_dir_all(settings)?;
    }

    let lines: Vec<String> = folders
        .iter()
        .map(|folder| folder.display().to_string())
        .collect();
    std::fs::write(file, lines.join("\n") + "\n")
}

/// A folder's own name, like "AIConsole" for C:\Projects\AIConsole.
fn folder_name(folder: &Path) -> String {
    folder
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| folder.display().to_string())
}

// 3. Tools and models

/// A program that runs chats: Claude Code, or OpenAI's Codex.
#[derive(Clone, Copy, PartialEq)]
struct Tool {
    /// The name over its models in the model list.
    name: &'static str,
    program: &'static str,
    /// The word before the model's name when a chat starts.
    model_flag: &'static str,
    models: &'static [&'static str],
    /// The command that answers "are you signed in?".
    status_args: [&'static str; 2],
}

/// Claude takes these names as "the newest of that kind", so its list never goes out of date.
const CLAUDE: Tool = Tool {
    name: "Claude",
    program: "claude",
    model_flag: "--model",
    models: &["Fable", "Opus", "Sonnet", "Haiku"],
    status_args: ["auth", "status"],
};

/// OpenAI has no such names, so these come from Codex's own list (2026-10-19), and a new
/// OpenAI model needs a new line here.
const CODEX: Tool = Tool {
    name: "OpenAI",
    program: "codex",
    model_flag: "-m",
    models: &["gpt-6.1-sol", "gpt-6-astra", "gpt-6-sol", "gpt-6-luna"],
    status_args: ["login", "status"],
};

const TOOLS: [Tool; 2] = [CLAUDE, CODEX];

/// Whether a tool can run chats, as the model list shows it.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Connection {
    Checking,
    Connected,
    NotSignedIn,
    NotInstalled,
}

impl Connection {
    /// What the model list says next to a tool's name; nothing when it is ready.
    fn label(self) -> &'static str {
        match self {
            Connection::Checking => "checking…",
            Connection::Connected => "",
            Connection::NotSignedIn => "not signed in",
            Connection::NotInstalled => "not installed",
        }
    }
}

/// PATH as Windows has it saved right now. portable-pty builds every chat's environment
/// from Windows' saved settings, not from this app, so a tool installed while the app is
/// open is found too.
fn fresh_path() -> Option<OsString> {
    let fresh = CommandBuilder::new_default_prog();
    fresh.get_env("PATH").map(OsStr::to_os_string)
}

/// Find a program in a PATH list the way a terminal does: most installers make name.exe,
/// and npm makes name.cmd. npm also leaves a shell script called just "name" next to it,
/// which Windows can't start, so the bare name is never picked.
fn find_in(path: &OsStr, name: &str) -> Option<PathBuf> {
    std::env::split_paths(path)
        .flat_map(|dir| ["exe", "cmd"].map(|ext| dir.join(name).with_extension(ext)))
        .find(|file| file.is_file())
}

/// Ask a tool whether it is signed in. This waits for the tool, so it runs off the window
/// thread (Claude takes about a quarter second).
fn check(tool: Tool) -> Connection {
    let path = fresh_path().unwrap_or_default();
    let Some(program) = find_in(&path, tool.program) else {
        return Connection::NotInstalled;
    };

    let mut command = std::process::Command::new(program);
    command.args(tool.status_args);

    // The same fresh PATH a chat gets, so an npm tool finds node even when node was
    // installed after the app opened.
    command.env("PATH", path);

    // Release builds have no console, so each check would flash a black window without this.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    match command.output() {
        Ok(output) => {
            let answer = String::from_utf8_lossy(&output.stdout);
            read_status(tool, output.status.success(), &answer)
        }
        Err(_) => Connection::NotInstalled,
    }
}

/// Read a status answer. Claude answers in JSON ("loggedIn": true or false).
/// Codex prints "Not logged in" and fails when it isn't signed in.
fn read_status(tool: Tool, succeeded: bool, answer: &str) -> Connection {
    let signed_in = if tool == CLAUDE {
        answer
            .replace(char::is_whitespace, "")
            .contains("\"loggedIn\":true")
    } else {
        succeeded
    };

    if signed_in {
        Connection::Connected
    } else {
        Connection::NotSignedIn
    }
}

/// The command a new chat runs, as words: the tool, its model, and the hook that tells the
/// app what the chat is doing (`app` is this app's own path, see 10). AICONSOLE_CMD swaps
/// the tool for another program (like pwsh while testing), and then the rest is left off.
fn chat_command(test_program: Option<String>, tool: Tool, model: &str, app: &str) -> Vec<String> {
    if let Some(program) = test_program {
        return program.split_whitespace().map(String::from).collect();
    }

    // Claude wants its names in lowercase ("fable"); OpenAI's already are.
    let model = model.to_lowercase();
    let mut words: Vec<String> = [tool.program, tool.model_flag, &model]
        .map(String::from)
        .to_vec();

    if tool == CLAUDE {
        let hooks = claude_hooks_file().display().to_string();
        words.extend(["--settings".into(), hooks]);
    } else {
        // Codex runs its notify program after each turn. Single quotes keep double quotes
        // out of the words, because Windows mangles those on the way to a program.
        words.extend(["-c".into(), format!("notify=['{app}','notify']")]);
    }

    words
}

/// What the setup box prints above its prompt. It never asks anyone to type a key on a
/// command line, because PowerShell saves every typed line to a history file.
/// A running PowerShell keeps the PATH it started with, so a tool installed in the box
/// can only be run from a new box.
const SETUP_GUIDE: [&str; 15] = [
    "AIConsole setup: connect the tools you want, then type exit to close this box.",
    "",
    "Claude",
    "  Install:              irm https://claude.ai/install.ps1 | iex",
    "  Claude subscription:  claude auth login",
    "  Pay per use (API):    claude auth login --console",
    "",
    "OpenAI",
    "  Install:              irm https://chatgpt.com/codex/install.ps1 | iex",
    "  ChatGPT plan:         codex login",
    "  Pay per use (API):    codex   (then pick: Sign in another way, API key)",
    "",
    "Just installed one? Type exit, then open Connect tools again to sign in.",
    "Signed in? Type exit, and its models light up.",
    "",
];

/// The setup box's command: Windows PowerShell (every PC has it) printing the guide.
fn setup_command() -> Vec<String> {
    let guide: Vec<String> = SETUP_GUIDE
        .iter()
        .map(|line| format!("Write-Host '{}'", line.replace('\'', "''")))
        .collect();

    ["powershell", "-NoLogo", "-NoExit", "-Command", &guide.join("; ")]
        .map(String::from)
        .to_vec()
}

// 4. Hidden terminal and reader thread

/// The hidden Windows terminal the program runs in.
struct Hidden {
    // Closing this ends the hidden terminal; it also takes the new size when a box changes.
    pty: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    /// Ends the program when its chat is closed.
    killer: Box<dyn ChildKiller + Send + Sync>,
    /// The program's process id, for finding the servers it started (see 12b).
    pid: Option<u32>,
}

/// What the doorbell carries.
enum Ring {
    /// The program printed these bytes.
    Output(Vec<u8>),
    /// The program ended.
    Ended,
}

/// Start a program in a hidden terminal, plus a thread that reads everything it prints
/// and a thread that waits for it to end. Both ring the doorbell (the channel).
/// `env` is extra settings for the program, like which chat it is (see 10).
fn start_hidden_terminal(
    words: &[String],
    folder: &Path,
    env: &[(&str, String)],
) -> Result<(Hidden, Receiver<Ring>), String> {
    // A folder in the list may have been moved or deleted since. The hidden terminal
    // would quietly start in the home folder instead, so Claude could edit the wrong files.
    if !folder.is_dir() {
        return Err(format!("{} isn't a folder any more.", folder.display()));
    }

    let pty_size = PtySize {
        rows: ROWS,
        cols: COLS,
        ..Default::default()
    };
    let pair = native_pty_system()
        .openpty(pty_size)
        .map_err(|err| format!("Could not open a hidden terminal: {err}"))?;

    let Some((name, args)) = words.split_first() else {
        return Err("There is no program to start.".into());
    };

    // Start it by the full path find_in picks. Given the bare name, portable-pty would
    // take npm's shell script (a file named just "codex") and Windows would refuse it.
    let path = fresh_path();
    let found = path.as_deref().and_then(|path| find_in(path, name));
    let is_shim = found
        .as_ref()
        .is_some_and(|file| file.extension() == Some(OsStr::new("cmd")));

    let mut command = if let (true, Some(file)) = (is_shim, &found) {
        // cmd.exe breaks a quoted shim path that has spaces ("Program Files", a user name
        // with a space) once an argument is quoted too, and ConPTY quotes all of them. So
        // cmd gets the shim's bare name, found through a PATH that starts with its folder.
        let stem = file.file_stem().unwrap_or_default();

        let mut command = CommandBuilder::new("cmd.exe");
        command.args(["/d".as_ref(), "/c".as_ref(), stem]);
        command
    } else {
        let program = found.clone().map_or_else(|| name.into(), PathBuf::into_os_string);
        CommandBuilder::new(program)
    };
    command.args(args);
    command.cwd(folder);

    // The shims' folder goes first (after the npm shim's own folder, so that one still
    // wins), so a `claude` or `codex` typed in a pane gets the hook settings.
    if let Some(path) = &path {
        let mut dirs = Vec::new();
        if let (true, Some(file)) = (is_shim, &found) {
            dirs.push(file.parent().map(Path::to_path_buf).unwrap_or_default());
        }
        dirs.push(cli::shim_folder(&settings_folder()));
        dirs.extend(std::env::split_paths(path));
        command.env("PATH", std::env::join_paths(dirs).unwrap_or_default());
    }
    for (name, value) in env {
        command.env(name, value);
    }

    let mut program = pair
        .slave
        .spawn_command(command)
        .map_err(|err| format!("Could not start {name} in {}: {err}", folder.display()))?;
    drop(pair.slave);
    let killer = program.clone_killer();
    let pid = program.process_id();

    let mut reader = pair
        .master
        .try_clone_reader()
        .map_err(|err| format!("Could not read the terminal: {err}"))?;
    let writer = pair
        .master
        .take_writer()
        .map_err(|err| format!("Could not write to the terminal: {err}"))?;
    let (doorbell, output) = async_channel::unbounded();

    // The waiting thread: ConPTY keeps the output open after the program ends,
    // so the reader can't tell. This thread waits on the program itself instead.
    let ended = doorbell.clone();
    std::thread::spawn(move || {
        let _ = program.wait();
        let _ = ended.send_blocking(Ring::Ended);
    });

    // The reader thread: wait for the program to print, then ring the doorbell.
    // It stops when the hidden terminal closes (the read fails) or the window is gone.
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];

        loop {
            let n = match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };

            if doorbell
                .send_blocking(Ring::Output(buf[..n].to_vec()))
                .is_err()
            {
                break;
            }
        }
    });

    let hidden = Hidden {
        pty: pair.master,
        writer,
        killer,
        pid,
    };
    Ok((hidden, output))
}

// 5. Ghostty screen

/// How some letters look. Colors are 0xRRGGBB; None means the box's normal color.
/// The default look is plain text: normal colors, no bold, no lines.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
struct Look {
    fg: Option<u32>,
    bg: Option<u32>,
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    faint: bool,
}

impl Look {
    /// Swap text and background: for "inverse" text and for the cursor.
    fn swapped(self) -> Self {
        Look {
            fg: Some(self.bg.unwrap_or(BACKGROUND)),
            bg: Some(self.fg.unwrap_or(TEXT)),
            ..self
        }
    }
}

/// Letters next to each other that look the same. `len` counts bytes of the row's text.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Piece {
    len: usize,
    look: Look,
}

/// One terminal row: its plain text, and the pieces that color it.
struct ScreenRow {
    text: SharedString,
    pieces: Vec<Piece>,
    /// Where each column's letter starts in `text` (a wide letter's two columns share one),
    /// then one last entry for the end of the text.
    starts: Vec<usize>,
    /// The line goes on in the next row (it filled this one and wrapped).
    wrapped: bool,
}

/// Ghostty's tools for walking the screen row by row and cell by cell.
/// Each chat keeps its own, because Ghostty reuses them between reads.
struct ScreenReader {
    state: RenderState,
    rows: RowIterator,
    cells: CellIterator,
}

impl ScreenReader {
    fn new() -> Self {
        Self {
            state: RenderState::new().expect("could not start Ghostty's screen reader"),
            rows: RowIterator::new().expect("could not start Ghostty's row reader"),
            cells: CellIterator::new().expect("could not start Ghostty's cell reader"),
        }
    }

    /// Read every row with its colors. A problem shows as one row saying what went wrong.
    fn read(&mut self, terminal: &Terminal) -> Vec<ScreenRow> {
        self.try_read(terminal).unwrap_or_else(|err| {
            let text: SharedString = format!("Ghostty error: {err:?}").into();
            let pieces = vec![Piece { len: text.len(), look: Look::default() }];
            vec![ScreenRow { text, pieces, starts: Vec::new(), wrapped: false }]
        })
    }

    fn try_read(&mut self, terminal: &Terminal) -> ghostty_vt::error::Result<Vec<ScreenRow>> {
        let snapshot = self.state.update(terminal)?;
        let cursor = snapshot.cursor()?;
        let cursor_at = cursor
            .viewport
            .filter(|_| cursor.visible)
            .map(|at| (at.x, at.y));

        let mut screen = Vec::new();
        let mut row_iter = self.rows.update(&snapshot)?;
        let mut y = 0;

        while let Some(row) = row_iter.next() {
            let mut text = String::new();
            let mut pieces: Vec<Piece> = Vec::new();
            let mut starts: Vec<usize> = Vec::new();
            let mut cell_iter = self.cells.update(row)?;
            let mut x = 0;

            while let Some(cell) = cell_iter.next() {
                // A wide letter (emoji, Chinese) takes two cells; the second one is empty.
                if cell.raw_cell()?.wide()? == CellWide::SpacerTail {
                    starts.push(starts.last().copied().unwrap_or(0));
                    x += 1;
                    continue;
                }

                // An empty cell is a space, so backgrounds and columns still line up.
                let before = text.len();
                starts.push(before);
                cell.graphemes_utf8(&mut text)?;
                if text.len() == before {
                    text.push(' ');
                }

                let style = cell.style()?;
                let mut look = Look {
                    fg: cell.fg_color()?.map(hex),
                    bg: cell.bg_color()?.map(hex),
                    bold: style.bold,
                    italic: style.italic,
                    underline: style.underline != ghostty_vt::style::Underline::None,
                    strike: style.strikethrough,
                    faint: style.faint,
                };
                if style.inverse {
                    look = look.swapped();
                }
                if cursor_at == Some((x, y)) {
                    look = look.swapped();
                }

                add_letter(&mut pieces, text.len() - before, look);
                x += 1;
            }

            starts.push(text.len());
            let wrapped = row.raw_row()?.is_wrapped()?;
            screen.push(ScreenRow {
                text: text.into(),
                pieces,
                starts,
                wrapped,
            });
            y += 1;
        }

        snapshot.clean()?;
        Ok(screen)
    }
}

fn hex(color: RgbColor) -> u32 {
    u32::from(color.r) << 16 | u32::from(color.g) << 8 | u32::from(color.b)
}

/// Add one letter (`len` bytes) to the row: it joins the last piece when it looks the same.
fn add_letter(pieces: &mut Vec<Piece>, len: usize, look: Look) {
    match pieces.last_mut() {
        Some(last) if last.look == look => last.len += len,
        _ => pieces.push(Piece { len, look }),
    }
}

/// Turn a piece into what gpui draws: its font, colors and lines.
fn text_run(piece: &Piece) -> TextRun {
    let look = piece.look;

    let mut terminal_font = font(FONT);
    if look.bold {
        terminal_font.weight = FontWeight::BOLD;
    }
    if look.italic {
        terminal_font.style = FontStyle::Italic;
    }

    // Dim text ("faint") is drawn at 60%, the way most terminals do it.
    let mut color = gpui::Hsla::from(rgb(look.fg.unwrap_or(TEXT)));
    if look.faint {
        color = color.opacity(0.6);
    }

    let underline = look.underline.then(|| UnderlineStyle {
        thickness: px(1.),
        ..Default::default()
    });
    let strikethrough = look.strike.then(|| StrikethroughStyle {
        thickness: px(1.),
        ..Default::default()
    });

    TextRun {
        len: piece.len,
        font: terminal_font,
        color,
        background_color: look.bg.map(|bg| rgb(bg).into()),
        underline,
        strikethrough,
    }
}

/// Some letters on screen the person picked with the mouse, and the text they hold.
/// Cells are (column, row). The text is what was highlighted when it was picked.
struct Selection {
    from: (usize, usize),
    to: (usize, usize),
    text: String,
}

/// The bytes of one row's text that the selection covers, if it reaches that row.
/// Selecting runs like reading: along the first row, across the middle ones, then the last.
fn selected_bytes(
    row: &ScreenRow,
    y: usize,
    from: (usize, usize),
    to: (usize, usize),
) -> Option<Range<usize>> {
    let (first, last) = if (from.1, from.0) <= (to.1, to.0) { (from, to) } else { (to, from) };
    if y < first.1 || y > last.1 || row.starts.len() < 2 {
        return None;
    }

    // The last entry of `starts` is the end of the text, not a column.
    let last_col = row.starts.len() - 2;
    let a = if y == first.1 { first.0.min(last_col) } else { 0 };
    let b = if y == last.1 { last.0.min(last_col) } else { last_col };

    // The last letter ends where the next one starts (a wide letter spans two columns).
    let end = row.starts[b..].iter().find(|&&at| at > row.starts[b]);
    Some(row.starts[a]..end.copied().unwrap_or(row.text.len()))
}

/// The text a selection holds: no trailing spaces on a line, lines joined with CRLF.
/// A line the terminal wrapped onto the next row stays one line.
fn selected_text(screen: &[ScreenRow], from: (usize, usize), to: (usize, usize)) -> String {
    let mut out = String::new();
    // Starts true so the first row adds no line break before it.
    let mut joined = true;

    for (y, row) in screen.iter().enumerate() {
        let Some(range) = selected_bytes(row, y, from, to) else {
            continue;
        };
        if !joined {
            out.push_str("\r\n");
        }
        let text = &row.text[range];
        out.push_str(if row.wrapped { text } else { text.trim_end() });
        joined = row.wrapped;
    }
    out
}

/// The same pieces, with the bytes in `range` drawn on the selection's background.
fn highlight(pieces: &[Piece], range: Range<usize>) -> Vec<Piece> {
    let mut out = Vec::new();
    let mut at = 0;

    for piece in pieces {
        let end = at + piece.len;
        let (from, to) = (range.start.max(at), range.end.min(end));
        let picked = Look { bg: Some(SELECTED), ..piece.look };

        if from >= to {
            add_letter(&mut out, piece.len, piece.look);
        } else {
            let parts = [(from - at, piece.look), (to - from, picked), (end - to, piece.look)];
            for (len, look) in parts {
                if len > 0 {
                    add_letter(&mut out, len, look);
                }
            }
        }
        at = end;
    }
    out
}

// 6. Keys

/// Turn a key press in the window into the bytes a terminal program expects,
/// using Ghostty's key encoder (it knows arrows, Ctrl keys, and the program's key modes).
fn key_bytes(encoder: &mut Encoder, terminal: &Terminal, keystroke: &Keystroke) -> Vec<u8> {
    let mut mods = Mods::empty();
    mods.set(Mods::SHIFT, keystroke.modifiers.shift);
    mods.set(Mods::ALT, keystroke.modifiers.alt);
    mods.set(Mods::CTRL, keystroke.modifiers.control);
    mods.set(Mods::SUPER, keystroke.modifiers.platform);

    // Ghostty sends nothing for these Ctrl keys, so they get their control byte here:
    // Ctrl+[ is Escape, Ctrl+Shift+2 is Ctrl+@ (zero), Ctrl+- is the undo byte.
    if keystroke.modifiers.control && !keystroke.modifiers.alt {
        let shift = keystroke.modifiers.shift;
        match (keystroke.key.as_str(), shift) {
            ("[", false) => return vec![0x1b],
            ("2", true) => return vec![0],
            ("-", _) => return vec![0x1f],
            _ => {}
        }
    }

    // gpui on Windows gives the space bar no text, so it is filled in here.
    // Ctrl+Space keeps no text, so Ghostty sends its own control byte.
    let text = match keystroke.key.as_str() {
        "space" if !keystroke.modifiers.control => Some(" ".to_string()),
        _ => keystroke.key_char.clone(),
    };

    let Ok(mut event) = key::Event::new() else {
        return Vec::new();
    };
    event
        .set_action(Action::Press)
        .set_key(ghostty_key(&keystroke.key))
        .set_mods(mods)
        .set_utf8(text);

    if let Some(letter) = single_char(&keystroke.key) {
        event.set_unshifted_codepoint(letter);
    }

    let mut bytes = Vec::new();
    encoder.set_options_from_terminal(terminal);
    let _ = encoder.encode_to_vec(&event, &mut bytes);
    bytes
}

/// Map gpui's key name ("a", "7", "enter", "up") to Ghostty's key.
fn ghostty_key(name: &str) -> Key {
    if let Some(c) = single_char(name) {
        let code = match c {
            'a'..='z' => Key::A as i32 + (c as i32 - 'a' as i32),
            '0'..='9' => Key::Digit0 as i32 + (c as i32 - '0' as i32),
            '`' => Key::Backquote as i32,
            '\\' => Key::Backslash as i32,
            '[' => Key::BracketLeft as i32,
            ']' => Key::BracketRight as i32,
            ',' => Key::Comma as i32,
            '=' => Key::Equal as i32,
            '-' => Key::Minus as i32,
            '.' => Key::Period as i32,
            '\'' => Key::Quote as i32,
            ';' => Key::Semicolon as i32,
            '/' => Key::Slash as i32,
            _ => return Key::Unidentified,
        };
        return Key::try_from(code).unwrap_or(Key::Unidentified);
    }

    // F1 to F12 are in a row in Ghostty's list.
    if let Some(number) = name.strip_prefix('f').and_then(|n| n.parse::<i32>().ok())
        && (1..=12).contains(&number)
    {
        return Key::try_from(Key::F1 as i32 + number - 1).unwrap_or(Key::Unidentified);
    }

    match name {
        "enter" => Key::Enter,
        "backspace" => Key::Backspace,
        "tab" => Key::Tab,
        "escape" => Key::Escape,
        "space" => Key::Space,
        "up" => Key::ArrowUp,
        "down" => Key::ArrowDown,
        "left" => Key::ArrowLeft,
        "right" => Key::ArrowRight,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" => Key::PageUp,
        "pagedown" => Key::PageDown,
        "delete" => Key::Delete,
        "insert" => Key::Insert,
        _ => Key::Unidentified,
    }
}

fn single_char(text: &str) -> Option<char> {
    let mut chars = text.chars();
    let first = chars.next()?;
    chars.next().is_none().then_some(first)
}

// 7. One chat

/// One running chat: its sidebar row, its model, its hidden terminal, and its Ghostty screen.
/// Ghostty's engine can't move between threads, so every chat lives on the window thread.
struct LiveChat {
    /// Stays the same when other chats close, unlike the chat's place in the list.
    id: u64,
    /// Its sidebar row: the folder's name, where it's at, and the last thing Claude said.
    name: SharedString,
    status: Status,
    last: SharedString,
    model: &'static str,
    /// The tool it runs. None is the setup box, where the person connects their tools.
    tool: Option<Tool>,
    terminal: Terminal,
    keys: Encoder,
    mouse: mouse::Encoder,
    hidden: Hidden,
    reader: ScreenReader,
    screen: Vec<ScreenRow>,
    /// One letter's size in pixels, for mouse events.
    cell_px: (u32, u32),
    /// A new Claude chat shows only its top line. Its screen shows from the first key on.
    shown: bool,
    /// Part of a row the mouse wheel moved but didn't scroll yet (touchpads move in bits).
    scroll_left: f32,
    /// The chat's last toast. Windows tells it about a click only while it is kept.
    toast: Option<ToastNotification>,
    /// Where the screen starts in the window, for turning a mouse spot into a cell.
    screen_at: Rc<Cell<Point<Pixels>>>,
    /// The cell the mouse went down on, while the button is held.
    pressed: Option<(usize, usize)>,
    selection: Option<Selection>,
    /// Notices not seen yet (see 11a). The box shows a ring, the sidebar row a badge.
    unread: u32,
    osc: OscScan,
    /// The folder, git branch and ports its sidebar row shows (see 12b).
    info: RowInfo,
}

impl LiveChat {
    /// A new chat starts hidden and ready for its first message.
    fn new(
        id: u64,
        name: SharedString,
        model: &'static str,
        tool: Option<Tool>,
        hidden: Hidden,
    ) -> Self {
        // Ghostty's own default keeps about 10 MB of what scrolls off the top.
        let size = TerminalOptions {
            cols: COLS,
            rows: ROWS,
            ..TerminalOptions::default()
        };
        let terminal = Terminal::new(size).expect("could not start Ghostty's engine");

        let info = RowInfo::new(hidden.pid);

        Self {
            id,
            name,
            status: Status::Ready,
            last: SharedString::default(),
            model,
            tool,
            terminal,
            keys: Encoder::new().expect("could not start Ghostty's key encoder"),
            mouse: mouse::Encoder::new().expect("could not start Ghostty's mouse encoder"),
            hidden,
            // The screen fills in when the program first prints.
            reader: ScreenReader::new(),
            screen: Vec::new(),
            // The real size comes with the first fit to a box.
            cell_px: (8, ROW_HEIGHT as u32),
            shown: false,
            scroll_left: 0.,
            toast: None,
            screen_at: Rc::default(),
            pressed: None,
            selection: None,
            unread: 0,
            osc: OscScan::new(),
            info,
        }
    }

    /// Feed what the program printed into Ghostty, answer its questions, refresh the screen.
    /// Returns the notices the program printed (see 11a).
    fn feed(&mut self, bytes: &[u8]) -> Vec<Notice> {
        let notices = self.osc.scan(bytes);
        self.terminal.vt_write(bytes);

        // Some programs ask the terminal questions ("where is the cursor?") and wait for
        // the answer, so Ghostty's replies go straight back to the program.
        for event in self.terminal.events() {
            match event {
                Event::PtyWrite(reply) => {
                    let _ = self.hidden.writer.write_all(&reply);
                }
                // A prompt that sends OSC 7 tells us where the chat is now.
                Event::PwdChanged(uri) => {
                    if let Some(folder) = osc7_folder(&uri) {
                        self.info.folder = folder;
                    }
                }
                _ => {}
            }
        }

        self.screen = self.reader.read(&self.terminal);

        // A question Claude asks before the first key (like "Do you trust this folder?")
        // must not stay hidden: answering it blind picks its default, which can be "No, exit".
        if asks_a_question(&self.screen) {
            self.shown = true;
        }
        notices
    }

    /// Fit the terminal to its box. Claude hears the new size and redraws to fit.
    fn fit(&mut self, cols: u16, rows: u16, cell_px: (u32, u32)) {
        if self.terminal.cols().ok() == Some(cols) && self.terminal.rows().ok() == Some(rows) {
            return;
        }
        self.cell_px = cell_px;

        let _ = self.terminal.resize(cols, rows, cell_px.0, cell_px.1);
        let pty_size = PtySize {
            rows,
            cols,
            ..Default::default()
        };
        let _ = self.hidden.pty.resize(pty_size);

        self.screen = self.reader.read(&self.terminal);
    }

    fn send_key(&mut self, keystroke: &Keystroke) {
        self.jump_to_newest();
        let bytes = key_bytes(&mut self.keys, &self.terminal, keystroke);
        let _ = self.hidden.writer.write_all(&bytes);
        self.shown = true;

        // The key with its Ctrl, Alt or Shift, like "ctrl-c" or "enter".
        let key = keystroke.unparse();

        // Claude sends no hook when he answers No, so the row goes back to Ready here.
        if self.status == Status::NeedsYou && answers_no(&self.screen, &key) {
            self.status = Status::Ready;
            return;
        }
        let codex = self.tool == Some(CODEX);
        self.status = self.status.after_key(&key, codex);
    }

    /// Send pasted text. When the program asks for it (Claude and Codex do), the text is
    /// wrapped in markers, so its line breaks don't each send a message.
    fn paste(&mut self, text: &str) {
        self.jump_to_newest();
        let bracketed = self.terminal.mode(Mode::BRACKETED_PASTE).unwrap_or(false);

        let _ = self.hidden.writer.write_all(&paste_bytes(text, bracketed));
        self.shown = true;
    }

    /// The mouse wheel moves back through what scrolled off the top.
    fn scroll(&mut self, pixels: f32) {
        self.scroll_left += pixels / ROW_HEIGHT;
        let rows = self.scroll_left.trunc();
        self.scroll_left -= rows;
        if rows == 0. {
            return;
        }

        // Claude draws its own full screen and keeps its own history, so it asks for the
        // mouse, and the wheel goes to it: one wheel click per row, up or down.
        if self.terminal.is_mouse_tracking().unwrap_or(false) {
            let bytes = self.wheel_bytes(rows > 0., rows.abs() as usize);
            let _ = self.hidden.writer.write_all(&bytes);
            return;
        }

        // gpui counts a wheel turn up as more; Ghostty counts up as less.
        self.terminal
            .scroll_viewport(ScrollViewport::Delta(-rows as isize));
        self.screen = self.reader.read(&self.terminal);
    }

    /// Wheel clicks as the program asked to hear them, pointed at the middle of its screen.
    fn wheel_bytes(&mut self, up: bool, clicks: usize) -> Vec<u8> {
        let (cell_w, cell_h) = self.cell_px;
        let width = u32::from(self.terminal.cols().unwrap_or(COLS)) * cell_w;
        let height = u32::from(self.terminal.rows().unwrap_or(ROWS)) * cell_h;
        self.mouse
            .set_options_from_terminal(&self.terminal)
            .set_size(mouse::EncoderSize {
                screen_width: width,
                screen_height: height,
                cell_width: cell_w,
                cell_height: cell_h,
                padding_top: 0,
                padding_bottom: 0,
                padding_right: 0,
                padding_left: 0,
            });

        let mut bytes = Vec::new();
        let Ok(mut event) = mouse::Event::new() else {
            return bytes;
        };
        let button = if up { mouse::Button::Four } else { mouse::Button::Five };
        let middle = mouse::Position { x: width as f32 / 2., y: height as f32 / 2. };
        event
            .set_action(mouse::Action::Press)
            .set_button(Some(button))
            .set_position(middle);

        for _ in 0..clicks {
            let _ = self.mouse.encode_to_vec(&event, &mut bytes);
        }
        bytes
    }

    /// Whether the box shows older lines instead of the newest ones.
    fn scrolled_up(&self) -> bool {
        !self.terminal.is_viewport_active().unwrap_or(true)
    }

    /// The cell (column, row) under a mouse spot, held inside the screen.
    fn cell_at(&self, spot: Point<Pixels>, cell_w: f32) -> (usize, usize) {
        let from = self.screen_at.get();
        let col = (f32::from(spot.x - from.x) / cell_w).max(0.) as usize;
        let row = (f32::from(spot.y - from.y) / ROW_HEIGHT).max(0.) as usize;
        let cols = usize::from(self.terminal.cols().unwrap_or(COLS));
        (col.min(cols - 1), row.min(self.screen.len().saturating_sub(1)))
    }

    /// The mouse went down: a drag from here picks letters. A plain click picks none.
    fn press_at(&mut self, spot: Point<Pixels>, cell_w: f32) {
        self.pressed = Some(self.cell_at(spot, cell_w));
        self.selection = None;
    }

    /// The mouse moved with the button held: pick everything from the press to here.
    fn drag_to(&mut self, spot: Point<Pixels>, cell_w: f32) {
        let Some(from) = self.pressed else {
            return;
        };
        let to = self.cell_at(spot, cell_w);
        let text = selected_text(&self.screen, from, to);

        // Only blank cells: nothing to copy, so Ctrl+C still goes to the program.
        self.selection = (to != from && !text.is_empty()).then_some(Selection { from, to, text });
    }

    /// The picked letters, but only while the screen still shows what was picked.
    /// When the program redraws those letters, the pick is dropped (it comes back only if
    /// the same text returns), so what is copied is always what was highlighted.
    fn picked(&self) -> Option<&Selection> {
        self.selection
            .as_ref()
            .filter(|pick| selected_text(&self.screen, pick.from, pick.to) == pick.text)
    }

    /// Typing or pasting jumps back to the newest lines, like other terminals.
    fn jump_to_newest(&mut self) {
        self.selection = None;
        if self.scrolled_up() {
            self.terminal.scroll_viewport(ScrollViewport::Bottom);
            self.screen = self.reader.read(&self.terminal);
        }
    }

    /// Claude's screen, once the chat has had its first key; empty before that.
    /// Dragging the mouse over it picks letters.
    fn screen_view(&self, cx: &mut Context<AiConsole>) -> Stateful<Div> {
        // The invisible canvas tells the chat where its screen is in the window. It also
        // listens for every mouse move in the window, so a fast drag that leaves the box
        // still extends the pick (the box itself only hears moves over it).
        let screen_at = self.screen_at.clone();
        let id = self.id;
        let console = cx.weak_entity();
        let place = canvas(
            move |bounds, _, _| screen_at.set(bounds.origin),
            move |_, _, window, _| {
                let console = console.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if !phase.bubble() {
                        return;
                    }
                    let cell_w = cell_advance(window);
                    let held = event.pressed_button == Some(MouseButton::Left);
                    let _ = console.update(cx, |console, cx| {
                        let Some(chat) = console.chats.iter_mut().find(|chat| chat.id == id)
                        else {
                            return;
                        };

                        // Only a drag that began in this box changes what is drawn, so only
                        // that redraws. Every box hears every move in the window.
                        if !held {
                            chat.pressed = None;
                        } else if chat.pressed.is_some() {
                            chat.drag_to(event.position, cell_w);
                            cx.notify();
                        }
                    });
                });
            },
        );

        let screen = div()
            .id(("screen", id as usize))
            .relative()
            .line_height(px(ROW_HEIGHT))
            .child(place.absolute().size_full())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |console, event: &MouseDownEvent, window, cx| {
                    let cell_w = cell_advance(window);
                    if let Some(chat) = console.chats.iter_mut().find(|chat| chat.id == id) {
                        chat.press_at(event.position, cell_w);
                    }
                    cx.notify();
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |console, _: &MouseUpEvent, _, _| {
                    if let Some(chat) = console.chats.iter_mut().find(|chat| chat.id == id) {
                        chat.pressed = None;
                    }
                }),
            )
            // Let go outside the screen: the drag is over there too.
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(move |console, _: &MouseUpEvent, _, _| {
                    if let Some(chat) = console.chats.iter_mut().find(|chat| chat.id == id) {
                        chat.pressed = None;
                    }
                }),
            );
        if !self.shown {
            return screen;
        }

        // Each row is one line of text drawn in pieces, each with its own colors.
        let picked = self.picked();
        let rows = self.screen.iter().enumerate().map(|(y, row)| {
            let range = picked.and_then(|pick| selected_bytes(row, y, pick.from, pick.to));
            let pieces = match range {
                Some(range) => highlight(&row.pieces, range),
                None => row.pieces.clone(),
            };
            let runs = pieces.iter().map(text_run).collect();
            let text = StyledText::new(row.text.clone()).with_runs(runs);
            div().whitespace_nowrap().child(text)
        });

        screen.children(rows)
    }
}

/// What a paste sends. Ghostty takes out control codes that could act like typed keys.
fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    // Windows text ends lines with CR LF, which Ghostty would turn into two Enters.
    let mut data = text.replace("\r\n", "\n").into_bytes();
    let mut bytes = vec![0; data.len() + 16];
    let len = paste::encode(&mut data, bracketed, &mut bytes).unwrap_or(0);
    bytes.truncate(len);
    bytes
}

/// Claude's start-up questions (trust this folder, new MCP servers) end in this line.
/// Claude has written it as "Enter to confirm" and "enter to confirm", so case is ignored.
// This matches Claude's wording, so if Claude rewords it, update this text.
fn asks_a_question(screen: &[ScreenRow]) -> bool {
    screen
        .iter()
        .any(|row| row.text.to_lowercase().contains("enter to confirm"))
}

/// Whether a key answers Claude's question with No. Claude numbers its answers ("3. No")
/// and marks the one Enter picks with ❯.
// This matches Claude's wording, so if Claude rewords it, update this text.
fn answers_no(screen: &[ScreenRow], key: &str) -> bool {
    screen.iter().any(|row| {
        let text = row.text.trim();
        let picked = text.starts_with('❯');
        let answer = text.trim_start_matches('❯').trim_start();

        let Some((number, label)) = answer.split_once(". ") else {
            return false;
        };
        let chosen = if key == "enter" { picked } else { number == key };
        chosen && (label == "No" || label.starts_with("No,"))
    })
}

impl Drop for LiveChat {
    /// Closing a chat (or the app) ends its program too.
    fn drop(&mut self) {
        let _ = self.hidden.killer.kill();
    }
}

// 8. Grid

/// How many boxes across and down: 1, 2 side by side, then 2x2, 3x2 and 4x2.
fn grid_shape(chats: usize) -> (usize, usize) {
    match chats {
        0 | 1 => (1, 1),
        2 => (2, 1),
        3 | 4 => (2, 2),
        5 | 6 => (3, 2),
        _ => (4, 2),
    }
}

/// Space around and between boxes (gap_2 and p_2 in gpui), inside a box (p_2),
/// and for a box's top line.
const GAP: f32 = 8.;
const BOX_PAD: f32 = 8.;
const HEADER: f32 = 28.;

/// Each box's size, and how many terminal columns and rows fit inside it.
struct Fit {
    box_w: f32,
    box_h: f32,
    cols: u16,
    rows: u16,
}

fn fit_boxes(area_w: f32, area_h: f32, chats: usize, cell_w: f32) -> Fit {
    let (across, down) = grid_shape(chats);
    let box_w = (area_w - GAP * (across as f32 + 1.)) / across as f32;
    let box_h = (area_h - GAP * (down as f32 + 1.)) / down as f32;

    // The 2 is the box's 1 px border on each side.
    let inner_w = box_w - 2. * BOX_PAD - 2.;
    let inner_h = box_h - 2. * BOX_PAD - 2. - HEADER;

    Fit {
        box_w,
        box_h,
        cols: (inner_w / cell_w).floor().max(10.) as u16,
        rows: (inner_h / ROW_HEIGHT).floor().max(3.) as u16,
    }
}

// 9. Window

/// What the right side asks for while a new chat is being set up.
enum Picking {
    Folder(Vec<PathBuf>),
    Model(PathBuf),
}

/// The whole window: the sidebar, and every chat in a grid (or a picker) on the right.
struct AiConsole {
    chats: Vec<LiveChat>,
    next_id: u64,
    /// The chat that gets the keys. Its box has a blue border.
    focused: Option<u64>,
    picking: Option<Picking>,
    /// Why the last new chat didn't start, shown until the next try.
    problem: Option<SharedString>,
    sidebar_open: bool,
    focus: FocusHandle,
    /// Whether each tool (in TOOLS order) is signed in, from the last check.
    connections: [Connection; 2],
    /// Where hooks reach the app (see 10). None when it couldn't listen.
    port: Option<u16>,
    /// This run's secret: a command (see 14) is refused without it.
    token: String,
    /// A toast rings this with its chat's id when it is clicked.
    clicked: Sender<u64>,
    /// Every notification, newest last, for the panel (see 11a).
    notes: Vec<Note>,
    notes_open: bool,
    /// Whether the window is in front, kept up to date by the window's own news.
    window_active: bool,
}

impl AiConsole {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (clicked, clicks) = async_channel::unbounded();
        let hooks = listen_for_hooks();

        let mut console = Self {
            chats: Vec::new(),
            next_id: 0,
            focused: None,
            picking: None,
            problem: None,
            sidebar_open: true,
            focus: cx.focus_handle(),
            connections: [Connection::Checking; 2],
            port: hooks.as_ref().map(|(port, ..)| *port),
            token: cli::new_token(),
            clicked,
            notes: Vec::new(),
            notes_open: false,
            window_active: window.is_window_active(),
        };

        // Coming to the front reads the chat that has the keys: redraw to clear its ring.
        cx.observe_window_activation(window, |console, window, cx| {
            console.window_active = window.is_window_active();
            cx.notify();
        })
        .detach();

        if let Err(err) = write_claude_hooks(&claude_hooks_file(), &app_path()) {
            let problem = format!("Could not save Claude's hook settings: {err}");
            console.problem = Some(problem.into());
        }

        // Copies of claude and codex that add the hooks, for chats typed in a plain terminal.
        if let Err(err) = cli::write_shims(&cli::shim_folder(&settings_folder()), &app_path()) {
            let problem = format!("Could not save the claude and codex shims: {err}");
            console.problem = Some(problem.into());
        }

        // The hooks' doorbell: news about a chat updates its row. A port file lets
        // `aiconsole list` and the rest find this app from outside.
        if let Some((port, news, calls)) = hooks {
            let _ = cli::write_port_file(&settings_folder(), port, &console.token);

            cx.spawn_in(window, async move |this, cx| {
                while let Ok(call) = calls.recv().await {
                    let _ = this.update_in(cx, |console, _, cx| {
                        console.api_call(call, cx);
                    });
                }
            })
            .detach();

            cx.spawn_in(window, async move |this, cx| {
                while let Ok((chat, json)) = news.recv().await {
                    let _ = this.update_in(cx, |console, _window, cx| {
                        console.hook_news(chat, &json);
                        cx.notify();
                    });
                }
            })
            .detach();
        }

        // A click on a toast brings the window up, with the keys going to that chat.
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(chat) = clicks.recv().await {
                let _ = this.update_in(cx, |console, window, cx| {
                    if console.chats.iter().any(|live| live.id == chat) {
                        console.focused = Some(chat);
                        console.picking = None;
                        console.window_active = true;
                    }
                    window.activate_window();
                    cx.notify();
                });
            }
        })
        .detach();

        console.watch_details(cx);
        console.check_tools(true, cx);
        console
    }

    /// A hook said what a chat is doing: update its row. A chat that needs him or is done
    /// also sends a notification (see notify_chat).
    fn hook_news(&mut self, chat: u64, json: &str) {
        let Some((status, words)) = read_hook(json) else {
            return;
        };
        let Some(live) = self.chats.iter_mut().find(|live| live.id == chat) else {
            return;
        };

        // Hooks run in the background, so a Stop can land after the program ended.
        if live.status == Status::Ended {
            return;
        }
        live.status = status;
        if let Some(words) = words {
            live.last = short(&words).into();
        }

        let title = match status {
            Status::NeedsYou => format!("{} needs you", live.name),
            Status::Done => format!("{} is done", live.name),
            _ => return,
        };
        let body = live.last.to_string();
        self.notify_chat(chat, title, body);
    }

    /// A chat wants to be seen: a hook, an escape sequence in its output, or the CLI.
    /// It goes in the panel and the sidebar row. It counts as unread, with a toast, unless
    /// that chat has the keys and the window is in front.
    fn notify_chat(&mut self, chat: u64, title: String, body: String) {
        let focused = self.focused == Some(chat);
        let unread = is_unread(focused, self.window_active);
        let Some(live) = self.chats.iter_mut().find(|live| live.id == chat) else {
            return;
        };

        let said = if body.is_empty() { &title } else { &body };
        if !said.is_empty() {
            live.last = short(said).into();
        }

        let note = Note {
            chat,
            chat_name: live.name.clone(),
            title: title.clone().into(),
            body: body.clone().into(),
            at: Instant::now(),
        };
        keep_note(&mut self.notes, note);

        if !unread {
            return;
        }
        live.unread += 1;
        let title = if title.is_empty() { live.name.to_string() } else { title };
        live.toast = show_toast(&title, &body, chat, self.clicked.clone()).ok();
    }

    /// Focus, or typing, or the panel's click: that chat's notices are seen.
    fn mark_read(&mut self, chat: u64) {
        if let Some(live) = self.chats.iter_mut().find(|live| live.id == chat) {
            live.unread = 0;
        }
    }

    /// Ctrl+Shift+U: focus the chat with the newest unread notice.
    fn jump_to_unread(&mut self) {
        let chats = &self.chats;
        let unread = |id| chats.iter().any(|chat| chat.id == id && chat.unread > 0);
        if let Some(id) = latest_unread(&self.notes, unread) {
            self.focused = Some(id);
            self.picking = None;
            self.mark_read(id);
        }
    }

    /// One background task for every chat: every few seconds, look up each live chat's git
    /// branch and listening ports off the window thread, then update the rows that changed.
    fn watch_details(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                // Chats that ended need no more looking.
                let Ok(targets) = this.update(cx, |console, _| {
                    let live = console.chats.iter().filter(|chat| chat.status != Status::Ended);
                    live.map(|chat| (chat.id, chat.info.pid, chat.info.folder.clone()))
                        .collect::<Vec<_>>()
                }) else {
                    return;
                };

                let found = cx
                    .background_executor()
                    .spawn(async move { look_up_details(targets) })
                    .await;

                let _ = this.update(cx, |console, cx| {
                    let mut changed = false;
                    for (id, git, ports) in found {
                        let Some(chat) = console.chats.iter_mut().find(|chat| chat.id == id)
                        else {
                            continue;
                        };
                        changed |= chat.info.set(git, ports);
                    }
                    if changed {
                        cx.notify();
                    }
                });

                cx.background_executor().timer(DETAILS_EVERY).await;
            }
        })
        .detach();
    }

    /// Ask every tool whether it is signed in, off the window thread. On the check at
    /// open, when no tool is ready yet, the setup box opens by itself.
    fn check_tools(&mut self, at_open: bool, cx: &mut Context<Self>) {
        self.connections = [Connection::Checking; 2];

        cx.spawn(async move |this, cx| {
            let answers = cx
                .background_executor()
                .spawn(async { TOOLS.map(check) })
                .await;

            let _ = this.update(cx, |console, cx| {
                console.connections = answers;

                let none_ready = answers.iter().all(|&answer| answer != Connection::Connected);
                if at_open && none_ready {
                    console.start_setup(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The + button: read the folder list fresh, so edits to it show right away.
    fn pick_folder(&mut self) {
        self.picking = Some(Picking::Folder(read_folders(&folders_file())));
        self.problem = None;
    }

    /// "Other folder…": open the Windows folder picker and add the pick to the list.
    fn pick_other_folder(&mut self, cx: &mut Context<Self>) {
        let options = PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Pick a folder for the chat".into()),
        };
        let answer = cx.prompt_for_paths(options);

        cx.spawn(async move |this, cx| {
            // Cancelling the picker leaves the folder list on screen.
            let Ok(Ok(Some(paths))) = answer.await else {
                return;
            };
            let Some(folder) = paths.into_iter().next() else {
                return;
            };
            let saved = add_folder(&folders_file(), &folder);

            let _ = this.update(cx, |console, cx| {
                if let Err(err) = saved {
                    let problem = format!("Could not save the folder list: {err}");
                    console.problem = Some(problem.into());
                }
                console.picking = Some(Picking::Model(folder));
                cx.notify();
            });
        })
        .detach();
    }

    fn start_chat(
        &mut self,
        folder: PathBuf,
        tool: Tool,
        model: &'static str,
        cx: &mut Context<Self>,
    ) {
        let test_program = std::env::var("AICONSOLE_CMD").ok();
        let words = chat_command(test_program, tool, model, &app_path());
        let name = folder_name(&folder).into();

        // Claude's welcome box stays hidden until the first key. Codex asks its own
        // start-up questions, so its screen shows right away.
        if let Some(chat) = self.open_box(&words, &folder, name, model, Some(tool), cx) {
            chat.shown = tool == CODEX;
        }
    }

    /// The setup box: PowerShell in the home folder, with the guide on top.
    /// There is only ever one; asking again just sends the keys to it.
    fn start_setup(&mut self, cx: &mut Context<Self>) {
        if let Some(setup) = self
            .chats
            .iter()
            .find(|chat| chat.tool.is_none() && chat.model == "PowerShell")
        {
            self.focused = Some(setup.id);
            self.picking = None;
            return;
        }

        let home = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or_default();
        let words = setup_command();
        let name = "Setup".into();
        if let Some(chat) = self.open_box(&words, &home, name, "PowerShell", None, cx) {
            chat.shown = true;
        }
    }

    /// Start a program in a new box in the grid and send the keys there. The new chat
    /// comes back so the caller can change how it starts; None when it couldn't start.
    fn open_box(
        &mut self,
        words: &[String],
        folder: &Path,
        name: SharedString,
        model: &'static str,
        tool: Option<Tool>,
        cx: &mut Context<Self>,
    ) -> Option<&mut LiveChat> {
        self.picking = None;
        if self.chats.len() >= MAX_CHATS {
            return None;
        }

        // The chat's hooks tell the app which chat they are about, and where the app is.
        let id = self.next_id;
        self.next_id += 1;
        let mut env = vec![("AICONSOLE_CHAT", id.to_string())];
        if let Some(port) = self.port {
            env.push(("AICONSOLE_PORT", port.to_string()));
            env.push(("AICONSOLE_TOKEN", self.token.clone()));
        }

        let (hidden, output) = match start_hidden_terminal(words, folder, &env) {
            Ok(started) => started,
            Err(problem) => {
                self.problem = Some(problem.into());
                return None;
            }
        };

        let mut chat = LiveChat::new(id, name, model, tool, hidden);
        chat.info.folder = folder.to_path_buf();
        self.chats.push(chat);
        self.focused = Some(id);
        self.problem = None;

        // Way 2, the doorbell: this task sleeps until the chat's threads ring,
        // so the window never waits on Claude and never freezes.
        cx.spawn(async move |this, cx| {
            while let Ok(first) = output.recv().await {
                // Take everything else that piled up, then draw once.
                let mut bytes = Vec::new();
                let mut ended = false;
                let rings =
                    std::iter::once(first).chain(std::iter::from_fn(|| output.try_recv().ok()));

                for ring in rings {
                    match ring {
                        Ring::Output(more) => bytes.extend(more),
                        Ring::Ended => ended = true,
                    }
                }

                // The chat may have been closed; then this task is done too.
                let fed = this.update(cx, |console, cx| {
                    let Some(chat) = console.chats.iter_mut().find(|chat| chat.id == id) else {
                        return false;
                    };
                    let notices = chat.feed(&bytes);
                    if ended {
                        chat.status = Status::Ended;
                    }
                    let setup_ended = ended && chat.tool.is_none();

                    for notice in notices {
                        console.notify_chat(id, notice.title, notice.body);
                    }
                    cx.notify();

                    // Typing exit in the setup box closes it, like the ×.
                    if setup_ended {
                        console.close_chat(id, cx);
                        return false;
                    }
                    true
                });
                if !matches!(fed, Ok(true)) {
                    return;
                }
            }
        })
        .detach();

        self.chats.last_mut()
    }

    /// The × on a box: end that chat, and hand the keys to the newest one left.
    /// Closing the setup box checks the tools again, so a new sign-in shows without a restart.
    fn close_chat(&mut self, id: u64, cx: &mut Context<Self>) {
        let was_setup = self
            .chats
            .iter()
            .any(|chat| chat.id == id && chat.tool.is_none());
        self.chats.retain(|chat| chat.id != id);

        if self.focused == Some(id) {
            self.focused = self.chats.last().map(|chat| chat.id);
        }

        if was_setup {
            self.check_tools(false, cx);
        }
    }

    fn key_down(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) {
        // The notification keys: Ctrl+Shift+U jumps to the newest unread chat,
        // Ctrl+Shift+I opens or closes the panel, and Escape closes it.
        let modifiers = keystroke.modifiers;
        if modifiers.control && modifiers.shift && keystroke.key == "u" {
            self.jump_to_unread();
            return;
        }
        if modifiers.control && modifiers.shift && keystroke.key == "i" {
            self.notes_open = !self.notes_open;
            return;
        }
        if self.notes_open && keystroke.key == "escape" {
            self.notes_open = false;
            return;
        }

        // While picking, keys go to no chat. Escape backs out.
        if self.picking.is_some() {
            if keystroke.key == "escape" {
                self.picking = None;
            }
            return;
        }

        let focused = self.focused;
        let Some(chat) = self.chats.iter_mut().find(|chat| Some(chat.id) == focused) else {
            return;
        };

        // Ctrl+C with letters picked copies them. With none, it goes to the program as usual.
        let picked = chat.picked().map(|pick| pick.text.clone());
        if keystroke.modifiers.control && keystroke.key == "c" && let Some(text) = picked {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            chat.selection = None;
            return;
        }

        // Ctrl+V pastes text, like in Windows Terminal. (Claude pastes pictures with Alt+V.)
        if keystroke.modifiers.control && keystroke.key == "v" {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                chat.paste(&text);
            }
            return;
        }

        chat.unread = 0;
        chat.send_key(keystroke);
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let open = self.sidebar_open;

        // The + button grays out at the most chats.
        let plus_label = if open { "+ New chat" } else { "+" };
        let new_chat = if self.chats.len() < MAX_CHATS {
            button("new-chat", plus_label).on_click(cx.listener(|console, _, window, cx| {
                console.pick_folder();
                window.focus(&console.focus);
                cx.notify();
            }))
        } else {
            button("new-chat", plus_label).text_color(rgb(0x484f58))
        };

        let toggle_label = if open { "«" } else { "»" };
        let toggle = button("toggle", toggle_label).on_click(cx.listener(|console, _, _, cx| {
            console.sidebar_open = !console.sidebar_open;
            cx.notify();
        }));

        // Open: a row per chat. Closed: a dot per chat. Clicking either sends keys there.
        let chats: Vec<_> = self
            .chats
            .iter()
            .map(|chat| {
                let id = chat.id;
                let focused = self.focused == Some(id);
                let look = if open {
                    chat_row(chat, focused)
                } else {
                    chat_dot(chat, focused)
                };

                look.id(("chat", id as usize))
                    .cursor_pointer()
                    .on_click(cx.listener(move |console, _, window, cx| {
                        console.focused = Some(id);
                        console.picking = None;
                        window.focus(&console.focus);
                        cx.notify();
                    }))
            })
            .collect();

        let top = if open {
            div().flex().gap_2().child(new_chat.flex_1()).child(toggle)
        } else {
            div().flex().flex_col().gap_2().child(toggle).child(new_chat)
        };

        let width = if open { SIDEBAR_OPEN } else { SIDEBAR_CLOSED };

        // flex_none keeps the width when the right side has a long line, like an error.
        div()
            .id("sidebar")
            .overflow_y_scroll()
            .flex_none()
            .w(px(width))
            .h_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .bg(rgb(0x161b22))
            .child(top)
            .child(self.notes_button(cx))
            .children(chats)
    }

    /// Every chat at once: rows of boxes, filled left to right.
    fn grid(&self, fit: &Fit, cx: &mut Context<Self>) -> Div {
        let (across, _) = grid_shape(self.chats.len());

        let lines: Vec<_> = self
            .chats
            .chunks(across)
            .map(|line| {
                let boxes: Vec<_> = line.iter().map(|chat| self.chat_box(chat, fit, cx)).collect();
                div().flex().gap_2().children(boxes)
            })
            .collect();

        div().flex().flex_col().gap_2().p_2().children(lines)
    }

    /// One chat's box: "AIConsole · Haiku" and a × on top, Claude's screen below.
    /// Clicking the box sends the keys there.
    fn chat_box(&self, chat: &LiveChat, fit: &Fit, cx: &mut Context<Self>) -> Stateful<Div> {
        let id = chat.id;
        let border = if self.focused == Some(id) { 0x388bfd } else { 0x30363d };
        // An unread notice puts a thicker, brighter ring on the box.
        let (border, ring) = if chat.unread > 0 { (RING, true) } else { (border, false) };

        let close = div()
            .id(("close", id as usize))
            .flex_none()
            .px_1()
            .cursor_pointer()
            .hover(|style| style.text_color(rgb(0xf85149)))
            .child("×")
            .on_click(cx.listener(move |console, _, window, cx| {
                console.close_chat(id, cx);
                window.focus(&console.focus);
                // The box under the × would also take the click and focus the closed chat.
                cx.stop_propagation();
                cx.notify();
            }));

        // A long name ends in "…" so it never pushes the × out of the box.
        let mut words = format!("{} · {}", chat.name, chat.model);
        if chat.scrolled_up() {
            words.push_str(" · scrolled up");
        }
        let title = div().flex_1().truncate().child(words);

        let header = div()
            .h(px(HEADER))
            .flex()
            .items_center()
            .border_b_1()
            .border_color(rgb(0x30363d))
            .text_color(rgb(0x8b949e))
            .child(title)
            .child(close);

        div()
            .id(("box", id as usize))
            .w(px(fit.box_w))
            .h(px(fit.box_h))
            .flex()
            .flex_col()
            .p_2()
            .when(ring, |box_| box_.border_4())
            .when(!ring, |box_| box_.border_1())
            .border_color(rgb(border))
            .rounded_md()
            .overflow_hidden()
            .child(header)
            .child(chat.screen_view(cx))
            .on_click(cx.listener(move |console, _, window, cx| {
                console.focused = Some(id);
                window.focus(&console.focus);
                cx.notify();
            }))
            .on_scroll_wheel(cx.listener(move |console, event: &ScrollWheelEvent, _, cx| {
                let pixels = event.delta.pixel_delta(px(ROW_HEIGHT)).y;
                if let Some(chat) = console.chats.iter_mut().find(|chat| chat.id == id) {
                    chat.scroll(f32::from(pixels));
                }
                cx.notify();
            }))
    }

    fn folder_picker(&self, folders: &[PathBuf], cx: &mut Context<Self>) -> Div {
        let rows: Vec<_> = folders
            .iter()
            .enumerate()
            .map(|(index, folder)| {
                let path = div()
                    .text_sm()
                    .text_color(rgb(0x8b949e))
                    .child(folder.display().to_string());
                let picked = folder.clone();

                button(("folder", index), folder_name(folder))
                    .child(path)
                    .on_click(cx.listener(move |console, _, _, cx| {
                        console.picking = Some(Picking::Model(picked.clone()));
                        cx.notify();
                    }))
            })
            .collect();

        let other = button("other-folder", "Other folder…").on_click(cx.listener(
            |console, _, _, cx| {
                console.pick_other_folder(cx);
            },
        ));

        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_4()
            .child("Pick a folder")
            .children(rows)
            .child(other)
            .child(self.cancel_button(cx))
    }

    /// Every tool's models, then "Connect tools…" to open the setup box.
    fn model_picker(&self, folder: &Path, cx: &mut Context<Self>) -> Div {
        let groups: Vec<_> = TOOLS
            .into_iter()
            .zip(self.connections)
            .map(|(tool, connection)| self.model_group(tool, connection, folder, cx))
            .collect();

        let connect = button("connect", "Connect tools…").on_click(cx.listener(
            |console, _, window, cx| {
                console.start_setup(cx);
                window.focus(&console.focus);
                cx.notify();
            },
        ));

        div()
            .flex()
            .flex_col()
            .gap_4()
            .p_4()
            .child(format!("Pick a model for {}", folder_name(folder)))
            .children(groups)
            .child(connect)
            .child(self.cancel_button(cx))
    }

    /// One tool's models. A tool that isn't connected shows them grayed out, with the reason.
    fn model_group(
        &self,
        tool: Tool,
        connection: Connection,
        folder: &Path,
        cx: &mut Context<Self>,
    ) -> Div {
        let ready = connection == Connection::Connected;

        let heading = match connection.label() {
            "" => tool.name.to_string(),
            reason => format!("{} · {reason}", tool.name),
        };

        let rows: Vec<_> = tool
            .models
            .iter()
            .enumerate()
            .map(|(index, &model)| {
                let row = button((tool.program, index), model);
                if !ready {
                    return row.text_color(rgb(0x484f58));
                }

                let folder = folder.to_path_buf();
                row.on_click(cx.listener(move |console, _, window, cx| {
                    console.start_chat(folder.clone(), tool, model, cx);
                    window.focus(&console.focus);
                    cx.notify();
                }))
            })
            .collect();

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().text_color(rgb(0x8b949e)).child(heading))
            .children(rows)
    }

    fn cancel_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        button("cancel", "Cancel").on_click(cx.listener(|console, _, _, cx| {
            console.picking = None;
            cx.notify();
        }))
    }
}

/// The width of one letter of the terminal font: the space it takes, not just its ink.
impl AiConsole {
    /// The sidebar's button for the notifications panel, with the unread total.
    fn notes_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let total: u32 = self.chats.iter().map(|chat| chat.unread).sum();
        let label = match (self.sidebar_open, total) {
            (true, 0) => "Notifications".to_string(),
            (true, total) => format!("Notifications ({total})"),
            (false, _) => "!".to_string(),
        };

        let mut button = button("notes-button", label);
        if total > 0 {
            button = button.text_color(rgb(RING));
        }
        button.on_click(cx.listener(|console, _, window, cx| {
            console.notes_open = !console.notes_open;
            window.focus(&console.focus);
            cx.notify();
        }))
    }

    /// The panel on the right: every notification, newest first. A click jumps to its chat.
    fn notes_panel(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let clear = button("notes-clear", "Clear all").on_click(cx.listener(|console, _, _, cx| {
            console.notes.clear();
            for chat in &mut console.chats {
                chat.unread = 0;
            }
            cx.notify();
        }));
        let close = button("notes-close", "×").on_click(cx.listener(|console, _, _, cx| {
            console.notes_open = false;
            cx.notify();
        }));
        let top = div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_1().child("Notifications"))
            .child(clear)
            .child(close);

        let rows: Vec<_> = self
            .notes
            .iter()
            .enumerate()
            .rev()
            .map(|(index, note)| {
                let chat = note.chat;
                let heading = format!("{} · {}", note.chat_name, ago(note.at.elapsed().as_secs()));
                let title = if note.title.is_empty() { note.body.clone() } else { note.title.clone() };

                let mut row = div()
                    .id(("note", index))
                    .p_2()
                    .rounded_md()
                    .bg(rgb(0x21262d))
                    .cursor_pointer()
                    .child(div().text_sm().text_color(rgb(0x8b949e)).child(heading))
                    .child(div().child(title));
                if !note.title.is_empty() && !note.body.is_empty() {
                    row = row.child(div().text_sm().text_color(rgb(0x8b949e)).child(note.body.clone()));
                }
                row.on_click(cx.listener(move |console, _, window, cx| {
                    if console.chats.iter().any(|live| live.id == chat) {
                        console.focused = Some(chat);
                        console.picking = None;
                        console.mark_read(chat);
                    }
                    console.notes_open = false;
                    window.focus(&console.focus);
                    // The box under the row would also take the click and take the focus.
                    cx.stop_propagation();
                    cx.notify();
                }))
            })
            .collect();

        let empty = self.notes.is_empty().then(|| div().text_color(rgb(0x8b949e)).child("Nothing yet."));

        div()
            .id("notes-panel")
            .absolute()
            .top_0()
            .right_0()
            .w(px(360.))
            .h_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .border_l_1()
            .border_color(rgb(0x30363d))
            .bg(rgb(0x161b22))
            .text_color(rgb(0xe6edf3))
            .child(top)
            .children(empty)
            .children(rows)
    }
}

fn cell_advance(window: &Window) -> f32 {
    let font_id = window.text_system().resolve_font(&font(FONT));
    window
        .text_system()
        .ch_advance(font_id, px(FONT_SIZE))
        .map(f32::from)
        .unwrap_or(FONT_SIZE * 0.6)
}

impl Render for AiConsole {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Measure one letter of the terminal font, then fit every chat's terminal to its box.
        // The advance is the space a letter takes; ch_width is only its ink, which is
        // narrower, and made the terminals wider than their boxes.
        let cell_w = cell_advance(window);
        let cell_px = (cell_w.round() as u32, ROW_HEIGHT as u32);

        let viewport = window.viewport_size();
        let sidebar_w = if self.sidebar_open { SIDEBAR_OPEN } else { SIDEBAR_CLOSED };
        let area_w = f32::from(viewport.width) - sidebar_w;
        let fit = fit_boxes(area_w, f32::from(viewport.height), self.chats.len(), cell_w);

        // The chat that has the keys, in a window in front, is being looked at.
        if self.window_active && let Some(id) = self.focused {
            self.mark_read(id);
        }

        for chat in &mut self.chats {
            chat.fit(fit.cols, fit.rows, cell_px);
        }

        // The right side: a picker while setting up a chat, else every chat in the grid.
        let right: AnyElement = match &self.picking {
            Some(Picking::Folder(folders)) => self.folder_picker(folders, cx).into_any_element(),
            Some(Picking::Model(folder)) => self.model_picker(folder, cx).into_any_element(),
            None if self.chats.is_empty() => div()
                .p_4()
                .text_color(rgb(0x8b949e))
                .child("Click + New chat to start.")
                .into_any_element(),
            None => self.grid(&fit, cx).into_any_element(),
        };

        let problem = self
            .problem
            .clone()
            .map(|problem| div().px_4().pt_2().text_color(rgb(0xf85149)).child(problem));

        // Both sides scroll, so a long folder or chat list never falls off the bottom.
        let panel = div()
            .id("panel")
            .overflow_y_scroll()
            .flex_1()
            .h_full()
            .bg(rgb(BACKGROUND))
            .font_family(FONT)
            .text_size(px(FONT_SIZE))
            .text_color(rgb(TEXT))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|console, event: &KeyDownEvent, _window, cx| {
                console.key_down(&event.keystroke, cx);
                // The app used the key, so Windows doesn't also act on it
                // (Alt+Space would open the window menu, Alt+letters would beep).
                cx.stop_propagation();
                cx.notify();
            }))
            .children(problem)
            .child(right);

        div()
            .relative()
            .flex()
            .size_full()
            .child(self.sidebar(cx))
            .child(panel)
            .children(self.notes_open.then(|| self.notes_panel(cx)))
    }
}

// 10. Hooks

// Claude runs a hook on each event: a new message, a question for him, a finished turn.
// Every hook runs this app again as `aiconsole notify`, which passes Claude's news (JSON)
// on to the running app over a local connection. The app gives each chat's terminal two
// settings: AICONSOLE_CHAT (which chat it is) and AICONSOLE_PORT (where the app listens).
// Codex has no hooks for every event, only "notify" after each turn.

/// Claude's hook settings for every chat: %APPDATA%\AIConsole\claude-hooks.json.
fn claude_hooks_file() -> PathBuf {
    settings_folder().join("claude-hooks.json")
}

/// This app's own path with forward slashes. Claude runs hooks in Git Bash, which reads
/// a backslash as an escape.
fn app_path() -> String {
    std::env::current_exe()
        .map(|exe| exe.display().to_string().replace('\\', "/"))
        .unwrap_or_default()
}

/// Write Claude's hook settings. It's written fresh each start, so it names this copy.
/// The hooks run in the background ("async"), so Claude never waits on them.
fn write_claude_hooks(file: &Path, app: &str) -> std::io::Result<()> {
    let command = format!("\"{app}\" notify");
    let hook = serde_json::json!([{
        "hooks": [{ "type": "command", "command": command, "async": true }]
    }]);
    let settings = serde_json::json!({
        "hooks": {
            "UserPromptSubmit": hook,
            "PermissionRequest": hook,
            "Notification": hook,
            "Stop": hook,
        }
    });

    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::write(file, settings.to_string())
}

/// `aiconsole notify`: pass a hook's news to the app. Claude sends it on stdin; Codex adds
/// it as the last word. With no app to reach it just ends, so Claude never shows an error.
fn notify(last_word: Option<String>) {
    let chat = std::env::var("AICONSOLE_CHAT");
    let port = std::env::var("AICONSOLE_PORT").map(|port| port.parse::<u16>());
    let (Ok(chat), Ok(Ok(port))) = (chat, port) else {
        return;
    };

    // Codex's last word is the news. Reading stdin there would wait forever.
    let json = match last_word {
        Some(word) if word.starts_with('{') => word,
        _ => {
            let mut text = String::new();
            let _ = std::io::stdin().read_to_string(&mut text);
            text
        }
    };

    if let Ok(mut app) = TcpStream::connect(("127.0.0.1", port)) {
        let _ = write!(app, "{chat}\n{json}");
    }
}

/// What the listener hands the window: hook news, and command requests (see 14).
type Listening = (u16, Receiver<(u64, String)>, Receiver<cli::Call>);

/// Listen for hooks on a free port on this PC only. Each hook connects once and sends
/// its chat's id on the first line, then the news. A connection whose first line is JSON
/// is instead a command channel (see 14), served on its own thread.
fn listen_for_hooks() -> Option<Listening> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).ok()?;
    let port = listener.local_addr().ok()?.port();
    let (doorbell, news) = async_channel::unbounded();
    let (commands, calls) = async_channel::unbounded();

    std::thread::spawn(move || {
        for hook in listener.incoming().flatten() {
            // A hook that never finishes sending must not stop the ones after it.
            let _ = hook.set_read_timeout(Some(Duration::from_secs(2)));
            let mut reader = std::io::BufReader::new(hook);
            let mut first = String::new();
            if std::io::BufRead::read_line(&mut reader, &mut first).is_err() {
                continue;
            }

            if first.starts_with('{') {
                let commands = commands.clone();
                std::thread::spawn(move || cli::serve(first, reader, commands));
                continue;
            }

            let mut json = String::new();
            let _ = reader.take(1 << 20).read_to_string(&mut json);

            let Some(chat) = first.strip_suffix('\n').and_then(|chat| chat.parse().ok()) else {
                continue;
            };
            if doorbell.send_blocking((chat, json)).is_err() {
                break;
            }
        }
    });

    Some((port, news, calls))
}

/// What a hook's news means: the chat's new status, and maybe new words for its row.
/// None means it changes nothing.
fn read_hook(json: &str) -> Option<(Status, Option<String>)> {
    let news: serde_json::Value = serde_json::from_str(json).ok()?;
    let field = |name: &str| news.get(name).and_then(serde_json::Value::as_str);

    // Claude names its event in hook_event_name, Codex in type.
    let event = field("hook_event_name").or_else(|| field("type"))?;
    let words = |name: &str| field(name).map(String::from);

    match event {
        "UserPromptSubmit" => Some((Status::Working, None)),
        "PermissionRequest" => {
            let tool = field("tool_name").unwrap_or("a tool");
            Some((Status::NeedsYou, Some(format!("Wants to use {tool}"))))
        }
        "Notification" => {
            // Claude notifies about permission too, but 6 seconds after PermissionRequest,
            // so that one is skipped. It also notifies after a minute of quiet and after a
            // sign in, which don't need him. The rest (like a question from a tool) count.
            let kind = field("notification_type").unwrap_or_default();
            if matches!(kind, "permission_prompt" | "idle_prompt" | "auth_success") {
                return None;
            }
            Some((Status::NeedsYou, words("message")))
        }
        "Stop" => Some((Status::Done, words("last_assistant_message"))),
        "agent-turn-complete" => Some((Status::Done, words("last-assistant-message"))),
        _ => None,
    }
}

/// The start of a message on one line, without the stars and backticks Claude marks code
/// and bold with and any control characters, short enough for a sidebar row and a toast.
fn short(words: &str) -> String {
    let flat = words.split_whitespace().collect::<Vec<_>>().join(" ");
    let flat: String = flat
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '*' | '`'))
        .collect();

    if flat.chars().count() <= 200 {
        return flat;
    }
    flat.chars().take(199).collect::<String>() + "…"
}

// 11. Toasts

/// The name Windows shows on the app's toasts. Windows only shows toasts from a name saved
/// in the person's own settings (no admin needed), the way installers do it.
const APP_ID: &str = "AIConsole";

/// Save the app's name for toasts. Saving it again each start changes nothing.
fn register_for_toasts() -> windows::core::Result<()> {
    let path = format!(r"Software\Classes\AppUserModelId\{APP_ID}");
    let key = windows_registry::CURRENT_USER.create(path)?;
    key.set_string("DisplayName", APP_ID)
}

/// What a toast says, in the layout Windows reads: a title line and one line under it.
fn toast_xml(title: &str, body: &str) -> String {
    let escape = |text: &str| {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };

    format!(
        "<toast><visual><binding template=\"ToastGeneric\">\
         <text>{}</text><text>{}</text></binding></visual></toast>",
        escape(title),
        escape(body)
    )
}

/// Pop up a toast. Clicking it rings `clicked` with the chat's id.
fn show_toast(
    title: &str,
    body: &str,
    chat: u64,
    clicked: Sender<u64>,
) -> windows::core::Result<ToastNotification> {
    // Test runs on a hidden desktop set this: a toast would still pop up on the real screen.
    if std::env::var_os("AICONSOLE_NO_TOASTS").is_some() {
        return Err(windows::core::Error::empty());
    }

    let page = XmlDocument::new()?;
    page.LoadXml(&HSTRING::from(toast_xml(title, body)))?;
    let toast = ToastNotification::CreateToastNotification(&page)?;

    // One toast per chat: a new one takes the old one's place in Windows' list, since the
    // app lets go of the old one and a click on it would do nothing. The group is this
    // app's process, so two open apps never replace each other's toasts.
    toast.SetTag(&HSTRING::from(chat.to_string()))?;
    toast.SetGroup(&HSTRING::from(std::process::id().to_string()))?;

    let on_click = TypedEventHandler::<ToastNotification, IInspectable>::new(move |_, _| {
        let _ = clicked.try_send(chat);
        Ok(())
    });
    toast.Activated(&on_click)?;

    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID))?.Show(&toast)?;
    Ok(toast)
}

// 11a. Notices
//
// A program in a chat can say "look at me" by printing an escape sequence: OSC 777
// (ESC ] 777;notify;Title;Body), OSC 99 (kitty's, in chunks) or OSC 9 (ESC ] 9;Text).
// Ghostty's engine doesn't report these, so OscScan reads the bytes before Ghostty does.
// A notice marks its chat unread, unless the person is looking at that chat right now.

/// What a program asked to show. The title can be empty.
#[derive(Clone, Debug, PartialEq)]
struct Notice {
    title: String,
    body: String,
}

/// Where the scan is in the bytes. One sequence can arrive split across two reads.
enum Scan {
    Ground,
    /// Saw ESC.
    Esc,
    /// Inside ESC ] ... collecting the payload.
    Osc(Vec<u8>),
    /// Saw ESC inside the payload: a backslash ends it (ESC \).
    OscEsc(Vec<u8>),
}

/// Longest payload kept. A longer one is a picture or junk, not a notice.
const OSC_MAX: usize = 8192;

struct OscScan {
    state: Scan,
    /// An OSC 99 notice still arriving in chunks: its id, title and body so far.
    chunked: Option<(String, String, String)>,
}

impl OscScan {
    fn new() -> Self {
        Self { state: Scan::Ground, chunked: None }
    }

    /// Every notice that finished in these bytes, in order.
    fn scan(&mut self, bytes: &[u8]) -> Vec<Notice> {
        let mut found = Vec::new();

        for &byte in bytes {
            let state = std::mem::replace(&mut self.state, Scan::Ground);
            self.state = match (state, byte) {
                (Scan::Ground | Scan::Esc, 0x1b) => Scan::Esc,
                (Scan::Esc, b']') => Scan::Osc(Vec::new()),
                (Scan::Osc(buf) | Scan::OscEsc(buf), 0x07) => {
                    found.extend(self.read(&buf));
                    Scan::Ground
                }
                (Scan::OscEsc(buf), b'\\') => {
                    found.extend(self.read(&buf));
                    Scan::Ground
                }
                (Scan::Osc(buf), 0x1b) => Scan::OscEsc(buf),
                // ESC ] inside a payload starts a new one.
                (Scan::OscEsc(_), b']') => Scan::Osc(Vec::new()),
                (Scan::Osc(mut buf), _) if buf.len() < OSC_MAX => {
                    buf.push(byte);
                    Scan::Osc(buf)
                }
                _ => Scan::Ground,
            };
        }
        found
    }

    /// One whole payload, the text between ESC ] and the end mark.
    fn read(&mut self, payload: &[u8]) -> Option<Notice> {
        let payload = String::from_utf8_lossy(payload);

        if let Some(rest) = payload.strip_prefix("777;notify;") {
            let (title, body) = rest.split_once(';').unwrap_or((rest, ""));
            return Some(Notice { title: title.into(), body: body.into() });
        }

        if let Some(text) = payload.strip_prefix("9;") {
            // ConEmu's other forms start with a number: 9;4;... is a progress bar.
            let number = text.split(';').next().unwrap_or("");
            let is_other_form = !number.is_empty()
                && number.len() <= 2
                && number.bytes().all(|byte| byte.is_ascii_digit());
            if text.is_empty() || is_other_form {
                return None;
            }
            return Some(Notice { title: String::new(), body: text.into() });
        }

        self.read_kitty(payload.strip_prefix("99;")?)
    }

    /// Kitty's form: `99;key=value:key=value;text`. The p key says title or body, i names
    /// the notice, and d=0 says more chunks follow. Encoded text (e=1) isn't read.
    fn read_kitty(&mut self, rest: &str) -> Option<Notice> {
        let (meta, text) = rest.split_once(';').unwrap_or((rest, ""));
        let key = |name: &str| {
            meta.split(':')
                .filter_map(|pair| pair.split_once('='))
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value)
        };

        let kind = key("p").unwrap_or("title");
        if key("e") == Some("1") || !matches!(kind, "title" | "body") {
            return None;
        }

        let id = key("i").unwrap_or("").to_string();
        let mut notice = match self.chunked.take() {
            Some(same) if same.0 == id => same,
            _ => (id, String::new(), String::new()),
        };
        if kind == "title" {
            notice.1.push_str(text);
        } else {
            notice.2.push_str(text);
        }

        if key("d") == Some("0") {
            self.chunked = Some(notice);
            return None;
        }
        if notice.1.is_empty() && notice.2.is_empty() {
            return None;
        }
        Some(Notice { title: notice.1, body: notice.2 })
    }
}

/// One line in the notifications panel.
struct Note {
    chat: u64,
    chat_name: SharedString,
    title: SharedString,
    body: SharedString,
    at: Instant,
}

/// The panel remembers this many notes, newest last.
const NOTES_KEPT: usize = 200;

fn keep_note(notes: &mut Vec<Note>, note: Note) {
    notes.push(note);
    if notes.len() > NOTES_KEPT {
        notes.remove(0);
    }
}

/// cmux's rule: a notification stays unread (and shows a toast) unless the person is
/// looking at that chat right now: the window is in front and the chat has the keys.
fn is_unread(chat_focused: bool, window_active: bool) -> bool {
    !(chat_focused && window_active)
}

/// The chat of the newest note that is still unread. `unread` says whether a chat is.
fn latest_unread(notes: &[Note], unread: impl Fn(u64) -> bool) -> Option<u64> {
    notes.iter().rev().map(|note| note.chat).find(|&chat| unread(chat))
}

/// "now", "5s ago", "3m ago", "2h ago".
fn ago(seconds: u64) -> String {
    match seconds {
        0..=1 => "now".into(),
        2..=59 => format!("{seconds}s ago"),
        60..=3599 => format!("{}m ago", seconds / 60),
        _ => format!("{}h ago", seconds / 3600),
    }
}

/// The small blue badge on a sidebar line: how many notices are unread.
fn unread_badge(count: u32) -> Div {
    div()
        .flex_none()
        .px_2()
        .rounded_full()
        .bg(rgb(RING))
        .text_color(rgb(0x0d1117))
        .text_sm()
        .child(count.to_string())
}

// 12. Start up

fn main() {
    // A hook running this app to pass on Claude's news, not a person opening it.
    // `notify` with flags is the command line's own (see 14); without, it is a hook.
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flags = args.iter().any(|arg| arg.starts_with("--"));
    match args.first().map(String::as_str) {
        Some("notify") if !flags => {
            notify(args.last().filter(|_| args.len() > 1).cloned());
            return;
        }
        Some(word) if cli::is_command(word) => std::process::exit(cli::run(&args)),
        _ => {}
    }

    // Without it the toasts don't show, but everything else still works.
    let _ = register_for_toasts();

    Application::new().run(|cx: &mut App| {
        // Closing the window ends the app.
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let bounds = Bounds::centered(None, size(px(1360.), px(760.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("AIConsole".into()),
                ..Default::default()
            }),
            ..Default::default()
        };

        cx.open_window(options, |window, cx| {
            let console = cx.new(|cx| AiConsole::new(window, cx));
            let focus = console.read(cx).focus.clone();
            window.focus(&focus);
            console
        })
        .expect("could not open the AIConsole window");
        cx.activate(true);
    });

    cli::remove_port_file(&settings_folder());
}

// 12b. Row details: folder, git branch and listening ports

/// How often the details are looked up again.
const DETAILS_EVERY: Duration = Duration::from_secs(3);

/// What a chat's sidebar row shows under its name, besides its status.
#[derive(Default)]
struct RowInfo {
    /// The program's process id. Its children count too.
    pid: Option<u32>,
    /// Starts as the chat's folder, and follows OSC 7 if a shell sends it.
    folder: PathBuf,
    /// None when the folder isn't a git repo or git isn't installed.
    branch: Option<String>,
    dirty: bool,
    ports: Vec<u16>,
}

impl RowInfo {
    fn new(pid: Option<u32>) -> Self {
        Self { pid, ..Self::default() }
    }

    /// Take a fresh look-up. True when the row would look different.
    fn set(&mut self, git: Option<(String, bool)>, ports: Vec<u16>) -> bool {
        let (branch, dirty) = match git {
            Some((branch, dirty)) => (Some(branch), dirty),
            None => (None, false),
        };
        let same = self.branch == branch && self.dirty == dirty && self.ports == ports;
        self.branch = branch;
        self.dirty = dirty;
        self.ports = ports;
        !same
    }
}

/// The compact muted line under a chat's name: "folder  branch*  :3000 :5173".
/// Long text is cut with an ellipsis. None when there is nothing to show.
fn row_details(info: &RowInfo) -> Option<Div> {
    let mut parts = Vec::new();

    if !info.folder.as_os_str().is_empty() {
        parts.push(folder_name(&info.folder));
    }
    if let Some(branch) = &info.branch {
        parts.push(format!("{branch}{}", if info.dirty { "*" } else { "" }));
    }
    if !info.ports.is_empty() {
        let ports: Vec<String> = info.ports.iter().map(|port| format!(":{port}")).collect();
        parts.push(ports.join(" "));
    }
    if parts.is_empty() {
        return None;
    }

    let line = div()
        .text_xs()
        .text_color(rgb(0x6e7681))
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .child(parts.join("  "));
    Some(line)
}

/// One chat's look-up: its id, its git state, its ports.
type Found = (u64, Option<(String, bool)>, Vec<u16>);

/// Look up the git state and the listening ports of every chat, in one pass.
fn look_up_details(targets: Vec<(u64, Option<u32>, PathBuf)>) -> Vec<Found> {
    let family = process_pairs();
    let listening = listening_ports();

    let mut found = Vec::new();
    for (id, pid, folder) in targets {
        let git = git_state(&folder);
        let ports = pid.map_or_else(Vec::new, |pid| ports_of(pid, &family, &listening));
        found.push((id, git, ports));
    }
    found
}

/// The branch and whether anything is uncommitted, for a folder. None when git is missing
/// or the folder isn't a repo. The window must never flash, so git runs with no console.
fn git_state(folder: &Path) -> Option<(String, bool)> {
    use std::os::windows::process::CommandExt;

    let output = std::process::Command::new("git")
        .args(["--no-optional-locks", "-C"])
        .arg(folder)
        .args(["status", "--porcelain=v2", "--branch"])
        .creation_flags(0x0800_0000)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }

    parse_git_status(&String::from_utf8_lossy(&output.stdout))
}

/// Read `git status --porcelain=v2 --branch`. A detached head shows its short commit.
fn parse_git_status(text: &str) -> Option<(String, bool)> {
    let mut head = None;
    let mut oid = "";
    let mut dirty = false;

    for line in text.lines() {
        if let Some(name) = line.strip_prefix("# branch.head ") {
            head = Some(name);
        } else if let Some(id) = line.strip_prefix("# branch.oid ") {
            oid = id;
        } else if !line.starts_with('#') && !line.is_empty() {
            dirty = true;
        }
    }

    let branch = match head? {
        "(detached)" => oid.chars().take(7).collect(),
        name => name.to_string(),
    };
    Some((branch, dirty))
}

/// The folder in an OSC 7 report (`file://host/C:/Users/me/My%20Folder`).
fn osc7_folder(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let path = &rest[rest.find('/')?..];

    // Undo %20 and the like.
    let bytes = path.as_bytes();
    let mut raw = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
        match (bytes[i], hex.and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(byte)) => {
                raw.push(byte);
                i += 3;
            }
            (byte, _) => {
                raw.push(byte);
                i += 1;
            }
        }
    }

    // "/C:/Users" is C:\Users on Windows.
    let text = String::from_utf8(raw).ok()?;
    let text = text.strip_prefix('/').filter(|t| t.as_bytes().get(1) == Some(&b':'));
    let text = text?.replace('/', "\\");
    Some(PathBuf::from(text))
}

/// Every running process as (id, parent id), from one snapshot.
fn process_pairs() -> Vec<(u32, u32)> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    let mut pairs = Vec::new();
    let Ok(snapshot) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return pairs;
    };

    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut more = unsafe { Process32FirstW(snapshot, &mut entry) }.is_ok();
    while more {
        pairs.push((entry.th32ProcessID, entry.th32ParentProcessID));
        more = unsafe { Process32NextW(snapshot, &mut entry) }.is_ok();
    }

    let _ = unsafe { CloseHandle(snapshot) };
    pairs
}

/// The process and everything it started, children and grandchildren and so on.
fn with_descendants(root: u32, pairs: &[(u32, u32)]) -> Vec<u32> {
    let mut found = vec![root];
    let mut next = 0;

    // Each new process is a parent to look for. A process can't be its own parent.
    while next < found.len() {
        let parent = found[next];
        next += 1;
        for &(pid, its_parent) in pairs {
            if its_parent == parent && pid != parent && !found.contains(&pid) {
                found.push(pid);
            }
        }
    }
    found
}

/// Every TCP port in the LISTEN state, with the process id that owns it.
fn listening_ports() -> Vec<(u32, u16)> {
    use windows::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID,
        TCP_TABLE_OWNER_PID_LISTENER,
    };
    use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6};

    let mut found = Vec::new();

    for family in [AF_INET.0 as u32, AF_INET6.0 as u32] {
        // The first call says how big the table is; it can grow before the second.
        let mut size = 0u32;
        let mut buf = Vec::new();
        for _ in 0..4 {
            buf.resize(size as usize, 0u8);
            let pointer = (!buf.is_empty()).then(|| buf.as_mut_ptr().cast());
            let error = unsafe {
                GetExtendedTcpTable(pointer, &mut size, false, family, TCP_TABLE_OWNER_PID_LISTENER, 0)
            };
            if error == 0 {
                break;
            }
            buf.clear();
        }
        if buf.len() < 4 {
            continue;
        }

        // A count, then that many rows. The port sits in the low 16 bits, bytes swapped.
        let count = u32::from_ne_bytes(buf[..4].try_into().unwrap_or_default()) as usize;
        let rows = &buf[4..];
        let port_of = |port: u32| u16::from_be(port as u16);

        for i in 0..count {
            if family == AF_INET.0 as u32 {
                let size = std::mem::size_of::<MIB_TCPROW_OWNER_PID>();
                let Some(bytes) = rows.get(i * size..(i + 1) * size) else { break };
                let row: MIB_TCPROW_OWNER_PID = unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast()) };
                found.push((row.dwOwningPid, port_of(row.dwLocalPort)));
            } else {
                let size = std::mem::size_of::<MIB_TCP6ROW_OWNER_PID>();
                let Some(bytes) = rows.get(i * size..(i + 1) * size) else { break };
                let row: MIB_TCP6ROW_OWNER_PID = unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast()) };
                found.push((row.dwOwningPid, port_of(row.dwLocalPort)));
            }
        }
    }
    found
}

/// The listening ports of a process and its children, lowest first, each once.
fn ports_of(root: u32, pairs: &[(u32, u32)], listening: &[(u32, u16)]) -> Vec<u16> {
    let family = with_descendants(root, pairs);
    let mut ports: Vec<u16> = listening
        .iter()
        .filter(|(pid, _)| family.contains(pid))
        .map(|&(_, port)| port)
        .collect();
    ports.sort_unstable();
    ports.dedup();
    ports
}

// 13. Tests

#[cfg(test)]
mod tests {
    use super::*;

    /// A small terminal, 20 letters by 3 rows, with these bytes written to it.
    fn small_screen(bytes: &[u8]) -> Vec<ScreenRow> {
        let size = TerminalOptions {
            cols: 20,
            rows: 3,
            max_scrollback: 0,
        };
        let mut terminal = Terminal::new(size).unwrap();
        terminal.vt_write(bytes);
        ScreenReader::new().read(&terminal)
    }

    #[test]
    fn paste_line_breaks() {
        assert_eq!(paste_bytes("one\r\ntwo", false), b"one\rtwo");
        assert_eq!(paste_bytes("one\ntwo", false), b"one\rtwo");
        assert_eq!(paste_bytes("one\r\ntwo", true), b"\x1b[200~one\ntwo\x1b[201~");
    }

    #[test]
    fn picked_letters_become_text() {
        // Row 1 holds a wide letter in columns 2 and 3, then "cd" and trailing spaces.
        let screen = small_screen("hello world\r\nab\u{4f60}cd   \r\nxyz".as_bytes());

        // One row.
        assert_eq!(selected_text(&screen, (0, 0), (4, 0)), "hello");

        // Several rows, and the same pick dragged backwards (up and left).
        let two_rows = "world\r\nab\u{4f60}";
        assert_eq!(selected_text(&screen, (6, 0), (3, 1)), two_rows);
        assert_eq!(selected_text(&screen, (3, 1), (6, 0)), two_rows);

        // A wide letter is copied once, whichever of its two columns is picked.
        assert_eq!(selected_text(&screen, (2, 1), (3, 1)), "\u{4f60}");
        assert_eq!(selected_text(&screen, (3, 1), (3, 1)), "\u{4f60}");

        // Trailing spaces go; whole middle rows come in full, even past the text's end.
        assert_eq!(selected_text(&screen, (0, 1), (19, 1)), "ab\u{4f60}cd");
        assert_eq!(selected_text(&screen, (8, 0), (1, 2)), "rld\r\nab\u{4f60}cd\r\nxy");
    }

    #[test]
    fn a_wrapped_line_copies_as_one_line() {
        // 30 letters in a 20 column terminal wrap onto a second row, but they are one line.
        let screen = small_screen("A".repeat(30).as_bytes());
        assert_eq!(selected_text(&screen, (0, 0), (9, 1)), "A".repeat(30));

        // A real line break still copies as one.
        let screen = small_screen(b"one\r\ntwo");
        assert_eq!(selected_text(&screen, (0, 0), (2, 1)), "one\r\ntwo");
    }

    #[test]
    fn picked_letters_are_highlighted() {
        let plain = Look::default();
        let picked = Look { bg: Some(SELECTED), ..plain };
        let pieces = [Piece { len: 10, look: plain }];

        let marked = highlight(&pieces, 2..5);
        let expected = [
            Piece { len: 2, look: plain },
            Piece { len: 3, look: picked },
            Piece { len: 5, look: plain },
        ];
        assert_eq!(marked, expected);

        // The run lengths still add up to the row's text.
        assert_eq!(highlight(&pieces, 0..10), [Piece { len: 10, look: picked }]);
    }

    #[test]
    fn colors_become_pieces() {
        // A red word, then plain text; the cursor goes to the next row, out of the way.
        let screen = small_screen(b"\x1b[38;2;255;0;0mred\x1b[0m plain\r\n");
        assert_eq!(screen.len(), 3);

        let first = &screen[0];
        assert_eq!(first.text.trim_end(), "red plain");
        let plain = Look::default();
        let red = Look { fg: Some(0xff0000), ..plain };
        let expected = [Piece { len: 3, look: red }, Piece { len: 17, look: plain }];
        assert_eq!(first.pieces, expected);

        // A row of plain text is one piece.
        assert_eq!(screen[2].pieces, [Piece { len: 20, look: plain }]);
    }

    #[test]
    fn inverse_cursor_and_wide_letters() {
        // Inverse swaps the normal colors.
        let screen = small_screen(b"\x1b[7mX\x1b[0m\r\n");
        let swapped = Look { fg: Some(BACKGROUND), bg: Some(TEXT), ..Look::default() };
        assert_eq!(screen[0].pieces[0], Piece { len: 1, look: swapped });

        // The cursor (start of row 2) swaps colors too, and leaves the letter readable.
        assert_eq!(screen[1].pieces[0], Piece { len: 1, look: swapped });

        // Wide letters take two cells each, but add no extra spaces to the text.
        let screen = small_screen("日本x".as_bytes());
        assert!(screen[0].text.starts_with("日本x"), "{:?}", screen[0].text);
    }

    #[test]
    fn keys_become_terminal_bytes() {
        let terminal = Terminal::new(TerminalOptions::default()).unwrap();
        let mut encoder = Encoder::new().unwrap();
        let press = |text: &str| Keystroke::parse(text).unwrap();

        let mut letter = press("a");
        letter.key_char = Some("a".into());

        assert_eq!(key_bytes(&mut encoder, &terminal, &letter), b"a");
        assert_eq!(key_bytes(&mut encoder, &terminal, &press("enter")), b"\r");
        assert_eq!(key_bytes(&mut encoder, &terminal, &press("space")), b" ");
        assert_eq!(
            key_bytes(&mut encoder, &terminal, &press("ctrl-c")),
            b"\x03"
        );
        assert_eq!(key_bytes(&mut encoder, &terminal, &press("up")), b"\x1b[A");
    }

    #[test]
    fn every_used_key_has_its_bytes() {
        let terminal = Terminal::new(TerminalOptions::default()).unwrap();
        let mut encoder = Encoder::new().unwrap();
        let mut bytes = |text: &str| {
            let keystroke = Keystroke::parse(text).unwrap();
            key_bytes(&mut encoder, &terminal, &keystroke)
        };

        // Function keys, as Windows Terminal sends them.
        assert_eq!(bytes("f1"), b"\x1bOP");
        assert_eq!(bytes("f5"), b"\x1b[15~");
        assert_eq!(bytes("f12"), b"\x1b[24~");

        // Ctrl with punctuation.
        assert_eq!(bytes("ctrl-["), b"\x1b");
        assert_eq!(bytes("ctrl-]"), b"\x1d");
        assert_eq!(bytes("ctrl-\\"), b"\x1c");
        assert_eq!(bytes("ctrl-/"), b"\x1f");
        assert_eq!(bytes("ctrl-shift-2"), b"\0");

        // Keys Claude Code leans on.
        assert_eq!(bytes("shift-tab"), b"\x1b[Z");
        assert_eq!(bytes("alt-enter"), b"\x1b\r");
        assert_eq!(bytes("ctrl-j"), b"\n");
        assert_eq!(bytes("alt-v"), b"\x1bv");
        assert_eq!(bytes("ctrl-up"), b"\x1b[1;5A");
    }

    #[test]
    fn folder_list_reads_and_adds() {
        let settings = std::env::temp_dir().join(format!("aiconsole-test-{}", std::process::id()));
        let file = settings.join("folders.txt");
        let _ = std::fs::remove_dir_all(&settings);

        // No file yet means no folders yet.
        assert!(read_folders(&file).is_empty());

        // Adding makes the file; a folder already there isn't added twice.
        add_folder(&file, Path::new(r"C:\one")).unwrap();
        add_folder(&file, Path::new(r"C:\two")).unwrap();
        add_folder(&file, Path::new(r"C:\one")).unwrap();
        // Windows ignores case and a trailing slash, so those are the same folder too.
        add_folder(&file, Path::new(r"c:\ONE\")).unwrap();
        add_folder(&file, Path::new(r"C:\Zoë")).unwrap();
        add_folder(&file, Path::new(r"c:\ZOË")).unwrap();
        let both = [r"C:\one", r"C:\two", r"C:\Zoë"].map(PathBuf::from).to_vec();
        assert_eq!(read_folders(&file), both);

        // Spaces and blank lines from a hand-written file are skipped.
        std::fs::write(&file, "  C:\\one  \n\n").unwrap();
        assert_eq!(read_folders(&file), vec![PathBuf::from(r"C:\one")]);

        let _ = std::fs::remove_dir_all(&settings);
    }

    #[test]
    fn missing_folder_is_refused() {
        let gone = std::env::temp_dir().join("aiconsole-no-such-folder");
        assert!(start_hidden_terminal(&["pwsh".into()], &gone, &[]).is_err());
    }

    #[test]
    fn chat_command_uses_the_model_and_hooks() {
        let app = "C:/Apps/aiconsole.exe";

        let fable = chat_command(None, CLAUDE, "Fable", app);
        assert_eq!(fable[..4], ["claude", "--model", "fable", "--settings"]);
        assert!(fable[4].ends_with(r"AIConsole\claude-hooks.json"), "{}", fable[4]);

        let astra = chat_command(None, CODEX, "gpt-6-astra", app);
        let notify = "notify=['C:/Apps/aiconsole.exe','notify']";
        assert_eq!(astra, ["codex", "-m", "gpt-6-astra", "-c", notify]);

        let test = chat_command(Some("pwsh -NoLogo".into()), CODEX, "gpt-6-astra", app);
        assert_eq!(test, ["pwsh", "-NoLogo"]);
    }

    fn notice(title: &str, body: &str) -> Notice {
        Notice { title: title.into(), body: body.into() }
    }

    #[test]
    fn every_notice_form_is_read() {
        let mut scan = OscScan::new();
        assert_eq!(scan.scan(b"\x1b]777;notify;Build;All green\x07"), [notice("Build", "All green")]);
        assert_eq!(scan.scan(b"\x1b]777;notify;Only title\x07"), [notice("Only title", "")]);
        assert_eq!(scan.scan(b"\x1b]777;notify;T;a;b\x1b\\"), [notice("T", "a;b")]);
        assert_eq!(scan.scan(b"\x1b]9;Hello there\x07"), [notice("", "Hello there")]);
        assert_eq!(scan.scan(b"\x1b]99;;Plain\x1b\\"), [notice("Plain", "")]);

        // Kitty chunks: title first (more coming), then the body finishes it.
        let chunks = b"\x1b]99;i=1:d=0:p=title;Done\x1b\\\x1b]99;i=1:p=body;It works\x1b\\";
        assert_eq!(scan.scan(chunks), [notice("Done", "It works")]);

        // Two notices in one read, with text between them.
        let two = b"hi\x1b]9;one\x07mid\x1b]9;two\x07";
        assert_eq!(scan.scan(two), [notice("", "one"), notice("", "two")]);
    }

    #[test]
    fn a_split_notice_is_joined() {
        let whole: &[u8] = b"abc\x1b]777;notify;Hi;There\x1b\\def";
        for cut in 0..whole.len() {
            let mut scan = OscScan::new();
            let mut found = scan.scan(&whole[..cut]);
            found.extend(scan.scan(&whole[cut..]));
            assert_eq!(found, [notice("Hi", "There")], "cut at {cut}");
        }
    }

    #[test]
    fn progress_and_garbage_are_ignored() {
        let mut scan = OscScan::new();
        assert!(scan.scan(b"\x1b]9;4;1;50\x07").is_empty());
        assert!(scan.scan(b"\x1b]9;4\x07").is_empty());
        assert!(scan.scan(b"\x1b]9;\x07").is_empty());
        assert!(scan.scan(b"\x1b]0;a window title\x07").is_empty());
        assert!(scan.scan(b"\x1b]777;other;x;y\x07").is_empty());
        assert!(scan.scan(b"\x1b]99;p=close;\x07").is_empty());
        assert!(scan.scan(b"\x1b[31mred\x1b[0m plain text \x07").is_empty());
        assert!(scan.scan(&[0xff, 0x1b, 0x1b, b']', 0xfe]).is_empty());

        // After garbage, a real one still works.
        assert_eq!(scan.scan(b"\x1b]9;ok\x07"), [notice("", "ok")]);
    }

    #[test]
    fn unread_follows_cmuxs_rule() {
        // Only the focused chat in a front window is being looked at.
        assert!(!is_unread(true, true));
        assert!(is_unread(true, false));
        assert!(is_unread(false, true));
        assert!(is_unread(false, false));
    }

    fn note(chat: u64) -> Note {
        Note {
            chat,
            chat_name: "c".into(),
            title: "t".into(),
            body: "b".into(),
            at: Instant::now(),
        }
    }

    #[test]
    fn jump_goes_to_the_newest_unread_chat() {
        let notes = [note(1), note(2), note(3)];
        assert_eq!(latest_unread(&notes, |_| true), Some(3));
        assert_eq!(latest_unread(&notes, |chat| chat != 3), Some(2));
        assert_eq!(latest_unread(&notes, |_| false), None);
    }

    #[test]
    fn notes_are_capped_and_aged() {
        let mut notes = Vec::new();
        for chat in 0..(NOTES_KEPT as u64 + 5) {
            keep_note(&mut notes, note(chat));
        }
        assert_eq!(notes.len(), NOTES_KEPT);
        assert_eq!(notes[0].chat, 5);

        assert_eq!(ago(0), "now");
        assert_eq!(ago(5), "5s ago");
        assert_eq!(ago(125), "2m ago");
        assert_eq!(ago(7300), "2h ago");
    }

    #[test]
    fn hook_news_is_read() {
        // Claude's Stop news, cut down from what it sent a test hook on 2026-12-10.
        let stop = r#"{"session_id":"79c2","hook_event_name":"Stop",
            "stop_hook_active":false,"last_assistant_message":"hello there"}"#;
        assert_eq!(read_hook(stop), Some((Status::Done, Some("hello there".into()))));

        let prompt = r#"{"hook_event_name":"UserPromptSubmit","prompt":"hi"}"#;
        assert_eq!(read_hook(prompt), Some((Status::Working, None)));

        // Asking permission needs him, the moment Claude asks (a real hook, trimmed).
        let ask = r#"{"hook_event_name":"PermissionRequest","tool_name":"Write"}"#;
        let asked = Some("Wants to use Write".into());
        assert_eq!(read_hook(ask), Some((Status::NeedsYou, asked)));

        // The same ask again as a notice 6 seconds later, and a minute of quiet: no news.
        let late = r#"{"hook_event_name":"Notification","notification_type":"permission_prompt",
            "message":"Claude needs your permission"}"#;
        assert_eq!(read_hook(late), None);
        let quiet = r#"{"hook_event_name":"Notification","notification_type":"idle_prompt"}"#;
        assert_eq!(read_hook(quiet), None);

        // Other notices, like a tool asking him something, need him.
        let question = r#"{"hook_event_name":"Notification",
            "notification_type":"elicitation_dialog","message":"Pick a branch"}"#;
        let picked = Some("Pick a branch".into());
        assert_eq!(read_hook(question), Some((Status::NeedsYou, picked)));

        // Codex's notify, shaped like its docs show it.
        let codex = r#"{"type":"agent-turn-complete","last-assistant-message":"All set"}"#;
        assert_eq!(read_hook(codex), Some((Status::Done, Some("All set".into()))));

        assert_eq!(read_hook("not json"), None);
        assert_eq!(read_hook(r#"{"hook_event_name":"SessionStart"}"#), None);
    }

    #[test]
    fn hooks_reach_the_app() {
        let (port, news, _calls) = listen_for_hooks().unwrap();

        // What `aiconsole notify` sends: the chat's id, then the news.
        let mut hook = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(hook, "7\n{{\"hook_event_name\":\"Stop\"}}").unwrap();
        drop(hook);

        let heard = news.recv_blocking().unwrap();
        assert_eq!(heard, (7, "{\"hook_event_name\":\"Stop\"}".to_string()));
    }

    #[test]
    fn short_drops_control_characters() {
        // Windows refuses a toast whose text holds one (an escape from colored output).
        assert_eq!(short("\x1b[31mred\x07 and\u{0}done"), "[31mred anddone");
    }

    #[test]
    fn claude_hook_settings_run_notify() {
        let name = format!("aiconsole-hooks-{}.json", std::process::id());
        let file = std::env::temp_dir().join(name);
        write_claude_hooks(&file, "C:/Apps/aiconsole.exe").unwrap();

        let text = std::fs::read_to_string(&file).unwrap();
        let settings: serde_json::Value = serde_json::from_str(&text).unwrap();
        for event in ["UserPromptSubmit", "PermissionRequest", "Notification", "Stop"] {
            let hook = &settings["hooks"][event][0]["hooks"][0];
            assert_eq!(hook["command"], "\"C:/Apps/aiconsole.exe\" notify", "{event}");
            assert_eq!(hook["async"], true, "{event}");
        }

        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn scrolling_shows_older_lines() {
        let size = TerminalOptions { cols: 20, rows: 3, ..TerminalOptions::default() };
        let mut terminal = Terminal::new(size).unwrap();
        let mut reader = ScreenReader::new();
        for n in 1..=10 {
            terminal.vt_write(format!("{n}\r\n").as_bytes());
        }

        // The newest lines are 9, 10 and the empty prompt row.
        assert_eq!(reader.read(&terminal)[0].text.trim_end(), "9");

        // Two rows up shows 7 at the top.
        terminal.scroll_viewport(ScrollViewport::Delta(-2));
        assert_eq!(reader.read(&terminal)[0].text.trim_end(), "7");
    }

    #[test]
    fn a_no_answer_is_spotted() {
        let mut terminal = Terminal::new(TerminalOptions::default()).unwrap();
        let mut reader = ScreenReader::new();

        // The permission question, as Claude drew it on 2026-12-10.
        let question = [
            "Do you want to create a.txt?",
            "\u{276f} 1. Yes",
            "  2. Yes, and switch to accept edits for this session (shift+tab)",
            "  3. No",
            "  4. Notes about it (a made-up answer that only starts like No)",
        ];
        terminal.vt_write(question.join("\r\n").as_bytes());
        let screen = reader.read(&terminal);

        assert!(answers_no(&screen, "3"));
        assert!(!answers_no(&screen, "1"));
        assert!(!answers_no(&screen, "4"));

        // Enter takes the marked answer: Yes first, then No after the arrow moves there.
        assert!(!answers_no(&screen, "enter"));
        let moved = "\x1b[2J\x1b[H  1. Yes\r\n\u{276f} 3. No";
        terminal.vt_write(moved.as_bytes());
        assert!(answers_no(&reader.read(&terminal), "enter"));
    }

    #[test]
    fn keys_change_the_status() {
        // Escape stops a turn; any other key answers a question.
        assert_eq!(Status::Working.after_key("escape", false), Status::Ready);
        assert_eq!(Status::NeedsYou.after_key("escape", false), Status::Ready);
        assert_eq!(Status::NeedsYou.after_key("enter", false), Status::Working);
        assert_eq!(Status::NeedsYou.after_key("1", false), Status::Working);

        // Moving through the answers, or typing a note, doesn't answer yet.
        assert_eq!(Status::NeedsYou.after_key("down", false), Status::NeedsYou);
        assert_eq!(Status::NeedsYou.after_key("a", false), Status::NeedsYou);

        // Claude's Enter waits for its hook; Codex's Enter starts work.
        assert_eq!(Status::Done.after_key("enter", false), Status::Done);
        assert_eq!(Status::Done.after_key("enter", true), Status::Working);
        assert_eq!(Status::Ready.after_key("a", true), Status::Ready);

        // A program that ended stays ended, even when Enter goes to its box.
        assert_eq!(Status::Ended.after_key("enter", true), Status::Ended);
    }

    #[test]
    fn ctrl_c_stops_a_turn() {
        // Ctrl+C stops Claude like Escape does, and Claude sends no hook for it either
        // (seen 2026-12-17: the row said Working with Claude stopped).
        let dir = std::env::temp_dir();
        let (hidden, _output) = start_hidden_terminal(&["cmd".into()], &dir, &[]).unwrap();
        let mut chat = LiveChat::new(0, "test".into(), "Haiku", Some(CLAUDE), hidden);
        chat.status = Status::Working;

        chat.send_key(&Keystroke::parse("ctrl-c").unwrap());
        assert_eq!(chat.status, Status::Ready);
    }

    #[test]
    fn dragging_over_blank_cells_picks_nothing() {
        // A pick of only blank cells would copy nothing and keep Ctrl+C from the program.
        let dir = std::env::temp_dir();
        let (hidden, _output) = start_hidden_terminal(&["cmd".into()], &dir, &[]).unwrap();
        let mut chat = LiveChat::new(0, "test".into(), "Haiku", Some(CLAUDE), hidden);
        chat.screen = small_screen("hello\r\n\r\nworld".as_bytes());

        // From column 2 to column 6 of the empty middle row (cells 10 px wide).
        chat.pressed = Some((2, 1));
        chat.drag_to(Point { x: px(65.), y: px(20.) }, 10.);
        assert!(chat.picked().is_none());

        // A drag over letters still picks them.
        chat.pressed = Some((0, 0));
        chat.drag_to(Point { x: px(45.), y: px(5.) }, 10.);
        assert_eq!(chat.picked().map(|pick| pick.text.as_str()), Some("hello"));
    }

    #[test]
    fn messages_are_shortened() {
        assert_eq!(short("**Done.** Fixed `main.rs`\n\nand  more"), "Done. Fixed main.rs and more");

        let long = "word ".repeat(100);
        let cut = short(&long);
        assert_eq!(cut.chars().count(), 200);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn toast_text_is_escaped() {
        let xml = toast_xml("AIConsole needs you", "use <b> & go");
        assert!(xml.contains("<text>AIConsole needs you</text>"), "{xml}");
        assert!(xml.contains("<text>use &lt;b&gt; &amp; go</text>"), "{xml}");
    }

    #[test]
    fn status_answers_are_read() {
        // Claude's answers, shaped like `claude auth status` printed them on 2026-12-07.
        let signed_in = "{\n  \"loggedIn\": true,\n  \"authMethod\": \"claude.ai\"\n}";
        let signed_out = "{\n  \"loggedIn\": false,\n  \"authMethod\": \"none\"\n}";
        assert_eq!(read_status(CLAUDE, true, signed_in), Connection::Connected);
        assert_eq!(read_status(CLAUDE, true, signed_out), Connection::NotSignedIn);

        // Codex printed "Not logged in" and failed on 2026-12-07.
        assert_eq!(read_status(CODEX, false, "Not logged in"), Connection::NotSignedIn);
        assert_eq!(read_status(CODEX, true, "Logged in"), Connection::Connected);
    }

    #[test]
    fn npm_style_program_starts() {
        // npm puts a shell script called just "name" next to name.cmd, like it does for
        // codex. Windows can't start the script; the .cmd must be the one picked.
        let dir = std::env::temp_dir().join(format!("aiconsole-npm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("aiconsole-fake");
        std::fs::write(&script, "#!/bin/sh\necho hi\n").unwrap();
        std::fs::write(dir.join("aiconsole-fake.cmd"), "@echo off\r\necho hi\r\n").unwrap();

        let picked = find_in(dir.as_os_str(), "aiconsole-fake").unwrap();
        assert_eq!(picked, dir.join("aiconsole-fake.cmd"));

        // The script is what portable-pty would take by the bare name; the .cmd must run.
        let started = start_hidden_terminal(&[script.display().to_string()], &dir, &[]);
        assert!(started.is_ok(), "{:?}", started.err());
    }

    #[test]
    fn programs_are_found_on_path() {
        let path = fresh_path().unwrap();
        assert!(find_in(&path, "powershell").is_some());
        assert!(find_in(&path, "aiconsole-no-such-tool").is_none());
    }

    #[test]
    fn start_up_question_is_spotted() {
        let mut terminal = Terminal::new(TerminalOptions::default()).unwrap();
        let mut reader = ScreenReader::new();

        // Claude's welcome screen is no question.
        terminal.vt_write(b"Claude Code\r\nHaiku 5.5\r\n");
        assert!(!asks_a_question(&reader.read(&terminal)));

        // The trust question, as Claude drew it on 2026-12-07.
        terminal.vt_write("> No, exit\r\n  Yes, I trust this folder\r\n\r\n".as_bytes());
        terminal.vt_write("Enter to confirm \u{b7} Esc to cancel".as_bytes());
        assert!(asks_a_question(&reader.read(&terminal)));

        // Claude 2.1.345 writes the same line in lowercase (2026-12-17).
        terminal.vt_write(b"\x1b[2J\x1b[H");
        terminal.vt_write("enter to confirm \u{b7} esc to cancel".as_bytes());
        assert!(asks_a_question(&reader.read(&terminal)));
    }

    #[test]
    fn grid_grows_to_eight() {
        assert_eq!(grid_shape(1), (1, 1));
        assert_eq!(grid_shape(2), (2, 1));
        assert_eq!(grid_shape(3), (2, 2));
        assert_eq!(grid_shape(4), (2, 2));
        assert_eq!(grid_shape(5), (3, 2));
        assert_eq!(grid_shape(6), (3, 2));
        assert_eq!(grid_shape(7), (4, 2));
        assert_eq!(grid_shape(8), (4, 2));
    }

    #[test]
    fn boxes_fit_the_space() {
        // 4 chats in 1000 x 600 with 10 px letters, worked out by hand:
        // width (1000 - 3 gaps of 8) / 2 = 488; inside 488 - 16 - 2 = 470, so 47 columns.
        // height (600 - 24) / 2 = 288; inside 288 - 16 - 2 - 28 = 242, so 13 rows of 18 px.
        let fit = fit_boxes(1000., 600., 4, 10.);

        assert_eq!((fit.box_w, fit.box_h), (488., 288.));
        assert_eq!((fit.cols, fit.rows), (47, 13));
    }

    /// Everything a program prints within a few seconds, until it ends.
    pub(crate) fn printed(hidden: &mut Hidden, output: &Receiver<Ring>) -> String {
        let mut text = Vec::new();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while std::time::Instant::now() < end {
            match output.try_recv() {
                Ok(Ring::Output(bytes)) => {
                    // ConPTY asks where the cursor is and waits; a terminal always answers.
                    if bytes.windows(4).any(|part| part == b"\x1b[6n") {
                        let _ = hidden.writer.write_all(b"\x1b[1;1R");
                    }
                    text.extend(bytes);
                }
                Ok(Ring::Ended) => break,
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(20)),
            }
        }
        String::from_utf8_lossy(&text).into_owned()
    }

    #[test]
    fn spaced_words_reach_an_npm_shim() {
        let root = std::env::temp_dir().join(format!("aiconsole-shim-{}", std::process::id()));
        let dir = root.join("some where é");
        std::fs::create_dir_all(&dir).unwrap();
        let shim = "@echo off\r\necho [%~1][%~2][%~3][%~4][%~5]\r\n";
        std::fs::write(dir.join("aic-shim.cmd"), shim).unwrap();

        let app = "C:/Program Files/My App/aiconsole.exe";
        let mut words = vec![dir.join("aic-shim.cmd").display().to_string()];
        words.extend(chat_command(None, CODEX, "gpt-6-astra", app).into_iter().skip(1));
        // Started from another folder, so cmd finds the shim through PATH.
        let (mut hidden, output) = start_hidden_terminal(&words, &root, &[]).unwrap();

        let text = printed(&mut hidden, &output);
        assert!(text.contains("[-m][gpt-6-astra][-c]"), "{text}");
        let notify = "[notify=['C:/Program Files/My App/aiconsole.exe','notify']]";
        assert!(text.contains(notify), "{text}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn git_status_gives_branch_and_dirty() {
        let clean = "# branch.oid abc\n# branch.head main\n# branch.upstream origin/main\n";
        assert_eq!(parse_git_status(clean), Some(("main".into(), false)));

        let dirty = "# branch.oid abc\n# branch.head dev\n1 .M N... 100644 100644 100644 a b src/x.rs\n";
        assert_eq!(parse_git_status(dirty), Some(("dev".into(), true)));

        let untracked = "# branch.oid abc\n# branch.head main\n? new.txt\n";
        assert_eq!(parse_git_status(untracked), Some(("main".into(), true)));

        let detached = "# branch.oid 0123456789abcdef\n# branch.head (detached)\n";
        assert_eq!(parse_git_status(detached), Some(("0123456".into(), false)));

        assert_eq!(parse_git_status(""), None);
    }

    #[test]
    fn git_state_of_a_real_folder_and_a_plain_one() {
        let plain = std::env::temp_dir().join(format!("aic-plain-{}", std::process::id()));
        std::fs::create_dir_all(&plain).unwrap();
        assert_eq!(git_state(&plain), None);
        std::fs::remove_dir_all(&plain).unwrap();

        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        assert!(git_state(here).is_some());
    }

    #[test]
    fn osc7_gives_a_windows_folder() {
        assert_eq!(
            osc7_folder("file://PC/C:/Users/me/My%20Folder"),
            Some(PathBuf::from("C:\\Users\\me\\My Folder"))
        );
        assert_eq!(osc7_folder("file:///D:/x"), Some(PathBuf::from("D:\\x")));
        assert_eq!(osc7_folder("https://example.com/C:/x"), None);
        assert_eq!(osc7_folder("file://host/home/me"), None);
    }

    #[test]
    fn descendants_follow_children_of_children() {
        let pairs = [(2, 1), (3, 2), (4, 3), (5, 9), (6, 6)];
        let mut family = with_descendants(1, &pairs);
        family.sort_unstable();
        assert_eq!(family, vec![1, 2, 3, 4]);
        assert_eq!(with_descendants(6, &pairs), vec![6]);
    }

    #[test]
    fn a_listener_in_this_process_is_found() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let found = ports_of(std::process::id(), &process_pairs(), &listening_ports());
        assert!(found.contains(&port), "{port} not in {found:?}");
    }
}
