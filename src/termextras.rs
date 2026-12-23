// 7b. Terminal extras: a double or triple click picks a word or a line, a thin scrollbar
// shows where the box is in the scrollback, and copy mode moves a cursor around the screen
// and scrollback by keyboard (Ctrl+Shift+M, like Windows Terminal's mark mode).

use std::ops::Range;

use ghostty_vt::terminal::ScrollViewport;
use gpui::{
    Context, Div, Keystroke, MouseButton, MouseDownEvent, ParentElement, Pixels, Stateful,
    Styled, div, px, rgb, rgba,
};
use gpui::InteractiveElement;

use crate::{AiConsole, LiveChat, Look, ScreenRow, Selection, config, restyle, selected_bytes};
use crate::{highlight, selected_text};

// 1. Words and lines

/// Letters that end a word when it is double clicked, besides spaces (Ghostty's list).
const WORD_ENDS: &str = "'\"│`|:;,()[]{}<>$";

/// What a column holds: blank, a word letter, or a letter that ends words.
fn kind(row: &ScreenRow, col: usize) -> u8 {
    let Some(&at) = row.starts.get(col) else {
        return 0;
    };
    match row.text[at..].chars().next() {
        Some(c) if c.is_whitespace() => 0,
        Some(c) if WORD_ENDS.contains(c) => 2,
        Some(_) => 1,
        None => 0,
    }
}

/// The columns (first, last) of the run of the same kind that holds `col`: a word, or the
/// blanks or separators between words.
pub fn word_span(row: &ScreenRow, col: usize) -> (usize, usize) {
    let cols = row.starts.len().saturating_sub(1);
    if cols == 0 {
        return (col, col);
    }
    let col = col.min(cols - 1);
    let same = kind(row, col);

    let mut first = col;
    while first > 0 && kind(row, first - 1) == same {
        first -= 1;
    }
    let mut last = col;
    while last + 1 < cols && kind(row, last + 1) == same {
        last += 1;
    }
    (first, last)
}

/// The rows (first, last) of the line that holds row `y`: a line the terminal wrapped
/// over several rows is one line.
pub fn line_span(screen: &[ScreenRow], y: usize) -> (usize, usize) {
    let mut first = y.min(screen.len().saturating_sub(1));
    while first > 0 && screen[first - 1].wrapped {
        first -= 1;
    }
    let mut last = first.max(y);
    while last + 1 < screen.len() && screen[last].wrapped {
        last += 1;
    }
    (first, last)
}

// 2. The scrollbar

/// The thumb is never thinner than this, so it can be grabbed.
const MIN_THUMB: f32 = 18.;

/// The thumb's top and height in a track `track` tall, for a screen of `len` rows that sits
/// `offset` rows down in `total`. None when nothing scrolled off, so there is no bar.
pub fn thumb(total: u64, offset: u64, len: u64, track: f32) -> Option<(f32, f32)> {
    if total <= len || len == 0 {
        return None;
    }
    let height = (track * len as f32 / total as f32).max(MIN_THUMB.min(track));
    let top = (track - height) * offset as f32 / (total - len) as f32;
    Some((top, height))
}

/// The row offset a thumb with its top at `top` stands for (the inverse of `thumb`).
pub fn offset_at(total: u64, len: u64, track: f32, top: f32) -> usize {
    let Some((_, height)) = thumb(total, 0, len, track) else {
        return 0;
    };
    let room = (track - height).max(1.);
    let share = (top / room).clamp(0., 1.);
    (share * (total - len) as f32).round() as usize
}

impl LiveChat {
    /// The scrollbar's track in the window: its top and height in pixels.
    fn bar_track(&self) -> (f32, f32) {
        let rows = f32::from(self.terminal.rows().unwrap_or(crate::ROWS));
        (f32::from(self.screen_at.get().y) + config::now().pad_y, rows * config::row_height())
    }

