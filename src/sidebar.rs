// 29. Workspace and sidebar features
//
// The rest of cmux's workspace list: where a new workspace goes and which folder it starts
// in, opening a folder as a workspace, rows that move up when news arrives, the sidebar's
// look (tint, font size, selection color, hidden details, branch layout), minimal mode, moving
// around the sidebar with J K H L, a clickable pull request, an SSH tag on a row, and moving
// panes between workspaces (break, join, swap, and dropping a workspace on a pane).
//
// Settings come from aiconsole.json, in two sections, and are read again with the rest of the
// file (see 15):
//   "workspaces": { "newPlacement": "afterCurrent" | "end" | "top", "inheritFolder": true,
//                   "defaultPath": "C:\\work", "reorderOn": "never" | "notification" | "activity" }
//   "sidebar": { "tint": "#161b22", "fontSize": 16, "selectionColor": "#30363d",
//                "hideDetails": false, "branchLayout": "inline" | "vertical", "minimal": false }

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use gpui::{App, Context, Div, Keystroke, MouseButton, ParentElement, Pixels, Stateful, Styled};
use gpui::{InteractiveElement, StatefulInteractiveElement, div, px};
use serde_json::{Value, json};

use crate::cli::number_param;
use crate::groups::{Line, sidebar_lines};
use crate::menu::{Act, Item};
use crate::{
    AiConsole, CLOSE_HOVER, Face, Layout, MAX_CHATS, RING, TEXT, UI, Workspace, button, config,
    ellipsized, home_folder, mid_turn, note_settings, reorder_target, rgb, settings,
};

// 29.1 Settings

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Placement {
    AfterCurrent,
    End,
    Top,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ReorderOn {
    Never,
    /// A notice that counts as unread.
    Notification,
    /// A notice, or an agent starting, finishing or asking something.
    Activity,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Settings {
    pub placement: Placement,
    pub inherit_folder: bool,
    pub default_path: Option<PathBuf>,
    pub reorder_on: ReorderOn,
    pub tint: Option<u32>,
    pub font_size: f32,
    pub selection: Option<u32>,
    pub hide_details: bool,
    pub branch_vertical: bool,
    pub minimal: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            placement: Placement::AfterCurrent,
            inherit_folder: true,
            default_path: None,
            reorder_on: ReorderOn::Notification,
            tint: None,
            font_size: UI.1,
            selection: None,
            hide_details: false,
            branch_vertical: false,
            minimal: false,
        }
    }
}

/// A color written as #rrggbb or rrggbb.
fn hex_color(value: &Value) -> Option<u32> {
    let digits = value.as_str()?.trim().trim_start_matches('#');
    (digits.len() == 6)
        .then(|| u32::from_str_radix(digits, 16).ok())
        .flatten()
}

impl Settings {
    /// What the file says; anything missing or wrong keeps its default.
    pub fn from_text(text: &str) -> Self {
        let all = config::read_json(text).unwrap_or_default();
        let (spaces, side) = (&all["workspaces"], &all["sidebar"]);
        let mut now = Self::default();

        now.placement = match spaces["newPlacement"].as_str() {
            Some("end") => Placement::End,
            Some("top") => Placement::Top,
            _ => now.placement,
        };
        now.inherit_folder = spaces["inheritFolder"]
            .as_bool()
            .unwrap_or(now.inherit_folder);
        now.default_path = spaces["defaultPath"].as_str().map(PathBuf::from);
        now.reorder_on = match spaces["reorderOn"].as_str() {
            Some("never") => ReorderOn::Never,
            Some("activity") => ReorderOn::Activity,
            Some("notification") => ReorderOn::Notification,
            _ => now.reorder_on,
        };

        now.tint = hex_color(&side["tint"]);
        now.selection = hex_color(&side["selectionColor"]);
        if let Some(size) = side["fontSize"].as_f64() {
            now.font_size = (size as f32).clamp(10., 24.);
        }
        now.hide_details = side["hideDetails"].as_bool().unwrap_or(false);
        now.branch_vertical = side["branchLayout"].as_str() == Some("vertical");
        now.minimal = side["minimal"].as_bool().unwrap_or(false);
        now
    }
}

static LIVE: RwLock<Option<Arc<Settings>>> = RwLock::new(None);

/// The settings in use. The file is read the first time, and again by `reload`.
pub fn current() -> Arc<Settings> {
    if let Some(now) = LIVE.read().unwrap().as_ref() {
        return now.clone();
    }
    reload()
}

pub fn reload() -> Arc<Settings> {
    let text = std::fs::read_to_string(crate::settings_file()).unwrap_or_default();
    let now = Arc::new(Settings::from_text(&text));
    *LIVE.write().unwrap() = Some(now.clone());
    now
}

