// 26. Menus and the top bar
//
// One small menu element serves every right click and the ☰ button of the top bar, since
// Windows has no Mac-style menu bar. A menu is a list of lines (a name, its keys, and the act
// it does) placed with gpui's `deferred(anchored())`, which draws it over everything and keeps
// it inside the window. The mouse picks a line (moving over one marks it, a click runs it);
// Up, Down, Home and End mark one, Enter runs it and Escape or a click elsewhere closes it.
//
// A menu is about something (its Target): a workspace row, a group's header, a pane's top
// line or tab, the terminal's text, or the app. Running a line first brings its target on
// screen with the keys, so the app's usual actions (which act on the workspace and the pane
// that have the keys) do the work.
//
// This file also holds the box that asks for a host for "New SSH workspace".

use gpui::{
    AnyElement, ClipboardItem, Context, Div, Keystroke, MouseButton, MouseDownEvent, ParentElement,
    Pixels, Point, Stateful, Styled, Window, anchored, deferred, div, px,
};
use gpui::{InteractiveElement, IntoElement, StatefulInteractiveElement};
use serde_json::json;

use crate::palette::show_chords;
use crate::ssh::Remote;
use crate::{ACTIONS, AiConsole, Face, LiveChat, Shortcut, TEXT, ellipsized, rgb, selected_text};
use crate::{settings, shell};

/// How wide a menu is, and the font its lines are cut to fit in.
const MENU_WIDTH: f32 = 290.;
const MENU_FACE: Face = (".SystemUIFont", 14.);

/// The height of the top bar, which holds the ☰ button.
pub const TOP_BAR: f32 = 32.;

// 26.1 What a menu holds

/// Everything a menu line can do, besides the app's own shortcuts.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Act {
    Run(Shortcut),
    Copy,
    Paste,
    SelectAll,
    SwitchTheme,
    CheckUpdates,
    /// Ask for a host, then open an SSH workspace.
    AskSsh,
    /// Workspace groups (see groups.rs): by workspace id and group id.
    NewGroup,
    GroupFrom(u64),
    JoinGroup(u64, u64),
    LeaveGroup(u64),
    RenameGroup(u64),
    ToggleGroup(u64),
    NewIn(u64),
    Ungroup(u64),
    DeleteGroup(u64),
    PinGroup(u64),
    ColorGroup(u64),
    /// A pane (by id) moves into another workspace (by id), as a new pane (see sidebar.rs).
    JoinPane(u64, u64),
    /// A command of the project's own settings file, by its place in it (see 31.8).
    Project(usize),
    /// Save the layout, start a saved one, or choose a custom sidebar (see 39 and 40).
    AskLayout,
    Layout(usize),
    Sidebar(usize),
    SidebarDefault,
}

/// What a menu is about. Its id is a workspace's, a group's or a pane's (by its shown tab).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Target {
    App,
    Workspace(u64),
    Group(u64),
    Pane(u64),
    Terminal(u64),
}

/// One line: a name, the keys that do it too, and what it does. A line with no act is a rule.
#[derive(Clone, PartialEq, Debug)]
pub struct Item {
    pub label: String,
    pub hint: String,
    pub act: Option<Act>,
    /// A line that is off is shown dim and does nothing.
    pub on: bool,
}

impl Item {
    pub fn new(label: impl Into<String>, act: Act) -> Self {
        Self {
            label: label.into(),
            hint: String::new(),
            act: Some(act),
            on: true,
        }
    }

    pub fn sep() -> Self {
        Self {
            label: String::new(),
            hint: String::new(),
            act: None,
            on: false,
        }
    }

    /// A line for one of the app's shortcuts, showing its keys (as the person set them).
    pub fn keyed(label: impl Into<String>, action: Shortcut) -> Self {
        let keys = ACTIONS
            .iter()
            .find(|row| row.0 == action)
            .map_or("", |row| row.2);
        let hint = show_chords(&settings::hint(action, keys));
        Self {
            hint,
            ..Self::new(label, Act::Run(action))
        }
    }

    pub fn hint(mut self, hint: &str) -> Self {
        self.hint = hint.to_string();
        self
    }

