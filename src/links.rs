// 18. Links
//
// Ctrl+click opens a link: one a program marked with OSC 8, or http(s) text in the output.
// As in cmux, it opens in the app's own browser pane (see 20); the system browser takes it
// only when that pane can't start.

use std::ops::Range;

use ghostty_vt::terminal::{Point, PointCoordinate};
use gpui::{Pixels, Point as Spot};

use crate::{LiveChat, config};

/// Where the http(s) links are in a line of text, as byte ranges. A link ends at a space or a
/// quote or bracket, and loses the sentence punctuation after it ("see https://a.b/c.").
pub fn urls_in(text: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut from = 0;

    while let Some(at) = text[from..].find("http") {
        let start = from + at;
        let rest = &text[start..];
        let scheme = ["https://", "http://"]
            .iter()
            .find(|scheme| rest.starts_with(**scheme));
        let Some(scheme) = scheme else {
            from = start + 4;
            continue;
        };

        let stop = |c: char| c.is_whitespace() || "<>\"'`".contains(c) || c.is_control();
        let mut end = start + rest.find(stop).unwrap_or(rest.len());

        // Trailing punctuation belongs to the sentence. A closing bracket stays only
        // when the link has its opening one ("https://a.b/c_(d)").
        loop {
            let link = &text[start..end];
            let Some(last) = link.chars().last() else {
                break;
            };
            let opens = |open: char| link.matches(open).count() >= link.matches(last).count();
            let drop = match last {
                '.' | ',' | ';' | ':' | '!' | '?' => true,
                ')' => !opens('('),
                ']' => !opens('['),
                '}' => !opens('{'),
                _ => false,
            };
            if !drop {
                break;
            }
            end -= last.len_utf8();
        }

        if end > start + scheme.len() {
            found.push(start..end);
        }
        from = end.max(start + 4);
    }
    found
}

/// The link under a byte of the text, if there is one.
pub fn url_at(text: &str, byte: usize) -> Option<Range<usize>> {
    urls_in(text)
        .into_iter()
        .find(|range| range.contains(&byte))
}

/// Whether a link may open. Only http and https do: a program's escape codes must not start
/// files or other programs.
pub fn is_web(url: &str) -> bool {
    (url.starts_with("https://") || url.starts_with("http://")) && !url.contains('\n')
}

/// Whether this is the test rig (AICONSOLE_NO_TOASTS set), where nothing may open on the
/// screen outside the window.
pub fn on_rig() -> bool {
    std::env::var_os("AICONSOLE_NO_TOASTS").is_some()
}

/// On the test rig, write an opened link to open-link.log in the settings folder.
pub fn note_link(url: &str) {
    if !on_rig() {
        return;
    }
    eprintln!("open_link: {url}");
    let log = crate::settings_folder().join("open-link.log");
    let _ = std::fs::create_dir_all(crate::settings_folder());
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
    {
        let _ = std::io::Write::write_all(&mut file, format!("{url}\n").as_bytes());
    }
}

/// Open a web link in the system browser. On the test rig nothing opens.
pub fn open_link(url: &str) {
    if is_web(url) && !on_rig() {
        // explorer opens the default browser and shows no console window.
        let _ = std::process::Command::new("explorer").arg(url).spawn();
    }
}

impl LiveChat {
    /// The cell (column, row) under a mouse spot, or None when the spot is off the screen.
    fn cell_inside(&self, spot: Spot<Pixels>, cell_w: f32) -> Option<(usize, usize)> {
        let from = self.screen_at.get();
        let cfg = config::now();
        let x = (f32::from(spot.x - from.x) - cfg.pad_x) / cell_w;
        let y = (f32::from(spot.y - from.y) - cfg.pad_y) / config::row_height();
        if x < 0. || y < 0. {
            return None;
        }
        let (col, row) = (x as usize, y as usize);
        let cols = usize::from(self.terminal.cols().ok()?);
        (col < cols && row < self.screen.len()).then_some((col, row))
    }

