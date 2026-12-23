// 40. Custom sidebars (customside.rs)
//
// cmux lets a sidebar be a file: %APPDATA%\AIConsole\sidebars\NAME.json here, the declarative
// kind (cmux also runs scripts, which AIConsole does not). A file lists lines to show in the
// sidebar in place of the workspace list:
//
//   {"title": "Agents board", "items": [
//     {"text": "AGENTS"},
//     {"each": "chats", "row": "{status}  {name}  {last}"},
//     {"button": "+ Terminal", "run": "new-terminal"}
//   ]}
//
// A "text" line shows as it is. An "each" line is one row for every workspace (fields index,
// title, folder, panes, active, unread) or every chat (name, status, last, model, workspace);
// {field} in its row text is replaced, and a click on a row opens that workspace or chat.
// A "button" runs one of new-terminal, new-workspace, palette, canvas, overview or tidy.
// The file is read again about once a second, so a saved change shows by itself, and an
// error in it shows as one red line in the sidebar. Which sidebar is on is kept in
// sidebars\selected.txt. `aiconsole sidebar` lists, makes (from a template), validates and
// picks them, and the palette lists them as "Sidebar: NAME".

use std::path::PathBuf;
use std::time::{Duration, Instant};

use std::cell::RefCell;

use gpui::{
    Context, Div, InteractiveElement, ParentElement, StatefulInteractiveElement, Styled, div,
};
use serde_json::{Value, json};

use crate::{AiConsole, rgb, settings_folder};

/// How long a read file is trusted before it is looked at again.
const REREAD: Duration = Duration::from_secs(1);

/// The templates `aiconsole sidebar new NAME --from TEMPLATE` starts from.
pub const TEMPLATES: &[(&str, &str)] = &[
    (
        "workspaces",
        r#"{"title": "Workspaces", "items": [
  {"each": "workspaces", "row": "{active} {title}  ({panes})"},
  {"button": "+ Terminal", "run": "new-terminal"},
  {"button": "+ Workspace", "run": "new-workspace"}
]}
"#,
    ),
    (
        "agents-board",
        r#"{"title": "Agents board", "items": [
  {"text": "AGENTS"},
  {"each": "chats", "row": "{status}  {name}  {last}"},
  {"button": "Command palette", "run": "palette"}
]}
"#,
    ),
    (
        "status-board",
        r#"{"title": "Status board", "items": [
  {"text": "WORKSPACES"},
  {"each": "workspaces", "row": "{index}. {title}  {unread} unread"},
  {"text": "PANES"},
  {"each": "chats", "row": "{workspace} / {name}: {status}"}
]}
"#,
    ),
];

// 40.1 The file

/// What a button does.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Run {
    NewTerminal,
    NewWorkspace,
    Palette,
    Canvas,
    Overview,
    Tidy,
}

