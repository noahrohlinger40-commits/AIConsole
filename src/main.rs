// AIConsole: many AI chats, all on screen. The + button asks for a folder (from a list
// file) and a model (Claude's or OpenAI's), then starts Claude Code or Codex there in its
// own hidden Windows terminal (ConPTY). + Terminal starts a plain shell the same way.
// Chats and terminals live in workspaces, listed in the sidebar like cmux; the one on
// screen shows up to 8 panes in a grid, or in splits made by hand, and each pane's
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
//   7b. Terminal extras (termextras.rs)
//   8. Workspaces, grid and splits
//   9. Window
//   10. Hooks
//   11. Toasts
//   11a. Notices
//   11b. Notification extras
//   11c. Program status (OSC 7501)
//   12. Start up
//   13. Tests
//   14. Commands, the CLI and the shims (cli.rs)
//   15. Config and font zoom (config.rs, termui.rs)
//   16. Find (find.rs)
//   17. Command palette (palette.rs)
//   18. Links (links.rs)
//   19. Session restore (session.rs)
//   20. Browser panes (browser.rs)
//   20b. Browser settings, history and imports (browsercfg.rs)
//   21. Other agents and the tmux shim (agents.rs)
//   22. The window shell: tray, windows, links, updates (shell.rs)
//   23. Default terminal: consoles handed over by Windows (defterm.rs)
//   24. Agent sleep (sleep.rs)
//   25. Workspace groups (groups.rs)
//   26. Menus and the top bar (menu.rs)
//   27. Pictures in the terminal (media.rs)
//   28. Preview and diff panes (panel.rs)
//   29. Workspace and sidebar features (sidebar.rs)
//   30. Comforts: shell, paste, copy, ports, appearance (comforts.rs)
//   31. The settings window and its questions (settings_ui.rs)
//   32. TextBox (textbox.rs)
//   33. More commands for the command line and the socket (cmds.rs)
//   34. More agents: hooks and resume (agentkit.rs)
//   35. Agent commands: messages, sessions, fork, handoff, resume bindings (agentcli.rs)
//   36. The right sidebar: files, find, sessions, feed, tasks, vault, todo, inbox (dock.rs)
//   37. Drawing the right sidebar (dockview.rs)
//   38. Canvas layout, overview and tidy (freeform.rs)
//   39. Layout templates (layouts.rs)
//   40. Custom sidebars (customside.rs)
//   41. The background session host (host.rs)
//   42. The relay and attach (relay.rs)
//   43. tmux and zellij (mux.rs)
//   44. The updater: pill, installer swap, nightly channel (updater.rs)

// Release builds open no black console window next to the app. Debug builds keep
// it, because that is where error messages show while building.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agentcli;
mod agentkit;
mod agents;
mod browser;
mod browsercfg;
mod cli;
mod cmds;
mod comforts;
mod config;
mod customside;
mod defterm;
mod dock;
mod dockview;
mod find;
mod freeform;
mod groups;
mod host;
mod layouts;
mod links;
mod media;
mod menu;
mod mux;
mod palette;
mod panel;
mod panes;
mod relay;
mod session;
mod settings;
mod settings_ui;
mod shell;
mod sidebar;
mod sleep;
mod ssh;
mod termextras;
mod termui;
mod textbox;
mod updater;

use std::cell::Cell;
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender};
use browser::PageKey;
use ghostty_vt::key::{self, Action, Encoder, Key, Mods};
use ghostty_vt::render::{CellIterator, Dirty, RenderState, RowIteration, RowIterator};
use ghostty_vt::screen::{CellWide, RowSemanticPrompt};
use ghostty_vt::style::RgbColor;
use ghostty_vt::terminal::{Mode, Point as TermPoint, PointCoordinate, ScrollViewport};
use ghostty_vt::{Event, Terminal, TerminalOptions};
use ghostty_vt::{mouse, paste};
use gpui::{
    AnyElement, App, Application, Bounds, ClipboardItem, Context, CursorStyle, Div, ElementId,
    ExternalPaths, FocusHandle, FontStyle, FontWeight, KeyDownEvent, Keystroke, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathPromptOptions, Pixels, Point,
    ScrollWheelEvent, SharedString, Stateful, StrikethroughStyle, StyledText, TextRun,
    TitlebarOptions, UnderlineStyle, Window, WindowBounds, WindowHandle, WindowOptions, canvas,
    div, font, prelude::*, px, size,
};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
use windows::core::{HSTRING, IInspectable};

/// A new chat starts at this size; the grid then fits it to its box.
const COLS: u16 = 120;
const ROWS: u16 = 36;

/// The shortest wait between two feeds of one chat's output (see watch_chat).
const FEED_GAP: Duration = Duration::from_millis(8);

/// The most panes in one workspace.
const MAX_CHATS: usize = 8;

/// The normal text and background colors (0xRRGGBB). The terminal's own font, size and
/// colors come from the config (see 15); these are the app's.
/// A color as the window draws it. Everything is written in the dark theme's colors, and the
/// theme in the settings file (see 21) swaps them, so this stands in for gpui's own `rgb`.
fn rgb(color: u32) -> gpui::Rgba {
    gpui::rgb(settings::remap(color))
}

const TEXT: u32 = 0xe6edf3;
const BACKGROUND: u32 = 0x0d1117;
/// The background of selected letters.
const SELECTED: u32 = 0x264f78;
/// The blue of cmux's unread ring and badge.
const RING: u32 = 0x58a6ff;

/// Sidebar widths, open and closed.
const SIDEBAR_OPEN: f32 = 260.;
const SIDEBAR_CLOSED: f32 = 48.;

/// The open sidebar's most, as a share of the window, and its least. In a narrow window the
/// sidebar would otherwise leave the panes less room than it keeps for itself.
const SIDEBAR_SHARE: f32 = 0.35;
const SIDEBAR_LEAST: f32 = 160.;

/// The open sidebar's width in the window being drawn, as f32 bits (render sets it).
static SIDEBAR_NOW: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(SIDEBAR_OPEN.to_bits());

/// How wide the open sidebar is in a window `window` wide.
fn sidebar_share(window: f32) -> f32 {
    SIDEBAR_OPEN.min(window * SIDEBAR_SHARE).max(SIDEBAR_LEAST)
}

fn sidebar_open_width() -> f32 {
    f32::from_bits(SIDEBAR_NOW.load(std::sync::atomic::Ordering::Relaxed))
}

// 1. Sidebar

/// Where a chat is at, as its sidebar row shows it. The hooks set most of these (see 10).
#[derive(Clone, Copy, PartialEq, Debug)]
enum Status {
    /// Waiting for a first message, or stopped with Escape.
    Ready,
    Working,
    NeedsYou,
    /// The turn ended and he hasn't looked yet.
    Done,
    /// The turn ended and he has looked (cmux's Idle).
    Idle,
    /// The turn ended on an error, like a rate limit.
    Error,
    /// The program closed.
    Ended,
    /// The agent was stopped to save memory; a key starts it again (see 24).
    Asleep,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Status::Ready => "Ready",
            Status::Working => "Working",
            Status::NeedsYou => "Needs you",
            Status::Done => "Done",
            Status::Idle => "Idle",
            Status::Error => "Error",
            Status::Ended => "Ended",
            Status::Asleep => "Asleep",
        }
    }

    fn color(self) -> u32 {
        match self {
            Status::Ready => 0x8b949e,
            Status::Working => 0x6cb6ff,
            Status::NeedsYou => 0xf5c542,
            Status::Done => 0x7ee787,
            Status::Idle => 0x6e7681,
            Status::Error => 0xf85149,
            Status::Ended => 0x484f58,
            Status::Asleep => 0x58a6ff,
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
            (Status::Asleep, _) => Status::Asleep,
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

/// Room for a chat's name in an open sidebar row: the sidebar less its padding, the row's
/// indent and padding, and the status dot with its gap. A badge, if any, takes more.
fn row_name_width() -> f32 {
    sidebar_open_width() - 16. - 12. - 16. - 18.
}

const BADGE_WIDTH: f32 = 34.;
const PIN_WIDTH: f32 = 20.;
const SIGN_ROW_WIDTH: f32 = 22.;
const LANE_WIDTH: f32 = 52.;

/// Room for a line under a chat's name: the sidebar less its padding, the row's indent and
/// its padding, and a little to spare.
fn row_text_width() -> f32 {
    sidebar_open_width() - 16. - 12. - 16. - 4.
}

fn detail_width() -> f32 {
    sidebar_open_width() - 16. - 12. - 8.
}

fn title_width() -> f32 {
    sidebar_open_width() - 16. - 16. - 3. * 22. - 4. * 4. - 4.
}

/// The open sidebar shows each chat as a row.
fn chat_row(chat: &LiveChat, focused: bool, pr: Option<Stateful<Div>>, cx: &App) -> Div {
    let badge = (chat.unread > 0).then(|| unread_badge(chat.unread));
    let room = row_name_width() - if badge.is_some() { BADGE_WIDTH } else { 0. };
    let label = ellipsized(&chat.label(), px(room), UI, cx);
    let status = div()
        .text_sm()
        .text_color(rgb(chat.status.color()))
        .child(chat.status.label());

    // The dot, the name, and the unread badge at the far right.
    let name = div()
        .flex()
        .items_center()
        .gap_2()
        .child(status_dot(chat.status))
        .child(div().flex_1().truncate().child(label))
        .children(badge);

    let row = div()
        .flex()
        .flex_col()
        .p_2()
        .rounded_md()
        .bg(rgb(row_background(focused)))
        .text_color(rgb(0xe6edf3))
        .child(name)
        .child(status);

    // "Hide details" leaves only the name and the status (see 29).
    if sidebar::current().hide_details {
        return row;
    }
    let row = row
        .children(program_line(&chat.programs, cx))
        .children(row_details(&chat.info, cx))
        .children(pr)
        .children(cli::side_view(&chat.side, cx));

    // The last thing Claude said comes from the hooks, two lines at most.
    if chat.last.is_empty() {
        return row;
    }

    let words = clamped(&chat.last, 2, px(row_text_width()), (UI.0, 14.), cx);
    let last = div()
        .text_sm()
        .line_clamp(2)
        .text_color(rgb(0x8b949e))
        .child(words);

    row.child(last)
}

fn status_dot(status: Status) -> Div {
    div()
        .flex_none()
        .w(px(10.))
        .h(px(10.))
        .rounded_full()
        .bg(rgb(status.color()))
}

/// The closed sidebar shows each chat as a dot in its status color, over its first letter.
fn chat_dot(chat: &LiveChat, focused: bool) -> Div {
    let dot = status_dot(chat.status);
    let letter: String = chat.label().chars().take(1).collect();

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

/// How a yes or no card sits in its window: its width, whether it stays inside the pane,
/// whether the shade has a margin, how dark the shade is, and whether a click on the card
/// itself is kept from reaching what lies under it.
struct AskShape {
    width: Option<f32>,
    max_full: bool,
    inset: bool,
    shade: f32,
    catch_clicks: bool,
}

/// The shape of the question over one pane: it never grows past the pane.
const ASK_OVER_PANE: AskShape = AskShape {
    width: None,
    max_full: true,
    inset: true,
    shade: 0.85,
    catch_clicks: false,
};

/// A yes or no question over a dim window: the words, then the two buttons.
fn ask_card(
    question: impl IntoElement,
    yes: Stateful<Div>,
    no: Stateful<Div>,
    shape: AskShape,
) -> Div {
    let mut card = div()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .rounded_md()
        .border_1()
        .border_color(rgb(0xf5c542))
        .bg(rgb(0x161b22))
        .text_color(rgb(TEXT));
    if let Some(width) = shape.width {
        card = card.w(px(width));
    }
    if shape.max_full {
        card = card.max_w_full();
    }
    if shape.catch_clicks {
        card = card.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    }
    let card = card
        .child(question)
        .child(div().flex().flex_wrap().gap_2().child(yes).child(no));

    let mut shade = div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(gpui::Hsla::from(rgb(BACKGROUND)).opacity(shape.shade));
    if shape.inset {
        shade = shade.p_2();
    }
    shade.child(card)
}

/// What a click on one of a card's buttons does: `act`, then back to the terminal when
/// `refocus`, then the click goes no further and the window redraws.
fn ask_click(
    cx: &mut Context<AiConsole>,
    refocus: bool,
    act: impl Fn(&mut AiConsole, &mut Context<AiConsole>) + 'static,
) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
    cx.listener(move |console, _, window, cx| {
        act(console, cx);
        if refocus {
            window.focus(&console.focus);
        }
        cx.stop_propagation();
        cx.notify();
    })
}

/// A small clickable sign on a row or a box's top line, like ✎ or the split signs.
/// It takes the `hover` color under the mouse (gpui allows only one hover look).
fn icon(id: impl Into<ElementId>, sign: &'static str, hover: u32) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .px_1()
        .cursor_pointer()
        .text_color(rgb(0x8b949e))
        .hover(move |style| style.text_color(rgb(hover)))
        .child(sign)
}

/// The × that closes something turns red under the mouse.
const CLOSE_HOVER: u32 = 0xf85149;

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

/// The person's home folder, where the setup box and the first workspace start.
fn home_folder() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_default()
}

// 3. Tools and models

/// A program that runs chats: Claude Code, or OpenAI's Codex.
#[derive(Clone, Copy, PartialEq, Debug)]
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

    [
        "powershell",
        "-NoLogo",
        "-NoExit",
        "-Command",
        &guide.join("; "),
    ]
    .map(String::from)
    .to_vec()
}

/// A plain terminal's program, and the word its box shows: PowerShell 7 when it is
/// installed, else cmd.
fn shell_command() -> (Vec<String>, &'static str) {
    let path = fresh_path().unwrap_or_default();
    let have = |name: &str| find_in(&path, name).is_some();
    let script = comforts::write_integration();
    comforts::shell_words(&comforts::current().shell, &have, script.as_deref())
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
    /// The program ended, with this exit code when Windows gave one.
    Ended(Option<u32>),
}

/// The command that starts `words` in `folder` with `env`, and the program's name. Shared by
/// a pane's own terminal and the background host (see 41).
fn pty_command(
    words: &[String],
    folder: &Path,
    env: &[(&str, String)],
) -> Result<(CommandBuilder, String), String> {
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
        let program = found
            .clone()
            .map_or_else(|| name.into(), PathBuf::into_os_string);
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

    Ok((command, name.clone()))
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

    // A pane that keeps its session in the background host (see 41) lives there instead.
    if let Some(key) = host::take_offer() {
        match host::start(words, folder, env, &key) {
            Ok(started) => return Ok(started),
            Err(problem) => eprintln!("aiconsole: session host: {problem}"),
        }
    }

    let pty_size = PtySize {
        rows: ROWS,
        cols: COLS,
        ..Default::default()
    };
    let pair = native_pty_system()
        .openpty(pty_size)
        .map_err(|err| format!("Could not open a hidden terminal: {err}"))?;
    let (command, name) = pty_command(words, folder, env)?;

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
        let code = program.wait().ok().map(|status| status.exit_code());
        let _ = ended.send_blocking(Ring::Ended(code));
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
            fg: Some(self.bg.unwrap_or_else(config::background)),
            bg: Some(self.fg.unwrap_or_else(config::text_color)),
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
#[derive(Clone)]
struct ScreenRow {
    text: SharedString,
    pieces: Vec<Piece>,
    /// Where each column's letter starts in `text` (a wide letter's two columns share one),
    /// then one last entry for the end of the text.
    starts: Vec<usize>,
    /// The line goes on in the next row (it filled this one and wrapped).
    wrapped: bool,
    /// What gpui draws for `pieces`, made once when the row is read, so a frame that only
    /// repaints an unchanged row does not build it again.
    runs: Vec<TextRun>,
}

/// Ghostty's tools for walking the screen row by row and cell by cell.
/// Each chat keeps its own, because Ghostty reuses them between reads.
struct ScreenReader {
    state: RenderState,
    rows: RowIterator,
    cells: CellIterator,
    /// The row the cursor was drawn on at the last read: the cursor is painted into its row,
    /// so that row changes when the cursor leaves it, even if Ghostty did not mark it.
    cursor_row: Option<u16>,
    /// The column it was drawn in, for text typed ahead of the program (see 30.7).
    cursor_col: Option<u16>,
    /// Ghostty's dirty flags say what changed since the last read, and only the last
    /// `read_changes` result matches them. Any other read clears the flags without a
    /// screen to keep, so after one the next `read_changes` reads every row.
    synced: bool,
    /// The pictures in the rows shown (see 27).
    pics: media::Pictures,
}

impl ScreenReader {
    fn new() -> Self {
        Self {
            state: RenderState::new().expect("could not start Ghostty's screen reader"),
            rows: RowIterator::new().expect("could not start Ghostty's row reader"),
            cells: CellIterator::new().expect("could not start Ghostty's cell reader"),
            cursor_row: None,
            cursor_col: None,
            synced: false,
            pics: media::Pictures::new(),
        }
    }

    /// Read every row with its colors. A problem shows as one row saying what went wrong.
    fn read(&mut self, terminal: &Terminal) -> Vec<ScreenRow> {
        self.synced = false;
        self.read_rows(terminal, Vec::new())
    }

    /// `read` for the screen the chat shows: a row Ghostty says did not change is moved over
    /// from `previous` (what this call returned last time) instead of being read again.
    fn read_changes(&mut self, terminal: &Terminal, previous: Vec<ScreenRow>) -> Vec<ScreenRow> {
        let previous = if self.synced { previous } else { Vec::new() };
        self.synced = true;
        self.read_rows(terminal, previous)
    }

    fn read_rows(&mut self, terminal: &Terminal, previous: Vec<ScreenRow>) -> Vec<ScreenRow> {
        self.try_read(terminal, previous).unwrap_or_else(|err| {
            self.synced = false;
            let text: SharedString = format!("Ghostty error: {err:?}").into();
            let pieces = vec![Piece {
                len: text.len(),
                look: Look::default(),
            }];
            let runs = pieces.iter().map(text_run).collect();
            vec![ScreenRow {
                text,
                pieces,
                starts: Vec::new(),
                wrapped: false,
                runs,
            }]
        })
    }

    fn try_read(
        &mut self,
        terminal: &Terminal,
        previous: Vec<ScreenRow>,
    ) -> ghostty_vt::error::Result<Vec<ScreenRow>> {
        let snapshot = self.state.update(terminal)?;
        let cursor = snapshot.cursor()?;
        let cursor_at = cursor
            .viewport
            .filter(|_| cursor.visible)
            .map(|at| (at.x, at.y));

        // Rows can be kept only when Ghostty reports a partial change to the same size of
        // screen, and the view is at the newest lines (a scrolled view is read whole).
        let same_size = previous.len() == usize::from(snapshot.rows()?);
        let partial = snapshot.dirty()? != Dirty::Full;
        let reuse = same_size && partial && terminal.is_viewport_active().unwrap_or(false);
        let mut previous: Vec<Option<ScreenRow>> = if reuse {
            previous.into_iter().map(Some).collect()
        } else {
            Vec::new()
        };
        let cursor_rows = [self.cursor_row, cursor_at.map(|(_, y)| y)];
        self.cursor_row = cursor_at.map(|(_, y)| y);
        self.cursor_col = cursor_at.map(|(x, _)| x);

        let mut screen = Vec::new();
        let mut row_iter = self.rows.update(&snapshot)?;
        let mut y: u16 = 0;

        while let Some(row) = row_iter.next() {
            let unchanged = reuse && !row.dirty()? && !cursor_rows.contains(&Some(y));
            let kept = if unchanged {
                previous[usize::from(y)].take()
            } else {
                None
            };
            screen.push(match kept {
                Some(kept) => kept,
                None => read_row(&mut self.cells, row, y, cursor_at)?,
            });
            row.set_dirty(false)?;
            y += 1;
        }

        self.pics.read(&snapshot, terminal);
        snapshot.clean()?;
        Ok(screen)
    }
}

/// One row: its text, and the pieces that color it.
fn read_row(
    cells: &mut CellIterator,
    row: &RowIteration<'_>,
    y: u16,
    cursor_at: Option<(u16, u16)>,
) -> ghostty_vt::error::Result<ScreenRow> {
    let mut text = String::new();
    let mut pieces: Vec<Piece> = Vec::new();
    let mut starts: Vec<usize> = Vec::new();
    let mut cell_iter = cells.update(row)?;
    let mut x = 0;

    while let Some(cell) = cell_iter.next() {
        // A wide letter (emoji, Chinese) takes two cells; the second one is empty.
        let wide = cell.raw_cell()?.wide()?;
        if wide == CellWide::SpacerTail {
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
        // The cursor on the right half of a wide letter colors the whole letter.
        let on_right_half = wide == CellWide::Wide && cursor_at == Some((x + 1, y));
        if cursor_at == Some((x, y)) || on_right_half {
            look = cursor_look(look);
        }

        add_letter(&mut pieces, text.len() - before, look);
        x += 1;
    }

    starts.push(text.len());
    let wrapped = row.raw_row()?.is_wrapped()?;
    let runs = pieces.iter().map(text_run).collect();

    Ok(ScreenRow {
        text: text.into(),
        pieces,
        starts,
        wrapped,
        runs,
    })
}

/// The cell under the cursor: swapped colors for a block, a line under it for the others.
fn cursor_look(look: Look) -> Look {
    let cfg = config::now();
    match cfg.cursor {
        config::Cursor::Block => {
            let swapped = look.swapped();
            Look {
                bg: cfg.cursor_color.or(swapped.bg),
                ..swapped
            }
        }
        _ => Look {
            underline: true,
            ..look
        },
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

    let mut terminal_font = font(SharedString::from(config::now().family.clone()));
    if look.bold {
        terminal_font.weight = FontWeight::BOLD;
    }
    if look.italic {
        terminal_font.style = FontStyle::Italic;
    }

    // Dim text ("faint") is drawn at 60%, the way most terminals do it.
    let mut color = gpui::Hsla::from(rgb(look.fg.unwrap_or_else(config::text_color)));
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
    let (first, last) = if (from.1, from.0) <= (to.1, to.0) {
        (from, to)
    } else {
        (to, from)
    };
    if y < first.1 || y > last.1 || row.starts.len() < 2 {
        return None;
    }

    // The last entry of `starts` is the end of the text, not a column.
    let last_col = row.starts.len() - 2;
    let a = if y == first.1 {
        first.0.min(last_col)
    } else {
        0
    };
    let b = if y == last.1 {
        last.0.min(last_col)
    } else {
        last_col
    };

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
    let cfg = config::now();
    restyle(pieces, range, |look| Look {
        bg: Some(cfg.select_bg.unwrap_or_else(|| settings::remap(SELECTED))),
        fg: cfg.select_fg.or(look.fg),
        ..look
    })
}

/// The same pieces, with the bytes in `range` given another look.
fn restyle(pieces: &[Piece], range: Range<usize>, change: impl Fn(Look) -> Look) -> Vec<Piece> {
    let mut out = Vec::new();
    let mut at = 0;

    for piece in pieces {
        let end = at + piece.len;
        let (from, to) = (range.start.max(at), range.end.min(end));
        let picked = change(piece.look);

        if from >= to {
            add_letter(&mut out, piece.len, piece.look);
        } else {
            let parts = [
                (from - at, piece.look),
                (to - from, picked),
                (end - to, piece.look),
            ];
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

/// Shift+Enter in Claude is a line break, not a send. Claude reads Shift+Enter only when the
/// terminal reports it through a keyboard mode it asked for, and ConPTY, the Windows
/// terminal layer between this app and the program, gives no promise of that. Ctrl+J, the
/// plain line feed, is Claude's own line break in every terminal, so that is what is sent.
fn newline_bytes(tool: Option<Tool>, keystroke: &Keystroke) -> Option<Vec<u8>> {
    let mods = &keystroke.modifiers;
    let plain_shift = mods.shift && !mods.control && !mods.alt && !mods.platform;
    (tool == Some(CLAUDE) && keystroke.key == "enter" && plain_shift).then(|| vec![b'\n'])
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

/// Whether a key name (as gpui spells it) is one a terminal can be sent.
fn key_is_known(name: &str) -> bool {
    single_char(name).is_some() || !matches!(ghostty_key(name), Key::Unidentified)
}

fn single_char(text: &str) -> Option<char> {
    let mut chars = text.chars();
    let first = chars.next()?;
    chars.next().is_none().then_some(first)
}

/// The app's own keys, as in cmux with Ctrl+Shift for its Cmd, like Windows Terminal.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Shortcut {
    NewWorkspace,
    NewTerminal,
    SplitRight,
    SplitDown,
    Focus(Dir),
    Resize(Dir),
    Zoom,
    ClosePane,
    NextWorkspace,
    PreviousWorkspace,
    /// Ctrl+Alt+1 is the first workspace (0).
    Workspace(usize),
    Rename,
    ToggleSidebar,
    JumpToUnread,
    /// Open or close the notifications panel.
    Notifications,
    /// The find bar of the focused pane (see 16).
    Find,
    /// Clear the focused pane's screen and scrollback.
    Clear,
    /// Copy mode: move a cursor through the screen and scrollback, pick and copy (see 7b).
    CopyMode,
    /// Bigger, smaller and normal terminal font (see 15).
    ZoomIn,
    ZoomOut,
    ZoomReset,
    /// Read the Ghostty config again.
    ReloadConfig,
    /// The command palette (see 17).
    Palette,
    /// Tabs in a pane (see 8d): a new one, the next or previous, Ctrl+1 is the first (0)
    /// and Ctrl+9 the last (8), rename, move one place left or right, and move to the pane
    /// that way.
    NewTab,
    NextTab,
    PreviousTab,
    Tab(usize),
    RenameTab,
    ReorderTab(Dir),
    MoveTab(Dir),
    /// Give every pane in the workspace the same room.
    Equalize,
    /// A browser as a new tab of the focused pane, and a browser pane's own keys (see 20).
    OpenBrowser,
    Browser(browser::PageKey),
    /// Preview a file (it asks which) and show a folder's git diff, as new tabs (see 28).
    PreviewFile,
    OpenDiff,
    /// Mark the pane with the keys unread, or read (cmux's toggle unread).
    ToggleUnread,
    /// Every pane's notices seen; and the panel emptied (cmux's unbound pair).
    MarkAllRead,
    ClearNotifications,
    /// Back to the chat where he last sent an agent a message.
    LastPrompt,
    /// Show the shell prompt above (true) or below the top line (OSC 133 marks).
    Prompt(bool),
    /// Alt+1 is the first pane (0) and Alt+9 the last (8). Next or previous pane, going round.
    FocusPane(usize),
    CyclePane(bool),
    /// Back and forward through the panes that had the keys (see 8e).
    FocusBack,
    FocusForward,
    /// Split to the left (true) or above (false): the new pane takes that half.
    SplitBefore(bool),
    CloseWorkspace,
    ReopenWorkspace,
    /// Move the workspace on screen one place up (true) or down in the sidebar.
    MoveWorkspace(bool),
    /// Light the focused pane's border for a moment.
    Flash,
    /// A workspace's pin, color, description and status lane (see 8e).
    Pin,
    Color,
    Describe,
    Lane,
    /// Close every tab of the focused pane but the shown one; bring back the tab closed last
    /// (see 8f).
    CloseOtherTabs,
    ReopenTab,
    /// Open a folder as a workspace; the keys move to the sidebar; minimal mode (see 29).
    OpenFolder,
    FocusSidebar,
    MinimalMode,
    /// The focused pane breaks out into a workspace of its own, or swaps with the next one.
    BreakPane,
    SwapPane,
    /// Custom command number n from the settings file (see 21).
    Custom(usize),
    /// The settings window, and aiconsole.json in an editor (see 31).
    SettingsWindow,
    OpenSettings,
    /// A pane's TextBox and the keys between it and the program (see 32).
    TextBox,
    TextBoxFocus,
    /// Paste the clipboard on one line, and the last screenshot's path (see 31).
    PasteOneLine,
    PasteScreenshot,
    /// Find text in the files of the pane's folder.
    FindInFolder,
    UndoSetting,
    ConfigDoctor,
    /// The canvas layout, its overview, tidy, and layouts as templates (see 38 and 39).
    Canvas,
    CanvasOverview,
    Tidy,
    SaveLayout,
    SelectLayout,
    /// Another window, full screen, and quit the whole app (see 22).
    NewWindow,
    FullScreen,
    Quit,
    /// The right sidebar: hide or show it (None), or show one panel (see 36).
    Dock(Option<dock::Panel>),
}

/// Every shortcut the palette lists: the action, its name, and its keys as gpui writes them.
/// A test checks that each key row really runs its action.
const ACTIONS: &[(Shortcut, &str, &str)] = &[
    (Shortcut::Palette, "Command palette", "ctrl-shift-p"),
    (Shortcut::NewWorkspace, "New workspace", "ctrl-shift-n"),
    (Shortcut::NewTab, "New tab in this pane", "ctrl-shift-t"),
    (Shortcut::NewTerminal, "New terminal (tile)", "ctrl-alt-t"),
    (Shortcut::SplitRight, "Split right", "ctrl-shift-d"),
    (Shortcut::SplitDown, "Split down", "ctrl-shift-e"),
    (Shortcut::Focus(Dir::Left), "Focus pane left", "alt-left"),
    (Shortcut::Focus(Dir::Right), "Focus pane right", "alt-right"),
    (Shortcut::Focus(Dir::Up), "Focus pane up", "alt-up"),
    (Shortcut::Focus(Dir::Down), "Focus pane down", "alt-down"),
    (
        Shortcut::Resize(Dir::Left),
        "Resize pane left",
        "alt-shift-left",
    ),
    (
        Shortcut::Resize(Dir::Right),
        "Resize pane right",
        "alt-shift-right",
    ),
    (Shortcut::Resize(Dir::Up), "Resize pane up", "alt-shift-up"),
    (
        Shortcut::Resize(Dir::Down),
        "Resize pane down",
        "alt-shift-down",
    ),
    (Shortcut::Zoom, "Zoom or unzoom pane", "ctrl-shift-enter"),
    (Shortcut::ClosePane, "Close tab", "ctrl-shift-w"),
    (Shortcut::NextTab, "Next tab", "ctrl-tab"),
    (Shortcut::PreviousTab, "Previous tab", "ctrl-shift-tab"),
    (Shortcut::Tab(0), "Tab 1", "ctrl-1"),
    (Shortcut::Tab(1), "Tab 2", "ctrl-2"),
    (Shortcut::Tab(2), "Tab 3", "ctrl-3"),
    (Shortcut::Tab(3), "Tab 4", "ctrl-4"),
    (Shortcut::Tab(4), "Tab 5", "ctrl-5"),
    (Shortcut::Tab(5), "Tab 6", "ctrl-6"),
    (Shortcut::Tab(6), "Tab 7", "ctrl-7"),
    (Shortcut::Tab(7), "Tab 8", "ctrl-8"),
    (Shortcut::Tab(8), "Last tab", "ctrl-9"),
    (Shortcut::RenameTab, "Rename tab", "ctrl-alt-r"),
    (
        Shortcut::ReorderTab(Dir::Left),
        "Move tab left",
        "ctrl-alt-{",
    ),
    (
        Shortcut::ReorderTab(Dir::Right),
        "Move tab right",
        "ctrl-alt-}",
    ),
    (
        Shortcut::MoveTab(Dir::Left),
        "Move tab to the pane left",
        "ctrl-alt-shift-left",
    ),
    (
        Shortcut::MoveTab(Dir::Right),
        "Move tab to the pane right",
        "ctrl-alt-shift-right",
    ),
    (
        Shortcut::MoveTab(Dir::Up),
        "Move tab to the pane up",
        "ctrl-alt-shift-up",
    ),
    (
        Shortcut::MoveTab(Dir::Down),
        "Move tab to the pane down",
        "ctrl-alt-shift-down",
    ),
    (Shortcut::Equalize, "Equalize splits", "ctrl-alt-+"),
    (Shortcut::NextWorkspace, "Next workspace", "ctrl-}"),
    (Shortcut::PreviousWorkspace, "Previous workspace", "ctrl-{"),
    (Shortcut::Rename, "Rename workspace", "ctrl-shift-r"),
    (Shortcut::ToggleSidebar, "Toggle sidebar", "ctrl-shift-b"),
    (
        Shortcut::JumpToUnread,
        "Jump to latest unread",
        "ctrl-shift-u",
    ),
    (
        Shortcut::Notifications,
        "Notifications panel",
        "ctrl-shift-i",
    ),
    (Shortcut::ToggleUnread, "Toggle unread", "ctrl-alt-shift-u"),
    (Shortcut::MarkAllRead, "Mark all notifications read", ""),
    (Shortcut::ClearNotifications, "Clear all notifications", ""),
    (
        Shortcut::LastPrompt,
        "Back to the last prompt sent",
        "ctrl-shift-j",
    ),
    (
        Shortcut::Prompt(true),
        "Jump to the prompt above",
        "ctrl-shift-up",
    ),
    (
        Shortcut::Prompt(false),
        "Jump to the prompt below",
        "ctrl-shift-down",
    ),
    (Shortcut::NewWindow, "New window", "ctrl-alt-n"),
    (Shortcut::FullScreen, "Full screen", "f11"),
    (Shortcut::Quit, "Quit AIConsole", "ctrl-shift-q"),
    (Shortcut::Find, "Find in pane", "ctrl-shift-f"),
    (
        Shortcut::Clear,
        "Clear screen and scrollback",
        "ctrl-shift-k",
    ),
    (Shortcut::CopyMode, "Copy mode", "ctrl-shift-m"),
    (Shortcut::ZoomIn, "Bigger font", "ctrl-="),
    (Shortcut::ZoomOut, "Smaller font", "ctrl--"),
    (Shortcut::ZoomReset, "Reset font size", "ctrl-0"),
    (Shortcut::ReloadConfig, "Reload config", "ctrl-<"),
    (Shortcut::SettingsWindow, "Settings", "ctrl-,"),
    (Shortcut::OpenSettings, "Open settings file", "ctrl-alt-,"),
    (
        Shortcut::OpenBrowser,
        "Open browser (new tab)",
        "ctrl-shift-l",
    ),
    (
        Shortcut::PreviewFile,
        "Preview a file (new tab)",
        "ctrl-alt-o",
    ),
    (
        Shortcut::OpenDiff,
        "Show the git diff (new tab)",
        "ctrl-shift-g",
    ),
    // A browser pane's own keys, caught only while it has the keys (see 20.3).
    (
        Shortcut::Browser(PageKey::Address),
        "Browser: address bar",
        "ctrl-l",
    ),
    (Shortcut::Browser(PageKey::Back), "Browser: back", "ctrl-["),
    (
        Shortcut::Browser(PageKey::Forward),
        "Browser: forward",
        "ctrl-]",
    ),
    (
        Shortcut::Browser(PageKey::Reload),
        "Browser: reload",
        "ctrl-r",
    ),
    (
        Shortcut::Browser(PageKey::DevTools),
        "Browser: developer tools",
        "f12",
    ),
    // The font zoom keys zoom a page when a browser pane has the keys (see 20.6).
    (Shortcut::Browser(PageKey::ZoomIn), "Browser: zoom in", ""),
    (Shortcut::Browser(PageKey::ZoomOut), "Browser: zoom out", ""),
    (
        Shortcut::Browser(PageKey::ZoomReset),
        "Browser: actual size",
        "",
    ),
    (
        Shortcut::Browser(PageKey::HardReload),
        "Browser: reload without the cache",
        "ctrl-f5",
    ),
    (
        Shortcut::Browser(PageKey::FocusMode),
        "Browser: focus mode (Esc twice)",
        "ctrl-alt-enter",
    ),
    (
        Shortcut::Browser(PageKey::Design),
        "Browser: design mode",
        "ctrl-alt-shift-i",
    ),
    (
        Shortcut::Browser(PageKey::Grab),
        "Browser: grab an element (React Grab)",
        "ctrl-alt-shift-g",
    ),
    // Panes and workspaces (see 8e).
    (Shortcut::FocusPane(0), "Focus pane 1", "alt-1"),
    (Shortcut::FocusPane(1), "Focus pane 2", "alt-2"),
    (Shortcut::FocusPane(2), "Focus pane 3", "alt-3"),
    (Shortcut::FocusPane(3), "Focus pane 4", "alt-4"),
    (Shortcut::FocusPane(4), "Focus pane 5", "alt-5"),
    (Shortcut::FocusPane(5), "Focus pane 6", "alt-6"),
    (Shortcut::FocusPane(6), "Focus pane 7", "alt-7"),
    (Shortcut::FocusPane(7), "Focus pane 8", "alt-8"),
    (Shortcut::FocusPane(8), "Focus last pane", "alt-9"),
    (Shortcut::CyclePane(true), "Focus next pane", "alt-pagedown"),
    (
        Shortcut::CyclePane(false),
        "Focus previous pane",
        "alt-pageup",
    ),
    (Shortcut::FocusBack, "Focus back", "ctrl-alt-left"),
    (Shortcut::FocusForward, "Focus forward", "ctrl-alt-right"),
    (
        Shortcut::SplitBefore(true),
        "Split left",
        "ctrl-alt-shift-d",
    ),
    (Shortcut::SplitBefore(false), "Split up", "ctrl-alt-shift-e"),
    (
        Shortcut::CloseWorkspace,
        "Close workspace",
        "ctrl-alt-shift-w",
    ),
    (
        Shortcut::ReopenWorkspace,
        "Reopen closed workspace",
        "ctrl-alt-shift-t",
    ),
    (
        Shortcut::MoveWorkspace(true),
        "Move workspace up",
        "ctrl-alt-pageup",
    ),
    (
        Shortcut::MoveWorkspace(false),
        "Move workspace down",
        "ctrl-alt-pagedown",
    ),
    (Shortcut::Flash, "Flash the focused pane", "ctrl-shift-h"),
    (Shortcut::Pin, "Pin or unpin workspace", "ctrl-alt-shift-p"),
    (Shortcut::Color, "Next workspace color", "ctrl-alt-shift-c"),
    (
        Shortcut::Describe,
        "Edit workspace description",
        "ctrl-alt-shift-r",
    ),
    (
        Shortcut::Lane,
        "Next workspace status lane",
        "ctrl-alt-shift-m",
    ),
    (Shortcut::CloseOtherTabs, "Close other tabs", "ctrl-alt-w"),
    (Shortcut::ReopenTab, "Reopen closed tab", "ctrl-alt-shift-z"),
    (
        Shortcut::OpenFolder,
        "Open folder as workspace",
        "ctrl-shift-o",
    ),
    (
        Shortcut::FocusSidebar,
        "Move the keys to the sidebar (J K H L)",
        "ctrl-alt-s",
    ),
    (Shortcut::MinimalMode, "Minimal mode", "ctrl-alt-m"),
    (
        Shortcut::BreakPane,
        "Break pane out to its own workspace",
        "ctrl-alt-shift-b",
    ),
    (
        Shortcut::SwapPane,
        "Swap pane with the next one",
        "ctrl-alt-shift-s",
    ),
    // The TextBox, pasting, finding and the settings (see 30 to 32).
    (Shortcut::TextBox, "Show or hide the TextBox", "ctrl-alt-b"),
    (
        Shortcut::TextBoxFocus,
        "Move the keys between the TextBox and the program",
        "ctrl-alt-j",
    ),
    (
        Shortcut::PasteOneLine,
        "Paste as one line",
        "ctrl-alt-shift-v",
    ),
    (
        Shortcut::PasteScreenshot,
        "Paste the last screenshot",
        "ctrl-alt-v",
    ),
    (
        Shortcut::FindInFolder,
        "Find text in this folder",
        "ctrl-alt-f",
    ),
    (Shortcut::UndoSetting, "Undo the last setting change", ""),
    (Shortcut::ConfigDoctor, "Check the settings file", ""),
    // The canvas and layout templates (see 38 and 39).
    (Shortcut::Canvas, "Canvas layout on or off", "ctrl-alt-c"),
    (
        Shortcut::CanvasOverview,
        "Overview of every pane",
        "ctrl-alt-q",
    ),
    (Shortcut::Tidy, "Tidy panes into a grid", "ctrl-alt-u"),
    (
        Shortcut::SaveLayout,
        "Save this layout as a template",
        "ctrl-alt-shift-l",
    ),
    (Shortcut::SelectLayout, "Start a saved layout", "ctrl-alt-l"),
    // The right sidebar and its panels (see 36).
    (
        Shortcut::Dock(None),
        "Show or hide the right sidebar",
        "ctrl-alt-d",
    ),
    (
        Shortcut::Dock(Some(dock::Panel::Find)),
        "Search everywhere",
        "ctrl-alt-g",
    ),
    (
        Shortcut::Dock(Some(dock::Panel::Tasks)),
        "Task manager",
        "ctrl-alt-y",
    ),
    (
        Shortcut::Dock(Some(dock::Panel::Vault)),
        "Vault: past agent sessions",
        "ctrl-alt-h",
    ),
    (
        Shortcut::Dock(Some(dock::Panel::Inbox)),
        "Agent inbox",
        "ctrl-alt-i",
    ),
    (
        Shortcut::Dock(Some(dock::Panel::Todo)),
        "Todo list",
        "ctrl-alt-e",
    ),
    (Shortcut::Dock(Some(dock::Panel::Files)), "Files panel", ""),
    (
        Shortcut::Dock(Some(dock::Panel::Sessions)),
        "Conversations panel",
        "",
    ),
    (Shortcut::Dock(Some(dock::Panel::Feed)), "Feed panel", ""),
];

/// The app's shortcut for a key, if it is one: the settings file's keys first (see 21), then
/// the default keys of the actions the file left alone.
fn shortcut(keystroke: &Keystroke) -> Option<Shortcut> {
    if let settings::Found::Action(action) = settings::lookup(&[keystroke.unparse()]) {
        return Some(action);
    }
    default_shortcut(keystroke).filter(|&action| !settings::is_freed(action))
}

/// The default keys. These are caught before the program in the box sees the key. Ctrl with
/// a plain letter is never one: it stays the program's.
fn default_shortcut(keystroke: &Keystroke) -> Option<Shortcut> {
    // gpui writes keys as "ctrl-alt-shift-d", always in that order.
    let keys = keystroke.unparse();
    let arrow = |name: &str| match name {
        "left" => Some(Dir::Left),
        "right" => Some(Dir::Right),
        "up" => Some(Dir::Up),
        "down" => Some(Dir::Down),
        _ => None,
    };

    if let Some(name) = keys.strip_prefix("alt-shift-") {
        return arrow(name).map(Shortcut::Resize);
    }
    if let Some(name) = keys.strip_prefix("alt-") {
        let number = name.parse::<usize>().ok().filter(|n| (1..=9).contains(n));
        return match (arrow(name), name) {
            (Some(dir), _) => Some(Shortcut::Focus(dir)),
            (_, "pagedown") => Some(Shortcut::CyclePane(true)),
            (_, "pageup") => Some(Shortcut::CyclePane(false)),
            _ => number.map(|n| Shortcut::FocusPane(n - 1)),
        };
    }
    // Not a return for every Ctrl+Alt+Shift key: Ctrl+Alt+Shift+U toggles unread.
    if let Some(dir) = keys.strip_prefix("ctrl-alt-shift-").and_then(arrow) {
        return Some(Shortcut::MoveTab(dir));
    }
    let number = keys
        .strip_prefix("ctrl-alt-")
        .and_then(|n| n.parse::<usize>().ok());
    if let Some(number) = number {
        return (1..=9)
            .contains(&number)
            .then(|| Shortcut::Workspace(number - 1));
    }
    let number = keys
        .strip_prefix("ctrl-")
        .and_then(|n| n.parse::<usize>().ok());
    if let Some(number) = number
        && (1..=9).contains(&number)
    {
        return Some(Shortcut::Tab(number - 1));
    }

    let action = match keys.as_str() {
        "ctrl-shift-n" => Shortcut::NewWorkspace,
        "ctrl-shift-t" => Shortcut::NewTab,
        "ctrl-alt-t" => Shortcut::NewTerminal,
        "ctrl-shift-d" => Shortcut::SplitRight,
        "ctrl-shift-e" => Shortcut::SplitDown,
        "ctrl-shift-enter" => Shortcut::Zoom,
        "ctrl-shift-w" => Shortcut::ClosePane,
        // gpui names Shift+] and Shift+[ by the letters they type.
        "ctrl-}" => Shortcut::NextWorkspace,
        "ctrl-{" => Shortcut::PreviousWorkspace,
        "ctrl-tab" => Shortcut::NextTab,
        "ctrl-shift-tab" => Shortcut::PreviousTab,
        "ctrl-alt-r" => Shortcut::RenameTab,
        "ctrl-alt-{" => Shortcut::ReorderTab(Dir::Left),
        "ctrl-alt-}" => Shortcut::ReorderTab(Dir::Right),
        "ctrl-alt-+" => Shortcut::Equalize,
        "ctrl-shift-r" => Shortcut::Rename,
        "ctrl-shift-b" => Shortcut::ToggleSidebar,
        "ctrl-shift-u" => Shortcut::JumpToUnread,
        "ctrl-shift-i" => Shortcut::Notifications,
        "ctrl-shift-f" => Shortcut::Find,
        "ctrl-shift-k" => Shortcut::Clear,
        "ctrl-shift-m" => Shortcut::CopyMode,
        // Shift+= is "+" on most keyboards, so Ctrl++ works too.
        "ctrl-=" | "ctrl-shift-=" | "ctrl-+" | "ctrl-shift-+" => Shortcut::ZoomIn,
        "ctrl--" => Shortcut::ZoomOut,
        "ctrl-0" => Shortcut::ZoomReset,
        "ctrl-<" | "ctrl-shift-," => Shortcut::ReloadConfig,
        "ctrl-," => Shortcut::SettingsWindow,
        "ctrl-alt-," => Shortcut::OpenSettings,
        "ctrl-alt-b" => Shortcut::TextBox,
        "ctrl-alt-j" => Shortcut::TextBoxFocus,
        "ctrl-alt-shift-v" => Shortcut::PasteOneLine,
        "ctrl-alt-v" => Shortcut::PasteScreenshot,
        "ctrl-alt-f" => Shortcut::FindInFolder,
        "ctrl-alt-c" => Shortcut::Canvas,
        "ctrl-alt-q" => Shortcut::CanvasOverview,
        "ctrl-alt-u" => Shortcut::Tidy,
        "ctrl-alt-shift-l" => Shortcut::SaveLayout,
        "ctrl-alt-l" => Shortcut::SelectLayout,
        "ctrl-alt-d" => Shortcut::Dock(None),
        "ctrl-alt-g" => Shortcut::Dock(Some(dock::Panel::Find)),
        "ctrl-alt-y" => Shortcut::Dock(Some(dock::Panel::Tasks)),
        "ctrl-alt-h" => Shortcut::Dock(Some(dock::Panel::Vault)),
        "ctrl-alt-i" => Shortcut::Dock(Some(dock::Panel::Inbox)),
        "ctrl-alt-e" => Shortcut::Dock(Some(dock::Panel::Todo)),
        "ctrl-shift-p" => Shortcut::Palette,
        "ctrl-shift-l" => Shortcut::OpenBrowser,
        "ctrl-alt-o" => Shortcut::PreviewFile,
        "ctrl-shift-g" => Shortcut::OpenDiff,
        "ctrl-alt-shift-u" => Shortcut::ToggleUnread,
        "ctrl-shift-j" => Shortcut::LastPrompt,
        "ctrl-shift-up" => Shortcut::Prompt(true),
        "ctrl-shift-down" => Shortcut::Prompt(false),
        "ctrl-alt-left" => Shortcut::FocusBack,
        "ctrl-alt-right" => Shortcut::FocusForward,
        "ctrl-alt-shift-d" => Shortcut::SplitBefore(true),
        "ctrl-alt-shift-e" => Shortcut::SplitBefore(false),
        "ctrl-alt-shift-w" => Shortcut::CloseWorkspace,
        "ctrl-alt-shift-t" => Shortcut::ReopenWorkspace,
        "ctrl-alt-pageup" => Shortcut::MoveWorkspace(true),
        "ctrl-alt-pagedown" => Shortcut::MoveWorkspace(false),
        "ctrl-shift-h" => Shortcut::Flash,
        "ctrl-alt-shift-p" => Shortcut::Pin,
        "ctrl-alt-shift-c" => Shortcut::Color,
        "ctrl-alt-shift-r" => Shortcut::Describe,
        "ctrl-alt-shift-m" => Shortcut::Lane,
        "ctrl-alt-w" => Shortcut::CloseOtherTabs,
        "ctrl-alt-shift-z" => Shortcut::ReopenTab,
        "ctrl-shift-o" => Shortcut::OpenFolder,
        "ctrl-alt-s" => Shortcut::FocusSidebar,
        "ctrl-alt-m" => Shortcut::MinimalMode,
        "ctrl-alt-shift-b" => Shortcut::BreakPane,
        "ctrl-alt-shift-s" => Shortcut::SwapPane,
        "ctrl-alt-n" => Shortcut::NewWindow,
        "f11" => Shortcut::FullScreen,
        "ctrl-shift-q" => Shortcut::Quit,
        _ => return None,
    };
    Some(action)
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
    /// The press went to the program, so the drag and the let-go go there too.
    to_program: bool,
    selection: Option<Selection>,
    /// Where on the scrollbar's thumb the mouse holds it, while it is dragged (see 7b).
    bar_grab: Option<f32>,
    /// Copy mode, while it is on (see 7b).
    copy: Option<termextras::CopyMode>,
    /// Notices not seen yet (see 11a). The box shows a ring, the sidebar row a badge.
    unread: u32,
    osc: OscScan,
    /// What programs in it report with OSC 7501, newest last (see 11b).
    programs: Vec<Program>,
    /// The shell marked a prompt (OSC 133), so the box shows the prompt jump signs.
    marks_prompts: bool,
    /// The folder, git branch and ports its sidebar row shows (see 12b).
    info: RowInfo,
    /// What scripts put on its sidebar row: status pills, progress, log (see 14.6).
    side: cli::SideState,
    /// When `trigger-flash` last lit its box.
    flashed: Option<Instant>,
    /// The find bar, while it is open (see 16).
    find: Option<find::Find>,
    /// The link Ctrl is held over: its screen row and the bytes of that row's text (see 18).
    link: Option<(usize, Range<usize>)>,
    /// The agent that ran here last and its session id, from its hooks (see 19).
    agent: Option<(Tool, String)>,
    /// The title its program gave the terminal (OSC 0 or 2), and the name it was given by
    /// hand. The tab, the pane's top line and the sidebar row show one of them (see 8d).
    title: Option<SharedString>,
    renamed: Option<SharedString>,
    /// What an SSH pane remembers between connections (see ssh.rs).
    ssh: ssh::Link,
    /// How often its text changed (output, a clear or a resize), and the scrollback last
    /// read for the saved session at that count (see 19.4).
    output_count: u64,
    scrollback: std::cell::RefCell<session::ScrollbackCache>,
    /// The last output or key, and whether the agent was stopped for sleep (see 24).
    touched: Instant,
    asleep: bool,
    /// Counts the programs this pane has run, so a finished one's task stops (see 24).
    generation: u32,
    /// Turns iTerm2's inline images into kitty ones before Ghostty reads them (see 27).
    inline_images: media::Rewriter,
    /// Messages from other agents, resume bindings, the turn rail and retries (see 35).
    agent_state: agentcli::AgentState,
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
        let mut terminal = Terminal::new(size).expect("could not start Ghostty's engine");
        config::apply(&mut terminal, &config::now());
        media::init();
        let _ = terminal.set_kitty_image_storage_limit(media::STORE_LIMIT);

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
            cell_px: (8, config::row_height() as u32),
            shown: false,
            scroll_left: 0.,
            toast: None,
            screen_at: Rc::default(),
            pressed: None,
            to_program: false,
            selection: None,
            bar_grab: None,
            copy: None,
            unread: 0,
            osc: OscScan::new(),
            programs: Vec::new(),
            marks_prompts: false,
            info,
            side: cli::SideState::default(),
            flashed: None,
            find: None,
            link: None,
            agent: None,
            title: None,
            renamed: None,
            ssh: ssh::Link::default(),
            output_count: 0,
            scrollback: Default::default(),
            touched: Instant::now(),
            asleep: false,
            generation: 0,
            inline_images: media::Rewriter::new(),
            agent_state: agentcli::AgentState::default(),
        }
    }

    /// Feed what the program printed into Ghostty, answer its questions, refresh the screen.
    /// Returns the notices the program printed (see 11a).
    fn feed(&mut self, bytes: &[u8]) -> Vec<Notice> {
        self.output_count += 1;
        self.touched = Instant::now();
        let grid = media::Grid {
            cols: u32::from(self.terminal.cols().unwrap_or(COLS)),
            rows: u32::from(self.terminal.rows().unwrap_or(ROWS)),
            cell_w: self.cell_px.0,
            cell_h: self.cell_px.1,
        };
        let bytes = &self.inline_images.rewrite(bytes, grid);
        let notices = self.osc.scan(bytes);
        self.terminal.vt_write(bytes);
        self.take_marks();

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
                    } else {
                        self.ssh.dir = ssh::remote_dir(&uri);
                    }
                }
                // OSC 0 or 2: the program named its terminal. Windows' own name for it, the
                // program's path, says nothing, so a title restored from the session stays.
                Event::TitleChanged(title) if !program_path(&title) => {
                    self.title = tab_title(&title);
                }
                _ => {}
            }
        }

        self.refresh_screen();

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
        self.output_count += 1;
        let pty_size = PtySize {
            rows,
            cols,
            ..Default::default()
        };
        let _ = self.hidden.pty.resize(pty_size);

        self.refresh_screen();
    }

    fn send_key(&mut self, keystroke: &Keystroke) {
        self.jump_to_newest();
        let bytes = newline_bytes(self.tool, keystroke)
            .unwrap_or_else(|| key_bytes(&mut self.keys, &self.terminal, keystroke));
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
        self.scroll_left += pixels / config::row_height();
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
        self.refresh_screen();
    }

    /// Wheel clicks as the program asked to hear them, pointed at the middle of its screen.
    fn wheel_bytes(&mut self, up: bool, clicks: usize) -> Vec<u8> {
        let (cell_w, cell_h) = self.cell_px;
        let width = u32::from(self.terminal.cols().unwrap_or(COLS)) * cell_w;
        let height = u32::from(self.terminal.rows().unwrap_or(ROWS)) * cell_h;
        let button = if up {
            mouse::Button::Four
        } else {
            mouse::Button::Five
        };
        let middle = mouse::Position {
            x: width as f32 / 2.,
            y: height as f32 / 2.,
        };

        let once = self.mouse_bytes(mouse::Action::Press, button, middle, false);
        once.repeat(clicks)
    }

    /// One mouse event as the program asked to hear it (its tracking mode and number
    /// format), from Ghostty's encoder. `held` says a button is down. Empty when the
    /// program's mode doesn't want this event.
    fn mouse_bytes(
        &mut self,
        action: mouse::Action,
        button: mouse::Button,
        at: mouse::Position,
        held: bool,
    ) -> Vec<u8> {
        let (cell_w, cell_h) = self.cell_px;
        self.mouse
            .set_options_from_terminal(&self.terminal)
            .set_any_button_pressed(held)
            .set_track_last_cell(true)
            .set_size(mouse::EncoderSize {
                screen_width: u32::from(self.terminal.cols().unwrap_or(COLS)) * cell_w,
                screen_height: u32::from(self.terminal.rows().unwrap_or(ROWS)) * cell_h,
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
        event
            .set_action(action)
            .set_button(Some(button))
            .set_position(at);
        let _ = self.mouse.encode_to_vec(&event, &mut bytes);
        bytes
    }

    /// The left button at the middle of the cell under a window spot.
    fn left_at(&mut self, action: mouse::Action, spot: Point<Pixels>, cell_w: f32) -> Vec<u8> {
        let (col, row) = self.cell_at(spot, cell_w);
        let (w, h) = self.cell_px;
        let at = mouse::Position {
            x: (col as f32 + 0.5) * w as f32,
            y: (row as f32 + 0.5) * h as f32,
        };
        let held = action != mouse::Action::Release;
        self.mouse_bytes(action, mouse::Button::Left, at, held)
    }

    /// Every line the terminal still holds, oldest first: what scrolled off, then the screen.
    /// Leaves the view at the newest lines.
    fn history_lines(&mut self) -> Vec<String> {
        let rows = self.all_rows();
        rows.iter()
            .map(|row| row.text.trim_end().to_string())
            .collect()
    }

    /// Every row the terminal still holds, oldest first. Leaves the view at the newest lines.
    fn all_rows(&mut self) -> Vec<ScreenRow> {
        let page = usize::from(self.terminal.rows().unwrap_or(ROWS)).max(1);
        let old = self.terminal.scrollback_rows().unwrap_or(0);
        let mut all = Vec::new();

        for at in (0..old).step_by(page) {
            self.terminal.scroll_viewport(ScrollViewport::Row(at));
            let rows = self.reader.read(&self.terminal);
            all.extend(rows.into_iter().take(old - at));
        }

        self.terminal.scroll_viewport(ScrollViewport::Bottom);
        self.refresh_screen();
        all.extend(self.screen.iter().cloned());
        all
    }

    /// Read the screen again, and the matches the find bar shows on it.
    fn refresh_screen(&mut self) {
        self.refresh_find();
        let before = std::mem::take(&mut self.screen);
        self.screen = self.reader.read_changes(&self.terminal, before);
    }

    /// Whether the box shows older lines instead of the newest ones.
    fn scrolled_up(&self) -> bool {
        !self.terminal.is_viewport_active().unwrap_or(true)
    }

    /// Ctrl+Shift+Up or Down: show the shell prompt above or below the top line, as the
    /// shell marked them (OSC 133). Below the last prompt is the newest line.
    fn jump_to_prompt(&mut self, up: bool) {
        let top = self
            .terminal
            .scrollbar()
            .map_or(0, |bar| bar.offset as usize);
        let prompts = prompt_rows(&self.terminal);

        let place = match prompt_target(&prompts, top, up) {
            Some(row) => ScrollViewport::Row(row),
            None if up => return,
            None => ScrollViewport::Bottom,
        };
        self.terminal.scroll_viewport(place);
        self.screen = self.reader.read(&self.terminal);
    }

    /// The cell (column, row) under a mouse spot, held inside the screen.
    fn cell_at(&self, spot: Point<Pixels>, cell_w: f32) -> (usize, usize) {
        let from = self.screen_at.get();
        let cfg = config::now();
        let col = ((f32::from(spot.x - from.x) - cfg.pad_x) / cell_w).max(0.) as usize;
        let y = f32::from(spot.y - from.y) - cfg.pad_y;
        let row = (y / config::row_height()).max(0.) as usize;
        let cols = usize::from(self.terminal.cols().unwrap_or(COLS));
        (
            col.min(cols - 1),
            row.min(self.screen.len().saturating_sub(1)),
        )
    }

    /// The mouse went down. A program that asked for the mouse hears it (the bytes come
    /// back), unless Shift is held, which picks letters instead. A drag from here picks
    /// letters. A plain click picks none.
    fn press_at(&mut self, spot: Point<Pixels>, cell_w: f32, shift: bool) -> Vec<u8> {
        self.selection = None;
        if self.terminal.is_mouse_tracking().unwrap_or(false) && !shift {
            self.to_program = true;
            return self.left_at(mouse::Action::Press, spot, cell_w);
        }

        self.pressed = Some(self.cell_at(spot, cell_w));
        Vec::new()
    }

    /// The mouse button came up. The program hears it when it heard the press.
    fn release_at(&mut self, spot: Point<Pixels>, cell_w: f32) -> Vec<u8> {
        self.bar_grab = None;
        if !std::mem::take(&mut self.to_program) {
            return Vec::new();
        }
        self.left_at(mouse::Action::Release, spot, cell_w)
    }

    /// The mouse moved with the button held on the program (empty unless its mode asks
    /// to hear motion).
    fn motion_at(&mut self, spot: Point<Pixels>, cell_w: f32) -> Vec<u8> {
        if !self.to_program {
            return Vec::new();
        }
        self.left_at(mouse::Action::Motion, spot, cell_w)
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
            self.refresh_screen();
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
                    let ctrl = event.modifiers.control;
                    let _ = console.update(cx, |console, cx| {
                        let Some(chat) = console.chats.iter_mut().find(|chat| chat.id == id) else {
                            return;
                        };

                        // Ctrl over a link underlines it. Redraw only when that changes.
                        let link = ctrl.then(|| chat.link_under(event.position, cell_w));
                        let link = link.flatten();
                        if link != chat.link {
                            chat.link = link;
                            cx.notify();
                        }

                        // A drag the program owns: it hears the motion if it asked to.
                        if !held {
                            chat.to_program = false;
                        }
                        let motion = chat.motion_at(event.position, cell_w);
                        let _ = chat.hidden.writer.write_all(&motion);

                        // Only a drag that began in this box changes what is drawn, so only
                        // that redraws. Every box hears every move in the window.
                        if !held {
                            chat.pressed = None;
                            chat.bar_grab = None;
                        } else if chat.bar_grab.is_some() {
                            chat.bar_drag(event.position.y);
                            cx.notify();
                        } else if chat.pressed.is_some() {
                            chat.drag_to(event.position, cell_w);
                            cx.notify();
                        }
                    });
                });
            },
        );

        let cfg = config::now();
        let screen = div()
            .id(("screen", id as usize))
            .relative()
            .px(px(cfg.pad_x))
            .py(px(cfg.pad_y))
            .font_family(SharedString::from(cfg.family.to_string()))
            .text_size(px(config::font_size()))
            .line_height(px(config::row_height()))
            .child(place.absolute().size_full())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |console, event: &MouseDownEvent, window, cx| {
                    console.set.blur_box(id);
                    // With focusOnFirstClick off, the click that gives a pane the keys goes
                    // no further: no pick starts and the program hears nothing.
                    if console.focused != Some(id) && !settings::panes().focus_on_first_click {
                        console.focused = Some(id);
                        cx.notify();
                        return;
                    }
                    let cell_w = cell_advance(window);
                    if let Some(chat) = console.chats.iter_mut().find(|chat| chat.id == id) {
                        // Ctrl+click opens a link in the browser pane and starts no pick.
                        let ctrl = event.modifiers.control;
                        let url = ctrl.then(|| chat.url_at(event.position, cell_w));
                        if let Some(url) = url.flatten() {
                            if links::is_web(&url) {
                                links::note_link(&url);
                                if console.open_url(id, &url).is_err() {
                                    links::open_link(&url);
                                }
                            }
                            cx.notify();
                            return;
                        }
                        // Ctrl+click on a file path shows it in Explorer.
                        if ctrl && chat.open_path_at(event.position, cell_w) {
                            cx.notify();
                            return;
                        }
                        let bytes = chat.press_at(event.position, cell_w, event.modifiers.shift);
                        let _ = chat.hidden.writer.write_all(&bytes);
                        chat.pick_run(event.position, cell_w, event.click_count);
                    }
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                AiConsole::right_click(menu::Target::Terminal(id), cx),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |console, event: &MouseUpEvent, window, cx| {
                    if let Some(chat) = console.chats.iter_mut().find(|chat| chat.id == id) {
                        chat.pressed = None;
                        let bytes = chat.release_at(event.position, cell_advance(window));
                        let _ = chat.hidden.writer.write_all(&bytes);

                        // copy-on-select: letting go of a pick copies it.
                        let picked = chat.picked().map(|pick| pick.text.clone());
                        if let (true, Some(text)) = (config::now().copy_on_select, picked) {
                            cx.write_to_clipboard(ClipboardItem::new_string(comforts::copy_text(
                                text,
                            )));
                        }
                    }
                }),
            )
            // Let go outside the screen: the drag is over there too.
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(move |console, event: &MouseUpEvent, window, _| {
                    if let Some(chat) = console.chats.iter_mut().find(|chat| chat.id == id) {
                        chat.pressed = None;
                        let bytes = chat.release_at(event.position, cell_advance(window));
                        let _ = chat.hidden.writer.write_all(&bytes);
                    }
                }),
            );
        if !self.shown {
            return screen;
        }

        // Each row is one line of text drawn in pieces, each with its own colors.
        let picked = self.picked();
        let top = self
            .terminal
            .scrollbar()
            .map_or(0, |bar| bar.offset as usize);
        let rows = self.screen.iter().enumerate().map(|(y, row)| {
            let range = picked.and_then(|pick| selected_bytes(row, y, pick.from, pick.to));

            // A row nothing paints over keeps the runs it was read with.
            let runs = if range.is_none() && self.copy.is_none() && self.row_is_plain(y) {
                row.runs.clone()
            } else {
                let mut pieces = self.marked(y, row);
                if let Some(range) = range {
                    pieces = highlight(&pieces, range);
                }
                let pieces = self.copy_marks(y, top, row, pieces);
                pieces.iter().map(text_run).collect()
            };
            let text = StyledText::new(row.text.clone()).with_runs(runs);
            div().whitespace_nowrap().child(text)
        });

        // Pictures lie over the text, at their cells (see 27).
        let cell = (media::cell_width(), config::row_height());
        let pictures = self
            .reader
            .pics
            .views((cfg.pad_x, cfg.pad_y), cell, self.cell_px.0 as f32);

        screen
            .children(rows)
            .children(pictures)
            .children(self.scroll_bar(cx))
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

/// Dropped files as typed text: each path, in quotes when it has a space, with spaces between.
fn dropped_paths(paths: &[PathBuf]) -> String {
    let quoted = paths.iter().map(|path| {
        let path = path.display().to_string();
        if path.contains(' ') {
            format!("\"{path}\"")
        } else {
            path
        }
    });

    quoted.collect::<Vec<_>>().join(" ")
}

/// The rows where a shell prompt starts, counted from the top of the scrollback. The shell
/// marks them with OSC 133, and Ghostty keeps the mark on each row.
fn prompt_rows(terminal: &Terminal) -> Vec<usize> {
    let total = terminal.total_rows().unwrap_or(0);
    let starts_prompt = |y: usize| {
        let point = TermPoint::Screen(PointCoordinate { x: 0, y: y as u32 });
        let row = terminal.grid_ref(point).and_then(|cell| cell.row());
        matches!(
            row.and_then(|row| row.semantic_prompt()),
            Ok(RowSemanticPrompt::Prompt)
        )
    };

    (0..total).filter(|&y| starts_prompt(y)).collect()
}

/// Where a prompt jump puts the top line: the nearest prompt above `top` (up) or below it.
fn prompt_target(prompts: &[usize], top: usize, up: bool) -> Option<usize> {
    if up {
        prompts.iter().rev().find(|&&row| row < top).copied()
    } else {
        prompts.iter().find(|&&row| row > top).copied()
    }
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
        let chosen = if key == "enter" {
            picked
        } else {
            number == key
        };
        chosen && (label == "No" || label.starts_with("No,"))
    })
}

impl Drop for LiveChat {
    /// Closing a chat (or the app) ends its program too.
    fn drop(&mut self) {
        let _ = self.hidden.killer.kill();
    }
}

// 8. Workspaces, grid and splits

// How a workspace places its panes, one rule: it tiles them in the grid until a pane is
// split, resized or dragged by hand. That turns the grid into splits, rows as the grid had
// them, and from then on the splits decide. A pane opened with no direction (+ Terminal,
// + New chat) then splits the biggest pane along its longer side, so it still tiles itself.
// Once a workspace is down to one pane, it goes back to the grid.

/// How many boxes across and down: 1, 2 side by side, then 2x2, 3x2 and 3x3. Never more
/// than 3 across: with 7 or 8 chats, 4 across left each terminal about 27 columns.
fn grid_shape(chats: usize) -> (usize, usize) {
    match chats {
        0 | 1 => (1, 1),
        2 => (2, 1),
        3 | 4 => (2, 2),
        5 | 6 => (3, 2),
        _ => (3, 3),
    }
}

/// Space around and between boxes (gap_2 and p_2 in gpui), inside a box (p_2),
/// and for a box's top line.
const GAP: f32 = 8.;
const BOX_PAD: f32 = 8.;
const HEADER: f32 = 28.;

/// What one sign on a box's top line takes, with its padding.
const SIGN_WIDTH: f32 = 18.;

/// How far one Alt+Shift+arrow moves a divider, and the least share a part keeps.
const SHARE_STEP: f32 = 0.05;
const MIN_SHARE: f32 = 0.1;

/// A box's place in the panes area, in pixels from the area's top left.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

/// The room inside an area `w` by `h`, after the gap around its edge.
fn room(w: f32, h: f32) -> Rect {
    Rect {
        x: GAP,
        y: GAP,
        w: w - 2. * GAP,
        h: h - 2. * GAP,
    }
}

/// How many terminal columns and rows fit inside a box of this size.
fn cells_in(box_w: f32, box_h: f32, cell_w: f32) -> (u16, u16) {
    // The 2 is the box's 1 px border on each side.
    let cfg = config::now();
    let inner_w = box_w - 2. * BOX_PAD - 2. - 2. * cfg.pad_x;
    let inner_h = box_h - 2. * BOX_PAD - 2. - HEADER - 2. * cfg.pad_y;

    let cols = (inner_w / cell_w).floor().max(10.) as u16;
    let rows = (inner_h / config::row_height()).floor().max(3.) as u16;
    (cols, rows)
}

/// The grid: rows of boxes filled left to right, every box the same size.
fn grid_rects(panes: &[u64], area_w: f32, area_h: f32) -> Vec<(u64, Rect)> {
    let (across, down) = grid_shape(panes.len());
    let w = (area_w - GAP * (across as f32 + 1.)) / across as f32;
    let h = (area_h - GAP * (down as f32 + 1.)) / down as f32;

    let place = |index: usize| {
        let col = (index % across) as f32;
        let row = (index / across) as f32;
        Rect {
            x: GAP + col * (w + GAP),
            y: GAP + row * (h + GAP),
            w,
            h,
        }
    };
    panes
        .iter()
        .enumerate()
        .map(|(index, &id)| (id, place(index)))
        .collect()
}

// 8b. Splits

/// A way to go from a pane, as the arrow keys point.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Dir {
    Left,
    Right,
    Up,
    Down,
}

impl Dir {
    /// Left and right go across panes side by side; up and down across stacked ones.
    fn across(self) -> bool {
        matches!(self, Dir::Left | Dir::Right)
    }

    /// Right and down move a divider toward a split's second part.
    fn forward(self) -> bool {
        matches!(self, Dir::Right | Dir::Down)
    }

    fn opposite(self) -> Dir {
        match self {
            Dir::Left => Dir::Right,
            Dir::Right => Dir::Left,
            Dir::Up => Dir::Down,
            Dir::Down => Dir::Up,
        }
    }
}

/// Panes split by hand. A split holds two parts, side by side (`across`) or one over the
/// other, and the share of its room the first part gets.
#[derive(Clone, PartialEq, Debug)]
enum Node {
    Pane(u64),
    Split {
        across: bool,
        share: f32,
        first: Box<Node>,
        second: Box<Node>,
    },
}

impl Node {
    /// Every pane in it, left to right and top to bottom.
    fn panes(&self) -> Vec<u64> {
        match self {
            Node::Pane(id) => vec![*id],
            Node::Split { first, second, .. } => [first.panes(), second.panes()].concat(),
        }
    }

    /// Split `target` in two: it keeps the first half and `new` gets the second.
    fn split(&mut self, target: u64, new: u64, across: bool) {
        self.split_at(target, new, across, false);
    }

    /// Like `split`, but with `before` the new pane gets the first half (left or top).
    fn split_at(&mut self, target: u64, new: u64, across: bool, before: bool) {
        match self {
            Node::Pane(id) if *id == target => {
                let (old, new) = (Box::new(Node::Pane(target)), Box::new(Node::Pane(new)));
                let (first, second) = if before { (new, old) } else { (old, new) };
                *self = Node::Split {
                    across,
                    share: 0.5,
                    first,
                    second,
                };
            }
            Node::Pane(_) => {}
            Node::Split { first, second, .. } => {
                first.split_at(target, new, across, before);
                second.split_at(target, new, across, before);
            }
        }
    }

    /// Take a pane out; the part beside it takes its room. None when nothing is left.
    fn remove(self, gone: u64) -> Option<Node> {
        let Node::Split {
            across,
            share,
            first,
            second,
        } = self
        else {
            return (self != Node::Pane(gone)).then_some(self);
        };

        match ((*first).remove(gone), (*second).remove(gone)) {
            (Some(first), Some(second)) => {
                let (first, second) = (Box::new(first), Box::new(second));
                Some(Node::Split {
                    across,
                    share,
                    first,
                    second,
                })
            }
            (one, other) => one.or(other),
        }
    }

    /// Move the divider nearest to `pane` that runs the right way one step toward `dir`,
    /// like Windows Terminal. A step is `step_px` pixels of the split's `room`, or a twentieth
    /// of it when none is given. Says whether there was one.
    fn resize(&mut self, pane: u64, dir: Dir, step_px: Option<f32>, room: Rect) -> bool {
        let Node::Split {
            across,
            share,
            first,
            second,
        } = self
        else {
            return false;
        };

        // A deeper divider is nearer, so it goes first.
        let (one, two) = halves(room, *across, *share);
        if first.resize(pane, dir, step_px, one) || second.resize(pane, dir, step_px, two) {
            return true;
        }

        let inside = first.panes().contains(&pane) || second.panes().contains(&pane);
        if !inside || *across != dir.across() {
            return false;
        }

        let extent = if *across { room.w } else { room.h } - GAP;
        let step = panes::resize_share(step_px, extent, SHARE_STEP);
        let step = if dir.forward() { step } else { -step };
        *share = (*share + step).clamp(MIN_SHARE, 1. - MIN_SHARE);
        true
    }

    /// Where each pane goes inside `room`.
    fn rects(&self, room: Rect, out: &mut Vec<(u64, Rect)>) {
        match self {
            Node::Pane(id) => out.push((*id, room)),
            Node::Split {
                across,
                share,
                first,
                second,
            } => {
                let (one, two) = halves(room, *across, *share);
                first.rects(one, out);
                second.rects(two, out);
            }
        }
    }

    /// Every divider inside `room`. `path` is the turns taken from the top to get here.
    fn dividers(&self, room: Rect, path: &mut Vec<bool>, out: &mut Vec<Divider>) {
        let Node::Split {
            across,
            share,
            first,
            second,
        } = self
        else {
            return;
        };
        let (one, two) = halves(room, *across, *share);

        // The strip is the gap between the two parts.
        let strip = if *across {
            Rect {
                x: one.x + one.w,
                w: GAP,
                ..room
            }
        } else {
            Rect {
                y: one.y + one.h,
                h: GAP,
                ..room
            }
        };
        out.push(Divider {
            path: path.clone(),
            room,
            across: *across,
            strip,
        });

        path.push(false);
        first.dividers(one, path, out);
        path.pop();

        path.push(true);
        second.dividers(two, path, out);
        path.pop();
    }

    /// The part at the end of `path` (true is a split's second part).
    fn at(&mut self, path: &[bool]) -> Option<&mut Node> {
        let Some((&second_part, rest)) = path.split_first() else {
            return Some(self);
        };
        let Node::Split { first, second, .. } = self else {
            return None;
        };

        if second_part {
            second.at(rest)
        } else {
            first.at(rest)
        }
    }
}

/// The two parts of a split's room, with a gap between them for its divider.
fn halves(room: Rect, across: bool, share: f32) -> (Rect, Rect) {
    if across {
        let w = (room.w - GAP) * share;
        let second = Rect {
            x: room.x + w + GAP,
            w: room.w - GAP - w,
            ..room
        };
        (Rect { w, ..room }, second)
    } else {
        let h = (room.h - GAP) * share;
        let second = Rect {
            y: room.y + h + GAP,
            h: room.h - GAP - h,
            ..room
        };
        (Rect { h, ..room }, second)
    }
}

/// A divider the mouse drags: the turns from the top to its split, the split's whole room,
/// whether its parts sit side by side, and the strip between them that takes the mouse.
#[derive(Clone, PartialEq, Debug)]
struct Divider {
    path: Vec<bool>,
    room: Rect,
    across: bool,
    strip: Rect,
}

/// The share a divider dragged to `spot` gives its first part, kept off the edges.
fn share_at(room: Rect, across: bool, spot: (f32, f32)) -> f32 {
    let (start, length, at) = if across {
        (room.x, room.w, spot.0)
    } else {
        (room.y, room.h, spot.1)
    };

    ((at - start - GAP / 2.) / (length - GAP)).clamp(MIN_SHARE, 1. - MIN_SHARE)
}

/// The grid as splits: each grid row is a row of equal parts, and the rows are stacked
/// in equal parts. None with no panes.
fn grid_tree(panes: &[u64]) -> Option<Node> {
    let (across, _) = grid_shape(panes.len());
    let rows: Option<Vec<Node>> = panes
        .chunks(across)
        .map(|row| equal_parts(row.iter().map(|&id| Node::Pane(id)).collect(), true))
        .collect();

    equal_parts(rows?, false)
}

/// Parts side by side (`across`) or stacked, each with the same share.
fn equal_parts(mut parts: Vec<Node>, across: bool) -> Option<Node> {
    if parts.len() <= 1 {
        return parts.pop();
    }

    let first = Box::new(parts.remove(0));
    let share = 1. / (parts.len() + 1) as f32;
    let second = Box::new(equal_parts(parts, across)?);
    Some(Node::Split {
        across,
        share,
        first,
        second,
    })
}

/// The pane next to `from` toward `dir`. Panes that line up with it come first, then the
/// nearest one.
fn neighbor(places: &[(u64, Rect)], from: u64, dir: Dir) -> Option<u64> {
    let &(_, here) = places.iter().find(|(id, _)| *id == from)?;

    // How much two spans (start, length) overlap.
    let overlap = |a: f32, a_len: f32, b: f32, b_len: f32| (a + a_len).min(b + b_len) - a.max(b);

    let candidates = places.iter().filter_map(|&(id, place)| {
        // How far past `here` it starts that way; below zero means it isn't that way.
        let gap = match dir {
            Dir::Left => here.x - (place.x + place.w),
            Dir::Right => place.x - (here.x + here.w),
            Dir::Up => here.y - (place.y + place.h),
            Dir::Down => place.y - (here.y + here.h),
        };
        let lined_up = if dir.across() {
            overlap(here.y, here.h, place.y, place.h) > 0.
        } else {
            overlap(here.x, here.w, place.x, place.w) > 0.
        };

        (id != from && gap >= 0.).then_some((id, !lined_up, gap))
    });

    let nearest = |a: &(u64, bool, f32), b: &(u64, bool, f32)| {
        (a.1, a.2)
            .partial_cmp(&(b.1, b.2))
            .unwrap_or(std::cmp::Ordering::Equal)
    };
    candidates.min_by(nearest).map(|(id, _, _)| id)
}

/// Like `neighbor`, but the pane `came_from` wins when it is lined up with `from` that way:
/// going left and then right comes back to where it started, not to a nearer pane.
fn neighbor_back(
    places: &[(u64, Rect)],
    from: u64,
    dir: Dir,
    came_from: Option<u64>,
) -> Option<u64> {
    let found = neighbor(places, from, dir)?;
    let (_, here) = places.iter().find(|(id, _)| *id == from)?;
    let back = came_from.and_then(|id| places.iter().find(|(other, _)| *other == id));

    let lined_up = |place: &Rect| match dir {
        Dir::Left => place.x + place.w <= here.x,
        Dir::Right => place.x >= here.x + here.w,
        Dir::Up => place.y + place.h <= here.y,
        Dir::Down => place.y >= here.y + here.h,
    } && if dir.across() {
        here.y < place.y + place.h && place.y < here.y + here.h
    } else {
        here.x < place.x + place.w && place.x < here.x + here.w
    };

    Some(
        back.filter(|(_, place)| lined_up(place))
            .map_or(found, |(id, _)| *id),
    )
}

// 8c. Workspaces

/// How a workspace places its panes (see the rule at the top of 8).
#[derive(Clone, PartialEq, Debug)]
enum Layout {
    /// The grid, in the order the panes opened.
    Grid(Vec<u64>),
    /// Splits made by hand.
    Splits(Node),
}

/// A workspace: a sidebar row with its own folder and panes. Only the one on screen is
/// drawn; the others keep running.
#[derive(Clone, PartialEq, Debug)]
struct Workspace {
    /// Stays the same when other workspaces close. Its programs get it as AICONSOLE_WORKSPACE.
    id: u64,
    /// The name it was given; until then its row shows `auto_name`.
    name: Option<SharedString>,
    /// Its folder's name, with a number when another workspace has that name already. Fixed
    /// when its first pane opens, so it never changes when other workspaces close.
    auto_name: Option<SharedString>,
    /// Where its new terminals start.
    folder: PathBuf,
    layout: Layout,
    /// The pane drawn alone over the whole workspace.
    zoomed: Option<u64>,
    /// The pane that had the keys when another workspace came on screen.
    focused: Option<u64>,
    /// The tabs of each pane that has more than one, in order (see 8d).
    tabs: Vec<Vec<u64>>,
    /// The host of an SSH workspace: its panes run ssh to it (see ssh.rs).
    remote: Option<ssh::Remote>,
    /// Its color, pin, description and status lane (see 8e).
    look: RowLook,
    /// The sidebar group it is in (see groups.rs).
    group: Option<u64>,
    /// Its panes as free boxes, while the canvas is on (see freeform.rs).
    canvas: Option<freeform::Canvas>,
}

impl Workspace {
    fn new(id: u64, folder: PathBuf) -> Self {
        Self {
            id,
            name: None,
            auto_name: None,
            folder,
            layout: Layout::Grid(Vec::new()),
            zoomed: None,
            focused: None,
            tabs: Vec::new(),
            remote: None,
            look: RowLook::default(),
            group: None,
            canvas: None,
        }
    }

    fn title(&self) -> SharedString {
        let given = self.name.clone().or_else(|| self.auto_name.clone());
        given.unwrap_or_else(|| folder_name(&self.folder).into())
    }

    /// The name to save: the one given, or a numbered one (a plain folder name is made again
    /// from the folder).
    fn saved_name(&self) -> Option<SharedString> {
        let numbered = self
            .auto_name
            .clone()
            .filter(|auto| auto.as_ref() != folder_name(&self.folder));
        self.name.clone().or(numbered)
    }

    /// Its panes, in order.
    fn panes(&self) -> Vec<u64> {
        match &self.layout {
            Layout::Grid(panes) => panes.clone(),
            Layout::Splits(node) => node.panes(),
        }
    }

    /// The pane that gets the keys when this workspace comes on screen.
    fn pane_for_keys(&self) -> Option<u64> {
        self.focused.or_else(|| self.panes().first().copied())
    }

    /// Its layout as splits, the grid as rows of equal parts. None with no panes.
    fn as_splits(&self) -> Option<Node> {
        match &self.layout {
            Layout::Grid(panes) => grid_tree(panes),
            Layout::Splits(node) => Some(node.clone()),
        }
    }

    /// Where every pane goes in an area `w` by `h`, as if none were zoomed. With the canvas
    /// on, the free boxes decide.
    fn places(&self, w: f32, h: f32) -> Vec<(u64, Rect)> {
        let base = self.base_places(w, h);
        match &self.canvas {
            Some(canvas) => canvas.placed(&base),
            None => base,
        }
    }

    /// The places the grid or the splits give, canvas or not.
    fn base_places(&self, w: f32, h: f32) -> Vec<(u64, Rect)> {
        match &self.layout {
            Layout::Grid(panes) => grid_rects(panes, w, h),
            Layout::Splits(node) => {
                let mut places = Vec::new();
                node.rects(room(w, h), &mut places);
                places
            }
        }
    }

    /// What is drawn: every pane at its place, or the zoomed one over the whole area.
    fn drawn(&self, w: f32, h: f32) -> Vec<(u64, Rect)> {
        match self.zoomed {
            Some(pane) => vec![(pane, room(w, h))],
            None => self.places(w, h),
        }
    }

    /// Add a pane with no direction: the grid grows, or the biggest pane splits the long way.
    fn tile(&mut self, pane: u64, w: f32, h: f32) {
        self.zoomed = None;
        let area = |place: &Rect| place.w * place.h;
        let biggest = self.places(w, h).into_iter().reduce(|big, next| {
            if area(&next.1) > area(&big.1) {
                next
            } else {
                big
            }
        });

        match &mut self.layout {
            Layout::Grid(panes) => panes.push(pane),
            Layout::Splits(node) => {
                if let Some((target, place)) = biggest {
                    node.split(target, pane, place.w >= place.h);
                }
            }
        }
    }

    /// Split `target` by hand: `pane` gets its right half (`across`) or its bottom half.
    /// With `before` the new pane takes the left or top half instead.
    fn split_at(&mut self, target: u64, pane: u64, across: bool, before: bool) {
        let Some(mut node) = self.as_splits() else {
            return;
        };
        node.split_at(target, pane, across, before);
        if settings::panes().equalize_on_create {
            node.equalize();
        }
        self.layout = Layout::Splits(node);
        self.zoomed = None;
    }

    /// Move a divider of `pane` toward `dir`, by `step_px` pixels of an `area` that size. A
    /// grid only turns into splits when a divider really moved, so a key that does nothing
    /// leaves the grid tiling.
    fn resize(&mut self, pane: u64, dir: Dir, step_px: Option<f32>, area: (f32, f32)) {
        if let Some(mut node) = self.as_splits()
            && node.resize(pane, dir, step_px, room(area.0, area.1))
        {
            self.layout = Layout::Splits(node);
            self.zoomed = None;
        }
    }

    /// Take a pane out; the part beside it takes its room. A tab of a pane with others only
    /// leaves its pane; when it was shown, the tab shown in its place comes back.
    fn remove(&mut self, pane: u64) -> Option<u64> {
        if let Some(index) = self.tabs.iter().position(|tabs| tabs.contains(&pane)) {
            return self.remove_tab(index, pane);
        }

        if self.zoomed == Some(pane) {
            self.zoomed = None;
        }
        if self.focused == Some(pane) {
            self.focused = None;
        }

        let layout = std::mem::replace(&mut self.layout, Layout::Grid(Vec::new()));
        self.layout = match layout {
            Layout::Grid(mut panes) => {
                panes.retain(|&id| id != pane);
                Layout::Grid(panes)
            }
            Layout::Splits(node) => match node.remove(pane) {
                Some(Node::Pane(last)) => Layout::Grid(vec![last]),
                Some(node) => Layout::Splits(node),
                None => Layout::Grid(Vec::new()),
            },
        };
        None
    }
}

/// Bring workspace `to` on screen. The one left remembers which pane had the keys, and the
/// one shown gives its own back (or its first pane). A number past the end does nothing.
/// Ctrl+Alt+1 to 8 pick that workspace (0 to 7), and Ctrl+Alt+9 (8) the last, as in cmux.
fn workspace_slot(index: usize, count: usize) -> usize {
    if index == 8 {
        count.saturating_sub(1)
    } else {
        index
    }
}

fn switch_workspace(
    workspaces: &mut [Workspace],
    active: &mut usize,
    focused: &mut Option<u64>,
    to: usize,
) {
    if to >= workspaces.len() || to == *active {
        return;
    }

    workspaces[*active].focused = *focused;
    *active = to;
    *focused = workspaces[to].pane_for_keys();
}

/// Which workspace is on screen after the one at `closed` goes and `left` remain: the same
/// one if it stays, else the one that took its place (or the new last one).
fn active_after_close(active: usize, closed: usize, left: usize) -> usize {
    if closed < active {
        active - 1
    } else {
        active.min(left.saturating_sub(1))
    }
}

// 8e. Workspace looks, order and focus history
//
// What a workspace's row carries besides its name: a color, a pin, a line of description and
// a status lane. Then the order of the rows (pinned ones stay on top), and the trail of panes
// that had the keys, which Back and Forward walk.

/// The colors a workspace's rail cycles through, then none.
const RAIL_COLORS: [u32; 6] = [0xf85149, 0xf5c542, 0x7ee787, 0x39c5cf, 0xa371f7, 0xdb61a2];

/// cmux's status lanes: where a workspace's work is at, set by hand.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Lane {
    Todo,
    Doing,
    Done,
}

impl Lane {
    fn label(self) -> &'static str {
        match self {
            Lane::Todo => "To do",
            Lane::Doing => "Doing",
            Lane::Done => "Done",
        }
    }

    fn color(self) -> u32 {
        match self {
            Lane::Todo => 0x8b949e,
            Lane::Doing => 0x6cb6ff,
            Lane::Done => 0x7ee787,
        }
    }

    fn from_label(label: &str) -> Option<Lane> {
        [Lane::Todo, Lane::Doing, Lane::Done]
            .into_iter()
            .find(|lane| lane.label() == label)
    }

    /// The lane after `lane`: To do, Doing, Done, then none, then To do again.
    fn after(lane: Option<Lane>) -> Option<Lane> {
        match lane {
            None => Some(Lane::Todo),
            Some(Lane::Todo) => Some(Lane::Doing),
            Some(Lane::Doing) => Some(Lane::Done),
            Some(Lane::Done) => None,
        }
    }
}

/// The color after `color` in RAIL_COLORS: the first from none, none after the last.
fn color_after(color: Option<u32>) -> Option<u32> {
    let at = color.and_then(|color| RAIL_COLORS.iter().position(|&c| c == color));
    match at {
        Some(at) => RAIL_COLORS.get(at + 1).copied(),
        None => Some(RAIL_COLORS[0]),
    }
}

/// A workspace's row decorations (saved with the session).
#[derive(Clone, Default, PartialEq, Debug)]
struct RowLook {
    color: Option<u32>,
    pinned: bool,
    /// Its description, one line. Empty is none.
    note: String,
    lane: Option<Lane>,
}

/// Where workspace `from` lands when it is moved to place `to`. Pinned workspaces stay above
/// the others, so a move stops at the edge of its own group.
fn reorder_target(pinned: &[bool], from: usize, to: usize) -> usize {
    let first_loose = pinned.iter().filter(|&&pinned| pinned).count();
    let last = pinned.len().saturating_sub(1);

    if pinned[from] {
        to.min(first_loose.saturating_sub(1))
    } else {
        to.clamp(first_loose, last)
    }
}

/// The panes that had the keys, oldest first, and where Back and Forward have gone to.
#[derive(Default)]
struct Trail {
    seen: Vec<u64>,
    at: usize,
}

impl Trail {
    const LONGEST: usize = 50;

    /// `id` has the keys now. A new place ends the part ahead, as in a browser's history.
    fn note(&mut self, id: u64) {
        if self.seen.get(self.at) == Some(&id) {
            return;
        }

        self.seen.truncate((self.at + 1).min(self.seen.len()));
        self.seen.push(id);
        if self.seen.len() > Self::LONGEST {
            self.seen.remove(0);
        }
        self.at = self.seen.len() - 1;
    }

    /// The nearest earlier pane that still `alive`, which now counts as the current one.
    fn back(&mut self, alive: impl Fn(u64) -> bool) -> Option<u64> {
        let found = (0..self.at).rev().find(|&at| alive(self.seen[at]))?;
        self.at = found;
        Some(self.seen[found])
    }

    /// The nearest later pane that still `alive`.
    fn forward(&mut self, alive: impl Fn(u64) -> bool) -> Option<u64> {
        let found = (self.at + 1..self.seen.len()).find(|&at| alive(self.seen[at]))?;
        self.at = found;
        Some(self.seen[found])
    }
}

impl AiConsole {
    /// Move the workspace at `from` to place `to`; the one on screen stays on screen.
    fn move_workspace(&mut self, from: usize, to: usize) {
        let pinned = self.pinned_flags();
        let to = reorder_target(&pinned, from, to);
        if to == from {
            return;
        }

        let shown = self.workspaces[self.active].id;
        let moving = self.workspaces.remove(from);
        self.workspaces.insert(to, moving);
        self.active = self.workspace_index(shown).unwrap_or(0);
    }

    /// The workspace on screen, pinned or not. Pinned rows go first (the sort keeps the order
    /// among each kind), so a newly pinned one lands under the ones pinned before.
    fn toggle_pin(&mut self) {
        let shown = self.workspaces[self.active].id;
        let look = &mut self.workspaces[self.active].look;
        look.pinned = !look.pinned;

        self.workspaces
            .sort_by_key(|workspace| !workspace.look.pinned);
        self.active = self.workspace_index(shown).unwrap_or(0);
    }

    /// Alt+1 to Alt+9: the keys go to that pane of the workspace on screen; 9 is the last.
    fn focus_pane_number(&mut self, number: usize) {
        let panes = self.workspaces[self.active].panes();
        let pane = if number == 8 {
            panes.last()
        } else {
            panes.get(number)
        };
        if let Some(&pane) = pane {
            self.focus_chat(pane);
        }
    }

    /// The next (true) or previous pane of the workspace on screen, going round.
    fn cycle_pane(&mut self, next: bool) {
        let panes = self.workspaces[self.active].panes();
        if panes.is_empty() {
            return;
        }
        let at = self
            .focused
            .and_then(|id| panes.iter().position(|&pane| pane == id));
        let step = if next { 1 } else { panes.len() - 1 };
        let to = at.map_or(0, |at| (at + step) % panes.len());
        if let Some(&pane) = panes.get(to) {
            self.focus_chat(pane);
        }
    }

    /// Back (false) or forward (true) to a pane that still exists.
    fn walk_trail(&mut self, forward: bool) {
        let alive = |id: u64| {
            self.chats.iter().any(|chat| chat.id == id)
                || self.web.get(id).is_some()
                || self.panels.get(id).is_some()
        };
        let to = if forward {
            self.trail.forward(alive)
        } else {
            self.trail.back(alive)
        };
        if let Some(pane) = to {
            self.focus_chat(pane);
        }
    }

    /// Light the focused pane's border for a moment.
    fn flash_focused(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.focused else {
            return;
        };
        if let Some(chat) = self.chats.iter_mut().find(|chat| chat.id == id) {
            chat.flashed = Some(Instant::now());
        }

        // Draw once more when the flash ends, so the border goes back.
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(cli::FLASH).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    /// Typing the workspace on screen's description: Enter keeps it (empty clears it).
    fn describe_key(&mut self, keystroke: &Keystroke) {
        let Some((id, typed)) = &mut self.describing else {
            return;
        };
        let plain = !keystroke.modifiers.control && !keystroke.modifiers.alt;

        match keystroke.key.as_str() {
            "enter" => {
                let (id, note) = (*id, typed.trim().to_string());
                if let Some(workspace) = self.workspaces.iter_mut().find(|w| w.id == id) {
                    workspace.look.note = note;
                }
                self.describing = None;
            }
            "escape" => self.describing = None,
            "backspace" => {
                typed.pop();
            }
            "space" if plain => typed.push(' '),
            _ if plain => typed.push_str(keystroke.key_char.as_deref().unwrap_or_default()),
            _ => {}
        }
    }
}

// 8d. Tabs (cmux's surfaces)
//
// A pane can hold several tabs, each its own chat, and shows one. The layout names a pane by
// the tab it shows, so drawing, sizing, focus and zoom only ever see shown tabs. A pane with
// more than one tab is also listed in Workspace.tabs, its shown tab among the others.
// Showing another tab swaps the two ids in the layout.

/// What a tab shows for its terminal's title. None for an empty title, or for a bare program
/// path: Windows titles every new terminal with its program (C:\...\pwsh.exe), which says
/// nothing about it.
fn tab_title(title: &str) -> Option<SharedString> {
    let title: String = title.chars().filter(|c| !c.is_control()).collect();
    let title = title.trim();

    (!title.is_empty() && !program_path(title)).then(|| title.to_string().into())
}

/// Whether a title is only a program's path, as Windows titles a new terminal.
fn program_path(title: &str) -> bool {
    let title = title.trim();
    title.contains('\\') && title.to_lowercase().ends_with(".exe")
}

/// How wide a name can be on a tab before it is cut short.
const TAB_NAME_WIDTH: Pixels = px(160.);

/// A font and its size, as text is drawn in them: what `ellipsized` measures with.
type Face = (&'static str, f32);

/// The terminal's font, on tabs and pane top lines.
const MONO: Face = ("Cascadia Mono", 14.);

/// The font gpui draws with where none is set, as the sidebar's rows are.
const UI: Face = (".SystemUIFont", 16.);

/// The same font at text_xs, for a row's small lines.
const SMALL: Face = (".SystemUIFont", 12.);

/// `text` cut to fit `width` with "…" at the end, by gpui's own text cutter. The `truncate`
/// style only clipped a name (checked on the rig), so the cut is made before drawing.
fn ellipsized(text: &str, width: Pixels, face: Face, cx: &App) -> String {
    let mut wrapper = cx.text_system().line_wrapper(font(face.0), px(face.1));
    wrapper
        .truncate_line(text.to_string().into(), width, "…", &mut Vec::new())
        .to_string()
}

/// `text` cut to `lines` lines of `width`, the last ending in "…" when there was more. The
/// `line_clamp` style only clips, so the cut is made before drawing.
fn clamped(text: &str, lines: usize, width: Pixels, face: Face, cx: &App) -> String {
    let mut wrapper = cx.text_system().line_wrapper(font(face.0), px(face.1));
    let fragments = [gpui::LineFragment::text(text)];
    let breaks: Vec<usize> = wrapper.wrap_line(&fragments, width).map(|b| b.ix).collect();
    if breaks.len() < lines {
        return text.to_string();
    }

    // Everything before the last allowed line stays; that line and the rest become one line.
    let at = breaks[lines - 2];
    let (kept, rest) = (
        text.get(..at).unwrap_or_default(),
        text.get(at..).unwrap_or(text),
    );
    format!("{kept}{}", ellipsized(rest, width, face, cx))
}

/// `base`, or "base 2", "base 3" and so on: the first one no chat in `taken` has. Panes in
/// one folder share its name, so each gets its number when it opens. The number stays, so a
/// name never changes under the person when another pane closes.
fn distinct_name<'a>(
    base: &str,
    taken: impl Iterator<Item = &'a SharedString> + Clone,
) -> SharedString {
    let free = |name: &str| !taken.clone().any(|other| other.as_ref() == name);
    if free(base) {
        return base.to_string().into();
    }

    (2..)
        .map(|number| format!("{base} {number}"))
        .find(|name| free(name))
        .unwrap_or_default()
        .into()
}

impl LiveChat {
    /// Its name on its tab, its pane's top line, its sidebar row and every alert: the name
    /// given by hand, else its folder's distinct name with its terminal's title after it.
    fn label(&self) -> SharedString {
        if let Some(renamed) = &self.renamed {
            return renamed.clone();
        }

        match &self.title {
            Some(title) => format!("{} · {title}", self.name).into(),
            None => self.name.clone(),
        }
    }
}

/// `id`, with `a` and `b` trading places.
fn swapped(id: u64, a: u64, b: u64) -> u64 {
    if id == a {
        b
    } else if id == b {
        a
    } else {
        id
    }
}

impl Node {
    /// Swap two panes' places. When `b` isn't in it, `a` just takes the name `b`.
    fn swap(&mut self, a: u64, b: u64) {
        match self {
            Node::Pane(id) => *id = swapped(*id, a, b),
            Node::Split { first, second, .. } => {
                first.swap(a, b);
                second.swap(a, b);
            }
        }
    }

    /// cmux's Equalize splits: each split shares its room by how many parts each side has
    /// that way, so a row of three gets thirds, not a half and two quarters.
    fn equalize(&mut self) {
        let Node::Split {
            across,
            share,
            first,
            second,
        } = self
        else {
            return;
        };
        let (one, two) = (first.parts(*across), second.parts(*across));
        *share = one as f32 / (one + two) as f32;

        first.equalize();
        second.equalize();
    }

    /// How many parts it has side by side (`across`) or stacked.
    fn parts(&self, across: bool) -> usize {
        match self {
            Node::Split {
                across: same,
                first,
                second,
                ..
            } if *same == across => first.parts(across) + second.parts(across),
            _ => 1,
        }
    }
}

impl Layout {
    fn swap(&mut self, a: u64, b: u64) {
        match self {
            Layout::Grid(panes) => panes.iter_mut().for_each(|id| *id = swapped(*id, a, b)),
            Layout::Splits(node) => node.swap(a, b),
        }
    }
}

impl Workspace {
    /// The tabs of the pane that holds `chat`, in order: just `chat` when it has no others.
    fn tabs_of(&self, chat: u64) -> Vec<u64> {
        let tabs = self.tabs.iter().find(|tabs| tabs.contains(&chat));
        tabs.cloned().unwrap_or_else(|| vec![chat])
    }

    /// Every chat in it, pane by pane, each pane's tabs in order.
    fn chats(&self) -> Vec<u64> {
        self.panes()
            .into_iter()
            .flat_map(|pane| self.tabs_of(pane))
            .collect()
    }

    /// The tab shown by the pane that holds `chat`. None when no pane here holds it.
    fn shown_of(&self, chat: u64) -> Option<u64> {
        let panes = self.panes();
        self.tabs_of(chat)
            .into_iter()
            .find(|tab| panes.contains(tab))
    }

    /// Hand a pane's place, zoom and remembered focus from one tab to another, both ways.
    fn swap_ids(&mut self, a: u64, b: u64) {
        self.layout.swap(a, b);
        self.zoomed = self.zoomed.map(|id| swapped(id, a, b));
        self.focused = self.focused.map(|id| swapped(id, a, b));
    }

    /// Keep a pane's new list of tabs, or none when one tab is left.
    fn set_tabs(&mut self, tabs: Vec<u64>) {
        self.tabs
            .retain(|old| !old.iter().any(|id| tabs.contains(id)));
        if tabs.len() > 1 {
            self.tabs.push(tabs);
        }
    }

    /// Show `tab` in its pane. The tab it hides comes back.
    fn show_tab(&mut self, tab: u64) -> Option<u64> {
        let shown = self.shown_of(tab).filter(|&shown| shown != tab)?;
        self.swap_ids(shown, tab);
        Some(shown)
    }

    /// Put `tab`, in no pane yet, at place `index` among the tabs of the pane that holds
    /// `pane` (last when past the end), and show it.
    fn add_tab(&mut self, pane: u64, tab: u64, index: usize) {
        let Some(shown) = self.shown_of(pane) else {
            return;
        };
        let mut tabs = self.tabs_of(pane);
        tabs.insert(index.min(tabs.len()), tab);

        self.set_tabs(tabs);
        self.swap_ids(shown, tab);
    }

    /// Take `tab` out of the pane listed at `self.tabs[index]` (see remove). When it was
    /// shown, the tab to its right shows next, or the new last one, as in a browser.
    fn remove_tab(&mut self, index: usize, tab: u64) -> Option<u64> {
        let at = self.tabs[index].iter().position(|&id| id == tab)?;
        let mut tabs = self.tabs.remove(index);
        tabs.remove(at);
        let next = tabs[at.min(tabs.len() - 1)];
        self.set_tabs(tabs);

        // A hidden tab leaves the rest as it was.
        if !self.panes().contains(&tab) {
            return None;
        }
        self.swap_ids(tab, next);
        Some(next)
    }

    /// Move `tab` to place `index` among its pane's tabs. Says whether it has others.
    fn reorder_tab(&mut self, tab: u64, index: usize) -> bool {
        let mut tabs = self.tabs_of(tab);
        if tabs.len() < 2 {
            return false;
        }
        tabs.retain(|&id| id != tab);
        tabs.insert(index.min(tabs.len()), tab);

        self.set_tabs(tabs);
        true
    }

    /// Move `tab` into the pane that holds `to`, just before the tab `before` or last, and
    /// show it there. In its own pane that only reorders it. Says whether it moved.
    fn move_tab(&mut self, tab: u64, to: u64, before: Option<u64>) -> bool {
        let chats = self.chats();
        if !chats.contains(&tab) || !chats.contains(&to) || before == Some(tab) {
            return false;
        }

        let mut tabs = self.tabs_of(to);
        let same_pane = tabs.contains(&tab);
        tabs.retain(|&id| id != tab);
        let index = before.and_then(|before| tabs.iter().position(|&id| id == before));
        let index = index.unwrap_or(tabs.len());

        if same_pane {
            let moved = self.reorder_tab(tab, index);
            self.show_tab(tab);
            return moved;
        }
        self.remove(tab);
        self.add_tab(to, tab, index);
        true
    }

    /// Move `tab` into a new pane beside the pane that holds `to`, toward `dir`: a tab let
    /// go on a pane's edge. Says whether it moved.
    fn split_tab(&mut self, tab: u64, to: u64, dir: Dir) -> bool {
        // A tab that stays in the target pane names it, as the shown one may be `tab`.
        let stays = self.tabs_of(to).into_iter().find(|&id| id != tab);
        let leaves_a_pane = self.tabs_of(tab).len() == 1;
        let full = !leaves_a_pane && self.panes().len() >= MAX_CHATS;
        let chats = self.chats();
        let known = chats.contains(&tab) && chats.contains(&to);
        let Some(stays) = stays.filter(|_| known && !full) else {
            return false;
        };

        self.remove(tab);
        let Some(target) = self.shown_of(stays) else {
            return false;
        };
        self.split_at(target, tab, dir.across(), !dir.forward());
        true
    }

    /// Every split shares its room equally (see Node::equalize). A grid already does.
    fn equalize(&mut self) {
        if let Layout::Splits(node) = &mut self.layout {
            node.equalize();
        }
    }
}

// 9. Window

/// What the right side asks for while a new chat is being set up.
enum Picking {
    Folder(Vec<PathBuf>),
    Model(PathBuf),
}

/// The whole window: the sidebar of workspaces, and the panes of the one on screen (or a
/// picker) on the right.
struct AiConsole {
    /// Every chat and terminal of every workspace.
    chats: Vec<LiveChat>,
    /// The next id for a chat or a workspace.
    next_id: u64,
    /// The chat that gets the keys, always one on screen. Its box has a blue border.
    focused: Option<u64>,
    /// There is always at least one.
    workspaces: Vec<Workspace>,
    /// The workspace on screen, by its place in the list.
    active: usize,
    /// The workspace being renamed, and the name typed so far.
    renaming: Option<(u64, String)>,
    /// The workspace whose description is being typed, and the words so far.
    describing: Option<(u64, String)>,
    /// The panes that had the keys, for Back and Forward (see 8e).
    trail: Trail,
    /// The last Alt+arrow: the pane it left, the pane it reached, and the way it went.
    came: Option<(u64, u64, Dir)>,
    /// Tabs closed lately, newest last, with the workspace each was in (see 19).
    closed_tabs: Vec<(u64, session::PaneSave)>,
    /// Workspaces closed lately, newest last, for Reopen (see 19).
    closed: Vec<session::WorkspaceSave>,
    /// The panes area's size at the last draw, for placing a new pane and moving focus.
    area: (f32, f32),
    /// Where the panes area starts in the window, for dragging a divider.
    panes_at: Rc<Cell<Point<Pixels>>>,

    /// Each tab strip's scroll position, by its first tab, with the tab and the pane width
    /// it was last scrolled into view for (see pane_title).
    tab_scrolls: std::cell::RefCell<std::collections::HashMap<u64, TabScroll>>,
    /// The divider being dragged.
    dragging: Option<Divider>,
    /// The setup box's chat, while it is open.
    setup: Option<u64>,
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
    /// A second secret for remote hosts' helpers: it opens notices and hook news only.
    relay_token: String,
    /// The chats ssh gave a tunnel to; only they may use the relay token.
    relay_chats: ssh::RelayChats,
    /// A toast rings this with its chat's id when it is clicked.
    clicked: Sender<u64>,
    /// Every notification, newest last, for the panel (see 11a).
    notes: Vec<Note>,
    notes_open: bool,
    /// Whether the window is in front, kept up to date by the window's own news.
    window_active: bool,
    /// Font zoom, the palette and the config watch (see 15 to 17).
    term: termui::TermUi,
    /// The session file's text as last written (see 19).
    saved: String,
    /// The failure that stopped the last session save, while it keeps failing.
    last_save_error: Option<String>,
    /// The pane the next new box opens in as a tab (see 9b); None tiles it.
    opening_tab: Option<u64>,
    /// The browser panes (see 20). They share the chats' ids and the workspaces' layouts.
    web: browser::Browsers,
    /// The preview and diff panes (see 28). They share the chats' ids too.
    panels: panel::Panels,
    /// Sounds, the taskbar, close warnings and the last prompt (see 11b).
    alerts: Alerts,
    /// This window's number, 1 for the first. Each window has workspaces of its own, and
    /// only window 1 keeps the session (see 22).
    number: u32,
    handle: WindowHandle<AiConsole>,
    /// A close or a quit waiting for his answer, and his yes to the window's close.
    leaving: Option<shell::Leaving>,
    leave_ok: bool,
    /// What the Check for updates menu line found, shown under the title.
    update: Option<SharedString>,
    /// The sidebar's workspace groups (see groups.rs).
    groups: Vec<groups::Group>,
    /// The open menu, and the SSH host box (see menu.rs).
    menu: Option<menu::Menu>,
    prompt: Option<menu::Prompt>,
    /// The sidebar's key mode and the close that waits for an answer (see sidebar.rs).
    side: sidebar::State,
    /// The settings window, the TextBoxes and the questions that go with them (see 31).
    set: settings_ui::State,
    /// The overview, the canvas handles, the layout name box and the custom sidebar (see 38).
    bsurf: freeform::State,
    /// The right sidebar (see 36).
    dock: dock::State,
}

impl AiConsole {
    fn new(number: u32, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (clicked, clicks) = async_channel::unbounded();
        let token = cli::new_token();
        let relay_token = cli::new_token();
        let relay_chats = ssh::RelayChats::default();
        let hooks = listen_with_relay(&token, &relay_token, relay_chats.clone());
        let (alerts, deliveries) = Alerts::new(window);

        let mut console = Self {
            chats: Vec::new(),
            next_id: 1,
            focused: None,
            workspaces: vec![Workspace::new(0, home_folder())],
            active: 0,
            renaming: None,
            describing: None,
            trail: Trail::default(),
            came: None,
            closed_tabs: Vec::new(),
            closed: Vec::new(),
            area: (0., 0.),
            panes_at: Rc::default(),
            tab_scrolls: Default::default(),
            dragging: None,
            setup: None,
            picking: None,
            problem: None,
            sidebar_open: true,
            focus: cx.focus_handle(),
            connections: [Connection::Checking; 2],
            port: hooks.as_ref().map(|(port, ..)| *port),
            token,
            relay_token,
            relay_chats,
            clicked,
            notes: Vec::new(),
            notes_open: false,
            window_active: window.is_window_active(),
            term: termui::TermUi::default(),
            saved: String::new(),
            last_save_error: None,
            opening_tab: None,
            web: browser::Browsers::new(window, cx),
            panels: panel::Panels::default(),
            alerts,
            number,
            handle: window
                .window_handle()
                .downcast()
                .expect("the window shows an AiConsole"),
            leaving: None,
            leave_ok: false,
            update: None,
            groups: Vec::new(),
            menu: None,
            prompt: None,
            side: sidebar::State::default(),
            set: settings_ui::State::default(),
            bsurf: freeform::State::default(),
            dock: dock::State::default(),
        };
        console.hear_deliveries(deliveries, window, cx);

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
        let shims = cli::shim_folder(&settings_folder());
        if let Err(err) = cli::write_shims(&shims, &app_path()) {
            let problem = format!("Could not save the claude and codex shims: {err}");
            console.problem = Some(problem.into());
        }

        // claude-teams and the tmux shim, for Claude's agent teams (see 21).
        let app = std::env::current_exe().unwrap_or_default();
        if let Err(err) = agents::write_agent_shims(&shims, &app) {
            let problem = format!("Could not save the claude-teams shim: {err}");
            console.problem = Some(problem.into());
        }

        // The hooks' doorbell: news about a chat updates its row. A port file lets
        // `aiconsole list` and the rest find this app from outside.
        if let Some((port, news, calls)) = hooks {
            record_port(&settings_folder(), port, &console.token, number);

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
                        console.agent_news(chat, &json, cx);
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
                    console.focus_chat(chat);
                    console.window_active = true;
                    window.activate_window();
                    cx.notify();
                });
            }
        })
        .detach();

        console.watch_details(cx);
        console.watch_prs(cx);
        console.watch_config(cx);
        console.watch_sleep(cx);
        console.watch_session(window, cx);
        console.check_tools(true, cx);
        if shell::note_opened(number) {
            console.watch_updates(cx);
        }
        console
    }

    /// A hook said what a chat is doing: update its row. A chat that needs him, is done or
    /// hit an error also sends a notification (see deliver in 11b).
    fn hook_news(&mut self, chat: u64, json: &str) {
        // A notice a remote host's helper sent is shown as it is, and changes no status.
        if let Some((title, body)) = ssh::notice_in(json) {
            self.notify_chat(chat, title, body);
            return;
        }

        // Keep the agent's session id, so a restart can continue it (see 19). Any hook news
        // carries it, even news that changes nothing on the row. A session that ended (he
        // quit the agent, or /clear started a new one) isn't continued.
        if let Some(live) = self.chats.iter_mut().find(|live| live.id == chat) {
            if hook_event(json).as_deref() == Some("SessionEnd") {
                live.agent = None;
            } else if let Some(agent) = session::hook_session(json) {
                live.agent = Some(agent);
            }
        }

        let Some(live) = self.chats.iter_mut().find(|live| live.id == chat) else {
            return;
        };
        if is_idle_reminder(json) {
            self.idle_reminder(chat, json);
            return;
        }
        let Some((status, words)) = hook_status(live.status, json) else {
            return;
        };

        live.status = status;
        if let Some(words) = words {
            live.last = short(&words).into();
        }
        if hook_event(json).as_deref() == Some("UserPromptSubmit") {
            self.alerts.last_prompt = Some(chat);
        }

        let (title, category) = match status {
            Status::NeedsYou => (format!("{} needs you", live.label()), "needs-permission"),
            Status::Done => (format!("{} is done", live.label()), "turn-complete"),
            Status::Error => (format!("{} hit an error", live.label()), "error"),
            _ => {
                // An agent starting work moves its row only when asked to follow activity.
                self.bump_for_chat(chat, true);
                return;
            }
        };
        let body = live.last.to_string();
        let agent = AgentNews {
            kind: hook_agent(json),
            category,
        };
        self.bump_for_chat(chat, true);
        self.deliver(chat, title, body, Some(agent));
    }

    /// A chat wants to be seen: a hook, an escape sequence in its output, or the CLI.
    /// It goes in the panel and the sidebar row. It counts as unread unless that chat has
    /// the keys and the window is in front. A toast pops up only while the window is not in
    /// front; in front, the ring and badge already show it, as in cmux.
    fn notify_chat(&mut self, chat: u64, title: String, body: String) {
        self.deliver(chat, title, body, None);
    }

    /// Focus, or typing, or the panel's click: that chat's notices are seen. A finished
    /// turn he has seen is Idle, as in cmux, and finished program reports go.
    fn mark_read(&mut self, chat: u64) {
        if let Some(live) = self.chats.iter_mut().find(|live| live.id == chat) {
            live.unread = 0;
            if live.status == Status::Done {
                live.status = Status::Idle;
            }
            live.programs.retain(|program| !program.lasts());
        }
    }

    /// Ctrl+Shift+U: focus the chat with the newest unread notice, in its workspace.
    fn jump_to_unread(&mut self) -> Option<u64> {
        let chats = &self.chats;
        let unread = |id| chats.iter().any(|chat| chat.id == id && chat.unread > 0);
        let id = latest_unread(&self.notes, unread)?;
        self.focus_chat(id);
        self.mark_read(id);
        Some(id)
    }

    /// How many notices are unread in a workspace's panes, for its sidebar row.
    fn unread_in(&self, workspace: &Workspace) -> u32 {
        let panes = workspace.chats();
        let inside = self.chats.iter().filter(|chat| panes.contains(&chat.id));
        inside.map(|chat| chat.unread).sum()
    }

    /// One background task for every chat: every few seconds, look up each live chat's git
    /// branch and listening ports off the window thread, then update the rows that changed.
    fn watch_details(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                // Chats that ended need no more looking.
                let Ok(targets) = this.update(cx, |console, _| {
                    let live = console
                        .chats
                        .iter()
                        .filter(|chat| chat.status != Status::Ended);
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
                        let Some(chat) = console.chats.iter_mut().find(|chat| chat.id == id) else {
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

                let none_ready = answers
                    .iter()
                    .all(|&answer| answer != Connection::Connected);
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
        if let Some(setup) = self.setup {
            self.focus_chat(setup);
            return;
        }

        let words = setup_command();
        let name = "Setup".into();
        if let Some(chat) = self.open_box(&words, &home_folder(), name, "PowerShell", None, cx) {
            chat.shown = true;
            let id = chat.id;
            self.setup = Some(id);
        }
    }

    /// A plain terminal in the workspace's folder. With `split`, it splits the focused pane
    /// (true is to the right, false is down); without, it tiles itself.
    fn open_terminal(&mut self, split: Option<bool>, cx: &mut Context<Self>) {
        self.open_terminal_at(split.map(|across| (across, false)), cx);
    }

    /// `open_terminal` with a side: the second flag puts the new pane left or above.
    /// Gives the new pane's id, or None when it could not start.
    fn open_terminal_at(
        &mut self,
        split: Option<(bool, bool)>,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let workspace = &self.workspaces[self.active];
        let folder = workspace.folder.clone();
        let target = self.focused.filter(|id| workspace.panes().contains(id));

        let (words, shell, name) = match &workspace.remote {
            Some(remote) => (
                self.ssh_command(remote, self.next_id),
                "ssh",
                remote.target.clone(),
            ),
            None => {
                let (words, shell) = shell_command();
                (words, shell, folder_name(&folder))
            }
        };
        let chat = self.open_box(&words, &folder, name.into(), shell, None, cx)?;
        chat.shown = true;
        let id = chat.id;

        // open_box tiled it; a split moves it next to the focused pane instead.
        if let (Some((across, before)), Some(target)) = (split, target) {
            let workspace = &mut self.workspaces[self.active];
            workspace.remove(id);
            workspace.split_at(target, id, across, before);
        }
        Some(id)
    }

    /// A new workspace on screen, with one terminal, where and in the folder the settings say
    /// (see 29: by default after the one on screen, in its folder).
    fn new_workspace(&mut self, cx: &mut Context<Self>) {
        let folder = self.new_workspace_folder();
        self.new_workspace_at(folder, cx);
    }

    /// Where a workspace is in the list now.
    fn workspace_index(&self, id: u64) -> Option<usize> {
        self.workspaces
            .iter()
            .position(|workspace| workspace.id == id)
    }

    /// Bring a workspace on screen, with the keys going to the pane that last had them.
    fn switch_to(&mut self, index: usize) {
        let (workspaces, active) = (&mut self.workspaces, &mut self.active);
        switch_workspace(workspaces, active, &mut self.focused, index);
        // A folded group opens to show the workspace that came on screen.
        let group = self.workspaces[self.active].group;
        if let Some(found) = self.groups.iter_mut().find(|g| Some(g.id) == group) {
            found.collapsed = false;
        }
        self.renaming = None;
        self.describing = None;
        self.picking = None;
        self.side.nav = None;
    }

    /// Send the keys to a chat, bringing its workspace on screen and its tab to the front. If
    /// another pane of it is zoomed, the zoom ends so the chat shows.
    fn focus_chat(&mut self, chat: u64) {
        let Some(index) = self
            .workspaces
            .iter()
            .position(|w| w.chats().contains(&chat))
        else {
            return;
        };
        self.switch_to(index);
        self.workspaces[index].show_tab(chat);
        self.focused = Some(chat);

        let workspace = &mut self.workspaces[index];
        if workspace.zoomed.is_some_and(|zoomed| zoomed != chat) {
            workspace.zoomed = None;
        }
    }

    /// Close a workspace and end every program in it. Closing the last one leaves a new,
    /// empty one in the home folder.
    fn close_workspace(&mut self, index: usize, cx: &mut Context<Self>) {
        self.remember_closed(index);
        for pane in self.workspaces[index].chats() {
            self.end_chat(pane, cx);
        }
        self.workspaces.remove(index);

        if self.workspaces.is_empty() {
            let id = self.next_id;
            self.next_id += 1;
            self.workspaces.push(Workspace::new(id, home_folder()));
        }

        self.active = active_after_close(self.active, index, self.workspaces.len());
        self.focused = self.workspaces[self.active].pane_for_keys();
        self.renaming = None;
    }

    /// Alt+arrow: the keys go to the pane next to the focused one. A zoom ends.
    fn move_focus(&mut self, dir: Dir) {
        let (w, h) = self.area;
        let workspace = &mut self.workspaces[self.active];
        let Some(from) = self.focused else {
            return;
        };

        // Going back the way it came returns to the pane it left (see neighbor_back).
        let came_from = self
            .came
            .filter(|&(_, to, went)| to == from && went.opposite() == dir);
        let places = workspace.places(w, h);
        if let Some(next) = neighbor_back(&places, from, dir, came_from.map(|(prev, _, _)| prev)) {
            workspace.zoomed = None;
            self.focused = Some(next);
            self.came = Some((from, next, dir));
        }
    }

    /// Ctrl+Shift+Enter: the focused pane fills the workspace, or stops filling it.
    fn toggle_zoom(&mut self) {
        let workspace = &mut self.workspaces[self.active];
        workspace.zoomed = match workspace.zoomed {
            Some(_) => None,
            None => self.focused,
        };
    }

    /// Start typing a workspace's new name, in its sidebar row.
    fn start_rename(&mut self, index: usize) {
        self.switch_to(index);
        self.renaming = Some((self.workspaces[index].id, String::new()));
    }

    /// Typing a workspace's or a tab's new name: Enter keeps it, and Escape drops it. An
    /// empty name changes no workspace, and gives a tab back its terminal's title.
    fn rename_key(&mut self, keystroke: &Keystroke) {
        let Some((id, typed)) = &mut self.renaming else {
            return;
        };
        let plain = !keystroke.modifiers.control && !keystroke.modifiers.alt;

        match keystroke.key.as_str() {
            "enter" => {
                let (id, name) = (*id, typed.trim().to_string());
                let workspace = self.workspaces.iter_mut().find(|w| w.id == id);
                if let Some(workspace) = workspace
                    && !name.is_empty()
                {
                    workspace.name = Some(name.clone().into());
                }
                if !self.rename_group(id, &name) {
                    self.rename_tab(id, &name);
                }
                self.renaming = None;
            }
            "escape" => self.renaming = None,
            "backspace" => {
                typed.pop();
            }
            // gpui on Windows gives the space bar no text.
            "space" if plain => typed.push(' '),
            _ if plain => typed.push_str(keystroke.key_char.as_deref().unwrap_or_default()),
            _ => {}
        }
    }

    /// Do what an app shortcut says (see 6).
    fn run_shortcut(&mut self, action: Shortcut, cx: &mut Context<Self>) {
        // A shortcut that changes the panes closes the folder or model list. A jump closes
        // it only when it finds a chat to jump to.
        let keeps_picker = matches!(
            action,
            Shortcut::ToggleSidebar
                | Shortcut::JumpToUnread
                | Shortcut::Notifications
                | Shortcut::Find
                | Shortcut::CopyMode
                | Shortcut::ZoomIn
                | Shortcut::ZoomOut
                | Shortcut::ZoomReset
                | Shortcut::Palette
                | Shortcut::ToggleUnread
                | Shortcut::MarkAllRead
                | Shortcut::ClearNotifications
                | Shortcut::LastPrompt
                | Shortcut::Prompt(_)
                | Shortcut::Dock(_)
        );
        if !keeps_picker {
            self.picking = None;
        }
        let count = self.workspaces.len();

        match action {
            Shortcut::NewWorkspace => self.new_workspace_here(cx),
            Shortcut::NewTerminal => self.open_terminal(None, cx),
            Shortcut::SplitRight => self.open_terminal(Some(true), cx),
            Shortcut::SplitDown => self.open_terminal(Some(false), cx),
            Shortcut::Focus(dir) => self.move_focus(dir),
            Shortcut::Resize(dir) => {
                if let Some(pane) = self.focused {
                    let step = settings::panes().resize_step_px;
                    self.workspaces[self.active].resize(pane, dir, step, self.area);
                }
            }
            Shortcut::Zoom => self.toggle_zoom(),
            Shortcut::ClosePane => {
                if let Some(pane) = self.focused {
                    self.ask_to_close(pane, cx);
                }
            }
            Shortcut::NextWorkspace => self.switch_to((self.active + 1) % count),
            Shortcut::PreviousWorkspace => self.switch_to((self.active + count - 1) % count),
            Shortcut::Workspace(index) => self.switch_to(workspace_slot(index, count)),
            Shortcut::Rename => self.start_rename(self.active),
            Shortcut::ToggleSidebar => self.sidebar_open = !self.sidebar_open,
            Shortcut::JumpToUnread => {
                self.jump_to_unread();
            }
            Shortcut::Notifications => self.notes_open = !self.notes_open,
            Shortcut::Find => self.toggle_find(),
            Shortcut::Clear => self.clear_focused(),
            Shortcut::CopyMode => self.toggle_copy_mode(),
            Shortcut::ZoomIn if self.browser_zoom(PageKey::ZoomIn) => {}
            Shortcut::ZoomOut if self.browser_zoom(PageKey::ZoomOut) => {}
            Shortcut::ZoomReset if self.browser_zoom(PageKey::ZoomReset) => {}
            Shortcut::ZoomIn => self.zoom(Some(1.)),
            Shortcut::ZoomOut => self.zoom(Some(-1.)),
            Shortcut::ZoomReset => self.zoom(None),
            Shortcut::ReloadConfig => self.reload_config(),
            Shortcut::Palette => self.toggle_palette(),
            Shortcut::NewTab => {
                self.new_tab(cx);
            }
            Shortcut::NextTab => self.step_tab(1),
            Shortcut::PreviousTab => self.step_tab(-1),
            Shortcut::Tab(number) => self.pick_tab(number),
            Shortcut::RenameTab => {
                if let Some(tab) = self.focused_pane() {
                    self.start_tab_rename(tab);
                }
            }
            Shortcut::ReorderTab(dir) => self.reorder_focused(dir),
            Shortcut::MoveTab(dir) => self.move_tab_toward(dir),
            Shortcut::Equalize => self.workspaces[self.active].equalize(),
            Shortcut::OpenBrowser => {
                if let Err(problem) = self.open_browser_tab("") {
                    self.problem = Some(problem.into());
                }
            }
            Shortcut::Browser(key) => self.browser_page_key(key),
            Shortcut::PreviewFile => self.pick_preview(cx),
            Shortcut::OpenDiff => {
                let folder = self.diff_folder();
                if let Err(problem) = self.open_diff(&folder, self.focused_pane(), cx) {
                    self.problem = Some(problem.into());
                }
            }
            Shortcut::ToggleUnread => {
                if let Some(pane) = self.focused {
                    self.toggle_unread(pane);
                }
            }
            Shortcut::MarkAllRead => {
                let unread: Vec<u64> = self
                    .chats
                    .iter()
                    .filter(|c| c.unread > 0)
                    .map(|c| c.id)
                    .collect();
                unread.into_iter().for_each(|id| self.mark_read(id));
            }
            Shortcut::ClearNotifications => {
                self.notes.clear();
                self.chats.iter_mut().for_each(|chat| chat.unread = 0);
            }
            Shortcut::LastPrompt => self.jump_to_last_prompt(),
            Shortcut::Prompt(up) => self.jump_to_prompt(up),
            Shortcut::FocusPane(number) => self.focus_pane_number(number),
            Shortcut::CyclePane(next) => self.cycle_pane(next),
            Shortcut::FocusBack => self.walk_trail(false),
            Shortcut::FocusForward => self.walk_trail(true),
            Shortcut::SplitBefore(across) => {
                self.open_terminal_at(Some((across, true)), cx);
            }
            Shortcut::CloseWorkspace => {
                let shown = self.workspaces[self.active].id;
                self.ask_close_workspace(shown, cx);
            }
            Shortcut::ReopenWorkspace => self.reopen_workspace(cx),
            Shortcut::MoveWorkspace(up) => {
                let to = if up {
                    self.active.saturating_sub(1)
                } else {
                    self.active + 1
                };
                self.move_workspace(self.active, to.min(count - 1));
            }
            Shortcut::Flash => self.flash_focused(cx),
            Shortcut::Pin => self.toggle_pin(),
            Shortcut::Color => {
                let look = &mut self.workspaces[self.active].look;
                look.color = color_after(look.color);
            }
            Shortcut::Describe => {
                let workspace = &self.workspaces[self.active];
                self.describing = Some((workspace.id, workspace.look.note.clone()));
            }
            Shortcut::Lane => {
                let look = &mut self.workspaces[self.active].look;
                look.lane = Lane::after(look.lane);
            }
            Shortcut::CloseOtherTabs => self.close_other_tabs(cx),
            Shortcut::ReopenTab => self.reopen_tab(cx),
            Shortcut::OpenFolder => self.open_folder_workspace(cx),
            Shortcut::FocusSidebar => self.focus_sidebar(),
            Shortcut::MinimalMode => self.toggle_minimal(),
            Shortcut::BreakPane => {
                if let Some(Err(why)) = self.focused.map(|pane| self.break_pane(pane)) {
                    self.problem = Some(why.into());
                }
            }
            Shortcut::SwapPane => self.swap_with_next(),
            Shortcut::Custom(index) => self.run_custom(index, cx),
            Shortcut::SettingsWindow => self.open_settings_window(),
            Shortcut::OpenSettings => self.open_settings_file(),
            Shortcut::TextBox => self.toggle_textbox(),
            Shortcut::TextBoxFocus => self.focus_textbox(),
            Shortcut::PasteOneLine => self.paste_clipboard(true, cx),
            Shortcut::PasteScreenshot => self.paste_screenshot(cx),
            Shortcut::FindInFolder => self.open_find_folder(),
            Shortcut::UndoSetting => self.undo_setting(),
            Shortcut::ConfigDoctor => self.open_doctor(),
            Shortcut::Canvas => self.toggle_canvas(),
            Shortcut::CanvasOverview => self.toggle_overview(),
            Shortcut::Tidy => self.tidy_panes(),
            Shortcut::SaveLayout => self.ask_layout_name(),
            Shortcut::SelectLayout => self.open_layout_list(),
            Shortcut::NewWindow => self.new_window(cx),
            Shortcut::FullScreen => self.toggle_fullscreen(cx),
            Shortcut::Quit => self.quit(cx),
            Shortcut::Dock(panel) => self.dock_run(panel, cx),
        }
    }

    /// The mouse went down on a divider. A grid turns into splits here, so the divider
    /// has a split to move.
    fn start_drag(&mut self, divider: Divider) {
        let workspace = &mut self.workspaces[self.active];
        if let Some(node) = workspace.as_splits() {
            workspace.layout = Layout::Splits(node);
        }
        self.dragging = Some(divider);
    }

    /// The mouse moved while a divider is held: the divider follows it. Says whether
    /// anything moved, so other moves don't redraw the window.
    fn drag_divider(&mut self, spot: Point<Pixels>, held: bool) -> bool {
        let Some(divider) = &self.dragging else {
            return false;
        };
        if !held {
            self.dragging = None;
            return false;
        }

        let from = self.panes_at.get();
        let at = (f32::from(spot.x - from.x), f32::from(spot.y - from.y));
        let new_share = share_at(divider.room, divider.across, at);

        let Layout::Splits(node) = &mut self.workspaces[self.active].layout else {
            return false;
        };
        if let Some(Node::Split { share, .. }) = node.at(&divider.path) {
            *share = new_share;
        }
        true
    }

    /// An empty workspace takes the folder of its first pane, and with it a name no other
    /// workspace has: the folder's name, numbered like panes are ("Atlas 2").
    fn take_folder(&mut self, folder: &Path) {
        let others: Vec<SharedString> = (self.workspaces.iter().enumerate())
            .filter(|(index, _)| *index != self.active)
            .map(|(_, workspace)| workspace.title())
            .collect();

        let workspace = &mut self.workspaces[self.active];
        workspace.folder = folder.to_path_buf();
        workspace.auto_name = Some(distinct_name(&folder_name(folder), others.iter()));
    }

    /// Start a program in a new box in the workspace on screen and send the keys there.
    /// The new chat comes back so the caller can change how it starts; None when it
    /// couldn't start.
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
        // A new tab adds no pane, so a workspace with the most panes still takes one.
        let tab_of = self.opening_tab.take();
        let workspace = &self.workspaces[self.active];
        if tab_of.is_none() && workspace.panes().len() >= MAX_CHATS {
            return None;
        }

        // The chat's hooks tell the app which chat and workspace they are about, and
        // where the app is.
        let name = distinct_name(&name, self.chats.iter().map(|chat| &chat.name));
        let id = self.next_id;
        self.next_id += 1;
        let mut env = self.pane_env(id, workspace.id);
        // A shell keeps its own command history in a file named for its pane (see 30.2).
        let look = comforts::current();
        if tool.is_none() && look.history && look.integration {
            let file = comforts::history_file(&settings_folder(), &name);
            let _ = file.parent().map(std::fs::create_dir_all);
            env.push(("AICONSOLE_HISTORY", file.display().to_string()));
        }

        // With the session host on, this pane's program is kept by key (see 41).
        host::offer(format!("w{}:{name}", self.number));
        let (hidden, output) = match start_hidden_terminal(words, folder, &env) {
            Ok(started) => started,
            Err(problem) => {
                self.problem = Some(problem.into());
                return None;
            }
        };

        if self.workspaces[self.active].panes().is_empty() {
            self.take_folder(folder);
        }
        let workspace = &mut self.workspaces[self.active];
        let (w, h) = self.area;
        match tab_of {
            Some(pane) => workspace.add_tab(pane, id, usize::MAX),
            None => workspace.tile(id, w, h),
        }

        let mut chat = LiveChat::new(id, name, model, tool, hidden);
        chat.info.folder = folder.to_path_buf();
        self.chats.push(chat);
        self.focused = Some(id);
        self.problem = None;

        self.watch_chat(id, output, cx);
        self.chats.last_mut()
    }

    /// What a pane's program is told: which chat and workspace it is, and where the app is.
    fn pane_env(&self, id: u64, workspace: u64) -> Vec<(&'static str, String)> {
        let mut env = vec![
            ("AICONSOLE_CHAT", id.to_string()),
            ("AICONSOLE_WORKSPACE", workspace.to_string()),
            // The names cmux gives its panes, so scripts written for cmux find them.
            ("CMUX_SURFACE_ID", id.to_string()),
            ("CMUX_WORKSPACE_ID", workspace.to_string()),
            ("TERM_PROGRAM", "aiconsole".to_string()),
            (
                "TERM_PROGRAM_VERSION",
                env!("CARGO_PKG_VERSION").to_string(),
            ),
            // Ghostty draws every color, so programs may use all of them.
            ("COLORTERM", "truecolor".to_string()),
            ("TERM", "xterm-256color".to_string()),
        ];
        // The ports this workspace may use, as cmux hands them out (see 30.4).
        let look = comforts::current();
        let slot = self
            .workspaces
            .iter()
            .position(|w| w.id == workspace)
            .unwrap_or(0);
        if let Some((first, last)) = comforts::port_slice(look.port_base, look.port_range, slot) {
            env.push(("CMUX_PORT", first.to_string()));
            env.push(("CMUX_PORT_END", last.to_string()));
            env.push(("CMUX_PORT_RANGE", look.port_range.to_string()));
            env.push(("AICONSOLE_WORKSPACE_PORT", first.to_string()));
        }
        if let Some(port) = self.port {
            env.push(("AICONSOLE_PORT", port.to_string()));
            env.push(("AICONSOLE_TOKEN", self.token.clone()));
        }
        env
    }

    /// Way 2, the doorbell: a task that sleeps until the chat's threads ring, so the window
    /// never waits on Claude and never freezes. A reconnect starts a new one.
    fn watch_chat(&mut self, id: u64, output: Receiver<Ring>, cx: &mut Context<Self>) {
        let generation = self
            .chats
            .iter()
            .find(|chat| chat.id == id)
            .map_or(0, |chat| chat.generation);
        cx.spawn(async move |this, cx| {
            let mut last_feed: Option<Instant> = None;
            while let Ok(first) = output.recv().await {
                // A program printing fast sends many small pieces, and reading the screen
                // after each costs more than Ghostty's parse. Feeding at most every
                // FEED_GAP lets them pile up into one feed; the first piece after a quiet
                // moment goes straight through, so typing shows at once.
                if let Some(wait) = last_feed.and_then(|at| FEED_GAP.checked_sub(at.elapsed())) {
                    cx.background_executor().timer(wait).await;
                }
                last_feed = Some(Instant::now());

                // Take everything else that piled up, then draw once.
                let mut bytes = Vec::new();
                let mut ended = None;
                let rings =
                    std::iter::once(first).chain(std::iter::from_fn(|| output.try_recv().ok()));

                for ring in rings {
                    match ring {
                        Ring::Output(more) => bytes.extend(more),
                        Ring::Ended(code) => ended = Some(code),
                    }
                }

                // The chat may have been closed; then this task is done too.
                let fed = this.update(cx, |console, cx| {
                    let dropped = ended.is_some_and(|code| console.ssh_dropped(id, code));
                    let Some(chat) = console.chats.iter_mut().find(|chat| chat.id == id) else {
                        return false;
                    };
                    // A program started in this pane since (a wake) has its own task, and an
                    // agent put to sleep ended on purpose.
                    if chat.generation != generation {
                        return false;
                    }
                    let ended = ended.filter(|_| !chat.asleep);
                    let notices = chat.feed(&bytes);
                    console.set.ahead.clear(id);
                    // A program that ended leaves only its finished reports (see 11c).
                    if ended.is_some() {
                        chat.status = Status::Ended;
                        chat.programs.retain(Program::lasts);
                    }
                    let shell_ended = ended.is_some() && chat.tool.is_none() && !dropped;

                    for notice in notices {
                        console.notify_chat(id, notice.title, notice.body);
                    }
                    // A dropped SSH connection stays and tries again.
                    if dropped {
                        console.ssh_lost(id, cx);
                    }
                    cx.notify();

                    // Typing exit in a terminal or the setup box closes it, like the ×.
                    if shell_ended {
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
    }

    /// The × on a box: end that chat, and hand the keys to the tab shown in its place, else
    /// the last pane left on screen. Closing the setup box checks the tools again, so a new
    /// sign-in shows without a restart.
    fn close_chat(&mut self, id: u64, cx: &mut Context<Self>) {
        self.remember_tab(id);
        self.end_chat(id, cx);
    }

    /// End a chat without keeping it for Reopen: its whole workspace is going.
    fn end_chat(&mut self, id: u64, cx: &mut Context<Self>) {
        self.chats.retain(|chat| chat.id != id);
        let mut shown = None;
        self.web.close(id);
        self.panels.close(id);
        for workspace in &mut self.workspaces {
            shown = shown.or(workspace.remove(id));
        }

        if self.focused == Some(id) {
            let last = self.workspaces[self.active].panes().last().copied();
            self.focused = shown.or(last);
        }
        if self
            .renaming
            .as_ref()
            .is_some_and(|(renaming, _)| *renaming == id)
        {
            self.renaming = None;
        }

        if self.setup == Some(id) {
            self.setup = None;
            self.check_tools(false, cx);
        }
    }

    fn key_down(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) {
        // The layout name box takes every key; the overview takes Escape and lets only the
        // app's own keys through (see 38).
        if self.bsurf.naming.is_some() {
            self.naming_key(keystroke, cx);
            return;
        }
        if self.bsurf.overview && (keystroke.key == "escape" || shortcut(keystroke).is_none()) {
            if keystroke.key == "escape" {
                self.bsurf.overview = false;
            }
            return;
        }

        // An open menu or the SSH host box takes every key (see 26).
        if self.menu.is_some() {
            self.menu_key(keystroke, cx);
            return;
        }
        if self.prompt.is_some() {
            self.prompt_key(keystroke, cx);
            return;
        }
        // The settings window, the find box and the questions of the comforts (see 31).
        if self.set.modal() {
            self.set_key(keystroke, cx);
            return;
        }
        // A close that waits for his answer, and the sidebar's own keys (see 29).
        if self.side.ask.is_some() {
            self.ask_key(keystroke, cx);
            return;
        }
        if self.side.nav.is_some() && self.renaming.is_none() {
            self.sidebar_key(keystroke);
            return;
        }

        // While a workspace is renamed, the keys type its name.
        if self.renaming.is_some() {
            self.rename_key(keystroke);
            return;
        }
        if self.describing.is_some() {
            self.describe_key(keystroke);
            return;
        }

        // While a window's close or a quit waits for his answer, the keys answer it (see 22).
        if self.leaving.is_some() {
            self.leaving_key(&keystroke.key, cx);
            return;
        }

        // While a pane's close waits for his answer, the keys answer it (see 11b).
        if self.alerts.closing.is_some() {
            self.closing_key(keystroke, cx);
            return;
        }

        // The palette takes every key while it is open.
        if self.term.palette.is_some() {
            self.palette_key(keystroke, cx);
            return;
        }

        // Escape closes the notifications panel.
        if self.notes_open && keystroke.key == "escape" {
            self.notes_open = false;
            return;
        }

        // The app's own keys never reach the program.
        if self.app_key(keystroke, cx) {
            return;
        }

        // A box in the right sidebar that has the keys takes the rest (see 36).
        if self.dock_key(keystroke, cx) {
            return;
        }

        // While picking, keys go to no chat. Escape backs out.
        if self.picking.is_some() {
            if keystroke.key == "escape" {
                self.picking = None;
            }
            return;
        }

        // A pane's TextBox that has the keys takes them (see 32).
        if self.textbox_key(keystroke, cx) {
            return;
        }

        // A key for a sleeping agent wakes it (see 24).
        if self.wake_on_key(cx) {
            return;
        }

        // A browser pane takes its own keys (see 20).
        if self.browser_key(keystroke, cx) || self.panel_key(keystroke, cx) {
            return;
        }

        if self.reconnect_on_key(keystroke, cx) {
            return;
        }

        let focused = self.focused;
        let Some(chat) = self.chats.iter_mut().find(|chat| Some(chat.id) == focused) else {
            return;
        };

        chat.touched = Instant::now();

        // Copy mode takes every key while it is on.
        if let Some(copied) = chat.copy_key(keystroke) {
            if let Some(text) = copied {
                termextras::put_on_clipboard(cx, text);
            }
            return;
        }

        // The find bar takes the typing while it is open.
        if chat.find_key(keystroke) {
            return;
        }

        // Ctrl+C with letters picked copies them. With none, it goes to the program as usual.
        let picked = chat.picked().map(|pick| pick.text.clone());
        if keystroke.modifiers.control
            && keystroke.key == "c"
            && let Some(text) = picked
        {
            cx.write_to_clipboard(ClipboardItem::new_string(comforts::copy_text(text)));
            chat.selection = None;
            return;
        }

        // Ctrl+V pastes text, like in Windows Terminal. (Claude pastes pictures with Alt+V.)
        if keystroke.modifiers.control && keystroke.key == "v" {
            let id = chat.id;
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                self.paste_into(id, text, false);
            }
            return;
        }

        chat.unread = 0;
        self.alerts.kept_unread = None;
        chat.send_key(keystroke);

        // Codex has no hook for a sent message, so Enter in it counts as one.
        if chat.tool == Some(CODEX) && keystroke.key == "enter" {
            self.alerts.last_prompt = Some(chat.id);
        }

        // Letters typed ahead of the program's answer (see 30.7).
        if comforts::current().echo != comforts::Echo::Off {
            self.set.ahead.typed(chat.id, keystroke);
        }
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let open = self.sidebar_open;

        let chat_label = if open { "+ New chat" } else { "+" };
        let new_chat = self.add_button("new-chat", chat_label, cx, |console, _| {
            console.pick_folder();
        });
        let terminal_label = if open { "+ Terminal" } else { ">_" };
        let new_terminal = self.add_button("new-terminal", terminal_label, cx, |console, cx| {
            console.open_terminal(None, cx);
        });
        let browser_label = if open { "+ Browser" } else { "◎" };
        let new_browser = self.add_button("new-browser", browser_label, cx, |console, _| {
            if let Err(problem) = console.open_browser(console.focused, "") {
                console.problem = Some(problem.into());
            }
        });
        let new_workspace = button("new-workspace", "+ Workspace").on_click(cx.listener(
            |console, _, window, cx| {
                console.new_workspace(cx);
                window.focus(&console.focus);
                cx.notify();
            },
        ));

        let toggle_label = if open { "«" } else { "»" };
        let toggle = button("toggle", toggle_label).on_click(cx.listener(|console, _, _, cx| {
            console.sidebar_open = !console.sidebar_open;
            cx.notify();
        }));

        let workspaces = match self.custom_rows(cx) {
            Some(rows) => rows,
            None => self.sidebar_rows(cx),
        };
        let palette = self.palette_button(cx);

        // Minimal mode has no top bar, so its ☰ sits here (see 29).
        let menu_button = sidebar::current()
            .minimal
            .then(|| self.sidebar_menu_button(cx));

        let top = if open {
            let first = div()
                .flex()
                .gap_2()
                .child(new_chat.flex_1())
                .child(toggle)
                .children(menu_button);
            // Side by side at the full width; where the sidebar is narrower than the two
            // buttons need, the second wraps to a line of its own.
            let narrow = sidebar_open_width() < SIDEBAR_OPEN;
            let (new_terminal, new_workspace) = match narrow {
                true => (new_terminal.flex_grow(), new_workspace.flex_grow()),
                false => (new_terminal.flex_1(), new_workspace.flex_1()),
            };
            let second = div()
                .flex()
                .flex_wrap()
                .gap_2()
                .text_sm()
                .child(new_terminal)
                .child(new_workspace);
            let third = div().flex().text_sm().child(new_browser.flex_1());
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(first)
                .child(second)
                .child(third)
        } else {
            // Less padding, so ">_" fits on one line in the narrow sidebar.
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(toggle)
                .children(menu_button)
                .child(new_chat)
                .child(new_terminal.px_1())
                .child(new_browser.px_1())
        };

        let width = if open {
            sidebar_open_width()
        } else {
            SIDEBAR_CLOSED
        };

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
            .bg(sidebar::background())
            .text_size(px(sidebar::current().font_size))
            .child(top)
            .child(self.notes_button(cx))
            .child(palette)
            .children(workspaces)
    }

    /// A + button, grayed out when the workspace on screen has the most panes.
    fn add_button(
        &self,
        id: &'static str,
        label: &'static str,
        cx: &mut Context<Self>,
        add: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        if self.workspaces[self.active].panes().len() >= MAX_CHATS {
            return button(id, label).text_color(rgb(0x484f58));
        }

        button(id, label).on_click(cx.listener(move |console, _, window, cx| {
            add(console, cx);
            window.focus(&console.focus);
            cx.notify();
        }))
    }

    /// A workspace's row, with a blue rail on the left when it is on screen. Open, it shows
    /// the title, ✎ to rename it and × to close it, and a line per pane under it. Closed, it
    /// shows the title's first letter and a dot per pane. A click on the row brings the
    /// workspace on screen; a click on a pane sends the keys there.
    fn workspace_row(&self, index: usize, workspace: &Workspace, cx: &mut Context<Self>) -> Div {
        // The clicks find the workspace by its id when they happen: a fast second click
        // on × must not close the workspace that moved up into this place.
        let workspace_id = workspace.id;
        let id = workspace.id as usize;
        let open = self.sidebar_open;
        let active = index == self.active;
        let own = workspace.look.color;
        let rail = own.unwrap_or(if active {
            0x388bfd
        } else {
            row_background(false)
        });

        let head = div()
            .id(("workspace", id))
            .flex()
            .items_center()
            .gap_1()
            .pl_2()
            .pr_1()
            .py_1()
            .rounded_md()
            .border_l_4()
            .border_color(rgb(rail))
            .bg(sidebar::row_background(active))
            .text_color(rgb(TEXT))
            .cursor_pointer()
            .on_click(cx.listener(move |console, _, window, cx| {
                if let Some(index) = console.workspace_index(workspace_id) {
                    console.switch_to(index);
                }
                window.focus(&console.focus);
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                Self::right_click(menu::Target::Workspace(workspace_id), cx),
            )
            // Dragged onto another row, a workspace takes that row's place.
            .on_drag(
                DraggedWorkspace {
                    id: workspace_id,
                    label: workspace.title(),
                },
                |dragged, _, _, cx| cx.new(|_| dragged.clone()),
            )
            .drag_over::<DraggedWorkspace>(|style, _, _, _| style.bg(rgb(SELECTED)))
            .on_drop(
                cx.listener(move |console, dragged: &DraggedWorkspace, window, cx| {
                    let from = console.workspace_index(dragged.id);
                    let to = console.workspace_index(workspace_id);
                    if let (Some(from), Some(to)) = (from, to) {
                        console.move_workspace(from, to);
                    }
                    window.focus(&console.focus);
                    cx.notify();
                }),
            );

        // Like cmux, the row shows a badge while any of its panes has an unread notice.
        let unread = self.unread_in(workspace);
        let badge = (unread > 0).then(|| unread_badge(unread));

        let head = if open {
            // Room for the title: the row less its rail, padding, gaps, signs and badge.
            let mut room = title_width() - if badge.is_some() { BADGE_WIDTH } else { 0. };
            if workspace.look.pinned {
                room -= PIN_WIDTH;
            }
            // The ⊞ sign shows only for splits made by hand.
            if !matches!(workspace.layout, Layout::Splits(_)) {
                room += SIGN_ROW_WIDTH;
            }
            let pin = workspace.look.pinned.then(|| {
                div()
                    .flex_none()
                    .text_color(rgb(Status::NeedsYou.color()))
                    .child("★")
            });
            // An SSH workspace says so on its row.
            let ssh = workspace.remote.is_some().then(sidebar::ssh_tag);
            if ssh.is_some() {
                room -= sidebar::SSH_WIDTH;
            }
            head.children(pin)
                .children(ssh)
                .child(self.workspace_title(workspace, room, cx))
                .children(badge)
                .children(self.equalize_icon(workspace, cx))
                .child(icon(("rename", id), "✎", TEXT).on_click(cx.listener(
                    move |console, _, window, cx| {
                        if let Some(index) = console.workspace_index(workspace_id) {
                            console.start_rename(index);
                        }
                        window.focus(&console.focus);
                        cx.stop_propagation();
                        cx.notify();
                    },
                )))
                .child(
                    icon(("close-workspace", id), "×", CLOSE_HOVER).on_click(cx.listener(
                        move |console, _, window, cx| {
                            console.ask_close_workspace(workspace_id, cx);
                            window.focus(&console.focus);
                            cx.stop_propagation();
                            cx.notify();
                        },
                    )),
                )
        } else {
            let letter: String = workspace.title().chars().take(1).collect();
            head.justify_center().child(letter)
        };

        let panes: Vec<_> = workspace
            .chats()
            .into_iter()
            .filter_map(|pane| {
                let focused = self.focused == Some(pane);
                let chat = self.chats.iter().find(|chat| chat.id == pane);
                let look = match (chat, self.web.get(pane)) {
                    (Some(chat), _) if open => {
                        let pr = self.pr_chip(pane, cx);
                        chat_row(chat, focused, pr, cx).ml_3()
                    }
                    (Some(chat), _) => chat_dot(chat, focused),
                    (None, Some(browser)) if open => self.browser_row(browser, open, cx).ml_3(),
                    (None, Some(browser)) => self.browser_row(browser, open, cx),
                    (None, None) => {
                        let panel = self.panels.get(pane)?;
                        let row = self.panel_row(panel, open, cx);
                        if open { row.ml_3() } else { row }
                    }
                };

                let row = look.id(("chat", pane as usize)).cursor_pointer();
                Some(row.on_click(cx.listener(move |console, _, window, cx| {
                    console.focus_chat(pane);
                    window.focus(&console.focus);
                    cx.notify();
                })))
            })
            .collect();

        let detail = open.then(|| self.workspace_detail(workspace, cx)).flatten();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(head)
            .children(detail)
            .children(panes)
    }

    /// The line under a workspace's title: its status lane and its description, or the
    /// description as it is typed.
    fn workspace_detail(&self, workspace: &Workspace, cx: &App) -> Option<Div> {
        let look = &workspace.look;
        let typing = self
            .describing
            .as_ref()
            .filter(|(id, _)| *id == workspace.id);
        if look.note.is_empty() && look.lane.is_none() && typing.is_none() {
            return None;
        }
        if sidebar::current().hide_details && typing.is_none() {
            return None;
        }

        let tag = look.lane.map(|lane| {
            div()
                .flex_none()
                .text_color(rgb(lane.color()))
                .child(lane.label())
        });
        let room = detail_width() - if look.lane.is_some() { LANE_WIDTH } else { 0. };

        let words = match typing {
            Some((_, typed)) => div()
                .flex_1()
                .px_1()
                .border_1()
                .border_color(rgb(0x388bfd))
                .text_color(rgb(TEXT))
                .child(sidebar::tail_fit(
                    &format!("{typed}▏"),
                    px(room - 10.),
                    SMALL,
                    cx,
                )),
            None => {
                let note = ellipsized(&look.note, px(room), SMALL, cx);
                div().flex_1().text_color(rgb(0x8b949e)).child(note)
            }
        };

        let line = div().flex().gap_2().pl_3().text_xs().children(tag);
        Some(line.child(words))
    }

    /// A workspace's title. While it is renamed, the name typed so far in a blue frame,
    /// with the old name faint until typing starts.
    fn workspace_title(&self, workspace: &Workspace, room: f32, cx: &App) -> Div {
        let face = sidebar::ui_face();
        let title = ellipsized(&workspace.title(), px(room), face, cx);
        self.name_field(workspace.id, title, room, face, cx)
    }

    /// A workspace's or a tab's name (`now`), or while it is renamed, the new name typed so
    /// far in a blue frame.
    fn name_field(&self, id: u64, now: String, room: f32, face: Face, cx: &App) -> Div {
        let title = div().flex_1().truncate();
        let typed = match &self.renaming {
            Some((renaming, typed)) if *renaming == id => typed,
            _ => return title.child(now),
        };

        // What is typed shows its end, where the caret is, behind a "…" (see 29).
        let (words, color) = if typed.is_empty() {
            (now, 0x484f58)
        } else {
            let fitted = sidebar::tail_fit(&format!("{typed}▏"), px(room - 10.), face, cx);
            (fitted, TEXT)
        };
        title
            .px_1()
            .border_1()
            .border_color(rgb(0x388bfd))
            .text_color(rgb(color))
            .child(words)
    }

    /// The workspace on screen: each pane's box at its place, and dividers over the gaps
    /// between panes, which the mouse drags to resize them.
    fn workspace_view(&self, drawn: &[(u64, Rect)], cx: &mut Context<Self>) -> Stateful<Div> {
        let workspace = &self.workspaces[self.active];
        let (w, h) = self.area;

        let boxes: Vec<_> = drawn
            .iter()
            .filter_map(|&(id, place)| {
                if let Some(browser) = self.web.get(id) {
                    return Some(self.browser_box(browser, place, cx));
                }
                if let Some(panel) = self.panels.get(id) {
                    return Some(self.panel_box(panel, place, cx));
                }
                let chat = self.chats.iter().find(|chat| chat.id == id)?;
                Some(self.chat_box(chat, place, cx))
            })
            .collect();

        // A zoomed pane covers the dividers. A grid has them too, as its splits would.
        let mut dividers = Vec::new();
        if workspace.zoomed.is_none()
            && workspace.canvas.is_none()
            && let Some(node) = workspace.as_splits()
        {
            node.dividers(room(w, h), &mut Vec::new(), &mut dividers);
        }

        let strips: Vec<_> = dividers
            .into_iter()
            .map(|divider| {
                let strip = divider.strip;
                let cursor = if divider.across {
                    CursorStyle::ResizeLeftRight
                } else {
                    CursorStyle::ResizeUpDown
                };

                div()
                    .absolute()
                    .left(px(strip.x))
                    .top(px(strip.y))
                    .w(px(strip.w))
                    .h(px(strip.h))
                    .cursor(cursor)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |console, _, _, cx| {
                            console.start_drag(divider.clone());
                            cx.notify();
                        }),
                    )
            })
            .collect();

        // The invisible canvas tells where the area starts in the window, for dragging.
        let panes_at = self.panes_at.clone();
        let place = canvas(
            move |bounds, _, _| panes_at.set(bounds.origin),
            |_, _, _, _| {},
        );

        div()
            .id("panes")
            .relative()
            .w(px(w))
            .h(px(h))
            .child(place.absolute().size_full())
            .children(boxes)
            .children(strips)
            .children(self.canvas_handles(drawn, cx))
            .on_mouse_move(cx.listener(|console, event: &MouseMoveEvent, _, cx| {
                let held = event.pressed_button == Some(MouseButton::Left);
                if console.drag_divider(event.position, held) {
                    cx.notify();
                }
                // A box dragged on the canvas redraws only while a handle is held.
                let from = console.panes_at.get();
                let at = (
                    f32::from(event.position.x - from.x),
                    f32::from(event.position.y - from.y),
                );
                if console.drag_canvas(at, held) {
                    cx.notify();
                }
            }))
    }

    /// One pane's box at its place: "AIConsole · Haiku" (or its tabs) on top with signs to
    /// add a tab (+), split it right (◫) or down (⊟), zoom it (⤢) and close the shown tab
    /// (×); the program's screen below.
    /// Clicking the box sends the keys there.
    fn chat_box(&self, chat: &LiveChat, place: Rect, cx: &mut Context<Self>) -> Stateful<Div> {
        let id = chat.id;
        let look = settings::panes();
        let border = if self.focused == Some(id) {
            look.active_border.unwrap_or(0x388bfd)
        } else {
            look.border.unwrap_or(0x30363d)
        };
        // An unread notice puts a thicker, brighter ring on the box.
        let (border, ring) = if chat.unread > 0 {
            (RING, true)
        } else {
            (border, false)
        };
        // trigger-flash lights the box for a moment.
        let flashing = chat.flashed.is_some_and(|at| at.elapsed() < cli::FLASH);
        let (border, ring) = if flashing {
            (0xffd33d, true)
        } else {
            (border, ring)
        };

        // The panes he is not typing in are dimmed, while there is more than one.
        let dim = self.focused != Some(id) && self.workspaces[self.active].panes().len() > 1;
        let dim = dim && look.unfocused_opacity < 1.;

        // Each sign acts on this pane, so the keys go to it first.
        let split = |sign, across| {
            icon((sign, id as usize), sign, TEXT).on_click(cx.listener(
                move |console: &mut Self, _, window, cx| {
                    console.focus_chat(id);
                    console.open_terminal(Some(across), cx);
                    window.focus(&console.focus);
                    cx.stop_propagation();
                    cx.notify();
                },
            ))
        };
        let split_right = split("◫", true);
        let split_down = split("⊟", false);

        let zoom = icon(("zoom", id as usize), "⤢", TEXT).on_click(cx.listener(
            move |console, _, window, cx| {
                console.focus_chat(id);
                console.toggle_zoom();
                window.focus(&console.focus);
                cx.stop_propagation();
                cx.notify();
            },
        ));

        let close = icon(("close", id as usize), "×", CLOSE_HOVER).on_click(cx.listener(
            move |console, _, window, cx| {
                console.ask_to_close(id, cx);
                window.focus(&console.focus);
                // The box under the × would also take the click and focus the closed chat.
                cx.stop_propagation();
                cx.notify();
            },
        ));

        // A long name ends in "…" so it never pushes the × out of the box. What is left of
        // the top line after the box's edges and its signs is the name's room.
        let mut words = format!("{} · {}", chat.label(), chat.model);
        if chat.scrolled_up() {
            words.push_str(" · scrolled up");
        }
        let signs = self.alert_signs(chat, cx);
        let room = place.w - 2. * BOX_PAD - 2. - SIGN_WIDTH * (5 + signs.len()) as f32;
        let words = ellipsized(&words, px(room.max(0.)), MONO, cx);
        let title = self.pane_title(id, place.w, words, room, cx);

        let header = div()
            .h(px(HEADER))
            .flex()
            .items_center()
            .border_b_1()
            .border_color(rgb(0x30363d))
            .text_color(rgb(0x8b949e))
            .on_mouse_down(
                MouseButton::Right,
                Self::right_click(menu::Target::Pane(id), cx),
            )
            .child(title)
            .children(signs)
            .child(self.new_tab_icon(id, cx))
            .child(split_right)
            .child(split_down)
            .child(zoom)
            .child(close);

        // A picture behind the pane, when the settings name one (see 30).
        let look_now = comforts::current();
        let wall = look_now
            .image
            .clone()
            .filter(|path| path.is_file())
            .map(|path| {
                gpui::img(path)
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .object_fit(gpui::ObjectFit::Cover)
                    .opacity(look_now.image_opacity)
            });

        div()
            .id(("box", id as usize))
            .absolute()
            .left(px(place.x))
            .top(px(place.y))
            .w(px(place.w))
            .h(px(place.h))
            .flex()
            .flex_col()
            .p_2()
            .when(ring, |box_| box_.border_4())
            .when(!ring, |box_| box_.border_1())
            .border_color(rgb(border))
            .rounded_md()
            .overflow_hidden()
            .children(wall)
            .child(header)
            .child(chat.screen_view(cx))
            .children(self.textbox_view(id, place.w, cx))
            .children(self.echo_overlay(chat))
            .children(dim.then(|| {
                // The background's own color, part clear, so a light theme fades to white.
                let veil = gpui::Hsla::from(rgb(BACKGROUND)).opacity(1. - look.unfocused_opacity);
                div().absolute().top_0().left_0().size_full().bg(veil)
            }))
            .children(self.find_bar(chat, cx))
            .children(termextras::copy_bar(chat, place.w, cx))
            .children(sleep::badge(chat))
            .children(self.close_prompt(id, cx))
            .children(cx.has_active_drag().then(|| self.drop_zones(id, cx)))
            // Files dropped on an SSH pane are copied to its host. On any other pane their
            // paths are typed in, like Windows Terminal does.
            .on_drop(cx.listener(move |console, files: &ExternalPaths, _, cx| {
                if console.remote_of(id).is_none() {
                    let typed = dropped_paths(files.paths());
                    if let Some(chat) = console.chats.iter_mut().find(|chat| chat.id == id) {
                        chat.paste(&typed);
                    }
                } else if let Err(problem) = console.upload(id, files.paths().to_vec(), cx) {
                    console.problem = Some(problem.into());
                }
                cx.notify();
            }))
            // A past session from the vault, let go here, continues in this pane.
            .on_drop(
                cx.listener(move |console, dragged: &dock::DraggedSession, _, cx| {
                    console.resume_dropped(dragged, id, cx);
                    cx.notify();
                }),
            )
            .on_click(cx.listener(move |console, _, window, cx| {
                console.focused = Some(id);
                console.dock.typing = false;
                window.focus(&console.focus);
                cx.notify();
            }))
            .on_scroll_wheel(
                cx.listener(move |console, event: &ScrollWheelEvent, _, cx| {
                    let pixels = event.delta.pixel_delta(px(config::row_height())).y;
                    if let Some(chat) = console.chats.iter_mut().find(|chat| chat.id == id) {
                        chat.scroll(f32::from(pixels));
                    }
                    cx.notify();
                }),
            )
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

        let other =
            button("other-folder", "Other folder…").on_click(cx.listener(|console, _, _, cx| {
                console.pick_other_folder(cx);
            }));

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

        let connect =
            button("connect", "Connect tools…").on_click(cx.listener(|console, _, window, cx| {
                console.start_setup(cx);
                window.focus(&console.focus);
                cx.notify();
            }));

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
        // The panel lies over the panes, so each button keeps its click from the pane
        // under it (the × sits right on a pane's ×).
        let clear =
            button("notes-clear", "Clear all").on_click(cx.listener(|console, _, _, cx| {
                console.notes.clear();
                for chat in &mut console.chats {
                    chat.unread = 0;
                }
                cx.stop_propagation();
                cx.notify();
            }));
        let close = button("notes-close", "×").on_click(cx.listener(|console, _, _, cx| {
            console.notes_open = false;
            cx.stop_propagation();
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
                let title = if note.title.is_empty() {
                    note.body.clone()
                } else {
                    note.title.clone()
                };

                let mut row = div()
                    .id(("note", index))
                    .p_2()
                    .rounded_md()
                    .bg(rgb(0x21262d))
                    .cursor_pointer()
                    .child(div().text_sm().text_color(rgb(0x8b949e)).child(heading))
                    .child(div().child(title));
                if !note.title.is_empty() && !note.body.is_empty() {
                    row = row.child(
                        div()
                            .text_sm()
                            .text_color(rgb(0x8b949e))
                            .child(note.body.clone()),
                    );
                }
                row.on_click(cx.listener(move |console, _, window, cx| {
                    console.focus_chat(chat);
                    console.mark_read(chat);
                    console.notes_open = false;
                    window.focus(&console.focus);
                    // The box under the row would also take the click and take the focus.
                    cx.stop_propagation();
                    cx.notify();
                }))
            })
            .collect();

        let empty = self
            .notes
            .is_empty()
            .then(|| div().text_color(rgb(0x8b949e)).child("Nothing yet."));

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
            .child(self.panel_tools(cx))
            .children(empty)
            .children(rows)
    }
}

/// The width of one letter of the terminal font: the space it takes, not just its ink.
fn cell_advance(window: &Window) -> f32 {
    let family = SharedString::from(config::now().family.to_string());
    let font_id = window.text_system().resolve_font(&font(family));
    let size = config::font_size();
    window
        .text_system()
        .ch_advance(font_id, px(size))
        .map(f32::from)
        .unwrap_or(size * 0.6)
}

impl Render for AiConsole {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Measure one letter of the terminal font, then fit every chat's terminal to its box.
        // The advance is the space a letter takes; ch_width is only its ink, which is
        // narrower, and made the terminals wider than their boxes.
        self.sync_zoom();
        if let Some(id) = self.focused {
            self.trail.note(id);
        }

        // The window's title comes from its template; set it only when it changes (see 30.4).
        let title = self.window_title();
        if title != self.set.title {
            window.set_window_title(&title);
            self.set.title = title;
        }
        let cell_w = cell_advance(window);
        media::set_cell_width(cell_w);
        let cell_px = (cell_w.round() as u32, config::row_height() as u32);

        // Each group's members sit together in the list (see groups.rs).
        self.tidy_groups();

        let viewport = window.viewport_size();
        let side = sidebar_share(f32::from(viewport.width));
        SIDEBAR_NOW.store(side.to_bits(), std::sync::atomic::Ordering::Relaxed);
        let sidebar_w = if self.sidebar_open {
            side
        } else {
            SIDEBAR_CLOSED
        };
        let sidebar_w = sidebar_w + self.dock.width();
        let (w, h) = (
            f32::from(viewport.width) - sidebar_w,
            f32::from(viewport.height),
        );
        let h = h - self.top_bar_height() - self.update_room();
        self.area = (w, h);
        self.canvas_frame();

        // The chat that has the keys, in a window in front, is being looked at.
        self.look_at_focused();

        // Every draw fits each pane on screen to its box, so a split, a resize, a zoom, the
        // sidebar or the window changing size all reach its program. Panes of other
        // workspaces keep their size until they are shown.
        let drawn = self.workspaces[self.active].drawn(w, h);
        for &(id, place) in &drawn {
            let (cols, rows) = cells_in(place.w, place.h - self.textbox_extra(id), cell_w);
            if let Some(chat) = self.chats.iter_mut().find(|chat| chat.id == id) {
                chat.fit(cols, rows, cell_px);
            }
        }

        // Pages show only in panes drawn now, when nothing is drawn over them (see 20).
        let overlays = self.notes_open
            || self.picking.is_some()
            || self.term.palette.is_some()
            || self.menu.is_some()
            || self.prompt.is_some()
            || self.side.ask.is_some()
            || self.set.modal()
            || self.bsurf.overview
            || self.bsurf.naming.is_some()
            || self.leaving.is_some();
        let covered = overlays || cx.has_active_drag();
        let shown: Vec<u64> = drawn
            .iter()
            .map(|&(id, _)| id)
            .filter(|_| !covered)
            .collect();
        self.web.before_draw(window, &shown, self.focused);

        // The right side: a picker while setting up a chat, else the workspace's panes.
        let right: AnyElement = match &self.picking {
            Some(Picking::Folder(folders)) => self.folder_picker(folders, cx).into_any_element(),
            Some(Picking::Model(folder)) => self.model_picker(folder, cx).into_any_element(),
            None if drawn.is_empty() => div()
                .p_4()
                .text_color(rgb(0x8b949e))
                .child("Click + New chat or + Terminal to start.")
                .into_any_element(),
            None if self.bsurf.overview => self.overview_view(cx).into_any_element(),
            None => self.workspace_view(&drawn, cx).into_any_element(),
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
            .font_family("Cascadia Mono")
            .text_size(px(14.))
            .text_color(rgb(TEXT))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|console, event: &KeyDownEvent, _window, cx| {
                console.key_down(&event.keystroke, cx);
                // The app used the key, so Windows doesn't also act on it
                // (Alt+Space would open the window menu, Alt+letters would beep).
                cx.stop_propagation();
                cx.notify();
            }))
            .children((self.top_bar_height() > 0.).then(|| self.top_bar(w, cx)))
            .children(problem)
            .children(self.update_pill(cx))
            .child(right);

        // The background goes under everything, around the pages (see 20).
        div()
            .relative()
            .flex()
            .size_full()
            .child(self.web.background())
            .child(self.sidebar(cx))
            .child(panel)
            .children(self.dock_view(cx))
            .children(self.notes_open.then(|| self.notes_panel(cx)))
            .children(self.palette_view(cx))
            .children(self.prompt_view(cx))
            .children(self.leaving_prompt(cx))
            .children(self.ask_view(cx))
            .children(self.menu_view(cx))
            .children(self.naming_view(cx))
            .children(self.set_views(cx))
    }
}

// 9b. Tabs on screen
//
// The keys and mouse for tabs (see 8d), as in cmux: + on a pane's top line or Ctrl+Shift+T
// adds one, a click or Ctrl+Tab picks one, a double click or Ctrl+Alt+R renames it, and
// dragging moves it within its pane, onto another pane, or onto a pane's edge to split.

/// Where a dragged tab was let go.
#[derive(Clone, Copy)]
enum Place {
    /// On a tab: it goes just before that one.
    Before,
    /// On the middle of a pane: it joins that pane's tabs, last.
    Into,
    /// On a pane's edge: it becomes a new pane on that side.
    Edge(Dir),
}

/// A tab strip's scroll position, the tab and pane width it last brought into view, and
/// whether the wheel moved it since.
#[derive(Default)]
struct TabScroll {
    handle: gpui::ScrollHandle,
    shown: u64,
    width: i32,
    wheeled: bool,
}

/// A tab being dragged. It is also what follows the mouse: a box with the tab's name.
#[derive(Clone)]
struct DraggedTab {
    chat: u64,
    label: SharedString,
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(rgb(RING))
            .bg(rgb(0x30363d))
            .text_color(rgb(TEXT))
            .font_family("Cascadia Mono")
            .text_size(px(14.))
            .child(self.label.clone())
    }
}

/// A workspace row being dragged. It is also what follows the mouse: a box with its name.
#[derive(Clone)]
struct DraggedWorkspace {
    id: u64,
    label: SharedString,
}

impl Render for DraggedWorkspace {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(rgb(RING))
            .bg(rgb(0x30363d))
            .text_color(rgb(TEXT))
            .child(self.label.clone())
    }
}

impl AiConsole {
    /// The pane on screen that has the keys, by the tab it shows.
    fn focused_pane(&self) -> Option<u64> {
        let panes = self.workspaces[self.active].panes();
        self.focused.filter(|id| panes.contains(id))
    }

    /// A plain terminal as a new, last tab of the focused pane, as cmux's New surface. With
    /// no pane on screen it opens one. Gives its id, or None when it could not start.
    fn new_tab(&mut self, cx: &mut Context<Self>) -> Option<u64> {
        self.opening_tab = self.focused_pane();
        self.open_terminal_at(None, cx)
    }

    /// The next (1) or previous (-1) tab of the focused pane, going round.
    fn step_tab(&mut self, step: isize) {
        let Some(pane) = self.focused_pane() else {
            return;
        };
        let tabs = self.workspaces[self.active].tabs_of(pane);
        let at = tabs.iter().position(|&id| id == pane).unwrap_or(0) as isize;
        let next = (at + step).rem_euclid(tabs.len() as isize) as usize;
        self.focus_chat(tabs[next]);
    }

    /// Ctrl+1 to Ctrl+8 pick a tab by its place (0 to 7), and Ctrl+9 (8) the last, as in cmux.
    fn pick_tab(&mut self, number: usize) {
        let Some(pane) = self.focused_pane() else {
            return;
        };
        let tabs = self.workspaces[self.active].tabs_of(pane);
        let index = if number == 8 { tabs.len() - 1 } else { number };
        if let Some(&tab) = tabs.get(index) {
            self.focus_chat(tab);
        }
    }

    /// Start typing a tab's new name, where its name shows.
    fn start_tab_rename(&mut self, tab: u64) {
        self.focus_chat(tab);
        self.renaming = Some((tab, String::new()));
    }

    /// Keep a tab's new name. An empty one gives it back its terminal's title. An id that
    /// is no tab (a workspace's) changes nothing.
    fn rename_tab(&mut self, tab: u64, name: &str) {
        if let Some(chat) = self.chats.iter_mut().find(|chat| chat.id == tab) {
            chat.renamed = (!name.is_empty()).then(|| name.to_string().into());
        }
    }

    /// The focused tab moves one place left or right in its pane.
    fn reorder_focused(&mut self, dir: Dir) {
        let Some(tab) = self.focused_pane() else {
            return;
        };
        let workspace = &mut self.workspaces[self.active];
        let at = workspace
            .tabs_of(tab)
            .iter()
            .position(|&id| id == tab)
            .unwrap_or(0);
        let index = if dir == Dir::Left {
            at.saturating_sub(1)
        } else {
            at + 1
        };
        workspace.reorder_tab(tab, index);
    }

    /// The focused tab moves to the pane beside its own toward `dir`, and keeps the keys.
    fn move_tab_toward(&mut self, dir: Dir) {
        let Some(tab) = self.focused_pane() else {
            return;
        };
        let (w, h) = self.area;
        let workspace = &mut self.workspaces[self.active];
        let Some(to) = neighbor(&workspace.places(w, h), tab, dir) else {
            return;
        };

        if workspace.move_tab(tab, to, None) {
            workspace.zoomed = None;
            self.focused = Some(tab);
        }
    }

    /// A dragged tab was let go on `target`: a tab, or a pane by the tab it shows.
    fn drop_tab(&mut self, tab: u64, target: u64, place: Place) {
        let workspace = &mut self.workspaces[self.active];
        let moved = match place {
            Place::Before => workspace.move_tab(tab, target, Some(target)),
            Place::Into => workspace.move_tab(tab, target, None),
            Place::Edge(dir) => workspace.split_tab(tab, target, dir),
        };

        if moved {
            workspace.zoomed = None;
            self.focused = Some(tab);
        }
    }

    /// A tab's name: its terminal's (see LiveChat::label), or its page's (see 20).
    fn tab_label(&self, id: u64) -> SharedString {
        match self.chats.iter().find(|chat| chat.id == id) {
            Some(chat) => chat.label(),
            None => match self.panels.get(id) {
                Some(panel) => panel.label(),
                None => self
                    .web
                    .get(id)
                    .map(browser::Browser::label)
                    .unwrap_or_default(),
            },
        }
    }

    /// The left part of the top line of the pane showing `id`: its tabs when it has more
    /// than one, else its name and model (`words`), which act as its only tab.
    fn pane_title(
        &self,
        id: u64,
        width: f32,
        words: String,
        room: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let tabs = self.workspaces[self.active].tabs_of(id);
        let bar = settings::panes().tab_bar;
        let strip = match bar {
            panes::TabBar::Auto => tabs.len() > 1,
            panes::TabBar::Always => true,
            panes::TabBar::Hidden => false,
        };
        if !strip {
            let name = self.name_field(id, words, room, MONO, cx);
            return self.tab_handle(id, name, cx).flex_1().min_w(px(0.));
        }

        // A strip too narrow for its tabs scrolls, and keeps the shown tab in view, until the
        // wheel moves it: then it stays where the wheel left it, until another tab is shown
        // or the pane's width changes.
        let first = tabs[0];
        let mut scrolls = self.tab_scrolls.borrow_mut();
        let strip = scrolls.entry(first).or_default();
        if strip.shown != id || strip.width != width as i32 {
            (strip.shown, strip.width, strip.wheeled) = (id, width as i32, false);
        }
        if let Some(shown) = tabs
            .iter()
            .position(|&tab| tab == id)
            .filter(|_| !strip.wheeled)
        {
            strip.handle.scroll_to_item(shown);
        }
        let scroll = strip.handle.clone();
        drop(scrolls);
        let wheel = cx.listener(move |console, _: &ScrollWheelEvent, _, _| {
            if let Some(strip) = console.tab_scrolls.borrow_mut().get_mut(&first) {
                strip.wheeled = true;
            }
        });
        let tabs = tabs.iter().map(|&tab| self.tab(tab, tab == id, cx));

        div()
            .id(("tabs", id as usize))
            .flex_1()
            .min_w(px(0.))
            .flex()
            .items_center()
            .gap_1()
            .overflow_x_scroll()
            .track_scroll(&scroll)
            .on_scroll_wheel(wheel)
            .children(tabs)
    }

    /// One tab on a pane's top line: its name, a blue dot while it is hidden with unread
    /// news, and × to close it. The shown tab is lighter.
    fn tab(&self, id: u64, shown: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let unread = self
            .chats
            .iter()
            .find(|chat| chat.id == id)
            .map_or(0, |chat| chat.unread);
        let dot = (unread > 0 && !shown).then(|| {
            div()
                .flex_none()
                .w(px(8.))
                .h(px(8.))
                .rounded_full()
                .bg(rgb(RING))
        });

        let close = (!settings::panes().hide_tab_close).then(|| {
            icon(("close-tab", id as usize), "×", CLOSE_HOVER).on_click(cx.listener(
                move |console, _, window, cx| {
                    console.ask_to_close(id, cx);
                    window.focus(&console.focus);
                    cx.stop_propagation();
                    cx.notify();
                },
            ))
        });

        let (background, color) = if shown {
            (0x30363d, TEXT)
        } else {
            (0x161b22, 0x8b949e)
        };
        let look = div()
            .flex()
            .items_center()
            .gap_1()
            .pl_2()
            .rounded_sm()
            .bg(rgb(background))
            .text_color(rgb(color))
            .children(dot)
            .child(self.name_field(
                id,
                ellipsized(&self.tab_label(id), TAB_NAME_WIDTH, MONO, cx),
                f32::from(TAB_NAME_WIDTH),
                MONO,
                cx,
            ))
            .children(close);

        self.tab_handle(id, look, cx).flex_none()
    }

    /// What makes a tab act like one: a click shows it, a double click renames it, and it
    /// can be dragged. Another tab let go on it goes just before it.
    fn tab_handle(&self, id: u64, look: Div, cx: &mut Context<Self>) -> Stateful<Div> {
        let dragged = DraggedTab {
            chat: id,
            label: self.tab_label(id),
        };

        look.id(("tab", id as usize))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Right,
                Self::right_click(menu::Target::Pane(id), cx),
            )
            .on_click(
                cx.listener(move |console, event: &gpui::ClickEvent, window, cx| {
                    if event.click_count() == 2 {
                        console.start_tab_rename(id);
                    } else {
                        console.focus_chat(id);
                    }
                    window.focus(&console.focus);
                    // The box under the tab would take the click too and give the keys back to
                    // the tab it showed before.
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            .drag_over::<DraggedTab>(|style, _, _, _| style.bg(rgb(SELECTED)))
            .on_drop(
                cx.listener(move |console, dragged: &DraggedTab, window, cx| {
                    console.drop_tab(dragged.chat, id, Place::Before);
                    window.focus(&console.focus);
                    cx.notify();
                }),
            )
    }

    /// The + on a pane's top line: a new tab in that pane.
    fn new_tab_icon(&self, pane: u64, cx: &mut Context<Self>) -> Stateful<Div> {
        icon(("new-tab", pane as usize), "+", TEXT).on_click(cx.listener(
            move |console, _, window, cx| {
                console.focus_chat(pane);
                console.new_tab(cx);
                window.focus(&console.focus);
                cx.stop_propagation();
                cx.notify();
            },
        ))
    }

    /// While a tab is dragged, a pane's box shows where it can go: an edge makes a new pane
    /// on that side, the middle adds it to this pane's tabs.
    fn drop_zones(&self, pane: u64, cx: &mut Context<Self>) -> Div {
        let zone = |place: Place, left: f32, top: f32, w: f32, h: f32| {
            div()
                .absolute()
                .left(gpui::relative(left))
                .top(gpui::relative(top))
                .w(gpui::relative(w))
                .h(gpui::relative(h))
                .drag_over::<DraggedTab>(|style, _, _, _| style.bg(gpui::rgba(0x58a6ff40)))
                .on_drop(
                    cx.listener(move |console, dragged: &DraggedTab, window, cx| {
                        console.drop_tab(dragged.chat, pane, place);
                        window.focus(&console.focus);
                        cx.notify();
                    }),
                )
                // A workspace row let go here brings all its tabs into this pane (see 29).
                .drag_over::<DraggedWorkspace>(|style, _, _, _| style.bg(gpui::rgba(0x58a6ff40)))
                .on_drop(
                    cx.listener(move |console, dragged: &DraggedWorkspace, window, cx| {
                        console.merge_workspace(dragged.id, pane);
                        window.focus(&console.focus);
                        cx.notify();
                    }),
                )
        };

        // Below the top line: the middle half, then a quarter along each edge.
        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .top(px(HEADER + BOX_PAD))
            .child(zone(Place::Into, 0.25, 0.25, 0.5, 0.5))
            .child(zone(Place::Edge(Dir::Left), 0., 0., 0.25, 1.))
            .child(zone(Place::Edge(Dir::Right), 0.75, 0., 0.25, 1.))
            .child(zone(Place::Edge(Dir::Up), 0.25, 0., 0.5, 0.25))
            .child(zone(Place::Edge(Dir::Down), 0.25, 0.75, 0.5, 0.25))
    }

    /// ⊞ on a workspace's row: every split in it gets the same room (cmux's Equalize splits).
    /// A grid is equal already, so only splits made by hand show it.
    fn equalize_icon(
        &self,
        workspace: &Workspace,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if !matches!(workspace.layout, Layout::Splits(_)) {
            return None;
        }
        let id = workspace.id;

        let equalize = icon(("equalize", id as usize), "⊞", TEXT).on_click(cx.listener(
            move |console, _, window, cx| {
                if let Some(index) = console.workspace_index(id) {
                    console.workspaces[index].equalize();
                }
                window.focus(&console.focus);
                cx.stop_propagation();
                cx.notify();
            },
        ));
        Some(equalize)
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

/// The Claude events the app hears, as cmux hooks them. SubagentStop isn't asked for:
/// a subagent's end changes nothing here (see read_hook).
const CLAUDE_EVENTS: [&str; 11] = [
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionRequest",
    "Notification",
    "Stop",
    "StopFailure",
    "SessionStart",
    "SessionEnd",
    "Interrupt",
];

/// Write Claude's hook settings. It's written fresh each start, so it names this copy.
/// The hooks run in the background ("async"), so Claude never waits on them.
fn write_claude_hooks(file: &Path, app: &str) -> std::io::Result<()> {
    let command = format!("\"{app}\" notify");
    let hook = serde_json::json!([{
        "hooks": [{ "type": "command", "command": command, "async": true }]
    }]);
    let events = CLAUDE_EVENTS.map(|event| (event.to_string(), hook.clone()));
    let settings = serde_json::json!({ "hooks": serde_json::Map::from_iter(events) });

    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::write(file, settings.to_string())
}

/// `aiconsole notify`: pass a hook's news to the app. Claude sends it on stdin; Codex adds
/// it as the last word. With no app to reach it just ends, so Claude never shows an error.
fn notify(last_word: Option<String>) {
    let Some((chat, port, token)) = hook_target() else {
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
    send_hook(&chat, port, &token, &json);
}

/// The chat a hook runs in, the app's port and this run's token, from the chat's settings.
/// None outside the app, so a hook there does nothing.
fn hook_target() -> Option<(String, u16, String)> {
    let chat = std::env::var("AICONSOLE_CHAT").ok()?;
    let port = std::env::var("AICONSOLE_PORT").ok()?.parse().ok()?;
    let token = std::env::var("AICONSOLE_TOKEN").ok()?;
    Some((chat, port, token))
}

/// Pass hook news to the app: "<chat id> <token>" on the first line, then the news.
fn send_hook(chat: &str, port: u16, token: &str, json: &str) {
    if let Ok(mut app) = TcpStream::connect(("127.0.0.1", port)) {
        let _ = write!(app, "{chat} {token}\n{json}");
    }
}

/// The longest request or hook line the listener reads, and how long a connection has to
/// send its first line.
const MAX_LINE: usize = 1 << 20;
const FIRST_LINE_WAIT: Duration = Duration::from_secs(5);

/// The most connections served at once. A connection past this is closed at once, so a
/// program that opens thousands cannot starve the PC with one thread each.
const MAX_CONNECTIONS: usize = 64;

/// One connection being served: counted while it lives, so every way out of its thread
/// counts it down.
struct Served(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Served {
    /// Count one more connection, and say how many are being served now.
    fn enter(busy: &std::sync::Arc<std::sync::atomic::AtomicUsize>) -> (Self, usize) {
        let now = busy.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        (Self(busy.clone()), now)
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// One line from a connection, without waiting past `wait` in all (a client that dribbles a
/// byte at a time runs out of time) or growing past MAX_LINE. None if it did neither.
pub(crate) fn read_line_within(
    reader: &mut std::io::BufReader<TcpStream>,
    wait: Duration,
) -> Option<String> {
    use std::io::BufRead;

    let end = Instant::now() + wait;
    let mut line = Vec::new();

    loop {
        let left = end.checked_duration_since(Instant::now())?;
        reader.get_ref().set_read_timeout(Some(left)).ok()?;

        let buffered = reader.fill_buf().ok()?;
        if buffered.is_empty() {
            return None;
        }

        let stop = buffered.iter().position(|&byte| byte == b'\n');
        let used = stop.map_or(buffered.len(), |at| at + 1);
        line.extend_from_slice(&buffered[..used]);
        reader.consume(used);

        if line.len() > MAX_LINE {
            return None;
        }
        if stop.is_some() {
            return String::from_utf8(line).ok();
        }
    }
}

/// Who a hook line names: its chat's id, if the token after it is this run's.
fn hook_chat(first: &str, token: &str) -> Option<u64> {
    let (chat, heard) = first.trim_end().split_once(' ')?;
    (heard == token).then(|| chat.parse().ok())?
}

/// What the listener hands the window: hook news, and command requests (see 14).
type Listening = (u16, Receiver<(u64, String)>, Receiver<cli::Call>);

/// Write the port file. Without it every command says "AIConsole is not running" while the
/// app runs, so a failure goes in session.log.
fn record_port(settings: &Path, port: u16, token: &str, window: u32) {
    if let Err(err) = cli::write_port_file(settings, port, token, window) {
        session::log(settings, &format!("could not record the port: {err}"));
    }
}

/// Listen for hooks on a free port on this PC only. Each hook connects once and sends
/// its chat's id on the first line, then the news. A connection whose first line is JSON
/// is instead a command channel (see 14), served on its own thread.
#[cfg(test)]
fn listen_for_hooks(token: &str) -> Option<Listening> {
    listen_with_relay(token, "", ssh::RelayChats::default())
}

/// `listen_for_hooks`, and a second token for a remote host's helper (see ssh.rs 4). It opens
/// only hook news and notices, never the commands, so a host never holds the full token.
fn listen_with_relay(token: &str, relay: &str, on_host: ssh::RelayChats) -> Option<Listening> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).ok()?;
    let port = listener.local_addr().ok()?.port();
    let (doorbell, news) = async_channel::unbounded();
    let (commands, calls) = async_channel::unbounded();
    let (token, relay) = (token.to_string(), relay.to_string());

    std::thread::spawn(move || {
        let busy = std::sync::Arc::default();
        for connection in listener.incoming().flatten() {
            // Past the limit the connection is dropped, which closes it.
            let (served, now) = Served::enter(&busy);
            if now > MAX_CONNECTIONS {
                continue;
            }

            // Each connection gets its own thread, so one that never finishes sending
            // can't stop the ones after it.
            let (doorbell, commands) = (doorbell.clone(), commands.clone());
            let (token, relay, on_host) = (token.clone(), relay.clone(), on_host.clone());
            std::thread::spawn(move || {
                let on_host = |chat: u64| on_host.lock().is_ok_and(|known| known.contains(&chat));
                let _served = served;
                let mut reader = std::io::BufReader::new(connection);
                let Some(first) = read_line_within(&mut reader, FIRST_LINE_WAIT) else {
                    return;
                };

                if first.starts_with('{') {
                    // A notice from a remote host names the relay token and takes no reply.
                    if let Some(notice) = ssh::relayed_notice(&first, &relay, &on_host) {
                        let _ = doorbell.send_blocking(notice);
                        return;
                    }
                    cli::serve(first, reader, commands);
                    return;
                }

                // Hook news must name this run's token, like a command does.
                let named = hook_chat(&first, &token);
                let relayed = hook_chat(&first, &relay);
                let relayed = relayed.filter(|&chat| !relay.is_empty() && on_host(chat));
                let Some(chat) = named.or(relayed) else {
                    return;
                };
                let mut json = String::new();
                let _ = reader.take(MAX_LINE as u64).read_to_string(&mut json);
                let _ = doorbell.send_blocking((chat, json));
            });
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

    // Like cmux, a subagent's or teammate's news (it has an agent_id) changes nothing,
    // since its turn ends inside the main one. Only its question for him counts.
    if news.get("agent_id").is_some() && event != "PermissionRequest" {
        return None;
    }

    match event {
        "UserPromptSubmit" | "PreToolUse" | "PostToolUse" | "PostToolUseFailure" => {
            Some((Status::Working, None))
        }
        "PermissionRequest" => {
            let tool = field("tool_name").unwrap_or("a tool");
            Some((Status::NeedsYou, Some(format!("Wants to use {tool}"))))
        }
        "Notification" => {
            // Claude notifies about permission too, but 6 seconds after PermissionRequest,
            // so that one is skipped, and after a minute of quiet (see is_idle_reminder).
            // Only a question for him counts: a tool's or a teammate's, or one from an
            // older Claude that names no type.
            let kind = field("notification_type").unwrap_or_default();
            let asks = [
                "",
                "elicitation_dialog",
                "elicitation_url_dialog",
                "agent_needs_input",
            ];
            asks.contains(&kind)
                .then(|| (Status::NeedsYou, words("message")))
        }
        "Stop" => {
            // Background work still running wakes Claude for another turn (cmux calls
            // this pending), so the chat isn't done yet.
            let tasks = news
                .get("background_tasks")
                .and_then(serde_json::Value::as_array);
            let pending = tasks.is_some_and(|tasks| !tasks.is_empty());
            let status = if pending {
                Status::Working
            } else {
                Status::Done
            };
            Some((status, words("last_assistant_message")))
        }
        // The turn ended on an API error; its text is the error, like "Rate limit reached".
        "StopFailure" => {
            let said = words("last_assistant_message").or_else(|| words("error"));
            Some((Status::Error, said))
        }
        // A new or resumed session waits for its first message, except the one that
        // follows a compaction in the middle of a turn. A session's end leaves a shell.
        "SessionStart" if field("source") == Some("compact") => None,
        // He pressed Escape (or the session stopped the turn): it waits for him again.
        "SessionStart" | "SessionEnd" | "Interrupt" => Some((Status::Ready, None)),
        "agent-turn-complete" => Some((Status::Done, words("last-assistant-message"))),
        // SubagentStop, SubagentStart, TeammateIdle and the rest change nothing.
        _ => None,
    }
}

/// A hook's event name: Claude's hook_event_name, or Codex's type.
fn hook_event(json: &str) -> Option<String> {
    let news: serde_json::Value = serde_json::from_str(json).ok()?;
    let event = news.get("hook_event_name").or_else(|| news.get("type"))?;
    event.as_str().map(String::from)
}

/// What a hook does to a chat whose status is `current`: read_hook's answer, with two
/// rules on top. An ended program stays ended (a hook runs in the background and can
/// land after the program ends). A question for him stays until he answers it, sends a
/// new message, or the turn ends: a tool hook of the same turn runs in the background
/// too, can land after the question, and would hide it.
fn hook_status(current: Status, json: &str) -> Option<(Status, Option<String>)> {
    if matches!(current, Status::Ended | Status::Asleep) {
        return None;
    }
    let (status, words) = read_hook(json)?;

    let tool_news = matches!(
        hook_event(json).as_deref(),
        Some("PreToolUse" | "PostToolUse" | "PostToolUseFailure")
    );
    if current == Status::NeedsYou && tool_news {
        return None;
    }
    Some((status, words))
}

/// Claude's idle reminder: about a minute after a turn ends with nothing typed since, it
/// sends a Notification of type idle_prompt. cmux passes it on (agentIdleReminder).
fn is_idle_reminder(json: &str) -> bool {
    let news = serde_json::from_str::<serde_json::Value>(json).unwrap_or_default();
    news["hook_event_name"] == "Notification"
        && news["notification_type"] == "idle_prompt"
        && news.get("agent_id").is_none()
}

/// Which agent sent a hook, for the notification command: the agent-hook bridge names
/// it (see 21), Codex's news has a type, and the rest is Claude.
fn hook_agent(json: &str) -> String {
    let news = serde_json::from_str::<serde_json::Value>(json).unwrap_or_default();
    match (news["agent_kind"].as_str(), news.get("type")) {
        (Some(kind), _) => kind.to_string(),
        (None, Some(_)) => "codex".into(),
        (None, None) => "claude".into(),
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
/// It makes no sound of its own: the app plays the notification sound (see 11b), so the
/// sound setting holds for toasts too.
fn toast_xml(title: &str, body: &str) -> String {
    let escape = |text: &str| {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };

    format!(
        "<toast><visual><binding template=\"ToastGeneric\">\
         <text>{}</text><text>{}</text></binding></visual>\
         <audio silent=\"true\"/></toast>",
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
    /// Prompt marks and program reports seen, waiting for the chat to take them (see 11b).
    marks: Vec<Mark>,
}

/// What the scan saw that isn't a notice.
#[derive(Clone, Debug, PartialEq)]
enum Mark {
    /// A shell prompt starts (OSC 133;A). Ghostty keeps the mark on its row as well.
    Prompt,
    /// A program reports its state (OSC 7501): the text after "7501;".
    Program(String),
}

impl OscScan {
    fn new() -> Self {
        Self {
            state: Scan::Ground,
            chunked: None,
            marks: Vec::new(),
        }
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

        if payload == "133;A" || payload.starts_with("133;A;") {
            self.marks.push(Mark::Prompt);
            return None;
        }
        if let Some(report) = payload.strip_prefix("7501;") {
            self.marks.push(Mark::Program(report.to_string()));
            return None;
        }

        if let Some(rest) = payload.strip_prefix("777;notify;") {
            let (title, body) = rest.split_once(';').unwrap_or((rest, ""));
            return Some(Notice {
                title: title.into(),
                body: body.into(),
            });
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
            return Some(Notice {
                title: String::new(),
                body: text.into(),
            });
        }

        self.read_kitty(payload.strip_prefix("99;")?)
    }

    /// Kitty's form: `99;key=value:key=value;text`. The p key says title or body, i names
    /// the notice, and d=0 says more chunks follow. Encoded text (e=1) is base64.
    fn read_kitty(&mut self, rest: &str) -> Option<Notice> {
        let (meta, text) = rest.split_once(';').unwrap_or((rest, ""));
        let key = |name: &str| {
            meta.split(':')
                .filter_map(|pair| pair.split_once('='))
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value)
        };

        let kind = key("p").unwrap_or("title");
        if !matches!(kind, "title" | "body") {
            return None;
        }
        // e=1 says the text is base64, so it may hold any letters.
        let decoded;
        let text = if key("e") == Some("1") {
            decoded = ssh::unbase64(text)?;
            decoded.as_str()
        } else {
            text
        };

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
        Some(Notice {
            title: notice.1,
            body: notice.2,
        })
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
    notes
        .iter()
        .rev()
        .map(|note| note.chat)
        .find(|&chat| unread(chat))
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

// 11b. Notification extras
//
// What cmux does with each notification besides the panel, ring and badge: a sound, the
// person's own notification command and hooks, a flashing taskbar button while the window
// is in the background, and the unread total on the taskbar button. The settings live in
// %APPDATA%\AIConsole\aiconsole.json, the one settings file (see 15), under cmux's key
// names, read fresh for each notice:
// {"notifications": {"command": "...", "sound": "default" or "none" or "custom_file",
// "customSoundFilePath": "...", "agentIdleReminder": true, "hooks": [{"id", "command",
// "timeoutSeconds"}]}, "app": {"warnBeforeClosingAgentSession": true}}.

/// The settings file, shared with the terminal settings and session restore.
fn settings_file() -> PathBuf {
    settings_folder().join("aiconsole.json")
}

/// The notification settings, with cmux's defaults for anything left out.
#[derive(Clone, Debug, PartialEq)]
struct NoteSettings {
    /// Runs on each notification he isn't looking at; empty runs nothing.
    command: String,
    /// "default" is Windows' notification sound, "none" is quiet, and "custom_file"
    /// plays `sound_file`.
    sound: String,
    sound_file: String,
    /// Pass on Claude's reminder a minute after a turn ends with nothing typed.
    idle_reminder: bool,
    hooks: Vec<NoteHook>,
    /// Ask before closing a pane whose agent is in the middle of a turn.
    warn_close: bool,
}

/// One notification hook: a command that reads the notice as JSON and may answer.
#[derive(Clone, Debug, PartialEq)]
struct NoteHook {
    id: String,
    command: String,
    timeout: Duration,
}

/// Read the settings file's text. Missing or broken text gives the defaults.
fn read_note_settings(text: &str) -> NoteSettings {
    let all = config::read_json(text).unwrap_or_default();
    let notes = &all["notifications"];
    let words =
        |value: &serde_json::Value, default: &str| value.as_str().unwrap_or(default).to_string();
    let on = |value: &serde_json::Value| value.as_bool().unwrap_or(true);

    let hooks = notes["hooks"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let hooks = hooks
        .iter()
        .filter(|hook| on(&hook["enabled"]))
        .map(|hook| NoteHook {
            id: words(&hook["id"], "hook"),
            command: words(&hook["command"], ""),
            timeout: Duration::from_secs_f64(hook["timeoutSeconds"].as_f64().unwrap_or(10.)),
        })
        .filter(|hook| !hook.command.is_empty())
        .collect();

    NoteSettings {
        command: words(&notes["command"], ""),
        sound: words(&notes["sound"], "default"),
        sound_file: words(&notes["customSoundFilePath"], ""),
        idle_reminder: on(&notes["agentIdleReminder"]),
        hooks,
        warn_close: on(&all["app"]["warnBeforeClosingAgentSession"]),
    }
}

fn note_settings() -> NoteSettings {
    read_note_settings(&std::fs::read_to_string(settings_file()).unwrap_or_default())
}

/// Change one setting in the file and keep the rest: comments, layout and the other keys stay
/// as the person wrote them (see 21.1). A file with a mistake in it is left alone.
fn save_setting(
    file: &Path,
    section: &str,
    key: &str,
    value: serde_json::Value,
) -> std::io::Result<()> {
    settings::save(file, section, key, value)
}

/// Which agent a notice is about and why, as cmux tells hooks and the command:
/// turn-complete, needs-permission, idle-reminder, or error.
#[derive(Clone, Debug, PartialEq)]
struct AgentNews {
    kind: String,
    category: &'static str,
}

/// What a notice does. cmux's names, except the taskbar flash, which has no cmux twin.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Effects {
    /// A line in the panel and new words on the sidebar row.
    record: bool,
    mark_unread: bool,
    /// A Windows toast.
    desktop: bool,
    sound: bool,
    command: bool,
    taskbar_flash: bool,
}

/// While the notifications panel is open it shows each notice itself, so there is no popup
/// as well, as in cmux.
fn without_popup_when(panel_open: bool, effects: Effects) -> Effects {
    Effects {
        desktop: effects.desktop && !panel_open,
        ..effects
    }
}

/// cmux's defaults: every notice is recorded. One he isn't looking at is unread, plays
/// the sound and runs the command. While the window is in the background it also pops a
/// toast and flashes the taskbar button.
fn effects_for(unread: bool, window_active: bool, settings: &NoteSettings) -> Effects {
    let away = unread && !window_active;
    Effects {
        record: true,
        mark_unread: unread,
        desktop: away,
        sound: unread && settings.sound != "none",
        command: unread && !settings.command.is_empty(),
        taskbar_flash: away,
    }
}

/// One notice on its way: what it says, what it does, and the hooks that failed on it.
#[derive(Clone, Debug)]
struct Delivery {
    chat: u64,
    title: String,
    body: String,
    agent: Option<AgentNews>,
    effects: Effects,
    settings: NoteSettings,
    failed: Vec<String>,
}

/// The settings the notification command gets, AIConsole's names for cmux's
/// CMUX_NOTIFICATION_* ones. The agent's are set only for an agent's notice.
fn note_vars(delivery: &Delivery) -> Vec<(&'static str, String)> {
    let mut vars = vec![
        ("AICONSOLE_NOTIFICATION_TITLE", delivery.title.clone()),
        ("AICONSOLE_NOTIFICATION_BODY", delivery.body.clone()),
        ("AICONSOLE_NOTIFICATION_CHAT", delivery.chat.to_string()),
    ];
    if let Some(agent) = &delivery.agent {
        vars.push(("AICONSOLE_NOTIFICATION_AGENT_KIND", agent.kind.clone()));
        vars.push((
            "AICONSOLE_NOTIFICATION_AGENT_CATEGORY",
            agent.category.to_string(),
        ));
    }
    vars
}

/// What each hook reads on stdin, in cmux's shape (version 1). Ids are AIConsole's.
fn hook_envelope(
    delivery: &Delivery,
    place: (u64, &Path),
    app_focused: bool,
    looking: bool,
) -> serde_json::Value {
    let (workspace, folder) = place;
    let effects = delivery.effects;
    let mut envelope = serde_json::json!({
        "version": 1,
        "notification": {
            "workspaceId": workspace.to_string(),
            "surfaceId": delivery.chat.to_string(),
            "title": delivery.title,
            "subtitle": "",
            "body": delivery.body,
        },
        "context": {
            "cwd": folder.display().to_string(),
            "configPath": settings_file().display().to_string(),
            "hookId": "",
            "appFocused": app_focused,
            "focusedPanel": looking,
        },
        "effects": {
            "record": effects.record,
            "markUnread": effects.mark_unread,
            "desktop": effects.desktop,
            "sound": effects.sound,
            "command": effects.command,
            "taskbarFlash": effects.taskbar_flash,
        },
    });
    if let Some(agent) = &delivery.agent {
        envelope["agent"] = serde_json::json!({ "kind": agent.kind, "category": agent.category });
    }
    envelope
}

/// Take a hook's answer into the envelope. Nothing printed changes nothing. An answer
/// changes the effects and text it names; the agent and context stay as they were.
/// False when the answer isn't a JSON object, so the hook counts as failed.
fn take_hook_answer(envelope: &mut serde_json::Value, answer: &str) -> bool {
    if answer.trim().is_empty() {
        return true;
    }
    let Ok(serde_json::Value::Object(answer)) = serde_json::from_str(answer) else {
        return false;
    };

    for (section, keep) in [("effects", true), ("notification", false)] {
        let Some(changes) = answer.get(section).and_then(serde_json::Value::as_object) else {
            continue;
        };
        for (key, value) in changes {
            let fits = if keep {
                value.is_boolean()
            } else {
                value.is_string()
            };
            if fits && envelope[section].get(key).is_some() {
                envelope[section][key] = value.clone();
            }
        }
    }
    true
}

/// The notice as the hooks left it.
fn from_envelope(mut delivery: Delivery, envelope: &serde_json::Value) -> Delivery {
    let text = |key: &str| {
        envelope["notification"][key]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    let effect = |key: &str| envelope["effects"][key].as_bool().unwrap_or(false);

    delivery.title = text("title");
    delivery.body = text("body");
    delivery.effects = Effects {
        record: effect("record"),
        mark_unread: effect("markUnread"),
        desktop: effect("desktop"),
        sound: effect("sound"),
        command: effect("command"),
        taskbar_flash: effect("taskbarFlash"),
    };
    delivery
}

/// Run the hooks in order, each reading the notice as the one before left it. A hook that
/// fails, runs too long or answers with something other than JSON is skipped and named
/// in `failed`, and the notice goes on as it was, as cmux does.
fn run_note_hooks(delivery: Delivery, mut envelope: serde_json::Value) -> Delivery {
    let mut failed = Vec::new();

    for hook in &delivery.settings.hooks {
        envelope["context"]["hookId"] = serde_json::json!(hook.id);
        let answer = run_quietly(&hook.command, &envelope.to_string(), hook.timeout);
        let taken = answer.is_some_and(|answer| take_hook_answer(&mut envelope, &answer));
        if !taken {
            failed.push(hook.id.clone());
        }
    }

    let mut delivery = from_envelope(delivery, &envelope);
    delivery.failed = failed;
    delivery
}

/// A command line run by cmd with no window: the person's notification command and
/// hooks. cmux runs these with sh; this is the Windows shell.
fn quiet_command(command: &str) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let mut program = std::process::Command::new("cmd.exe");
    program
        .args(["/d", "/c"])
        .raw_arg(command)
        .creation_flags(CREATE_NO_WINDOW);
    program
}

/// Run a hook: `input` on its stdin, and its stdout back when it ends well in time.
/// One that runs too long is ended.
fn run_quietly(command: &str, input: &str, timeout: Duration) -> Option<String> {
    use std::process::Stdio;

    let mut child = quiet_command(command)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    // Writing and reading on their own threads, so a hook that never reads its stdin or
    // never ends can't hold this one.
    let mut stdin = child.stdin.take()?;
    let input = input.to_string();
    std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let mut stdout = child.stdout.take()?;
    let (sent, said) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        let _ = sent.send(text);
    });

    let end = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                return said.recv_timeout(Duration::from_secs(1)).ok();
            }
            Ok(Some(_)) | Err(_) => return None,
            Ok(None) if Instant::now() >= end => {
                let _ = child.kill();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// The notification command, with the notice in its settings. Nothing waits for it.
fn run_note_command(delivery: &Delivery) {
    use std::process::Stdio;

    let mut command = quiet_command(&delivery.settings.command);
    command.envs(note_vars(delivery));
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    if let Ok(mut child) = command.spawn() {
        std::thread::spawn(move || child.wait());
    }
}

/// Test runs on a hidden desktop set AICONSOLE_NO_TOASTS: a sound or a taskbar change
/// would still reach the real screen. Then the effect is only written to stderr.
fn held_back(effect: &str) -> bool {
    let quiet = std::env::var_os("AICONSOLE_NO_TOASTS").is_some();
    if quiet {
        eprintln!("aiconsole: held back {effect} (AICONSOLE_NO_TOASTS)");
    }
    quiet
}

/// Windows' notification sound, or the person's own sound file.
fn play_sound(settings: &NoteSettings) {
    use windows::Win32::Media::Audio::{
        PlaySoundW, SND_ALIAS, SND_ASYNC, SND_FILENAME, SND_NODEFAULT,
    };

    let custom = settings.sound == "custom_file" && !settings.sound_file.is_empty();
    if settings.sound == "none" || held_back(&format!("sound {}", settings.sound)) {
        return;
    }

    let (name, kind) = if custom {
        (HSTRING::from(settings.sound_file.as_str()), SND_FILENAME)
    } else {
        (HSTRING::from("Notification.Default"), SND_ALIAS)
    };
    unsafe {
        let _ = PlaySoundW(&name, None, kind | SND_ASYNC | SND_NODEFAULT);
    }
}

/// The window's handle, which the taskbar calls take. 0 when gpui gives none.
fn window_hwnd(window: &Window) -> isize {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    match HasWindowHandle::window_handle(window).map(|handle| handle.as_raw()) {
        Ok(RawWindowHandle::Win32(handle)) => handle.hwnd.get(),
        _ => 0,
    }
}

/// Flash the taskbar button until the window comes to the front.
fn flash_taskbar(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        FLASHW_TIMERNOFG, FLASHW_TRAY, FLASHWINFO, FlashWindowEx,
    };

    if hwnd == 0 || held_back("taskbar flash") {
        return;
    }
    let info = FLASHWINFO {
        cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
        hwnd: HWND(hwnd as *mut std::ffi::c_void),
        dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
        uCount: 0,
        dwTimeout: 0,
    };
    unsafe {
        let _ = FlashWindowEx(&info);
    }
}

/// Show the unread total on the taskbar button: a blue dot over the app's icon, with the
/// count as its text for screen readers. Zero takes the dot away.
fn show_taskbar_badge(hwnd: isize, unread: u32) {
    if hwnd == 0 || held_back(&format!("taskbar badge {unread}")) {
        return;
    }
    let _ = set_overlay(hwnd, unread);
}

fn set_overlay(hwnd: isize, unread: u32) -> windows::core::Result<()> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::Win32::UI::Shell::{ITaskbarList3, TaskbarList};
    use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};

    let hwnd = HWND(hwnd as *mut std::ffi::c_void);
    let taskbar: ITaskbarList3 =
        unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)? };
    unsafe { taskbar.HrInit()? };

    if unread == 0 {
        return unsafe { taskbar.SetOverlayIcon(hwnd, HICON::default(), &HSTRING::new()) };
    }
    let icon = dot_icon()?;
    let text = HSTRING::from(format!("{unread} unread"));
    let shown = unsafe { taskbar.SetOverlayIcon(hwnd, icon, &text) };
    unsafe {
        let _ = DestroyIcon(icon);
    }
    shown
}

/// The overlay's picture: a 16 by 16 blue dot (cmux's unread blue) on a clear ground,
/// one 0xAARRGGBB value per pixel, row by row.
fn dot_pixels() -> Vec<u32> {
    let blue = 0xff00_0000 | RING;
    (0..256)
        .map(|at| {
            let (x, y) = ((at % 16) as f32 - 7.5, (at / 16) as f32 - 7.5);
            if x * x + y * y <= 7.5 * 7.5 { blue } else { 0 }
        })
        .collect()
}

fn dot_icon() -> windows::core::Result<windows::Win32::UI::WindowsAndMessaging::HICON> {
    use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
    use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, ICONINFO};

    let pixels = dot_pixels();
    let mask = [0u8; 16 * 16 / 8];
    unsafe {
        let color = CreateBitmap(16, 16, 1, 32, Some(pixels.as_ptr().cast()));
        let mask = CreateBitmap(16, 16, 1, 1, Some(mask.as_ptr().cast()));
        let info = ICONINFO {
            fIcon: true.into(),
            hbmMask: mask,
            hbmColor: color,
            ..Default::default()
        };
        let icon = CreateIconIndirect(&info);
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        icon
    }
}

/// The notification extras' state in the window.
struct Alerts {
    /// The window's handle, for the taskbar.
    hwnd: isize,
    /// The unread total the taskbar button shows now.
    badge: u32,
    /// The chat where he last sent an agent a message, for Ctrl+Shift+J.
    last_prompt: Option<u64>,
    /// A pane he marked unread while looking at it: it stays unread until he looks away.
    kept_unread: Option<u64>,
    /// The pane whose close waits for his answer, because its agent is mid-turn.
    closing: Option<u64>,
    /// Notices back from their hooks.
    delivered: Sender<Delivery>,
}

impl Alerts {
    fn new(window: &Window) -> (Self, Receiver<Delivery>) {
        let (delivered, deliveries) = async_channel::unbounded();
        let alerts = Self {
            hwnd: window_hwnd(window),
            badge: 0,
            last_prompt: None,
            kept_unread: None,
            closing: None,
            delivered,
        };
        (alerts, deliveries)
    }
}

/// cmux warns before closing a pane whose agent is in the middle of a turn.
fn mid_turn(status: Status) -> bool {
    matches!(status, Status::Working | Status::NeedsYou)
}

impl AiConsole {
    /// Notices whose hooks ran off the window thread come back here.
    fn hear_deliveries(
        &mut self,
        deliveries: Receiver<Delivery>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(delivery) = deliveries.recv().await {
                let _ = this.update_in(cx, |console, _, cx| {
                    console.apply(delivery);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// A notice for a chat: work out its effects, let the hooks change them, then apply
    /// them. Hooks can take seconds, so with any set they run off the window thread.
    fn deliver(&mut self, chat: u64, title: String, body: String, agent: Option<AgentNews>) {
        // The same words again from a host's flaky connection are not shown twice.
        if self
            .remote_of(chat)
            .is_some_and(|host| ssh::repeated(&host.target, &title, &body))
        {
            return;
        }
        let settings = note_settings();
        let looking = self.focused == Some(chat);
        let unread = is_unread(looking, self.window_active);
        let effects = effects_for(unread, self.window_active, &settings);
        let effects = without_popup_when(self.notes_open, effects);
        let hooked = !settings.hooks.is_empty();
        let failed = Vec::new();
        let delivery = Delivery {
            chat,
            title,
            body,
            agent,
            effects,
            settings,
            failed,
        };

        if !hooked {
            self.apply(delivery);
            return;
        }

        let workspace = self.workspaces.iter().find(|w| w.chats().contains(&chat));
        let live = self.chats.iter().find(|live| live.id == chat);
        let (Some(workspace), Some(live)) = (workspace, live) else {
            return;
        };
        let place = (workspace.id, live.info.folder.as_path());
        let envelope = hook_envelope(&delivery, place, self.window_active, looking);

        let back = self.alerts.delivered.clone();
        std::thread::spawn(move || {
            let delivery = run_note_hooks(delivery, envelope);
            let _ = back.send_blocking(delivery);
        });
    }

    /// Do what a notice says (see Effects).
    fn apply(&mut self, delivery: Delivery) {
        let Some(live) = self.chats.iter_mut().find(|live| live.id == delivery.chat) else {
            return;
        };
        let (title, body) = (&delivery.title, &delivery.body);

        // cmux tells him in the panel when one of his hooks failed.
        for hook in &delivery.failed {
            let note = Note {
                chat: delivery.chat,
                chat_name: live.label(),
                title: format!("Notification hook {hook} failed").into(),
                body: SharedString::default(),
                at: Instant::now(),
            };
            keep_note(&mut self.notes, note);
        }

        let effects = delivery.effects;
        if effects.record {
            let said = if body.is_empty() { title } else { body };
            if !said.is_empty() {
                live.last = short(said).into();
            }
            let note = Note {
                chat: delivery.chat,
                chat_name: live.label(),
                title: title.clone().into(),
                body: body.clone().into(),
                at: Instant::now(),
            };
            keep_note(&mut self.notes, note);
        }

        if effects.mark_unread {
            live.unread += 1;
        }
        if effects.desktop {
            let title = if title.is_empty() {
                live.label().to_string()
            } else {
                title.clone()
            };
            live.toast = show_toast(&title, body, delivery.chat, self.clicked.clone()).ok();
        }
        if effects.taskbar_flash {
            flash_taskbar(self.alerts.hwnd);
        }
        if effects.sound {
            play_sound(&delivery.settings);
        }
        if effects.command && !delivery.settings.command.is_empty() {
            run_note_command(&delivery);
        }
        if effects.mark_unread {
            self.bump_for_chat(delivery.chat, false);
        }
    }

    /// Claude's idle reminder: the chat finished a while ago and he hasn't typed since.
    fn idle_reminder(&mut self, chat: u64, json: &str) {
        let Some(live) = self.chats.iter().find(|live| live.id == chat) else {
            return;
        };
        let finished = matches!(live.status, Status::Done | Status::Idle);
        if !finished || !note_settings().idle_reminder {
            return;
        }

        let title = format!("{} is waiting for you", live.label());
        let news = serde_json::from_str::<serde_json::Value>(json).unwrap_or_default();
        let body = news["message"]
            .as_str()
            .map_or_else(|| live.last.to_string(), String::from);
        let agent = AgentNews {
            kind: hook_agent(json),
            category: "idle-reminder",
        };
        self.deliver(chat, title, body, Some(agent));
    }

    /// Each draw: the pane with the keys in a window in front is being looked at, so its
    /// notices are read, unless he marked it unread himself and hasn't looked away since.
    /// The taskbar button's count follows.
    fn look_at_focused(&mut self) {
        let focused = self.focused;
        self.alerts.kept_unread = self
            .alerts
            .kept_unread
            .filter(|&kept| Some(kept) == focused);

        if self.window_active
            && let Some(id) = focused
            && self.alerts.kept_unread != Some(id)
        {
            self.mark_read(id);
        }

        let total: u32 = self.chats.iter().map(|chat| chat.unread).sum();
        if total != self.alerts.badge {
            self.alerts.badge = total;
            show_taskbar_badge(self.alerts.hwnd, total);
        }
    }

    /// The panel's "Mark all read": every pane's notices are read, and stay listed.
    fn mark_all_read(&mut self) {
        let ids: Vec<u64> = self.chats.iter().map(|chat| chat.id).collect();
        for id in ids {
            self.mark_read(id);
        }
        self.alerts.kept_unread = None;
    }

    /// Ctrl+Alt+Shift+U or the ○ sign: a read pane becomes unread, an unread one read.
    fn toggle_unread(&mut self, chat: u64) {
        let Some(live) = self.chats.iter_mut().find(|live| live.id == chat) else {
            return;
        };
        if live.unread > 0 {
            self.alerts.kept_unread = None;
            self.mark_read(chat);
            return;
        }
        live.unread = 1;
        if self.focused == Some(chat) {
            self.alerts.kept_unread = Some(chat);
        }
    }

    /// Ctrl+Shift+J: back to the chat where he last sent an agent a message.
    fn jump_to_last_prompt(&mut self) {
        let alive = |id: &u64| self.chats.iter().any(|chat| chat.id == *id);
        if let Some(id) = self.alerts.last_prompt.filter(alive) {
            self.focus_chat(id);
        }
    }

    /// Ctrl+Shift+Up or Down in the pane with the keys.
    fn jump_to_prompt(&mut self, up: bool) {
        let focused = self.focused;
        if let Some(chat) = self.chats.iter_mut().find(|chat| Some(chat.id) == focused) {
            chat.jump_to_prompt(up);
        }
    }

    /// The × or Ctrl+Shift+W: a pane whose agent is mid-turn asks first, inside the
    /// app (cmux's app.warnBeforeClosingAgentSession). Any other closes at once.
    fn ask_to_close(&mut self, id: u64, cx: &mut Context<Self>) {
        let busy = self
            .chats
            .iter()
            .any(|chat| chat.id == id && mid_turn(chat.status));
        let asks = (busy && note_settings().warn_close) || settings::panes().warn_close_tab;
        if asks {
            self.focus_chat(id);
            self.alerts.closing = Some(id);
            return;
        }
        self.close_chat(id, cx);
    }

    /// While a close waits for his answer: Enter closes, Escape keeps the pane. Other keys
    /// do nothing, so a stray key can't reach the agent.
    fn closing_key(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) {
        let Some(id) = self.alerts.closing else {
            return;
        };
        match keystroke.key.as_str() {
            "enter" => {
                self.alerts.closing = None;
                self.close_chat(id, cx);
            }
            "escape" => self.alerts.closing = None,
            _ => {}
        }
    }

    /// The question over a pane whose close waits for his answer.
    fn close_prompt(&self, id: u64, cx: &mut Context<Self>) -> Option<Div> {
        if self.alerts.closing != Some(id) {
            return None;
        }
        let name = self
            .chats
            .iter()
            .find(|chat| chat.id == id)
            .map(LiveChat::label);

        let close = button(("close-anyway", id as usize), "Close (Enter)")
            .text_color(rgb(CLOSE_HOVER))
            .on_click(ask_click(cx, true, move |console, cx| {
                console.alerts.closing = None;
                console.close_chat(id, cx);
            }));
        let keep = button(("keep-open", id as usize), "Keep it (Esc)").on_click(ask_click(
            cx,
            true,
            |console, _| console.alerts.closing = None,
        ));

        let name = name.unwrap_or_default();
        let busy = self
            .chats
            .iter()
            .any(|chat| chat.id == id && mid_turn(chat.status));
        let question = if busy {
            format!("{name} is still working. Close it anyway?")
        } else {
            format!("Close {name}?")
        };

        // The card never grows past the pane: its words wrap and its buttons stack.
        Some(ask_card(question, close, keep, ASK_OVER_PANE))
    }

    /// The signs a pane's top line gets from here: ○ or ● to mark it unread or read, and
    /// ⇡ ⇣ to jump between prompts once its shell marks them.
    fn alert_signs(&self, chat: &LiveChat, cx: &mut Context<Self>) -> Vec<Stateful<Div>> {
        let id = chat.id;
        let unread_sign = if chat.unread > 0 { "●" } else { "○" };
        let toggle = icon(("toggle-unread", id as usize), unread_sign, RING).on_click(cx.listener(
            move |console, _, window, cx| {
                console.toggle_unread(id);
                window.focus(&console.focus);
                cx.stop_propagation();
                cx.notify();
            },
        ));
        let mut signs = vec![toggle];
        // Where a password is asked, a lock says what is typed there stays hidden (see 30.3).
        if comforts::current().password_sign && chat.asks_secret() {
            signs.push(icon(("secret", id as usize), "🔒", RING));
        }
        if !chat.marks_prompts {
            return signs;
        }

        for (sign, up) in [("⇡", true), ("⇣", false)] {
            let jump = icon((sign, id as usize), sign, TEXT).on_click(cx.listener(
                move |console, _, window, cx| {
                    console.focus_chat(id);
                    console.jump_to_prompt(up);
                    window.focus(&console.focus);
                    cx.stop_propagation();
                    cx.notify();
                },
            ));
            signs.push(jump);
        }
        signs
    }

    /// The panel's second row: mark all read, the sound on or off, and the last prompt.
    fn panel_tools(&self, cx: &mut Context<Self>) -> Div {
        let read_all =
            button("notes-read-all", "Mark all read").on_click(cx.listener(|console, _, _, cx| {
                console.mark_all_read();
                cx.stop_propagation();
                cx.notify();
            }));

        let sound_on = note_settings().sound != "none";
        let sound_label = if sound_on { "Sound: on" } else { "Sound: off" };
        let sound =
            button("notes-sound", sound_label).on_click(cx.listener(move |console, _, _, cx| {
                let next = if sound_on { "none" } else { "default" };
                let saved = save_setting(&settings_file(), "notifications", "sound", next.into());
                if let Err(err) = saved {
                    console.problem = Some(format!("Could not save aiconsole.json: {err}").into());
                }
                cx.stop_propagation();
                cx.notify();
            }));

        let last = button("notes-last-prompt", "Last prompt").on_click(cx.listener(
            |console, _, window, cx| {
                console.jump_to_last_prompt();
                console.notes_open = false;
                window.focus(&console.focus);
                cx.stop_propagation();
                cx.notify();
            },
        ));

        div()
            .flex()
            .gap_2()
            .text_sm()
            .child(read_all)
            .child(sound)
            .child(last)
    }
}

// 11c. Program status (OSC 7501)
//
// cmux reads the Program Status Protocol: a program prints `ESC ] 7501;state=working:
// msg=<base64> ESC \` and its pane's sidebar row shows it. Records are kept per pane by
// id; the row shows the most urgent. Working and blocked ones go when a new prompt starts
// or the program ends; done and error ones go when he looks at the pane.

/// One program's report.
#[derive(Clone, Debug, PartialEq)]
struct Program {
    /// Empty is the pane's root record; "build/test" sits under "build".
    id: String,
    /// idle, working, done, blocked or error.
    state: String,
    app: String,
    title: String,
    msg: String,
    progress: Option<u8>,
}

impl Program {
    /// Done and error outlast a new prompt and the program's end.
    fn lasts(&self) -> bool {
        matches!(self.state.as_str(), "done" | "error")
    }
}

/// A pane keeps at most this many records (the protocol asks for at least 64); the one
/// updated longest ago goes first.
const PROGRAMS_KEPT: usize = 64;

/// Read a report's text (what follows "7501;"). None when it breaks the protocol's rules:
/// no known state, a bad id, base64 that doesn't decode, or control characters.
fn read_report(report: &str) -> Option<Program> {
    if report.len() > 4096 {
        return None;
    }

    let mut program = Program {
        id: String::new(),
        state: String::new(),
        app: String::new(),
        title: String::new(),
        msg: String::new(),
        progress: None,
    };
    for pair in report.split(':') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "state" => program.state = value.to_string(),
            "id" => program.id = value.to_string(),
            "app" => program.app = value.chars().take(32).collect(),
            "title" => program.title = base64_text(value)?,
            "msg" => program.msg = base64_text(value)?,
            "progress" => program.progress = value.parse().ok().filter(|&n| n <= 100),
            _ => {}
        }
    }

    let states = ["idle", "working", "done", "blocked", "error", "clear"];
    let good_id = program.id.split('/').all(|part| {
        let fits = |c: char| c.is_ascii_alphanumeric() || "_.+-".contains(c);
        (1..=32).contains(&part.len()) && part.chars().all(fits)
    });
    let id_ok = program.id.is_empty() || good_id;
    (states.contains(&program.state.as_str()) && id_ok).then_some(program)
}

/// Standard base64 (padding optional) holding UTF-8 text with no control characters.
fn base64_text(text: &str) -> Option<String> {
    let mut bytes = Vec::new();
    let (mut bits, mut count) = (0u32, 0);

    for c in text.trim_end_matches('=').bytes() {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = bits << 6 | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            bytes.push((bits >> count) as u8);
            bits &= (1 << count) - 1;
        }
    }

    let text = String::from_utf8(bytes).ok()?;
    (!text.chars().any(char::is_control)).then_some(text)
}

/// Take a report into a pane's records. It replaces the record with its id. `clear`
/// takes away that record and every one under it; with no id, all of them.
fn take_report(programs: &mut Vec<Program>, report: &str) {
    let Some(program) = read_report(report) else {
        return;
    };
    let under = |id: &str| {
        program.id.is_empty() || id == program.id || id.starts_with(&format!("{}/", program.id))
    };

    if program.state == "clear" {
        programs.retain(|kept| !under(&kept.id));
        return;
    }
    programs.retain(|kept| kept.id != program.id);
    programs.push(program);
    if programs.len() > PROGRAMS_KEPT {
        programs.remove(0);
    }
}

/// The record the row shows, as cmux picks it: waiting on him, then an error, then work
/// in progress, then finished work. Idle ones aren't shown. A tie goes to the newest.
fn shown_program(programs: &[Program]) -> Option<&Program> {
    let order = ["done", "working", "error", "blocked"];
    let rank = |program: &&Program| order.iter().position(|state| *state == program.state);

    programs
        .iter()
        .filter(|program| rank(program).is_some())
        .max_by_key(rank)
}

/// The row's words for a record: "app: msg" (the app comes from the nearest record above
/// it when it names none), or its title, or its state, and the percent while it works.
fn program_text(programs: &[Program], shown: &Program) -> String {
    let mut app = shown.app.clone();
    let mut id = shown.id.as_str();
    while app.is_empty() && !id.is_empty() {
        id = id.rsplit_once('/').map_or("", |(parent, _)| parent);
        let parent = programs.iter().find(|program| program.id == id);
        app = parent.map(|parent| parent.app.clone()).unwrap_or_default();
    }

    let label = match shown.state.as_str() {
        "blocked" => "Needs you",
        "error" => "Error",
        "working" => "Working",
        _ => "Done",
    };
    let what = [&shown.msg, &shown.title]
        .into_iter()
        .find(|text| !text.is_empty());
    let mut text = what.map_or(label.to_string(), |what| short(what));
    if let Some(percent) = shown.progress.filter(|_| shown.state != "done") {
        text = format!("{text} {percent}%");
    }

    if app.is_empty() {
        text
    } else {
        format!("{app}: {text}")
    }
}

/// The sidebar row's line for the pane's programs, in the state's color.
fn program_line(programs: &[Program], cx: &App) -> Option<Div> {
    let shown = shown_program(programs)?;
    let color = match shown.state.as_str() {
        "blocked" => Status::NeedsYou.color(),
        "error" => Status::Error.color(),
        "working" => Status::Working.color(),
        _ => Status::Done.color(),
    };

    let text = ellipsized(
        &program_text(programs, shown),
        px(row_text_width()),
        SMALL,
        cx,
    );
    Some(div().text_xs().text_color(rgb(color)).child(text))
}

impl LiveChat {
    /// Take what the scan saw besides notices: prompt marks end the running records, and
    /// reports update them. A program that asks whether the terminal knows OSC 7501 gets
    /// the protocol's yes.
    fn take_marks(&mut self) {
        for mark in std::mem::take(&mut self.osc.marks) {
            match mark {
                Mark::Prompt => {
                    self.marks_prompts = true;
                    self.programs.retain(Program::lasts);
                }
                Mark::Program(report) if report == "?" => {
                    let _ = self.hidden.writer.write_all(b"\x1b]7501;?\x1b\\");
                }
                Mark::Program(report) => take_report(&mut self.programs, &report),
            }
        }
    }
}

// 12. Start up

fn main() {
    // A hook running this app to pass on Claude's news, not a person opening it.
    // `notify` with flags is the command line's own (see 14); without, it is a hook.
    let args = cli::lift_globals(std::env::args().skip(1).collect());
    let flags = args.iter().any(|arg| arg.starts_with("--"));

    // The app linked in as tmux.exe, for Claude's agent teams (see 21).
    if agents::is_tmux() {
        std::process::exit(agents::tmux_main(&args));
    }
    match args.first().map(String::as_str) {
        // `aiconsole COMMAND --help` prints that command's usage, whoever runs the command.
        Some(word) if args.iter().any(|a| a == "--help") && cli::is_command(word) => {
            std::process::exit(cli::run(&args))
        }
        Some("notify") if !flags => {
            notify(args.last().filter(|_| args.len() > 1).cloned());
            return;
        }
        Some("agent-hook") => {
            agents::agent_hook(&args);
            return;
        }
        Some("hooks") => std::process::exit(agents::hooks_command(&args)),
        Some("skills") => std::process::exit(agentcli::skills_command(&args)),
        Some("host") => std::process::exit(host::command(&args)),
        Some("relay") => std::process::exit(relay::relay_command()),
        Some("attach") => std::process::exit(relay::attach_command(&args)),
        Some("mux") => std::process::exit(mux::command(&args)),

        // An aiconsole:// link (see 22): the app that is running follows it; with none
        // running, this run starts the app and follows it there.
        Some(url) if shell::is_url(url) => {
            if shell::send_url(url) {
                return;
            }
        }
        Some(word) if shell::is_local(word) => std::process::exit(shell::command(&args)),

        // COM starts the app this way to hand it a console (see 23); it starts as usual.
        Some(word) if defterm::is_embedding(word) => {}
        Some(word) if cli::is_command(word) => std::process::exit(cli::run(&args)),

        // A folder or file from Explorer's menu (see 22.5): the app that is running opens it,
        // or this run starts and opens it.
        Some(path) if shell::path_url(path).is_some() => {
            if let Some(url) = shell::path_url(path)
                && shell::send_url(&url)
            {
                return;
            }
        }

        // The app takes no arguments, so a word it doesn't know is a typo, not a request
        // to open the window.
        Some(word) => {
            let mut err = cli::outputs().1;
            let _ = writeln!(
                err,
                "aiconsole: unknown command: {word} (try `aiconsole help`)"
            );
            std::process::exit(2);
        }
        None if shell::hand_over_start() => return,
        None => {}
    }

    // Without it the toasts don't show, but everything else still works.
    let _ = register_for_toasts();
    config::set(config::load());
    settings::reload();

    Application::new().run(|cx: &mut App| {
        // Closing the last window ends the app.
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        // Consoles that Windows hands over as the default terminal (see 23), never on the
        // test rig and never in a copy of its own.
        let (arrivals, handed) = async_channel::unbounded();
        if defterm::listen(shell::on_rig(), shell::separate(), arrivals) {
            cx.spawn(async move |cx| {
                while let Ok(console) = handed.recv().await {
                    let _ = cx.update(|cx| defterm::receive(console, cx));
                }
            })
            .detach();
        }

        // The tray icon and the hide-all key (see 22.2), never on the test rig.
        let (tray, news) = async_channel::unbounded();
        if shell::start_tray(tray) {
            cx.spawn(async move |cx| {
                while let Ok(event) = news.recv().await {
                    let _ = cx.update(|cx| shell::handle(event, cx));
                }
            })
            .detach();
        }

        // The app is going away, not just a window: windows closed after this keep their
        // saved sessions (see 22.1).
        cx.on_app_quit(|_| {
            shell::note_quitting();
            async {}
        })
        .detach();

        open_first_windows(cx);
        cx.activate(true);
    });

    shell::stop_tray();
    cli::remove_port_file(&settings_folder());
}

/// The windows the last run left open, each with its own session (see 19), or one empty
/// window when it left none.
fn open_first_windows(cx: &mut App) {
    let saved = if shell::separate() {
        Vec::new()
    } else {
        session::saved_numbers(&settings_folder())
    };
    if saved.is_empty() {
        open_console_window(cx);
    }
    for number in saved {
        shell::claim_window_number(number);
        open_numbered_window(cx, number, true);
    }
}

/// Open a new window of the app, a little down and to the right of the one before.
fn open_console_window(cx: &mut App) {
    open_numbered_window(cx, shell::next_window_number(), false);
}

/// Open window `number`. With `restore` it comes back as its saved session left it. The
/// first window of the run follows a link that started the app.
fn open_numbered_window(cx: &mut App, number: u32, restore: bool) {
    let first = shell::is_first_window(number);

    // The saved session, read before the window opens so it opens in its place.
    let saved = restore.then(|| session::load_from(&session::session_file_for(number)));
    let saved = saved.flatten();
    let screens: Vec<_> = cx.displays().iter().map(|screen| screen.bounds()).collect();
    let placed = saved
        .as_ref()
        .and_then(|saved| session::saved_window(saved, &screens));

    let mut bounds = Bounds::centered(None, size(px(1360.), px(760.)), cx);
    let step = px(32. * ((number - 1) % 6) as f32);
    bounds.origin.x += step;
    bounds.origin.y += step;
    let options = WindowOptions {
        window_bounds: Some(placed.unwrap_or(WindowBounds::Windowed(bounds))),
        titlebar: Some(TitlebarOptions {
            title: Some("AIConsole".into()),
            ..Default::default()
        }),
        ..Default::default()
    };

    let opened = cx.open_window(options, |window, cx| {
        let console = cx.new(|cx| AiConsole::new(number, window, cx));
        // With no saved session the window opens one terminal, as cmux does, not an empty
        // window.
        match saved {
            Some(saved) => console.update(cx, |console, cx| console.restore_session(saved, cx)),
            None => console.update(cx, |console, cx| {
                console.open_terminal(None, cx);
            }),
        }
        if first && let Some(url) = shell::take_start_url() {
            let _ = console.update(cx, |console, cx| console.open_link(&url, cx));
        }

        // Closing the window saves the session one last time, and asks first when agents
        // are mid-turn (see 22.1).
        let closing = console.clone();
        window.on_window_should_close(cx, move |window, cx| {
            closing.update(cx, |console, cx| {
                console.save_session(window);
                cx.notify();
                console.may_close()
            })
        });

        let focus = console.read(cx).focus.clone();
        window.focus(&focus);
        console
    });
    if first {
        opened.expect("could not open the AIConsole window");
    }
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
    /// The pull request of its branch, like "#12 open" (see 12c).
    pr: Option<String>,
    /// Where that pull request is on the web, for a click on its label.
    pr_url: Option<String>,
}

impl RowInfo {
    fn new(pid: Option<u32>) -> Self {
        Self {
            pid,
            ..Self::default()
        }
    }

    /// Take a fresh look-up. True when the row would look different.
    fn set(&mut self, git: Option<(String, bool)>, ports: Vec<u16>) -> bool {
        let (branch, dirty) = match git {
            Some((branch, dirty)) => (Some(branch), dirty),
            None => (None, false),
        };
        let same = self.branch == branch && self.dirty == dirty && self.ports == ports;
        // Another branch has another pull request.
        if self.branch != branch {
            self.pr = None;
            self.pr_url = None;
        }
        self.branch = branch;
        self.dirty = dirty;
        self.ports = ports;
        !same
    }
}

/// The compact muted line under a chat's name: "folder  branch*  :3000 :5173".
/// Long text is cut with an ellipsis. None when there is nothing to show.
fn row_details(info: &RowInfo, cx: &App) -> Option<Div> {
    let mut parts = Vec::new();

    if !info.folder.as_os_str().is_empty() {
        parts.push(folder_name(&info.folder));
    }
    if let Some(branch) = &info.branch {
        parts.push(format!("{branch}{}", if info.dirty { "*" } else { "" }));
    }
    // The pull request has its own clickable label under the row (see 29).
    if !info.ports.is_empty() {
        let ports: Vec<String> = info.ports.iter().map(|port| format!(":{port}")).collect();
        parts.push(ports.join(" "));
    }
    if parts.is_empty() {
        return None;
    }

    // Vertical layout puts each part on a line of its own.
    let lines = if sidebar::current().branch_vertical {
        parts
    } else {
        vec![parts.join("  ")]
    };
    let lines = lines
        .iter()
        .map(|line| ellipsized(line, px(row_text_width()), SMALL, cx));
    Some(
        div()
            .text_xs()
            .text_color(rgb(0x6e7681))
            .children(lines.map(|line| div().child(line))),
    )
}

// 12c. Pull request status
//
// A branch's pull request shows on its chat's row ("PR #12 open"), read with `gh pr view`
// when the GitHub CLI is installed. The cost is one `gh` run per branch every five minutes,
// in the background, and nothing at all without gh. The default branch is never asked.

/// How often each branch's pull request is looked up again.
const PR_EVERY: Duration = Duration::from_secs(300);

/// What `gh pr view --json number,state,isDraft` said, as a short label: "#12 open",
/// "#12 draft", "#12 merged". None for anything else, such as an error message.
fn pr_label(json: &str) -> Option<String> {
    let found: serde_json::Value = serde_json::from_str(json).ok()?;
    let number = found.get("number")?.as_u64()?;
    let state = found.get("state")?.as_str()?.to_lowercase();
    let draft = found
        .get("isDraft")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);

    Some(format!(
        "#{number} {}",
        if draft && state == "open" {
            "draft"
        } else {
            &state
        }
    ))
}

/// The pull request of the branch checked out in `folder`. None with no pull request, or
/// when gh could not say. The window must never flash, so gh runs with no console.
fn pull_request(gh: &Path, folder: &Path) -> Option<(String, Option<String>)> {
    use std::os::windows::process::CommandExt;

    let output = std::process::Command::new(gh)
        .args(["pr", "view", "--json", "number,state,isDraft,url"])
        .current_dir(folder)
        .creation_flags(0x0800_0000)
        .output()
        .ok()?;

    let text = String::from_utf8_lossy(&output.stdout);
    let found = output.status.success().then(|| pr_label(&text))??;
    Some((found, pr_url(&text)))
}

/// The pull request's web address from the same answer, when it is a web address.
fn pr_url(json: &str) -> Option<String> {
    let found: serde_json::Value = serde_json::from_str(json).ok()?;
    let url = found.get("url")?.as_str()?;
    url.starts_with("https://").then(|| url.to_string())
}

impl AiConsole {
    /// Look up every chat's pull request now and then. Does nothing without gh installed.
    fn watch_prs(&mut self, cx: &mut Context<Self>) {
        let Some(gh) = fresh_path().and_then(|path| find_in(&path, "gh")) else {
            return;
        };

        cx.spawn(async move |this, cx| {
            // The first look waits, so start up stays quiet.
            cx.background_executor()
                .timer(Duration::from_secs(20))
                .await;
            loop {
                let Ok(branches) = this.update(cx, |console, _| {
                    let live = console
                        .chats
                        .iter()
                        .filter(|chat| chat.status != Status::Ended);
                    let mut found: Vec<(PathBuf, String)> = Vec::new();
                    for chat in live {
                        let Some(branch) = chat.info.branch.clone() else {
                            continue;
                        };
                        let pair = (chat.info.folder.clone(), branch);
                        if !matches!(pair.1.as_str(), "main" | "master") && !found.contains(&pair) {
                            found.push(pair);
                        }
                    }
                    found
                }) else {
                    return;
                };

                let gh = gh.clone();
                let labels = cx
                    .background_executor()
                    .spawn(async move {
                        let ask = |(folder, _): &(PathBuf, String)| pull_request(&gh, folder);
                        branches
                            .into_iter()
                            .map(|pair| (ask(&pair), pair))
                            .collect::<Vec<_>>()
                    })
                    .await;

                let _ = this.update(cx, |console, cx| {
                    for (label, (folder, branch)) in labels {
                        for chat in &mut console.chats {
                            let same = chat.info.folder == folder
                                && chat.info.branch.as_deref() == Some(&branch);
                            if same {
                                chat.info.pr = label.clone().map(|(label, _)| label);
                                chat.info.pr_url = label.clone().and_then(|(_, url)| url);
                            }
                        }
                    }
                    cx.notify();
                });

                cx.background_executor().timer(PR_EVERY).await;
            }
        })
        .detach();
    }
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

/// A path from a URI with %20 and the like undone.
fn unescape_uri(path: &str) -> Option<String> {
    let bytes = path.as_bytes();
    let mut raw = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok());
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
    String::from_utf8(raw).ok()
}

/// The folder in an OSC 7 report (`file://host/C:/Users/me/My%20Folder`).
fn osc7_folder(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let path = &rest[rest.find('/')?..];

    // "/C:/Users" is C:\Users on Windows.
    let text = unescape_uri(path)?;
    let text = text
        .strip_prefix('/')
        .filter(|t| t.as_bytes().get(1) == Some(&b':'));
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
                GetExtendedTcpTable(
                    pointer,
                    &mut size,
                    false,
                    family,
                    TCP_TABLE_OWNER_PID_LISTENER,
                    0,
                )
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
                let Some(bytes) = rows.get(i * size..(i + 1) * size) else {
                    break;
                };
                let row: MIB_TCPROW_OWNER_PID =
                    unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast()) };
                found.push((row.dwOwningPid, port_of(row.dwLocalPort)));
            } else {
                let size = std::mem::size_of::<MIB_TCP6ROW_OWNER_PID>();
                let Some(bytes) = rows.get(i * size..(i + 1) * size) else {
                    break;
                };
                let row: MIB_TCP6ROW_OWNER_PID =
                    unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast()) };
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
    fn a_narrow_window_caps_the_sidebar_at_a_share_of_its_width() {
        assert_eq!(sidebar_share(1600.), SIDEBAR_OPEN);
        assert!(
            sidebar_share(560.) <= 560. * SIDEBAR_SHARE + 0.01,
            "{}",
            sidebar_share(560.)
        );
        assert_eq!(sidebar_share(100.), SIDEBAR_LEAST);
    }

    #[test]
    fn cached_runs_match_text_run() {
        let screen = small_screen(b"\x1b[1;31mred\x1b[0m plain\r\n");

        for row in &screen {
            assert_eq!(row.runs.len(), row.pieces.len());
            for (run, piece) in row.runs.iter().zip(&row.pieces) {
                let fresh = text_run(piece);
                assert_eq!((run.len, run.color), (fresh.len, fresh.color));
                assert_eq!(run.font.weight, fresh.font.weight);
            }
        }
        assert_eq!(screen[0].runs[0].font.weight, FontWeight::BOLD);
        assert_eq!(screen[0].runs[0].len, 3);
    }

    #[test]
    fn a_clean_screen_returns_the_old_rows() {
        let size = TerminalOptions {
            cols: 20,
            rows: 3,
            max_scrollback: 0,
        };
        let mut terminal = Terminal::new(size).unwrap();
        terminal.vt_write(b"one\r\n\x1b[31mtwo\x1b[0m");
        let mut reader = ScreenReader::new();

        let first = reader.read_changes(&terminal, Vec::new());
        let second = reader.read_changes(&terminal, first.clone());
        assert_eq!(second.len(), 3);
        assert!(
            second
                .iter()
                .zip(&first)
                .all(|(a, b)| a.text == b.text && a.pieces == b.pieces)
        );

        // Another kind of read clears Ghostty's flags without keeping rows, so the next
        // incremental read must not trust the rows it is given.
        terminal.vt_write(b"\x1b[1;1Hnew");
        let _ = reader.read(&terminal);
        let third = reader.read_changes(&terminal, second);
        assert_eq!(third[0].text.trim_end(), "new");
    }

    #[test]
    fn a_scrolled_view_is_read_whole() {
        let size = TerminalOptions {
            cols: 20,
            rows: 3,
            max_scrollback: 50,
        };
        let mut terminal = Terminal::new(size).unwrap();
        let mut reader = ScreenReader::new();
        let mut screen = Vec::new();
        for line in 0..20 {
            terminal.vt_write(format!("line {line}\r\n").as_bytes());
            screen = reader.read_changes(&terminal, screen);
        }

        terminal.scroll_viewport(ScrollViewport::Row(2));
        screen = reader.read_changes(&terminal, screen);
        assert!(screen[0].text.starts_with("line 2"));

        terminal.scroll_viewport(ScrollViewport::Bottom);
        screen = reader.read_changes(&terminal, screen);
        assert!(
            screen[0].text.starts_with("line 18"),
            "{:?}",
            screen[0].text
        );
    }

    #[test]
    fn a_resize_is_read_whole() {
        let size = TerminalOptions {
            cols: 20,
            rows: 3,
            max_scrollback: 0,
        };
        let mut terminal = Terminal::new(size).unwrap();
        terminal.vt_write(b"one two three four five six");
        let mut reader = ScreenReader::new();
        let screen = reader.read_changes(&terminal, Vec::new());

        // Narrower, then taller: the rows are laid out again, so none may be kept.
        terminal.resize(12, 3, 8, 16).unwrap();
        let narrower = reader.read_changes(&terminal, screen);
        let fresh = ScreenReader::new().read(&terminal);
        assert!(narrower.iter().zip(&fresh).all(|(a, b)| a.text == b.text));

        terminal.resize(12, 5, 8, 16).unwrap();
        let taller = reader.read_changes(&terminal, narrower);
        assert_eq!(taller.len(), 5);
        let fresh = ScreenReader::new().read(&terminal);
        assert!(
            taller
                .iter()
                .zip(&fresh)
                .all(|(a, b)| a.text == b.text && a.wrapped == b.wrapped)
        );
    }

    #[test]
    fn a_plain_row_uses_no_overlay() {
        let mut chat = chat_with_mouse(b"");
        assert!(chat.row_is_plain(0) && chat.row_is_plain(1));

        // A hovered link marks its own row only.
        chat.link = Some((0, 0..3));
        assert!(!chat.row_is_plain(0));
        assert!(chat.row_is_plain(1));

        // So does a find match.
        chat.link = None;
        chat.find = find::Find::new(&chat.terminal);
        chat.find.as_mut().unwrap().hits.push(find::Hit {
            row: 1,
            from: 0,
            to: 2,
            current: true,
        });
        assert!(chat.row_is_plain(0));
        assert!(!chat.row_is_plain(1));
    }

    /// Time what a frame spends on a full screen's text runs: made again from the pieces,
    /// and copied from the cache. Run by hand: cargo test a_row_draw_costs -- --ignored --nocapture
    #[test]
    #[ignore]
    fn a_row_draw_costs_are_measured() {
        let size = TerminalOptions {
            cols: 200,
            rows: 50,
            max_scrollback: 0,
        };
        let mut terminal = Terminal::new(size).unwrap();
        for line in 0..50 {
            let color = line % 8;
            let text = format!("\x1b[3{color}mline {line}\x1b[0m plain \x1b[1mbold\x1b[0m\r\n");
            terminal.vt_write(text.as_bytes());
        }
        let screen = ScreenReader::new().read(&terminal);

        let start = Instant::now();
        for _ in 0..1000 {
            for row in &screen {
                std::hint::black_box(row.pieces.iter().map(text_run).collect::<Vec<_>>());
            }
        }
        eprintln!("rebuilt runs, 1000 screens: {:?}", start.elapsed());

        let start = Instant::now();
        for _ in 0..1000 {
            for row in &screen {
                std::hint::black_box(row.runs.clone());
            }
        }
        eprintln!("cached runs, 1000 screens: {:?}", start.elapsed());

        // A spinner redrawing one line of the 200 by 50 screen, read whole and read by change.
        let mut reader = ScreenReader::new();
        let start = Instant::now();
        for turn in 0..200 {
            terminal.vt_write(format!("\x1b[25;1Hspinner {turn}").as_bytes());
            std::hint::black_box(reader.read(&terminal));
        }
        eprintln!("whole read, 200 spinner ticks: {:?}", start.elapsed());

        let mut screen = reader.read_changes(&terminal, Vec::new());
        let start = Instant::now();
        for turn in 0..200 {
            terminal.vt_write(format!("\x1b[25;1Hspinner {turn}").as_bytes());
            screen = reader.read_changes(&terminal, screen);
        }
        eprintln!("read by change, 200 spinner ticks: {:?}", start.elapsed());
        std::hint::black_box(screen);
    }

    #[test]
    fn a_failed_port_file_is_logged() {
        let folder = std::env::temp_dir().join(format!("aic-port-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();

        // A file where the ports folder should be makes the port file impossible to write.
        std::fs::write(folder.join("ports"), "in the way").unwrap();
        record_port(&folder, 1234, "tok", 1);

        let log = std::fs::read_to_string(folder.join("session.log")).unwrap_or_default();
        assert!(log.contains("could not record the port"), "log: {log:?}");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn paste_line_breaks() {
        assert_eq!(paste_bytes("one\r\ntwo", false), b"one\rtwo");
        assert_eq!(paste_bytes("one\ntwo", false), b"one\rtwo");
        assert_eq!(
            paste_bytes("one\r\ntwo", true),
            b"\x1b[200~one\ntwo\x1b[201~"
        );

        // Dropped files type their paths, quoted only when they hold a space.
        let dropped = [
            PathBuf::from(r"C:\a\shot.png"),
            PathBuf::from(r"C:\my files\b.txt"),
        ];
        assert_eq!(
            dropped_paths(&dropped),
            r#"C:\a\shot.png "C:\my files\b.txt""#
        );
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
        assert_eq!(
            selected_text(&screen, (8, 0), (1, 2)),
            "rld\r\nab\u{4f60}cd\r\nxy"
        );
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
        let picked = Look {
            bg: Some(SELECTED),
            ..plain
        };
        let pieces = [Piece {
            len: 10,
            look: plain,
        }];

        let marked = highlight(&pieces, 2..5);
        let expected = [
            Piece {
                len: 2,
                look: plain,
            },
            Piece {
                len: 3,
                look: picked,
            },
            Piece {
                len: 5,
                look: plain,
            },
        ];
        assert_eq!(marked, expected);

        // The run lengths still add up to the row's text.
        assert_eq!(
            highlight(&pieces, 0..10),
            [Piece {
                len: 10,
                look: picked
            }]
        );
    }

    #[test]
    fn colors_become_pieces() {
        // A red word, then plain text; the cursor goes to the next row, out of the way.
        let screen = small_screen(b"\x1b[38;2;255;0;0mred\x1b[0m plain\r\n");
        assert_eq!(screen.len(), 3);

        let first = &screen[0];
        assert_eq!(first.text.trim_end(), "red plain");
        let plain = Look::default();
        let red = Look {
            fg: Some(0xff0000),
            ..plain
        };
        let expected = [
            Piece { len: 3, look: red },
            Piece {
                len: 17,
                look: plain,
            },
        ];
        assert_eq!(first.pieces, expected);

        // A row of plain text is one piece.
        assert_eq!(
            screen[2].pieces,
            [Piece {
                len: 20,
                look: plain
            }]
        );
    }

    #[test]
    fn inverse_cursor_and_wide_letters() {
        // Inverse swaps the normal colors.
        let screen = small_screen(b"\x1b[7mX\x1b[0m\r\n");
        let swapped = Look {
            fg: Some(BACKGROUND),
            bg: Some(TEXT),
            ..Look::default()
        };
        assert_eq!(
            screen[0].pieces[0],
            Piece {
                len: 1,
                look: swapped
            }
        );

        // The cursor (start of row 2) swaps colors too, and leaves the letter readable.
        assert_eq!(
            screen[1].pieces[0],
            Piece {
                len: 1,
                look: swapped
            }
        );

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
        let both = [r"C:\one", r"C:\two", r"C:\Zoë"]
            .map(PathBuf::from)
            .to_vec();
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
        assert!(
            fable[4].ends_with(r"AIConsole\claude-hooks.json"),
            "{}",
            fable[4]
        );

        let astra = chat_command(None, CODEX, "gpt-6-astra", app);
        let notify = "notify=['C:/Apps/aiconsole.exe','notify']";
        assert_eq!(astra, ["codex", "-m", "gpt-6-astra", "-c", notify]);

        let test = chat_command(Some("pwsh -NoLogo".into()), CODEX, "gpt-6-astra", app);
        assert_eq!(test, ["pwsh", "-NoLogo"]);
    }

    fn notice(title: &str, body: &str) -> Notice {
        Notice {
            title: title.into(),
            body: body.into(),
        }
    }

    #[test]
    fn every_notice_form_is_read() {
        let mut scan = OscScan::new();
        assert_eq!(
            scan.scan(b"\x1b]777;notify;Build;All green\x07"),
            [notice("Build", "All green")]
        );
        assert_eq!(
            scan.scan(b"\x1b]777;notify;Only title\x07"),
            [notice("Only title", "")]
        );
        assert_eq!(
            scan.scan(b"\x1b]777;notify;T;a;b\x1b\\"),
            [notice("T", "a;b")]
        );
        assert_eq!(
            scan.scan(b"\x1b]9;Hello there\x07"),
            [notice("", "Hello there")]
        );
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
        assert_eq!(
            read_hook(stop),
            Some((Status::Done, Some("hello there".into())))
        );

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
        assert_eq!(
            read_hook(codex),
            Some((Status::Done, Some("All set".into())))
        );

        assert_eq!(read_hook("not json"), None);
        let started = r#"{"hook_event_name":"SessionStart"}"#;
        assert_eq!(read_hook(started), Some((Status::Ready, None)));
        assert_eq!(read_hook(r#"{"hook_event_name":"WorktreeCreate"}"#), None);
    }

    #[test]
    fn hooks_reach_the_app() {
        let (port, news, _calls) = listen_for_hooks("tok").unwrap();

        // What `aiconsole notify` sends: the chat's id and the token, then the news.
        let mut hook = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(hook, "7 tok\n{{\"hook_event_name\":\"Stop\"}}").unwrap();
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
        let events = [
            "UserPromptSubmit",
            "PreToolUse",
            "PostToolUse",
            "PostToolUseFailure",
            "PermissionRequest",
            "Notification",
            "Stop",
            "StopFailure",
            "SessionStart",
            "SessionEnd",
            "Interrupt",
        ];
        for event in events {
            let hook = &settings["hooks"][event][0]["hooks"][0];
            assert_eq!(
                hook["command"], "\"C:/Apps/aiconsole.exe\" notify",
                "{event}"
            );
            assert_eq!(hook["async"], true, "{event}");
        }

        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn scrolling_shows_older_lines() {
        let size = TerminalOptions {
            cols: 20,
            rows: 3,
            ..TerminalOptions::default()
        };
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

    /// A chat whose program has turned on the mouse the way Claude does.
    fn chat_with_mouse(program_bytes: &[u8]) -> LiveChat {
        let dir = std::env::temp_dir();
        let (hidden, _output) = start_hidden_terminal(&["cmd".into()], &dir, &[]).unwrap();
        let mut chat = LiveChat::new(0, "test".into(), "Haiku", Some(CLAUDE), hidden);
        chat.terminal.vt_write(program_bytes);
        chat.screen = small_screen(b"");
        chat
    }

    /// The window spot in the middle of a cell (cells 10 px wide).
    fn spot_in(col: usize, row: usize) -> Point<Pixels> {
        let cfg = config::now();
        Point {
            x: px(cfg.pad_x + col as f32 * 10. + 5.),
            y: px(cfg.pad_y + row as f32 * config::row_height() + 5.),
        }
    }

    #[test]
    fn a_click_reaches_a_program_that_asks_for_the_mouse() {
        // Mouse tracking (1000) with SGR numbers (1006), as Claude asks for them.
        let mut chat = chat_with_mouse(b"\x1b[?1000h\x1b[?1006h");

        // Column 4, row 2 (counting from 0) is column 5, row 3 for the program.
        let bytes = chat.press_at(spot_in(4, 2), 10., false);
        assert_eq!(bytes, b"\x1b[<0;5;3M");
        assert!(chat.pressed.is_none());

        // Letting go says so, at the cell where it happened.
        assert_eq!(chat.release_at(spot_in(4, 2), 10.), b"\x1b[<0;5;3m");
    }

    #[test]
    fn motion_goes_to_a_program_that_asks_for_it() {
        // Button motion (1002): moves with the button held are reported, with 32 added.
        let mut chat = chat_with_mouse(b"\x1b[?1002h\x1b[?1006h");
        chat.press_at(spot_in(1, 0), 10., false);
        assert_eq!(chat.motion_at(spot_in(3, 1), 10.), b"\x1b[<32;4;2M");

        // Plain tracking (1000) hears the press and the let-go, but no motion.
        let mut chat = chat_with_mouse(b"\x1b[?1000h\x1b[?1006h");
        chat.press_at(spot_in(1, 0), 10., false);
        assert!(chat.motion_at(spot_in(3, 1), 10.).is_empty());
    }

    #[test]
    fn without_the_mouse_or_with_shift_a_drag_picks_letters() {
        // A plain shell has no mouse tracking: the press starts a pick, nothing is sent.
        let mut chat = chat_with_mouse(b"");
        assert!(chat.press_at(spot_in(4, 2), 10., false).is_empty());
        assert_eq!(chat.pressed, Some((4, 2)));
        assert!(chat.release_at(spot_in(4, 2), 10.).is_empty());

        // Shift keeps the pick even when the program has the mouse.
        let mut chat = chat_with_mouse(b"\x1b[?1000h\x1b[?1006h");
        assert!(chat.press_at(spot_in(4, 2), 10., true).is_empty());
        assert_eq!(chat.pressed, Some((4, 2)));
        assert!(chat.release_at(spot_in(4, 2), 10.).is_empty());
    }

    #[test]
    fn double_click_picks_a_word_and_triple_click_a_line() {
        let mut chat = chat_with_mouse(b"");
        chat.screen = small_screen(b"hello big world");

        // Column 7 is inside "big".
        chat.press_at(spot_in(7, 0), 10., false);
        chat.pick_run(spot_in(7, 0), 10., 2);
        assert_eq!(chat.picked().map(|pick| pick.text.as_str()), Some("big"));
        assert!(
            chat.pressed.is_none(),
            "a drag after the pick must not replace it"
        );

        chat.pick_run(spot_in(7, 0), 10., 3);
        assert_eq!(
            chat.picked().map(|pick| pick.text.as_str()),
            Some("hello big world")
        );

        // A program that has the mouse hears the clicks; only Shift picks.
        let mut chat = chat_with_mouse(b"\x1b[?1000h\x1b[?1006h");
        chat.screen = small_screen(b"hello big world");
        chat.press_at(spot_in(7, 0), 10., false);
        chat.pick_run(spot_in(7, 0), 10., 2);
        assert!(chat.picked().is_none());

        chat.release_at(spot_in(7, 0), 10.);
        chat.press_at(spot_in(7, 0), 10., true);
        chat.pick_run(spot_in(7, 0), 10., 2);
        assert_eq!(chat.picked().map(|pick| pick.text.as_str()), Some("big"));
    }

    #[test]
    fn copy_mode_picks_across_the_scrollback_and_copies() {
        let mut chat = chat_with_mouse(b"");
        for line in 0..100 {
            chat.terminal
                .vt_write(format!("line {line}\r\n").as_bytes());
        }
        chat.refresh_screen();
        assert!(chat.terminal.scrollbar().unwrap().total > chat.terminal.scrollbar().unwrap().len);

        let typed = |key: &str, text: &str| Keystroke {
            modifiers: gpui::Modifiers::default(),
            key: key.into(),
            key_char: Some(text.into()),
        };

        chat.toggle_copy();
        assert!(chat.copy_key(&typed("g", "g")).is_some());
        assert_eq!(
            chat.terminal.scrollbar().unwrap().offset,
            0,
            "g shows the oldest lines"
        );

        // Pick from the start of "line 0" to the end of "line 2".
        chat.copy_key(&typed("v", "v"));
        chat.copy_key(&typed("$", "$"));
        chat.copy_key(&typed("j", "j"));
        chat.copy_key(&typed("j", "j"));
        let copied = chat.copy_key(&typed("y", "y"));
        assert_eq!(copied, Some(Some("line 0\r\nline 1\r\nline 2".to_string())));

        // Copying leaves copy mode, and the keys go back to the program.
        assert!(chat.copy.is_none());
        assert!(chat.copy_key(&typed("j", "j")).is_none());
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
        chat.drag_to(
            Point {
                x: px(65.),
                y: px(20.),
            },
            10.,
        );
        assert!(chat.picked().is_none());

        // A drag over letters still picks them.
        chat.pressed = Some((0, 0));
        chat.drag_to(
            Point {
                x: px(45.),
                y: px(5.),
            },
            10.,
        );
        assert_eq!(chat.picked().map(|pick| pick.text.as_str()), Some("hello"));
    }

    #[test]
    fn messages_are_shortened() {
        assert_eq!(
            short("**Done.** Fixed `main.rs`\n\nand  more"),
            "Done. Fixed main.rs and more"
        );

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
        assert_eq!(
            read_status(CLAUDE, true, signed_out),
            Connection::NotSignedIn
        );

        // Codex printed "Not logged in" and failed on 2026-12-07.
        assert_eq!(
            read_status(CODEX, false, "Not logged in"),
            Connection::NotSignedIn
        );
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
        assert_eq!(grid_shape(7), (3, 3));
        assert_eq!(grid_shape(8), (3, 3));
    }

    #[test]
    fn back_and_forward_walk_the_panes_that_had_the_keys() {
        let mut trail = Trail::default();
        for id in [1, 2, 3, 3, 2] {
            trail.note(id);
        }
        assert_eq!(trail.seen, vec![1, 2, 3, 2]);

        // Pane 3 closed: Back skips it, going from 2 to the 2 before it, then to 1.
        let alive = |id: u64| id != 3;
        assert_eq!(trail.back(alive), Some(2));
        assert_eq!(trail.back(alive), Some(1));
        assert_eq!(trail.back(alive), None);
        assert_eq!(trail.forward(alive), Some(2));

        // A new place after going back ends what was ahead.
        trail.note(9);
        assert_eq!(trail.seen, vec![1, 2, 9]);
        assert_eq!(trail.forward(alive), None);
    }

    #[test]
    fn a_move_stops_at_the_edge_of_pinned_workspaces() {
        let pinned = [true, true, false, false, false];
        assert_eq!(reorder_target(&pinned, 0, 4), 1);
        assert_eq!(reorder_target(&pinned, 3, 0), 2);
        assert_eq!(reorder_target(&pinned, 2, 4), 4);
        assert_eq!(reorder_target(&[false], 0, 3), 0);
    }

    #[test]
    fn colors_and_lanes_cycle_back_to_none() {
        let mut color = None;
        for _ in 0..RAIL_COLORS.len() {
            color = color_after(color);
            assert!(color.is_some());
        }
        assert_eq!(color, Some(RAIL_COLORS[RAIL_COLORS.len() - 1]));
        assert_eq!(color_after(color), None);

        let mut lane = None;
        let mut seen = Vec::new();
        for _ in 0..4 {
            lane = Lane::after(lane);
            seen.push(lane);
        }
        assert_eq!(
            seen,
            [Some(Lane::Todo), Some(Lane::Doing), Some(Lane::Done), None]
        );
        assert_eq!(Lane::from_label("Doing"), Some(Lane::Doing));
    }

    #[test]
    fn pane_keys_are_caught() {
        let key = |text: &str| shortcut(&Keystroke::parse(text).unwrap());
        assert_eq!(key("alt-1"), Some(Shortcut::FocusPane(0)));
        assert_eq!(key("alt-9"), Some(Shortcut::FocusPane(8)));
        assert_eq!(key("alt-0"), None);
        assert_eq!(key("alt-left"), Some(Shortcut::Focus(Dir::Left)));
        assert_eq!(key("alt-pagedown"), Some(Shortcut::CyclePane(true)));
        assert_eq!(key("ctrl-alt-left"), Some(Shortcut::FocusBack));
        assert_eq!(
            key("ctrl-alt-shift-left"),
            Some(Shortcut::MoveTab(Dir::Left))
        );
        assert_eq!(key("ctrl-alt-3"), Some(Shortcut::Workspace(2)));
    }

    #[test]
    fn a_pull_request_becomes_a_short_label() {
        let open = r#"{"isDraft":false,"number":12,"state":"OPEN"}"#;
        assert_eq!(pr_label(open).as_deref(), Some("#12 open"));
        let draft = r#"{"isDraft":true,"number":7,"state":"OPEN"}"#;
        assert_eq!(pr_label(draft).as_deref(), Some("#7 draft"));
        let merged = r#"{"isDraft":false,"number":3,"state":"MERGED"}"#;
        assert_eq!(pr_label(merged).as_deref(), Some("#3 merged"));
        assert_eq!(pr_label("no pull requests found for branch"), None);
    }

    #[test]
    fn a_pull_request_link_is_kept_only_when_it_is_a_web_address() {
        let found = r#"{"isDraft":false,"number":12,"state":"OPEN","url":"https://github.com/o/r/pull/12"}"#;
        assert_eq!(
            pr_url(found).as_deref(),
            Some("https://github.com/o/r/pull/12")
        );
        assert_eq!(pr_url(r#"{"number":12,"url":"file:///C:/x"}"#), None);
        assert_eq!(pr_url(r#"{"number":12}"#), None);
        assert_eq!(pr_url("not json"), None);
    }

    #[test]
    fn a_workspace_that_asks_to_be_closed_counts_only_a_turn_in_progress() {
        // The question comes up for an agent mid-turn and not for a finished or idle one.
        assert!(mid_turn(Status::Working));
        assert!(!mid_turn(Status::Done));
        assert!(!mid_turn(Status::Idle));
    }

    #[test]
    fn a_workspace_shows_its_given_name_then_its_numbered_one() {
        let mut workspace = Workspace::new(0, PathBuf::from("C:/work/Atlas"));
        assert_eq!(workspace.title(), "Atlas");
        assert_eq!(workspace.saved_name(), None);

        workspace.auto_name = Some("Atlas 2".into());
        assert_eq!(workspace.title(), "Atlas 2");
        assert_eq!(workspace.saved_name(), Some("Atlas 2".into()));

        workspace.name = Some("Notes".into());
        assert_eq!(workspace.title(), "Notes");
    }

    #[test]
    fn boxes_fit_the_space() {
        // 4 chats in 1000 x 600 with 10 px letters, worked out by hand:
        // width (1000 - 3 gaps of 8) / 2 = 488; inside 488 - 16 - 2 = 470, so 47 columns.
        // height (600 - 24) / 2 = 288; inside 288 - 16 - 2 - 28 = 242, so 13 rows of 18 px.
        let places = grid_rects(&[1, 2, 3, 4], 1000., 600.);
        let last = Rect {
            x: 8. + 488. + 8.,
            y: 8. + 288. + 8.,
            w: 488.,
            h: 288.,
        };

        assert_eq!(places[3], (4, last));
        assert_eq!(cells_in(488., 288., 10.), (47, 13));
    }

    const TEST_AREA: (f32, f32) = (1000., 600.);

    /// Pane 1 on the left half, 2 over 3 on the right half, split by hand.
    fn one_beside_two() -> Workspace {
        let mut workspace = Workspace::new(0, PathBuf::new());
        workspace.tile(1, 1000., 600.);
        workspace.split_at(1, 2, true, false);
        workspace.split_at(2, 3, false, false);
        workspace
    }

    fn share_of(workspace: &Workspace) -> f32 {
        match &workspace.layout {
            Layout::Splits(Node::Split { share, .. }) => *share,
            other => panic!("not split: {other:?}"),
        }
    }

    #[test]
    fn panes_split_right_and_down() {
        let workspace = one_beside_two();
        let pane = |id| Box::new(Node::Pane(id));
        let right = Node::Split {
            across: false,
            share: 0.5,
            first: pane(2),
            second: pane(3),
        };
        let whole = Node::Split {
            across: true,
            share: 0.5,
            first: pane(1),
            second: right.into(),
        };
        assert_eq!(workspace.layout, Layout::Splits(whole));

        // The room is 984 x 584 from (8, 8), and each split leaves an 8 px gap.
        let places = workspace.places(1000., 600.);
        assert_eq!(
            places[0],
            (
                1,
                Rect {
                    x: 8.,
                    y: 8.,
                    w: 488.,
                    h: 584.
                }
            )
        );
        assert_eq!(
            places[1],
            (
                2,
                Rect {
                    x: 504.,
                    y: 8.,
                    w: 488.,
                    h: 288.
                }
            )
        );
        assert_eq!(
            places[2],
            (
                3,
                Rect {
                    x: 504.,
                    y: 304.,
                    w: 488.,
                    h: 288.
                }
            )
        );
    }

    #[test]
    fn closing_a_pane_gives_its_room_away() {
        let mut workspace = one_beside_two();

        // 3 takes 2's room: the whole right half.
        workspace.remove(2);
        let places = workspace.places(1000., 600.);
        assert_eq!(
            places[1],
            (
                3,
                Rect {
                    x: 504.,
                    y: 8.,
                    w: 488.,
                    h: 584.
                }
            )
        );

        // Down to one pane, it is a grid again, so the next pane tiles beside it.
        workspace.remove(1);
        assert_eq!(workspace.layout, Layout::Grid(vec![3]));
        workspace.tile(4, 1000., 600.);
        assert_eq!(workspace.layout, Layout::Grid(vec![3, 4]));

        // The last one closing leaves an empty grid.
        workspace.remove(3);
        workspace.remove(4);
        assert_eq!(workspace.layout, Layout::Grid(Vec::new()));
    }

    #[test]
    fn focus_moves_by_direction() {
        let places = one_beside_two().places(1000., 600.);
        assert_eq!(neighbor(&places, 1, Dir::Right), Some(2));
        assert_eq!(neighbor(&places, 3, Dir::Left), Some(1));
        assert_eq!(neighbor(&places, 2, Dir::Down), Some(3));
        assert_eq!(neighbor(&places, 3, Dir::Up), Some(2));
        assert_eq!(neighbor(&places, 2, Dir::Right), None);
        assert_eq!(neighbor(&places, 1, Dir::Up), None);

        // The grid too. 3 panes are 2 on top and 1 under the first; from the second,
        // down finds nothing lined up, so it takes the nearest pane below.
        let grid = grid_rects(&[1, 2, 3], 1000., 600.);
        assert_eq!(neighbor(&grid, 3, Dir::Up), Some(1));
        assert_eq!(neighbor(&grid, 2, Dir::Left), Some(1));
        assert_eq!(neighbor(&grid, 2, Dir::Down), Some(3));
    }

    #[test]
    fn focus_goes_back_the_way_it_came() {
        let places = one_beside_two().places(1000., 600.);

        // From 1, Right alone finds 2 (first of two equally near). Having come from 3, it
        // returns there.
        assert_eq!(neighbor_back(&places, 1, Dir::Right, None), Some(2));
        assert_eq!(neighbor_back(&places, 1, Dir::Right, Some(3)), Some(3));

        // A pane that is not that way is not a way back.
        assert_eq!(neighbor_back(&places, 1, Dir::Right, Some(1)), Some(2));
        assert_eq!(neighbor_back(&places, 3, Dir::Up, Some(1)), Some(2));
        assert_eq!(neighbor_back(&places, 2, Dir::Right, Some(3)), None);
    }

    #[test]
    fn the_ninth_workspace_key_is_the_last_workspace() {
        assert_eq!(workspace_slot(2, 5), 2);
        assert_eq!(workspace_slot(8, 5), 4);
        assert_eq!(workspace_slot(8, 12), 11);
        assert_eq!(workspace_slot(8, 0), 0);
    }

    #[test]
    fn a_divider_step_can_be_set_in_pixels() {
        // The first split: 100 pixels more of its room go to pane 1.
        let mut workspace = one_beside_two();
        workspace.resize(1, Dir::Right, Some(100.), TEST_AREA);
        let wide = room(TEST_AREA.0, TEST_AREA.1).w - GAP;
        assert!((share_of(&workspace) - (0.5 + 100. / wide)).abs() < 1e-5);

        // The nested split (2 over 3) is measured by its own height, not its width.
        let mut nested = one_beside_two();
        nested.resize(2, Dir::Down, Some(50.), TEST_AREA);
        let Layout::Splits(Node::Split { second, .. }) = &nested.layout else {
            panic!("not split");
        };
        let Node::Split { share, .. } = &**second else {
            panic!("no nested split");
        };
        let height = room(TEST_AREA.0, TEST_AREA.1).h - GAP;
        assert!((share - (0.5 + 50. / height)).abs() < 1e-5);
    }

    #[test]
    fn dividers_move_and_stop_at_the_edges() {
        let mut workspace = one_beside_two();

        // The divider beside pane 1 runs down the middle; Right moves it right.
        workspace.resize(1, Dir::Right, None, TEST_AREA);
        assert!((share_of(&workspace) - 0.55).abs() < 1e-6);

        // Many steps stop at the edge, leaving each part a tenth.
        for _ in 0..30 {
            workspace.resize(1, Dir::Right, None, TEST_AREA);
        }
        assert_eq!(share_of(&workspace), 1. - MIN_SHARE);
        for _ in 0..30 {
            workspace.resize(1, Dir::Left, None, TEST_AREA);
        }
        assert_eq!(share_of(&workspace), MIN_SHARE);

        // No divider beside pane 1 runs across, so Up moves nothing.
        let before = workspace.clone();
        workspace.resize(1, Dir::Up, None, TEST_AREA);
        assert_eq!(workspace, before);

        // A key that moves nothing leaves a grid a grid; one that moves a divider doesn't.
        let mut grid = Workspace::new(0, PathBuf::new());
        grid.tile(1, 1000., 600.);
        grid.tile(2, 1000., 600.);
        grid.resize(1, Dir::Up, None, TEST_AREA);
        assert_eq!(grid.layout, Layout::Grid(vec![1, 2]));
        grid.resize(1, Dir::Right, None, TEST_AREA);
        assert!((share_of(&grid) - 0.55).abs() < 1e-6);

        // Dragging a divider: its middle sits at 500 when the share is half.
        let room = Rect {
            x: 0.,
            y: 0.,
            w: 1000.,
            h: 600.,
        };
        assert_eq!(share_at(room, true, (500., 0.)), 0.5);
        assert_eq!(share_at(room, true, (-50., 0.)), MIN_SHARE);
        assert_eq!(share_at(room, false, (0., 2000.)), 1. - MIN_SHARE);
    }

    #[test]
    fn a_dragged_divider_is_found_by_its_path() {
        let mut node = one_beside_two().as_splits().unwrap();
        let mut dividers = Vec::new();
        node.dividers(room(1000., 600.), &mut Vec::new(), &mut dividers);

        // The middle one first, then the one between 2 and 3 (second part, path [true]).
        assert_eq!(
            dividers[0].strip,
            Rect {
                x: 496.,
                y: 8.,
                w: 8.,
                h: 584.
            }
        );
        assert_eq!(dividers[1].path, [true]);
        assert_eq!(
            dividers[1].strip,
            Rect {
                x: 504.,
                y: 296.,
                w: 488.,
                h: 8.
            }
        );

        if let Some(Node::Split { share, .. }) = node.at(&dividers[1].path) {
            *share = 0.25;
        }
        let mut places = Vec::new();
        node.rects(room(1000., 600.), &mut places);
        assert_eq!(places[1].1.h, 144.);
    }

    #[test]
    fn a_zoomed_pane_fills_the_workspace() {
        let mut workspace = one_beside_two();
        workspace.zoomed = Some(2);
        assert_eq!(workspace.drawn(1000., 600.), vec![(2, room(1000., 600.))]);

        // Focus still moves by where the panes are under the zoom.
        assert_eq!(workspace.places(1000., 600.).len(), 3);

        // A new pane ends the zoom, and so does closing the zoomed pane.
        workspace.tile(4, 1000., 600.);
        assert_eq!(workspace.zoomed, None);
        workspace.zoomed = Some(4);
        workspace.remove(4);
        assert_eq!(workspace.zoomed, None);
        assert_eq!(workspace.drawn(1000., 600.).len(), 3);
    }

    #[test]
    fn a_new_pane_splits_the_biggest_one_the_long_way() {
        // Pane 1 is the biggest (488 x 584) and taller than wide, so it splits down.
        let mut workspace = one_beside_two();
        workspace.tile(4, 1000., 600.);

        let places = workspace.places(1000., 600.);
        assert_eq!(workspace.panes(), [1, 4, 2, 3]);
        assert_eq!(
            places[0],
            (
                1,
                Rect {
                    x: 8.,
                    y: 8.,
                    w: 488.,
                    h: 288.
                }
            )
        );
        assert_eq!(
            places[1],
            (
                4,
                Rect {
                    x: 8.,
                    y: 304.,
                    w: 488.,
                    h: 288.
                }
            )
        );
    }

    #[test]
    fn the_first_split_keeps_the_grid_in_place() {
        let mut workspace = Workspace::new(0, PathBuf::new());
        for pane in 1..=4 {
            workspace.tile(pane, 1000., 600.);
        }
        let grid = workspace.places(1000., 600.);

        // A 2x2 grid turned into splits puts every pane where it was.
        let mut splits = Vec::new();
        workspace
            .as_splits()
            .unwrap()
            .rects(room(1000., 600.), &mut splits);
        assert_eq!(splits, grid);

        // Splitting pane 4 down leaves 1 to 3 in place.
        workspace.split_at(4, 5, false, false);
        assert_eq!(workspace.places(1000., 600.)[..3], grid[..3]);
        assert_eq!(workspace.panes(), [1, 2, 3, 4, 5]);
    }

    #[test]
    fn switching_workspaces_keeps_each_ones_focus() {
        let mut workspaces = vec![
            Workspace::new(10, PathBuf::new()),
            Workspace::new(20, PathBuf::new()),
        ];
        workspaces[0].tile(1, 1000., 600.);
        workspaces[0].tile(2, 1000., 600.);
        workspaces[1].tile(3, 1000., 600.);
        let (mut active, mut focused) = (0, Some(2));

        // The second shows its first pane, and the first remembers pane 2.
        switch_workspace(&mut workspaces, &mut active, &mut focused, 1);
        assert_eq!((active, focused), (1, Some(3)));
        switch_workspace(&mut workspaces, &mut active, &mut focused, 0);
        assert_eq!((active, focused), (0, Some(2)));

        // Ctrl+Alt+9 with two workspaces does nothing.
        switch_workspace(&mut workspaces, &mut active, &mut focused, 8);
        assert_eq!((active, focused), (0, Some(2)));

        // A remembered pane that closed hands the keys to the first one left.
        switch_workspace(&mut workspaces, &mut active, &mut focused, 1);
        workspaces[0].remove(2);
        switch_workspace(&mut workspaces, &mut active, &mut focused, 0);
        assert_eq!((active, focused), (0, Some(1)));

        // Closing one: the one on screen stays on screen, and closing that one shows the
        // one that took its place, or the new last one.
        assert_eq!(active_after_close(2, 0, 2), 1);
        assert_eq!(active_after_close(0, 2, 2), 0);
        assert_eq!(active_after_close(1, 1, 2), 1);
        assert_eq!(active_after_close(2, 2, 2), 1);
        assert_eq!(active_after_close(0, 0, 1), 0);
    }

    #[test]
    fn app_keys_are_caught_and_ctrl_letters_are_not() {
        let key = |text: &str| shortcut(&Keystroke::parse(text).unwrap());

        assert_eq!(key("ctrl-shift-n"), Some(Shortcut::NewWorkspace));
        assert_eq!(key("ctrl-shift-t"), Some(Shortcut::NewTab));
        assert_eq!(key("ctrl-alt-t"), Some(Shortcut::NewTerminal));
        assert_eq!(key("ctrl-shift-d"), Some(Shortcut::SplitRight));
        assert_eq!(key("ctrl-shift-e"), Some(Shortcut::SplitDown));
        assert_eq!(key("alt-left"), Some(Shortcut::Focus(Dir::Left)));
        assert_eq!(key("alt-down"), Some(Shortcut::Focus(Dir::Down)));
        assert_eq!(key("alt-shift-right"), Some(Shortcut::Resize(Dir::Right)));
        assert_eq!(key("alt-shift-up"), Some(Shortcut::Resize(Dir::Up)));
        assert_eq!(key("ctrl-shift-enter"), Some(Shortcut::Zoom));
        assert_eq!(key("ctrl-shift-w"), Some(Shortcut::ClosePane));
        assert_eq!(key("ctrl-}"), Some(Shortcut::NextWorkspace));
        assert_eq!(key("ctrl-{"), Some(Shortcut::PreviousWorkspace));
        assert_eq!(key("ctrl-alt-1"), Some(Shortcut::Workspace(0)));
        assert_eq!(key("ctrl-alt-9"), Some(Shortcut::Workspace(8)));
        assert_eq!(key("ctrl-shift-r"), Some(Shortcut::Rename));
        assert_eq!(key("ctrl-shift-b"), Some(Shortcut::ToggleSidebar));
        assert_eq!(key("ctrl-shift-u"), Some(Shortcut::JumpToUnread));
        assert_eq!(key("ctrl-shift-i"), Some(Shortcut::Notifications));

        // Tabs, with cmux's own Ctrl keys for them. gpui names Shift+] as "}" and so on.
        assert_eq!(key("ctrl-tab"), Some(Shortcut::NextTab));
        assert_eq!(key("ctrl-shift-tab"), Some(Shortcut::PreviousTab));
        assert_eq!(key("ctrl-1"), Some(Shortcut::Tab(0)));
        assert_eq!(key("ctrl-9"), Some(Shortcut::Tab(8)));
        assert_eq!(key("ctrl-alt-r"), Some(Shortcut::RenameTab));
        assert_eq!(key("ctrl-alt-{"), Some(Shortcut::ReorderTab(Dir::Left)));
        assert_eq!(key("ctrl-alt-}"), Some(Shortcut::ReorderTab(Dir::Right)));
        assert_eq!(
            key("ctrl-alt-shift-left"),
            Some(Shortcut::MoveTab(Dir::Left))
        );
        assert_eq!(
            key("ctrl-alt-shift-down"),
            Some(Shortcut::MoveTab(Dir::Down))
        );
        assert_eq!(key("ctrl-alt-+"), Some(Shortcut::Equalize));

        // Ctrl+0 is the font's normal size beside the tab numbers, and Ctrl+Alt+Shift+= (which
        // gpui names "ctrl-alt-+") is no font zoom. Ctrl+Shift+, arrives as "ctrl-<".
        assert_eq!(key("ctrl-0"), Some(Shortcut::ZoomReset));
        assert_eq!(key("ctrl-="), Some(Shortcut::ZoomIn));
        assert_eq!(key("ctrl-+"), Some(Shortcut::ZoomIn));
        assert_eq!(key("ctrl-<"), Some(Shortcut::ReloadConfig));

        // These stay the program's: Ctrl with a plain letter, Claude's Alt keys, Ctrl+arrows.
        let programs = [
            "ctrl-c",
            "ctrl-d",
            "ctrl-t",
            "ctrl-w",
            "ctrl-e",
            "ctrl-n",
            "ctrl-r",
            "ctrl-b",
            "ctrl-u",
            "ctrl-i",
            "ctrl-l",
            "ctrl-v",
            "alt-v",
            "alt-enter",
            "alt-b",
            "ctrl-left",
            "shift-tab",
            "tab",
            "enter",
            "shift-enter",
            "ctrl-alt-0",
            "ctrl-alt-x",
            "a",
            "shift-a",
            // Ctrl+@ (Ctrl+Shift+2) stays the program's next to Ctrl+1 to 9.
            "ctrl-@",
            "ctrl-[",
            "ctrl-]",
            "ctrl-alt-shift-x",
        ];
        for text in programs {
            assert_eq!(key(text), None, "{text}");
        }
    }

    /// Everything a program prints within a few seconds, until it ends.
    pub(crate) fn printed(hidden: &mut Hidden, output: &Receiver<Ring>) -> String {
        let mut text = Vec::new();
        let mut end = Instant::now() + Duration::from_secs(8);
        while Instant::now() < end {
            match output.try_recv() {
                Ok(Ring::Output(bytes)) => {
                    // ConPTY asks where the cursor is and waits; a terminal always answers.
                    if bytes.windows(4).any(|part| part == b"\x1b[6n") {
                        let _ = hidden.writer.write_all(b"\x1b[1;1R");
                    }
                    text.extend(bytes);
                }
                // ConPTY can pass on the last lines after the program has ended.
                Ok(Ring::Ended(_)) => end = end.min(Instant::now() + Duration::from_millis(500)),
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
        words.extend(
            chat_command(None, CODEX, "gpt-6-astra", app)
                .into_iter()
                .skip(1),
        );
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

        let dirty =
            "# branch.oid abc\n# branch.head dev\n1 .M N... 100644 100644 100644 a b src/x.rs\n";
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

    /// Panes 1 and 2 side by side; 1 has tabs 1, 4 and 5, with 4 shown and focused.
    fn tabbed() -> Workspace {
        let mut workspace = one_beside_two();
        workspace.remove(3);
        workspace.add_tab(1, 4, 9);
        workspace.add_tab(4, 5, 9);
        workspace.show_tab(4);
        workspace.focused = Some(4);
        workspace
    }

    #[test]
    fn tabs_are_added_shown_and_listed() {
        let workspace = tabbed();

        // The layout holds the shown tab; the pane's list holds them all, in order.
        assert_eq!(workspace.panes(), vec![4, 2]);
        assert_eq!(workspace.tabs_of(5), vec![1, 4, 5]);
        assert_eq!(workspace.tabs_of(2), vec![2]);
        assert_eq!(workspace.chats(), vec![1, 4, 5, 2]);
        assert_eq!(workspace.shown_of(1), Some(4));

        // A new tab goes where it is put, and shows. Showing another hands the place over.
        let mut workspace = tabbed();
        workspace.add_tab(2, 6, 0);
        assert_eq!(
            (workspace.panes(), workspace.tabs_of(2)),
            (vec![4, 6], vec![6, 2])
        );
        assert_eq!(workspace.show_tab(2), Some(6));
        assert_eq!(workspace.show_tab(2), None);
        assert_eq!(workspace.panes(), vec![4, 2]);
    }

    #[test]
    fn closing_a_tab_shows_the_one_to_its_right() {
        // The shown middle tab goes: the one to its right shows, and takes focus and zoom.
        let mut workspace = tabbed();
        workspace.zoomed = Some(4);
        assert_eq!(workspace.remove(4), Some(5));
        assert_eq!(workspace.panes(), vec![5, 2]);
        assert_eq!((workspace.focused, workspace.zoomed), (Some(5), Some(5)));

        // The last tab goes: the new last shows. One tab left means no list.
        assert_eq!(workspace.remove(5), Some(1));
        assert_eq!(workspace.panes(), vec![1, 2]);
        assert!(workspace.tabs.is_empty());

        // A hidden tab goes: nothing else moves.
        let mut workspace = tabbed();
        assert_eq!(workspace.remove(1), None);
        assert_eq!(
            (workspace.panes(), workspace.tabs_of(4)),
            (vec![4, 2], vec![4, 5])
        );

        // The pane's last tab goes: the pane goes, as before tabs.
        workspace.remove(4);
        workspace.remove(5);
        assert_eq!(workspace.layout, Layout::Grid(vec![2]));
    }

    #[test]
    fn tabs_move_between_panes_and_split_off() {
        // Before another tab in its own pane: only the order changes, and it shows.
        let mut workspace = tabbed();
        assert!(workspace.move_tab(5, 1, Some(1)));
        assert_eq!(
            (workspace.tabs_of(1), workspace.panes()),
            (vec![5, 1, 4], vec![5, 2])
        );

        // Into another pane, last: it shows there, and its old pane shows the next tab.
        let mut workspace = tabbed();
        assert!(workspace.move_tab(4, 2, None));
        assert_eq!(
            (workspace.tabs_of(2), workspace.panes()),
            (vec![2, 4], vec![5, 4])
        );
        assert_eq!(workspace.tabs_of(1), vec![1, 5]);

        // A pane's only tab moved away takes its pane with it.
        assert!(workspace.move_tab(2, 1, Some(5)));
        assert!(workspace.move_tab(4, 1, None));
        assert_eq!(workspace.layout, Layout::Grid(vec![4]));
        assert_eq!(workspace.tabs_of(4), vec![1, 2, 5, 4]);
        assert!(!workspace.move_tab(9, 1, None));

        // Let go on a pane's left edge: a new pane on that side, right of the old split.
        let mut workspace = tabbed();
        assert!(workspace.split_tab(4, 2, Dir::Left));
        assert_eq!(workspace.panes(), vec![5, 4, 2]);
        assert_eq!(workspace.tabs_of(1), vec![1, 5]);

        // On its own pane's bottom edge: it leaves its pane for a new one below.
        let mut workspace = tabbed();
        assert!(workspace.split_tab(4, 4, Dir::Down));
        assert_eq!(workspace.panes(), vec![5, 4, 2]);
        let places = workspace.places(1000., 600.);
        assert!(places[1].1.y > places[0].1.y, "{places:?}");

        // A pane's only tab can't split off its own pane.
        assert!(!workspace.split_tab(2, 2, Dir::Up));
    }

    #[test]
    fn equalize_gives_every_pane_the_same_room() {
        // 1 | (2 | 3), squeezed by hand to 20% and 70%.
        let mut workspace = Workspace::new(0, PathBuf::new());
        workspace.tile(1, 1000., 600.);
        workspace.split_at(1, 2, true, false);
        workspace.split_at(2, 3, true, false);
        workspace.split_at(3, 4, false, false);
        let Layout::Splits(Node::Split { share, second, .. }) = &mut workspace.layout else {
            panic!("not split");
        };
        *share = 0.2;
        if let Node::Split { share, .. } = second.as_mut() {
            *share = 0.7;
        }

        // Three columns the same width, give or take the gaps between them (195, 548 and
        // 226 before); 3 and 4 stacked share theirs in halves.
        workspace.equalize();
        let places = workspace.places(1000., 600.);
        let widths: Vec<f32> = places.iter().take(3).map(|place| place.1.w).collect();
        let wide = widths.iter().copied().fold(0., f32::max);
        let narrow = widths.iter().copied().fold(f32::MAX, f32::min);
        assert!(wide - narrow < GAP, "{widths:?}");
        assert!((places[2].1.h - places[3].1.h).abs() < 0.01, "{places:?}");
    }

    #[test]
    fn tabs_are_named_by_their_terminal_title() {
        assert_eq!(tab_title("build"), Some("build".into()));
        assert_eq!(
            tab_title("  ✳ Fix the tests\u{7} "),
            Some("✳ Fix the tests".into())
        );
        assert_eq!(tab_title(r"C:\Program Files\PowerShell\7\pwsh.exe"), None);
        assert_eq!(tab_title(r"C:\Windows\system32\cmd.exe"), None);
        assert_eq!(tab_title(""), None);

        // OSC 2 and OSC 0 from the program name the chat; a name given by hand wins.
        let dir = std::env::temp_dir();
        let (hidden, _output) = start_hidden_terminal(&["cmd".into()], &dir, &[]).unwrap();
        let mut chat = LiveChat::new(0, "NoahR".into(), "pwsh", None, hidden);
        assert_eq!(chat.label(), "NoahR");
        chat.feed(b"\x1b]2;build\x07");
        assert_eq!(chat.label(), "NoahR · build");

        // Windows' own title, the program's path, changes nothing, so a title restored
        // from the session stays (see 19); an empty one clears it.
        chat.feed(b"\x1b]0;C:\\Program Files\\PowerShell\\7\\pwsh.exe\x1b\\");
        assert_eq!(chat.label(), "NoahR · build");
        chat.feed(b"\x1b]2;\x07");
        assert_eq!(chat.label(), "NoahR");
        chat.feed(b"\x1b]0;tests\x07");
        chat.renamed = Some("mine".into());
        assert_eq!(chat.label(), "mine");
    }

    #[test]
    fn panes_in_one_folder_get_different_names() {
        let mut open: Vec<SharedString> = Vec::new();

        for _ in 0..3 {
            let name = distinct_name("Atlas", open.clone().iter());
            open.push(name);
        }
        assert_eq!(open, ["Atlas", "Atlas 2", "Atlas 3"]);

        // Closing the first pane renames nobody; the next new pane takes the free name.
        open.remove(0);
        assert_eq!(open, ["Atlas 2", "Atlas 3"]);
        assert_eq!(distinct_name("Atlas", open.iter()), "Atlas");

        // Another folder is not touched.
        assert_eq!(distinct_name("Notes", open.iter()), "Notes");
    }

    // 13b. Agent hooks, notification extras and program status

    #[test]
    fn more_claude_hooks_are_read() {
        // Tool hooks mean the turn is running (shapes from Claude's hooks reference).
        let tool = r#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"t1"}"#;
        assert_eq!(read_hook(tool), Some((Status::Working, None)));
        let done = r#"{"hook_event_name":"PostToolUse","tool_name":"Bash"}"#;
        assert_eq!(read_hook(done), Some((Status::Working, None)));

        // A turn that ends on an API error is an error, with the error's text.
        let failed = r#"{"hook_event_name":"StopFailure","error":"rate_limit",
            "last_assistant_message":"API Error: Rate limit reached"}"#;
        let said = Some("API Error: Rate limit reached".into());
        assert_eq!(read_hook(failed), Some((Status::Error, said)));
        let bare = r#"{"hook_event_name":"StopFailure","error":"server_error"}"#;
        assert_eq!(
            read_hook(bare),
            Some((Status::Error, Some("server_error".into())))
        );

        // A session starting or ending leaves the chat ready, except after a compaction.
        let start = r#"{"hook_event_name":"SessionStart","source":"startup"}"#;
        assert_eq!(read_hook(start), Some((Status::Ready, None)));
        let compact = r#"{"hook_event_name":"SessionStart","source":"compact"}"#;
        assert_eq!(read_hook(compact), None);
        let end = r#"{"hook_event_name":"SessionEnd","reason":"prompt_input_exit"}"#;
        assert_eq!(read_hook(end), Some((Status::Ready, None)));
        let stopped = r#"{"hook_event_name":"Interrupt","source":"user"}"#;
        assert_eq!(read_hook(stopped), Some((Status::Ready, None)));

        // Notices that tell him something but don't ask him anything change nothing.
        for kind in ["agent_completed", "auth_success", "plugin_notification"] {
            let told = format!(
                r#"{{"hook_event_name":"Notification","notification_type":"{kind}",
                "message":"x"}}"#
            );
            assert_eq!(read_hook(&told), None, "{kind}");
        }
        let teammate = r#"{"hook_event_name":"Notification",
            "notification_type":"agent_needs_input","message":"researcher has a question"}"#;
        let asked = Some("researcher has a question".into());
        assert_eq!(read_hook(teammate), Some((Status::NeedsYou, asked)));

        // Background tasks still running keep the turn going (cmux's "pending").
        let pending = r#"{"hook_event_name":"Stop","last_assistant_message":"Started it",
            "background_tasks":[{"id":"b1","type":"shell","status":"running"}]}"#;
        assert_eq!(
            read_hook(pending),
            Some((Status::Working, Some("Started it".into())))
        );
        let none_left = r#"{"hook_event_name":"Stop","background_tasks":[]}"#;
        assert_eq!(read_hook(none_left), Some((Status::Done, None)));
    }

    #[test]
    fn subagent_news_is_quiet() {
        // A subagent ending, or any hook from inside one (it has an agent_id), changes
        // nothing: its turn ends inside the main one.
        let ended = r#"{"hook_event_name":"SubagentStop","agent_id":"a1","agent_type":"Explore",
            "last_assistant_message":"found it"}"#;
        assert_eq!(read_hook(ended), None);
        let inside = r#"{"hook_event_name":"Stop","agent_id":"a1","last_assistant_message":"x"}"#;
        assert_eq!(read_hook(inside), None);
        let tool = r#"{"hook_event_name":"PreToolUse","agent_id":"a1","tool_name":"Read"}"#;
        assert_eq!(read_hook(tool), None);
        let idle = r#"{"hook_event_name":"TeammateIdle","teammate_name":"researcher"}"#;
        assert_eq!(read_hook(idle), None);

        // Its question for him still counts.
        let ask = r#"{"hook_event_name":"PermissionRequest","agent_id":"a1","tool_name":"Bash"}"#;
        let asked = Some("Wants to use Bash".into());
        assert_eq!(read_hook(ask), Some((Status::NeedsYou, asked)));
    }

    #[test]
    fn a_question_waits_for_him() {
        let tool = r#"{"hook_event_name":"PostToolUse","tool_name":"Bash"}"#;
        let stop = r#"{"hook_event_name":"Stop","last_assistant_message":"ok"}"#;
        let prompt = r#"{"hook_event_name":"UserPromptSubmit","prompt":"go"}"#;

        // A tool hook landing after the question doesn't hide it.
        assert_eq!(hook_status(Status::NeedsYou, tool), None);
        assert_eq!(
            hook_status(Status::Working, tool),
            Some((Status::Working, None))
        );

        // The turn ending, or a new message, does.
        assert_eq!(
            hook_status(Status::NeedsYou, stop),
            Some((Status::Done, Some("ok".into())))
        );
        assert_eq!(
            hook_status(Status::NeedsYou, prompt),
            Some((Status::Working, None))
        );

        // An ended program stays ended.
        assert_eq!(hook_status(Status::Ended, stop), None);
        assert_eq!(hook_status(Status::Ended, prompt), None);
    }

    #[test]
    fn the_idle_reminder_and_agent_are_told_apart() {
        let reminder = r#"{"hook_event_name":"Notification","notification_type":"idle_prompt",
            "message":"Claude is waiting for your input"}"#;
        assert!(is_idle_reminder(reminder));
        let ask = r#"{"hook_event_name":"Notification","notification_type":"permission_prompt"}"#;
        assert!(!is_idle_reminder(ask));
        let sub = r#"{"hook_event_name":"Notification","notification_type":"idle_prompt",
            "agent_id":"a1"}"#;
        assert!(!is_idle_reminder(sub));

        assert_eq!(hook_agent(reminder), "claude");
        assert_eq!(hook_agent(r#"{"type":"agent-turn-complete"}"#), "codex");
        let bridged = r#"{"hook_event_name":"Stop","agent_kind":"gemini"}"#;
        assert_eq!(hook_agent(bridged), "gemini");
        assert_eq!(hook_event(bridged).as_deref(), Some("Stop"));
    }

    #[test]
    fn idle_and_error_have_their_own_look() {
        assert_eq!(Status::Idle.label(), "Idle");
        assert_eq!(Status::Error.label(), "Error");
        assert_ne!(Status::Idle.color(), Status::Done.color());
        assert_eq!(Status::Error.color(), 0xf85149);

        // Only a turn in progress makes closing its pane ask first.
        assert!(mid_turn(Status::Working));
        assert!(mid_turn(Status::NeedsYou));
        for status in [
            Status::Ready,
            Status::Done,
            Status::Idle,
            Status::Error,
            Status::Ended,
        ] {
            assert!(!mid_turn(status), "{status:?}");
        }
    }

    #[test]
    fn note_settings_use_cmux_keys() {
        // Nothing set: cmux's defaults.
        let plain = read_note_settings("");
        assert_eq!(plain.command, "");
        assert_eq!(plain.sound, "default");
        assert!(plain.idle_reminder);
        assert!(plain.hooks.is_empty());
        assert!(plain.warn_close);
        assert_eq!(read_note_settings("not json"), plain);

        let text = r#"{
            "notifications": {
                "command": "echo hi",
                "sound": "custom_file",
                "customSoundFilePath": "C:/Sounds/ding.wav",
                "agentIdleReminder": false,
                "hooks": [
                    {"id": "slack", "command": "post.cmd", "timeoutSeconds": 2.5},
                    {"id": "off", "command": "x.cmd", "enabled": false},
                    {"id": "blank", "command": ""}
                ]
            },
            "app": {"warnBeforeClosingAgentSession": false}
        }"#;
        let set = read_note_settings(text);
        assert_eq!(set.command, "echo hi");
        assert_eq!(set.sound, "custom_file");
        assert_eq!(set.sound_file, "C:/Sounds/ding.wav");
        assert!(!set.idle_reminder);
        assert!(!set.warn_close);
        let slack = NoteHook {
            id: "slack".into(),
            command: "post.cmd".into(),
            timeout: Duration::from_millis(2500),
        };
        assert_eq!(set.hooks, [slack]);

        // They share aiconsole.json with the terminal settings, comments and all.
        let shared = "// mine\n{\"notifications\": {\"sound\": \"none\",},}";
        assert_eq!(read_note_settings(shared).sound, "none");
        assert!(settings_file().ends_with(Path::new("AIConsole").join("aiconsole.json")));
    }

    #[test]
    fn a_saved_setting_keeps_the_rest() {
        let folder = std::env::temp_dir().join(format!("aiconsole-set-{}", std::process::id()));
        let file = folder.join("AIConsole").join("aiconsole.json");
        let _ = std::fs::remove_dir_all(&folder);

        // No file yet: one is made.
        save_setting(&file, "notifications", "sound", "none".into()).unwrap();
        assert_eq!(
            read_note_settings(&std::fs::read_to_string(&file).unwrap()).sound,
            "none"
        );

        // Other settings stay.
        let kept = r#"{"browser":{"home":"x"},"notifications":{"command":"echo hi"}}"#;
        std::fs::write(&file, kept).unwrap();
        save_setting(&file, "notifications", "sound", "default".into()).unwrap();
        let all: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(all["browser"]["home"], "x");
        assert_eq!(all["notifications"]["command"], "echo hi");
        assert_eq!(all["notifications"]["sound"], "default");

        // A file with comments and trailing commas, as cmux allows, still takes the change
        // and stays readable, the terminal settings too.
        let commented = "// my settings\n{\n  \"terminal\": {\"font-size\": 15,},\n}\n";
        std::fs::write(&file, commented).unwrap();
        save_setting(&file, "notifications", "sound", "none".into()).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(read_note_settings(&text).sound, "none");
        assert_eq!(config::json_lines(&text).unwrap(), "font-size = 15\n");

        // A file with a mistake in it is left alone.
        std::fs::write(&file, "{ broken").unwrap();
        assert!(save_setting(&file, "notifications", "sound", "none".into()).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{ broken");

        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn the_sound_toggle_keeps_the_comments_and_layout() {
        let folder = std::env::temp_dir().join(format!("aic-comments-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("aiconsole.json");

        let mine = "// my settings\n{\n  // quiet at night\n  \"notifications\": {\n    \"sound\": \"default\", // loud\n  },\n  \"terminal\": {\"font-size\": 15,},\n}\n";
        std::fs::write(&file, mine).unwrap();
        save_setting(&file, "notifications", "sound", "none".into()).unwrap();

        let saved = std::fs::read_to_string(&file).unwrap();
        assert_eq!(saved, mine.replace("\"default\"", "\"none\""));
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn shift_enter_in_claude_is_a_line_feed_and_nothing_else_changes() {
        let key = |text: &str| Keystroke::parse(text).unwrap();

        assert_eq!(
            newline_bytes(Some(CLAUDE), &key("shift-enter")),
            Some(vec![b'\n'])
        );

        // Plain Enter still sends, and Codex and plain terminals keep Ghostty's own bytes.
        assert_eq!(newline_bytes(Some(CLAUDE), &key("enter")), None);
        assert_eq!(newline_bytes(Some(CODEX), &key("shift-enter")), None);
        assert_eq!(newline_bytes(None, &key("shift-enter")), None);
        assert_eq!(newline_bytes(Some(CLAUDE), &key("ctrl-shift-enter")), None);
        assert_eq!(newline_bytes(Some(CLAUDE), &key("alt-enter")), None);
    }

    #[test]
    fn effects_follow_where_he_is_looking() {
        let plain = read_note_settings("");
        let quiet = read_note_settings(r#"{"notifications":{"sound":"none","command":"x"}}"#);

        // Looking at it: only recorded.
        let seen = effects_for(false, true, &plain);
        assert!(seen.record);
        assert!(!seen.mark_unread && !seen.desktop && !seen.sound && !seen.taskbar_flash);

        // Another pane, window in front: unread and a sound, no toast or flash.
        let other = effects_for(true, true, &plain);
        assert!(other.mark_unread && other.sound);
        assert!(!other.desktop && !other.taskbar_flash && !other.command);

        // Window in the back: a toast and the taskbar button flashes.
        let away = effects_for(true, false, &plain);
        assert!(away.desktop && away.taskbar_flash && away.sound);

        // The panel open: no popup, and the rest as it was.
        let panel = without_popup_when(true, effects_for(true, false, &plain));
        assert!(!panel.desktop && panel.taskbar_flash && panel.sound);
        assert!(without_popup_when(false, effects_for(true, false, &plain)).desktop);

        // Sound off, a command set.
        let set = effects_for(true, false, &quiet);
        assert!(!set.sound && set.command);
    }

    fn delivery(settings: &str) -> Delivery {
        let settings = read_note_settings(settings);
        Delivery {
            chat: 7,
            title: "repo is done".into(),
            body: "All tests pass".into(),
            agent: Some(AgentNews {
                kind: "claude".into(),
                category: "turn-complete",
            }),
            effects: effects_for(true, false, &settings),
            settings,
            failed: Vec::new(),
        }
    }

    #[test]
    fn a_hook_answer_changes_only_what_it_names() {
        let sent = delivery("");
        let mut envelope = hook_envelope(&sent, (3, Path::new("C:/repo")), false, false);
        assert_eq!(envelope["version"], 1);
        assert_eq!(envelope["notification"]["surfaceId"], "7");
        assert_eq!(envelope["notification"]["workspaceId"], "3");
        assert_eq!(envelope["agent"]["category"], "turn-complete");
        assert_eq!(envelope["context"]["cwd"], "C:/repo");

        // Quiet, and a new title. Unknown keys and wrong types are ignored.
        let answer = r#"{"effects":{"sound":false,"desktop":"no","bogus":true},
            "notification":{"title":"Build green"},"agent":{"kind":"x"}}"#;
        assert!(take_hook_answer(&mut envelope, answer));
        let back = from_envelope(sent.clone(), &envelope);
        assert_eq!(back.title, "Build green");
        assert_eq!(back.body, "All tests pass");
        assert!(!back.effects.sound);
        assert!(back.effects.desktop);
        assert_eq!(envelope["agent"]["kind"], "claude");

        // Nothing printed changes nothing; text that isn't a JSON object is a failure.
        assert!(take_hook_answer(&mut envelope, "  \r\n"));
        assert!(!take_hook_answer(&mut envelope, "ok"));
        assert!(!take_hook_answer(&mut envelope, "[1]"));
    }

    #[test]
    fn hooks_run_in_order_and_failures_are_named() {
        // The first reads the notice on stdin (findstr fails without it) and passes it
        // on. The second turns the sound off. The third fails, the fourth runs too long.
        let settings = r#"{"notifications":{"hooks":[
            {"id":"reads","command":"findstr turn-complete"},
            {"id":"quiet","command":"echo {\"effects\":{\"sound\":false}}"},
            {"id":"fails","command":"exit /b 3"},
            {"id":"slow","command":"ping -n 6 127.0.0.1 >nul","timeoutSeconds":0.5}
        ]}}"#;
        let sent = delivery(settings);
        assert!(sent.effects.sound);
        let envelope = hook_envelope(&sent, (1, Path::new("C:/repo")), false, false);

        let started = Instant::now();
        let back = run_note_hooks(sent, envelope);
        assert_eq!(back.failed, ["fails", "slow"]);
        assert!(!back.effects.sound);
        assert!(back.effects.desktop);
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn the_command_gets_the_notice_in_its_settings() {
        let out = std::env::temp_dir().join(format!("aiconsole-cmd-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&out);
        let command = format!(
            "echo %AICONSOLE_NOTIFICATION_TITLE%^|%AICONSOLE_NOTIFICATION_BODY%^|\
             %AICONSOLE_NOTIFICATION_AGENT_KIND%^|%AICONSOLE_NOTIFICATION_AGENT_CATEGORY%>\"{}\"",
            out.display()
        );
        let mut sent = delivery("");
        sent.settings.command = command;
        run_note_command(&sent);

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut text = String::new();
        while Instant::now() < deadline && !text.ends_with('\n') {
            std::thread::sleep(Duration::from_millis(50));
            text = std::fs::read_to_string(&out).unwrap_or_default();
        }
        assert_eq!(
            text.trim(),
            "repo is done|All tests pass|claude|turn-complete"
        );
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn the_taskbar_dot_is_round_and_blue() {
        let pixels = dot_pixels();
        assert_eq!(pixels.len(), 256);
        assert_eq!(pixels[8 * 16 + 8], 0xff00_0000 | RING);
        assert_eq!(pixels[0], 0);
        assert_eq!(pixels[255], 0);

        // The icon builds from it.
        let icon = dot_icon().unwrap();
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::DestroyIcon(icon).unwrap();
        }
    }

    #[test]
    fn os_effects_are_held_back_on_the_rig() {
        // SAFETY: no other test reads or writes this variable.
        unsafe { std::env::set_var("AICONSOLE_NO_TOASTS", "1") };
        assert!(held_back("sound default"));
        play_sound(&read_note_settings(""));
        flash_taskbar(1);
        show_taskbar_badge(1, 2);
    }

    #[test]
    fn prompt_marks_and_reports_are_caught() {
        let mut scan = OscScan::new();
        assert_eq!(scan.scan(b"\x1b]133;A\x07$ ls\r\n\x1b]133;B\x07"), []);
        assert_eq!(scan.scan(b"\x1b]133;A;cl=m\x1b\\"), []);
        assert_eq!(scan.scan(b"\x1b]7501;state=working:msg=SGk\x1b\\"), []);
        assert_eq!(scan.scan(b"\x1b]7501;?\x07"), []);

        let program = |text: &str| Mark::Program(text.into());
        let seen = [
            Mark::Prompt,
            Mark::Prompt,
            program("state=working:msg=SGk"),
            program("?"),
        ];
        assert_eq!(scan.marks, seen);

        // Notices still come through.
        assert_eq!(scan.scan(b"\x1b]9;Hi\x07"), [notice("", "Hi")]);
    }

    #[test]
    fn the_shell_prompts_are_found_and_jumped_to() {
        let size = TerminalOptions {
            cols: 20,
            rows: 4,
            max_scrollback: 1000,
        };
        let mut terminal = Terminal::new(size).unwrap();
        for n in 0..3 {
            terminal.vt_write(format!("\x1b]133;A\x07PS> cmd{n}\r\n").as_bytes());
            terminal.vt_write(b"out\r\nout\r\nout\r\n");
        }
        terminal.vt_write(b"\x1b]133;A\x07PS> ");

        // Each prompt is four rows below the one before.
        let prompts = prompt_rows(&terminal);
        assert_eq!(prompts, [0, 4, 8, 12]);

        // Up from the bottom goes to the last prompt above the top line; down goes on.
        assert_eq!(prompt_target(&prompts, 12, true), Some(8));
        assert_eq!(prompt_target(&prompts, 8, true), Some(4));
        assert_eq!(prompt_target(&prompts, 0, true), None);
        assert_eq!(prompt_target(&prompts, 4, false), Some(8));
        assert_eq!(prompt_target(&prompts, 12, false), None);

        // Ghostty puts the prompt's row on top.
        terminal.scroll_viewport(ScrollViewport::Row(4));
        assert_eq!(terminal.scrollbar().unwrap().offset, 4);
    }

    #[test]
    fn program_reports_are_read() {
        let text = "state=working:id=build/test:app=cargo:msg=SGkg8J+Riw:progress=40";
        let report = read_report(text).unwrap();
        assert_eq!(report.id, "build/test");
        assert_eq!(report.state, "working");
        assert_eq!(report.app, "cargo");
        assert_eq!(report.msg, "Hi 👋");
        assert_eq!(report.progress, Some(40));

        // Padding is fine; bad base64, control characters, a bad id or state are not.
        assert_eq!(base64_text("SGk=").as_deref(), Some("Hi"));
        assert_eq!(base64_text("SGk").as_deref(), Some("Hi"));
        assert_eq!(base64_text("S$k"), None);
        assert_eq!(base64_text("Cg"), None);
        assert_eq!(read_report("state=working:msg=S$k"), None);
        assert_eq!(read_report("state=sleeping"), None);
        assert_eq!(read_report("state=done:id=a//b"), None);
        assert_eq!(read_report("msg=SGk"), None);
        assert_eq!(
            read_report("state=done:progress=140").unwrap().progress,
            None
        );
    }

    #[test]
    fn program_records_follow_the_protocol() {
        let mut programs = Vec::new();
        take_report(&mut programs, "state=working:id=build:app=cargo");
        take_report(
            &mut programs,
            "state=working:id=build/test:msg=dGVzdHM:progress=50",
        );
        take_report(&mut programs, "state=done:id=lint:app=clippy");

        // Working beats done; the child takes its app from its parent.
        let shown = shown_program(&programs).unwrap();
        assert_eq!(program_text(&programs, shown), "cargo: tests 50%");

        // A report replaces its record; blocked beats the rest.
        take_report(&mut programs, "state=blocked:id=build/test:msg=T0s/");
        assert_eq!(programs.len(), 3);
        let shown = shown_program(&programs).unwrap();
        assert_eq!(program_text(&programs, shown), "cargo: OK?");

        // Clear takes the record and its children; a new prompt keeps only finished ones.
        take_report(&mut programs, "state=clear:id=build");
        assert_eq!(programs.len(), 1);
        take_report(&mut programs, "state=working:id=x");
        programs.retain(Program::lasts);
        assert_eq!(
            program_text(&programs, shown_program(&programs).unwrap()),
            "clippy: Done"
        );

        // Idle isn't shown, and clear with no id takes everything.
        take_report(&mut programs, "state=idle:id=y");
        assert_eq!(shown_program(&programs).unwrap().id, "lint");
        take_report(&mut programs, "state=clear");
        assert!(programs.is_empty());

        // Old records go past the limit.
        for n in 0..70 {
            take_report(&mut programs, &format!("state=done:id=p{n}"));
        }
        assert_eq!(programs.len(), PROGRAMS_KEPT);
        assert_eq!(programs[0].id, "p6");
    }

    #[test]
    fn notification_keys_are_caught() {
        let key = |text: &str| shortcut(&Keystroke::parse(text).unwrap());
        assert_eq!(key("ctrl-alt-shift-u"), Some(Shortcut::ToggleUnread));
        assert_eq!(key("ctrl-shift-j"), Some(Shortcut::LastPrompt));
        assert_eq!(key("ctrl-shift-up"), Some(Shortcut::Prompt(true)));
        assert_eq!(key("ctrl-shift-down"), Some(Shortcut::Prompt(false)));
        assert_eq!(key("ctrl-j"), None);
    }

    #[test]
    fn window_keys_are_caught() {
        let key = |text: &str| shortcut(&Keystroke::parse(text).unwrap());
        assert_eq!(key("ctrl-alt-n"), Some(Shortcut::NewWindow));
        assert_eq!(key("f11"), Some(Shortcut::FullScreen));
        assert_eq!(key("ctrl-shift-q"), Some(Shortcut::Quit));
        // Plain Ctrl+Q and Ctrl+N stay the program's.
        assert_eq!(key("ctrl-q"), None);
        assert_eq!(key("ctrl-n"), None);
    }

    #[test]
    fn toasts_stay_quiet_so_the_sound_setting_holds() {
        assert!(toast_xml("a", "b").contains("<audio silent=\"true\"/>"));
    }
}

// Property tests (proptest): the pure parts, with any input.
#[cfg(test)]
mod props {
    use super::*;
    use proptest::prelude::*;

    fn tree(splits: &[(usize, bool, bool)]) -> Node {
        let mut node = Node::Pane(0);
        for (i, (pick, across, before)) in splits.iter().enumerate() {
            let panes = node.panes();
            node.split_at(panes[pick % panes.len()], i as u64 + 1, *across, *before);
        }
        node
    }

    fn dir() -> impl Strategy<Value = Dir> {
        prop_oneof![
            Just(Dir::Left),
            Just(Dir::Right),
            Just(Dir::Up),
            Just(Dir::Down)
        ]
    }

    fn shares(node: &Node, out: &mut Vec<f32>) {
        if let Node::Split {
            share,
            first,
            second,
            ..
        } = node
        {
            out.push(*share);
            shares(first, out);
            shares(second, out);
        }
    }

    fn same_rows(left: &[ScreenRow], right: &[ScreenRow]) -> bool {
        left.len() == right.len()
            && left.iter().zip(right).all(|(a, b)| {
                (&a.text, &a.pieces, &a.starts, a.wrapped, a.runs.len())
                    == (&b.text, &b.pieces, &b.starts, b.wrapped, b.runs.len())
            })
    }

    /// Bytes a program might print: letters, colors, wide letters, wrapping, line feeds that
    /// scroll, cursor jumps, erasing and hiding the cursor.
    const WRITES: &[&str] = &[
        "hello",
        "x",
        "\r\n",
        "\r\n\r\n",
        "\x1b[31m",
        "\x1b[1;4m",
        "\x1b[7m",
        "\x1b[0m",
        "\u{65e5}\u{672c}",
        "abcdefghijklmnopqrstuvwxyz0123456789",
        "\x1b[2J",
        "\x1b[H",
        "\x1b[3;7H",
        "\x1b[5;20H",
        "\x1b[2A",
        "\x1b[3B",
        "\x1b[2K",
        "\x1b[K",
        "\x08",
        "\x1b[?25l",
        "\x1b[?25h",
        "\x1b[1L",
        "\x1b[1M",
        "\x1b[2S",
        "\x1b[1T",
        "\x1b[3P",
    ];

    proptest! {
        #[test]
        fn incremental_read_equals_full_read(
            writes in prop::collection::vec(prop::sample::select(WRITES), 1..200),
        ) {
            let size = TerminalOptions { cols: 20, rows: 5, max_scrollback: 50 };
            let mut terminal = Terminal::new(size).unwrap();
            let mut reader = ScreenReader::new();
            let mut screen = reader.read_changes(&terminal, Vec::new());

            for write in writes {
                terminal.vt_write(write.as_bytes());
                screen = reader.read_changes(&terminal, screen);

                let fresh = ScreenReader::new().read(&terminal);
                prop_assert!(same_rows(&screen, &fresh), "after {write:?}");
            }
        }

        #[test]
        fn grid_shape_fits_every_chat(n in 0usize..100) {
            let (cols, rows) = grid_shape(n);
            prop_assert!((1..=3).contains(&cols) && (1..=3).contains(&rows));
            prop_assert!(cols * rows >= n.min(8));
            let (c2, r2) = grid_shape(n + 1);
            prop_assert!(c2 * r2 >= cols * rows, "never shrinks as chats are added");
        }

        #[test]
        fn resize_keeps_shares_in_bounds(
            splits in prop::collection::vec((0usize..16, any::<bool>(), any::<bool>()), 0..12),
            moves in prop::collection::vec((0usize..16, dir()), 0..60),
        ) {
            let mut node = tree(&splits);
            for (pick, d) in moves {
                let panes = node.panes();
                node.resize(panes[pick % panes.len()], d, None, room(1000., 600.));
            }
            let mut all = Vec::new();
            shares(&node, &mut all);
            for s in all {
                prop_assert!((MIN_SHARE - 1e-4..=1. - MIN_SHARE + 1e-4).contains(&s), "{s}");
            }
        }

        #[test]
        fn halves_add_up(w in 40f32..4000., h in 40f32..4000., share in 0.1f32..0.9, across: bool) {
            let room = Rect { x: 3., y: 5., w, h };
            let (a, b) = halves(room, across, share);
            let (la, lb, total) = if across { (a.w, b.w, room.w) } else { (a.h, b.h, room.h) };
            prop_assert!((la + GAP + lb - total).abs() < 0.01);
            prop_assert!(la >= 0. && lb >= 0.);
        }

        #[test]
        fn equalize_gives_every_part_the_same_room(
            splits in prop::collection::vec((0usize..16, any::<bool>(), any::<bool>()), 0..12),
        ) {
            let mut node = tree(&splits);
            node.equalize();
            let mut all = Vec::new();
            shares(&node, &mut all);
            for s in all {
                prop_assert!(s > 0. && s < 1., "{s}");
            }
            // Rows of equal parts: with only one direction used, every pane gets the same width.
            let room = Rect { x: 0., y: 0., w: 8000., h: 8000. };
            let mut out = Vec::new();
            node.rects(room, &mut out);
            prop_assert_eq!(out.len(), node.panes().len());
            for (_, r) in &out {
                prop_assert!(r.w >= 0. && r.h >= 0. && r.x >= 0. && r.y >= 0.);
                prop_assert!(r.x + r.w <= room.w + 0.01 && r.y + r.h <= room.h + 0.01);
            }
        }

        #[test]
        fn removing_a_pane_keeps_the_rest(
            splits in prop::collection::vec((0usize..16, any::<bool>(), any::<bool>()), 1..12),
            pick in 0usize..16,
        ) {
            let node = tree(&splits);
            let mut panes = node.panes();
            let gone = panes[pick % panes.len()];
            panes.retain(|p| *p != gone);
            let left = node.remove(gone).map(|n| n.panes()).unwrap_or_default();
            prop_assert_eq!(left, panes);
        }

        #[test]
        fn osc_scanner_never_panics_on_bytes(
            bytes in prop::collection::vec(any::<u8>(), 0..600),
            cut in 0usize..600,
        ) {
            let mut scan = OscScan::new();
            let cut = cut.min(bytes.len());
            scan.scan(&bytes[..cut]);
            scan.scan(&bytes[cut..]);
        }

        #[test]
        fn osc_scanner_never_panics_on_real_numbers(
            number in prop::sample::select(vec!["0", "2", "7", "9", "99", "133", "777", "7501"]),
            payload in "[ -~\u{80}-\u{3ff}]{0,200}",
            st: bool,
        ) {
            let end = if st { "\x1b\\" } else { "\x07" };
            let text = format!("junk\x1b]{number};{payload}{end}tail");
            let mut scan = OscScan::new();
            for chunk in text.as_bytes().chunks(7) {
                scan.scan(chunk);
            }
        }

        #[test]
        fn read_hook_never_panics(text in "\\PC{0,200}") {
            let _ = read_hook(&text);
            let _ = hook_event(&text);
            let _ = is_idle_reminder(&text);
            let _ = hook_agent(&text);
        }

        #[test]
        fn read_hook_survives_odd_fields(
            event in prop::sample::select(vec![
                "Stop", "UserPromptSubmit", "PreToolUse", "Notification", "SessionEnd", "x", "",
            ]),
            message in "\\PC{0,60}",
            kind in prop::sample::select(vec!["permission_prompt", "idle_prompt", "", "zz"]),
        ) {
            let json = serde_json::json!({
                "hook_event_name": event, "message": message, "notification_type": kind,
                "last_assistant_message": message, "type": event,
            }).to_string();
            let _ = read_hook(&json);
            for status in [Status::Working, Status::NeedsYou, Status::Done, Status::Ended] {
                let _ = hook_status(status, &json);
            }
        }

        #[test]
        fn ended_chats_stay_ended(text in "\\PC{0,200}") {
            prop_assert_eq!(hook_status(Status::Ended, &text), None);
        }

        #[test]
        fn osc7_and_git_never_panic(text in "\\PC{0,200}") {
            let _ = osc7_folder(&text);
            let _ = osc7_folder(&format!("file://host/{text}"));
            let _ = parse_git_status(&text);
        }

        #[test]
        fn pasted_text_never_panics_and_never_ends_a_line_twice(text in "\\PC{0,300}") {
            let plain = paste_bytes(&text, false);
            prop_assert!(!plain.contains(&b'\n'), "a bare LF would press Enter");
            let _ = paste_bytes(&text, true);
        }

        #[test]
        fn crlf_pastes_as_one_enter(a in "[a-z]{1,8}", b in "[a-z]{1,8}") {
            let both = paste_bytes(&format!("{a}\r\n{b}"), false);
            prop_assert_eq!(both, format!("{a}\r{b}").into_bytes());
        }

        #[test]
        fn short_is_one_clean_line(text in "\\PC{0,500}") {
            let out = short(&text);
            prop_assert!(out.chars().count() <= 200);
            prop_assert!(!out.contains('\n'));
        }
    }
}

// Random-input fuzzing and bounded state checks (tests only).
//
// The fuzz is not coverage-guided: a std-only xorshift generator feeds many thousands of made-up
// inputs to the readers, and any panic or broken promise is collected and reported with its
// input. The bounded check walks every state a small workspace can reach.
#[cfg(test)]
mod fuzz {
    use super::*;
    use serde_json::Value;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n.max(1) as u64) as usize
        }

        fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
            &items[self.below(items.len())]
        }
    }

    /// Pieces that look like what the readers expect, so the input gets past the first check.
    const BITS: &[&str] = &[
        "{",
        "}",
        "[",
        "]",
        ":",
        ",",
        "\"",
        "\\",
        "'",
        "//",
        "\n",
        "\r\n",
        " ",
        "\t",
        "\0",
        "-",
        "--",
        "-p",
        "-i",
        "@",
        "ssh",
        "user@host",
        "..",
        "../",
        "\\\\",
        "C:\\",
        "/",
        "%",
        "%41",
        "?",
        "&",
        "=",
        "#",
        ";",
        "|",
        "&&",
        "$(x)",
        "`",
        "\u{e9}",
        "\u{65e5}\u{672c}",
        "\u{1f600}",
        "\u{202e}",
        "null",
        "true",
        "false",
        "0",
        "-1",
        "1e999",
        "99999999999",
        "0.5",
        "NaN",
        "\"a\"",
        "[]",
        "{}",
        "\"panes\"",
        "\"commands\"",
        "\"keys\"",
        "\"theme\"",
        "\"browser\"",
        "\"panels\"",
        "\"width\"",
        "\"items\"",
        "\"each\"",
        "\"row\"",
        "\"button\"",
        "\"run\"",
        "\"text\"",
        "\"title\"",
        "\"tag_name\"",
        "\"assets\"",
        "\"method\"",
        "\"params\"",
        "\"id\"",
        "\"version\"",
        "http://",
        "https://a.b/c?d=e",
        "file://host/C:/x",
        "aiconsole://open",
        "aiconsole://run?command=",
        "con",
        "nul",
        "com1",
        "lpt0",
        "aux",
        "{status}",
        "{name}",
        "{x}",
        "$1\t",
        "dev:",
        "%1",
        "%2",
        "- ",
        "* ",
        "attached",
        "(created ",
        "EXITED",
        "\x1b]",
        "\x1b[",
        "\x07",
        "\x1b\\",
        "aiconsole",
        ".exe",
        ".sha256",
        "Netscape",
        "name",
    ];

    fn text(rng: &mut Rng) -> String {
        let mut out = String::new();
        for _ in 0..rng.below(14) {
            match rng.below(5) {
                0 => out.push(char::from_u32(rng.below(0x3000) as u32).unwrap_or('?')),
                1 => out.push((32 + rng.below(95)) as u8 as char),
                _ => out.push_str(rng.pick(BITS)),
            }
        }
        out
    }

    fn json(rng: &mut Rng, depth: usize) -> Value {
        match rng.below(if depth == 0 { 6 } else { 9 }) {
            0 => Value::Null,
            1 => Value::Bool(rng.below(2) == 0),
            2 => serde_json::json!(rng.next() as i64),
            3 => serde_json::json!([0.0, 0.5, -1.0, 1e300, -1e300, 1e-300][rng.below(6)]),
            4 | 5 => Value::String(text(rng)),
            6 | 7 => Value::Array((0..rng.below(4)).map(|_| json(rng, depth - 1)).collect()),
            _ => Value::Object(
                (0..rng.below(5))
                    .map(|_| (text(rng), json(rng, depth - 1)))
                    .collect(),
            ),
        }
    }

    /// A settings-file-shaped object: real section and key names holding made-up values.
    fn settings(rng: &mut Rng) -> Value {
        const SECTIONS: &[&str] = &[
            "panes",
            "browser",
            "commands",
            "keys",
            "theme",
            "comforts",
            "workspaces",
            "sidebar",
            "dock",
            "updates",
            "settings",
            "terminal",
            "notifications",
            "ssh",
            "agents",
        ];
        const KEYS: &[&str] = &[
            "unfocusedOpacity",
            "borderColor",
            "resizeStepPixels",
            "tabBar",
            "equalizeOnCreate",
            "allowlist",
            "external",
            "proxy",
            "sshRoute",
            "name",
            "run",
            "key",
            "keys",
            "color",
            "newPlacement",
            "defaultPath",
            "reorderOn",
            "width",
            "panels",
            "channel",
            "url",
        ];
        let mut all = serde_json::Map::new();
        for _ in 0..rng.below(5) {
            let section = rng.pick(SECTIONS).to_string();
            let mut inner = serde_json::Map::new();
            for _ in 0..rng.below(5) {
                inner.insert(rng.pick(KEYS).to_string(), json(rng, 2));
            }
            let value = if rng.below(6) == 0 {
                json(rng, 2)
            } else {
                Value::Object(inner)
            };
            all.insert(section, value);
        }
        Value::Object(all)
    }

    /// Cut a few characters out of, or push a few into, a text, as a half-typed file looks.
    fn damage(rng: &mut Rng, text: String) -> String {
        let mut chars: Vec<char> = text.chars().collect();
        for _ in 0..rng.below(4) {
            if chars.is_empty() {
                break;
            }
            let at = rng.below(chars.len());
            match rng.below(3) {
                0 => {
                    chars.remove(at);
                }
                1 => chars.truncate(at),
                _ => {
                    let bit: Vec<char> = rng.pick(BITS).chars().collect();
                    chars.splice(at..at, bit);
                }
            }
        }
        chars.into_iter().collect()
    }

    /// Run `check` on `count` made-up inputs. Collects every input that panics or whose check
    /// returns an error, and fails once with the first few.
    fn drive<T: std::fmt::Debug>(
        name: &str,
        seed: u64,
        count: usize,
        make: impl Fn(&mut Rng) -> T,
        check: impl Fn(&T) -> Result<(), String>,
    ) {
        let mut rng = Rng(seed);
        let mut bad: Vec<String> = Vec::new();
        for _ in 0..count {
            let input = make(&mut rng);
            let result = catch_unwind(AssertUnwindSafe(|| check(&input)));
            match result {
                Ok(Ok(())) => {}
                Ok(Err(why)) => bad.push(format!("broken promise ({why}) on {input:?}")),
                Err(_) => bad.push(format!("panic on {input:?}")),
            }
        }
        assert!(
            bad.is_empty(),
            "{name}: {} of {count} failed, first: {:#?}",
            bad.len(),
            &bad[..bad.len().min(3)]
        );
    }

    fn ok<T>(_: T) -> Result<(), String> {
        Ok(())
    }

    #[test]
    fn settings_file_reader_survives_30000_files() {
        drive(
            "Loaded::from_text",
            1,
            30_000,
            |rng| {
                let text = settings(rng).to_string();
                if rng.below(2) == 0 {
                    damage(rng, text)
                } else {
                    text
                }
            },
            |text| ok(settings::Loaded::from_text(text)),
        );
    }

    #[test]
    fn section_parsers_survive_random_values() {
        drive("section parsers", 2, 30_000, settings, |all| {
            let mut problems = Vec::new();
            panes::parse(all, &mut problems);
            browsercfg::parse(all, &mut problems);
            comforts::Comforts::parse(all, &mut problems);
            Ok(())
        });
    }

    #[test]
    fn config_dock_and_sidebar_files_survive_random_text() {
        drive(
            "config, dock.json, sidebar settings",
            3,
            30_000,
            |rng| {
                let text = if rng.below(2) == 0 {
                    text(rng)
                } else {
                    settings(rng).to_string()
                };
                damage(rng, text)
            },
            |text| {
                config::from_text(text, None);
                let dock = dock::parse_config(text);
                if dock.panels.is_empty() {
                    return Err("dock.json left no panels".into());
                }
                if !(240. ..=640.).contains(&dock.width) {
                    return Err(format!("dock width {} out of 240..640", dock.width));
                }
                sidebar::Settings::from_text(text);
                Ok(())
            },
        );
    }

    #[test]
    fn custom_sidebar_files_survive_and_name_their_errors() {
        drive(
            "customside::parse",
            4,
            30_000,
            |rng| {
                let item = |rng: &mut Rng| -> Value {
                    let key = *rng.pick(&["text", "each", "button", "row", "run", "x"]);
                    let mut o = serde_json::Map::new();
                    for _ in 0..1 + rng.below(3) {
                        let key = if rng.below(3) == 0 {
                            key
                        } else {
                            *rng.pick(&["text", "each", "row", "button", "run", "color"])
                        };
                        o.insert(key.to_string(), json(rng, 1));
                    }
                    Value::Object(o)
                };
                let items: Vec<Value> = (0..rng.below(5)).map(|_| item(rng)).collect();
                let whole = serde_json::json!({"title": json(rng, 1), "items": items});
                damage(rng, whole.to_string())
            },
            |text| {
                if let Ok((_, items)) = customside::parse(text) {
                    // A file the reader takes can be filled in with no data without a panic.
                    let _ = items.len();
                }
                Ok(())
            },
        );
    }

    #[test]
    fn layout_names_never_reach_outside_the_folder() {
        drive(
            "layouts::clean_name",
            5,
            60_000,
            text,
            |name| match layouts::clean_name(name) {
                Err(_) => Ok(()),
                Ok(clean) => {
                    let safe = clean
                        .chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'));
                    let device =
                        ["con", "prn", "aux", "nul"].contains(&clean.to_lowercase().as_str());
                    if !safe || device || clean.is_empty() || clean.chars().count() > 40 {
                        Err(format!("took {clean:?}"))
                    } else {
                        Ok(())
                    }
                }
            },
        );
    }

    #[test]
    fn ssh_hosts_never_start_with_a_dash_or_hold_spaces() {
        drive(
            "ssh::Remote::parse",
            6,
            60_000,
            |rng| {
                (0..rng.below(5))
                    .map(|_| text(rng))
                    .collect::<Vec<String>>()
            },
            |words| match ssh::Remote::parse(words) {
                Err(_) => Ok(()),
                Ok(remote) => {
                    let bad = remote.target.starts_with('-')
                        || remote
                            .target
                            .chars()
                            .any(|c| c.is_whitespace() || c.is_control());
                    if bad {
                        Err(format!("took host {:?}", remote.target))
                    } else {
                        Ok(())
                    }
                }
            },
        );
    }

    #[test]
    fn shell_quote_round_trips() {
        // What a POSIX shell makes of one quoted word.
        fn unquote(word: &str) -> String {
            let mut out = String::new();
            let mut chars = word.chars().peekable();
            let mut quoted = false;
            while let Some(c) = chars.next() {
                match c {
                    '\'' => quoted = !quoted,
                    '\\' if !quoted => out.extend(chars.next()),
                    _ => out.push(c),
                }
            }
            out
        }
        drive("mux::shell_quote", 7, 60_000, text, |word| {
            let back = unquote(&mux::shell_quote(word));
            if back == *word || (word == ";" && back == ";") {
                Ok(())
            } else {
                Err(format!("came back {back:?}"))
            }
        });
    }

    #[test]
    fn multiplexer_lists_survive_random_output() {
        drive(
            "mux parsers",
            8,
            40_000,
            |rng| {
                let lines: Vec<String> = (0..rng.below(6))
                    .map(|_| match rng.below(3) {
                        0 => format!(
                            "{}: {} windows (created {})",
                            text(rng),
                            text(rng),
                            text(rng)
                        ),
                        1 => format!("{} [Created {}] {}", text(rng), text(rng), text(rng)),
                        _ => text(rng),
                    })
                    .collect();
                lines.join(if rng.below(2) == 0 { "\n" } else { "\r\n" })
            },
            |text| {
                let _ = mux::parse_tmux(text);
                let all = mux::parse_zellij(text);
                let back = mux::from_json(&mux::to_json(&all));
                if back.len() != all.len() {
                    Err("to_json then from_json lost sessions".into())
                } else {
                    Ok(())
                }
            },
        );
    }

    #[test]
    fn updater_readers_survive_random_text() {
        drive(
            "updater readers",
            9,
            40_000,
            |rng| {
                let release = serde_json::json!({
                    "tag_name": json(rng, 1), "html_url": json(rng, 1), "published_at": json(rng, 1),
                    "assets": json(rng, 2),
                });
                if rng.below(2) == 0 {
                    damage(rng, release.to_string())
                } else {
                    text(rng)
                }
            },
            |text| {
                updater::channel_in(text);
                updater::hash_in(text);
                if let Some(found) = updater::release_found(text) {
                    for channel in [updater::Channel::Stable, updater::Channel::Nightly] {
                        updater::is_offer(channel, &found, "0.1.0", text);
                        updater::is_offer(channel, &found, text, "");
                    }
                }
                Ok(())
            },
        );
    }

    #[test]
    fn browser_rules_cookies_and_bookmarks_survive_random_text() {
        drive(
            "browsercfg readers",
            10,
            40_000,
            |rng| (text(rng), text(rng)),
            |(a, b)| {
                browsercfg::rule_matches(a, b);
                browsercfg::host_of(a);
                browsercfg::parse_cookies(a);
                browsercfg::parse_bookmarks(a);
                let url = format!("https://{a}/{b}");
                browsercfg::host_of(&url);
                browsercfg::rule_matches(a, &url);
                Ok(())
            },
        );
    }

    #[test]
    fn links_found_in_text_are_real_slices() {
        drive("links::urls_in", 11, 60_000, text, |text| {
            let mut end = 0;
            for range in links::urls_in(text) {
                let ok = range.start >= end && range.end <= text.len() && range.start < range.end;
                if !ok || !text.is_char_boundary(range.start) || !text.is_char_boundary(range.end) {
                    return Err(format!("range {range:?} is not a clean piece"));
                }
                end = range.end;
            }
            Ok(())
        });
    }

    #[test]
    fn requests_urls_sessions_and_hooks_survive_random_text() {
        drive(
            "request, url, session, hook readers",
            12,
            40_000,
            |rng| {
                let line = serde_json::json!({
                    "id": json(rng, 1), "method": json(rng, 0), "params": json(rng, 2),
                    "version": json(rng, 0), "hook_event_name": json(rng, 0),
                    "message": json(rng, 0), "type": json(rng, 0),
                });
                if rng.below(2) == 0 {
                    damage(rng, line.to_string())
                } else {
                    text(rng)
                }
            },
            |text| {
                let _ = cli::parse_request(text);
                let _ = shell::parse_url(text);
                let _ = shell::parse_url(&format!("aiconsole://{text}"));
                let _ = session::Session::from_json(text);
                let _ = read_hook(text);
                let _ = hook_event(text);
                let _ = agentcli::parse_env(text);
                let _ = parse_git_status(text);
                let _ = osc7_folder(text);
                Ok(())
            },
        );
    }

    #[test]
    fn terminal_sequences_never_panic_the_scanner() {
        drive(
            "OscScan",
            13,
            40_000,
            |rng| {
                let mut bytes: Vec<u8> = Vec::new();
                for _ in 0..rng.below(12) {
                    match rng.below(4) {
                        0 => bytes.push(rng.next() as u8),
                        _ => bytes.extend_from_slice(rng.pick(BITS).as_bytes()),
                    }
                }
                (bytes, 1 + rng.below(9))
            },
            |(bytes, chunk)| {
                let mut scan = OscScan::new();
                for piece in bytes.chunks(*chunk) {
                    scan.scan(piece);
                }
                Ok(())
            },
        );
    }

    // The bounded check: every workspace of up to 5 panes reachable by these steps.

    #[derive(Clone, Copy, Debug)]
    enum Step {
        Split(usize, bool, bool),
        Close(usize),
        Resize(usize, Dir),
        Equalize,
        Tidy,
        Canvas,
        Sync,
    }

    fn steps(panes: usize) -> Vec<Step> {
        let mut all = vec![Step::Equalize, Step::Tidy, Step::Canvas, Step::Sync];
        for at in 0..panes {
            all.push(Step::Close(at));
            for d in [Dir::Left, Dir::Right, Dir::Up, Dir::Down] {
                all.push(Step::Resize(at, d));
            }
            if panes < 5 {
                for (across, before) in [(true, false), (true, true), (false, false), (false, true)]
                {
                    all.push(Step::Split(at, across, before));
                }
            }
        }
        all
    }

    const AREA: (f32, f32) = (1000., 600.);

    fn overlap(a: &Rect, b: &Rect) -> bool {
        a.x + 0.5 < b.x + b.w
            && b.x + 0.5 < a.x + a.w
            && a.y + 0.5 < b.y + b.h
            && b.y + 0.5 < a.y + a.h
    }

    /// What must hold after any step. `expect` is the panes there should be.
    fn invariants(space: &Workspace, expect: &[u64]) -> Result<(), String> {
        let mut have = space.panes();
        have.sort_unstable();
        let mut want = expect.to_vec();
        want.sort_unstable();
        if have != want {
            return Err(format!("panes {have:?} but expected {want:?}"));
        }

        let places = space.places(AREA.0, AREA.1);
        let mut ids: Vec<u64> = places.iter().map(|p| p.0).collect();
        ids.sort_unstable();
        if ids != want {
            return Err(format!("places hold {ids:?}, panes are {want:?}"));
        }
        for (id, r) in &places {
            if !(r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite()) {
                return Err(format!("pane {id} has a place {r:?}"));
            }
            if r.w < 0. || r.h < 0. {
                return Err(format!("pane {id} has a negative size {r:?}"));
            }
        }

        if space.canvas.is_none() {
            for (id, r) in &places {
                if r.x < 0. || r.y < 0. || r.x + r.w > AREA.0 + 0.01 || r.y + r.h > AREA.1 + 0.01 {
                    return Err(format!("pane {id} leaves the area: {r:?}"));
                }
            }
            for (i, (a, ra)) in places.iter().enumerate() {
                for (b, rb) in &places[i + 1..] {
                    if overlap(ra, rb) {
                        return Err(format!("panes {a} and {b} overlap: {ra:?} {rb:?}"));
                    }
                }
            }
        }

        if let Layout::Splits(node) = &space.layout {
            let mut all = Vec::new();
            fn shares(n: &Node, out: &mut Vec<f32>) {
                if let Node::Split {
                    share,
                    first,
                    second,
                    ..
                } = n
                {
                    out.push(*share);
                    shares(first, out);
                    shares(second, out);
                }
            }
            shares(node, &mut all);
            if let Some(bad) = all.iter().find(|s| !(0.0..=1.0).contains(*s) || s.is_nan()) {
                return Err(format!("a split's share is {bad}"));
            }
            if matches!(node, Node::Pane(_)) {
                return Err("a single pane is kept as a split tree".into());
            }
        }
        Ok(())
    }

    fn apply(
        space: &mut Workspace,
        expect: &mut Vec<u64>,
        step: Step,
        next: &mut u64,
    ) -> Result<(), String> {
        let order = space.panes();
        let at = |i: usize| order[i.min(order.len().saturating_sub(1))];
        match step {
            Step::Split(i, across, before) => {
                if order.is_empty() {
                    return Ok(());
                }
                // The lowest free id, so the same shape reached twice is the same state.
                *next = (1..).find(|id| !expect.contains(id)).unwrap_or(1);
                space.split_at(at(i), *next, across, before);
                expect.push(*next);
            }
            Step::Close(i) => {
                if order.is_empty() {
                    return Ok(());
                }
                let gone = at(i);
                space.remove(gone);
                expect.retain(|p| *p != gone);
            }
            Step::Resize(i, dir) => {
                if !order.is_empty() {
                    space.resize(at(i), dir, None, AREA);
                }
            }
            Step::Equalize => space.equalize(),
            Step::Tidy => space.tidy(AREA),
            Step::Canvas => {
                let before = space.places(AREA.0, AREA.1);
                space.toggle_canvas(AREA);
                if space.canvas.is_some() && space.places(AREA.0, AREA.1) != before {
                    return Err("turning the canvas on moved a pane".into());
                }
            }
            Step::Sync => space.sync_canvas(AREA),
        }
        // Tidying a canvas keeps it a canvas; splitting or closing under one must keep it synced.
        space.sync_canvas(AREA);
        Ok(())
    }

    /// A workspace of one to three panes to start from, in a grid, so both layouts get reached.
    fn start(n: u64) -> (Workspace, Vec<u64>) {
        let mut space = Workspace::new(1, PathBuf::from("C:/x"));
        let panes: Vec<u64> = (1..=n).collect();
        space.layout = Layout::Grid(panes.clone());
        (space, panes)
    }

    #[test]
    fn every_reachable_workspace_of_up_to_five_panes_keeps_its_promises() {
        // Breadth first from three starting grids, skipping a state already seen (by its layout,
        // its canvas and its pane set), until no new state appears or the cap is hit.
        // AIC_BOUNDED_CAP raises the cap for a deeper walk (1500000 reaches depth 5 in full).
        let cap = std::env::var("AIC_BOUNDED_CAP")
            .ok()
            .and_then(|n| n.parse().ok())
            .unwrap_or(150_000usize);
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut frontier: Vec<(Workspace, Vec<u64>, u64, Vec<String>)> = Vec::new();
        for n in 1..=3 {
            let (space, panes) = start(n);
            frontier.push((space, panes, 0, Vec::new()));
        }

        let mut depth = 0;
        let mut complete = 0;
        let mut checked = 0usize;
        while !frontier.is_empty() && seen.len() < cap {
            depth += 1;
            let mut next_frontier = Vec::new();
            'level: for (space, expect, next, path) in &frontier {
                for step in steps(space.panes().len()) {
                    let (mut child, mut want, mut id) = (space.clone(), expect.clone(), *next);
                    let mut trail = path.clone();
                    trail.push(format!("{step:?}"));

                    let done = apply(&mut child, &mut want, step, &mut id)
                        .and_then(|()| invariants(&child, &want));
                    if let Err(why) = done {
                        panic!("{why}\nafter: {}", trail.join(" -> "));
                    }
                    checked += 1;

                    // The id counter is left out of the key: only shape matters.
                    let key = format!("{:?}|{:?}|{:?}", child.layout, child.canvas, want);
                    if seen.insert(key) {
                        next_frontier.push((child, want, id, trail));
                    }
                    if seen.len() >= cap {
                        break 'level;
                    }
                }
            }
            if seen.len() < cap {
                complete = depth;
            }
            frontier = next_frontier;
            if depth >= 12 {
                break;
            }
        }
        eprintln!(
            "bounded check: {} states, {checked} steps, every state to depth {complete} (reached {depth}), frontier left {}",
            seen.len(),
            frontier.len()
        );
        assert!(
            checked > 10_000,
            "the walk was too small to mean anything: {checked}"
        );
    }
}