/// The face the sidebar's names are measured and drawn in.
pub fn ui_face() -> Face {
    (UI.0, current().font_size)
}

/// The sidebar's background: the tint, or the theme's panel color.
pub fn background() -> gpui::Rgba {
    match current().tint {
        Some(tint) => gpui::rgb(tint),
        None => rgb(0x161b22),
    }
}

/// The background of a workspace's title row.
pub fn row_background(active: bool) -> gpui::Rgba {
    match (active, current().selection) {
        (true, Some(color)) => gpui::rgb(color),
        _ => rgb(crate::row_background(active)),
    }
}

// 29.2 Where a new workspace goes, and its folder

/// Where a new workspace goes among `pinned` (the flags of the others), as an index into the
/// list once it is in. It never goes above the pinned ones.
pub fn new_place(placement: Placement, active: usize, pinned: &[bool]) -> usize {
    let first_loose = pinned.iter().filter(|&&pinned| pinned).count();
    match placement {
        Placement::End => pinned.len(),
        Placement::Top => first_loose,
        Placement::AfterCurrent => (active + 1).max(first_loose).min(pinned.len()),
    }
}

/// The folder a new workspace starts in: the one on screen's when it inherits, else the
/// default path, else home. A folder that is gone is skipped.
pub fn start_folder(
    inherit: bool,
    on_screen: &std::path::Path,
    default: Option<&std::path::Path>,
    home: PathBuf,
) -> PathBuf {
    let usable = |folder: &std::path::Path| folder.is_dir().then(|| folder.to_path_buf());
    let inherited = if inherit { usable(on_screen) } else { None };
    inherited
        .or_else(|| default.and_then(usable))
        .or_else(|| usable(on_screen))
        .unwrap_or(home)
}

/// Where a workspace that got news goes: the top of the unpinned ones. None when it is
/// pinned or there already.
pub fn bump_place(pinned: &[bool], from: usize) -> Option<usize> {
    let to = reorder_target(pinned, from, 0);
    (to != from && !pinned[from]).then_some(to)
}

impl AiConsole {
    /// The folder a new workspace starts in (see `start_folder`).
    pub fn new_workspace_folder(&self) -> PathBuf {
        let now = current();
        let shown = &self.workspaces[self.active].folder;
        start_folder(
            now.inherit_folder,
            shown,
            now.default_path.as_deref(),
            home_folder(),
        )
    }

    /// Put a new workspace in the list where the setting says, keeping the one on screen on
    /// screen. Gives the new one's place.
    pub fn add_workspace(&mut self, workspace: Workspace) -> usize {
        let shown = self.workspaces.get(self.active).map(|w| w.id);
        let pinned = self.pinned_flags();
        let at = new_place(current().placement, self.active, &pinned);

        let at = at.min(self.workspaces.len());
        self.workspaces.insert(at, workspace);
        self.active = shown.and_then(|id| self.workspace_index(id)).unwrap_or(0);
        at
    }

    /// A new workspace in `folder`, on screen, with one terminal. Gives its id.
    pub fn new_workspace_at(&mut self, folder: PathBuf, cx: &mut Context<Self>) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let at = self.add_workspace(Workspace::new(id, folder));
        self.switch_to(at);
        self.open_terminal(None, cx);
        id
    }

    /// Ctrl+Shift+O: pick a folder, then a workspace opens in it.
    pub fn open_folder_workspace(&mut self, cx: &mut Context<Self>) {
        let options = gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open a folder as a workspace".into()),
        };
        let answer = cx.prompt_for_paths(options);

        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = answer.await else {
                return;
            };
            let Some(folder) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |console, cx| {
                console.new_workspace_at(folder, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// A workspace that got news moves up, when the setting asks for it. `activity` is true
    /// for an agent's own news (it started, finished or asked) and false for a notice.
    pub fn bump_for_chat(&mut self, chat: u64, activity: bool) {
        let wanted = match current().reorder_on {
            ReorderOn::Never => false,
            ReorderOn::Notification => !activity,
            ReorderOn::Activity => true,
        };
        let Some(from) = self
            .workspaces
            .iter()
            .position(|w| w.chats().contains(&chat))
        else {
            return;
        };
        // The one he is looking at is where he wants it.
        if !wanted || from == self.active {
            return;
        }

        let Some(to) = bump_place(&self.pinned_flags(), from) else {
            return;
        };
        let shown = self.workspaces[self.active].id;
        let moving = self.workspaces.remove(from);
        self.workspaces.insert(to, moving);
        self.active = self.workspace_index(shown).unwrap_or(0);
    }

    /// Whether each workspace counts as pinned: its own pin, or its group's (a group with a
    /// pinned workspace or a pin of its own goes up with all its members).
    pub fn pinned_flags(&self) -> Vec<bool> {
        self.workspaces.iter().map(|w| self.is_pinned(w)).collect()
    }

    fn is_pinned(&self, workspace: &Workspace) -> bool {
        let Some(group) = workspace.group else {
            return workspace.look.pinned;
        };
        let own = self.groups.iter().any(|g| g.id == group && g.pinned);
        own || self
            .workspaces
            .iter()
            .any(|w| w.group == Some(group) && w.look.pinned)
    }
}

// 29.3 Minimal mode, and the buttons it moves

impl AiConsole {
    /// The strip with ☰ above the panes is gone in minimal mode.
    pub fn top_bar_height(&self) -> f32 {
        if current().minimal {
            0.
        } else {
            crate::menu::TOP_BAR
        }
    }

    /// Ctrl+Alt+M: minimal mode on or off, kept in the settings file.
    pub fn toggle_minimal(&mut self) {
        let to = !current().minimal;
        let saved = settings::save(&crate::settings_file(), "sidebar", "minimal", json!(to));
        match saved {
            Ok(()) => self.reload_config(),
            Err(err) => self.problem = Some(format!("Could not save minimal mode: {err}").into()),
        }
    }

    /// ☰ for the sidebar's own top: minimal mode has no bar to hold it.
    pub fn sidebar_menu_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        button("sidebar-menu", "☰").on_click(cx.listener(|console, _, window, cx| {
            let at = gpui::point(px(8.), px(48.));
            console.open_menu(crate::menu::Target::App, at);
            window.focus(&console.focus);
            cx.stop_propagation();
            cx.notify();
        }))
    }
}

