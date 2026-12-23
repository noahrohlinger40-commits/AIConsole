// 31. The settings window and the questions and boxes that come with the comforts
//
// Ctrl+, opens a window of editors for the settings file, as cmux's Settings does: sections
// on the left, a row for each setting on the right. Up and Down pick a row, Left and Right
// (or Enter) change it, Tab picks the next section, U undoes the last change, Escape closes.
// Every change is written into aiconsole.json where its comments stay, and read again at
// once. A setting that is text opens a one-line editor on Enter.
//
// The same table of settings (DEFS) feeds the file check (`doctor`), so a typo in a key shows
// up there. Also here: the questions that wait for yes or no (an unsafe paste, a project's
// commands to trust), "paste the last screenshot", and the box that finds text in a folder.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{
    ClipboardEntry, Context, Div, InteractiveElement, Keystroke, MouseButton, ParentElement,
    Stateful, StatefulInteractiveElement, Styled, div, px,
};
use serde_json::{Value, json};

use crate::comforts::{self, Ahead, Hit, Lang};
use crate::settings::Command;
use crate::textbox::TextBox;
use crate::{AiConsole, TEXT, config, ellipsized, rgb, sidebar};

// 31.1 What can be set

#[derive(Clone, Copy, Debug)]
pub enum Kind {
    Bool(bool),
    /// The words it can be, and the one it is when the file says nothing.
    Choice(&'static [&'static str], &'static str),
    Num {
        min: f64,
        max: f64,
        step: f64,
        default: f64,
    },
    /// A #rrggbb color, picked from COLORS; the default is what shows when the file says nothing.
    Color(&'static str),
    Text(&'static str),
}

#[derive(Clone, Copy, Debug)]
pub struct Def {
    pub group: &'static str,
    pub section: &'static str,
    pub key: &'static str,
    pub label: &'static str,
    pub kind: Kind,
}

const COLORS: &[&str] = &[
    "#388bfd", "#3fb950", "#d29922", "#f85149", "#a371f7", "#db61a2", "#8b949e", "#161b22",
    "#30363d",
];

const fn def(
    group: &'static str,
    section: &'static str,
    key: &'static str,
    label: &'static str,
    kind: Kind,
) -> Def {
    Def {
        group,
        section,
        key,
        label,
        kind,
    }
}

use Kind::{Bool, Choice, Color, Num, Text};

pub static DEFS: &[Def] = &[
    def(
        "Appearance",
        "appearance",
        "mode",
        "Light or dark (system follows Windows)",
        Choice(&["system", "light", "dark"], "dark"),
    ),
    def(
        "Appearance",
        "appearance",
        "accent",
        "Accent color",
        Color("#388bfd"),
    ),
    def(
        "Appearance",
        "appearance",
        "fontScale",
        "Terminal font magnification",
        Num {
            min: 0.5,
            max: 3.,
            step: 0.1,
            default: 1.,
        },
    ),
    def(
        "Appearance",
        "appearance",
        "language",
        "Language of this window",
        Choice(&["en", "es"], "en"),
    ),
    def(
        "Appearance",
        "appearance",
        "windowTitle",
        "Window title ({workspace} {pane} {folder} {app})",
        Text("AIConsole"),
    ),
    def(
        "Appearance",
        "appearance",
        "backgroundImage",
        "Background picture (a file path)",
        Text(""),
    ),
    def(
        "Appearance",
        "appearance",
        "backgroundImageOpacity",
        "Background picture strength",
        Num {
            min: 0.,
            max: 1.,
            step: 0.05,
            default: 0.25,
        },
    ),
    def(
        "Appearance",
        "app",
        "baseKeymap",
        "Base keymap",
        Choice(&["default", "tmux", "vscode"], "default"),
    ),
    def(
        "Panes",
        "panes",
        "unfocusedOpacity",
        "How solid panes without the keys look",
        Num {
            min: 0.1,
            max: 1.,
            step: 0.1,
            default: 0.6,
        },
    ),
    def(
        "Panes",
        "panes",
        "borderColor",
        "Pane border color",
        Color("#30363d"),
    ),
    def(
        "Panes",
        "panes",
        "activeBorderColor",
        "Border color of the pane with the keys",
        Color("#388bfd"),
    ),
    def(
        "Panes",
        "panes",
        "resizeStepPixels",
        "Resize step in pixels",
        Num {
            min: 10.,
            max: 400.,
            step: 10.,
            default: 60.,
        },
    ),
    def(
        "Panes",
        "panes",
        "focusOnFirstClick",
        "A click that gives a pane the keys also reaches its program",
        Bool(true),
    ),
    def(
        "Panes",
        "panes",
        "equalizeOnCreate",
        "Equalize splits when a pane is added",
        Bool(false),
    ),
    def(
        "Panes",
        "panes",
        "hideTabCloseButton",
        "Hide the tabs' close button",
        Bool(false),
    ),
    def(
        "Panes",
        "panes",
        "tabBar",
        "Tab bar",
        Choice(&["auto", "always", "hidden"], "auto"),
    ),
    def(
        "Panes",
        "panes",
        "warnBeforeClosingTab",
        "Ask before closing any tab",
        Bool(false),
    ),
    def(
        "Workspaces",
        "workspaces",
        "newPlacement",
        "Where a new workspace goes",
        Choice(&["afterCurrent", "end", "top"], "afterCurrent"),
    ),
    def(
        "Workspaces",
        "workspaces",
        "inheritFolder",
        "A new workspace starts in the current folder",
        Bool(true),
    ),
    def(
        "Workspaces",
        "workspaces",
        "defaultPath",
        "Folder for new workspaces otherwise",
        Text(""),
    ),
    def(
        "Workspaces",
        "workspaces",
        "reorderOn",
        "Move a workspace up when",
        Choice(&["never", "notification", "activity"], "notification"),
    ),
    def(
        "Workspaces",
        "app",
        "warnBeforeClosingWorkspace",
        "Ask before closing a workspace",
        Bool(false),
    ),
    def(
        "Workspaces",
        "app",
        "warnBeforeClosingWindow",
        "Ask before closing a window",
        Bool(false),
    ),
    def(
        "Workspaces",
        "ports",
        "base",
        "First port handed to workspaces (0 is off)",
        Num {
            min: 0.,
            max: 64000.,
            step: 100.,
            default: 9100.,
        },
    ),
    def(
        "Workspaces",
        "ports",
        "range",
        "Ports for each workspace",
        Num {
            min: 1.,
            max: 1000.,
            step: 5.,
            default: 10.,
        },
    ),
    def(
        "Sidebar",
        "sidebar",
        "tint",
        "Sidebar color",
        Color("#161b22"),
    ),
    def(
        "Sidebar",
        "sidebar",
        "selectionColor",
        "Selected row color",
        Color("#30363d"),
    ),
    def(
        "Sidebar",
        "sidebar",
        "fontSize",
        "Sidebar text size",
        Num {
            min: 10.,
            max: 24.,
            step: 1.,
            default: 16.,
        },
    ),
    def(
        "Sidebar",
        "sidebar",
        "hideDetails",
        "Hide the folder, branch and ports",
        Bool(false),
    ),
    def(
        "Sidebar",
        "sidebar",
        "branchLayout",
        "Branch layout",
        Choice(&["inline", "vertical"], "inline"),
    ),
    def("Sidebar", "sidebar", "minimal", "Minimal mode", Bool(false)),
    def(
        "Terminal",
        "shell",
        "program",
        "Shell for new terminals",
        Choice(&["auto", "pwsh", "powershell", "cmd", "wsl"], "auto"),
    ),
    def(
        "Terminal",
        "shell",
        "integration",
        "Mark prompts and folders (shell integration)",
        Bool(true),
    ),
    def(
        "Terminal",
        "shell",
        "history",
        "Each pane keeps its own command history",
        Bool(false),
    ),
    def(
        "Terminal",
        "paste",
        "oneLine",
        "Paste on one line",
        Bool(false),
    ),
    def(
        "Terminal",
        "paste",
        "confirmUnsafe",
        "Ask before an unsafe paste",
        Bool(true),
    ),
    def(
        "Terminal",
        "copy",
        "reflow",
        "Join hard-wrapped lines when copying",
        Bool(false),
    ),
    def(
        "Terminal",
        "input",
        "predictiveEcho",
        "Show typed letters before the program answers",
        Choice(&["off", "ssh", "always"], "off"),
    ),
    def(
        "Terminal",
        "input",
        "passwordIndicator",
        "Show a lock where a password is asked",
        Bool(true),
    ),
    def(
        "Terminal",
        "textBox",
        "maxLines",
        "TextBox: most lines before it scrolls",
        Num {
            min: 1.,
            max: 30.,
            step: 1.,
            default: 6.,
        },
    ),
    def(
        "Terminal",
        "textBox",
        "submit",
        "TextBox: key that sends",
        Choice(&["enter", "ctrl-enter"], "enter"),
    ),
    def(
        "Terminal",
        "textBox",
        "openWithPane",
        "TextBox: open with every new pane",
        Bool(false),
    ),
    def(
        "Notifications",
        "notifications",
        "sound",
        "Sound",
        Choice(&["default", "none", "custom_file"], "default"),
    ),
    def(
        "Notifications",
        "notifications",
        "agentIdleReminder",
        "Remind me when a finished agent waits",
        Bool(true),
    ),
    def(
        "Notifications",
        "app",
        "warnBeforeClosingAgentSession",
        "Ask before closing a pane whose agent is working",
        Bool(true),
    ),
    def(
        "Notifications",
        "app",
        "editor",
        "Editor for the settings file",
        Text("notepad"),
    ),
];

/// The sections of the file the app reads, for the check: a section not named here is a typo.
const SECTIONS: &[&str] = &[
    "notifications",
    "app",
    "terminal",
    "keys",
    "commands",
    "theme",
    "panes",
    "workspaces",
    "sidebar",
    "shell",
    "paste",
    "copy",
    "input",
    "textBox",
    "ports",
    "appearance",
];

/// Keys that live in a section above but have no row in the window.
const EXTRA_KEYS: &[(&str, &str)] = &[
    ("notifications", "command"),
    ("notifications", "customSoundFilePath"),
    ("notifications", "hooks"),
];

/// The groups, in the order the table lists them.
fn groups() -> Vec<&'static str> {
    let mut found: Vec<&'static str> = Vec::new();
    for def in DEFS {
        if !found.contains(&def.group) {
            found.push(def.group);
        }
    }
    found
}

/// Where a row's setting sits in the table.
fn place_of(def: &Def) -> usize {
    DEFS.iter().position(|d| std::ptr::eq(d, def)).unwrap_or(0)
}

fn rows_of(group: usize) -> Vec<&'static Def> {
    let name = groups().get(group).copied().unwrap_or_default();
    DEFS.iter().filter(|def| def.group == name).collect()
}

