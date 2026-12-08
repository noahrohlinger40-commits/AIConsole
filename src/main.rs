// AIConsole: many AI chats, all on screen. The + button asks for a folder (from a list
// file) and a model (Claude's or OpenAI's), then starts Claude Code or Codex there in its
// own hidden Windows terminal (ConPTY). Up to 8 chats sit in a grid, and each one's
// terminal shrinks to fit its box. Each chat has a reader thread that rings its doorbell
// (an async channel) when the program prints, and the window wakes up, feeds that chat's
// Ghostty engine, and draws. On open, the app asks each tool whether it is signed in; when
// none is, a setup box (PowerShell plus a short guide) opens so the person can connect one.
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
//   10. Start up
//   11. Tests

// Release builds open no black console window next to the app. Debug builds keep
// it, because that is where error messages show while building.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use async_channel::Receiver;
use ghostty_vt::key::{self, Action, Encoder, Key, Mods};
use ghostty_vt::render::{CellIterator, RenderState, RowIterator};
use ghostty_vt::screen::CellWide;
use ghostty_vt::style::RgbColor;
use ghostty_vt::{Event, Terminal, TerminalOptions};
use gpui::{
    AnyElement, App, Application, Bounds, Context, Div, ElementId, FocusHandle, FontStyle,
    FontWeight, KeyDownEvent, Keystroke, PathPromptOptions, SharedString, Stateful,
    StrikethroughStyle, StyledText, TextRun, TitlebarOptions, UnderlineStyle, Window, WindowBounds,
    WindowOptions, div, font, prelude::*, px, rgb, size,
};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};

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

/// Sidebar widths, open and closed.
const SIDEBAR_OPEN: f32 = 260.;
const SIDEBAR_CLOSED: f32 = 48.;

// 1. Sidebar

/// Where a chat is at, as its sidebar row shows it.
#[derive(Clone, Copy)]
enum Status {
    Working,
    #[allow(dead_code, reason = "the hooks in step 4 set it")]
    NeedsYou,
    Done,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Status::Working => "Working",
            Status::NeedsYou => "Needs you",
            Status::Done => "Done",
        }
    }

    fn color(self) -> u32 {
        match self {
            Status::Working => 0x6cb6ff,
            Status::NeedsYou => 0xf5c542,
            Status::Done => 0x7ee787,
        }
    }
}

/// One row in the sidebar: name, status, and the last thing Claude said.
struct Chat {
    name: SharedString,
    status: Status,
    last: SharedString,
}

fn row_background(focused: bool) -> u32 {
    if focused { 0x30363d } else { 0x21262d }
}

/// The open sidebar shows each chat as a row.
fn chat_row(chat: &Chat, focused: bool) -> Div {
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
        .child(chat.name.clone())
        .child(status);

    // The last thing Claude said comes from the hooks in step 4.
    if chat.last.is_empty() {
        return row;
    }

    let last = div()
        .text_sm()
        .text_color(rgb(0x8b949e))
        .child(chat.last.clone());

    row.child(last)
}