    /// The text link under the mouse: its row and the bytes of that row's text.
    pub fn link_under(&self, spot: Spot<Pixels>, cell_w: f32) -> Option<(usize, Range<usize>)> {
        let (col, row) = self.cell_inside(spot, cell_w)?;
        let screen = self.screen.get(row)?;
        let byte = *screen.starts.get(col)?;
        url_at(&screen.text, byte).map(|range| (row, range))
    }

    /// The link a Ctrl+click at this spot opens: an OSC 8 link the program marked, or
    /// http(s) text.
    pub fn url_at(&self, spot: Spot<Pixels>, cell_w: f32) -> Option<String> {
        let (col, row) = self.cell_inside(spot, cell_w)?;

        let at = PointCoordinate {
            x: col as u16,
            y: row as u32,
        };
        if let Ok(cell) = self.terminal.grid_ref(Point::Viewport(at)) {
            let mut uri = [0u8; 2048];
            if let Ok(len @ 1..) = cell.hyperlink_uri(&mut uri) {
                return Some(String::from_utf8_lossy(&uri[..len]).into_owned());
            }
        }

        let (_, range) = self.link_under(spot, cell_w)?;
        Some(self.screen[row].text[range].to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Vec<&str> {
        urls_in(text)
            .into_iter()
            .map(|range| &text[range])
            .collect()
    }

    #[test]
    fn finds_links_in_a_line() {
        assert_eq!(
            found("see https://example.com/a?b=1 now"),
            ["https://example.com/a?b=1"]
        );
        assert_eq!(
            found("http://a.b and https://c.d/e"),
            ["http://a.b", "https://c.d/e"]
        );
        assert_eq!(
            found("no links here, just http and https:// alone"),
            Vec::<&str>::new()
        );
    }

    #[test]
    fn sentence_punctuation_is_not_part_of_the_link() {
        assert_eq!(
            found("go to https://example.com/x."),
            ["https://example.com/x"]
        );
        assert_eq!(found("(https://example.com/x)"), ["https://example.com/x"]);
        assert_eq!(
            found("<https://example.com/x>, ok"),
            ["https://example.com/x"]
        );
        let wiki = "https://en.wikipedia.org/wiki/A_(b)";
        assert_eq!(found(wiki), [wiki]);
    }

    #[test]
    fn a_byte_finds_its_own_link() {
        let text = "ab https://x.y/z cd";
        assert_eq!(url_at(text, 0), None);
        assert_eq!(
            url_at(text, 3).map(|range| &text[range]),
            Some("https://x.y/z")
        );
        assert_eq!(url_at(text, 17), None);
    }

    #[test]
    fn only_web_links_open() {
        assert!(is_web("https://example.com/a") && is_web("http://localhost:3000"));
        assert!(!is_web("file:///C:/Windows/System32/calc.exe"));
        assert!(!is_web("javascript:alert(1)"));
        assert!(!is_web("https://a.b/\ncalc"));
    }
}

// Property tests (proptest).
#[cfg(test)]
mod props {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn urls_are_real_slices_that_never_overlap(text in "\\PC{0,200}") {
            let mut end = 0;
            for range in urls_in(&text) {
                prop_assert!(range.start >= end && range.start < range.end && range.end <= text.len());
                prop_assert!(text.is_char_boundary(range.start) && text.is_char_boundary(range.end));
                end = range.end;
            }
        }

        #[test]
        fn a_pasted_url_is_found_whole(path in "[a-z0-9/]{1,20}", pre in "[a-z ]{0,10}") {
            let url = format!("https://example.com/{path}");
            let text = format!("{pre} {url}.");
            let found: Vec<_> = urls_in(&text).into_iter().map(|r| text[r].to_string()).collect();
            prop_assert_eq!(found, vec![url]);
        }

        #[test]
        fn url_at_and_is_web_never_panic(text in "\\PC{0,200}", byte in 0usize..400) {
            let _ = url_at(&text, byte);
            let _ = is_web(&text);
        }
    }
}
