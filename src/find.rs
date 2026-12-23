// 16. Find
//
// Ctrl+Shift+F opens a find bar in the focused pane. Ghostty's own search looks through the
// screen and the scrollback; every match on screen is highlighted, the current one stronger.

use ghostty_vt::search::Search;
use ghostty_vt::terminal::PointSpace;
use ghostty_vt::{Terminal, selection::Selection};
use gpui::{Context, Div, Keystroke, ParentElement, StatefulInteractiveElement};
use gpui::{Styled, div, px, rgb};

use crate::{AiConsole, CLOSE_HOVER, HEADER, LiveChat, icon};

/// The color of a match, and of the current one.
pub const MATCH: u32 = 0x5a4a14;
pub const CURRENT: u32 = 0xbb8009;

/// Part of one screen row that holds a match: columns `from` up to `to`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Hit {
    pub row: usize,
    pub from: usize,
    pub to: usize,
    pub current: bool,
}

/// One pane's find bar and its search.
pub struct Find {
    pub query: String,
    search: Search,
    /// Matches in the whole terminal, scrollback included.
    pub total: usize,
    /// The current match, counted from the oldest (1 is the oldest); 0 is none.
    pub current: usize,
    /// The matches on screen.
    pub hits: Vec<Hit>,
}

impl Find {
    pub fn new(terminal: &Terminal) -> Option<Self> {
        let search = Search::new(terminal).ok()?;
        Some(Self {
            query: String::new(),
            search,
            total: 0,
            current: 0,
            hits: Vec::new(),
        })
    }

    /// Search again for what is typed, and select the newest match.
    pub fn set_query(&mut self, terminal: &Terminal, query: String) {
        self.query = query;
        let needle = Some(self.query.as_str()).filter(|query| !query.is_empty());
        let _ = self.search.set_needle(terminal, needle);
        self.update(terminal);

        if self.total > 0 && self.current == 0 {
            self.step(terminal, true);
        }
    }

    /// Go to the next match (older, the way Ghostty counts) or the previous one (newer).
    /// Either wraps around, and the screen scrolls to show it.
    pub fn step(&mut self, terminal: &Terminal, older: bool) {
        let _ = if older {
            self.search.select_next(terminal)
        } else {
            self.search.select_prev(terminal)
        };
        self.update(terminal);
    }

    /// Catch up with the terminal: new output, a scroll, a new size.
    pub fn update(&mut self, terminal: &Terminal) {
        let _ = self.search.feed(terminal);
        let _ = self.search.run(terminal);

        self.total = self.search.total_matches().unwrap_or(0);
        let index = self.search.selected_index().ok().flatten();
        self.current = index.map_or(0, |index| self.total.saturating_sub(index));

        let selected = self.search.selected_match(terminal).ok().flatten();
        let cols = usize::from(terminal.cols().unwrap_or(0));
        let seen = self.search.viewport_matches(terminal).unwrap_or_default();

        self.hits.clear();
        for found in &seen {
            let current = selected
                .as_ref()
                .is_some_and(|selected| selected.equals(terminal, found).unwrap_or(false));
            for (row, from, to) in rows_of(terminal, found, cols) {
                self.hits.push(Hit {
                    row,
                    from,
                    to,
                    current,
                });
            }
        }
    }

    /// "3/12", or why there is nothing.
    pub fn count(&self) -> String {
        match (self.query.is_empty(), self.total) {
            (true, _) => String::new(),
            (false, 0) => "No matches".into(),
            (false, total) => format!("{}/{total}", self.current),
        }
    }
}

/// The screen rows a match covers, as (row, first column, column after the last).
/// A match that starts above the screen is left out (its end is drawn on a later look).
fn rows_of(terminal: &Terminal, found: &Selection<'_>, cols: usize) -> Vec<(usize, usize, usize)> {
    let point = |at| {
        terminal
            .point_from_grid_ref(&at, PointSpace::Viewport)
            .ok()
            .flatten()
    };
    let (Some(start), Some(end)) = (point(found.start()), point(found.end())) else {
        return Vec::new();
    };
    let start = (start.y as usize, usize::from(start.x));
    let end = (end.y as usize, usize::from(end.x));

    (start.0..=end.0)
        .map(|row| {
            let from = if row == start.0 { start.1 } else { 0 };
            let to = if row == end.0 { end.1 + 1 } else { cols };
            (row, from, to)
        })
        .collect()
}

impl LiveChat {
    /// Open the find bar, or close it when it is open.
    pub fn toggle_find(&mut self) {
        self.find = match self.find {
            Some(_) => None,
            None => Find::new(&self.terminal),
        };
    }

