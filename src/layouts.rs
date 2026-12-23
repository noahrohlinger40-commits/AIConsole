// 39. Layout templates (layouts.rs)
//
// cmux saves a workspace's layout as a template and starts new workspaces from it. Here a
// layout is the workspace's panes and splits with everything that was running left out: each
// pane keeps its kind (terminal, Claude, Codex, browser with its address), and loses its
// scrollback, agent session, titles and folder, so a pane started from it begins fresh in the
// folder of the workspace that picks it. Files are %APPDATA%\AIConsole\layouts\NAME.json, in
// the same text as a saved workspace in session.json.
//
// Ctrl+Alt+Shift+L asks for a name and saves the workspace on screen (the same name replaces
// the file). Ctrl+Alt+L, or the palette's "Layout: NAME" lines, starts a layout as a new
// workspace; an empty workspace takes it in place. On the command line:
//   aiconsole save-layout NAME        aiconsole select-layout NAME        aiconsole layouts

use std::path::{Path, PathBuf};

use gpui::Context;
use serde_json::{Value, json};

use crate::session::{
    Kind, LayoutSave, NodeSave, PaneSave, TabsSave, WorkspaceSave, workspace_from_json,
    workspace_to_json,
};
use crate::{AiConsole, home_folder, settings_folder};

/// The most characters in a layout's name.
const NAME_MAX: usize = 40;

// 39.1 Making a template

/// The name as it will be used in a file name, or why it can't be: letters, digits, spaces,
/// dashes and underscores only.
pub fn clean_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("give the layout a name".into());
    }
    if name.chars().count() > NAME_MAX {
        return Err(format!("a name is at most {NAME_MAX} letters"));
    }
    let fine = |c: char| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_');
    if !name.chars().all(fine) {
        return Err("use only letters, digits, spaces, - and _ in a name".into());
    }

    // Windows treats CON.json and its like as devices, not files.
    let stem = name.to_lowercase();
    let device = ["con", "prn", "aux", "nul"].contains(&stem.as_str())
        || ["com", "lpt"].iter().any(|p| {
            stem.strip_prefix(p)
                .is_some_and(|n| n.len() == 1 && n != "0")
        });
    if device {
        return Err(format!("{name} is a name Windows keeps for itself"));
    }
    Ok(name.to_string())
}

/// One pane's start-over form: what runs, and nothing it did.
fn fresh(tab: &PaneSave) -> Option<PaneSave> {
    // A preview or a diff is of one file or folder; a template can't hold those.
    let kind = match tab.kind {
        Kind::Preview | Kind::Diff => return None,
        other => other,
    };
    Some(PaneSave {
        kind,
        model: tab.model.clone(),
        folder: String::new(),
        name: String::new(),
        agent: None,
        scrollback: None,
        title: None,
        renamed: None,
        url: tab.url.clone(),
        resume: Vec::new(),
    })
}

fn fresh_tabs(pane: &TabsSave) -> Option<TabsSave> {
    let tabs: Vec<PaneSave> = pane.tabs.iter().filter_map(fresh).collect();
    let shown = pane.tabs.iter().take(pane.shown).filter_map(fresh).count();
    let shown = shown.min(tabs.len().checked_sub(1)?);
    Some(TabsSave { tabs, shown })
}

/// A split with one side gone becomes the other side.
fn fresh_node(node: &NodeSave) -> Option<NodeSave> {
    match node {
        NodeSave::Pane(pane) => fresh_tabs(pane).map(NodeSave::Pane),
        NodeSave::Split {
            across,
            share,
            first,
            second,
        } => match (fresh_node(first), fresh_node(second)) {
            (Some(first), Some(second)) => Some(NodeSave::Split {
                across: *across,
                share: *share,
                first: Box::new(first),
                second: Box::new(second),
            }),
            (one, other) => one.or(other),
        },
    }
}

/// The template of a saved workspace. None when nothing in it can be a template.
pub fn template_of(save: &WorkspaceSave) -> Option<WorkspaceSave> {
    let layout = match &save.layout {
        LayoutSave::Grid(panes) => {
            let panes: Vec<TabsSave> = panes.iter().filter_map(fresh_tabs).collect();
            (!panes.is_empty()).then_some(LayoutSave::Grid(panes))?
        }
        LayoutSave::Splits(node) => LayoutSave::Splits(fresh_node(node)?),
    };

    Some(WorkspaceSave {
        name: None,
        folder: String::new(),
        remote: Vec::new(),
        layout,
        zoomed: None,
        focused: None,
        zoom: 0.,
        look: crate::RowLook::default(),
        group: None,
    })
}

// 39.2 The files

fn folder() -> PathBuf {
    settings_folder().join("layouts")
}

fn file(name: &str) -> PathBuf {
    json_file(&folder(), name)
}

/// The path of `name.json` in a folder.
pub(crate) fn json_file(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.json"))
}