// 29.4 Typed words that outgrow their box

/// The end of `text` that fits, behind a "…", when all of it does not. `fits` says whether
/// a piece fits.
pub fn tail_of(text: &str, fits: impl Fn(&str) -> bool) -> String {
    if fits(text) {
        return text.to_string();
    }
    let starts: Vec<usize> = text.char_indices().map(|(at, _)| at).collect();
    let tail = |from: usize| format!("…{}", starts.get(from).map_or("", |&at| &text[at..]));

    // The fewest letters dropped that fit; a shorter tail is never wider.
    let (mut low, mut high) = (1, starts.len());
    while low < high {
        let middle = (low + high) / 2;
        if fits(&tail(middle)) {
            high = middle;
        } else {
            low = middle + 1;
        }
    }
    tail(low)
}

/// Typed words (with the caret) cut to `width` at their start, so the end stays in view.
pub fn tail_fit(text: &str, width: Pixels, face: Face, cx: &App) -> String {
    tail_of(text, |piece| ellipsized(piece, width, face, cx) == piece)
}

// 29.5 Moving around the sidebar with the keys

/// A line of the sidebar the keys can stand on.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mark {
    Group(u64),
    Workspace(u64),
}

/// A question that waits for his answer.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Ask {
    CloseWorkspace(u64),
    DeleteGroup(u64),
}

/// What the sidebar remembers between draws.
#[derive(Default)]
pub struct State {
    /// The line the keys are on, while J K H L work on the sidebar.
    pub nav: Option<Mark>,
    pub ask: Option<Ask>,
}

/// The mark `by` lines from `at`, stopping at either end. With no mark yet it is the first.
pub fn nav_step(marks: &[Mark], at: Option<Mark>, by: isize) -> Option<Mark> {
    let place = at.and_then(|mark| marks.iter().position(|&seen| seen == mark));
    let next = place.map_or(0, |place| {
        (place as isize + by).clamp(0, marks.len() as isize - 1)
    });
    marks.get(next as usize).copied()
}

impl AiConsole {
    /// Every line the keys can stand on, in the order the sidebar shows them.
    pub fn sidebar_marks(&self) -> Vec<Mark> {
        let members: Vec<Option<u64>> = self.workspaces.iter().map(|w| w.group).collect();
        let groups: Vec<(u64, bool)> = self.groups.iter().map(|g| (g.id, g.collapsed)).collect();

        let lines = sidebar_lines(&members, &groups, Some(self.active));
        lines
            .into_iter()
            .map(|line| match line {
                Line::Header(id) => Mark::Group(id),
                Line::Row(at) => Mark::Workspace(self.workspaces[at].id),
            })
            .collect()
    }

    /// Ctrl+Alt+S: the keys move to the sidebar, on the workspace on screen.
    pub fn focus_sidebar(&mut self) {
        self.sidebar_open = true;
        self.side.nav = Some(Mark::Workspace(self.workspaces[self.active].id));
    }