    /// Redraw what the search shows after the screen changed.
    pub fn refresh_find(&mut self) {
        if let Some(find) = &mut self.find {
            find.update(&self.terminal);
        }
    }

    /// A key while the bar is open. Says whether the bar took it.
    pub fn find_key(&mut self, keystroke: &Keystroke) -> bool {
        let Some(find) = &mut self.find else {
            return false;
        };
        let plain = !keystroke.modifiers.control && !keystroke.modifiers.alt;
        let mut query = find.query.clone();

        match keystroke.key.as_str() {
            "escape" => {
                self.find = None;
                return true;
            }
            "enter" => find.step(&self.terminal, !keystroke.modifiers.shift),
            "backspace" => {
                query.pop();
                find.set_query(&self.terminal, query);
            }
            "space" if plain => {
                query.push(' ');
                find.set_query(&self.terminal, query);
            }
            _ if plain => {
                let typed = keystroke.key_char.as_deref().unwrap_or_default();
                if typed.is_empty() {
                    return false;
                }
                query.push_str(typed);
                find.set_query(&self.terminal, query);
            }
            _ => return false,
        }

        self.screen = self.reader.read(&self.terminal);
        true
    }
}

impl AiConsole {
    /// The bar in the corner of a pane: what is typed, the count, previous, next and close.
    pub fn find_bar(&self, chat: &LiveChat, cx: &mut Context<Self>) -> Option<Div> {
        let find = chat.find.as_ref()?;
        let id = chat.id;

        // Each sign acts on this pane, so a click first finds the pane.
        let act = |sign, name: &'static str, hover, run: fn(&mut LiveChat)| {
            icon((name, id as usize), sign, hover).on_click(cx.listener(
                move |console: &mut Self, _, window, cx| {
                    if let Some(chat) = console.chats.iter_mut().find(|chat| chat.id == id) {
                        run(chat);
                    }
                    window.focus(&console.focus);
                    cx.stop_propagation();
                    cx.notify();
                },
            ))
        };
        let up = act("▲", "find-older", 0xe6edf3, |chat| chat.find_step(true));
        let down = act("▼", "find-newer", 0xe6edf3, |chat| chat.find_step(false));
        let close = act("×", "find-close", CLOSE_HOVER, |chat| chat.find = None);

        // In a narrow pane the typed words shrink (and end in "…"); the rest keeps its size, so
        // the bar stays inside the pane.
        let typed = if find.query.is_empty() {
            div()
                .w(px(150.))
                .min_w_0()
                .truncate()
                .text_color(rgb(0x6e7681))
                .child("Find")
        } else {
            let typed = format!("{}▏", find.query);
            let words = crate::sidebar::tail_fit(&typed, px(146.), crate::MONO, cx);
            div().w(px(150.)).min_w_0().truncate().child(words)
        };
        let count = div()
            .flex_none()
            .text_color(rgb(0x8b949e))
            .child(find.count());

        let bar = div()
            .min_w_0()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(rgb(0x388bfd))
            .bg(rgb(0x161b22))
            .text_color(rgb(0xe6edf3))
            .child(typed)
            .child(count)
            .child(div().flex_none().child(up))
            .child(div().flex_none().child(down))
            .child(div().flex_none().child(close));

        // A strip as wide as the pane, with the bar at its right end and never wider than it.
        Some(
            div()
                .absolute()
                .top(px(HEADER + 14.))
                .left(px(14.))
                .right(px(14.))
                .flex()
                .justify_end()
                .child(bar),
        )
    }
}

impl LiveChat {
    /// Whether no find match and no hovered link touches row `y`.
    pub fn row_is_plain(&self, y: usize) -> bool {
        let found = self
            .find
            .as_ref()
            .is_some_and(|find| find.hits.iter().any(|hit| hit.row == y));
        let linked = self.link.as_ref().is_some_and(|(row, _)| *row == y);
        !found && !linked
    }

    /// A row's pieces with the find matches and the Ctrl-hovered link drawn on them.
    pub fn marked(&self, y: usize, row: &crate::ScreenRow) -> Vec<crate::Piece> {
        let mut pieces = row.pieces.clone();

        if let Some(find) = &self.find {
            for hit in find.hits.iter().filter(|hit| hit.row == y) {
                let last = row.starts.len().saturating_sub(1);
                let (from, to) = (hit.from.min(last), hit.to.min(last));
                let color = if hit.current { CURRENT } else { MATCH };
                let paint = |look: crate::Look| crate::Look {
                    bg: Some(color),
                    ..look
                };
                pieces = crate::restyle(&pieces, row.starts[from]..row.starts[to], paint);
            }
        }

        if let Some((link_row, bytes)) = &self.link
            && *link_row == y
        {
            let line = |look: crate::Look| crate::Look {
                underline: true,
                ..look
            };
            pieces = crate::restyle(&pieces, bytes.clone(), line);
        }
        pieces
    }

