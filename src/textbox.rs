// 32. TextBox
//
// cmux's TextBox: a real text field under a pane's screen, for writing a long prompt with
// the editing keys everyone knows, then sending it to the program in one go. Ctrl+Alt+B shows
// or hides it (and gives it the keys), Ctrl+Alt+J moves the keys between it and the program.
// Enter sends (Shift+Enter breaks the line), or the other way round with
// "textBox": {"submit": "ctrl-enter"}. It grows to "maxLines" lines, then scrolls.

use gpui::{
    Context, Div, InteractiveElement, Keystroke, MouseButton, ParentElement, Stateful, Styled, div,
    px,
};

use crate::{AiConsole, MONO, rgb};

// 32.1 The text and its cursor

/// What is typed, and where the cursor is (a byte place on a letter's edge).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Buf {
    pub text: String,
    pub at: usize,
}

impl Buf {
    pub fn insert(&mut self, more: &str) {
        let more = more.replace("\r\n", "\n").replace('\r', "\n");
        self.text.insert_str(self.at, &more);
        self.at += more.len();
    }

    pub fn backspace(&mut self) {
        if let Some((from, _)) = self.text[..self.at].char_indices().next_back() {
            self.text.replace_range(from..self.at, "");
            self.at = from;
        }
    }

    pub fn delete(&mut self) {
        if let Some(c) = self.text[self.at..].chars().next() {
            self.text.replace_range(self.at..self.at + c.len_utf8(), "");
        }
    }

    pub fn left(&mut self) {
        if let Some((from, _)) = self.text[..self.at].char_indices().next_back() {
            self.at = from;
        }
    }

    pub fn right(&mut self) {
        if let Some(c) = self.text[self.at..].chars().next() {
            self.at += c.len_utf8();
        }
    }

    /// The start of the cursor's line.
    pub fn home(&mut self) {
        self.at = self.text[..self.at].rfind('\n').map_or(0, |at| at + 1);
    }

    pub fn end(&mut self) {
        self.at += self.text[self.at..]
            .find('\n')
            .unwrap_or(self.text.len() - self.at);
    }

    /// The line the cursor is on and how many letters in it is.
    fn place(&self) -> (usize, usize) {
        let before = &self.text[..self.at];
        let line = before.matches('\n').count();
        let start = before.rfind('\n').map_or(0, |at| at + 1);
        (line, before[start..].chars().count())
    }

    /// Move to the same column on the line above (`up`) or below, or the line's end when it
    /// is shorter. At the top or bottom line it stays.
    pub fn vertical(&mut self, up: bool) {
        let (line, column) = self.place();
        let starts: Vec<usize> = std::iter::once(0)
            .chain(self.text.match_indices('\n').map(|(at, _)| at + 1))
            .collect();
        let target = if up {
            line.checked_sub(1)
        } else {
            Some(line + 1).filter(|n| *n < starts.len())
        };
        let Some(target) = target else {
            return;
        };

        let from = starts[target];
        let to = starts
            .get(target + 1)
            .map_or(self.text.len(), |next| next - 1);
        let letters: Vec<usize> = self.text[from..to]
            .char_indices()
            .map(|(at, _)| from + at)
            .collect();
        self.at = letters.get(column).copied().unwrap_or(to);
    }

    /// Everything typed, leaving the box empty.
    pub fn take(&mut self) -> String {
        self.at = 0;
        std::mem::take(&mut self.text)
    }

    /// The lines to show: at most `max` of them, the ones around the cursor, each with the
    /// cursor mark in the line it is on.
    pub fn shown(&self, max: usize) -> Vec<String> {
        let (line, _) = self.place();
        let mut lines: Vec<String> = self.text.split('\n').map(str::to_string).collect();
        let start = lines[..line].iter().map(|l| l.len() + 1).sum::<usize>();
        let into = self.at - start;
        lines[line].insert(into, '▏');

        let first = (line + 1)
            .saturating_sub(max)
            .min(lines.len().saturating_sub(max));
        lines.into_iter().skip(first).take(max).collect()
    }

