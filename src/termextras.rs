// 7b. Terminal extras: a double or triple click picks a word or a line, a thin scrollbar
// shows where the box is in the scrollback, and copy mode moves a cursor around the screen
// and scrollback by keyboard (Ctrl+Shift+M, like Windows Terminal's mark mode).

use std::ops::Range;

use ghostty_vt::terminal::ScrollViewport;
use gpui::InteractiveElement;
use gpui::{
    Context, Div, Keystroke, MouseButton, MouseDownEvent, ParentElement, Pixels, Stateful, Styled,
    div, px, rgb, rgba,
};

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

/// The color of a rail tick.
const RAIL: u32 = 0xe3b341cc;

/// Where on a track `track` tall each marked row of `total` goes. A row past the end (the
/// scrollback was trimmed) has no tick.
pub fn rail_ticks(marks: &[u64], total: u64, track: f32) -> Vec<f32> {
    if total == 0 {
        return Vec::new();
    }
    let ticks = marks.iter().filter(|&&row| row < total);
    ticks
        .map(|&row| (track * row as f32 / total as f32).min(track - 2.).max(0.))
        .collect()
}

impl LiveChat {
    /// The scrollbar's track in the window: its top and height in pixels.
    fn bar_track(&self) -> (f32, f32) {
        let rows = f32::from(self.terminal.rows().unwrap_or(crate::ROWS));
        (
            f32::from(self.screen_at.get().y) + config::now().pad_y,
            rows * config::row_height(),
        )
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

        let color = if self.bar_grab.is_some() {
            0x8b949ecc
        } else {
            0x8b949e66
        };
        let grip = div()
            .absolute()
            .top(px(top))
            .right(px(2.))
            .w(px(5.))
            .h(px(height))
            .rounded_full()
            .bg(rgba(color));

        // The turn rail: a tick where each prompt sent to an agent went in (see 35).
        let ticks = rail_ticks(&self.agent_state.marks, bar.total, track)
            .into_iter()
            .map(|top| {
                div()
                    .absolute()
                    .top(px(top))
                    .left(px(0.))
                    .w(px(11.))
                    .h(px(2.))
                    .bg(rgba(RAIL))
            });

        // A wider strip than the thumb takes the mouse, so it is easy to hit.
        Some(
            div()
                .id(("scrollbar", id as usize))
                .absolute()
                .top(px(config::now().pad_y))
                .right(px(0.))
                .w(px(11.))
                .h(px(track))
                .children(ticks)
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

/// How a pick covers the rows between its two ends: letter by letter like reading (v),
/// whole lines (V), or a block of columns (Ctrl+V).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Shape {
    Letters,
    Lines,
    Block,
}

/// The cursor of copy mode, and where a pick began. Rows count from the top of the
/// scrollback, so they stay put while the screen scrolls.
pub struct CopyMode {
    col: usize,
    row: usize,
    anchor: Option<(usize, usize)>,
    shape: Shape,
    /// The search being typed (after / or ?): its text, and whether it looks forward.
    prompt: Option<(String, bool)>,
    /// The last search, for n and N: its text, and whether it looked forward.
    search: Option<(String, bool)>,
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

/// What each column of a row holds: 0 for a blank, else the kind of its letter. With `big`
/// every letter that is no blank is alike, so a word is anything between spaces (W, B, E).
pub fn classes(row: &ScreenRow, big: bool) -> Vec<u8> {
    let cols = row.starts.len().saturating_sub(1);
    (0..cols)
        .map(|col| match kind(row, col) {
            0 => 0,
            _ if big => 1,
            other => other,
        })
        .collect()
}

/// Where the next word starts after `at` (column, row), looking on later rows when this one
/// has no more, the way vim's w does. A row with nothing in it counts as a word. `get` gives
/// a row's classes. At the end of the scrollback it stays where it is.
pub fn next_start(
    at: (usize, usize),
    total: usize,
    get: &mut dyn FnMut(usize) -> Vec<u8>,
) -> (usize, usize) {
    let (mut col, mut row) = at;
    let mut cls = get(row);
    let here = cls.get(col).copied().unwrap_or(0);

    // Past the rest of this word, then past the blanks after it.
    while here != 0 && cls.get(col) == Some(&here) {
        col += 1;
    }
    loop {
        while cls.get(col) == Some(&0) {
            col += 1;
        }
        if col < cls.len() {
            return (col, row);
        }
        if row + 1 >= total {
            return at;
        }
        row += 1;
        cls = get(row);
        col = 0;
        if cls.iter().all(|&kind| kind == 0) {
            return (0, row);
        }
    }
}

/// Where the word before `at` starts (vim's b), looking on earlier rows when this one has
/// no more. A row with nothing in it counts as a word. At the top it stays where it is.
pub fn prev_start(at: (usize, usize), get: &mut dyn FnMut(usize) -> Vec<u8>) -> (usize, usize) {
    let (mut col, mut row) = at;
    let mut cls = get(row);
    col = col.min(cls.len());

    // Back over blanks, and over the starts of rows.
    loop {
        while col > 0 && cls[col - 1] == 0 {
            col -= 1;
        }
        if col > 0 {
            break;
        }
        if row == 0 {
            return at;
        }
        row -= 1;
        cls = get(row);
        col = cls.len();
        if cls.iter().all(|&kind| kind == 0) {
            return (0, row);
        }
    }

    let word = cls[col - 1];
    while col > 0 && cls[col - 1] == word {
        col -= 1;
    }
    (col, row)
}

/// Where the next word ends (vim's e): the end of this word if it is not on it yet, else of
/// the one after, on this row or a later one. At the end of the scrollback it stays.
pub fn word_end(
    at: (usize, usize),
    total: usize,
    get: &mut dyn FnMut(usize) -> Vec<u8>,
) -> (usize, usize) {
    let (mut col, mut row) = at;
    let mut cls = get(row);
    col += 1;

    loop {
        while cls.get(col) == Some(&0) {
            col += 1;
        }
        if col < cls.len() {
            break;
        }
        if row + 1 >= total {
            return at;
        }
        row += 1;
        cls = get(row);
        col = 0;
    }

    let word = cls[col];
    while cls.get(col + 1) == Some(&word) {
        col += 1;
    }
    (col, row)
}

/// The first column of a row with a letter in it (0 for a blank row).
fn first_letter(row: &ScreenRow) -> usize {
    let cols = row.starts.len().saturating_sub(1);
    (0..cols).find(|&col| kind(row, col) != 0).unwrap_or(0)
}

/// The last column with a letter in it (0 for a blank row).
pub fn last_letter(row: &ScreenRow) -> usize {
    let cols = row.starts.len().saturating_sub(1);
    (0..cols)
        .rev()
        .find(|&col| kind(row, col) != 0)
        .unwrap_or(0)
}

/// Where `query` is found, as (column, row), in reading order. A query with no capital
/// letter ignores case, like vim's smartcase.
pub fn matches_of(rows: &[ScreenRow], query: &str) -> Vec<(usize, usize)> {
    if query.is_empty() {
        return Vec::new();
    }
    let exact = query.chars().any(char::is_uppercase);
    let needle = if exact {
        query.to_string()
    } else {
        query.to_ascii_lowercase()
    };

    let mut found = Vec::new();
    for (y, row) in rows.iter().enumerate() {
        let text = if exact {
            row.text.to_string()
        } else {
            row.text.to_ascii_lowercase()
        };
        for (byte, _) in text.match_indices(&needle) {
            let col = row
                .starts
                .iter()
                .position(|&start| start == byte)
                .unwrap_or(0);
            found.push((col, y));
        }
    }
    found
}

/// The match after `from` (or before it, when `forward` is false), wrapping around the ends.
pub fn match_from(
    found: &[(usize, usize)],
    from: (usize, usize),
    forward: bool,
) -> Option<(usize, usize)> {
    // Matches are as (column, row); reading order puts the row first.
    let order = |&(col, row): &(usize, usize)| (row, col);
    let here = order(&from);

    if forward {
        let after = found.iter().find(|spot| order(spot) > here);
        after.or(found.first()).copied()
    } else {
        let before = found.iter().rev().find(|spot| order(spot) < here);
        before.or(found.last()).copied()
    }
}

/// The text of a block pick: the columns between the two ends, on every row between them.
pub fn block_text(rows: &[ScreenRow], a: (usize, usize), b: (usize, usize)) -> String {
    let (cols, first, last) = ((a.0.min(b.0), a.0.max(b.0)), a.1.min(b.1), a.1.max(b.1));
    let mut lines = Vec::new();

    for (y, row) in rows.iter().enumerate().take(last + 1).skip(first) {
        let range = selected_bytes(row, y, (cols.0, y), (cols.1, y));
        lines.push(range.map_or("", |range| row.text[range].trim_end()));
    }
    lines.join("\r\n")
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

/// What a copy mode key did besides moving the cursor.
#[derive(PartialEq, Debug)]
enum Then {
    Stay,
    Leave,
    /// Leave, and copy: the whole logical line under the cursor (Y), or the pick (y).
    Copy {
        line: bool,
    },
}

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
        self.copy = Some(CopyMode {
            col: at(self.terminal.cursor_x()),
            row,
            anchor: None,
            shape: Shape::Letters,
            prompt: None,
            search: None,
        });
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

    /// The classes of one row of the whole scrollback (counted from its top), scrolling the
    /// screen to it when it is not shown.
    fn classes_at(&mut self, row: usize, big: bool) -> Vec<u8> {
        let Ok(bar) = self.terminal.scrollbar() else {
            return Vec::new();
        };
        let (mut top, rows) = (bar.offset as usize, bar.len as usize);

        if row < top || row >= top + rows {
            top = row
                .saturating_sub(rows / 2)
                .min((bar.total as usize).saturating_sub(rows));
            self.terminal.scroll_viewport(ScrollViewport::Row(top));
            self.refresh_screen();
        }
        self.screen
            .get(row - top)
            .map(|row| classes(row, big))
            .unwrap_or_default()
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

        let then = if mode.prompt.is_some() {
            self.prompt_key(&mut mode, keystroke)
        } else {
            self.move_key(&mut mode, keystroke, (top, rows, total, cols))
        };

        let text = match then {
            Then::Copy { line } => Some(self.copied_text(&mode, cols, line)),
            _ => None,
        };
        if then == Then::Stay {
            self.copy = Some(mode);
            self.show_copy_cursor();
        } else {
            self.refresh_screen();
        }
        Some(text)
    }

    /// A key while a search is being typed: letters add to it, Enter runs it, Escape drops it.
    fn prompt_key(&mut self, mode: &mut CopyMode, keystroke: &Keystroke) -> Then {
        let Some((mut typed, forward)) = mode.prompt.take() else {
            return Then::Stay;
        };

        match keystroke.key.as_str() {
            "escape" => return Then::Stay,
            "enter" => {
                let query = if typed.is_empty() {
                    mode.search
                        .as_ref()
                        .map(|(last, _)| last.clone())
                        .unwrap_or_default()
                } else {
                    typed
                };
                mode.search = Some((query, forward));
                self.jump_to_match(mode, forward);
                return Then::Stay;
            }
            "backspace" => {
                typed.pop();
            }
            "space" => typed.push(' '),
            // The typed letter; a key that carries no text but is one letter is that letter.
            _ if !keystroke.modifiers.control => {
                let letter = keystroke.key_char.as_deref();
                let one = (keystroke.key.chars().count() == 1).then_some(keystroke.key.as_str());
                typed.push_str(letter.or(one).unwrap_or_default());
            }
            _ => {}
        }
        mode.prompt = Some((typed, forward));
        Then::Stay
    }

    /// Move the cursor to the next match of the last search (n), or the one before it (N).
    /// `forward` is the way to go, already turned around for N by the caller.
    fn jump_to_match(&mut self, mode: &mut CopyMode, forward: bool) {
        let Some((query, _)) = mode.search.clone() else {
            return;
        };
        let found = matches_of(&self.all_rows(), &query);
        if let Some((col, row)) = match_from(&found, (mode.col, mode.row), forward) {
            (mode.col, mode.row) = (col, row);
        }
    }

    /// A key that moves the cursor or changes the pick. `view` is the screen's top row,
    /// its rows, the rows in all, and the columns.
    fn move_key(
        &mut self,
        mode: &mut CopyMode,
        keystroke: &Keystroke,
        view: (usize, usize, usize, usize),
    ) -> Then {
        let (top, rows, total, cols) = view;
        let screen_row = self.screen.get(mode.row.saturating_sub(top));
        let (first, last) = screen_row.map_or((0, 0), |row| (first_letter(row), last_letter(row)));
        let half = (rows / 2).max(1);
        let name = key_name(keystroke);
        let spot = (mode.col, mode.row);

        match name.as_str() {
            "escape" | "q" => return Then::Leave,
            "y" | "enter" => return Then::Copy { line: false },
            "Y" => return Then::Copy { line: true },

            "h" | "left" => mode.col = mode.col.saturating_sub(1),
            "l" | "right" => mode.col = (mode.col + 1).min(cols - 1),
            "k" | "up" => mode.row = mode.row.saturating_sub(1),
            "j" | "down" => mode.row = (mode.row + 1).min(total - 1),
            "0" | "home" => mode.col = 0,
            "^" => mode.col = first,
            "$" | "end" => mode.col = last,
            "g" => mode.row = 0,
            "G" => mode.row = total - 1,
            "H" => mode.row = top,
            "M" => mode.row = (top + rows / 2).min(total - 1),
            "L" => mode.row = (top + rows - 1).min(total - 1),

            "ctrl-u" => mode.row = mode.row.saturating_sub(half),
            "ctrl-d" => mode.row = (mode.row + half).min(total - 1),
            "pageup" | "ctrl-b" => mode.row = mode.row.saturating_sub(rows),
            "pagedown" | "ctrl-f" => mode.row = (mode.row + rows).min(total - 1),

            // Ctrl+Y and Ctrl+E scroll a line and keep the cursor on the screen.
            "ctrl-y" | "ctrl-e" => {
                let delta = if name == "ctrl-y" { -1 } else { 1 };
                self.terminal.scroll_viewport(ScrollViewport::Delta(delta));
                let now = self
                    .terminal
                    .scrollbar()
                    .map_or(top, |bar| bar.offset as usize);
                mode.row = mode.row.clamp(now, (now + rows - 1).min(total - 1));
            }

            "w" | "W" | "b" | "B" | "e" | "E" => {
                let big = name.chars().all(char::is_uppercase);
                let mut get = |row: usize| self.classes_at(row, big);
                let moved = match name.to_ascii_lowercase().as_str() {
                    "w" => next_start(spot, total, &mut get),
                    "b" => prev_start(spot, &mut get),
                    _ => word_end(spot, total, &mut get),
                };
                (mode.col, mode.row) = moved;
            }

            // Picking: v by letters, V by lines, Ctrl+V by block; the same key again lets go.
            "v" | "space" => pick(mode, Shape::Letters),
            "V" => pick(mode, Shape::Lines),
            "ctrl-v" => pick(mode, Shape::Block),
            "o" => {
                if let Some(anchor) = mode.anchor.replace(spot) {
                    (mode.col, mode.row) = anchor;
                }
            }

            "/" => mode.prompt = Some((String::new(), true)),
            "?" => mode.prompt = Some((String::new(), false)),
            "n" | "N" => {
                let was = mode.search.as_ref().is_none_or(|(_, forward)| *forward);
                self.jump_to_match(mode, was == (name == "n"));
            }
            _ => {}
        }
        Then::Stay
    }

    /// What copy mode copies: the pick, or the cursor's line when nothing is picked; with
    /// `line`, the whole logical line (rows the terminal wrapped are one). Reading
    /// everything leaves the screen at the newest lines.
    fn copied_text(&mut self, mode: &CopyMode, cols: usize, line: bool) -> String {
        let all = self.all_rows();
        let cursor = (mode.col, mode.row);

        if line {
            let (first, last) = line_span(&all, mode.row);
            return selected_text(&all, (0, first), (cols - 1, last));
        }
        match mode.anchor {
            Some(anchor) if mode.shape == Shape::Letters => selected_text(&all, anchor, cursor),
            Some(anchor) if mode.shape == Shape::Lines => {
                let (first, last) = (anchor.1.min(cursor.1), anchor.1.max(cursor.1));
                selected_text(&all, (0, first), (cols - 1, last))
            }
            Some(anchor) => block_text(&all, anchor, cursor),
            None => selected_text(&all, (0, mode.row), (cols - 1, mode.row)),
        }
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
        let cursor = (mode.col, mode.row);

        if let Some(anchor) = mode.anchor {
            let (first, last) = (anchor.1.min(cursor.1), anchor.1.max(cursor.1));
            let range = match mode.shape {
                Shape::Letters => selected_bytes(row, at, anchor, cursor),
                Shape::Lines => selected_bytes(row, at, (0, first), (usize::MAX, last)),
                Shape::Block => {
                    let (a, b) = (anchor.0.min(cursor.0), anchor.0.max(cursor.0));
                    let inside = (first..=last).contains(&at);
                    inside
                        .then(|| selected_bytes(row, at, (a, at), (b, at)))
                        .flatten()
                }
            };
            if let Some(range) = range {
                pieces = highlight(&pieces, range);
            }
        }
        if at == mode.row {
            let cell = (mode.col, at);
            let range: Option<Range<usize>> = selected_bytes(row, at, cell, cell);
            let paint = |look: Look| Look {
                bg: Some(COPY_CURSOR),
                fg: Some(0x0d1117),
                ..look
            };
            if let Some(range) = range {
                pieces = restyle(&pieces, range, paint);
            }
        }
        pieces
    }
}

/// v, V or Ctrl+V: start a pick of this shape at the cursor, or let go of the pick when it
/// already is this shape.
fn pick(mode: &mut CopyMode, shape: Shape) {
    if mode.anchor.is_some() && mode.shape == shape {
        mode.anchor = None;
        return;
    }
    mode.anchor.get_or_insert((mode.col, mode.row));
    mode.shape = shape;
}

/// Put copy mode's text on the clipboard. On the test rig (AICONSOLE_NO_TOASTS set) the
/// clipboard is the owner's real one, so the text goes to copied.log in the settings folder.
pub fn put_on_clipboard(cx: &mut Context<AiConsole>, text: String) {
    let text = crate::comforts::copy_text(text);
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

/// The file or folder a path in the output names, if it is there. A path with no drive starts
/// in the chat's folder. A network path (\\host\share) is left alone: asking whether it
/// exists would contact that host.
fn existing_path(folder: &std::path::Path, text: &str) -> Option<std::path::PathBuf> {
    if crate::shell::is_network_path(text) {
        return None;
    }
    let found = folder.join(text);
    found.exists().then_some(found).or_else(|| {
        let whole = std::path::PathBuf::from(text);
        whole.exists().then_some(whole)
    })
}

/// The path text under a byte of a line, without a trailing ":12:5" line and column or the
/// sentence's punctuation. None when the text there doesn't look like a path.
pub fn path_at(text: &str, byte: usize) -> Option<String> {
    let byte = byte.min(text.len());
    let after = |at: usize| at + text[at..].chars().next().map_or(1, char::len_utf8);
    let start = text[..byte].rfind(ends_path).map_or(0, after);
    let end = text[byte..]
        .find(ends_path)
        .map_or(text.len(), |at| byte + at);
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

        let Some(found) = existing_path(&self.info.folder, &text) else {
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

/// The strip that says copy mode is on, and its keys. While a search is typed it shows
/// the search; while something is picked it names the pick.
pub fn copy_bar(chat: &LiveChat, pane_width: f32, cx: &gpui::App) -> Option<Div> {
    let mode = chat.copy.as_ref()?;
    let help = match (&mode.prompt, mode.anchor, mode.shape) {
        (Some((typed, forward)), _, _) => {
            format!("{}{typed}\u{258f}", if *forward { '/' } else { '?' })
        }
        (None, Some(_), Shape::Letters) => "PICK  v V ^v shape  o ends  y copy  Esc quit".into(),
        (None, Some(_), Shape::Lines) => {
            "PICK LINES  v V ^v shape  o ends  y copy  Esc quit".into()
        }
        (None, Some(_), Shape::Block) => {
            "PICK BLOCK  v V ^v shape  o ends  y copy  Esc quit".into()
        }
        _ => "COPY  hjkl w b e  0 ^ $  g G H M L  / ? n N  v V ^v pick  y Y copy  q quit".into(),
    };

    // The bar sits 14 px in from each side of the pane, with its own padding and border.
    let room = (pane_width - 2. * 14. - 2. * 8. - 2.).max(0.);
    let help = crate::ellipsized(&help, gpui::px(room), crate::MONO, cx);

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

    Some(
        div()
            .absolute()
            .bottom(px(14.))
            .left(px(14.))
            .right(px(14.))
            .flex()
            .child(bar),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ScreenReader;
    use ghostty_vt::{Terminal, TerminalOptions};

    fn rows(bytes: &[u8]) -> Vec<ScreenRow> {
        let size = TerminalOptions {
            cols: 30,
            rows: 3,
            max_scrollback: 0,
        };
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
    fn the_turn_rail_puts_a_tick_at_each_prompts_row() {
        assert_eq!(rail_ticks(&[0, 50, 99], 100, 200.), vec![0., 100., 198.]);
        assert_eq!(
            rail_ticks(&[150], 100, 200.),
            Vec::<f32>::new(),
            "trimmed away"
        );
        assert!(rail_ticks(&[1], 0, 200.).is_empty());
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

    /// The rows of a screen as the word motions see them.
    fn classes_of(screen: &[ScreenRow], big: bool) -> impl FnMut(usize) -> Vec<u8> + '_ {
        move |row| {
            screen
                .get(row)
                .map(|row| classes(row, big))
                .unwrap_or_default()
        }
    }

    #[test]
    fn words_move_along_a_row() {
        let screen = rows(b"one two  three");
        let mut get = classes_of(&screen, false);
        assert_eq!(next_start((0, 0), 3, &mut get), (4, 0));
        assert_eq!(next_start((4, 0), 3, &mut get), (9, 0));
        assert_eq!(prev_start((9, 0), &mut get), (4, 0));
        assert_eq!(prev_start((5, 0), &mut get), (4, 0));
        assert_eq!(prev_start((4, 0), &mut get), (0, 0));
        assert_eq!(word_end((0, 0), 3, &mut get), (2, 0));
        assert_eq!(word_end((2, 0), 3, &mut get), (6, 0));
        assert_eq!(last_letter(&screen[0]), 13);
        assert_eq!(first_letter(&rows(b"   x")[0]), 3);
    }

    #[test]
    fn w_b_and_e_cross_rows() {
        // Rows: "alpha beta", "", "  gamma-delta ok".
        let screen = rows(b"alpha beta\r\n\r\n  gamma-delta ok");
        let mut small = classes_of(&screen, false);

        // w from the last word of a row lands on the empty row, then the next row's word.
        assert_eq!(next_start((6, 0), 3, &mut small), (0, 1));
        assert_eq!(next_start((0, 1), 3, &mut small), (2, 2));
        // From the last word on the last row there is nowhere to go.
        assert_eq!(next_start((14, 2), 3, &mut small), (14, 2));

        // b goes back over the row ends: to the empty row, then the last word above it.
        assert_eq!(prev_start((2, 2), &mut small), (0, 1));
        assert_eq!(prev_start((0, 1), &mut small), (6, 0));
        assert_eq!(prev_start((0, 0), &mut small), (0, 0));

        // e skips the empty row and finds the end of the next word (a dash is a letter).
        assert_eq!(word_end((9, 0), 3, &mut small), (12, 2));
        assert_eq!(word_end((14, 2), 3, &mut small), (15, 2));
        assert_eq!(word_end((15, 2), 3, &mut small), (15, 2));
    }

    #[test]
    fn big_words_run_between_spaces() {
        let screen = rows(b"a.b (c) d");
        let mut small = classes_of(&screen, false);
        let mut big = classes_of(&screen, true);
        // The bracket ends a small word; a big word is everything up to the space.
        assert_eq!(next_start((4, 0), 3, &mut small), (5, 0));
        assert_eq!(next_start((4, 0), 3, &mut big), (8, 0));
        assert_eq!(word_end((0, 0), 3, &mut big), (2, 0));
        assert_eq!(prev_start((8, 0), &mut big), (4, 0));
    }

    #[test]
    fn a_search_finds_matches_and_wraps() {
        let screen = rows(b"Foo bar\r\nbar foo\r\nbar");
        // No capital: case is ignored. A capital: it matters.
        assert_eq!(matches_of(&screen, "foo"), [(0, 0), (4, 1)]);
        assert_eq!(matches_of(&screen, "Foo"), [(0, 0)]);
        assert_eq!(matches_of(&screen, "zzz"), []);

        let bars = matches_of(&screen, "bar");
        assert_eq!(bars, [(4, 0), (0, 1), (0, 2)]);
        assert_eq!(match_from(&bars, (4, 0), true), Some((0, 1)));
        assert_eq!(
            match_from(&bars, (0, 2), true),
            Some((4, 0)),
            "wraps to the first"
        );
        assert_eq!(match_from(&bars, (0, 1), false), Some((4, 0)));
        assert_eq!(
            match_from(&bars, (4, 0), false),
            Some((0, 2)),
            "wraps to the last"
        );
        assert_eq!(match_from(&[], (0, 0), true), None);
    }

    #[test]
    fn a_pick_starts_changes_shape_and_lets_go() {
        let mut mode = CopyMode {
            col: 2,
            row: 5,
            anchor: None,
            shape: Shape::Letters,
            prompt: None,
            search: None,
        };
        pick(&mut mode, Shape::Letters);
        assert_eq!((mode.anchor, mode.shape), (Some((2, 5)), Shape::Letters));

        // V keeps where the pick began and turns it into whole lines.
        mode.row = 7;
        pick(&mut mode, Shape::Lines);
        assert_eq!((mode.anchor, mode.shape), (Some((2, 5)), Shape::Lines));

        // The same key again lets go.
        pick(&mut mode, Shape::Lines);
        assert_eq!(mode.anchor, None);
    }

    #[test]
    fn a_block_pick_takes_the_same_columns_on_each_row() {
        let screen = rows(b"abcdef\r\nghijkl\r\nmnopqr");
        assert_eq!(block_text(&screen, (1, 0), (3, 2)), "bcd\r\nhij\r\nnop");
        // The ends can come in either order.
        assert_eq!(block_text(&screen, (3, 2), (1, 0)), "bcd\r\nhij\r\nnop");
    }

    #[test]
    fn a_network_path_is_never_looked_up() {
        // This PC's own admin share exists, so a lookup would say yes.
        let folder = std::path::Path::new("C:/");
        assert_eq!(existing_path(folder, r"\\localhost\C$\Windows"), None);
        assert_eq!(existing_path(folder, "//localhost/C$/Windows"), None);
        assert!(existing_path(folder, "Windows").is_some());
    }

    #[test]
    fn a_path_is_found_under_the_click() {
        let at = |text: &str, find: &str| path_at(text, text.find(find).unwrap());
        assert_eq!(
            at("  --> src\\main.rs:12:5", "main"),
            Some("src\\main.rs".into())
        );
        let whole = at("see C:\\Users\\NoahR\\a.txt.", "Users");
        assert_eq!(whole, Some("C:\\Users\\NoahR\\a.txt".into()));
        assert_eq!(
            at("open (./docs/readme.md)", "docs"),
            Some("./docs/readme.md".into())
        );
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