    /// The mouse went down on the bar: grab the thumb where it is, or move it to the click.
    pub fn bar_press(&mut self, y: Pixels) {
        let Ok(bar) = self.terminal.scrollbar() else {
            return;
        };
        let (track_top, track) = self.bar_track();
        let at = f32::from(y) - track_top;

        self.bar_grab = match thumb(bar.total, bar.offset, bar.len, track) {
            Some((top, height)) if (top..=top + height).contains(&at) => Some(at - top),
            Some((_, height)) => Some(height / 2.),
            None => None,
        };
        self.bar_drag(y);
    }

    /// The mouse moved with the thumb held: show the rows the thumb stands for.
    pub fn bar_drag(&mut self, y: Pixels) {
        let (Some(grab), Ok(bar)) = (self.bar_grab, self.terminal.scrollbar()) else {
            return;
        };
        let (track_top, track) = self.bar_track();
        let row = offset_at(bar.total, bar.len, track, f32::from(y) - track_top - grab);

        if row as u64 != bar.offset {
            self.terminal.scroll_viewport(ScrollViewport::Row(row));
            self.refresh_screen();
        }
    }

    /// The bar on the right edge of the screen. Only a box with scrollback has one.
    pub fn scroll_bar(&self, cx: &mut Context<AiConsole>) -> Option<Stateful<Div>> {
        let bar = self.terminal.scrollbar().ok()?;
        let (_, track) = self.bar_track();
        let (top, height) = thumb(bar.total, bar.offset, bar.len, track)?;
        let id = self.id;

        let color = if self.bar_grab.is_some() { 0x8b949ecc } else { 0x8b949e66 };
        let grip = div()
            .absolute()
            .top(px(top))
            .right(px(2.))
            .w(px(5.))
            .h(px(height))
            .rounded_full()
            .bg(rgba(color));

        // A wider strip than the thumb takes the mouse, so it is easy to hit.
        Some(
            div()
                .id(("scrollbar", id as usize))
                .absolute()
                .top(px(config::now().pad_y))
                .right(px(0.))
                .w(px(11.))
                .h(px(track))
                .child(grip)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |console, event: &MouseDownEvent, _, cx| {
                        // The press is the bar's, not the screen's (that would start a pick).
                        cx.stop_propagation();
                        if let Some(chat) = console.chats.iter_mut().find(|chat| chat.id == id) {
                            chat.bar_press(event.position.y);
                        }
                        cx.notify();
                    }),
                ),
        )
    }

    /// A double click picks the word under the mouse, a triple click the line (Shift is
    /// needed while the program has the mouse, as for a drag). A fourth click starts again.
    pub fn pick_run(&mut self, spot: gpui::Point<Pixels>, cell_w: f32, clicks: usize) {
        if clicks < 2 || self.to_program {
            return;
        }
        let (col, y) = self.cell_at(spot, cell_w);
        let Some(row) = self.screen.get(y) else {
            return;
        };

        let (from, to) = if clicks.is_multiple_of(2) {
            let (first, last) = word_span(row, col);
            ((first, y), (last, y))
        } else {
            let (first, last) = line_span(&self.screen, y);
            let cols = usize::from(self.terminal.cols().unwrap_or(crate::COLS));
            ((0, first), (cols - 1, last))
        };

        // The pick is made, so the drag that follows the press must not replace it.
        self.pressed = None;
        let text = selected_text(&self.screen, from, to);
        self.selection = (!text.is_empty()).then_some(Selection { from, to, text });
    }
}

// 3. Copy mode

/// The cursor of copy mode, and where a pick began. Rows count from the top of the
/// scrollback, so they stay put while the screen scrolls.
pub struct CopyMode {
    col: usize,
    row: usize,
    anchor: Option<(usize, usize)>,
}

/// The top row that keeps `row` on a screen of `rows` rows that now starts at `top`.
pub fn follow(top: usize, rows: usize, row: usize) -> usize {
    if row < top {
        row
    } else if row >= top + rows {
        row + 1 - rows
    } else {
        top
    }
}