    pub fn off(mut self) -> Self {
        self.on = false;
        self
    }

    fn can_run(&self) -> bool {
        self.on && self.act.is_some()
    }
}

/// A menu while it is open.
pub struct Menu {
    pub at: Point<Pixels>,
    pub target: Target,
    pub items: Vec<Item>,
    pub selected: usize,
}

/// The line a key moves to from `from`, stepping `by` lines and skipping rules and lines that
/// are off. It stops at either end (a menu does not wrap).
pub fn step(items: &[Item], from: usize, by: isize) -> usize {
    let mut at = from;
    let mut next = from as isize + by;
    while next >= 0 && (next as usize) < items.len() {
        if items[next as usize].can_run() {
            at = next as usize;
            break;
        }
        next += by;
    }
    at
}

/// The first line that can run.
fn first_line(items: &[Item]) -> usize {
    items.iter().position(Item::can_run).unwrap_or(0)
}

// 26.2 The menus

/// The right sidebar and each of its panels, as the ☰ menu lists them.
fn right_sidebar_items() -> Vec<Item> {
    use crate::dock::Panel;

    let panel = |label: &str, panel: Panel| Item::keyed(label, Shortcut::Dock(Some(panel)));
    vec![
        Item::keyed("Right sidebar", Shortcut::Dock(None)),
        panel("Search everywhere", Panel::Find),
        panel("Task manager", Panel::Tasks),
        panel("Todo list", Panel::Todo),
        panel("Agent inbox", Panel::Inbox),
        panel("Vault", Panel::Vault),
    ]
}

impl AiConsole {
    fn menu_items(&self, target: Target) -> Vec<Item> {
        match target {
            Target::App => self.app_items(),
            Target::Workspace(id) => self.workspace_items(id),
            Target::Group(id) => self.group_menu(id),
            Target::Pane(id) => self.pane_items(id),
            Target::Terminal(id) => self.terminal_items(id),
        }
    }

    /// Open a menu about `target` with its corner at `at` (window coordinates).
    pub fn open_menu(&mut self, target: Target, at: Point<Pixels>) {
        let items = self.menu_items(target);
        if items.is_empty() {
            return;
        }
        let selected = first_line(&items);
        self.menu = Some(Menu {
            at,
            target,
            items,
            selected,
        });
    }

    /// The ☰ menu: what a menu bar would list.
    fn app_items(&self) -> Vec<Item> {
        let theme = if settings::theme_is_light() {
            "Switch to the dark theme"
        } else {
            "Switch to the light theme"
        };
        let mut items = vec![
            Item::keyed("New window", Shortcut::NewWindow),
            Item::keyed("New workspace", Shortcut::NewWorkspace),
            Item::new("New SSH workspace…", Act::AskSsh),
            Item::sep(),
            Item::keyed("Settings", Shortcut::SettingsWindow),
            Item::new(theme, Act::SwitchTheme),
            Item::keyed("Full screen", Shortcut::FullScreen),
            Item::sep(),
            Item::keyed("Canvas layout", Shortcut::Canvas),
            Item::keyed("Start a saved layout", Shortcut::SelectLayout),
            Item::sep(),
        ];
        items.extend(right_sidebar_items());
        items.extend([
            Item::sep(),
            Item::new("Check for updates", Act::CheckUpdates),
            Item::keyed("Quit", Shortcut::Quit),
        ]);
        items
    }

    fn workspace_items(&self, id: u64) -> Vec<Item> {
        let Some(workspace) = self.workspaces.iter().find(|w| w.id == id) else {
            return Vec::new();
        };
        let pin = if workspace.look.pinned {
            "Unpin workspace"
        } else {
            "Pin workspace"
        };

        let mut items = vec![
            Item::keyed("Rename", Shortcut::Rename),
            Item::keyed(pin, Shortcut::Pin),
            Item::keyed("Change color", Shortcut::Color),
            Item::keyed("Edit description", Shortcut::Describe),
            Item::keyed("Change status lane", Shortcut::Lane),
            Item::sep(),
        ];
        items.extend(self.group_items(id));
        items.push(Item::sep());
        items.push(Item::keyed("Close workspace", Shortcut::CloseWorkspace));
        items
    }