// 31.2 Values

/// What the file says for a setting, or its default.
pub fn value_of(def: &Def, all: &Value) -> Value {
    let found = all
        .get(def.section)
        .and_then(|section| section.get(def.key))
        .cloned();

    // The color mode shows the theme's base when the appearance section does not say.
    let base = all["theme"]
        .as_str()
        .or_else(|| all["theme"]["base"].as_str());
    if let (true, Some(base)) = (
        def.section == "appearance" && def.key == "mode" && found.is_none(),
        base,
    ) {
        return json!(base);
    }
    found.unwrap_or_else(|| default_of(def))
}

pub fn default_of(def: &Def) -> Value {
    match def.kind {
        Bool(on) => json!(on),
        Choice(_, word) | Color(word) | Text(word) => json!(word),
        Num { default, .. } => number(default),
    }
}

/// A number for the file: whole numbers are written without a point (some settings read
/// only whole numbers).
fn number(n: f64) -> Value {
    let n = (n * 100.).round() / 100.;
    if n.fract() == 0. {
        json!(n as i64)
    } else {
        json!(n)
    }
}

/// A number as people write it: 1, 0.5, 0.25.
fn number_text(n: f64) -> String {
    let text = format!("{n:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// The words the window shows for a value.
pub fn show(def: &Def, value: &Value) -> String {
    match (def.kind, value) {
        (Bool(_), Value::Bool(on)) => if *on { "on" } else { "off" }.into(),
        (Num { .. }, Value::Number(n)) => number_text(n.as_f64().unwrap_or_default()),
        (Text(_), Value::String(text)) if text.is_empty() => "(none)".into(),
        (_, Value::String(text)) => text.clone(),
        (_, other) => other.to_string(),
    }
}

/// The value one step on: `dir` is 1 or -1. A bool flips, a choice or color goes round, and
/// a number moves by its step and stops at its ends, unless `wrap`, which goes round too.
pub fn step_value(def: &Def, now: &Value, dir: i32, wrap: bool) -> Value {
    let round_the_list = |list: &[&str]| {
        let at = now
            .as_str()
            .and_then(|word| list.iter().position(|item| item.eq_ignore_ascii_case(word)));
        let next = match at {
            Some(at) => (at as i32 + dir).rem_euclid(list.len() as i32) as usize,
            None => 0,
        };
        json!(list[next])
    };

    match def.kind {
        Bool(_) => json!(!now.as_bool().unwrap_or(false)),
        Choice(list, _) => round_the_list(list),
        Color(_) => round_the_list(COLORS),
        Num {
            min,
            max,
            step,
            default,
        } => {
            let n = now.as_f64().unwrap_or(default) + f64::from(dir) * step;
            let n = if n > max + 1e-9 && wrap {
                min
            } else if n < min - 1e-9 && wrap {
                max
            } else {
                n.clamp(min, max)
            };
            number(n)
        }
        Text(_) => now.clone(),
    }
}

// 31.3 The file check

/// What is wrong with the setting `section.key`: a section the app does not read, or a key
/// the table does not know in a section it lists whole. Panes and the comforts report their
/// own keys, and the rest of the sections take keys this table does not list, so for those
/// there is nothing to say.
pub fn key_problem(section: &str, key: &str) -> Option<String> {
    if !SECTIONS.contains(&section) && !crate::cmds::READ_SECTIONS.contains(&section) {
        return Some(format!("{section} is not a section the app reads"));
    }
    let listed_whole = ["notifications", "workspaces", "sidebar"].contains(&section);
    let known = DEFS.iter().any(|d| d.section == section && d.key == key)
        || EXTRA_KEYS.contains(&(section, key));
    (listed_whole && !known).then(|| format!("{section}: {key} is not a setting"))
}

/// What is wrong with the settings file's text, one line each. Nothing means it is fine.
pub fn doctor(text: &str) -> Vec<String> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    let all = match config::read_json(text) {
        Ok(all) => all,
        Err(err) => return vec![format!("the file does not read: {err}")],
    };
    let Some(top) = all.as_object() else {
        return vec!["the file is not an object ({ ... })".into()];
    };

    let mut found = crate::settings::Loaded::from_text(text).problems;
    comforts::Comforts::parse(&all, &mut found);

    for (name, body) in top {
        if !SECTIONS.contains(&name.as_str()) {
            found.push(format!("{name} is not a section the app reads"));
            continue;
        }
        for key in body
            .as_object()
            .into_iter()
            .flat_map(|section| section.keys())
        {
            found.extend(key_problem(name, key));
        }
    }

    // Files and folders the settings point at.
    let path_of =
        |section: &str, key: &str| all[section][key].as_str().filter(|p| !p.trim().is_empty());
    if let Some(image) = path_of("appearance", "backgroundImage")
        && !Path::new(image).is_file()
    {
        found.push(format!("appearance: backgroundImage: no file {image}"));
    }
    if let Some(folder) = path_of("workspaces", "defaultPath")
        && !Path::new(folder).is_dir()
    {
        found.push(format!("workspaces: defaultPath: no folder {folder}"));
    }
    if let Some(program) = path_of("shell", "program")
        && program.contains(['\\', '/'])
        && !Path::new(program).is_file()
    {
        found.push(format!("shell: program: no file {program}"));
    }
    found
}

// 31.4 Words in another language

/// A word or sentence of this window in the chosen language. What has no translation stays
/// English.
pub fn tr(lang: Lang, text: &str) -> String {
    if lang == Lang::En {
        return text.to_string();
    }
    let es: &[(&str, &str)] = &[
        ("Settings", "Ajustes"),
        ("Appearance", "Apariencia"),
        ("Panes", "Paneles"),
        ("Workspaces", "Espacios de trabajo"),
        ("Sidebar", "Barra lateral"),
        ("Terminal", "Terminal"),
        ("Notifications", "Notificaciones"),
        ("on", "sí"),
        ("off", "no"),
        ("(none)", "(nada)"),
        (
            "The settings file is fine.",
            "El archivo de ajustes está bien.",
        ),
        (
            "Up Down pick   Left Right change   Tab section   U undo   D check   E open file   Esc close",
            "Arriba Abajo elegir   Izq Der cambiar   Tab sección   U deshacer   D revisar   E abrir archivo   Esc cerrar",
        ),
        ("Up", "Arriba"),
    ];
    es.iter()
        .find(|(en, _)| *en == text)
        .map_or_else(|| text.to_string(), |(_, es)| es.to_string())
}

// 31.5 The state of all this

/// One change made in the window, kept so it can be undone.
#[derive(Clone, Debug, PartialEq)]
pub struct Receipt {
    pub def: usize,
    /// What the file held before; None when the setting was not in it.
    pub old: Option<Value>,
}

pub struct Win {
    pub group: usize,
    pub row: usize,
    /// A text setting being typed.
    pub editing: Option<String>,
    pub note: String,
    pub doctor: Vec<String>,
}

/// A question waiting for yes or no.
pub enum Ask {
    Paste {
        pane: u64,
        text: String,
        why: String,
    },
    Trust {
        file: PathBuf,
        text: String,
        command: Command,
    },
}

/// The box that finds text in a folder.
pub struct FindBox {
    pub typed: String,
    pub folder: PathBuf,
    /// What was typed when the hits were found.
    pub searched: Option<String>,
    pub busy: bool,
    pub hits: Vec<Hit>,
    pub selected: usize,
}

#[derive(Default)]
pub struct State {
    pub window: Option<Win>,
    pub boxes: HashMap<u64, TextBox>,
    pub ask: Option<Ask>,
    pub find: Option<FindBox>,
    pub receipts: Vec<Receipt>,
    pub ahead: Ahead,
    /// The window title last set, so it is only set when it changes.
    pub title: String,
    /// What Windows said about light apps at the last look, while the mode follows it.
    pub system_light: Option<bool>,
}

impl State {
    /// Whether a box over the window takes every key.
    pub fn modal(&self) -> bool {
        self.window.is_some() || self.ask.is_some() || self.find.is_some()
    }

    /// A click on the program's screen takes the keys back from the pane's TextBox.
    pub fn blur_box(&mut self, pane: u64) {
        if let Some(tb) = self.boxes.get_mut(&pane) {
            tb.focused = false;
        }
    }
}

const FIND_SHOWN: usize = 12;
const KEEP_RECEIPTS: usize = 50;

// 31.6 Opening, changing and undoing

impl AiConsole {
    fn read_file(&self) -> Value {
        let text = std::fs::read_to_string(crate::settings_file()).unwrap_or_default();
        config::read_json(&text).unwrap_or_default()
    }

    pub fn open_settings_window(&mut self) {
        let doctor = doctor(&std::fs::read_to_string(crate::settings_file()).unwrap_or_default());
        self.set.window = Some(Win {
            group: 0,
            row: 0,
            editing: None,
            note: String::new(),
            doctor,
        });
    }

    /// Write one setting, keep a receipt, and read the file again.
    fn change(&mut self, def_at: usize, value: Value) {
        let def = &DEFS[def_at];
        let all = self.read_file();
        let old = all
            .get(def.section)
            .and_then(|section| section.get(def.key))
            .cloned();
        if let Err(err) =
            crate::settings::save(&crate::settings_file(), def.section, def.key, value.clone())
        {
            self.problem = Some(format!("Could not save {}: {err}", def.label).into());
            return;
        }

        let shown_old = show(def, &old.clone().unwrap_or_else(|| default_of(def)));
        self.set.receipts.push(Receipt { def: def_at, old });
        if self.set.receipts.len() > KEEP_RECEIPTS {
            self.set.receipts.remove(0);
        }
        self.reload_config();

        let lang = comforts::current().language;
        let note = format!(
            "{}: {shown_old} → {}. U undoes it.",
            def.label,
            show(def, &value)
        );
        let text = std::fs::read_to_string(crate::settings_file()).unwrap_or_default();
        if let Some(win) = &mut self.set.window {
            win.note = tr(lang, &note);
            win.doctor = doctor(&text);
        }
    }

    /// Put the last changed setting back as it was.
    pub fn undo_setting(&mut self) {
        let Some(receipt) = self.set.receipts.pop() else {
            self.problem = Some("No setting change to undo".into());
            return;
        };
        let def = &DEFS[receipt.def];
        let back = receipt.old.unwrap_or_else(|| default_of(def));
        if let Err(err) =
            crate::settings::save(&crate::settings_file(), def.section, def.key, back.clone())
        {
            self.problem = Some(format!("Could not undo {}: {err}", def.label).into());
            return;
        }
        self.reload_config();

        let text = std::fs::read_to_string(crate::settings_file()).unwrap_or_default();
        if let Some(win) = &mut self.set.window {
            win.note = format!("{} is back to {}.", def.label, show(def, &back));
            win.doctor = doctor(&text);
        }
    }

    /// Enter, a click or Space on a row: flip it, go on to its next value, or start typing.
    fn activate(&mut self, group: usize, row: usize) {
        let Some(&def) = rows_of(group).get(row) else {
            return;
        };
        let at = place_of(def);
        let now = value_of(def, &self.read_file());

        if let Kind::Text(_) = def.kind {
            let typed = now.as_str().unwrap_or_default().to_string();
            if let Some(win) = &mut self.set.window {
                win.editing = Some(typed);
            }
            return;
        }
        let next = step_value(def, &now, 1, true);
        self.change(at, next);
    }

    /// Left or Right on a row.
    fn nudge(&mut self, group: usize, row: usize, dir: i32) {
        let Some(&def) = rows_of(group).get(row) else {
            return;
        };
        if let Kind::Text(_) = def.kind {
            return;
        }
        let at = place_of(def);
        let now = value_of(def, &self.read_file());
        self.change(at, step_value(def, &now, dir, false));
    }

    /// A key while the window is open: it takes all of them.
    fn window_key(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) {
        let Some(win) = &mut self.set.window else {
            return;
        };
        let plain = !keystroke.modifiers.control && !keystroke.modifiers.alt;
        let (group, row) = (win.group, win.row);

        // A text being typed takes the letters.
        if let Some(typed) = &mut win.editing {
            match keystroke.key.as_str() {
                "escape" => win.editing = None,
                "enter" => {
                    let value = json!(typed.trim());
                    win.editing = None;
                    if let Some(&def) = rows_of(group).get(row) {
                        let at = place_of(def);
                        self.change(at, value);
                    }
                }
                "backspace" => {
                    typed.pop();
                }
                "space" if plain => typed.push(' '),
                "v" if keystroke.modifiers.control => {
                    let line = cx.read_from_clipboard().and_then(|item| item.text());
                    typed.push_str(
                        line.as_deref()
                            .and_then(|t| t.lines().next())
                            .unwrap_or_default()
                            .trim(),
                    );
                }
                _ if plain => typed.push_str(keystroke.key_char.as_deref().unwrap_or_default()),
                _ => {}
            }
            return;
        }

        let count = rows_of(group).len();
        let kinds = groups().len();
        let shift = keystroke.modifiers.shift;
        match keystroke.key.as_str() {
            "escape" => self.set.window = None,
            "up" => win.row = row.saturating_sub(1),
            "down" => win.row = (row + 1).min(count.saturating_sub(1)),
            "tab" | "pagedown" if !shift => {
                win.group = (group + 1) % kinds;
                win.row = 0;
            }
            "tab" | "pageup" => {
                win.group = (group + kinds - 1) % kinds;
                win.row = 0;
            }
            "left" => self.nudge(group, row, -1),
            "right" => self.nudge(group, row, 1),
            "enter" | "space" => self.activate(group, row),
            "u" if plain => self.undo_setting(),
            "z" if keystroke.modifiers.control => self.undo_setting(),
            "d" if plain => {
                let text = std::fs::read_to_string(crate::settings_file()).unwrap_or_default();
                win.doctor = doctor(&text);
                win.note = String::new();
            }
            "e" if plain => self.open_settings_file(),
            _ => {}
        }
    }

    /// The Ctrl+Alt+, key and the settings file's own editor, for the window's E.
    pub fn open_doctor(&mut self) {
        self.open_settings_window();
    }
}

// 31.6b What the window and a pane show because of the settings

impl AiConsole {
    /// The window's title from its template, with the workspace on screen and the pane that
    /// has the keys.
    pub fn window_title(&self) -> String {
        let workspace = self.workspaces[self.active].title();
        let chat = self.chats.iter().find(|chat| Some(chat.id) == self.focused);
        let pane = chat
            .map(|chat| chat.label().to_string())
            .unwrap_or_default();
        let folder = chat
            .map(|chat| crate::folder_name(&chat.info.folder))
            .unwrap_or_default();
        comforts::title_from(
            &comforts::current().window_title,
            &workspace,
            &pane,
            &folder,
        )
    }

    /// The letters typed and not yet answered, drawn over the screen at the cursor.
    pub fn echo_overlay(&self, chat: &crate::LiveChat) -> Option<Div> {
        let on = match comforts::current().echo {
            comforts::Echo::Off => false,
            comforts::Echo::Ssh => self.remote_of(chat.id).is_some(),
            comforts::Echo::Always => true,
        };
        let text = self
            .set
            .ahead
            .get(chat.id)
            .filter(|_| on && !chat.scrolled_up())?;
        let (col, row) = (chat.reader.cursor_col?, chat.reader.cursor_row?);

        let cfg = config::now();
        let x = crate::BOX_PAD + 1. + cfg.pad_x + f32::from(col) * crate::media::cell_width();
        let y =
            crate::BOX_PAD + 1. + crate::HEADER + cfg.pad_y + f32::from(row) * config::row_height();
        Some(
            div()
                .absolute()
                .left(px(x))
                .top(px(y))
                .h(px(config::row_height()))
                .whitespace_nowrap()
                .bg(rgb(config::background()))
                .text_color(rgb(0x8b949e))
                .font_family(gpui::SharedString::from(cfg.family.to_string()))
                .text_size(px(config::font_size()))
                .line_height(px(config::row_height()))
                .child(text.to_string()),
        )
    }
}

impl crate::LiveChat {
    /// Whether the line the cursor is on asks for a password or the like.
    pub fn asks_secret(&self) -> bool {
        let row = self
            .reader
            .cursor_row
            .and_then(|y| self.screen.get(usize::from(y)));
        row.is_some_and(|row| comforts::asks_secret(&row.text))
    }
}

// 31.7 Drawing the window

impl AiConsole {
    pub fn settings_view(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let win = self.set.window.as_ref()?;
        let lang = comforts::current().language;
        let all = self.read_file();
        let t = |text: &str| tr(lang, text);

        let sections: Vec<_> = groups()
            .into_iter()
            .enumerate()
            .map(|(index, name)| {
                let on = index == win.group;
                div()
                    .id(("set-group", index))
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(rgb(if on { 0x30363d } else { 0x161b22 }))
                    .text_color(rgb(if on { TEXT } else { 0x8b949e }))
                    .child(t(name))
                    .on_click(cx.listener(move |console, _, window, cx| {
                        if let Some(win) = &mut console.set.window {
                            win.group = index;
                            win.row = 0;
                            win.editing = None;
                        }
                        window.focus(&console.focus);
                        cx.stop_propagation();
                        cx.notify();
                    }))
            })
            .collect();

        let rows: Vec<_> = rows_of(win.group)
            .into_iter()
            .enumerate()
            .map(|(index, def)| {
                let picked = index == win.row;
                let value = match (&win.editing, picked) {
                    (Some(typed), true) => format!("{typed}▏"),
                    _ => t(&show(def, &value_of(def, &all))),
                };
                let value = sidebar::tail_fit(&value, px(220.), crate::UI, cx);
                let label = ellipsized(def.label, px(330.), crate::UI, cx);
                let color = if picked { RING_TEXT } else { 0x8b949e };

                div()
                    .id(("set-row", index))
                    .flex()
                    .gap_4()
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(rgb(if picked { 0x30363d } else { 0x161b22 }))
                    .child(div().flex_1().child(label))
                    .child(
                        div()
                            .flex_none()
                            .w(px(220.))
                            .text_color(rgb(color))
                            .child(value),
                    )
                    .on_click(cx.listener(move |console, _, window, cx| {
                        let group = console.set.window.as_ref().map_or(0, |w| w.group);
                        if let Some(win) = &mut console.set.window {
                            win.row = index;
                            win.editing = None;
                        }
                        console.activate(group, index);
                        window.focus(&console.focus);
                        cx.stop_propagation();
                        cx.notify();
                    }))
            })
            .collect();

        let checks: Vec<_> = if win.doctor.is_empty() {
            vec![
                div()
                    .text_color(rgb(0x3fb950))
                    .child(t("The settings file is fine.")),
            ]
        } else {
            win.doctor
                .iter()
                .take(4)
                .map(|line| {
                    div()
                        .text_color(rgb(0xf85149))
                        .child(ellipsized(line, px(640.), crate::UI, cx))
                })
                .collect()
        };
        let note = (!win.note.is_empty()).then(|| {
            div()
                .text_color(rgb(0x58a6ff))
                .child(ellipsized(&win.note, px(640.), crate::UI, cx))
        });

        let panel = div()
            .id("settings-panel")
            .w(px(860.))
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(rgb(0x388bfd))
            .bg(rgb(0x161b22))
            .text_color(rgb(TEXT))
            .child(div().px_3().text_color(rgb(0x8b949e)).child(t("Settings")))
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .w(px(150.))
                            .children(sections),
                    )
                    .child(div().flex().flex_col().flex_1().gap_1().children(rows)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .px_3()
                    .border_t_1()
                    .border_color(rgb(0x30363d))
                    .pt_2()
                    .children(note)
                    .children(checks),
            )
            .child(
                div()
                    .px_3()
                    .text_color(rgb(0x6e7681))
                    .text_size(px(12.))
                    .child(t(HELP)),
            )
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        Some(backdrop("settings-backdrop", panel, 30., cx, |console| {
            console.set.window = None
        }))
    }
}