    pub fn line_count(&self) -> usize {
        self.text.matches('\n').count() + 1
    }
}

// 32.2 One pane's box

#[derive(Default)]
pub struct TextBox {
    pub buf: Buf,
    /// The keys are here, not in the program.
    pub focused: bool,
}

/// What the box adds to a pane's height: its lines, and a little room around them.
pub fn height(lines: usize, row_height: f32) -> f32 {
    lines as f32 * row_height + 14.
}

impl AiConsole {
    /// What the pane's TextBox takes from the pane's height, 0 when it has none.
    pub fn textbox_extra(&self, pane: u64) -> f32 {
        let max = crate::comforts::current().box_max_lines;
        self.set.boxes.get(&pane).map_or(0., |tb| {
            height(tb.buf.line_count().min(max), crate::config::row_height())
        })
    }

    /// Ctrl+Alt+B: show the box with the keys; with the keys already there, hide it.
    pub fn toggle_textbox(&mut self) {
        let Some(pane) = self.focused else {
            return;
        };
        match self.set.boxes.get_mut(&pane) {
            Some(tb) if tb.focused => {
                self.set.boxes.remove(&pane);
            }
            Some(tb) => tb.focused = true,
            None => {
                self.set.boxes.insert(
                    pane,
                    TextBox {
                        focused: true,
                        ..TextBox::default()
                    },
                );
            }
        }
    }

    /// Ctrl+Alt+J: the keys go to the box, or back to the program. With no box it opens one.
    pub fn focus_textbox(&mut self) {
        let Some(pane) = self.focused else {
            return;
        };
        let tb = self.set.boxes.entry(pane).or_default();
        tb.focused = !tb.focused;
    }