    /// A key while the sidebar has the keys: J and K (or the arrows) move, H and L fold and
    /// unfold a group or step out and in, Enter opens, Escape gives the keys back.
    pub fn sidebar_key(&mut self, keystroke: &Keystroke) {
        let marks = self.sidebar_marks();
        let at = self.side.nav;
        let group_of = |mark: Mark| match mark {
            Mark::Group(id) => Some(id),
            Mark::Workspace(id) => self
                .workspaces
                .iter()
                .find(|w| w.id == id)
                .and_then(|w| w.group),
        };

        match (keystroke.key.as_str(), at) {
            ("j" | "down", _) => self.side.nav = nav_step(&marks, at, 1),
            ("k" | "up", _) => self.side.nav = nav_step(&marks, at, -1),
            ("home", _) => self.side.nav = marks.first().copied(),
            ("end", _) => self.side.nav = marks.last().copied(),
            ("h" | "left", Some(mark)) => {
                if let Some(group) = group_of(mark) {
                    self.side.nav = Some(Mark::Group(group));
                    if mark == Mark::Group(group) {
                        self.set_folded(group, true);
                    }
                }
            }
            ("l" | "right", Some(Mark::Group(group))) => self.set_folded(group, false),
            ("l" | "right" | "enter" | "space", Some(Mark::Workspace(id))) => {
                if let Some(index) = self.workspace_index(id) {
                    self.switch_to(index);
                }
                self.side.nav = None;
            }
            ("enter" | "space", Some(Mark::Group(group))) => self.toggle_group(group),
            ("escape", _) => self.side.nav = None,
            _ => {}
        }
    }

    fn set_folded(&mut self, id: u64, folded: bool) {
        if let Some(group) = self.groups.iter_mut().find(|group| group.id == id) {
            group.collapsed = folded;
        }
    }

    /// The thin ring around the line the keys are on.
    pub fn nav_ring(&self, mark: Mark) -> gpui::Hsla {
        if self.side.nav == Some(mark) {
            gpui::Hsla::from(rgb(RING))
        } else {
            gpui::transparent_black()
        }
    }
}

// 29.6 Asking before a busy workspace closes

impl AiConsole {
    /// How many panes in these workspaces have an agent in the middle of a turn.
    fn busy_panes(&self, workspaces: &[u64]) -> usize {
        let panes = self
            .workspaces
            .iter()
            .filter(|w| workspaces.contains(&w.id));
        let panes: Vec<u64> = panes.flat_map(Workspace::chats).collect();
        self.chats
            .iter()
            .filter(|chat| panes.contains(&chat.id) && mid_turn(chat.status))
            .count()
    }

    /// Close a workspace; with an agent mid-turn in it, ask first (see 11b).
    pub fn ask_close_workspace(&mut self, id: u64, cx: &mut Context<Self>) {
        let asks = self.busy_panes(&[id]) > 0 && note_settings().warn_close;
        if asks || crate::comforts::current().warn_workspace {
            self.side.ask = Some(Ask::CloseWorkspace(id));
            return;
        }
        if let Some(at) = self.workspace_index(id) {
            self.close_workspace(at, cx);
        }
    }

    /// Delete a group and close its workspaces; with an agent mid-turn in one, ask first.
    pub fn ask_delete_group(&mut self, id: u64, cx: &mut Context<Self>) {
        let members: Vec<u64> = self
            .workspaces
            .iter()
            .filter(|w| w.group == Some(id))
            .map(|w| w.id)
            .collect();
        if self.busy_panes(&members) > 0 && note_settings().warn_close {
            self.side.ask = Some(Ask::DeleteGroup(id));
            return;
        }
        self.delete_group(id, true, cx);
    }

    /// His answer: yes closes what was asked about.
    fn answer(&mut self, yes: bool, cx: &mut Context<Self>) {
        let Some(ask) = self.side.ask.take() else {
            return;
        };
        if !yes {
            return;
        }
        match ask {
            Ask::CloseWorkspace(id) => {
                if let Some(at) = self.workspace_index(id) {
                    self.close_workspace(at, cx);
                }
            }
            Ask::DeleteGroup(id) => self.delete_group(id, true, cx),
        }
    }

    /// While a question waits, Enter says yes and Escape says no; other keys do nothing.
    pub fn ask_key(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) {
        match keystroke.key.as_str() {
            "enter" => self.answer(true, cx),
            "escape" => self.answer(false, cx),
            _ => {}
        }
    }

    /// The words of the question.
    fn question(&self, ask: Ask) -> String {
        match ask {
            Ask::CloseWorkspace(id) => {
                let name = self
                    .workspaces
                    .iter()
                    .find(|w| w.id == id)
                    .map(Workspace::title);
                let name = name.unwrap_or_default();
                if self.busy_panes(&[id]) == 0 {
                    return format!("Close {name}?");
                }
                format!("{name} has an agent in the middle of a turn. Close it anyway?")
            }
            Ask::DeleteGroup(id) => {
                let members: Vec<u64> = self
                    .workspaces
                    .iter()
                    .filter(|w| w.group == Some(id))
                    .map(|w| w.id)
                    .collect();
                let busy = self.busy_panes(&members);
                let name = self
                    .groups
                    .iter()
                    .find(|g| g.id == id)
                    .map(|g| g.name.clone());
                let agents = if busy == 1 {
                    "an agent is"
                } else {
                    "agents are"
                };
                format!(
                    "In {}, {agents} in the middle of a turn. Close its {} workspaces anyway?",
                    name.unwrap_or_default(),
                    members.len(),
                )
            }
        }
    }