    fn pane_items(&self, id: u64) -> Vec<Item> {
        let zoomed = self.workspaces.iter().any(|w| w.zoomed == Some(id));
        let zoom = if zoomed { "Unzoom pane" } else { "Zoom pane" };
        let mut items = vec![
            Item::keyed("Split right", Shortcut::SplitRight),
            Item::keyed("Split down", Shortcut::SplitDown),
            Item::keyed("New tab", Shortcut::NewTab),
            Item::sep(),
            Item::keyed("Rename tab", Shortcut::RenameTab),
            Item::keyed(zoom, Shortcut::Zoom),
            Item::keyed("Swap with the next pane", Shortcut::SwapPane),
            Item::keyed("TextBox", Shortcut::TextBox),
            Item::keyed("Break pane out to a workspace", Shortcut::BreakPane),
        ];
        // One line for each workspace the pane can move to.
        items.extend(self.join_items(id));
        items.push(Item::sep());
        items.push(Item::keyed("Close tab", Shortcut::ClosePane));
        items.push(Item::keyed("Close other tabs", Shortcut::CloseOtherTabs));
        items.push(Item::keyed("Reopen closed tab", Shortcut::ReopenTab));
        items
    }

    fn terminal_items(&self, id: u64) -> Vec<Item> {
        let chat = self.chats.iter().find(|chat| chat.id == id);
        let picked = chat.is_some_and(|chat| chat.picked().is_some());
        let copy = Item::new("Copy", Act::Copy).hint("Ctrl+C");
        vec![
            if picked { copy } else { copy.off() },
            Item::new("Paste", Act::Paste).hint("Ctrl+V"),
            Item::keyed("Paste as one line", Shortcut::PasteOneLine),
            Item::keyed("Paste the last screenshot", Shortcut::PasteScreenshot),
            Item::new("Select all", Act::SelectAll),
            Item::sep(),
            Item::keyed("Find", Shortcut::Find),
            Item::keyed("Find text in this folder", Shortcut::FindInFolder),
            Item::keyed("Clear screen", Shortcut::Clear),
        ]
    }
}

// 26.3 Keys, clicks and drawing

impl AiConsole {
    /// A key while a menu is open: it takes all of them.
    pub fn menu_key(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) {
        let Some(menu) = &mut self.menu else {
            return;
        };

        match keystroke.key.as_str() {
            "escape" => self.menu = None,
            "enter" => {
                let at = menu.selected;
                self.run_menu_item(at, cx);
            }
            "up" => menu.selected = step(&menu.items, menu.selected, -1),
            "down" => menu.selected = step(&menu.items, menu.selected, 1),
            "home" => menu.selected = first_line(&menu.items),
            "end" => {
                let last = menu.items.len();
                menu.selected = step(&menu.items, last, -1);
            }
            _ => {}
        }
    }

    /// Run line `index` of the open menu, and close the menu.
    pub fn run_menu_item(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.take() else {
            return;
        };
        let Some(item) = menu.items.get(index).filter(|item| item.can_run()) else {
            return;
        };
        let Some(act) = item.act else {
            return;
        };

        // Bring what the menu was about on screen, with the keys.
        match menu.target {
            Target::Workspace(id) => {
                if let Some(at) = self.workspace_index(id) {
                    self.switch_to(at);
                }
            }
            Target::Pane(id) | Target::Terminal(id) => self.focus_chat(id),
            Target::Group(_) | Target::App => {}
        }
        self.run_act(act, cx);
    }

