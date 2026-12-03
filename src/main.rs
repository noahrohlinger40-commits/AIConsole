// AIConsole, step 2: one live chat. The program runs in a hidden Windows terminal
// (ConPTY). A reader thread rings a doorbell (an async channel) whenever the program
// prints, and the window wakes up, feeds Ghostty's engine, and draws the screen.
//
// Contents (search for the number, like "// 2.", to jump there):
//   1. Sidebar
//   2. Hidden terminal and reader thread
//   3. Ghostty screen
//   4. Keys
//   5. Window
//   6. Start up
//   7. Tests

// Release builds open no black console window next to the app. Debug builds keep
// it, because that is where error messages show while building.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io::{Read, Write};
use std::path::Path;

use async_channel::Receiver;
use ghostty_vt::fmt::{Format, Formatter, FormatterOptions};
use ghostty_vt::key::{self, Action, Encoder, Key, Mods};
use ghostty_vt::{Event, Terminal, TerminalOptions};
use gpui::{
    App, Application, Bounds, Context, FocusHandle, KeyDownEvent, Keystroke, SharedString,
    TitlebarOptions, Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb, size,
};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};

// Fixed size for now; the screen follows the window size in a later step.
const COLS: u16 = 120;
const ROWS: u16 = 36;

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

fn chat_row(chat: &Chat) -> impl IntoElement {
    let status = div()
        .text_sm()
        .text_color(rgb(chat.status.color()))
        .child(chat.status.label());

    let row = div()
        .flex()
        .flex_col()
        .p_2()
        .rounded_md()
        .bg(rgb(0x21262d))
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

// 2. Hidden terminal and reader thread

/// The hidden Windows terminal the program runs in.
struct Hidden {
    // Closing this ends the hidden terminal, so it is kept even though nothing reads it.
    _pty: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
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
fn start_hidden_terminal(command_line: &str, folder: &Path) -> (Hidden, Receiver<Ring>) {
    let pty_size = PtySize {
        rows: ROWS,
        cols: COLS,
        ..Default::default()
    };
    let pair = native_pty_system()
        .openpty(pty_size)
        .expect("could not open a hidden terminal");

    let mut words = command_line.split_whitespace();
    let mut command = CommandBuilder::new(words.next().unwrap_or("claude"));
    command.args(words);
    command.cwd(folder);

    let mut program = pair
        .slave
        .spawn_command(command)
        .expect("could not start the chat program");
    drop(pair.slave);

    let mut reader = pair
        .master
        .try_clone_reader()
        .expect("could not read the terminal");
    let writer = pair
        .master
        .take_writer()
        .expect("could not write to the terminal");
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
        _pty: pair.master,
        writer,
    };
    (hidden, output)
}

// 3. Ghostty screen

/// Read Ghostty's screen as one line of text per row, with a block where the cursor is.
fn screen_text(terminal: &Terminal) -> Vec<SharedString> {
    let options = FormatterOptions::new().with_format(Format::Plain);
    let text = Formatter::new(terminal, options).and_then(|mut formatter| formatter.format_alloc());

    let text = match text {
        Ok(text) => String::from_utf8_lossy(&text).into_owned(),
        Err(err) => return vec![format!("Ghostty error: {err:?}").into()],
    };

    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    lines.resize(ROWS as usize, String::new());

    let cursor_visible = terminal.is_cursor_visible().unwrap_or(false);
    let cursor = terminal
        .cursor_x()
        .and_then(|x| Ok((x, terminal.cursor_y()?)));

    if let (true, Ok((x, y))) = (cursor_visible, cursor) {
        if let Some(line) = lines.get_mut(y as usize) {
            put_cursor(line, x as usize);
        }
    }

    // An empty row would collapse to no height, so it gets one space.
    lines
        .into_iter()
        .map(|line| {
            if line.is_empty() {
                " ".to_string()
            } else {
                line
            }
        })
        .map(SharedString::from)
        .collect()
}

/// Draw the cursor as a block at column x.
// Kept simple: one char per column, so wide characters (emoji, CJK) shift it right.
fn put_cursor(line: &mut String, x: usize) {
    let mut cells: Vec<char> = line.chars().collect();

    if cells.len() <= x {
        cells.resize(x + 1, ' ');
    }
    cells[x] = '█';

    *line = cells.into_iter().collect();
}

// 4. Keys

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

// 5. Window

/// The whole window: the chat's row on the left, its live screen on the right.
struct AiConsole {
    chat: Chat,
    terminal: Terminal,
    keys: Encoder,
    hidden: Hidden,
    screen: Vec<SharedString>,
    focus: FocusHandle,
}

impl AiConsole {
    fn new(command: &str, folder: &Path, cx: &mut Context<Self>) -> Self {
        let (hidden, output) = start_hidden_terminal(command, folder);

        // Way 2, the doorbell: this task sleeps until a thread rings,
        // so the window never waits on the program and never freezes.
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

                let fed = this.update(cx, |console, cx| {
                    console.feed(&bytes);
                    if ended {
                        console.chat.status = Status::Done;
                    }
                    cx.notify();
                });
                if fed.is_err() {
                    return;
                }
            }
        })
        .detach();

        // No scrollback until scrolling exists, so Ghostty's screen is the whole view.
        let size = TerminalOptions {
            cols: COLS,
            rows: ROWS,
            max_scrollback: 0,
        };
        let terminal = Terminal::new(size).expect("could not start Ghostty's engine");
        let screen = screen_text(&terminal);

        let name = folder
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| folder.display().to_string());

        Self {
            chat: Chat {
                name: name.into(),
                status: Status::Working,
                last: SharedString::default(),
            },
            terminal,
            keys: Encoder::new().expect("could not start Ghostty's key encoder"),
            hidden,
            screen,
            focus: cx.focus_handle(),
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

        self.screen = screen_text(&self.terminal);
    }

    fn send_key(&mut self, event: &KeyDownEvent) {
        let bytes = key_bytes(&mut self.keys, &self.terminal, &event.keystroke);
        let _ = self.hidden.writer.write_all(&bytes);
    }
}