const HELP: &str =
    "Up Down pick   Left Right change   Tab section   U undo   D check   E open file   Esc close";
const RING_TEXT: u32 = 0x79c0ff;

/// A box over the whole window; a click outside the panel closes it with `close`.
fn backdrop(
    id: &'static str,
    panel: Stateful<Div>,
    top: f32,
    cx: &mut Context<AiConsole>,
    close: impl Fn(&mut AiConsole) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .absolute()
        .size_full()
        .flex()
        .justify_center()
        .items_start()
        .pt(px(top))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |console, _, window, cx| {
                close(console);
                window.focus(&console.focus);
                cx.notify();
            }),
        )
        .child(panel)
}

// 31.8 Pasting

impl AiConsole {
    /// Paste into a pane. The text may come out as one line (the setting, or `one_line`), and
    /// an unsafe paste waits for a yes first.
    pub fn paste_into(&mut self, pane: u64, text: String, one_line: bool) {
        let look = comforts::current();
        let text = if one_line || look.paste_one_line {
            comforts::one_line(&text)
        } else {
            text
        };

        let Some(chat) = self.chats.iter_mut().find(|chat| chat.id == pane) else {
            return;
        };
        let bracketed = chat
            .terminal
            .mode(ghostty_vt::terminal::Mode::BRACKETED_PASTE)
            .unwrap_or(false);
        if look.confirm_unsafe
            && let Some(why) = comforts::unsafe_paste(&text, bracketed)
        {
            self.set.ask = Some(Ask::Paste { pane, text, why });
            return;
        }
        chat.paste(&text);
    }