    /// The question over the window.
    pub fn ask_view(&self, cx: &mut Context<Self>) -> Option<Div> {
        let ask = self.side.ask?;

        let yes = button("ask-yes", "Close (Enter)")
            .text_color(rgb(CLOSE_HOVER))
            .on_click(cx.listener(|console, _, window, cx| {
                console.answer(true, cx);
                window.focus(&console.focus);
                cx.stop_propagation();
                cx.notify();
            }));
        let no =
            button("ask-no", "Keep it (Esc)").on_click(cx.listener(|console, _, window, cx| {
                console.answer(false, cx);
                window.focus(&console.focus);
                cx.stop_propagation();
                cx.notify();
            }));

        let card = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .w(px(460.))
            .rounded_md()
            .border_1()
            .border_color(rgb(0xf5c542))
            .bg(rgb(0x161b22))
            .text_color(rgb(TEXT))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(self.question(ask))
            .child(div().flex().flex_wrap().gap_2().child(yes).child(no));

        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui::Hsla::from(rgb(crate::BACKGROUND)).opacity(0.7))
                .child(card),
        )
    }
}

// 29.7 Row tags and the pull request link

/// What a row's SSH tag takes: "SSH" and its gap.
pub const SSH_WIDTH: f32 = 34.;

/// The tag on the row of a workspace whose panes run ssh to a host.
pub fn ssh_tag() -> Div {
    div()
        .flex_none()
        .text_xs()
        .text_color(rgb(0x58a6ff))
        .child("SSH")
}

impl AiConsole {
    /// "PR #12 open" under a pane's row: a click opens the pull request in a browser pane.
    pub fn pr_chip(&self, chat: u64, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let live = self.chats.iter().find(|live| live.id == chat)?;
        let label = live.info.pr.clone()?;
        let url = live.info.pr_url.clone();

        let chip = div()
            .id(("pr", chat as usize))
            .text_xs()
            .text_color(rgb(0x58a6ff))
            .child(format!("PR {label}"));
        let Some(url) = url else {
            return Some(chip);
        };

        Some(
            chip.cursor_pointer()
                .on_click(cx.listener(move |console, _, window, cx| {
                    if let Err(why) = console.open_url(chat, &url) {
                        console.problem = Some(why.into());
                    }
                    window.focus(&console.focus);
                    cx.stop_propagation();
                    cx.notify();
                })),
        )
    }
}

/// A named icon (cmux's own are Mac symbol names) as a letter or sign the font has. A short
/// icon is already one, so it comes back as it is.
pub fn icon_glyph(name: &str) -> String {
    let glyph = match name.to_lowercase().as_str() {
        "hammer" | "wrench" | "build" => "⚒",
        "checkmark" | "check" | "success" => "✔",
        "xmark" | "x" | "error" => "✖",
        "exclamationmark.triangle" | "warning" => "⚠",
        "bolt" | "bolt.fill" | "zap" => "⚡",
        "star" | "star.fill" => "★",
        "flag" | "flag.fill" => "⚑",
        "gear" | "gearshape" | "settings" => "⚙",
        "play" | "play.fill" => "▶",
        "pause" | "pause.fill" => "⏸",
        "clock" | "hourglass" => "⌛",
        "pencil" | "edit" => "✎",
        "cloud" => "☁",
        "house" | "home" => "⌂",
        "heart" | "heart.fill" => "♥",
        "bell" | "bell.fill" => "🔔",
        "lock" | "lock.fill" => "🔒",
        "circle" | "circle.fill" | "dot" => "●",
        "bug" | "ladybug" => "🐞",
        "eye" => "👁",
        _ => {
            return if name.chars().count() <= 2 {
                name.to_string()
            } else {
                String::new()
            };
        }
    };
    glyph.to_string()
}

// 29.8 Moving panes between workspaces

impl Workspace {
    /// Take the pane that shows `shown` out of this workspace with all its tabs, for another
    /// workspace to take. The tabs come back in order, the shown one among them.
    pub fn detach(&mut self, shown: u64) -> Option<Vec<u64>> {
        if !self.panes().contains(&shown) {
            return None;
        }
        let tabs = self.tabs_of(shown);
        self.tabs.retain(|listed| !listed.contains(&shown));
        self.remove(shown);
        Some(tabs)
    }

