// 21. Settings: editing aiconsole.json in place, rebindable keys, custom commands, themes
//
// aiconsole.json is the one settings file (see 11b and 15). This part adds three things to
// it, with cmux's ideas under AIConsole's own key names:
//   "keys":     {"split-right": "ctrl-alt-d", "palette": ["ctrl-shift-p", "ctrl-k ctrl-p"]}
//              an action's name is its palette title in lowercase with dashes; a value with
//              spaces is a chord, pressed one key after the other; "" frees the action's key
//   "commands": [{"name", "keywords", "key", "command", "workspace": {"name", "cwd",
//              "layout"}}] listed in the palette; see Spec
//   "theme":   "dark" or "light", or {"base": "light", "colors": {"panel": "#f6f8fa"}}

use std::sync::RwLock;

use serde_json::Value;

use crate::config;

// 21.1 Editing the file without losing the person's comments

/// What sits inside an object: each member's key with where its value starts and ends, the
/// closing brace, and where the last member ends (after its comma, if it has one).
struct Members {
    /// (key, value start, value end)
    items: Vec<(String, usize, usize)>,
    close: usize,
    /// The end of the last member, plus a comma after it if there is one.
    last_end: Option<usize>,
    trailing_comma: bool,
}

/// Skip spaces and // comment lines.
fn skip(text: &[u8], mut at: usize) -> usize {
    loop {
        while at < text.len() && text[at].is_ascii_whitespace() {
            at += 1;
        }
        if text[at..].starts_with(b"//") {
            while at < text.len() && text[at] != b'\n' {
                at += 1;
            }
        } else {
            return at;
        }
    }
}