    /// The clipboard's text into the focused pane; `one_line` puts it on one line.
    pub fn paste_clipboard(&mut self, one_line: bool, cx: &mut Context<Self>) {
        let text = cx.read_from_clipboard().and_then(|item| item.text());
        if let (Some(text), Some(pane)) = (text, self.focused) {
            self.paste_into(pane, text, one_line);
        }
    }

    /// The folder screenshots land in: AICONSOLE_SCREENSHOTS, else Pictures\Screenshots.
    fn screenshot_folder() -> PathBuf {
        match std::env::var_os("AICONSOLE_SCREENSHOTS") {
            Some(folder) => PathBuf::from(folder),
            None => crate::home_folder().join("Pictures").join("Screenshots"),
        }
    }

    /// Type the path of the picture on the clipboard (saved to a file first), else of the
    /// newest screenshot, into the focused pane. The test rig never reads the clipboard.
    pub fn paste_screenshot(&mut self, cx: &mut Context<Self>) {
        let Some(pane) = self.focused else {
            return;
        };
        let clipped = (!crate::shell::on_rig())
            .then(|| cx.read_from_clipboard())
            .flatten()
            .and_then(|item| {
                item.entries().iter().find_map(|entry| match entry {
                    ClipboardEntry::Image(image) => Some((image.format, image.bytes.clone())),
                    ClipboardEntry::String(_) => None,
                })
            });

        let path = match clipped {
            Some((format, bytes)) => {
                let folder = crate::settings_folder().join("clips");
                let extension = format!("{format:?}").to_lowercase();
                let file = comforts::clip_file(&folder, &extension);
                match std::fs::create_dir_all(&folder).and_then(|()| std::fs::write(&file, bytes)) {
                    Ok(()) => Some(file),
                    Err(err) => {
                        self.problem = Some(format!("Could not save the picture: {err}").into());
                        return;
                    }
                }
            }
            None => comforts::newest_image(&Self::screenshot_folder()),
        };

        match (path, self.chats.iter_mut().find(|chat| chat.id == pane)) {
            (Some(path), Some(chat)) => chat.paste(&comforts::typed_path(&path)),
            (None, _) => {
                self.problem = Some("No picture on the clipboard, and no screenshot found".into());
            }
            _ => {}
        }
    }