/// The saved layouts' names, in order.
pub fn names() -> Vec<String> {
    json_names(&folder())
}

/// The names of the `.json` files in a folder, sorted without regard to case.
pub(crate) fn json_names(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let named = path.extension()?.to_str()? == "json";
            named.then(|| path.file_stem()?.to_str().map(String::from))?
        })
        .collect();
    names.sort_by_key(|name| name.to_lowercase());
    names
}

fn write(name: &str, template: &WorkspaceSave) -> Result<(), String> {
    std::fs::create_dir_all(folder()).map_err(|err| format!("could not make the folder: {err}"))?;
    let text = serde_json::to_string_pretty(&workspace_to_json(template)).unwrap_or_default();
    std::fs::write(file(name), text).map_err(|err| format!("could not save it: {err}"))
}

/// A saved layout, with its name checked first so no name can reach another folder.
pub fn read(name: &str) -> Result<WorkspaceSave, String> {
    let name = clean_name(name)?;
    let text =
        std::fs::read_to_string(file(&name)).map_err(|_| format!("no layout named {name}"))?;
    let json: Value =
        serde_json::from_str(&text).map_err(|err| format!("{name} is not readable: {err}"))?;
    workspace_from_json(&json).ok_or_else(|| format!("{name} holds no layout"))
}

// 39.3 In the app

impl AiConsole {
    /// Save the workspace on screen as a layout. Gives the name it was saved under.
    pub fn save_layout(&mut self, name: &str) -> Result<String, String> {
        let name = clean_name(name)?;
        let workspace = &self.workspaces[self.active];
        let saved = self.workspace_save(workspace, true);
        let template = template_of(&saved).ok_or("this workspace has no panes to save")?;

        write(&name, &template)?;
        Ok(name)
    }

    /// Start a saved layout as a workspace, in the folder of the one on screen. An empty
    /// workspace takes it in place of itself.
    pub fn select_layout(&mut self, name: &str, cx: &mut Context<Self>) -> Result<(), String> {
        let mut saved = read(name)?;
        let here = self.workspaces[self.active].folder.clone();
        saved.folder = if here.is_dir() {
            here.display().to_string()
        } else {
            home_folder().display().to_string()
        };

        let blank = self.workspaces.len() == 1 && self.workspaces[0].panes().is_empty();
        self.restore_workspaces(&[saved], false, cx);
        if blank {
            self.workspaces.remove(0);
            self.active = 0;
        }
        self.focused = self.workspaces[self.active].pane_for_keys();
        self.workspaces[self.active].focused = None;
        Ok(())
    }

    /// Ask for a name, then save.
    pub fn ask_layout_name(&mut self) {
        self.bsurf.naming = Some(crate::freeform::Naming::default());
    }

    /// The palette's lines for layouts: save one, and start each saved one.
    pub fn layout_entries(&self) -> Vec<(String, crate::menu::Act)> {
        // The saved ones come first, so Ctrl+Alt+L and Enter start the first one.
        let mut rows = Vec::new();
        for (index, name) in names().into_iter().enumerate() {
            rows.push((format!("Layout: {name}"), crate::menu::Act::Layout(index)));
        }
        rows.push((
            "Layout: save this workspace as a layout".to_string(),
            crate::menu::Act::AskLayout,
        ));
        rows
    }

    /// Start the layout at this place in `names()`.
    pub fn run_layout(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(name) = names().into_iter().nth(index) else {
            return;
        };
        if let Err(why) = self.select_layout(&name, cx) {
            self.problem = Some(why.into());
        }
    }

    /// Ctrl+Alt+L: a menu of the saved layouts is the palette, filtered to them.
    pub fn open_layout_list(&mut self) {
        self.term.palette = Some(crate::palette::PaletteState {
            query: "Layout: ".into(),
            selected: 0,
        });
    }

    /// The command line's `save-layout`, `select-layout` and `layouts`.
    pub fn layout_method(
        &mut self,
        method: &str,
        params: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        match method {
            "layout.save" => {
                let name = self.save_layout(crate::cli::text_param(params, "name")?)?;
                Ok(json!({ "name": name }))
            }
            "layout.select" => {
                let name = crate::cli::text_param(params, "name")?;
                self.select_layout(name, cx)?;
                Ok(json!({ "workspace": self.workspaces[self.active].id }))
            }
            "layout.list" => Ok(json!({ "layouts": names() })),
            other => Err(format!("{other} is not a layout call")),
        }
    }
}