/// The start of the next word after `col` in this row, or None when the row has no more.
pub fn word_forward(row: &ScreenRow, col: usize) -> Option<usize> {
    let cols = row.starts.len().saturating_sub(1);
    let here = kind(row, col);
    let mut at = col;

    // Past the rest of this word, then past the blanks after it.
    while at < cols && here != 0 && kind(row, at) == here {
        at += 1;
    }
    while at < cols && kind(row, at) == 0 {
        at += 1;
    }
    (at < cols).then_some(at)
}

/// The start of the word before `col` in this row, or None when the row has none.
pub fn word_back(row: &ScreenRow, col: usize) -> Option<usize> {
    let mut at = col;
    while at > 0 && kind(row, at - 1) == 0 {
        at -= 1;
    }
    if at == 0 {
        return None;
    }
    let (first, _) = word_span(row, at - 1);
    Some(first)
}

/// The last column with a letter in it (0 for a blank row).
pub fn last_letter(row: &ScreenRow) -> usize {
    let cols = row.starts.len().saturating_sub(1);
    (0..cols).rev().find(|&col| kind(row, col) != 0).unwrap_or(0)
}

/// A key as copy mode reads it: "h", "G", "$", "ctrl-u", "pageup".
fn key_name(keystroke: &Keystroke) -> String {
    if keystroke.modifiers.control {
        return format!("ctrl-{}", keystroke.key);
    }
    let named = keystroke.key.chars().count() > 1;
    match keystroke.key_char.as_deref() {
        Some(typed) if !named && !typed.is_empty() => typed.to_string(),
        _ => keystroke.key.clone(),
    }
}

/// The color of copy mode's cursor.
const COPY_CURSOR: u32 = 0xd29922;

impl LiveChat {
    /// Ctrl+Shift+M: start copy mode with the cursor where the terminal's is, or leave it.
    pub fn toggle_copy(&mut self) {
        if self.copy.take().is_some() {
            return;
        }
        let Ok(bar) = self.terminal.scrollbar() else {
            return;
        };
        let at = |y: Result<u16, _>| usize::from(y.unwrap_or(0));
        let row = (bar.total - bar.len) as usize + at(self.terminal.cursor_y());

        self.selection = None;
        self.copy = Some(CopyMode { col: at(self.terminal.cursor_x()), row, anchor: None });
        self.show_copy_cursor();
    }

    /// Scroll so the copy cursor is on screen.
    fn show_copy_cursor(&mut self) {
        let (Some(mode), Ok(bar)) = (&self.copy, self.terminal.scrollbar()) else {
            return;
        };
        let top = follow(bar.offset as usize, bar.len as usize, mode.row);
        if top as u64 != bar.offset {
            self.terminal.scroll_viewport(ScrollViewport::Row(top));
        }
        self.refresh_screen();
    }

    /// A key while copy mode is on. None when it is off. Otherwise the key is used up, and
    /// the inner value is the text to put on the clipboard when the key copied.
    pub fn copy_key(&mut self, keystroke: &Keystroke) -> Option<Option<String>> {
        let mut mode = self.copy.take()?;
        let Ok(bar) = self.terminal.scrollbar() else {
            return Some(None);
        };
        let (top, rows, total) = (bar.offset as usize, bar.len as usize, bar.total as usize);
        let cols = usize::from(self.terminal.cols().unwrap_or(crate::COLS));
        let screen_row = self.screen.get(mode.row.saturating_sub(top));
        let half = (rows / 2).max(1);

        let mut copy = false;
        let mut stay = true;
        match key_name(keystroke).as_str() {
            "escape" | "q" => stay = false,
            "h" | "left" => mode.col = mode.col.saturating_sub(1),
            "l" | "right" => mode.col = (mode.col + 1).min(cols - 1),
            "k" | "up" => mode.row = mode.row.saturating_sub(1),
            "j" | "down" => mode.row = (mode.row + 1).min(total - 1),
            "ctrl-u" => mode.row = mode.row.saturating_sub(half),
            "ctrl-d" => mode.row = (mode.row + half).min(total - 1),
            "pageup" => mode.row = mode.row.saturating_sub(rows),
            "pagedown" => mode.row = (mode.row + rows).min(total - 1),
            "g" => mode.row = 0,
            "G" => mode.row = total - 1,
            "0" | "home" => mode.col = 0,
            "$" | "end" => mode.col = screen_row.map_or(0, last_letter),
            "w" => match screen_row.and_then(|row| word_forward(row, mode.col)) {
                Some(col) => mode.col = col,
                // No more words here: the start of the next row.
                None => (mode.col, mode.row) = (0, (mode.row + 1).min(total - 1)),
            },
            "b" => match screen_row.and_then(|row| word_back(row, mode.col)) {
                Some(col) => mode.col = col,
                None => (mode.col, mode.row) = (cols - 1, mode.row.saturating_sub(1)),
            },
            "v" | "space" => {
                mode.anchor = match mode.anchor {
                    Some(_) => None,
                    None => Some((mode.col, mode.row)),
                }
            }
            "y" | "enter" => (copy, stay) = (true, false),
            _ => {}
        }

        let text = copy.then(|| self.copied_text(&mode, cols));
        if stay {
            self.copy = Some(mode);
            self.show_copy_cursor();
        } else {
            self.refresh_screen();
        }
        Some(text)
    }