/// The closed sidebar shows each chat as a dot in its status color, over its first letter.
fn chat_dot(chat: &Chat, focused: bool) -> Div {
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

/// The folder list: %APPDATA%\AIConsole\folders.txt, one folder per line.
/// Anyone can write it by hand, and the "Other folder…" row adds to it.
fn folders_file() -> PathBuf {
    let settings = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_default();

    settings.join("AIConsole").join("folders.txt")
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

/// Add a folder to the list, unless it is already there.
fn add_folder(file: &Path, folder: &Path) -> std::io::Result<()> {
    let mut folders = read_folders(file);
    if folders.iter().any(|known| known == folder) {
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
enum Tool {
    Claude,
    Codex,
}

const TOOLS: [Tool; 2] = [Tool::Claude, Tool::Codex];

impl Tool {
    /// The name over its models in the model list.
    fn name(self) -> &'static str {
        match self {
            Tool::Claude => "Claude",
            Tool::Codex => "OpenAI",
        }
    }

    fn program(self) -> &'static str {
        match self {
            Tool::Claude => "claude",
            Tool::Codex => "codex",
        }
    }

    /// Claude takes these names as "the newest of that kind", so its list never goes out
    /// of date. OpenAI has no such names, so these come from Codex's own list (2026-10-19)
    /// and a new OpenAI model needs a new line here.
    fn models(self) -> &'static [&'static str] {
        match self {
            Tool::Claude => &["Fable", "Opus", "Sonnet", "Haiku"],
            Tool::Codex => &["gpt-6.1-sol", "gpt-6-astra", "gpt-6-sol", "gpt-6-luna"],
        }
    }

    /// The command that answers "are you signed in?".
    fn status_args(self) -> [&'static str; 2] {
        match self {
            Tool::Claude => ["auth", "status"],
            Tool::Codex => ["login", "status"],
        }
    }
}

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

/// Find a program on the fresh PATH.
fn find_program(name: &str) -> Option<PathBuf> {
    find_in(&fresh_path()?, name)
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
    let Some(program) = find_program(tool.program()) else {
        return Connection::NotInstalled;
    };

    let mut command = std::process::Command::new(program);
    command.args(tool.status_args());

    // The same fresh PATH a chat gets, so an npm tool finds node even when node was
    // installed after the app opened.
    if let Some(path) = fresh_path() {
        command.env("PATH", path);
    }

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
    let signed_in = match tool {
        Tool::Claude => answer
            .replace(char::is_whitespace, "")
            .contains("\"loggedIn\":true"),
        Tool::Codex => succeeded,
    };

    if signed_in {
        Connection::Connected
    } else {
        Connection::NotSignedIn
    }
}

/// The command a new chat runs, as words. AICONSOLE_CMD swaps the tool for another
/// program (like pwsh while testing), and then the model is left off.
fn chat_command(test_program: Option<String>, tool: Tool, model: &str) -> Vec<String> {
    if let Some(program) = test_program {
        return program.split_whitespace().map(String::from).collect();
    }

    let words = match tool {
        Tool::Claude => ["claude", "--model", &model.to_lowercase()].map(String::from),
        Tool::Codex => ["codex", "-m", model].map(String::from),
    };
    words.to_vec()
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
fn start_hidden_terminal(
    words: &[String],
    folder: &Path,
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

    // Start it by the full path find_program picks. Given the bare name, portable-pty would
    // take npm's shell script (a file named just "codex") and Windows would refuse it.
    let program = find_program(name).map_or_else(|| name.into(), PathBuf::into_os_string);
    let mut command = CommandBuilder::new(program);
    command.args(args);
    command.cwd(folder);

    let mut program = pair
        .slave
        .spawn_command(command)
        .map_err(|err| format!("Could not start {name} in {}: {err}", folder.display()))?;
    drop(pair.slave);
    let killer = program.clone_killer();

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
    };
    Ok((hidden, output))
}

// 5. Ghostty screen

/// How some letters look. Colors are 0xRRGGBB; None means the box's normal color.
#[derive(Clone, Copy, PartialEq, Debug)]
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
            let pieces = vec![Piece {
                len: text.len(),
                look: PLAIN,
            }];
            vec![ScreenRow { text, pieces }]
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
            let mut cell_iter = self.cells.update(row)?;
            let mut x = 0;

            while let Some(cell) = cell_iter.next() {
                // A wide letter (emoji, Chinese) takes two cells; the second one is empty.
                if cell.raw_cell()?.wide()? == CellWide::SpacerTail {
                    x += 1;
                    continue;
                }

                // An empty cell is a space, so backgrounds and columns still line up.
                let before = text.len();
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

            screen.push(ScreenRow {
                text: text.into(),
                pieces,
            });
            y += 1;
        }

        snapshot.clean()?;
        Ok(screen)
    }
}

/// Plain text in the normal colors.
const PLAIN: Look = Look {
    fg: None,
    bg: None,
    bold: false,
    italic: false,
    underline: false,
    strike: false,
    faint: false,
};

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

// 6. Keys

