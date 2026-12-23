// 17. Command palette
//
// Ctrl+Shift+P (or the Palette button) lists every shortcut action with its keys, and every
// workspace and pane to switch to. Typing filters the list by fuzzy match; Enter runs the
// picked row and Escape closes the palette.

use gpui::{Context, Div, Keystroke, ParentElement, Stateful, Styled, Window, div, px};
use gpui::{InteractiveElement, StatefulInteractiveElement};

use crate::menu::Act;
use crate::{ACTIONS, AiConsole, Shortcut, UI, button, ellipsized, rgb};

/// How much of a row's width its title may take; the keys use the rest of the 560.
const TITLE_WIDTH: f32 = 560. - 16. - 24. - 16. - 150.;

/// How many rows show at once.
const SHOWN: usize = 12;

/// What a row does when it is picked.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Pick {
    Action(Shortcut),
    /// A group line, the SSH box and the like (see menu.rs).
    Act(crate::menu::Act),
    Workspace(u64),
    Pane(u64),
}

#[derive(Clone, PartialEq, Debug)]
pub struct Entry {
    pub title: String,
    /// The keys, for an action.
    pub hint: String,
    pub pick: Pick,
}

/// The palette while it is open: what is typed, and which row is picked.
#[derive(Default)]
pub struct PaletteState {
    pub query: String,
    pub selected: usize,
}

/// How well `query` matches `text`: None when its letters are not in it in order. Letters
/// that sit together, and letters that start a word, score more; skipped letters cost a little.
pub fn fuzzy(query: &str, text: &str) -> Option<i32> {
    let text: Vec<char> = text.to_lowercase().chars().collect();
    let mut at = 0;
    let mut score = 0;
    let mut last: Option<usize> = None;

    for wanted in query.to_lowercase().chars().filter(|c| !c.is_whitespace()) {
        let found = (at..text.len()).find(|&i| text[i] == wanted)?;

        score += match last {
            Some(last) if found == last + 1 => 10,
            _ => 0,
        };
        if found == 0 || !text[found - 1].is_alphanumeric() {
            score += 8;
        }
        score -= (found - at) as i32;

        last = Some(found);
        at = found + 1;
    }
    Some(score)
}

/// The entries that match, best first. Equal scores keep the order they were listed in.
pub fn filter(entries: Vec<Entry>, query: &str) -> Vec<Entry> {
    let mut scored: Vec<(i32, Entry)> = entries
        .into_iter()
        .filter_map(|entry| Some((fuzzy(query, &entry.title)?, entry)))
        .collect();
    scored.sort_by_key(|(score, _)| -score);
    scored.into_iter().map(|(_, entry)| entry).collect()
}

/// "ctrl-shift-n" as "Ctrl+Shift+N", and gpui's "ctrl-}" as the keys pressed, Ctrl+Shift+].
fn show_keys(keys: &str) -> String {
    let mut shown = Vec::new();
    let mut rest = keys;

    // A key can be "-" itself ("ctrl--"), so split by the known modifier words first.
    for modifier in ["ctrl-", "alt-", "shift-"] {
        if let Some(after) = rest.strip_prefix(modifier) {
            shown.push(modifier.trim_end_matches('-').to_string());
            rest = after;
        }
    }

    // gpui names a shifted key by the letter it types (see `shortcut`).
    let unshifted = match rest {
        "}" => Some("]"),
        "{" => Some("["),
        "+" => Some("="),
        "<" => Some(","),
        _ => None,
    };
    if let Some(key) = unshifted {
        shown.push("shift".into());
        rest = key;
    }
    shown.push(rest.to_string());
    shown
        .iter()
        .map(|word| {
            let mut letters = word.chars();
            letters.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(letters).collect()
            })
        })
        .collect::<Vec<_>>()
        .join("+")
}