impl Run {
    fn named(word: &str) -> Option<Run> {
        Some(match word {
            "new-terminal" => Run::NewTerminal,
            "new-workspace" => Run::NewWorkspace,
            "palette" => Run::Palette,
            "canvas" => Run::Canvas,
            "overview" => Run::Overview,
            "tidy" => Run::Tidy,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Source {
    Workspaces,
    Chats,
}

impl Source {
    /// The fields a row of this source can show.
    fn fields(self) -> &'static [&'static str] {
        match self {
            Source::Workspaces => &["index", "title", "folder", "panes", "active", "unread"],
            Source::Chats => &["name", "status", "last", "model", "workspace"],
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum Item {
    Text(String),
    Each(Source, String),
    Button(String, Run),
}

/// A sidebar's title and lines, or the first thing wrong with the file.
pub fn parse(text: &str) -> Result<(String, Vec<Item>), String> {
    let json: Value = serde_json::from_str(text).map_err(|err| format!("not readable: {err}"))?;
    let title = json
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let list = json
        .get("items")
        .and_then(Value::as_array)
        .ok_or("it has no \"items\" list")?;

    let mut items = Vec::new();
    for (at, one) in list.iter().enumerate() {
        let wrong = |why: &str| format!("item {}: {why}", at + 1);
        let text = |key: &str| one.get(key).and_then(Value::as_str);

        if let Some(line) = text("text") {
            items.push(Item::Text(line.to_string()));
        } else if let Some(source) = text("each") {
            let source = match source {
                "workspaces" => Source::Workspaces,
                "chats" => Source::Chats,
                other => return Err(wrong(&format!("each {other} is not workspaces or chats"))),
            };
            let row = text("row").ok_or_else(|| wrong("each needs a \"row\""))?;
            if let Some(field) = unknown_field(row, source.fields()) {
                return Err(wrong(&format!("{{{field}}} is not a field of that row")));
            }
            items.push(Item::Each(source, row.to_string()));
        } else if let Some(label) = text("button") {
            let run = text("run").ok_or_else(|| wrong("a button needs a \"run\""))?;
            let run =
                Run::named(run).ok_or_else(|| wrong(&format!("{run} is not a button action")))?;
            items.push(Item::Button(label.to_string(), run));
        } else {
            return Err(wrong("it is not text, each or button"));
        }
    }
    Ok((title, items))
}

/// The first `{word}` in `row` that is not one of `known`.
fn unknown_field(row: &str, known: &[&str]) -> Option<String> {
    let mut rest = row;
    while let Some(start) = rest.find('{') {
        let after = &rest[start + 1..];
        let end = after.find('}')?;
        if !known.contains(&&after[..end]) {
            return Some(after[..end].to_string());
        }
        rest = &after[end + 1..];
    }
    None
}

// 40.2 What a line shows

/// What a click on a line does.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Click {
    Nothing,
    Workspace(u64),
    Chat(u64),
    Run(Run),
}

#[derive(Clone, PartialEq, Debug)]
pub struct Line {
    pub text: String,
    pub click: Click,
}

/// One workspace's or chat's fields, for the rows made from it.
pub struct Row {
    pub click: Click,
    pub fields: Vec<(&'static str, String)>,
}

#[derive(Default)]
pub struct Data {
    pub workspaces: Vec<Row>,
    pub chats: Vec<Row>,
}

/// `{field}` in `row` replaced by the row's values.
fn fill(row: &str, fields: &[(&'static str, String)]) -> String {
    let mut text = row.to_string();
    for (name, value) in fields {
        text = text.replace(&format!("{{{name}}}"), value);
    }
    text
}

/// The lines to show: each item as it is, and an "each" as one line for every row.
pub fn expand(items: &[Item], data: &Data) -> Vec<Line> {
    let mut lines = Vec::new();
    for item in items {
        match item {
            Item::Text(text) => lines.push(Line {
                text: text.clone(),
                click: Click::Nothing,
            }),
            Item::Button(label, run) => lines.push(Line {
                text: label.clone(),
                click: Click::Run(*run),
            }),
            Item::Each(source, row) => {
                let rows = match source {
                    Source::Workspaces => &data.workspaces,
                    Source::Chats => &data.chats,
                };
                lines.extend(rows.iter().map(|one| Line {
                    text: fill(row, &one.fields),
                    click: one.click,
                }));
            }
        }
    }
    lines
}

// 40.3 Which one is on

fn folder() -> PathBuf {
    settings_folder().join("sidebars")
}

fn file(name: &str) -> PathBuf {
    folder().join(format!("{name}.json"))
}

/// The sidebar files' names, in order.
pub fn names() -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(folder()) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            (path.extension()?.to_str()? == "json")
                .then(|| path.file_stem()?.to_str().map(String::from))?
        })
        .collect();
    names.sort_by_key(|name| name.to_lowercase());
    names
}

/// The chosen sidebar, and its file as last read.
pub struct Choice {
    name: Option<String>,
    read: RefCell<Option<(Instant, Parsed)>>,
}

type Parsed = Result<(String, Vec<Item>), String>;

impl Default for Choice {
    fn default() -> Self {
        let kept = std::fs::read_to_string(folder().join("selected.txt")).ok();
        let name = kept
            .map(|text| text.trim().to_string())
            .filter(|name| !name.is_empty());
        Choice {
            name,
            read: RefCell::new(None),
        }
    }
}

impl Choice {
    fn set(&mut self, name: Option<&str>) {
        self.name = name.map(String::from);
        *self.read.borrow_mut() = None;
        let _ = std::fs::create_dir_all(folder());
        let _ = std::fs::write(folder().join("selected.txt"), name.unwrap_or_default());
    }

    /// The lines of the chosen file, read again when it is over a second old.
    fn current(&self) -> Option<Parsed> {
        let name = self.name.clone()?;
        let mut read = self.read.borrow_mut();
        let stale = read.as_ref().is_none_or(|(at, _)| at.elapsed() > REREAD);
        if stale {
            let text =
                std::fs::read_to_string(file(&name)).map_err(|_| format!("{name}.json is gone"));
            *read = Some((Instant::now(), text.and_then(|text| parse(&text))));
        }
        read.as_ref().map(|(_, parsed)| parsed.clone())
    }
}

// 40.4 In the app

impl AiConsole {
    fn custom_data(&self) -> Data {
        let mut data = Data::default();
        for (index, workspace) in self.workspaces.iter().enumerate() {
            let unread: u32 = workspace
                .chats()
                .iter()
                .filter_map(|id| self.chats.iter().find(|chat| chat.id == *id))
                .map(|chat| chat.unread)
                .sum();
            data.workspaces.push(Row {
                click: Click::Workspace(workspace.id),
                fields: vec![
                    ("index", (index + 1).to_string()),
                    ("title", workspace.title().to_string()),
                    ("folder", crate::folder_name(&workspace.folder)),
                    ("panes", workspace.panes().len().to_string()),
                    (
                        "active",
                        if index == self.active { "▶" } else { " " }.to_string(),
                    ),
                    ("unread", unread.to_string()),
                ],
            });

            for id in workspace.chats() {
                let Some(chat) = self.chats.iter().find(|chat| chat.id == id) else {
                    continue;
                };
                data.chats.push(Row {
                    click: Click::Chat(id),
                    fields: vec![
                        ("name", chat.label().to_string()),
                        ("status", chat.status.label().to_string()),
                        ("last", chat.last.to_string()),
                        ("model", chat.model.to_string()),
                        ("workspace", workspace.title().to_string()),
                    ],
                });
            }
        }
        data
    }

    /// The sidebar's lines when a custom sidebar is on and the sidebar is open, else None so
    /// the workspace list shows.
    pub fn custom_rows(&self, cx: &mut Context<Self>) -> Option<Vec<Div>> {
        if !self.sidebar_open {
            return None;
        }
        let parsed = self.bsurf.side.current()?;

        let (title, lines) = match parsed {
            Ok((title, items)) => (title, expand(&items, &self.custom_data())),
            Err(why) => {
                let error = div()
                    .px_2()
                    .py_1()
                    .text_color(rgb(0xf85149))
                    .child(format!("Sidebar: {why}"));
                return Some(vec![error]);
            }
        };

        let head =
            (!title.is_empty()).then(|| div().px_2().py_1().text_color(rgb(0x8b949e)).child(title));
        let rows = lines.into_iter().enumerate().map(|(at, line)| {
            let click = line.click;
            let row = div()
                .id(("custom-row", at))
                .px_2()
                .py_1()
                .rounded_md()
                .overflow_hidden()
                .whitespace_nowrap()
                .child(line.text);
            let row = if click == Click::Nothing {
                row.text_color(rgb(0x8b949e))
            } else {
                row.text_color(rgb(crate::TEXT))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(0x21262d)))
                    .on_click(cx.listener(move |console, _, window, cx| {
                        console.run_click(click, cx);
                        window.focus(&console.focus);
                        cx.notify();
                    }))
            };
            div().child(row)
        });
        Some(head.into_iter().chain(rows).collect())
    }

    fn run_click(&mut self, click: Click, cx: &mut Context<Self>) {
        match click {
            Click::Nothing => {}
            Click::Workspace(id) => {
                if let Some(index) = self.workspace_index(id) {
                    self.switch_to(index);
                }
            }
            Click::Chat(id) => self.focus_chat(id),
            Click::Run(Run::NewTerminal) => self.open_terminal(None, cx),
            Click::Run(Run::NewWorkspace) => self.new_workspace(cx),
            Click::Run(Run::Palette) => self.toggle_palette(),
            Click::Run(Run::Canvas) => self.toggle_canvas(),
            Click::Run(Run::Overview) => self.toggle_overview(),
            Click::Run(Run::Tidy) => self.tidy_panes(),
        }
    }

    /// The palette's lines for sidebars: the workspace list, and each file.
    pub fn sidebar_entries(&self) -> Vec<(String, crate::menu::Act)> {
        let mut rows = vec![(
            "Sidebar: the workspace list".to_string(),
            crate::menu::Act::SidebarDefault,
        )];
        for (index, name) in names().into_iter().enumerate() {
            rows.push((format!("Sidebar: {name}"), crate::menu::Act::Sidebar(index)));
        }
        rows
    }

    pub fn run_sidebar(&mut self, index: Option<usize>) {
        let name = index.and_then(|index| names().into_iter().nth(index));
        self.bsurf.side.set(name.as_deref());
    }

    /// The command line's `sidebar`.
    pub fn sidebar_method(&mut self, params: &Value) -> Result<Value, String> {
        let action = crate::cli::text_param(params, "action")?;
        let name = params.get("name").and_then(Value::as_str);
        let need = || crate::layouts::clean_name(name.ok_or("which sidebar? give its name")?);

        match action {
            "templates" => {
                Ok(json!({ "templates": TEMPLATES.iter().map(|(n, _)| n).collect::<Vec<_>>() }))
            }
            "list" => Ok(json!({ "sidebars": names(), "on": self.bsurf.side.name })),
            "default" => {
                self.bsurf.side.set(None);
                Ok(json!({}))
            }
            "new" => {
                let name = need()?;
                let from = params
                    .get("from")
                    .and_then(Value::as_str)
                    .unwrap_or("workspaces");
                let text = TEMPLATES.iter().find(|(n, _)| *n == from).map(|(_, t)| *t);
                let text = text.ok_or_else(|| format!("no template {from}"))?;
                let force = params
                    .get("force")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if file(&name).exists() && !force {
                    return Err(format!(
                        "{name} is there already; add --force to replace it"
                    ));
                }
                std::fs::create_dir_all(folder()).map_err(|e| e.to_string())?;
                std::fs::write(file(&name), text).map_err(|e| e.to_string())?;
                Ok(json!({ "name": name, "path": file(&name).display().to_string() }))
            }
            "validate" => {
                let name = need()?;
                let text = std::fs::read_to_string(file(&name))
                    .map_err(|_| format!("no sidebar named {name}"))?;
                let (title, items) = parse(&text)?;
                Ok(json!({ "ok": true, "title": title, "items": items.len() }))
            }
            "select" | "open" => {
                let name = need()?;
                if !file(&name).is_file() {
                    return Err(format!("no sidebar named {name}"));
                }
                self.bsurf.side.set(Some(&name));
                Ok(json!({ "on": name }))
            }
            other => Err(format!(
                "{other} is not templates, list, new, validate, select or default"
            )),
        }
    }
}

// 40.5 Tests

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> Data {
        let workspace = |id: u64, title: &str| Row {
            click: Click::Workspace(id),
            fields: vec![("title", title.to_string()), ("panes", "2".to_string())],
        };
        Data {
            workspaces: vec![workspace(1, "Atlas"), workspace(2, "Site")],
            chats: vec![Row {
                click: Click::Chat(7),
                fields: vec![("name", "pwsh".into()), ("status", "Done".into())],
            }],
        }
    }

    #[test]
    fn a_file_becomes_lines_and_an_each_makes_a_line_per_row() {
        let text = r#"{"title": "T", "items": [
            {"text": "HEAD"},
            {"each": "workspaces", "row": "{title} ({panes})"},
            {"each": "chats", "row": "{status} {name}"},
            {"button": "Go", "run": "new-terminal"}]}"#;
        let (title, items) = parse(text).unwrap();
        let lines: Vec<(String, Click)> = expand(&items, &data())
            .into_iter()
            .map(|l| (l.text, l.click))
            .collect();

        assert_eq!(title, "T");
        assert_eq!(
            lines,
            vec![
                ("HEAD".to_string(), Click::Nothing),
                ("Atlas (2)".to_string(), Click::Workspace(1)),
                ("Site (2)".to_string(), Click::Workspace(2)),
                ("Done pwsh".to_string(), Click::Chat(7)),
                ("Go".to_string(), Click::Run(Run::NewTerminal)),
            ]
        );
    }