    /// Do one line's act.
    pub fn run_act(&mut self, act: Act, cx: &mut Context<Self>) {
        match act {
            Act::Run(action) => self.run_shortcut(action, cx),
            Act::Copy => {
                if let Some(chat) = self.focused_chat() {
                    let text = chat.picked().map(|pick| pick.text.clone());
                    if let Some(text) = text {
                        cx.write_to_clipboard(ClipboardItem::new_string(
                            crate::comforts::copy_text(text),
                        ));
                    }
                    chat.selection = None;
                }
            }
            Act::Paste => self.paste_clipboard(false, cx),
            Act::Project(index) => self.run_project(index, cx),
            Act::AskLayout => self.ask_layout_name(),
            Act::Layout(index) => self.run_layout(index, cx),
            Act::Sidebar(index) => self.run_sidebar(Some(index)),
            Act::SidebarDefault => self.run_sidebar(None),
            Act::SelectAll => {
                if let Some(chat) = self.focused_chat() {
                    chat.select_all();
                }
            }
            Act::SwitchTheme => self.switch_theme(),
            Act::CheckUpdates => self.check_updates(cx),
            Act::AskSsh => self.prompt = Some(Prompt::default()),
            Act::JoinPane(pane, workspace) => {
                if let Err(why) = self.join_pane(pane, workspace) {
                    self.problem = Some(why.into());
                }
            }
            other => self.run_group_act(other, cx),
        }
    }

    pub(crate) fn focused_chat(&mut self) -> Option<&mut LiveChat> {
        let focused = self.focused;
        self.chats.iter_mut().find(|chat| Some(chat.id) == focused)
    }

    /// The other theme, written to the settings file where its comments stay, then read.
    fn switch_theme(&mut self) {
        let to = if settings::theme_is_light() {
            "dark"
        } else {
            "light"
        };
        let file = crate::settings_file();
        if let Err(err) = settings::save(&file, "theme", "base", json!(to)) {
            self.problem = Some(format!("Could not save the theme: {err}").into());
            return;
        }
        // A color mode in the appearance section decides the theme, so it follows too.
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let has_mode =
            crate::config::read_json(&text).is_ok_and(|all| all["appearance"]["mode"].is_string());
        if has_mode && let Err(err) = settings::save(&file, "appearance", "mode", json!(to)) {
            self.problem = Some(format!("Could not save the theme: {err}").into());
            return;
        }
        self.reload_config();
    }

