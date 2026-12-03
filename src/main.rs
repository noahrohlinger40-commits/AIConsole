// AIConsole, step 1: a window with a sidebar of chats, and a panel showing
// text that went through Ghostty's terminal engine first.

use ghostty_vt::fmt::{Format, Formatter, FormatterOptions};
use ghostty_vt::{Terminal, TerminalOptions};
use gpui::{
    App, Application, Bounds, Context, SharedString, TitlebarOptions, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, rgb, size,
};

/// Where a chat is at, as its sidebar row shows it.
#[derive(Clone, Copy)]
enum Status {
    Working,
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

/// The whole window: the chats on the left, the engine test on the right.
struct AiConsole {
    chats: Vec<Chat>,
    engine_lines: Vec<SharedString>,
}

impl Render for AiConsole {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let sidebar = div()
            .w(px(280.))
            .h_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .bg(rgb(0x161b22))
            .children(self.chats.iter().map(chat_row));

        let panel = div()
            .flex_1()
            .h_full()
            .p_4()
            .bg(rgb(0x0d1117))
            .font_family("Cascadia Mono")
            .text_color(rgb(0xe6edf3))
            .children(
                self.engine_lines
                    .iter()
                    .map(|line| div().child(line.clone())),
            );

        div().flex().size_full().child(sidebar).child(panel)
    }
}

fn chat_row(chat: &Chat) -> impl IntoElement {
    let status = div()
        .text_sm()
        .text_color(rgb(chat.status.color()))
        .child(chat.status.label());

    let last = div()
        .text_sm()
        .text_color(rgb(0x8b949e))
        .child(chat.last.clone());

    div()
        .flex()
        .flex_col()
        .p_2()
        .rounded_md()
        .bg(rgb(0x21262d))
        .text_color(rgb(0xe6edf3))
        .child(chat.name.clone())
        .child(status)
        .child(last)
}

/// Feed raw terminal bytes through Ghostty's engine and read the screen back as plain text.
fn run_through_ghostty(bytes: &[u8]) -> Result<Vec<SharedString>, ghostty_vt::Error> {
    let options = TerminalOptions {
        cols: 60,
        rows: 6,
        max_scrollback: 0,
    };
    let mut terminal = Terminal::new(options)?;
    terminal.vt_write(bytes);

    let format = FormatterOptions::new()
        .with_format(Format::Plain)
        .with_trim(true);
    let text = Formatter::new(&terminal, format)?.format_alloc()?;

    let lines = String::from_utf8_lossy(&text)
        .lines()
        .map(|line| SharedString::from(line.to_string()))
        .collect();
    Ok(lines)
}

fn main() {
    // Bold green text, a reset and a line break, the way a real program prints them.
    // If the engine works, the codes vanish and only the two lines of words show.
    let sample: &[u8] = b"\x1b[1;32mHello from Ghostty's engine\x1b[0m\r\n\
        These color codes were parsed, not printed.";

    let engine_lines = run_through_ghostty(sample)
        .unwrap_or_else(|err| vec![format!("Ghostty engine error: {err:?}").into()]);

    // Fake chats until step 3 makes real ones.
    let chats = vec![
        Chat {
            name: "Matchob guardrail".into(),
            status: Status::NeedsYou,
            last: "Can I run the test suite?".into(),
        },
        Chat {
            name: "Roblox UI pass".into(),
            status: Status::Working,
            last: "Fixing the egg screen buttons".into(),
        },
        Chat {
            name: "Geo homepage".into(),
            status: Status::Done,
            last: "Pushed the fix".into(),
        },
    ];

    Application::new().run(move |cx: &mut App| {
        // Closing the window ends the app.
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let bounds = Bounds::centered(None, size(px(1000.), px(600.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("AIConsole".into()),
                ..Default::default()
            }),
            ..Default::default()
        };

        cx.open_window(options, |_, cx| {
            cx.new(|_| AiConsole {
                chats,
                engine_lines,
            })
        })
        .expect("could not open the AIConsole window");
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn ghostty_strips_color_codes() {
        let lines = super::run_through_ghostty(b"\x1b[31mred\x1b[0m\r\nnext").unwrap();
        let text: Vec<String> = lines.iter().map(|line| line.to_string()).collect();

        assert_eq!(text, ["red", "next"]);
    }
}