    #[test]
    fn a_bad_file_says_which_item_and_why() {
        let bad = |items: &str| parse(&format!(r#"{{"items": [{items}]}}"#)).unwrap_err();

        assert!(bad(r#"{"text": "ok"}, {"each": "pets", "row": "x"}"#).starts_with("item 2:"));
        assert!(bad(r#"{"each": "chats", "row": "{nope}"}"#).contains("{nope}"));
        assert!(bad(r#"{"button": "x", "run": "format-disk"}"#).contains("format-disk"));
        assert!(bad(r#"{"button": "x"}"#).contains("run"));
        assert!(bad(r#"{"wat": 1}"#).contains("item 1"));
        assert!(parse("{").unwrap_err().contains("not readable"));
        assert!(parse("{}").unwrap_err().contains("items"));
    }

    #[test]
    fn every_template_is_a_good_file() {
        for (name, text) in TEMPLATES {
            assert!(parse(text).is_ok(), "template {name}");
        }
    }

    // Second mutation pass.

    #[test]
    fn every_button_word_runs_its_own_action() {
        for (word, run) in [
            ("new-terminal", Run::NewTerminal),
            ("new-workspace", Run::NewWorkspace),
            ("palette", Run::Palette),
            ("canvas", Run::Canvas),
            ("overview", Run::Overview),
            ("tidy", Run::Tidy),
        ] {
            let text = format!(r#"{{"items": [{{"button": "B", "run": "{word}"}}]}}"#);
            let (_, items) = parse(&text).unwrap();
            assert_eq!(items, vec![Item::Button("B".into(), run)], "{word}");
        }
        assert!(Run::named("quit").is_none());
    }

    #[test]
    fn the_first_unknown_field_is_named_wherever_it_sits() {
        let known = ["name", "status"];
        assert_eq!(unknown_field("{name} {status}", &known), None);
        assert_eq!(unknown_field("{oops}", &known).as_deref(), Some("oops"));
        assert_eq!(
            unknown_field("{name}{oops}", &known).as_deref(),
            Some("oops")
        );
        assert_eq!(
            unknown_field("x {name} y {bad} z {worse}", &known).as_deref(),
            Some("bad")
        );
        assert_eq!(
            unknown_field("{name} and {status} and {bad}", &known).as_deref(),
            Some("bad")
        );
        assert_eq!(unknown_field("no braces {open", &known), None);
    }

    #[test]
    fn a_row_with_an_unknown_field_is_an_error_that_names_it() {
        let text = r#"{"items": [{"text": "a"}, {"each": "chats", "row": "{name} {nope}"}]}"#;
        let err = parse(text).unwrap_err();
        assert!(err.contains("item 2") && err.contains("{nope}"), "{err}");
    }

    #[test]
    fn the_sidebar_files_sit_in_the_sidebars_folder() {
        assert_eq!(file("board").file_name().unwrap(), "board.json");
        assert_eq!(file("board").parent().unwrap(), folder());
        assert_eq!(folder().file_name().unwrap(), "sidebars");
    }
}