    /// Take in a pane that came with its tabs, `shown` being the one it shows, tiled like a
    /// new pane.
    pub fn take_in(&mut self, shown: u64, tabs: Vec<u64>, w: f32, h: f32) {
        self.tile(shown, w, h);
        self.set_tabs(tabs);
    }

    /// Every tab of `other` becomes a tab of the pane that holds `pane`, in order. Says
    /// whether it did: a host's panes stay with that host (see `ssh::remote_of`).
    pub fn absorb(&mut self, other: &Workspace, pane: u64) -> bool {
        if self.remote != other.remote {
            return false;
        }
        for tab in other.chats() {
            self.add_tab(pane, tab, usize::MAX);
        }
        true
    }

    /// Swap two panes' places, each named by any of its tabs. Says whether it did.
    pub fn swap_panes(&mut self, a: u64, b: u64) -> bool {
        let (Some(a), Some(b)) = (self.shown_of(a), self.shown_of(b)) else {
            return false;
        };
        if a == b {
            return false;
        }
        self.layout.swap(a, b);
        true
    }
}

impl AiConsole {
    /// The workspace holding `chat`, by place in the list, and the pane showing it.
    fn pane_place(&self, chat: u64) -> Result<(usize, u64), String> {
        let mut found = self.workspaces.iter().enumerate();
        let found = found.find_map(|(at, workspace)| Some((at, workspace.shown_of(chat)?)));
        found.ok_or_else(|| format!("no pane holds {chat}"))
    }

    /// Break a pane (with its tabs) out into a workspace of its own, right after its old one.
    pub fn break_pane(&mut self, chat: u64) -> Result<u64, String> {
        let (at, shown) = self.pane_place(chat)?;
        if self.workspaces[at].panes().len() < 2 {
            return Err("it is the only pane of its workspace".into());
        }

        let source = &mut self.workspaces[at];
        let (folder, remote) = (source.folder.clone(), source.remote.clone());
        let tabs = source.detach(shown).ok_or("it is not in a pane")?;

        let id = self.next_id;
        self.next_id += 1;
        let mut workspace = Workspace::new(id, folder);
        workspace.remote = remote;
        workspace.layout = Layout::Grid(vec![shown]);
        workspace.set_tabs(tabs);
        workspace.focused = Some(shown);

        self.workspaces.insert(at + 1, workspace);
        self.switch_to(at + 1);
        self.focused = Some(shown);
        Ok(id)
    }

    /// Move a pane (with its tabs) into another workspace as a new pane there. A workspace
    /// left with no pane goes away.
    pub fn join_pane(&mut self, chat: u64, target: u64) -> Result<(), String> {
        let (from, shown) = self.pane_place(chat)?;
        let to = self
            .workspace_index(target)
            .ok_or_else(|| format!("no workspace {target}"))?;
        if from == to {
            return Err("it is in that workspace already".into());
        }
        if self.workspaces[to].panes().len() >= MAX_CHATS {
            return Err("that workspace has the most panes".into());
        }
        if self.workspaces[from].remote != self.workspaces[to].remote {
            return Err("it is on another host than that workspace".into());
        }

        let (w, h) = self.area;
        let tabs = self.workspaces[from]
            .detach(shown)
            .ok_or("it is not in a pane")?;
        self.workspaces[to].take_in(shown, tabs, w, h);

        if self.workspaces[from].chats().is_empty() {
            self.drop_workspace(from);
        }
        if let Some(at) = self.workspace_index(target) {
            self.switch_to(at);
        }
        self.focus_chat(shown);
        Ok(())
    }

    /// Swap the panes holding `a` and `b`, which are in one workspace.
    pub fn swap_pane(&mut self, a: u64, b: u64) -> Result<(), String> {
        let ((one, _), (two, _)) = (self.pane_place(a)?, self.pane_place(b)?);
        if one != two {
            return Err("they are in different workspaces".into());
        }
        if !self.workspaces[one].swap_panes(a, b) {
            return Err("it is the same pane".into());
        }
        Ok(())
    }

    /// The focused pane swaps places with the next one.
    pub fn swap_with_next(&mut self) {
        let panes = self.workspaces[self.active].panes();
        let Some(here) = self
            .focused
            .and_then(|id| panes.iter().position(|&p| p == id))
        else {
            return;
        };
        if let Some(&next) = panes.get((here + 1) % panes.len()) {
            let _ = self.swap_pane(panes[here], next);
        }
    }

    /// A workspace row dropped on a pane: every tab of that workspace becomes a tab of the
    /// pane, and the empty workspace goes away.
    pub fn merge_workspace(&mut self, source: u64, pane: u64) {
        let (Some(from), Ok((to, _))) = (self.workspace_index(source), self.pane_place(pane))
        else {
            return;
        };
        if from == to {
            return;
        }

        let other = self.workspaces[from].clone();
        if !self.workspaces[to].absorb(&other, pane) {
            return;
        }
        self.drop_workspace(from);

        if let Some(&first) = other.chats().first() {
            self.focus_chat(first);
        }
    }