    /// What copy mode copies: the pick, or the cursor's line when nothing is picked.
    /// Reading everything leaves the screen at the newest lines.
    fn copied_text(&mut self, mode: &CopyMode, cols: usize) -> String {
        let (from, to) = match mode.anchor {
            Some(anchor) => (anchor, (mode.col, mode.row)),
            None => ((0, mode.row), (cols - 1, mode.row)),
        };
        selected_text(&self.all_rows(), from, to)
    }

    /// A row's pieces with copy mode's pick and cursor drawn on them. `top` is the
    /// scrollback row the screen starts at.
    pub fn copy_marks(
        &self,
        y: usize,
        top: usize,
        row: &ScreenRow,
        pieces: Vec<crate::Piece>,
    ) -> Vec<crate::Piece> {
        let Some(mode) = &self.copy else {
            return pieces;
        };
        let at = top + y;
        let mut pieces = pieces;

        if let Some(anchor) = mode.anchor
            && let Some(range) = selected_bytes(row, at, anchor, (mode.col, mode.row))
        {
            pieces = highlight(&pieces, range);
        }
        if at == mode.row {
            let cell = (mode.col, at);
            let range: Option<Range<usize>> = selected_bytes(row, at, cell, cell);
            let paint = |look: Look| Look { bg: Some(COPY_CURSOR), fg: Some(0x0d1117), ..look };
            if let Some(range) = range {
                pieces = restyle(&pieces, range, paint);
            }
        }
        pieces
    }
}

/// Put copy mode's text on the clipboard. On the test rig (AICONSOLE_NO_TOASTS set) the
/// clipboard is the owner's real one, so the text goes to copied.log in the settings folder.
pub fn put_on_clipboard(cx: &mut Context<AiConsole>, text: String) {
    if std::env::var_os("AICONSOLE_NO_TOASTS").is_none() {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        return;
    }
    let _ = std::fs::create_dir_all(crate::settings_folder());
    let _ = std::fs::write(crate::settings_folder().join("copied.log"), text);
}

impl AiConsole {
    /// Ctrl+Shift+M on the pane that has the keys.
    pub fn toggle_copy_mode(&mut self) {
        let focused = self.focused;
        if let Some(chat) = self.chats.iter_mut().find(|chat| Some(chat.id) == focused) {
            chat.toggle_copy();
        }
    }
}

// 4. File paths

/// Letters that end a path in a line of output (paths with spaces are not found).
fn ends_path(c: char) -> bool {
    c.is_whitespace() || "\"'`<>|*?()[]{},;".contains(c) || c.is_control()
}