/// Turn a key press in the window into the bytes a terminal program expects,
/// using Ghostty's key encoder (it knows arrows, Ctrl keys, and the program's key modes).
fn key_bytes(encoder: &mut Encoder, terminal: &Terminal, keystroke: &Keystroke) -> Vec<u8> {
    let mut mods = Mods::empty();
    mods.set(Mods::SHIFT, keystroke.modifiers.shift);
    mods.set(Mods::ALT, keystroke.modifiers.alt);
    mods.set(Mods::CTRL, keystroke.modifiers.control);
    mods.set(Mods::SUPER, keystroke.modifiers.platform);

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
            _ => return Key::Unidentified,
        };
        return Key::try_from(code).unwrap_or(Key::Unidentified);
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
    row: Chat,
    model: &'static str,
    terminal: Terminal,
    keys: Encoder,
    hidden: Hidden,
    reader: ScreenReader,
    screen: Vec<ScreenRow>,
    cols: u16,
    rows: u16,
    /// A new Claude chat shows only its top line. Its screen shows from the first key on.
    shown: bool,
    /// The setup box, where the person connects their tools.
    setup: bool,
}

/// What a new box shows on its top line, and how it starts.
struct BoxStart {
    name: SharedString,
    model: &'static str,
    shown: bool,
    setup: bool,
}

impl LiveChat {
    fn new(id: u64, start: BoxStart, hidden: Hidden) -> Self {
        // No scrollback until scrolling exists, so Ghostty's screen is the whole view.
        let size = TerminalOptions {
            cols: COLS,
            rows: ROWS,
            max_scrollback: 0,
        };
        let terminal = Terminal::new(size).expect("could not start Ghostty's engine");
        let mut reader = ScreenReader::new();
        let screen = reader.read(&terminal);

        let row = Chat {
            name: start.name,
            status: Status::Working,
            last: SharedString::default(),
        };

        Self {
            id,
            row,
            model: start.model,
            terminal,
            keys: Encoder::new().expect("could not start Ghostty's key encoder"),
            hidden,
            reader,
            screen,
            cols: COLS,
            rows: ROWS,
            shown: start.shown,
            setup: start.setup,
        }
    }

    /// Feed what the program printed into Ghostty, answer its questions, refresh the screen.
    fn feed(&mut self, bytes: &[u8]) {
        self.terminal.vt_write(bytes);

        // Some programs ask the terminal questions ("where is the cursor?") and wait for
        // the answer, so Ghostty's replies go straight back to the program.
        for event in self.terminal.events() {
            if let Event::PtyWrite(reply) = event {
                let _ = self.hidden.writer.write_all(&reply);
            }
        }

        self.screen = self.reader.read(&self.terminal);

        // A question Claude asks before the first key (like "Do you trust this folder?")
        // must not stay hidden: answering it blind picks its default, which can be "No, exit".
        if asks_a_question(&self.screen) {
            self.shown = true;
        }
    }

    /// Fit the terminal to its box. Claude hears the new size and redraws to fit.
    fn fit(&mut self, cols: u16, rows: u16, cell_px: (u32, u32)) {
        if (cols, rows) == (self.cols, self.rows) {
            return;
        }
        self.cols = cols;
        self.rows = rows;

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
        let bytes = key_bytes(&mut self.keys, &self.terminal, keystroke);
        let _ = self.hidden.writer.write_all(&bytes);
        self.shown = true;
    }

    /// Claude's screen, once the chat has had its first key; empty before that.
    fn screen_view(&self) -> Div {
        let screen = div().line_height(px(ROW_HEIGHT));
        if !self.shown {
            return screen;
        }

        // Each row is one line of text drawn in pieces, each with its own colors.
        let rows = self.screen.iter().map(|row| {
            let runs = row.pieces.iter().map(text_run).collect();
            let text = StyledText::new(row.text.clone()).with_runs(runs);
            div().whitespace_nowrap().child(text)
        });

        screen.children(rows)
    }
}

/// Claude's start-up questions (trust this folder, new MCP servers) end in this line.
// This matches Claude's wording, so if Claude rewords it, update this text.
fn asks_a_question(screen: &[ScreenRow]) -> bool {
    screen
        .iter()
        .any(|row| row.text.contains("Enter to confirm"))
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
}

impl AiConsole {
    fn new(cx: &mut Context<Self>) -> Self {
        let mut console = Self {
            chats: Vec::new(),
            next_id: 0,
            focused: None,
            picking: None,
            problem: None,
            sidebar_open: true,
            focus: cx.focus_handle(),
            connections: [Connection::Checking; 2],
        };
        console.check_tools(true, cx);
        console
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
        let words = chat_command(std::env::var("AICONSOLE_CMD").ok(), tool, model);

        // Claude's welcome box stays hidden until the first key. Codex asks its own
        // start-up questions, so its screen shows right away.
        let start = BoxStart {
            name: folder_name(&folder).into(),
            model,
            shown: tool == Tool::Codex,
            setup: false,
        };
        self.open_box(&words, &folder, start, cx);
    }