// 39.4 Tests

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(kind: Kind) -> PaneSave {
        PaneSave {
            kind,
            model: "pwsh".into(),
            folder: "C:\\work".into(),
            name: "Work".into(),
            agent: Some(("claude".into(), "abc-123".into())),
            scrollback: Some("secret output".into()),
            title: Some("a title".into()),
            renamed: Some("mine".into()),
            url: (kind == Kind::Browser).then(|| "https://example.com".to_string()),
            resume: vec![json!({"a": 1})],
        }
    }

    fn tabs(kind: Kind) -> TabsSave {
        TabsSave {
            tabs: vec![pane(kind)],
            shown: 0,
        }
    }

    fn workspace(layout: LayoutSave) -> WorkspaceSave {
        WorkspaceSave {
            name: Some("Old".into()),
            folder: "C:\\work".into(),
            remote: vec!["ssh".into()],
            layout,
            zoomed: Some(0),
            focused: Some(1),
            zoom: 2.,
            look: crate::RowLook::default(),
            group: Some(0),
        }
    }

    #[test]
    fn a_template_keeps_the_shape_and_the_kinds_and_forgets_what_ran() {
        let split = NodeSave::Split {
            across: true,
            share: 0.3,
            first: Box::new(NodeSave::Pane(tabs(Kind::Shell))),
            second: Box::new(NodeSave::Pane(tabs(Kind::Browser))),
        };
        let template = template_of(&workspace(LayoutSave::Splits(split))).unwrap();

        let LayoutSave::Splits(NodeSave::Split {
            share,
            first,
            second,
            ..
        }) = &template.layout
        else {
            panic!("the split is gone");
        };
        assert_eq!(*share, 0.3);
        let (NodeSave::Pane(one), NodeSave::Pane(two)) = (&**first, &**second) else {
            panic!("the panes are gone");
        };

        assert_eq!(one.tabs[0].scrollback, None);
        assert_eq!(one.tabs[0].agent, None);
        assert_eq!(one.tabs[0].folder, "");
        assert_eq!(two.tabs[0].url.as_deref(), Some("https://example.com"));
        assert_eq!(
            (
                template.name,
                template.remote.len(),
                template.zoomed,
                template.group
            ),
            (None, 0, None, None)
        );
    }

    #[test]
    fn a_preview_leaves_the_layout_and_its_split_becomes_the_other_side() {
        let split = NodeSave::Split {
            across: false,
            share: 0.5,
            first: Box::new(NodeSave::Pane(tabs(Kind::Preview))),
            second: Box::new(NodeSave::Pane(tabs(Kind::Shell))),
        };
        let template = template_of(&workspace(LayoutSave::Splits(split))).unwrap();
        assert!(matches!(
            template.layout,
            LayoutSave::Splits(NodeSave::Pane(_))
        ));

        // Nothing left to keep is no template.
        assert!(template_of(&workspace(LayoutSave::Grid(vec![tabs(Kind::Diff)]))).is_none());
    }

    #[test]
    fn a_template_survives_the_file() {
        let saved = workspace(LayoutSave::Grid(vec![
            tabs(Kind::Shell),
            tabs(Kind::Claude),
        ]));
        let template = template_of(&saved).unwrap();
        let back = workspace_from_json(&workspace_to_json(&template)).unwrap();
        assert_eq!(back, template);
    }

    #[test]
    fn names_are_plain_so_they_cannot_leave_the_folder() {
        assert_eq!(clean_name("  Dev 2_x-y "), Ok("Dev 2_x-y".to_string()));
        assert!(clean_name("").is_err());
        assert!(clean_name("..\\evil").is_err());
        assert!(clean_name("a/b").is_err());
        assert!(clean_name("con:").is_err());
        assert!(clean_name("CON").is_err() && clean_name("com3").is_err());
        assert!(clean_name("console").is_ok());
        assert!(clean_name(&"x".repeat(41)).is_err());
        assert!(read("..\\..\\x").is_err());
    }

    // Second mutation pass: the name rules at their edges.

    #[test]
    fn a_name_may_be_forty_letters_and_not_forty_one() {
        assert_eq!(clean_name(&"a".repeat(40)).unwrap().len(), 40);
        assert!(clean_name(&"a".repeat(41)).is_err());
        // Letters, not bytes: forty accented letters are fine.
        assert!(clean_name(&"\u{e9}".repeat(40)).is_ok());
    }

    #[test]
    fn only_the_real_windows_device_names_are_refused() {
        for bad in [
            "con", "CON", "Prn", "aux", "NUL", "com1", "COM9", "lpt1", "Lpt5", " com3 ",
        ] {
            assert!(clean_name(bad).is_err(), "{bad} should be refused");
        }
        for fine in [
            "com0", "lpt0", "com10", "lpt12", "comma", "console", "com", "lpt", "my con",
        ] {
            assert!(clean_name(fine).is_ok(), "{fine} should be accepted");
        }
    }

    #[test]
    fn the_layout_files_sit_in_the_layouts_folder() {
        let one = file("Work");
        assert_eq!(one.file_name().unwrap(), "Work.json");
        assert_eq!(one.parent().unwrap(), folder());
        assert_eq!(folder().file_name().unwrap(), "layouts");
    }
}