    /// The question over the window: what is asked, and how to answer.
    pub fn set_ask_view(&self, cx: &mut Context<Self>) -> Option<Div> {
        let ask = self.set.ask.as_ref()?;
        let (words, yes_label) = match ask {
            Ask::Paste { why, .. } => (format!("Paste anyway? {}.", capital(why)), "Paste (Enter)"),
            Ask::Trust { file, command, .. } => (
                comforts::trust_words(file, command),
                "Trust and run (Enter)",
            ),
        };

        let yes = crate::button("ask-trust-yes", yes_label).on_click(cx.listener(
            |console, _, window, cx| {
                console.answer_set(true, cx);
                window.focus(&console.focus);
                cx.stop_propagation();
                cx.notify();
            },
        ));
        let no = crate::button("ask-trust-no", "No (Esc)").on_click(cx.listener(
            |console, _, window, cx| {
                console.answer_set(false, cx);
                window.focus(&console.focus);
                cx.stop_propagation();
                cx.notify();
            },
        ));

        let card = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .w(px(520.))
            .rounded_md()
            .border_1()
            .border_color(rgb(0xf5c542))
            .bg(rgb(0x161b22))
            .text_color(rgb(TEXT))
            .child(words)
            .child(div().flex().flex_wrap().gap_2().child(yes).child(no));

        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .p_2()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui::Hsla::from(rgb(crate::BACKGROUND)).opacity(0.85))
                .child(card),
        )
    }

    /// Yes or no to the question that waits.
    pub fn answer_set(&mut self, yes: bool, cx: &mut Context<Self>) {
        let Some(ask) = self.set.ask.take() else {
            return;
        };
        if !yes {
            return;
        }
        match ask {
            Ask::Paste { pane, text, .. } => {
                if let Some(chat) = self.chats.iter_mut().find(|chat| chat.id == pane) {
                    chat.paste(&text);
                }
            }
            Ask::Trust {
                file,
                text,
                command,
            } => {
                comforts::trust(&file, &text);
                self.run_command(command, cx);
            }
        }
    }

    /// The commands of the project the workspace on screen is in (its .aiconsole.json).
    pub fn project_commands(&self) -> Vec<Command> {
        let folder = &self.workspaces[self.active].folder;
        let text =
            comforts::project_file(folder).and_then(|file| std::fs::read_to_string(file).ok());
        text.map(|text| crate::settings::Loaded::from_text(&text).commands)
            .unwrap_or_default()
    }

    /// Run project command `index`; the first time a file's text is seen, ask.
    pub fn run_project(&mut self, index: usize, cx: &mut Context<Self>) {
        let folder = self.workspaces[self.active].folder.clone();
        let Some(file) = comforts::project_file(&folder) else {
            return;
        };
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let Some(command) = crate::settings::Loaded::from_text(&text)
            .commands
            .into_iter()
            .nth(index)
        else {
            return;
        };

        if comforts::is_trusted(&file, &text) {
            self.run_command(command, cx);
        } else {
            self.set.ask = Some(Ask::Trust {
                file,
                text,
                command,
            });
        }
    }
}