    /// Take a workspace out of the list with no program ended (its panes moved elsewhere).
    fn drop_workspace(&mut self, at: usize) {
        let shown = self.workspaces[self.active].id;
        self.workspaces.remove(at);
        self.active = self.workspace_index(shown).unwrap_or(0);
    }

    /// "Move pane to workspace X" for each other workspace, as lines of a pane's menu.
    pub fn join_items(&self, pane: u64) -> Vec<Item> {
        let own = self
            .workspaces
            .iter()
            .position(|w| w.chats().contains(&pane));
        let host = own.map(|at| &self.workspaces[at].remote);
        let others = self
            .workspaces
            .iter()
            .enumerate()
            .filter(|&(at, workspace)| {
                Some(at) != own && host.is_none_or(|host| *host == workspace.remote)
            });
        let lines = others.take(8).map(|(_, workspace)| {
            let label = format!("Move pane to workspace {}", workspace.title());
            Item::new(label, Act::JoinPane(pane, workspace.id))
        });
        lines.collect()
    }

    /// The same for the command palette, about the pane with the keys.
    pub fn join_entries(&self) -> Vec<(String, Act)> {
        let Some(pane) = self.focused else {
            return Vec::new();
        };
        let lines = self.join_items(pane).into_iter();
        lines
            .filter_map(|item| Some((item.label, item.act?)))
            .collect()
    }

    /// The `pane.break`, `pane.join` and `pane.swap` methods of the command channel.
    pub fn pane_call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        let chat = |console: &Self, name: &str| match params.get(name) {
            Some(value) if !value.is_null() => number_param(params, name),
            _ => console
                .focused
                .ok_or_else(|| "no pane has the keys".to_string()),
        };