impl Render for AiConsole {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sidebar = div()
            .w(px(260.))
            .h_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .bg(rgb(0x161b22))
            .child(chat_row(&self.chat));

        let rows = self
            .screen
            .iter()
            .map(|line| div().whitespace_nowrap().child(line.clone()));

        let screen = div()
            .flex_1()
            .h_full()
            .p_4()
            .bg(rgb(0x0d1117))
            .font_family("Cascadia Mono")
            .text_size(px(14.))
            .text_color(rgb(0xe6edf3))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|console, event, _window, cx| {
                console.send_key(event);
                // The chat used the key, so Windows doesn't also act on it
                // (Alt+Space would open the window menu, Alt+letters would beep).
                cx.stop_propagation();
            }))
            .children(rows);

        div().flex().size_full().child(sidebar).child(screen)
    }
}

// 6. Start up

fn main() {
    // AICONSOLE_CMD swaps Claude for another program, like pwsh while testing.
    let command = std::env::var("AICONSOLE_CMD").unwrap_or_else(|_| "claude".to_string());
    let folder = std::env::current_dir().expect("could not read the current folder");

    Application::new().run(move |cx: &mut App| {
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
            let console = cx.new(|cx| AiConsole::new(&command, &folder, cx));
            let focus = console.read(cx).focus.clone();
            window.focus(&focus);
            console
        })
        .expect("could not open the AIConsole window");
        cx.activate(true);
    });
}

// 7. Tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ghostty_reads_text_and_places_cursor() {
        let size = TerminalOptions {
            cols: COLS,
            rows: ROWS,
            max_scrollback: 0,
        };
        let mut terminal = Terminal::new(size).unwrap();
        terminal.vt_write(b"\x1b[31mred\x1b[0m\r\nnext");

        let lines = screen_text(&terminal);

        assert_eq!(lines.len(), ROWS as usize);
        assert_eq!(lines[0].trim_end(), "red");
        assert_eq!(lines[1].trim_end(), "next█");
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
}