    /// One request to GitHub for the newest release, off the window thread. The answer shows
    /// under the title. The test rig never asks.
    fn check_updates(&mut self, cx: &mut Context<Self>) {
        if shell::on_rig() {
            self.update = Some("Update checks are skipped on the test rig".into());
            return;
        }
        self.update = Some("Checking for updates…".into());

        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async { shell::check_update_text() })
                .await;
            let _ = this.update(cx, |console, cx| {
                let words = found.unwrap_or_else(|err| format!("Update check failed: {err}"));
                console.update = Some(words.into());
                cx.notify();
            });
        })
        .detach();
    }

    /// The menu over the window: a backdrop that closes it, and the lines near the click.
    pub fn menu_view(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let menu = self.menu.as_ref()?;

        let lines: Vec<_> = menu
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                if item.act.is_none() {
                    return div().h(px(1.)).my_1().bg(rgb(0x30363d)).into_any_element();
                }
                self.menu_line(index, item, menu.selected == index, cx)
            })
            .collect();

        let panel = div()
            .id("menu-panel")
            .w(px(MENU_WIDTH))
            .flex()
            .flex_col()
            .p_1()
            .rounded_md()
            .border_1()
            .border_color(rgb(0x30363d))
            .bg(rgb(0x161b22))
            .text_color(rgb(TEXT))
            .text_size(px(MENU_FACE.1))
            .children(lines)
            // A click inside the menu must not reach the backdrop, which closes it.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());

        let close = |console: &mut Self,
                     _: &MouseDownEvent,
                     window: &mut Window,
                     cx: &mut Context<Self>| {
            console.menu = None;
            window.focus(&console.focus);
            cx.stop_propagation();
            cx.notify();
        };
        let placed = anchored()
            .position(menu.at)
            .snap_to_window_with_margin(px(6.))
            .child(panel);

        Some(
            div()
                .id("menu-backdrop")
                .absolute()
                .size_full()
                .on_mouse_down(MouseButton::Left, cx.listener(close))
                .on_mouse_down(MouseButton::Right, cx.listener(close))
                .child(deferred(placed)),
        )
    }

    fn menu_line(
        &self,
        index: usize,
        item: &Item,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let room = MENU_WIDTH - 8. - 24. - if item.hint.is_empty() { 0. } else { 130. };
        let label = ellipsized(&item.label, px(room), MENU_FACE, cx);
        let color = if item.on { TEXT } else { 0x484f58 };
        let background = if selected && item.on {
            0x30363d
        } else {
            0x161b22
        };

        let line = div()
            .id(("menu-line", index))
            .flex()
            .gap_4()
            .px_3()
            .py_1()
            .rounded_sm()
            .bg(rgb(background))
            .text_color(rgb(color))
            .child(div().flex_1().child(label))
            .child(
                div()
                    .flex_none()
                    .text_color(rgb(0x8b949e))
                    .child(item.hint.clone()),
            );
        if !item.on {
            return line.into_any_element();
        }

        line.cursor_pointer()
            .on_mouse_move(cx.listener(move |console, _, _, cx| {
                if let Some(menu) = &mut console.menu
                    && menu.selected != index
                {
                    menu.selected = index;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |console, _, window, cx| {
                console.run_menu_item(index, cx);
                window.focus(&console.focus);
                cx.stop_propagation();
                cx.notify();
            }))
            .into_any_element()
    }

    /// What a right click on something does: open the menu about `target` at the mouse.
    pub fn right_click(
        target: Target,
        cx: &mut Context<Self>,
    ) -> impl Fn(&MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static {
        cx.listener(move |console, event: &MouseDownEvent, window, cx| {
            console.open_menu(target, event.position);
            window.focus(&console.focus);
            cx.stop_propagation();
            cx.notify();
        })
    }

    /// The strip above the panes: ☰ for the app's menu, then the name of the workspace on
    /// screen.
    pub fn top_bar(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let sidebar = if self.sidebar_open {
            crate::sidebar_open_width()
        } else {
            crate::SIDEBAR_CLOSED
        };
        let at = gpui::point(px(sidebar + 4.), px(TOP_BAR));

        let menu = div()
            .id("menu-button")
            .flex_none()
            .px_2()
            .rounded_md()
            .text_color(rgb(0x8b949e))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(0x21262d)).text_color(rgb(TEXT)))
            .child("☰")
            .on_click(cx.listener(move |console, _, window, cx| {
                console.open_menu(Target::App, at);
                window.focus(&console.focus);
                cx.stop_propagation();
                cx.notify();
            }));

        let title = self.workspaces[self.active].title();
        let title = ellipsized(&title, px((width - 60.).max(0.)), crate::UI, cx);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .h(px(TOP_BAR))
            .px_2()
            .border_b_1()
            .border_color(rgb(0x30363d))
            .bg(rgb(0x161b22))
            .child(menu)
            .child(div().text_color(rgb(0x8b949e)).child(title))
    }
}

// 26.4 Terminal text picked by menu

impl LiveChat {
    /// Pick everything the screen shows (and, like a mouse pick, nothing when it is blank).
    pub fn select_all(&mut self) {
        let cols = usize::from(self.terminal.cols().unwrap_or(crate::COLS));
        let last = self.screen.len().saturating_sub(1);
        let (from, to) = ((0, 0), (cols.saturating_sub(1), last));

        let text = selected_text(&self.screen, from, to);
        self.selection = (!text.is_empty()).then_some(crate::Selection { from, to, text });
    }
}

// 26.5 Asking for an SSH host

/// The box for "New SSH workspace": what is typed, and why the last try failed.
#[derive(Default)]
pub struct Prompt {
    pub typed: String,
    pub error: Option<String>,
}

impl AiConsole {
    /// A key while the SSH box is open: it takes all of them. Enter connects, Escape closes,
    /// and Ctrl+V pastes the clipboard's first line.
    pub fn prompt_key(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) {
        let Some(prompt) = &mut self.prompt else {
            return;
        };
        let plain = !keystroke.modifiers.control && !keystroke.modifiers.alt;
        prompt.error = None;

        match keystroke.key.as_str() {
            "escape" => self.prompt = None,
            "enter" => self.connect_typed(cx),
            "backspace" => {
                prompt.typed.pop();
            }
            "space" if plain => prompt.typed.push(' '),
            "v" if keystroke.modifiers.control => {
                let text = cx.read_from_clipboard().and_then(|item| item.text());
                let line = text.and_then(|text| text.lines().next().map(str::to_string));
                prompt.typed.push_str(line.unwrap_or_default().trim());
            }
            _ if plain => prompt
                .typed
                .push_str(keystroke.key_char.as_deref().unwrap_or_default()),
            _ => {}
        }
    }