/// Keys as people read them: several keys joined by commas, and a chord's keystrokes by spaces.
pub fn show_chords(keys: &str) -> String {
    let chords: Vec<String> = keys
        .split(", ")
        .filter(|chord| !chord.is_empty())
        .map(|chord| {
            chord
                .split(' ')
                .map(show_keys)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    chords.join(", ")
}

impl AiConsole {
    /// Every action, then every workspace, then every pane.
    pub fn palette_entries(&self) -> Vec<Entry> {
        let mut entries: Vec<Entry> = ACTIONS
            .iter()
            .map(|&(action, title, keys)| Entry {
                title: title.to_string(),
                hint: show_chords(&crate::settings::hint(action, keys)),
                pick: Pick::Action(action),
            })
            .collect();

        // The custom commands of the settings file (see 21).
        for (index, command) in crate::settings::commands().into_iter().enumerate() {
            let action = Shortcut::Custom(index);
            entries.push(Entry {
                title: command.name,
                hint: show_chords(&crate::settings::hint(action, "")),
                pick: Pick::Action(action),
            });
        }

        // The commands of the project the workspace is in (see 31.7).
        for (index, command) in self.project_commands().into_iter().enumerate() {
            entries.push(Entry {
                title: format!("Project: {}", command.name),
                hint: String::new(),
                pick: Pick::Act(Act::Project(index)),
            });
        }

        // Workspace groups, the SSH box and the theme (see groups.rs and menu.rs).
        let mut acts = vec![("New SSH workspace".to_string(), Act::AskSsh)];
        acts.push(("Switch light and dark theme".to_string(), Act::SwitchTheme));
        acts.push(("Check for updates".to_string(), Act::CheckUpdates));
        acts.extend(self.group_entries());
        acts.extend(self.layout_entries());
        acts.extend(self.sidebar_entries());
        acts.extend(self.join_entries());
        for (title, act) in acts {
            entries.push(Entry {
                title,
                hint: String::new(),
                pick: Pick::Act(act),
            });
        }

        for (index, workspace) in self.workspaces.iter().enumerate() {
            let hint = if index < 9 {
                format!("Ctrl+Alt+{}", index + 1)
            } else {
                String::new()
            };
            entries.push(Entry {
                title: format!("Workspace: {}", workspace.title()),
                hint,
                pick: Pick::Workspace(workspace.id),
            });

            // Every tab, hidden ones too: picking one shows it.
            for pane in workspace.chats() {
                entries.push(Entry {
                    title: format!("Pane: {} / {}", workspace.title(), self.tab_label(pane)),
                    hint: String::new(),
                    pick: Pick::Pane(pane),
                });
            }
        }
        entries
    }

    pub fn toggle_palette(&mut self) {
        self.term.palette = match self.term.palette {
            Some(_) => None,
            None => Some(PaletteState::default()),
        };
    }

    /// A key while the palette is open: it takes all of them.
    pub fn palette_key(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) {
        let Some(state) = &mut self.term.palette else {
            return;
        };
        let plain = !keystroke.modifiers.control && !keystroke.modifiers.alt;

        match keystroke.key.as_str() {
            "escape" => self.term.palette = None,
            "enter" => self.run_palette_row(None, cx),
            "up" => state.selected = state.selected.saturating_sub(1),
            "down" => state.selected += 1,
            // Ctrl+P and Ctrl+N go up and down, as in cmux's palette.
            "p" if keystroke.modifiers.control && !keystroke.modifiers.alt => {
                state.selected = state.selected.saturating_sub(1);
            }
            "n" if keystroke.modifiers.control && !keystroke.modifiers.alt => state.selected += 1,
            "backspace" => {
                state.query.pop();
                state.selected = 0;
            }
            "space" if plain => {
                state.query.push(' ');
                state.selected = 0;
            }
            _ if keystroke.unparse() == "ctrl-shift-p" => self.term.palette = None,
            _ if plain => {
                state
                    .query
                    .push_str(keystroke.key_char.as_deref().unwrap_or_default());
                state.selected = 0;
            }
            _ => {}
        }
    }

    /// The rows that match what is typed.
    fn palette_rows(&self) -> Vec<Entry> {
        let query = self.term.palette.as_ref().map(|state| state.query.as_str());
        filter(self.palette_entries(), query.unwrap_or_default())
    }

    /// Run a row: the one at `index`, or the picked one when None. The palette closes first,
    /// so an action sees the window as it was.
    pub fn run_palette_row(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        let rows = self.palette_rows();
        let selected = self.term.palette.as_ref().map_or(0, |state| state.selected);
        let row = rows.get(index.unwrap_or(selected).min(rows.len().saturating_sub(1)));
        let pick = row.map(|row| row.pick);
        self.term.palette = None;

        match pick {
            Some(Pick::Action(action)) => self.run_shortcut(action, cx),
            Some(Pick::Act(act)) => self.run_act(act, cx),
            Some(Pick::Workspace(id)) => {
                if let Some(index) = self.workspace_index(id) {
                    self.switch_to(index);
                }
            }
            Some(Pick::Pane(id)) => self.focus_chat(id),
            None => {}
        }
    }

    /// The sidebar's Palette button, so the palette (and with it every key) has a mouse way.
    pub fn palette_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let label = if self.sidebar_open {
            "Command palette"
        } else {
            "⌘"
        };
        button("palette-button", label).on_click(cx.listener(
            |console, _, window: &mut Window, cx| {
                console.toggle_palette();
                window.focus(&console.focus);
                cx.notify();
            },
        ))
    }

    /// The palette over the window: a box near the top with what is typed and the rows.
    pub fn palette_view(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let state = self.term.palette.as_ref()?;
        let rows = self.palette_rows();
        let selected = state.selected.min(rows.len().saturating_sub(1));
        let first = selected.saturating_sub(SHOWN - 1);

        let list: Vec<_> = rows
            .iter()
            .enumerate()
            .skip(first)
            .take(SHOWN)
            .map(|(index, entry)| {
                let background = if index == selected {
                    0x30363d
                } else {
                    0x161b22
                };
                div()
                    .id(("palette-row", index))
                    .flex()
                    .gap_4()
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .bg(rgb(background))
                    .cursor_pointer()
                    .child(
                        div()
                            .flex_1()
                            .child(ellipsized(&entry.title, px(TITLE_WIDTH), UI, cx)),
                    )
                    .child(div().text_color(rgb(0x8b949e)).child(entry.hint.clone()))
                    // The row lies over a pane, which must not take the click too.
                    .on_click(cx.listener(move |console, _, window, cx| {
                        console.run_palette_row(Some(index), cx);
                        window.focus(&console.focus);
                        cx.stop_propagation();
                        cx.notify();
                    }))
            })
            .collect();

        let typed = if state.query.is_empty() {
            div()
                .text_color(rgb(0x6e7681))
                .child("Type an action, workspace or pane")
        } else {
            let typed = format!("{}▏", state.query);
            let face = (".SystemUIFont", 16.);
            let words = crate::sidebar::tail_fit(&typed, px(520.), face, cx);
            div().child(words)
        };
        let empty = rows
            .is_empty()
            .then(|| div().px_3().text_color(rgb(0x8b949e)).child("No match"));

        let panel = div()
            .id("palette-panel")
            .w(px(560.))
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(rgb(0x388bfd))
            .bg(rgb(0x161b22))
            .text_color(rgb(0xe6edf3))
            .child(
                div()
                    .px_3()
                    .py_1()
                    .border_b_1()
                    .border_color(rgb(0x30363d))
                    .child(typed),
            )
            .children(list)
            .children(empty)
            // A click inside the box must not reach the backdrop, which closes the palette.
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation());

        // The backdrop covers the window; a click on it closes the palette.
        Some(
            div()
                .id("palette-backdrop")
                .absolute()
                .size_full()
                .flex()
                .justify_center()
                .items_start()
                .pt(px(60.))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|console, _, window, cx| {
                        console.term.palette = None;
                        window.focus(&console.focus);
                        cx.notify();
                    }),
                )
                .child(panel),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(title: &str) -> Entry {
        Entry {
            title: title.into(),
            hint: String::new(),
            pick: Pick::Action(Shortcut::Find),
        }
    }

    #[test]
    fn letters_must_come_in_order() {
        assert!(fuzzy("spr", "Split right").is_some());
        assert!(fuzzy("rps", "Split right").is_none());
        assert!(fuzzy("zq", "Split right").is_none());
        assert_eq!(fuzzy("", "anything"), Some(0));
    }

    #[test]
    fn better_matches_come_first() {
        let list = vec![
            entry("Toggle sidebar"),
            entry("Split right"),
            entry("Resize pane right"),
            entry("Split down"),
        ];

        // Letters together at the start of a word beat letters scattered through other words.
        let found = filter(list.clone(), "split");
        let titles: Vec<_> = found.iter().map(|entry| entry.title.as_str()).collect();
        assert_eq!(titles, ["Split right", "Split down"]);

        // "sr" is in "Split right" at two word starts, but only scattered in the others.
        let found = filter(list, "sr");
        assert_eq!(found[0].title, "Split right");
        assert!(found.len() >= 2);

        // No query keeps every row in its listed order.
        let same = filter(vec![entry("b"), entry("a")], "");
        assert_eq!(same[0].title, "b");
    }

    #[test]
    fn keys_are_shown_for_people() {
        assert_eq!(show_keys("ctrl-shift-n"), "Ctrl+Shift+N");
        assert_eq!(show_keys("ctrl--"), "Ctrl+-");
        assert_eq!(show_keys("alt-shift-left"), "Alt+Shift+Left");

        // gpui's names for shifted keys show as the keys pressed.
        assert_eq!(show_keys("ctrl-}"), "Ctrl+Shift+]");
        assert_eq!(show_keys("ctrl-alt-+"), "Ctrl+Alt+Shift+=");
        assert_eq!(show_keys("ctrl-<"), "Ctrl+Shift+,");
        assert_eq!(show_keys("ctrl-="), "Ctrl+=");
    }

    #[test]
    fn every_listed_key_runs_its_action() {
        for &(action, title, keys) in ACTIONS {
            // An action with no key is run from the palette or a key the settings give it.
            if keys.is_empty() {
                continue;
            }
            let keystroke = Keystroke::parse(keys).unwrap();

            // A browser pane's own keys stay a terminal's everywhere else.
            let runs = match action {
                Shortcut::Browser(key) => crate::browser::page_key_for(&keystroke) == Some(key),
                _ => crate::shortcut(&keystroke) == Some(action),
            };
            assert!(runs, "{title}: {keys}");
        }
    }
}