/// The end of the JSON value that starts at `at`.
fn value_end(text: &[u8], at: usize) -> Option<usize> {
    match *text.get(at)? {
        b'"' => string_end(text, at),
        b'{' | b'[' => {
            let mut depth = 0;
            let mut i = at;
            while i < text.len() {
                match text[i] {
                    b'"' => i = string_end(text, i)? - 1,
                    b'/' if text[i..].starts_with(b"//") => {
                        while i < text.len() && text[i] != b'\n' {
                            i += 1;
                        }
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(i + 1);
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            None
        }
        _ => {
            let ends = |c: &u8| matches!(c, b',' | b'}' | b']' | b'/') || c.is_ascii_whitespace();
            let word = text[at..].iter().position(ends).unwrap_or(text.len() - at);
            Some(at + word)
        }
    }
}

/// The end of the string that starts at `at` (one past its closing quote).
fn string_end(text: &[u8], at: usize) -> Option<usize> {
    let mut i = at + 1;
    while i < text.len() {
        match text[i] {
            b'\\' => i += 1,
            b'"' => return Some(i + 1),
            _ => {}
        }
        i += 1;
    }
    None
}

fn members(text: &[u8], open: usize) -> Option<Members> {
    let mut found = Members {
        items: Vec::new(),
        close: 0,
        last_end: None,
        trailing_comma: false,
    };
    let mut at = skip(text, open + 1);

    loop {
        match *text.get(at)? {
            b'}' => {
                found.close = at;
                return Some(found);
            }
            b'"' => {
                let end = string_end(text, at)?;
                let key = String::from_utf8_lossy(&text[at + 1..end - 1]).into_owned();
                let colon = skip(text, end);
                if *text.get(colon)? != b':' {
                    return None;
                }
                let start = skip(text, colon + 1);
                let stop = value_end(text, start)?;
                found.items.push((key, start, stop));
                found.last_end = Some(stop);
                found.trailing_comma = false;

                at = skip(text, stop);
                if text.get(at) == Some(&b',') {
                    found.trailing_comma = true;
                    found.last_end = Some(at + 1);
                    at = skip(text, at + 1);
                }
            }
            _ => return None,
        }
    }
}

/// Insert `"key": value` as the last member of the object at `open`.
fn insert_member(
    text: &mut String,
    open: usize,
    indent: &str,
    key: &str,
    value: &str,
) -> Option<()> {
    let found = members(text.as_bytes(), open)?;
    let member = format!("\"{key}\": {value}");

    match found.last_end {
        None => text.insert_str(open + 1, &format!("\n{indent}{member}\n")),
        Some(end) if found.trailing_comma => {
            text.insert_str(end, &format!("\n{indent}{member},"));
        }
        Some(end) => text.insert_str(end, &format!(",\n{indent}{member}")),
    }
    Some(())
}

/// Set `section.key` in the file's text and keep everything else as it was: comments, layout
/// and the order of the other keys. A file that does not read as an object is an error,
/// so a mistake in the file is never overwritten.
pub fn set_in_text(text: &str, section: &str, key: &str, value: &Value) -> Result<String, String> {
    if text.trim().is_empty() {
        let all = serde_json::json!({ section: { key: value } });
        return serde_json::to_string_pretty(&all).map_err(|err| err.to_string());
    }

    // The file has to read, and be an object, before it is touched.
    if !config::read_json(text)?.is_object() {
        return Err("aiconsole.json does not hold an object".into());
    }
    let oops = || "aiconsole.json could not be edited in place".to_string();
    let text_value = serde_json::to_string(value).map_err(|err| err.to_string())?;

    let mut out = text.to_string();
    let root = skip(out.as_bytes(), 0);
    let top = members(out.as_bytes(), root).ok_or_else(oops)?;

    let Some(&(_, start, stop)) = top.items.iter().find(|item| item.0 == section) else {
        let body = serde_json::json!({ key: value });
        let body = serde_json::to_string(&body).map_err(|err| err.to_string())?;
        insert_member(&mut out, root, "  ", section, &body).ok_or_else(oops)?;
        return Ok(out);
    };

    if out.as_bytes()[start] != b'{' {
        // The section is not an object (a mistake, or null): replace it.
        let body = serde_json::to_string(&serde_json::json!({ key: value })).unwrap_or_default();
        out.replace_range(start..stop, &body);
        return Ok(out);
    }

    let inner = members(out.as_bytes(), start).ok_or_else(oops)?;
    match inner.items.iter().find(|item| item.0 == key) {
        Some(&(_, from, to)) => out.replace_range(from..to, &text_value),
        None => insert_member(&mut out, start, "    ", key, &text_value).ok_or_else(oops)?,
    }
    Ok(out)
}

/// Change one setting in the file on disk, keeping the person's comments and layout.
pub fn save(file: &std::path::Path, section: &str, key: &str, value: Value) -> std::io::Result<()> {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let changed = set_in_text(&text, section, key, &value).map_err(std::io::Error::other)?;

    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::write(file, changed)
}

// 21.2 What the file says: keys, commands and the theme

/// What a custom command does.
#[derive(Clone, Debug, PartialEq)]
pub enum Task {
    /// A new workspace laid out as the preset says.
    Workspace(Preset),
    /// Type this line into the pane that has the keys, and press Enter.
    Type(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    pub name: String,
    pub task: Task,
}

/// A workspace to open: its name, the folder its panes start in, and how they sit.
#[derive(Clone, Debug, PartialEq)]
pub struct Preset {
    pub name: Option<String>,
    pub cwd: Option<String>,
    pub layout: Lay,
}

/// A layout tree, as cmux's is: panes, and splits of two parts.
#[derive(Clone, Debug, PartialEq)]
pub enum Lay {
    /// One pane holding these tabs (the first is shown).
    Pane(Vec<Surface>),
    /// `across` puts the parts side by side ("horizontal"); `share` is the first part's room.
    Split {
        across: bool,
        share: f32,
        first: Box<Lay>,
        second: Box<Lay>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Terminal,
    Claude,
    Codex,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Surface {
    pub kind: Kind,
    pub name: Option<String>,
    /// A model for a Claude or Codex chat, as the model list names it ("opus").
    pub model: Option<String>,
    pub cwd: Option<String>,
    /// For a terminal: a line typed into it once it starts.
    pub command: Option<String>,
    pub focus: bool,
}

fn text_of(value: &Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().map(str::to_string)
}

fn parse_surface(value: &Value) -> Result<Surface, String> {
    let kind = match value
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("terminal")
    {
        "terminal" => Kind::Terminal,
        "claude" => Kind::Claude,
        "codex" | "openai" => Kind::Codex,
        other => {
            return Err(format!(
                "a surface of type {other} (use terminal, claude or codex)"
            ));
        }
    };
    Ok(Surface {
        kind,
        name: text_of(value, "name"),
        model: text_of(value, "model"),
        cwd: text_of(value, "cwd"),
        command: text_of(value, "command"),
        focus: value.get("focus").and_then(Value::as_bool).unwrap_or(false),
    })
}

/// One layout node: {"pane": {"surfaces": [...]}}, a bare surface, or
/// {"direction": "horizontal" or "vertical", "split": 0.5, "children": [a, b, ...]}.
/// More than two children fold into splits of two, each part getting an equal share.
fn parse_lay(value: &Value) -> Result<Lay, String> {
    if let Some(children) = value.get("children").and_then(Value::as_array) {
        let across = value.get("direction").and_then(Value::as_str) != Some("vertical");
        let parts: Vec<Lay> = children.iter().map(parse_lay).collect::<Result<_, _>>()?;
        if parts.len() < 2 {
            return Err("a split needs two children".into());
        }

        let given = value
            .get("split")
            .and_then(Value::as_f64)
            .map(|share| share as f32);
        let mut parts = parts.into_iter().rev();
        let mut rest = parts.next().unwrap_or(Lay::Pane(Vec::new()));
        for (count, first) in (1..).zip(parts) {
            let equal = 1. / (count as f32 + 1.);
            let share = if children.len() == 2 {
                given.unwrap_or(0.5)
            } else {
                equal
            };
            let share = share.clamp(0.1, 0.9);
            rest = Lay::Split {
                across,
                share,
                first: Box::new(first),
                second: Box::new(rest),
            };
        }
        return Ok(rest);
    }

    let pane = value.get("pane");
    let surfaces = pane
        .and_then(|pane| pane.get("surfaces"))
        .and_then(Value::as_array);
    match surfaces {
        Some(list) if !list.is_empty() => Ok(Lay::Pane(
            list.iter().map(parse_surface).collect::<Result<_, _>>()?,
        )),
        Some(_) => Err("a pane with no surfaces".into()),
        None => Ok(Lay::Pane(vec![parse_surface(value)?])),
    }
}

fn parse_command(value: &Value) -> Result<(Command, Option<String>), String> {
    let name = text_of(value, "name").filter(|name| !name.trim().is_empty());
    let name = name.ok_or("a command with no name")?;
    let key = text_of(value, "key");

    let task = if let Some(workspace) = value.get("workspace") {
        let layout = match workspace.get("layout") {
            Some(layout) => parse_lay(layout)?,
            None => Lay::Pane(vec![parse_surface(&serde_json::json!({}))?]),
        };
        Task::Workspace(Preset {
            name: text_of(workspace, "name").or_else(|| Some(name.clone())),
            cwd: text_of(workspace, "cwd"),
            layout,
        })
    } else if let Some(line) = text_of(value, "command") {
        Task::Type(line)
    } else {
        return Err(format!("{name}: it needs a \"workspace\" or a \"command\""));
    };
    Ok((Command { name, task }, key))
}

/// An action's name in the "keys" section: its palette title in lowercase, with dashes.
pub fn action_id(title: &str) -> String {
    let words: Vec<String> = title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect();
    words.join("-")
}

/// Every key as the file wrote it, one keystroke after another (more than one is a chord),
/// in gpui's own spelling ("ctrl-shift-p"), made the same way the window spells a press.
fn parse_sequence(text: &str) -> Result<Vec<String>, String> {
    let parts: Vec<_> = text.split_whitespace().collect();
    if parts.is_empty() {
        return Err("an empty key".into());
    }
    parts
        .iter()
        .map(|part| {
            gpui::Keystroke::parse(part)
                .map(|keystroke| keystroke.unparse())
                .map_err(|_| format!("{part} is not a key (write it like ctrl-shift-p)"))
        })
        .collect()
}

/// The keys the file gave: each one, one keystroke or a chord, and the action it runs.
/// `freed` holds the actions whose own keys the file replaced or removed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Keymap {
    pub bound: Vec<(Vec<String>, crate::Shortcut)>,
    pub freed: Vec<crate::Shortcut>,
}

fn parse_keys(all: &Value, commands: &[(usize, String)], problems: &mut Vec<String>) -> Keymap {
    let mut map = Keymap::default();
    let bind = |keys: &Value,
                action: crate::Shortcut,
                map: &mut Keymap,
                who: &str,
                problems: &mut Vec<String>| {
        let list: Vec<&Value> = match keys {
            Value::Array(list) => list.iter().collect(),
            single => vec![single],
        };
        for key in list
            .into_iter()
            .filter_map(Value::as_str)
            .filter(|key| !key.is_empty())
        {
            match parse_sequence(key) {
                Ok(sequence) => map.bound.push((sequence, action)),
                Err(err) => problems.push(format!("{who}: {err}")),
            }
        }
    };

    if let Some(section) = all.get("keys").and_then(Value::as_object) {
        for (name, keys) in section {
            let found = crate::ACTIONS.iter().find(|(action, title, _)| {
                !matches!(action, crate::Shortcut::Browser(_)) && action_id(title) == *name
            });
            match found {
                Some(&(action, _, _)) => {
                    map.freed.push(action);
                    bind(keys, action, &mut map, name, problems);
                }
                None => problems.push(format!("keys: no action named {name}")),
            }
        }
    }

    // A base keymap (app.baseKeymap) gives keys to the actions the file's own "keys" left
    // alone; the file's keys win.
    let preset = all["app"]["baseKeymap"].as_str().unwrap_or("default");
    for (name, keys) in crate::comforts::keymap_preset(preset) {
        let found = crate::ACTIONS
            .iter()
            .find(|(_, title, _)| action_id(title) == *name);
        let Some(&(action, _, _)) = found else {
            continue;
        };
        if map.freed.contains(&action) {
            continue;
        }
        map.freed.push(action);
        bind(
            &Value::String((*keys).to_string()),
            action,
            &mut map,
            name,
            problems,
        );
    }

    for (index, key) in commands {
        bind(
            &Value::String(key.clone()),
            crate::Shortcut::Custom(*index),
            &mut map,
            key,
            problems,
        );
    }
    map
}

/// What the file says about themes: colors by role, over the dark colors the window is
/// drawn in. The window asks `remap` for each color it draws.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Theme {
    pub colors: Vec<(u32, u32)>,
}

/// The roles, with their dark color (what the window is drawn in) and their light color.
const ROLES: &[(&str, u32, u32)] = &[
    ("background", 0x0d1117, 0xffffff),
    ("panel", 0x161b22, 0xf6f8fa),
    ("raised", 0x21262d, 0xeaeef2),
    ("border", 0x30363d, 0xd0d7de),
    ("faint", 0x484f58, 0xafb8c1),
    ("dim", 0x6e7681, 0x8c959f),
    ("muted", 0x8b949e, 0x57606a),
    ("text", 0xe6edf3, 0x1f2328),
    ("accent", 0x388bfd, 0x0969da),
    ("ring", 0x58a6ff, 0x218bff),
    ("selected", 0x264f78, 0xb6e3ff),
];

/// The theme the file asks for: the appearance section's mode when it has one (system asks
/// Windows), else the theme section's own base.
fn base_of(all: &Value) -> String {
    let base = match &all["theme"] {
        Value::String(base) => base.as_str(),
        Value::Object(map) => map.get("base").and_then(Value::as_str).unwrap_or("dark"),
        _ => "dark",
    };
    let mode = all["appearance"]["mode"].as_str().unwrap_or_default();
    let system = (mode == "system")
        .then(crate::comforts::system_is_light)
        .flatten();
    crate::comforts::theme_base(mode, system, base).to_string()
}

fn parse_theme(all: &Value, problems: &mut Vec<String>) -> Theme {
    let custom = all["theme"].get("colors");
    let base = base_of(all);
    let base = base.as_str();

    let mut theme = Theme::default();
    match base {
        "dark" => {}
        "light" => {
            theme.colors = ROLES
                .iter()
                .map(|&(_, dark, light)| (dark, light))
                .collect()
        }
        other => problems.push(format!("theme: {other} is not a theme (use dark or light)")),
    }

    // The accent color of the appearance section recolors the accent role.
    let accent = all["appearance"]["accent"].as_str();
    let accent = accent.and_then(|text| u32::from_str_radix(text.trim_start_matches('#'), 16).ok());
    if let Some(accent) = accent {
        let dark = ROLES
            .iter()
            .find(|row| row.0 == "accent")
            .map_or(0x388bfd, |row| row.1);
        theme.colors.retain(|row| row.0 != dark);
        theme.colors.push((dark, accent));
    }

    for (role, color) in custom.and_then(Value::as_object).into_iter().flatten() {
        let hex = color
            .as_str()
            .and_then(|text| u32::from_str_radix(text.trim_start_matches('#'), 16).ok());
        let dark = ROLES.iter().find(|row| row.0 == role).map(|row| row.1);
        match (dark, hex) {
            (Some(dark), Some(hex)) => {
                theme.colors.retain(|row| row.0 != dark);
                theme.colors.push((dark, hex));
            }
            _ => problems.push(format!(
                "theme: {role}: {color} is not a role and a #rrggbb color"
            )),
        }
    }
    theme
}

/// Everything read from the settings file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Loaded {
    pub keys: Keymap,
    pub commands: Vec<Command>,
    pub theme: Theme,
    pub panes: crate::panes::PaneSettings,
    pub browser: crate::browsercfg::BrowserSettings,
    pub problems: Vec<String>,
}

impl Loaded {
    pub fn from_text(text: &str) -> Loaded {
        let mut loaded = Loaded::default();
        if text.trim().is_empty() {
            return loaded;
        }
        let all = match config::read_json(text) {
            Ok(all) => all,
            Err(err) => {
                loaded.problems.push(format!("aiconsole.json: {err}"));
                return loaded;
            }
        };

        let mut keys = Vec::new();
        let list = all.get("commands").and_then(Value::as_array);
        for value in list.into_iter().flatten() {
            match parse_command(value) {
                Ok((command, key)) => {
                    if let Some(key) = key {
                        keys.push((loaded.commands.len(), key));
                    }
                    loaded.commands.push(command);
                }
                Err(err) => loaded.problems.push(format!("commands: {err}")),
            }
        }

        let mut problems = Vec::new();
        loaded.keys = parse_keys(&all, &keys, &mut problems);
        loaded.theme = parse_theme(&all, &mut problems);
        loaded.panes = crate::panes::parse(&all, &mut problems);
        loaded.browser = crate::browsercfg::parse(&all, &mut problems);
        loaded.problems.extend(problems);
        loaded
    }
}

// 21.3 The settings in use

static LIVE: RwLock<Loaded> = RwLock::new(Loaded {
    keys: Keymap {
        bound: Vec::new(),
        freed: Vec::new(),
    },
    commands: Vec::new(),
    theme: Theme { colors: Vec::new() },
    panes: crate::panes::PaneSettings::DEFAULT,
    browser: crate::browsercfg::BrowserSettings::new(),
    problems: Vec::new(),
});

/// Read the file again. Gives the problems it found, for the window to show.
pub fn reload() -> Vec<String> {
    let text = std::fs::read_to_string(crate::settings_file()).unwrap_or_default();
    let loaded = Loaded::from_text(&text);
    let problems = loaded.problems.clone();
    *LIVE.write().unwrap() = loaded;
    problems
}

/// The pane and tab settings in use (see panes.rs).
pub fn panes() -> crate::panes::PaneSettings {
    LIVE.read().unwrap().panes
}

/// The browser settings in use (see browsercfg.rs).
pub fn browser() -> crate::browsercfg::BrowserSettings {
    LIVE.read().unwrap().browser.clone()
}

/// Whether the settings file's theme is the light one.
pub fn theme_is_light() -> bool {
    let text = std::fs::read_to_string(crate::settings_file()).unwrap_or_default();
    let all = config::read_json(&text).unwrap_or_default();
    base_of(&all) == "light"
}

/// A color as the theme draws it: the dark color the window is written in, or its themed twin.
pub fn remap(color: u32) -> u32 {
    let live = LIVE.read().unwrap();
    live.theme
        .colors
        .iter()
        .find(|row| row.0 == color)
        .map_or(color, |row| row.1)
}

/// What a sequence of keys is, among the keys the file gave.
#[derive(Debug, PartialEq)]
pub enum Found {
    Action(crate::Shortcut),
    /// The start of a chord: more keys to come.
    Chord,
    Nothing,
}

pub fn lookup_in(map: &Keymap, keys: &[String]) -> Found {
    if let Some((_, action)) = map.bound.iter().find(|(sequence, _)| sequence == keys) {
        return Found::Action(*action);
    }
    let longer = |(sequence, _): &&(Vec<String>, _)| {
        sequence.len() > keys.len() && sequence.starts_with(keys)
    };
    if map.bound.iter().any(|row| longer(&row)) {
        Found::Chord
    } else {
        Found::Nothing
    }
}

pub fn lookup(keys: &[String]) -> Found {
    lookup_in(&LIVE.read().unwrap().keys, keys)
}

/// Whether the file took this action's own keys away.
pub fn is_freed(action: crate::Shortcut) -> bool {
    LIVE.read().unwrap().keys.freed.contains(&action)
}

/// The keys an action has now, as the palette shows them: the file's, or the default.
pub fn hint(action: crate::Shortcut, default: &str) -> String {
    let live = LIVE.read().unwrap();
    if !live.keys.freed.contains(&action) && !matches!(action, crate::Shortcut::Custom(_)) {
        return default.to_string();
    }
    let own: Vec<String> = live
        .keys
        .bound
        .iter()
        .filter(|(_, bound)| *bound == action)
        .map(|(sequence, _)| sequence.join(" "))
        .collect();
    own.join(", ")
}

pub fn commands() -> Vec<Command> {
    LIVE.read().unwrap().commands.clone()
}

pub fn command(index: usize) -> Option<Command> {
    LIVE.read().unwrap().commands.get(index).cloned()
}

// 21.4 Opening a preset

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::{AiConsole, Layout, Node, TOOLS, Tool, Workspace};
use gpui::Context;

/// The pane ids of a layout, one per pane in order, as a split tree. A pane that could not
/// start (None) is left out, and its split gives all its room to the other part.
fn to_node(lay: &Lay, ids: &mut impl Iterator<Item = Option<u64>>) -> Option<Node> {
    match lay {
        Lay::Pane(_) => ids.next().flatten().map(Node::Pane),
        Lay::Split {
            across,
            share,
            first,
            second,
        } => {
            let (first, second) = (to_node(first, ids), to_node(second, ids));
            match (first, second) {
                (Some(first), Some(second)) => Some(Node::Split {
                    across: *across,
                    share: *share,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (only, None) | (None, only) => only,
            }
        }
    }
}

/// The panes of a layout, left to right and top to bottom.
fn panes_of(lay: &Lay) -> Vec<&Vec<Surface>> {
    match lay {
        Lay::Pane(surfaces) => vec![surfaces],
        Lay::Split { first, second, .. } => [panes_of(first), panes_of(second)].concat(),
    }
}

/// A folder as the file writes it: "~" is home, and a relative one starts in `base`.
fn resolve(text: &str, base: &Path) -> PathBuf {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix('~') {
        return crate::home_folder().join(rest.trim_start_matches(['\\', '/']));
    }
    let path = PathBuf::from(text);
    if path.is_absolute() {
        path
    } else {
        base.join(path)
    }
}

/// The tool and the model's own spelling for a name from the file ("opus", "gpt-6-sol").
/// With no name, the tool's first model, as its list starts.
fn tool_and_model(kind: Kind, name: Option<&str>) -> Option<(Tool, &'static str)> {
    let tools: Vec<Tool> = match kind {
        Kind::Claude => vec![TOOLS[0]],
        Kind::Codex => vec![TOOLS[1]],
        Kind::Terminal => return None,
    };
    let tool = tools[0];
    match name {
        None => tool.models.first().map(|model| (tool, *model)),
        Some(name) => tool
            .models
            .iter()
            .find(|model| model.eq_ignore_ascii_case(name))
            .map(|model| (tool, *model)),
    }
}

impl AiConsole {
    /// Run custom command number `index` (a palette row or its key).
    pub fn run_custom(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(command) = command(index) {
            self.run_command(command, cx);
        }
    }

    /// Run a command: from the settings file, or from a project's file once it is trusted.
    pub fn run_command(&mut self, command: Command, cx: &mut Context<Self>) {
        match command.task {
            Task::Workspace(preset) => {
                if let Err(problem) = self.open_preset(&preset, cx) {
                    self.problem = Some(format!("{}: {problem}", command.name).into());
                }
            }
            Task::Type(line) => {
                let focused = self.focused;
                if let Some(chat) = self.chats.iter_mut().find(|chat| Some(chat.id) == focused) {
                    let _ = chat.hidden.writer.write_all(format!("{line}\r").as_bytes());
                }
            }
        }
    }

    /// Start one tab: a chat or a terminal. Gives its id, or None when it could not start
    /// (the window's problem line says why).
    fn open_surface(
        &mut self,
        surface: &Surface,
        base: &Path,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let folder = match &surface.cwd {
            Some(cwd) => resolve(cwd, base),
            None => base.to_path_buf(),
        };
        let id = self.next_id;

        match surface.kind {
            Kind::Terminal => {
                let (words, label) = crate::shell_command();
                let name = crate::folder_name(&folder).into();
                if let Some(chat) = self.open_box(&words, &folder, name, label, None, cx) {
                    chat.shown = true;
                    if let Some(line) = &surface.command {
                        let _ = chat.hidden.writer.write_all(format!("{line}\r").as_bytes());
                    }
                }
            }
            kind => {
                let Some((tool, model)) = tool_and_model(kind, surface.model.as_deref()) else {
                    let name = surface.model.as_deref().unwrap_or_default();
                    self.opening_tab = None;
                    self.problem = Some(format!("unknown model: {name}").into());
                    return None;
                };
                self.start_chat(folder, tool, model, cx);
            }
        }

        if self.next_id == id {
            return None;
        }
        let chat = self.chats.iter_mut().find(|chat| chat.id == id);
        if let (Some(name), Some(chat)) = (&surface.name, chat) {
            chat.renamed = Some(name.clone().into());
        }
        Some(id)
    }

    /// Open a preset as a new workspace on screen: every pane, its tabs, and the splits.
    fn open_preset(&mut self, preset: &Preset, cx: &mut Context<Self>) -> Result<(), String> {
        let current = self.workspaces[self.active].folder.clone();
        let base = match &preset.cwd {
            Some(cwd) => resolve(cwd, &current),
            None => current,
        };

        let id = self.next_id;
        self.next_id += 1;
        let index = self.add_workspace(Workspace::new(id, base.clone()));
        self.switch_to(index);
        self.problem = None;

        // First each pane's first tab, which tiles itself, then the layout over them.
        let panes = panes_of(&preset.layout);
        let firsts: Vec<Option<u64>> = panes
            .iter()
            .map(|surfaces| self.open_surface(&surfaces[0], &base, cx))
            .collect();

        let tree = to_node(&preset.layout, &mut firsts.iter().copied());
        let Some(tree) = tree else {
            let why = self.problem.as_ref().map(ToString::to_string);
            self.close_workspace(index, cx);
            return Err(why.unwrap_or_else(|| "nothing could start".into()));
        };
        let workspace = &mut self.workspaces[index];
        workspace.name = preset.name.clone().map(Into::into);
        if tree.panes().len() > 1 {
            workspace.layout = Layout::Splits(tree);
        }

        // The other tabs of each pane, then the first one back in front.
        let mut focus = None;
        for (surfaces, first) in panes.iter().zip(&firsts) {
            let Some(first) = *first else { continue };
            for surface in &surfaces[1..] {
                self.opening_tab = Some(first);
                self.open_surface(surface, &base, cx);
            }
            self.workspaces[index].show_tab(first);
            if surfaces.iter().any(|surface| surface.focus) {
                focus = Some(first);
            }
        }
        self.opening_tab = None;

        let first = firsts.iter().flatten().next().copied();
        self.focused = focus.or(first);
        Ok(())
    }

    /// Open the settings file in the person's editor ("app": {"editor": "code"}, else
    /// Notepad). A file that doesn't exist yet starts with a short commented guide.
    pub fn open_settings_file(&mut self) {
        let file = crate::settings_file();
        if !file.exists() {
            if let Some(folder) = file.parent() {
                let _ = std::fs::create_dir_all(folder);
            }
            let _ = std::fs::write(&file, TEMPLATE);
        }

        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let editor = config::read_json(&text)
            .ok()
            .and_then(|all| all["app"]["editor"].as_str().map(str::to_string))
            .unwrap_or_else(|| "notepad".into());

        let mut command = std::process::Command::new(&editor);
        command.arg(&file);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        if let Err(err) = command.spawn() {
            self.problem = Some(format!("Could not start {editor}: {err}").into());
        }
    }
}

const TEMPLATE: &str = r#"// AIConsole settings. Comments like this one are kept when the app saves a change.
// Save the file and the app reads it again within a couple of seconds (or press Ctrl+Shift+,).
{
  // "theme": "light",
  // "keys": {
  //   // An action is its palette name in lowercase with dashes. A key with a space is a chord.
  //   "split-right": "ctrl-alt-d",
  //   "command-palette": ["ctrl-shift-p", "ctrl-k ctrl-p"],
  //   "bigger-font": ""
  // },
  // "commands": [
  //   { "name": "Morning set", "key": "ctrl-alt-m", "workspace": { "name": "Morning", "cwd": "~\\work",
  //       "layout": { "direction": "horizontal", "split": 0.6, "children": [
  //         { "pane": { "surfaces": [ { "type": "claude", "model": "opus", "focus": true } ] } },
  //         { "direction": "vertical", "children": [
  //           { "pane": { "surfaces": [ { "type": "terminal", "command": "git status" } ] } },
  //           { "pane": { "surfaces": [ { "type": "codex", "model": "gpt-6-sol" } ] } } ] } ] } } },
  //   { "name": "Git status", "command": "git status" }
  // ],
  // "app": { "editor": "code" }
}
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Shortcut;
    use serde_json::json;

    const FILE: &str = "// my settings\n{\n  // sound\n  \"notifications\": {\n    \"command\": \"x\", // keep\n    \"sound\": \"default\",\n  },\n  \"app\": {}\n}\n";

    #[test]
    fn a_change_keeps_comments_and_layout() {
        let out = set_in_text(FILE, "notifications", "sound", &json!("none")).unwrap();
        assert_eq!(out, FILE.replace("\"default\"", "\"none\""));
        assert_eq!(
            config::read_json(&out).unwrap()["notifications"]["sound"],
            "none"
        );
    }

    #[test]
    fn a_new_key_goes_into_its_section_and_a_new_section_into_the_file() {
        let out = set_in_text(FILE, "notifications", "agentIdleReminder", &json!(false)).unwrap();
        let read = config::read_json(&out).unwrap();
        assert_eq!(read["notifications"]["agentIdleReminder"], false);
        assert_eq!(read["notifications"]["command"], "x");
        assert!(
            out.contains("// keep") && out.contains("// my settings"),
            "{out}"
        );

        let out = set_in_text(FILE, "ui", "theme", &json!("light")).unwrap();
        assert_eq!(config::read_json(&out).unwrap()["ui"]["theme"], "light");
        assert!(out.contains("// sound"), "{out}");

        let out = set_in_text("{}", "a", "b", &json!(1)).unwrap();
        assert_eq!(config::read_json(&out).unwrap()["a"]["b"], 1);
        let out = set_in_text("{ \"a\": {} }", "a", "b", &json!(1)).unwrap();
        assert_eq!(config::read_json(&out).unwrap()["a"]["b"], 1);
    }

    #[test]
    fn a_file_with_a_mistake_is_left_alone() {
        assert!(set_in_text("{ \"a\": ", "a", "b", &json!(1)).is_err());
        assert!(set_in_text("[1]", "a", "b", &json!(1)).is_err());
        let fresh = set_in_text("  \n", "a", "b", &json!(1)).unwrap();
        assert_eq!(config::read_json(&fresh).unwrap()["a"]["b"], 1);
    }

    #[test]
    fn keys_rebind_free_and_chord() {
        let all = json!({"keys": {
            "split-right": "ctrl-alt-d",
            "bigger-font": "",
            "command-palette": ["ctrl-shift-p", "ctrl-k ctrl-p"],
            "no-such": "ctrl-x",
            "zoom-or-unzoom-pane": "nonsense-key-",
        }});
        let mut problems = Vec::new();
        let map = parse_keys(&all, &[], &mut problems);
        let key = |text: &str| vec![gpui::Keystroke::parse(text).unwrap().unparse()];

        assert_eq!(
            lookup_in(&map, &key("ctrl-alt-d")),
            Found::Action(Shortcut::SplitRight)
        );
        assert!(map.freed.contains(&Shortcut::SplitRight));
        assert!(map.freed.contains(&Shortcut::ZoomIn));
        assert_eq!(lookup_in(&map, &key("ctrl-shift-d")), Found::Nothing);

        let chord = [key("ctrl-k"), key("ctrl-p")].concat();
        assert_eq!(lookup_in(&map, &key("ctrl-k")), Found::Chord);
        assert_eq!(lookup_in(&map, &chord), Found::Action(Shortcut::Palette));
        assert_eq!(problems.len(), 2, "{problems:?}");
    }

    #[test]
    fn a_command_gets_its_key() {
        let loaded = Loaded::from_text(
            r#"{ "commands": [ { "name": "Status", "command": "git status", "key": "ctrl-alt-g" } ] }"#,
        );
        assert!(loaded.problems.is_empty(), "{:?}", loaded.problems);
        let key = vec![gpui::Keystroke::parse("ctrl-alt-g").unwrap().unparse()];
        assert_eq!(
            lookup_in(&loaded.keys, &key),
            Found::Action(Shortcut::Custom(0))
        );
        assert_eq!(loaded.commands[0].task, Task::Type("git status".into()));
    }

    #[test]
    fn a_preset_reads_into_a_layout_tree() {
        let loaded = Loaded::from_text(
            r#"{ "commands": [ { "name": "Daily", "workspace": { "cwd": "~", "layout": {
                "direction": "horizontal", "split": 0.7, "children": [
                  { "pane": { "surfaces": [ { "type": "claude", "model": "opus" },
                                            { "type": "terminal" } ] } },
                  { "direction": "vertical", "children": [
                      { "type": "terminal", "command": "git status" },
                      { "type": "codex" },
                      { "type": "terminal" } ] } ] } } } ] }"#,
        );
        assert!(loaded.problems.is_empty(), "{:?}", loaded.problems);
        let Task::Workspace(preset) = &loaded.commands[0].task else {
            panic!()
        };
        assert_eq!(preset.name.as_deref(), Some("Daily"));

        let panes = panes_of(&preset.layout);
        assert_eq!(panes.len(), 4);
        assert_eq!(panes[0].len(), 2);

        // Three children fold into two splits sharing equally; every pane lands in the tree.
        let mut ids = [Some(1), Some(2), Some(3), Some(4)].into_iter();
        let tree = to_node(&preset.layout, &mut ids).unwrap();
        assert_eq!(tree.panes(), vec![1, 2, 3, 4]);
        let Node::Split {
            across,
            share,
            second,
            ..
        } = &tree
        else {
            panic!()
        };
        assert!(*across && (*share - 0.7).abs() < 1e-6);
        let Node::Split { across, share, .. } = &**second else {
            panic!()
        };
        assert!(!*across && (*share - 1. / 3.).abs() < 1e-6);

        // A pane that could not start leaves its sibling the room.
        let mut ids = [Some(1), None, Some(3), Some(4)].into_iter();
        assert_eq!(
            to_node(&preset.layout, &mut ids).unwrap().panes(),
            vec![1, 3, 4]
        );
    }

    #[test]
    fn bad_commands_are_reported_and_the_rest_load() {
        let loaded = Loaded::from_text(
            r#"{ "commands": [ { "name": "no task" }, { "command": "x" },
                               { "name": "ok", "command": "x" } ] }"#,
        );
        assert_eq!(loaded.commands.len(), 1);
        assert_eq!(loaded.problems.len(), 2);
    }

    #[test]
    fn the_light_theme_swaps_the_dark_colors_and_custom_colors_win() {
        let all = json!({"theme": {"base": "light", "colors": {"panel": "#abcdef"}}});
        let theme = parse_theme(&all, &mut Vec::new());
        let swap = |color: u32| {
            theme
                .colors
                .iter()
                .find(|row| row.0 == color)
                .map_or(color, |row| row.1)
        };
        assert_eq!(swap(0x0d1117), 0xffffff);
        assert_eq!(swap(0x161b22), 0xabcdef);
        assert_eq!(swap(0x123456), 0x123456);

        let dark = parse_theme(&json!({"theme": "dark"}), &mut Vec::new());
        assert!(dark.colors.is_empty());
        let mut problems = Vec::new();
        parse_theme(&json!({"theme": "purple"}), &mut problems);
        assert_eq!(problems.len(), 1);
    }

    #[test]
    fn action_names_are_the_palette_titles() {
        assert_eq!(action_id("Split right"), "split-right");
        assert_eq!(
            action_id("Clear screen and scrollback"),
            "clear-screen-and-scrollback"
        );
        assert_eq!(action_id("Tab 1"), "tab-1");
    }
}