    /// Open the host typed in the box, or say what is wrong with it.
    fn connect_typed(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = &self.prompt else {
            return;
        };
        let words: Vec<String> = prompt.typed.split_whitespace().map(String::from).collect();

        let opened = Remote::parse(&words).and_then(|remote| {
            if remote.target.is_empty() {
                return Err("type user@host".to_string());
            }
            self.open_ssh_workspace(remote, None, cx)
        });
        match opened {
            Ok(_) => self.prompt = None,
            Err(why) => {
                if let Some(prompt) = &mut self.prompt {
                    prompt.error = Some(why);
                }
            }
        }
    }

    /// The SSH box over the window, built like the palette's.
    pub fn prompt_view(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let prompt = self.prompt.as_ref()?;
        let typed = if prompt.typed.is_empty() {
            div()
                .text_color(rgb(0x6e7681))
                .child("user@host  [-p PORT]  [-i KEYFILE]")
        } else {
            let room = px(560. - 16. - 24. - 8.);
            let typed = format!("{}▏", prompt.typed);
            div().child(crate::sidebar::tail_fit(&typed, room, crate::UI, cx))
        };
        let help = match &prompt.error {
            Some(why) => div().px_3().text_color(rgb(0xf85149)).child(why.clone()),
            None => div()
                .px_3()
                .text_color(rgb(0x8b949e))
                .child("Enter connects, Escape cancels. Uses Windows' own ssh."),
        };

        let panel = div()
            .id("prompt-panel")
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
                    .text_color(rgb(0x8b949e))
                    .child("New SSH workspace"),
            )
            .child(
                div()
                    .px_3()
                    .py_1()
                    .border_b_1()
                    .border_color(rgb(0x30363d))
                    .child(typed),
            )
            .child(help)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        Some(
            div()
                .id("prompt-backdrop")
                .absolute()
                .size_full()
                .flex()
                .justify_center()
                .items_start()
                .pt(px(60.))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|console, _, window, cx| {
                        console.prompt = None;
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

    fn lines() -> Vec<Item> {
        vec![
            Item::new("a", Act::Copy).off(),
            Item::new("b", Act::Paste),
            Item::sep(),
            Item::new("c", Act::SelectAll),
            Item::new("d", Act::Copy).off(),
            Item::new("e", Act::Paste),
        ]
    }

    #[test]
    fn the_app_menu_reaches_every_panel_with_a_key() {
        let items = right_sidebar_items();
        let labels: Vec<&str> = items.iter().map(|item| item.label.as_str()).collect();
        for panel in [
            "Search everywhere",
            "Todo list",
            "Agent inbox",
            "Task manager",
            "Vault",
        ] {
            assert!(labels.contains(&panel), "{panel} is missing: {labels:?}");
        }
    }

    #[test]
    fn the_first_line_skips_what_cannot_run() {
        assert_eq!(first_line(&lines()), 1);
    }

    #[test]
    fn arrows_skip_rules_and_dim_lines_and_stop_at_the_ends() {
        let items = lines();
        assert_eq!(step(&items, 1, 1), 3, "a rule is skipped");
        assert_eq!(step(&items, 3, 1), 5, "a dim line is skipped");
        assert_eq!(step(&items, 5, 1), 5, "the end stays");
        assert_eq!(step(&items, 3, -1), 1);
        assert_eq!(
            step(&items, 1, -1),
            1,
            "the dim line above is skipped, so it stays"
        );
        assert_eq!(step(&items, items.len(), -1), 5, "End");
    }

    #[test]
    fn a_line_with_an_act_and_no_off_switch_runs() {
        assert!(Item::new("x", Act::Copy).can_run());
        assert!(!Item::new("x", Act::Copy).off().can_run());
        assert!(!Item::sep().can_run());
    }
}