/// The path text under a byte of a line, without a trailing ":12:5" line and column or the
/// sentence's punctuation. None when the text there doesn't look like a path.
pub fn path_at(text: &str, byte: usize) -> Option<String> {
    let byte = byte.min(text.len());
    let after = |at: usize| at + text[at..].chars().next().map_or(1, char::len_utf8);
    let start = text[..byte].rfind(ends_path).map_or(0, after);
    let end = text[byte..].find(ends_path).map_or(text.len(), |at| byte + at);
    let mut path = text.get(start..end)?.trim_end_matches(['.', ':']);

    // "src\\main.rs:12:5" is the file at a line and column.
    while let Some((left, number)) = path.rsplit_once(':') {
        if left.len() < 2 || number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
            break;
        }
        path = left;
    }

    let drive = path.as_bytes().get(1) == Some(&b':') && path.as_bytes()[0].is_ascii_alphabetic();
    let looks = (drive || path.contains('\\') || path.contains('/')) && !path.contains("://");
    (looks && path.len() > 2).then(|| path.to_string())
}

impl LiveChat {
    /// A Ctrl+click on a file or folder path in the output shows it in Explorer (selected,
    /// so nothing is run). Says whether the click was on a path that exists.
    pub fn open_path_at(&self, spot: gpui::Point<Pixels>, cell_w: f32) -> bool {
        let (col, y) = self.cell_at(spot, cell_w);
        let Some(row) = self.screen.get(y) else {
            return false;
        };
        let Some(&byte) = row.starts.get(col) else {
            return false;
        };
        let Some(text) = path_at(&row.text, byte) else {
            return false;
        };

        // A path with no drive starts in the chat's folder.
        let found = self.info.folder.join(&text);
        let found = found.exists().then_some(found).or_else(|| {
            let whole = std::path::PathBuf::from(&text);
            whole.exists().then_some(whole)
        });
        let Some(found) = found else {
            return false;
        };

        let shown = found.display().to_string().replace('/', "\\");
        crate::links::note_link(&format!("path: {shown}"));
        if std::env::var_os("AICONSOLE_NO_TOASTS").is_none() {
            let mut explorer = std::process::Command::new("explorer");
            if found.is_dir() {
                explorer.arg(&shown);
            } else {
                explorer.arg(format!("/select,{shown}"));
            }
            let _ = explorer.spawn();
        }
        true
    }
}