/// The text with its first letter in capitals.
pub(crate) fn capital(text: &str) -> String {
    let mut letters = text.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

// 31.9 Finding text in a folder

impl AiConsole {
    /// Ctrl+Alt+F: a box that finds text in the files of the focused pane's folder.
    pub fn open_find_folder(&mut self) {
        let folder = self.diff_folder();
        self.set.find = Some(FindBox {
            typed: String::new(),
            folder,
            searched: None,
            busy: false,
            hits: Vec::new(),
            selected: 0,
        });
    }

    /// Enter: search for what is typed, or open the picked hit when that search is done.
    fn find_enter(&mut self, cx: &mut Context<Self>) {
        let Some(find) = &mut self.set.find else {
            return;
        };
        if find.busy {
            return;
        }
        if find.searched.as_deref() == Some(find.typed.as_str()) {
            let Some(hit) = find.hits.get(find.selected).cloned() else {
                return;
            };
            self.set.find = None;
            if let Err(why) = self.open_preview(&hit.path, self.focused_pane()) {
                self.problem = Some(why.into());
            }
            return;
        }

        find.busy = true;
        let (query, folder) = (find.typed.clone(), find.folder.clone());
        cx.spawn(async move |this, cx| {
            let asked = query.clone();
            let hits = cx
                .background_executor()
                .spawn(async move {
                    comforts::search_folder(&folder, &asked, 200, Duration::from_secs(3))
                })
                .await;
            let _ = this.update(cx, |console, cx| {
                if let Some(find) = &mut console.set.find {
                    find.busy = false;
                    find.searched = Some(query);
                    find.hits = hits;
                    find.selected = 0;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn find_key(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) {
        let Some(find) = &mut self.set.find else {
            return;
        };
        let plain = !keystroke.modifiers.control && !keystroke.modifiers.alt;
        match keystroke.key.as_str() {
            "escape" => self.set.find = None,
            "enter" => self.find_enter(cx),
            "up" => find.selected = find.selected.saturating_sub(1),
            "down" => find.selected = (find.selected + 1).min(find.hits.len().saturating_sub(1)),
            "backspace" => {
                find.typed.pop();
            }
            "space" if plain => find.typed.push(' '),
            _ if plain => find
                .typed
                .push_str(keystroke.key_char.as_deref().unwrap_or_default()),
            _ => {}
        }
    }

    pub fn find_folder_view(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let find = self.set.find.as_ref()?;
        let first = find.selected.saturating_sub(FIND_SHOWN - 1);

        let rows: Vec<_> = find
            .hits
            .iter()
            .enumerate()
            .skip(first)
            .take(FIND_SHOWN)
            .map(|(index, hit)| {
                let name = hit
                    .path
                    .strip_prefix(&find.folder)
                    .unwrap_or(&hit.path)
                    .display()
                    .to_string();
                let line = format!("{name}:{}  {}", hit.line, hit.text);
                div()
                    .id(("find-row", index))
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .bg(rgb(if index == find.selected {
                        0x30363d
                    } else {
                        0x161b22
                    }))
                    .child(ellipsized(&line, px(520.), crate::MONO, cx))
            })
            .collect();

        let status = match (&find.searched, find.busy) {
            (_, true) => "Searching…".to_string(),
            (None, _) => format!(
                "Type text, then Enter finds it in {}",
                find.folder.display()
            ),
            (Some(_), _) if find.hits.is_empty() => "Nothing found".to_string(),
            (Some(_), _) => format!("{} found. Enter opens the picked one.", find.hits.len()),
        };
        let typed = if find.typed.is_empty() {
            div()
                .text_color(rgb(0x6e7681))
                .child("Find text in this folder")
        } else {
            div().child(sidebar::tail_fit(
                &format!("{}▏", find.typed),
                px(520.),
                crate::UI,
                cx,
            ))
        };

        let panel = div()
            .id("find-panel")
            .w(px(560.))
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(rgb(0x388bfd))
            .bg(rgb(0x161b22))
            .text_color(rgb(TEXT))
            .child(
                div()
                    .px_3()
                    .py_1()
                    .border_b_1()
                    .border_color(rgb(0x30363d))
                    .child(typed),
            )
            .children(rows)
            .child(div().px_3().text_color(rgb(0x8b949e)).child(ellipsized(
                &status,
                px(520.),
                crate::UI,
                cx,
            )))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        Some(backdrop("find-backdrop", panel, 60., cx, |console| {
            console.set.find = None
        }))
    }
}

// 31.10 Keys for whichever of these boxes is open

impl AiConsole {
    /// A key while a box of this part is open: it takes all of them.
    pub fn set_key(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) {
        if self.set.ask.is_some() {
            match keystroke.key.as_str() {
                "enter" | "y" => self.answer_set(true, cx),
                "escape" | "n" => self.answer_set(false, cx),
                _ => {}
            }
        } else if self.set.find.is_some() {
            self.find_key(keystroke, cx);
        } else {
            self.window_key(keystroke, cx);
        }
    }

    /// What every box of this part draws over the window.
    pub fn set_views(&self, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        use gpui::IntoElement;
        let mut views = Vec::new();
        views.extend(self.settings_view(cx).map(IntoElement::into_any_element));
        views.extend(self.find_folder_view(cx).map(IntoElement::into_any_element));
        views.extend(self.set_ask_view(cx).map(IntoElement::into_any_element));
        views
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def_named(section: &str, key: &str) -> &'static Def {
        DEFS.iter()
            .find(|d| d.section == section && d.key == key)
            .unwrap()
    }

    #[test]
    fn every_row_is_found_at_its_own_place_in_the_table() {
        for group in 0..groups().len() {
            for def in rows_of(group) {
                let found = &DEFS[place_of(def)];
                assert_eq!((found.section, found.key), (def.section, def.key));
            }
        }
    }

    #[test]
    fn a_key_the_table_cannot_place_is_named() {
        assert!(
            key_problem("nope", "key")
                .unwrap()
                .contains("not a section")
        );
        assert!(
            key_problem("notifications", "bogus")
                .unwrap()
                .contains("not a setting")
        );
        assert_eq!(key_problem("notifications", "sound"), None);
        assert_eq!(key_problem("terminal", "font-size"), None);
        assert_eq!(key_problem("browser", "anything"), None);
    }

    #[test]
    fn a_bool_flips_a_choice_goes_round_and_a_number_stops_at_its_ends() {
        let flag = def_named("panes", "equalizeOnCreate");
        assert_eq!(step_value(flag, &json!(false), 1, false), json!(true));

        let bar = def_named("panes", "tabBar");
        assert_eq!(step_value(bar, &json!("auto"), 1, false), json!("always"));
        assert_eq!(step_value(bar, &json!("auto"), -1, false), json!("hidden"));
        assert_eq!(step_value(bar, &json!("nonsense"), 1, false), json!("auto"));

        let size = def_named("sidebar", "fontSize");
        assert_eq!(step_value(size, &json!(16), 1, false), json!(17));
        assert_eq!(step_value(size, &json!(24), 1, false), json!(24));
        assert_eq!(
            step_value(size, &json!(24), 1, true),
            json!(10),
            "a click goes round"
        );

        let strength = def_named("appearance", "backgroundImageOpacity");
        assert_eq!(step_value(strength, &json!(0.25), 1, false), json!(0.3));

        let color = def_named("sidebar", "tint");
        assert_eq!(
            step_value(color, &json!("#388BFD"), 1, false),
            json!("#3fb950")
        );
    }

    #[test]
    fn values_read_from_the_file_or_fall_back() {
        let all = json!({"panes": {"tabBar": "hidden"}, "theme": {"base": "light"}});
        assert_eq!(
            value_of(def_named("panes", "tabBar"), &all),
            json!("hidden")
        );
        assert_eq!(
            value_of(def_named("panes", "unfocusedOpacity"), &all),
            json!(0.6)
        );
        // The color mode shows the theme's base until the appearance section says.
        assert_eq!(
            value_of(def_named("appearance", "mode"), &all),
            json!("light")
        );
        assert_eq!(
            show(def_named("panes", "unfocusedOpacity"), &json!(0.6)),
            "0.6"
        );
        assert_eq!(show(def_named("sidebar", "fontSize"), &json!(16.0)), "16");
        assert_eq!(
            show(def_named("panes", "equalizeOnCreate"), &json!(true)),
            "on"
        );
        assert_eq!(
            show(def_named("workspaces", "defaultPath"), &json!("")),
            "(none)"
        );
    }

    #[test]
    fn every_row_names_a_setting_the_app_reads() {
        // A row for a key no reader knows would change nothing: check each against its parser.
        for def in DEFS {
            let value = default_of(def);
            let all = json!({ def.section: { def.key: value } });
            let mut problems = Vec::new();
            comforts::Comforts::parse(&all, &mut problems);
            problems.extend(crate::settings::Loaded::from_text(&all.to_string()).problems);
            assert!(
                problems.is_empty(),
                "{}.{}: {problems:?}",
                def.section,
                def.key
            );
            assert!(SECTIONS.contains(&def.section), "{}", def.section);
        }
        // Two rows never share a setting.
        for (at, a) in DEFS.iter().enumerate() {
            assert!(
                !DEFS[at + 1..]
                    .iter()
                    .any(|b| (a.section, a.key) == (b.section, b.key))
            );
        }
    }

    /// The value a row writes when it is stepped once from its default.
    fn stepped(def: &Def) -> Value {
        match def.kind {
            Kind::Text(_) => json!("C:\\x"),
            _ => step_value(def, &default_of(def), 1, true),
        }
    }

    #[test]
    fn every_row_changes_what_the_part_that_reads_it_sees() {
        let mine = [
            "shell",
            "paste",
            "copy",
            "input",
            "textBox",
            "ports",
            "appearance",
        ];
        let my_app = [
            "baseKeymap",
            "warnBeforeClosingWorkspace",
            "warnBeforeClosingWindow",
        ];

        for def in DEFS {
            let all = json!({ def.section: { def.key: stepped(def) } });
            let text = all.to_string();
            let (section, key) = (def.section, def.key);

            let changed = if mine.contains(&section) || (section == "app" && my_app.contains(&key))
            {
                comforts::Comforts::parse(&all, &mut Vec::new()) != comforts::Comforts::default()
            } else if section == "panes" {
                crate::panes::parse(&all, &mut Vec::new()) != crate::panes::PaneSettings::DEFAULT
            } else if section == "workspaces" || section == "sidebar" {
                sidebar::Settings::from_text(&text) != sidebar::Settings::default()
            } else if section == "notifications" || key == "warnBeforeClosingAgentSession" {
                crate::read_note_settings(&text) != crate::read_note_settings("{}")
            } else {
                // The editor is read where the file is opened (see 21).
                (section, key) == ("app", "editor")
            };
            assert!(changed, "{section}.{key} changes nothing");
        }
    }

    #[test]
    fn the_check_names_what_is_wrong() {
        assert!(doctor("").is_empty());
        assert!(doctor(r#"{ "panes": { "tabBar": "auto" } }"#).is_empty());
        assert!(
            doctor("{ nonsense")
                .first()
                .unwrap()
                .contains("does not read")
        );

        let found = doctor(
            r#"{ "panes": { "tabBar": "sideways" }, "sidbar": {}, "sidebar": { "fontsize": 12 },
                 "appearance": { "backgroundImage": "C:\\no\\such.png" }, "paste": { "oneLine": 3 } }"#,
        );
        let all = found.join("\n");
        for need in [
            "tabBar",
            "sidbar is not a section",
            "fontsize is not a setting",
            "no file",
            "oneLine",
        ] {
            assert!(all.contains(need), "{need} in {all}");
        }
    }

    #[test]
    fn words_come_in_the_chosen_language() {
        assert_eq!(tr(Lang::En, "Settings"), "Settings");
        assert_eq!(tr(Lang::Es, "Settings"), "Ajustes");
        assert_eq!(
            tr(Lang::Es, "a sentence nobody translated"),
            "a sentence nobody translated"
        );
        for group in groups() {
            assert_ne!(tr(Lang::Es, group), "", "{group}");
        }
    }
}