    /// The setup box: PowerShell in the home folder, with the guide on top.
    /// There is only ever one; asking again just sends the keys to it.
    fn start_setup(&mut self, cx: &mut Context<Self>) {
        if let Some(setup) = self.chats.iter().find(|chat| chat.setup) {
            self.focused = Some(setup.id);
            self.picking = None;
            return;
        }

        let home = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or_default();
        let start = BoxStart {
            name: "Setup".into(),
            model: "PowerShell",
            shown: true,
            setup: true,
        };
        self.open_box(&setup_command(), &home, start, cx);
    }

    /// Start a program in a new box in the grid and send the keys there.
    fn open_box(
        &mut self,
        words: &[String],
        folder: &Path,
        start: BoxStart,
        cx: &mut Context<Self>,
    ) {
        self.picking = None;
        if self.chats.len() >= MAX_CHATS {
            return;
        }

        let (hidden, output) = match start_hidden_terminal(words, folder) {
            Ok(started) => started,
            Err(problem) => {
                self.problem = Some(problem.into());
                return;
            }
        };

        let id = self.next_id;
        self.next_id += 1;
        self.chats.push(LiveChat::new(id, start, hidden));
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
                    chat.feed(&bytes);
                    if ended {
                        chat.row.status = Status::Done;
                    }
                    cx.notify();

                    // Typing exit in the setup box closes it, like the ×.
                    if ended && chat.setup {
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

    /// The × on a box: end that chat, and hand the keys to the newest one left.
    /// Closing the setup box checks the tools again, so a new sign-in shows without a restart.
    fn close_chat(&mut self, id: u64, cx: &mut Context<Self>) {
        let was_setup = self.chats.iter().any(|chat| chat.id == id && chat.setup);
        self.chats.retain(|chat| chat.id != id);

        if self.focused == Some(id) {
            self.focused = self.chats.last().map(|chat| chat.id);
        }

        if was_setup {
            self.check_tools(false, cx);
        }
    }

    fn key_down(&mut self, keystroke: &Keystroke) {
        // While picking, keys go to no chat. Escape backs out.
        if self.picking.is_some() {
            if keystroke.key == "escape" {
                self.picking = None;
            }
            return;
        }

        let focused = self.focused;
        let chat = self.chats.iter_mut().find(|chat| Some(chat.id) == focused);
        if let Some(chat) = chat {
            chat.send_key(keystroke);
        }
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
                    chat_row(&chat.row, focused)
                } else {
                    chat_dot(&chat.row, focused)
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
        let title = div()
            .flex_1()
            .truncate()
            .child(format!("{} · {}", chat.row.name, chat.model));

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
            .border_1()
            .border_color(rgb(border))
            .rounded_md()
            .overflow_hidden()
            .child(header)
            .child(chat.screen_view())
            .on_click(cx.listener(move |console, _, window, cx| {
                console.focused = Some(id);
                window.focus(&console.focus);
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
            .iter()
            .map(|&tool| self.model_group(tool, folder, cx))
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
    fn model_group(&self, tool: Tool, folder: &Path, cx: &mut Context<Self>) -> Div {
        let connection = self.connections[tool as usize];
        let ready = connection == Connection::Connected;

        let heading = match connection.label() {
            "" => tool.name().to_string(),
            reason => format!("{} · {reason}", tool.name()),
        };

        let rows: Vec<_> = tool
            .models()
            .iter()
            .enumerate()
            .map(|(index, &model)| {
                let row = button((tool.program(), index), model);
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

impl Render for AiConsole {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Measure one letter of the terminal font, then fit every chat's terminal to its box.
        // The advance is the space a letter takes; ch_width is only its ink, which is
        // narrower, and made the terminals wider than their boxes.
        let font_id = window.text_system().resolve_font(&font(FONT));
        let cell_w = window
            .text_system()
            .ch_advance(font_id, px(FONT_SIZE))
            .map(f32::from)
            .unwrap_or(FONT_SIZE * 0.6);
        let cell_px = (cell_w.round() as u32, ROW_HEIGHT as u32);

        let viewport = window.viewport_size();
        let sidebar_w = if self.sidebar_open { SIDEBAR_OPEN } else { SIDEBAR_CLOSED };
        let area_w = f32::from(viewport.width) - sidebar_w;
        let fit = fit_boxes(area_w, f32::from(viewport.height), self.chats.len(), cell_w);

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
                console.key_down(&event.keystroke);
                // The app used the key, so Windows doesn't also act on it
                // (Alt+Space would open the window menu, Alt+letters would beep).
                cx.stop_propagation();
                cx.notify();
            }))
            .children(problem)
            .child(right);

        div()
            .flex()
            .size_full()
            .child(self.sidebar(cx))
            .child(panel)
    }
}

// 10. Start up

fn main() {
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
            let console = cx.new(AiConsole::new);
            let focus = console.read(cx).focus.clone();
            window.focus(&focus);
            console
        })
        .expect("could not open the AIConsole window");
        cx.activate(true);
    });
}

// 11. Tests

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
    fn colors_become_pieces() {
        // A red word, then plain text; the cursor goes to the next row, out of the way.
        let screen = small_screen(b"\x1b[38;2;255;0;0mred\x1b[0m plain\r\n");
        assert_eq!(screen.len(), 3);

        let first = &screen[0];
        assert_eq!(first.text.trim_end(), "red plain");
        let red = Look {
            fg: Some(0xff0000),
            ..PLAIN
        };
        let expected = [
            Piece { len: 3, look: red },
            Piece {
                len: 17,
                look: PLAIN,
            },
        ];
        assert_eq!(first.pieces, expected);

        // A row of plain text is one piece.
        assert_eq!(
            screen[2].pieces,
            [Piece {
                len: 20,
                look: PLAIN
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
            ..PLAIN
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
        let both = vec![PathBuf::from(r"C:\one"), PathBuf::from(r"C:\two")];
        assert_eq!(read_folders(&file), both);

        // Spaces and blank lines from a hand-written file are skipped.
        std::fs::write(&file, "  C:\\one  \n\n").unwrap();
        assert_eq!(read_folders(&file), vec![PathBuf::from(r"C:\one")]);

        let _ = std::fs::remove_dir_all(&settings);
    }

    #[test]
    fn missing_folder_is_refused() {
        let gone = std::env::temp_dir().join("aiconsole-no-such-folder");
        assert!(start_hidden_terminal(&["pwsh".into()], &gone).is_err());
    }

    #[test]
    fn chat_command_uses_the_model() {
        let fable = chat_command(None, Tool::Claude, "Fable");
        assert_eq!(fable, ["claude", "--model", "fable"]);

        let astra = chat_command(None, Tool::Codex, "gpt-6-astra");
        assert_eq!(astra, ["codex", "-m", "gpt-6-astra"]);

        let test = chat_command(Some("pwsh -NoLogo".into()), Tool::Codex, "gpt-6-astra");
        assert_eq!(test, ["pwsh", "-NoLogo"]);
    }

    #[test]
    fn status_answers_are_read() {
        // Claude's answers, shaped like `claude auth status` printed them on 2026-12-07.
        let signed_in = "{\n  \"loggedIn\": true,\n  \"authMethod\": \"claude.ai\"\n}";
        let signed_out = "{\n  \"loggedIn\": false,\n  \"authMethod\": \"none\"\n}";
        assert_eq!(read_status(Tool::Claude, true, signed_in), Connection::Connected);
        assert_eq!(read_status(Tool::Claude, true, signed_out), Connection::NotSignedIn);

        // Codex printed "Not logged in" and failed on 2026-12-07.
        assert_eq!(read_status(Tool::Codex, false, "Not logged in"), Connection::NotSignedIn);
        assert_eq!(read_status(Tool::Codex, true, "Logged in"), Connection::Connected);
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
        let started = start_hidden_terminal(&[script.display().to_string()], &dir);
        assert!(started.is_ok(), "{:?}", started.err());
    }

    #[test]
    fn programs_are_found_on_path() {
        assert!(find_program("powershell").is_some());
        assert!(find_program("aiconsole-no-such-tool").is_none());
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
}