    /// A key while the box has the keys: it takes every one. True when it was the box's.
    pub fn textbox_key(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) -> bool {
        let Some(pane) = self.focused else {
            return false;
        };
        let Some(tb) = self.set.boxes.get_mut(&pane).filter(|tb| tb.focused) else {
            return false;
        };
        let look = crate::comforts::current();
        let mods = &keystroke.modifiers;
        let plain = !mods.control && !mods.alt && !mods.platform;

        match keystroke.key.as_str() {
            "escape" => tb.focused = false,
            "enter" => {
                // The send key, or a line break.
                let sends = if look.box_enter_sends {
                    !mods.shift
                } else {
                    mods.control
                };
                if sends {
                    self.send_textbox(pane, cx);
                } else {
                    tb.buf.insert("\n");
                }
            }
            "backspace" => tb.buf.backspace(),
            "delete" => tb.buf.delete(),
            "left" => tb.buf.left(),
            "right" => tb.buf.right(),
            "home" => tb.buf.home(),
            "end" => tb.buf.end(),
            "up" => tb.buf.vertical(true),
            "down" => tb.buf.vertical(false),
            "space" if plain => tb.buf.insert(" "),
            "v" if mods.control => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    tb.buf.insert(&text);
                }
            }
            _ if plain => tb
                .buf
                .insert(keystroke.key_char.as_deref().unwrap_or_default()),
            _ => {}
        }
        true
    }

    /// Send what is typed to the program as a paste, then press Enter, and empty the box.
    fn send_textbox(&mut self, pane: u64, cx: &mut Context<Self>) {
        let Some(tb) = self.set.boxes.get_mut(&pane) else {
            return;
        };
        let text = tb.buf.take();
        if text.trim().is_empty() {
            return;
        }

        if let (Some(chat), Ok(enter)) = (
            self.chats.iter_mut().find(|chat| chat.id == pane),
            Keystroke::parse("enter"),
        ) {
            chat.unread = 0;
            chat.paste(&text);
            chat.send_key(&enter);
        }
        if self
            .chats
            .iter()
            .any(|chat| chat.id == pane && chat.tool == Some(crate::CODEX))
        {
            self.alerts.last_prompt = Some(pane);
        }
        cx.notify();
    }

    /// The box under a pane's screen, when it has one.
    pub fn textbox_view(
        &self,
        pane: u64,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let tb = self.set.boxes.get(&pane)?;
        let max = crate::comforts::current().box_max_lines;
        let row = crate::config::row_height();

        let room = px((width - 2. * crate::BOX_PAD - 24.).max(0.));
        let lines: Vec<_> = if tb.buf.text.is_empty() && !tb.focused {
            vec![
                div()
                    .text_color(rgb(0x6e7681))
                    .child("TextBox: Ctrl+Alt+J to type here"),
            ]
        } else if tb.buf.text.is_empty() {
            vec![div().child("▏")]
        } else {
            tb.buf
                .shown(max)
                .into_iter()
                .map(|line| {
                    div()
                        .whitespace_nowrap()
                        .child(crate::sidebar::tail_fit(&line, room, MONO, cx))
                })
                .collect()
        };

        let border = if tb.focused { 0x388bfd } else { 0x30363d };
        Some(
            div()
                .id(("textbox", pane as usize))
                .flex_none()
                .flex()
                .flex_col()
                .h(px(height(tb.buf.line_count().min(max), row)))
                .px_2()
                .py_1()
                .mt_1()
                .overflow_hidden()
                .rounded_md()
                .border_1()
                .border_color(rgb(border))
                .bg(rgb(0x0d1117))
                .text_color(rgb(0xe6edf3))
                .text_size(px(MONO.1))
                .line_height(px(row))
                .children(lines)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |console, _, window, cx| {
                        console.focused = Some(pane);
                        if let Some(tb) = console.set.boxes.get_mut(&pane) {
                            tb.focused = true;
                        }
                        window.focus(&console.focus);
                        cx.stop_propagation();
                        cx.notify();
                    }),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(text: &str) -> Buf {
        let mut buf = Buf::default();
        buf.insert(text);
        buf
    }

    #[test]
    fn typing_and_deleting_keep_the_cursor_on_letter_edges() {
        let mut buf = typed("héllo");
        buf.left();
        buf.left();
        assert_eq!(buf.at, "hél".len());
        buf.backspace();
        assert_eq!(buf.text, "hélo");
        buf.delete();
        assert_eq!(buf.text, "héo");
        buf.insert("ü");
        assert_eq!(buf.text, "héüo");
        buf.right();
        buf.right();
        assert_eq!(buf.at, buf.text.len());
        for _ in 0..5 {
            buf.backspace();
        }
        assert_eq!(buf, Buf::default());
    }

    #[test]
    fn lines_move_by_column_and_home_end_stay_on_the_line() {
        let mut buf = typed("one\ntwo three\nx");
        assert_eq!(buf.line_count(), 3);
        buf.vertical(true);
        assert_eq!(buf.place(), (1, 1), "column 1 of the line above");
        buf.end();
        assert_eq!(buf.place(), (1, 9));
        buf.vertical(false);
        assert_eq!(buf.place(), (2, 1), "the short line's end");
        buf.vertical(false);
        assert_eq!(buf.place(), (2, 1), "the last line stays");
        buf.vertical(true);
        buf.home();
        assert_eq!(buf.place(), (1, 0));
        buf.vertical(true);
        buf.vertical(true);
        assert_eq!(buf.place(), (0, 0));
    }

    #[test]
    fn crlf_pastes_become_plain_breaks_and_send_empties_the_box() {
        let mut buf = typed("a\r\nb\rc");
        assert_eq!(buf.text, "a\nb\nc");
        assert_eq!(buf.take(), "a\nb\nc");
        assert_eq!(buf, Buf::default());
    }

    #[test]
    fn only_the_lines_around_the_cursor_show() {
        let mut buf = typed("1\n2\n3\n4\n5");
        assert_eq!(buf.shown(3), ["3", "4", "5▏"]);
        buf.vertical(true);
        buf.vertical(true);
        buf.vertical(true);
        buf.vertical(true);
        assert_eq!(buf.shown(3), ["1▏", "2", "3"]);
        assert_eq!(typed("ab").shown(6), ["ab▏"]);
    }

    #[test]
    fn the_box_adds_its_lines_to_the_height() {
        assert_eq!(height(1, 18.), 32.);
        assert_eq!(height(3, 18.), 68.);
    }
}