    /// The ▲ and ▼ buttons, and Enter and Shift+Enter.
    pub fn find_step(&mut self, older: bool) {
        if let Some(find) = &mut self.find {
            find.step(&self.terminal, older);
        }
        self.screen = self.reader.read(&self.terminal);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ghostty_vt::TerminalOptions;

    /// A 3 row terminal where "two" is printed on four lines and the first ones scrolled away.
    fn scrolled() -> Terminal {
        let size = TerminalOptions {
            cols: 20,
            rows: 3,
            max_scrollback: 100_000,
        };
        let mut terminal = Terminal::new(size).unwrap();
        terminal.vt_write(b"one two\r\nthree two\r\nfour\r\nfive two\r\nsix two\r\n");
        terminal
    }

    #[test]
    fn finds_matches_in_scrollback_and_on_screen() {
        let terminal = scrolled();
        assert!(
            terminal.scrollback_rows().unwrap() > 0,
            "something must have scrolled off"
        );

        let mut find = Find::new(&terminal).unwrap();
        find.set_query(&terminal, "two".into());

        // Four lines say "two", but only the last ones are still on the screen.
        assert_eq!(find.total, 4);
        assert_eq!(find.count(), format!("{}/4", find.current));
        assert!(find.current >= 1);
        let on_screen = find
            .hits
            .iter()
            .filter(|hit| hit.to - hit.from == 3)
            .count();
        assert!((1..4).contains(&on_screen), "{:?}", find.hits);

        find.set_query(&terminal, "nothing here".into());
        assert_eq!(find.total, 0);
        assert_eq!(find.count(), "No matches");
    }

    #[test]
    fn next_and_previous_walk_every_match_and_wrap() {
        let terminal = scrolled();
        let mut find = Find::new(&terminal).unwrap();
        find.set_query(&terminal, "two".into());

        let mut seen = Vec::new();
        for _ in 0..4 {
            seen.push(find.current);
            find.step(&terminal, true);
        }
        seen.sort_unstable();
        assert_eq!(seen, [1, 2, 3, 4], "Enter must visit every match once");

        // A fifth Enter wraps to where it began; Shift+Enter goes back the other way.
        let start = find.current;
        find.step(&terminal, false);
        find.step(&terminal, true);
        assert_eq!(find.current, start);
    }
}

// Property tests (proptest).
#[cfg(test)]
mod props {
    use super::*;
    use ghostty_vt::TerminalOptions;
    use proptest::prelude::*;

    fn lines(count: usize) -> Terminal {
        let size = TerminalOptions {
            cols: 20,
            rows: 3,
            max_scrollback: 100_000,
        };
        let mut terminal = Terminal::new(size).unwrap();
        for i in 0..count {
            terminal.vt_write(format!("row {i} two\r\n").as_bytes());
        }
        terminal
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(40))]

        #[test]
        fn stepping_a_full_lap_returns_to_the_start(count in 1usize..30, older: bool) {
            let terminal = lines(count);
            let mut find = Find::new(&terminal).unwrap();
            find.set_query(&terminal, "two".into());
            prop_assert_eq!(find.total, count);
            prop_assert!(find.current >= 1 && find.current <= count);

            let start = find.current;
            for _ in 0..count {
                find.step(&terminal, older);
                prop_assert!(find.current >= 1 && find.current <= count);
            }
            prop_assert_eq!(find.current, start);
        }

        #[test]
        fn next_then_previous_is_where_it_began(count in 1usize..30, laps in 0usize..5) {
            let terminal = lines(count);
            let mut find = Find::new(&terminal).unwrap();
            find.set_query(&terminal, "two".into());
            let start = find.current;
            for _ in 0..laps {
                find.step(&terminal, true);
            }
            for _ in 0..laps {
                find.step(&terminal, false);
            }
            prop_assert_eq!(find.current, start);
        }

        #[test]
        fn any_query_never_panics(count in 0usize..10, query in "\\PC{0,12}") {
            let terminal = lines(count);
            let mut find = Find::new(&terminal).unwrap();
            find.set_query(&terminal, query);
            find.step(&terminal, true);
            let _ = find.count();
        }
    }
}