// Property tests (proptest).
#[cfg(test)]
mod props {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn fuzzy_never_panics(query in "\\PC{0,30}", text in "\\PC{0,60}") {
            let _ = fuzzy(&query, &text);
        }

        #[test]
        fn an_empty_query_matches_everything_equally(text in "\\PC{0,60}") {
            prop_assert_eq!(fuzzy("", &text), Some(0));
        }

        #[test]
        fn a_subsequence_always_matches_and_scores_within_bounds(
            text in "[a-z ]{1,40}",
            keep in prop::collection::vec(any::<bool>(), 40),
        ) {
            let query: String = text.chars().zip(keep).filter(|(_, k)| *k).map(|(c, _)| c).collect();
            let score = fuzzy(&query, &text);
            prop_assert!(score.is_some(), "{query:?} in {text:?}");
            let n = query.chars().filter(|c| !c.is_whitespace()).count() as i32;
            // At best every letter is adjacent (10) and starts a word (8).
            prop_assert!(score.unwrap() <= 18 * n);
            prop_assert!(score.unwrap() >= -(text.len() as i32));
        }

        #[test]
        fn an_exact_match_beats_a_scattered_one(word in "[a-z]{3,8}") {
            let spread: String = word.chars().flat_map(|c| [c, 'x', 'x']).collect();
            prop_assert!(fuzzy(&word, &word) >= fuzzy(&word, &spread));
        }

        #[test]
        fn filter_is_a_sorted_stable_subset(
            titles in prop::collection::vec("[a-z ]{0,12}", 0..20),
            query in "[a-z]{0,3}",
        ) {
            let entries: Vec<Entry> = titles.iter().map(|title| Entry {
                title: title.clone(), hint: String::new(), pick: Pick::Pane(0),
            }).collect();
            let out = filter(entries, &query);
            let scores: Vec<i32> = out.iter().map(|e| fuzzy(&query, &e.title).unwrap()).collect();
            prop_assert!(scores.windows(2).all(|w| w[0] >= w[1]), "best first: {scores:?}");
            prop_assert!(out.len() <= titles.len());
        }
    }
}

#[cfg(test)]
mod props_keys {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn show_keys_never_panics(keys in "\\PC{0,40}") {
            let _ = show_keys(&keys);
        }
    }
}