/// The strip that says copy mode is on, and its keys.
pub fn copy_bar(chat: &LiveChat, pane_width: f32, cx: &gpui::App) -> Option<Div> {
    chat.copy.as_ref()?;
    let help = "COPY  hjkl move  w b word  0 $ line  g G ends  v pick  y copy  q quit";

    // The bar sits 14 px in from each side of the pane, with its own padding and border.
    let room = (pane_width - 2. * 14. - 2. * 8. - 2.).max(0.);
    let help = crate::ellipsized(help, gpui::px(room), crate::MONO, cx);

    let bar = div()
        .min_w_0()
        .px_2()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(rgb(COPY_CURSOR))
        .bg(rgb(0x161b22))
        .text_color(rgb(0xe6edf3))
        .truncate()
        .child(help);

    Some(div().absolute().bottom(px(14.)).left(px(14.)).right(px(14.)).flex().child(bar))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ScreenReader;
    use ghostty_vt::{Terminal, TerminalOptions};

    fn rows(bytes: &[u8]) -> Vec<ScreenRow> {
        let size = TerminalOptions { cols: 30, rows: 3, max_scrollback: 0 };
        let mut terminal = Terminal::new(size).unwrap();
        terminal.vt_write(bytes);
        ScreenReader::new().read(&terminal)
    }

    #[test]
    fn a_word_stops_at_spaces_and_separators() {
        let screen = rows(b"line 12 word12 (a/b.c) end");
        let row = &screen[0];
        // The column inside "word12" picks all of it.
        assert_eq!(word_span(row, 10), (8, 13));
        // A path stays one word; the bracket ends it.
        assert_eq!(word_span(row, 17), (16, 20));
        // The first letter and the blanks after a word.
        assert_eq!(word_span(row, 0), (0, 3));
        assert_eq!(word_span(row, 4), (4, 4));
    }

    #[test]
    fn a_wrapped_line_is_one_line() {
        let screen = rows(b"abcdefghijklmnopqrstuvwxyz0123456789\r\nnext");
        assert!(screen[0].wrapped);
        assert_eq!(line_span(&screen, 0), (0, 1));
        assert_eq!(line_span(&screen, 1), (0, 1));
        assert_eq!(line_span(&screen, 2), (2, 2));
    }

    #[test]
    fn the_thumb_fits_the_track_and_inverts() {
        // Nothing scrolled off: no bar.
        assert_eq!(thumb(36, 0, 36, 500.), None);

        // 300 rows, 36 shown: at the top, the middle and the end of the scrollback.
        let (top, height) = thumb(300, 0, 36, 500.).unwrap();
        assert_eq!(top, 0.);
        assert!((height - 60.).abs() < 0.01);
        let (end, _) = thumb(300, 264, 36, 500.).unwrap();
        assert!((end + height - 500.).abs() < 0.01);

        // A tiny viewport share still leaves a thumb to grab.
        assert_eq!(thumb(100_000, 0, 36, 500.).unwrap().1, MIN_THUMB);

        for offset in [0, 1, 100, 263, 264] {
            let (top, _) = thumb(300, offset, 36, 500.).unwrap();
            assert_eq!(offset_at(300, 36, 500., top), offset as usize);
        }
        // Dragged past either end stays inside the scrollback.
        assert_eq!(offset_at(300, 36, 500., -40.), 0);
        assert_eq!(offset_at(300, 36, 500., 900.), 264);
    }

    #[test]
    fn the_cursor_stays_on_screen() {
        assert_eq!(follow(10, 5, 12), 10);
        assert_eq!(follow(10, 5, 9), 9);
        assert_eq!(follow(10, 5, 15), 11);
        assert_eq!(follow(0, 5, 4), 0);
    }

    #[test]
    fn words_move_along_a_row() {
        let screen = rows(b"one two  three");
        let row = &screen[0];
        assert_eq!(word_forward(row, 0), Some(4));
        assert_eq!(word_forward(row, 4), Some(9));
        assert_eq!(word_forward(row, 9), None);
        assert_eq!(word_back(row, 9), Some(4));
        assert_eq!(word_back(row, 5), Some(4));
        assert_eq!(word_back(row, 4), Some(0));
        assert_eq!(word_back(row, 0), None);
        assert_eq!(last_letter(row), 13);
    }

    #[test]
    fn a_path_is_found_under_the_click() {
        let at = |text: &str, find: &str| path_at(text, text.find(find).unwrap());
        assert_eq!(at("  --> src\\main.rs:12:5", "main"), Some("src\\main.rs".into()));
        let whole = at("see C:\\Users\\NoahR\\a.txt.", "Users");
        assert_eq!(whole, Some("C:\\Users\\NoahR\\a.txt".into()));
        assert_eq!(at("open (./docs/readme.md)", "docs"), Some("./docs/readme.md".into()));
        assert_eq!(at("plain words only", "words"), None);
        assert_eq!(at("see https://a.b/c", "a.b"), None);
        assert_eq!(at("time 12:30", "12"), None);
    }

    #[test]
    fn the_cursor_on_the_right_half_of_a_wide_letter_is_drawn() {
        // The cursor sits at column 2 (the empty right half of the wide letter in column 1).
        let screen = rows("\u{4f60}\x1b[1;2H".as_bytes());
        let letter = screen[0].pieces.first().unwrap();
        assert_eq!(letter.len, 3, "the wide letter is one piece");
        assert_ne!(letter.look, Look::default(), "the cursor colors it");
    }

    #[test]
    fn keys_have_plain_names() {
        let name = |text: &str| key_name(&Keystroke::parse(text).unwrap());
        assert_eq!(name("h"), "h");
        assert_eq!(name("ctrl-u"), "ctrl-u");
        assert_eq!(name("pageup"), "pageup");
        assert_eq!(name("space"), "space");
        assert_eq!(name("escape"), "escape");
    }
}
