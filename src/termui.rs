// 15b. What the terminal keys do: font zoom, clear and reloading the config.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use gpui::{Context, Keystroke};

use crate::settings::{self, Found};
use crate::{AiConsole, config};

/// How often the config files are checked for a change.
const CONFIG_EVERY: Duration = Duration::from_secs(2);

/// Whether the first keys of a chord are waiting for the rest. A browser page reads keys on
/// its own thread, so it looks here to know the next key is the chord's, not the page's.
static CHORD_WAITING: AtomicBool = AtomicBool::new(false);

/// Whether the app wants a key that a browser page has the keys for: the first key of a chord
/// (`found` is what the settings say the key is), or any key while a chord waits for its rest.
pub fn wants_page_key(chord_waiting: bool, found: &Found) -> bool {
    chord_waiting || *found == Found::Chord
}

/// `wants_page_key` for a key just pressed, with the live settings and chord.
pub fn page_key_is_the_apps(keystroke: &Keystroke) -> bool {
    let found = settings::lookup(&[keystroke.unparse()]);
    wants_page_key(CHORD_WAITING.load(Ordering::Relaxed), &found)
}

#[derive(Default)]
pub struct TermUi {
    /// Each workspace's font zoom in points, by workspace id (cmux zooms per workspace).
    pub zooms: HashMap<u64, f32>,
    /// The palette while it is open (see 17).
    pub palette: Option<crate::palette::PaletteState>,
    /// The config files' times at the last load.
    stamp: Vec<Option<SystemTime>>,
    /// The keys pressed so far of a chord from the settings file (see 21).
    chord: Vec<String>,
}

impl AiConsole {
    /// Ctrl+= and Ctrl+- (a step) and Ctrl+0 (None) on the workspace on screen.
    pub fn zoom(&mut self, step: Option<f32>) {
        let id = self.workspaces[self.active].id;
        let zoom = self.term.zooms.get(&id).copied().unwrap_or(0.);
        let base = config::base_size();
        self.term
            .zooms
            .insert(id, config::zoom_step(base, zoom, step));
    }

    /// Tell the measuring code which zoom is on screen. Every draw does it, so the panes of
    /// the workspace fit their rows and columns to the new size.
    pub fn sync_zoom(&self) {
        let id = self.workspaces[self.active].id;
        config::set_zoom(self.term.zooms.get(&id).copied().unwrap_or(0.));
    }

    /// Ctrl+Shift+K.
    pub fn clear_focused(&mut self) {
        let focused = self.focused;
        if let Some(chat) = self.chats.iter_mut().find(|chat| Some(chat.id) == focused) {
            chat.clear();
        }
    }

    /// Ctrl+Shift+F.
    pub fn toggle_find(&mut self) {
        let focused = self.focused;
        if let Some(chat) = self.chats.iter_mut().find(|chat| Some(chat.id) == focused) {
            chat.toggle_find();
        }
    }

    /// An app key, or the next key of a chord: true when it was one and has been dealt with.
    /// A chord's first keys wait for the rest; a key that breaks the chord is then looked at
    /// again as a new first key, and Escape just ends the chord.
    pub fn app_key(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) -> bool {
        let mut keys = std::mem::take(&mut self.term.chord);
        CHORD_WAITING.store(false, Ordering::Relaxed);
        keys.push(keystroke.unparse());

        match settings::lookup(&keys) {
            Found::Action(action) => {
                self.run_shortcut(action, cx);
                return true;
            }
            Found::Chord => {
                self.term.chord = keys;
                CHORD_WAITING.store(true, Ordering::Relaxed);
                return true;
            }
            Found::Nothing if keys.len() == 1 => {}
            Found::Nothing => {
                if keystroke.key == "escape" {
                    return true;
                }
                return self.app_key(keystroke, cx);
            }
        }

        // One key that is no chord: the default keys.
        match crate::shortcut(keystroke) {
            Some(action) => {
                self.run_shortcut(action, cx);
                true
            }
            None => false,
        }
    }

    /// Ctrl+Shift+, or a changed file: read the config again and give it to every pane.
    pub fn reload_config(&mut self) {
        let problems = settings::reload();
        crate::sidebar::reload();
        crate::comforts::reload();
        if let Some(first) = problems.first() {
            self.problem = Some(first.clone().into());
        }
        let cfg = config::load();
        config::set(cfg);
        let cfg = config::now();
        for chat in &mut self.chats {
            config::apply(&mut chat.terminal, &cfg);
            chat.screen = chat.reader.read(&chat.terminal);
        }
        self.term.stamp = config::stamp();
    }

    /// One background task: every couple of seconds, see whether a config file changed.
    pub fn watch_config(&mut self, cx: &mut Context<Self>) {
        self.term.stamp = config::stamp();

        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CONFIG_EVERY).await;

                let stamp = config::stamp();
                // With the color mode on system, Windows changing its theme is a change too.
                let system = (crate::comforts::current().mode == "system")
                    .then(crate::comforts::system_is_light)
                    .flatten();
                let alive = this.update(cx, |console, cx| {
                    let flipped = system.is_some() && system != console.set.system_light;
                    console.set.system_light = system;
                    if flipped || stamp != console.term.stamp {
                        console.reload_config();
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
        })
        .detach();
    }
}

impl crate::LiveChat {
    /// Clear the screen and the scrollback, then ask the program to draw itself again
    /// (Ctrl+L), so a shell's prompt comes back at the top.
    pub fn clear(&mut self) {
        self.terminal.vt_write(b"\x1b[H\x1b[2J\x1b[3J");
        self.output_count += 1;
        let _ = std::io::Write::write_all(&mut self.hidden.writer, b"\x0c");
        self.refresh_screen();
    }
}

#[cfg(test)]
mod tests {
    use ghostty_vt::{Terminal, TerminalOptions};

    use super::*;

    #[test]
    fn a_browser_page_hands_over_the_keys_of_a_chord() {
        // The first key of a chord, and every key while the chord waits for its rest.
        assert!(wants_page_key(false, &Found::Chord));
        assert!(wants_page_key(true, &Found::Nothing));
        // Any other key stays the page's.
        assert!(!wants_page_key(false, &Found::Nothing));
    }

    #[test]
    fn clearing_removes_the_scrollback() {
        let size = TerminalOptions {
            cols: 20,
            rows: 3,
            max_scrollback: 100_000,
        };
        let mut terminal = Terminal::new(size).unwrap();
        terminal.vt_write(b"a\r\nb\r\nc\r\nd\r\ne\r\nf\r\n");
        assert!(terminal.scrollback_rows().unwrap() > 0);

        terminal.vt_write(b"\x1b[H\x1b[2J\x1b[3J");
        assert_eq!(terminal.scrollback_rows().unwrap(), 0);
    }
}