        match method {
            "pane.break" => {
                let pane = chat(self, "pane")?;
                Ok(json!({ "workspace": self.break_pane(pane)? }))
            }
            "pane.join" => {
                let pane = chat(self, "pane")?;
                self.join_pane(pane, number_param(params, "workspace")?)?;
                Ok(json!({}))
            }
            "pane.swap" => {
                let pane = chat(self, "pane")?;
                let with = number_param(params, "with")?;
                self.swap_pane(pane, with)?;
                Ok(json!({}))
            }
            _ => Err(format!("unknown method: {method}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_sets_the_workspace_and_sidebar_settings() {
        let none = Settings::from_text("");
        assert_eq!(none, Settings::default());

        let text = r##"{
            // comments are fine
            "workspaces": { "newPlacement": "top", "inheritFolder": false,
                            "defaultPath": "C:\\work", "reorderOn": "activity" },
            "sidebar": { "tint": "#102030", "fontSize": 99, "selectionColor": "445566",
                         "hideDetails": true, "branchLayout": "vertical", "minimal": true }
        }"##;
        let now = Settings::from_text(text);
        assert_eq!(now.placement, Placement::Top);
        assert!(!now.inherit_folder);
        assert_eq!(now.default_path, Some(PathBuf::from("C:\\work")));
        assert_eq!(now.reorder_on, ReorderOn::Activity);
        assert_eq!((now.tint, now.selection), (Some(0x102030), Some(0x445566)));
        assert_eq!(now.font_size, 24., "a size is kept inside what reads well");
        assert!(now.hide_details && now.branch_vertical && now.minimal);

        // A word it does not know keeps the default.
        let odd = Settings::from_text(r#"{"workspaces":{"newPlacement":"sideways"}}"#);
        assert_eq!(odd.placement, Placement::AfterCurrent);
    }

    #[test]
    fn a_new_workspace_goes_where_the_setting_says_but_never_above_the_pinned() {
        let pinned = [true, true, false, false, false];
        assert_eq!(new_place(Placement::End, 3, &pinned), 5);
        assert_eq!(
            new_place(Placement::Top, 3, &pinned),
            2,
            "under the two pinned"
        );
        assert_eq!(new_place(Placement::AfterCurrent, 3, &pinned), 4);
        assert_eq!(
            new_place(Placement::AfterCurrent, 0, &pinned),
            2,
            "not between pinned ones"
        );
        assert_eq!(new_place(Placement::AfterCurrent, 4, &pinned), 5);
    }

    #[test]
    fn the_start_folder_follows_inherit_default_and_home() {
        let here = std::env::temp_dir();
        let home = PathBuf::from("C:\\home");
        let gone = std::path::Path::new("Z:\\no\\such\\folder");

        assert_eq!(start_folder(true, &here, Some(gone), home.clone()), here);
        assert_eq!(start_folder(false, &here, Some(&here), home.clone()), here);
        assert_eq!(
            start_folder(false, gone, None, home.clone()),
            home,
            "no default: home"
        );
        assert_eq!(start_folder(true, gone, Some(&here), home.clone()), here);
        assert_eq!(start_folder(true, gone, Some(gone), home.clone()), home);
    }

    #[test]
    fn news_moves_a_workspace_to_the_top_of_the_unpinned_ones() {
        let pinned = [true, false, false, false];
        assert_eq!(bump_place(&pinned, 3), Some(1));
        assert_eq!(bump_place(&pinned, 1), None, "already there");
        assert_eq!(bump_place(&pinned, 0), None, "pinned ones stay");
    }

    #[test]
    fn typed_words_keep_their_end_behind_an_ellipsis() {
        let fits = |piece: &str| piece.chars().count() <= 8;
        assert_eq!(tail_of("short▏", fits), "short▏");
        assert_eq!(tail_of("a long name typed▏", fits), "… typed▏");

        // Nothing fits but the sign itself.
        assert_eq!(tail_of("abc", |piece| piece == "…"), "…");
    }

    #[test]
    fn the_sidebar_keys_stop_at_the_ends() {
        let marks = [Mark::Workspace(1), Mark::Group(9), Mark::Workspace(2)];
        assert_eq!(
            nav_step(&marks, None, 1),
            Some(Mark::Workspace(1)),
            "no mark yet: the first"
        );
        assert_eq!(
            nav_step(&marks, Some(Mark::Workspace(1)), 1),
            Some(Mark::Group(9))
        );
        assert_eq!(
            nav_step(&marks, Some(Mark::Workspace(2)), 1),
            Some(Mark::Workspace(2))
        );
        assert_eq!(
            nav_step(&marks, Some(Mark::Workspace(1)), -1),
            Some(Mark::Workspace(1))
        );
        assert_eq!(nav_step(&[], None, 1), None);
    }

    #[test]
    fn icon_names_become_signs_and_short_icons_stay() {
        assert_eq!(icon_glyph("hammer"), "⚒");
        assert_eq!(icon_glyph("Checkmark"), "✔");
        assert_eq!(icon_glyph("🔥"), "🔥");
        assert_eq!(icon_glyph("B"), "B");
        assert_eq!(icon_glyph("nothing-we-know"), "");
    }

    fn grid(id: u64, panes: &[u64]) -> Workspace {
        let mut workspace = Workspace::new(id, PathBuf::from("C:\\x"));
        workspace.layout = Layout::Grid(panes.to_vec());
        workspace
    }

    #[test]
    fn a_pane_leaves_with_its_tabs_and_arrives_as_a_pane_with_them() {
        let mut from = grid(1, &[10, 11]);
        from.add_tab(11, 12, usize::MAX);
        assert_eq!(from.tabs_of(12), vec![11, 12]);
        let shown = from.shown_of(11).unwrap();

        let tabs = from.detach(shown).unwrap();
        assert_eq!(tabs.len(), 2);
        assert_eq!(from.panes(), vec![10]);
        assert_eq!(from.chats(), vec![10], "the hidden tab left too");

        let mut to = grid(2, &[20]);
        to.take_in(shown, tabs, 800., 600.);
        assert_eq!(to.panes().len(), 2);
        assert_eq!(to.chats().len(), 3);
        assert_eq!(to.detach(99), None, "a pane that is not there");
    }

    #[test]
    fn a_workspace_dropped_on_a_pane_becomes_its_tabs() {
        let mut target = grid(1, &[10, 11]);
        let source = grid(2, &[20, 21]);

        assert!(target.absorb(&source, 11));
        assert_eq!(target.panes().len(), 2, "no new pane");
        assert_eq!(
            target.tabs_of(11).len(),
            3,
            "the pane has its own tab and the two"
        );
        assert!(target.chats().contains(&20) && target.chats().contains(&21));
    }

    #[test]
    fn a_workspace_on_another_host_is_not_absorbed() {
        let mut local = grid(1, &[10]);
        let mut host = grid(2, &[20]);
        host.remote = crate::ssh::Remote::parse(&["me@lab".to_string()]).ok();

        assert!(!local.absorb(&host, 10), "an ssh pane would turn local");
        assert_eq!(local.chats(), vec![10]);
        assert!(!host.absorb(&local, 20), "a local pane would turn ssh");
        assert_eq!(host.chats(), vec![20]);
    }

    #[test]
    fn two_panes_trade_places() {
        let mut one = grid(1, &[10, 11, 12]);
        assert!(one.swap_panes(10, 12));
        assert_eq!(one.panes(), vec![12, 11, 10]);
        assert!(!one.swap_panes(11, 11));
        assert!(!one.swap_panes(11, 99));
    }
}
