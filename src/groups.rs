// 25. Workspace groups
//
// Named, collapsible sections of the sidebar, as in cmux. A workspace is in one group or none.
// A group's header shows a chevron (click to fold or unfold), its name and how many
// workspaces it holds, and a + that starts a new workspace inside it. Members always sit
// together in the list, under the header, so Ctrl+Tab walks them in the order they show.
//
// Picks that differ from cmux: a group has no anchor workspace (the header is not a
// workspace), an empty group stays until it is deleted, and "Delete group and close its
// workspaces" asks only when an agent in one of them is in the middle of a turn (see 29). A
// group has a pin and a color like a workspace: a pinned group goes up with all its members,
// and a folded group still shows the workspace on screen. The session keeps the groups with
// their folded state, pin and color (see 19), and `aiconsole workspace-group` drives them
// (see 14).

use gpui::{Context, Div, ParentElement, SharedString, Styled, div, px};
use gpui::{InteractiveElement, MouseButton, StatefulInteractiveElement};
use serde_json::{Value, json};

use crate::cli::{number_param, text_param};
use crate::menu::{Act, Target};
use crate::sidebar::{Mark, ui_face};
use crate::{
    AiConsole, DraggedWorkspace, SELECTED, TEXT, Workspace, color_after, ellipsized, icon, rgb,
    sidebar_open_width,
};

/// A group of workspaces in the sidebar.
#[derive(Clone, PartialEq, Debug)]
pub struct Group {
    /// From the same counter as workspaces and panes, so a rename can name it by its id.
    pub id: u64,
    pub name: SharedString,
    pub collapsed: bool,
    /// A pinned group goes above the others with all its members.
    pub pinned: bool,
    pub color: Option<u32>,
}

/// The list order that keeps each group's members together, where the group's first member
/// was. Everything else keeps its place. `members` is each workspace's group, in list order.
pub fn gathered(members: &[Option<u64>]) -> Vec<usize> {
    let mut order = Vec::with_capacity(members.len());
    for (at, member) in members.iter().enumerate() {
        match member {
            None => order.push(at),
            Some(group) => {
                if order.iter().any(|&seen| members[seen] == Some(*group)) {
                    continue;
                }
                order.extend((at..members.len()).filter(|&other| members[other] == Some(*group)));
            }
        }
    }
    order
}

/// The list order after gathering each group and putting pinned ones first (`pinned` is each
/// workspace's flag, in list order). Each kind keeps its order.
pub fn arranged(members: &[Option<u64>], pinned: &[bool]) -> Vec<usize> {
    let mut order = gathered(members);
    order.sort_by_key(|&at| !pinned[at]);
    order
}

/// Where workspace `from` goes (its place once it is taken out of the list) to join `group`:
/// after the group's last other member, or where it is when the group has none.
pub fn join_place(members: &[Option<u64>], from: usize, group: u64) -> usize {
    let last = (members.iter().enumerate())
        .filter(|&(at, member)| at != from && *member == Some(group))
        .map(|(at, _)| at)
        .next_back();

    match last {
        None => from,
        Some(last) if last > from => last,
        Some(last) => last + 1,
    }
}

/// The first "Group N" no group has.
pub fn next_name<'a>(names: impl Iterator<Item = &'a str> + Clone) -> String {
    (1..)
        .map(|number| format!("Group {number}"))
        .find(|name| !names.clone().any(|taken| taken == name))
        .unwrap_or_default()
}

/// What the sidebar draws at one place of its list.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Line {
    Header(u64),
    /// A workspace, by its place in the list.
    Row(usize),
}

/// The sidebar's lines: a header where a group starts, then its workspaces unless it is
/// folded (the one on screen, `active`, shows anyway); groups with no workspace come last.
pub fn sidebar_lines(
    members: &[Option<u64>],
    groups: &[(u64, bool)],
    active: Option<usize>,
) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut shown: Option<u64> = None;

    for (at, member) in members.iter().enumerate() {
        if let Some(group) = member
            && shown != Some(*group)
        {
            lines.push(Line::Header(*group));
        }
        shown = *member;

        let folded = member.is_some_and(|group| groups.iter().any(|&(id, c)| id == group && c));
        if !folded || active == Some(at) {
            lines.push(Line::Row(at));
        }
    }

    let empty = groups
        .iter()
        .filter(|(id, _)| !members.contains(&Some(*id)));
    lines.extend(empty.map(|&(id, _)| Line::Header(id)));
    lines
}

impl AiConsole {
    /// What the sidebar's layout needs: each workspace's group, and each group's id and whether
    /// it is folded.
    pub fn group_inputs(&self) -> (Vec<Option<u64>>, Vec<(u64, bool)>) {
        let members = self.workspaces.iter().map(|w| w.group).collect();
        let groups = self.groups.iter().map(|g| (g.id, g.collapsed)).collect();
        (members, groups)
    }

    fn group(&self, id: u64) -> Option<&Group> {
        self.groups.iter().find(|group| group.id == id)
    }

    /// How many workspaces are in a group.
    pub fn group_size(&self, id: u64) -> usize {
        self.workspaces
            .iter()
            .filter(|workspace| workspace.group == Some(id))
            .count()
    }

    /// Put each group's members together, keeping the workspace on screen on screen. Cheap
    /// enough to run on every draw, which is what keeps the rule true after a pin, a drag or
    /// a restore.
    pub fn tidy_groups(&mut self) {
        let (members, _) = self.group_inputs();
        let order = arranged(&members, &self.pinned_flags());
        if order.iter().enumerate().all(|(place, &at)| place == at) {
            return;
        }

        let shown = self.workspaces[self.active].id;
        let mut old: Vec<Option<Workspace>> = std::mem::take(&mut self.workspaces)
            .into_iter()
            .map(Some)
            .collect();
        self.workspaces = order.iter().filter_map(|&at| old[at].take()).collect();
        self.active = self.workspace_index(shown).unwrap_or(0);
    }

    /// Bring back the saved groups and who was in them. Runs once at start up, with the saved
    /// workspaces already open in the same order.
    pub fn restore_groups(&mut self, session: &crate::session::Session) {
        self.groups.clear();
        for saved in &session.groups {
            let id = self.next_id;
            self.next_id += 1;
            self.groups.push(Group {
                id,
                name: saved.name.clone().into(),
                collapsed: saved.collapsed,
                pinned: saved.pinned,
                color: saved.color,
            });
        }
        if self.workspaces.len() != session.workspaces.len() {
            return;
        }

        let ids: Vec<u64> = self.groups.iter().map(|group| group.id).collect();
        for (workspace, saved) in self.workspaces.iter_mut().zip(&session.workspaces) {
            workspace.group = saved.group.and_then(|place| ids.get(place)).copied();
        }
    }

    /// A new, empty group named "Group N", ready to be renamed by typing.
    pub fn new_group(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;

        let name = next_name(self.groups.iter().map(|group| group.name.as_ref()));
        let group = Group {
            id,
            name: name.into(),
            collapsed: false,
            pinned: false,
            color: None,
        };
        self.groups.push(group);
        id
    }

    /// A new group holding the workspace `ws`, named by typing.
    pub fn group_from(&mut self, ws: u64) {
        let group = self.new_group();
        self.join_group(ws, group);
        self.renaming = Some((group, String::new()));
    }

    /// Workspace `ws` joins `group`, at the end of its members.
    pub fn join_group(&mut self, ws: u64, group: u64) {
        if self.group(group).is_none() {
            return;
        }
        let Some(from) = self.workspace_index(ws) else {
            return;
        };

        let (members, _) = self.group_inputs();
        let place = join_place(&members, from, group);

        let shown = self.workspaces[self.active].id;
        let mut moving = self.workspaces.remove(from);
        moving.group = Some(group);
        self.workspaces.insert(place, moving);
        self.active = self.workspace_index(shown).unwrap_or(0);
    }

    /// Workspace `ws` leaves its group and stays where it is.
    pub fn leave_group(&mut self, ws: u64) {
        if let Some(workspace) = self.workspaces.iter_mut().find(|w| w.id == ws) {
            workspace.group = None;
        }
    }

    /// Fold or unfold a group.
    pub fn toggle_group(&mut self, id: u64) {
        if let Some(group) = self.groups.iter_mut().find(|group| group.id == id) {
            group.collapsed = !group.collapsed;
        }
    }

    /// Pin a group, or unpin it. The list puts it first on the next draw.
    pub fn toggle_group_pin(&mut self, id: u64) {
        if let Some(group) = self.groups.iter_mut().find(|group| group.id == id) {
            group.pinned = !group.pinned;
        }
    }

    /// The group's next color, as a workspace's color cycles (none after the last).
    pub fn next_group_color(&mut self, id: u64) {
        if let Some(group) = self.groups.iter_mut().find(|group| group.id == id) {
            group.color = color_after(group.color);
        }
    }

    /// Give a group a name. An empty one changes nothing.
    pub fn rename_group(&mut self, id: u64, name: &str) -> bool {
        let name = name.trim();
        let Some(group) = self.groups.iter_mut().find(|group| group.id == id) else {
            return false;
        };
        if !name.is_empty() {
            group.name = name.to_string().into();
        }
        true
    }

    /// Take a group away. Its workspaces stay, ungrouped, or with `close` they end too.
    pub fn delete_group(&mut self, id: u64, close: bool, cx: &mut Context<Self>) {
        if close {
            let members: Vec<u64> = self
                .workspaces
                .iter()
                .filter(|w| w.group == Some(id))
                .map(|w| w.id)
                .collect();
            for member in members {
                if let Some(index) = self.workspace_index(member) {
                    self.close_workspace(index, cx);
                }
            }
        }
        for workspace in self.workspaces.iter_mut().filter(|w| w.group == Some(id)) {
            workspace.group = None;
        }
        self.groups.retain(|group| group.id != id);
    }

    /// A new workspace on screen, inside `group`.
    pub fn new_workspace_in(&mut self, group: u64, cx: &mut Context<Self>) {
        let id = self.next_id;
        self.new_workspace(cx);
        self.join_group(id, group);
    }

    /// Ctrl+Shift+N: as cmux does it, a new workspace joins the group of the one on screen.
    pub fn new_workspace_here(&mut self, cx: &mut Context<Self>) {
        match self.workspaces[self.active].group {
            Some(group) => self.new_workspace_in(group, cx),
            None => self.new_workspace(cx),
        }
    }

    /// The sidebar's rows between the buttons and the end: workspaces with group headers.
    pub fn sidebar_rows(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let (members, groups) = self.group_inputs();

        // Each line sits in a thin frame that lights up while the keys are on it (see 29).
        sidebar_lines(&members, &groups, Some(self.active))
            .into_iter()
            .filter_map(|line| match line {
                Line::Row(at) => Some((
                    Mark::Workspace(self.workspaces[at].id),
                    self.member_row(at, cx),
                )),
                Line::Header(id) => self.group_header(id, cx).map(|row| (Mark::Group(id), row)),
            })
            .map(|(mark, row)| div().p_px().rounded_md().bg(self.nav_ring(mark)).child(row))
            .collect()
    }

    /// A workspace's row, set in a little when it is in a group.
    fn member_row(&self, at: usize, cx: &mut Context<Self>) -> Div {
        let workspace = &self.workspaces[at];
        let row = self.workspace_row(at, workspace, cx);
        match workspace.group {
            Some(_) if self.sidebar_open => row.ml_2(),
            _ => row,
        }
    }

    /// A group's header: ▾ or ▸, its name, how many workspaces, and + for a new one. A click
    /// folds it; a right click opens its menu. Closed, a sidebar shows only the chevron.
    fn group_header(&self, id: u64, cx: &mut Context<Self>) -> Option<Div> {
        let group = self.group(id)?;
        let chevron = if group.collapsed { "▸" } else { "▾" };
        let hover = |style: gpui::StyleRefinement| style.bg(rgb(0x21262d));

        // A folded group that holds the workspace on screen shows it in the accent color.
        let here = self.workspaces[self.active].group == Some(id);
        let color = if group.collapsed && here {
            0x388bfd
        } else {
            0x8b949e
        };
        let rail = group
            .color
            .map_or_else(gpui::transparent_black, |color| rgb(color).into());

        let head = div()
            .id(("group", id as usize))
            .flex()
            .items_center()
            .gap_1()
            .pl_1()
            .pr_2()
            .py_1()
            .rounded_md()
            .border_l_4()
            .border_color(rail)
            .text_color(rgb(color))
            .cursor_pointer()
            .hover(hover)
            .on_click(cx.listener(move |console, _, window, cx| {
                console.toggle_group(id);
                window.focus(&console.focus);
                cx.notify();
            }))
            .on_mouse_down(MouseButton::Right, Self::right_click(Target::Group(id), cx))
            // A workspace row dropped on the header joins the group.
            .drag_over::<DraggedWorkspace>(|style, _, _, _| style.bg(rgb(SELECTED)))
            .on_drop(
                cx.listener(move |console, dragged: &DraggedWorkspace, window, cx| {
                    console.join_group(dragged.id, id);
                    window.focus(&console.focus);
                    cx.notify();
                }),
            );

        if !self.sidebar_open {
            return Some(div().child(head.justify_center().child(chevron)));
        }

        // The name's room: the sidebar less its padding, the chevron, the count, the + and
        // the pin.
        let pin = group
            .pinned
            .then(|| div().flex_none().text_color(rgb(0xf5c542)).child("★"));
        let star = if pin.is_some() { 20. } else { 0. };
        let room = sidebar_open_width() - 16. - 16. - 16. - 40. - 24. - 12. - 4. - star;
        let count = format!("{}", self.group_size(id));
        let face = ui_face();
        let name = self.name_field(
            id,
            ellipsized(&group.name, px(room), face, cx),
            room,
            face,
            cx,
        );

        let add = icon(("group-new", id as usize), "+", TEXT).on_click(cx.listener(
            move |console, _, window, cx| {
                console.new_workspace_in(id, cx);
                window.focus(&console.focus);
                cx.stop_propagation();
                cx.notify();
            },
        ));
        let count = div().flex_none().text_xs().child(count);
        Some(
            div().child(
                head.child(chevron)
                    .children(pin)
                    .child(name)
                    .child(count)
                    .child(add),
            ),
        )
    }

    /// The menu of a group's header.
    pub fn group_menu(&self, id: u64) -> Vec<crate::menu::Item> {
        use crate::menu::Item;
        let Some(group) = self.group(id) else {
            return Vec::new();
        };
        let fold = if group.collapsed {
            "Expand group"
        } else {
            "Collapse group"
        };
        let size = self.group_size(id);
        let pin = if group.pinned {
            "Unpin group"
        } else {
            "Pin group"
        };
        let close = match size {
            0 => "Delete group".to_string(),
            1 => "Delete group and close its workspace".to_string(),
            n => format!("Delete group and close its {n} workspaces"),
        };

        vec![
            Item::new("Rename group", Act::RenameGroup(id)),
            Item::new(fold, Act::ToggleGroup(id)),
            Item::new("New workspace in group", Act::NewIn(id)),
            Item::new(pin, Act::PinGroup(id)),
            Item::new("Change group color", Act::ColorGroup(id)),
            Item::sep(),
            Item::new("Ungroup workspaces", Act::Ungroup(id)),
            Item::new(close, Act::DeleteGroup(id)),
        ]
    }

    /// The group lines of a workspace's menu: leave its group, join another, or start one.
    pub fn group_items(&self, ws: u64) -> Vec<crate::menu::Item> {
        use crate::menu::Item;
        let own = self
            .workspaces
            .iter()
            .find(|w| w.id == ws)
            .and_then(|w| w.group);
        let mut items = Vec::new();

        if let Some(own) = own.and_then(|id| self.group(id)) {
            items.push(Item::new(
                format!("Remove from {}", own.name),
                Act::LeaveGroup(ws),
            ));
        }
        for group in self.groups.iter().filter(|group| Some(group.id) != own) {
            let label = format!("Add to group {}", group.name);
            items.push(Item::new(label, Act::JoinGroup(ws, group.id)));
        }
        items.push(Item::new(
            "New group from this workspace",
            Act::GroupFrom(ws),
        ));
        items
    }

    /// The palette's group lines: new, and for each group and the workspace on screen.
    pub fn group_entries(&self) -> Vec<(String, Act)> {
        let ws = self.workspaces[self.active].id;
        let mut entries = vec![("New workspace group".to_string(), Act::NewGroup)];
        entries.push((
            "Group this workspace in a new group".into(),
            Act::GroupFrom(ws),
        ));
        if self.workspaces[self.active].group.is_some() {
            entries.push((
                "Remove this workspace from its group".into(),
                Act::LeaveGroup(ws),
            ));
        }
        for group in &self.groups {
            let (name, id) = (&group.name, group.id);
            let fold = if group.collapsed {
                "expand"
            } else {
                "collapse"
            };
            let pin = if group.pinned { "unpin" } else { "pin" };
            entries.extend([
                (format!("Group: {pin} {name}"), Act::PinGroup(id)),
                (
                    format!("Group: change color of {name}"),
                    Act::ColorGroup(id),
                ),
                (
                    format!("Group: add this workspace to {name}"),
                    Act::JoinGroup(ws, id),
                ),
                (format!("Group: rename {name}"), Act::RenameGroup(id)),
                (format!("Group: {fold} {name}"), Act::ToggleGroup(id)),
                (format!("Group: new workspace in {name}"), Act::NewIn(id)),
                (format!("Group: ungroup {name}"), Act::Ungroup(id)),
                (
                    format!("Group: delete {name} and close its workspaces"),
                    Act::DeleteGroup(id),
                ),
            ]);
        }
        entries
    }

    /// Do a group's act (see menu.rs for who asks).
    pub fn run_group_act(&mut self, act: Act, cx: &mut Context<Self>) {
        match act {
            Act::NewGroup => {
                let id = self.new_group();
                self.renaming = Some((id, String::new()));
            }
            Act::GroupFrom(ws) => self.group_from(ws),
            Act::JoinGroup(ws, group) => self.join_group(ws, group),
            Act::LeaveGroup(ws) => self.leave_group(ws),
            Act::RenameGroup(id) => self.renaming = Some((id, String::new())),
            Act::ToggleGroup(id) => self.toggle_group(id),
            Act::NewIn(id) => self.new_workspace_in(id, cx),
            Act::Ungroup(id) => self.delete_group(id, false, cx),
            Act::DeleteGroup(id) => self.ask_delete_group(id, cx),
            Act::PinGroup(id) => self.toggle_group_pin(id),
            Act::ColorGroup(id) => self.next_group_color(id),
            _ => {}
        }
    }

    /// The `workspace_group.*` methods of the command channel, cmux's `workspace-group`.
    pub fn group_call(
        &mut self,
        method: &str,
        params: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let group = |console: &Self| -> Result<u64, String> {
            let id = number_param(params, "group")?;
            console
                .group(id)
                .map(|group| group.id)
                .ok_or_else(|| format!("no group {id}"))
        };
        let workspace = |console: &Self| -> Result<u64, String> {
            let id = number_param(params, "workspace")?;
            console
                .workspace_index(id)
                .map(|_| id)
                .ok_or_else(|| format!("no workspace {id}"))
        };

        match method {
            "workspace_group.list" => Ok(self.group_list()),
            "workspace_group.create" => {
                let id = self.new_group();
                if let Some(name) = params.get("name").and_then(Value::as_str) {
                    self.rename_group(id, name);
                }
                if params
                    .get("workspace")
                    .is_some_and(|value| !value.is_null())
                {
                    let ws = workspace(self)?;
                    self.join_group(ws, id);
                }
                Ok(json!({ "group": id }))
            }
            "workspace_group.rename" => {
                let (id, name) = (group(self)?, text_param(params, "name")?);
                self.rename_group(id, name);
                Ok(json!({}))
            }
            "workspace_group.collapse" | "workspace_group.expand" => {
                let id = group(self)?;
                let fold = method.ends_with("collapse");
                if let Some(found) = self.groups.iter_mut().find(|group| group.id == id) {
                    found.collapsed = fold;
                }
                Ok(json!({}))
            }
            "workspace_group.add" => {
                let (id, ws) = (group(self)?, workspace(self)?);
                self.join_group(ws, id);
                Ok(json!({}))
            }
            "workspace_group.remove" => {
                self.leave_group(workspace(self)?);
                Ok(json!({}))
            }
            "workspace_group.delete" => {
                let close = params.get("close_workspaces").is_some_and(|v| !v.is_null());
                let id = group(self)?;
                self.delete_group(id, close, cx);
                Ok(json!({}))
            }
            // `pinned` false unpins; left off, it pins.
            "workspace_group.pin" => {
                let id = group(self)?;
                let pinned = params
                    .get("pinned")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                if let Some(found) = self.groups.iter_mut().find(|group| group.id == id) {
                    found.pinned = pinned;
                }
                Ok(json!({}))
            }
            // A #rrggbb color, or `none` to take it off.
            "workspace_group.color" => {
                let id = group(self)?;
                let color = match text_param(params, "color")? {
                    "none" => None,
                    text => Some(crate::cli::parse_color(text).ok_or("use #rrggbb or none")?),
                };
                if let Some(found) = self.groups.iter_mut().find(|group| group.id == id) {
                    found.color = color;
                }
                Ok(json!({}))
            }
            "workspace_group.new_workspace" => {
                let id = group(self)?;
                let new = self.next_id;
                self.new_workspace_in(id, cx);
                Ok(json!({ "workspace": new }))
            }
            _ => Err(format!("unknown method: {method}")),
        }
    }

    fn group_list(&self) -> Value {
        let groups = self.groups.iter().map(|group| {
            let members: Vec<u64> = self
                .workspaces
                .iter()
                .filter(|w| w.group == Some(group.id))
                .map(|w| w.id)
                .collect();
            json!({
                "id": group.id,
                "name": group.name.as_ref(),
                "collapsed": group.collapsed,
                "pinned": group.pinned,
                "color": group.color.map(|color| format!("#{color:06x}")),
                "workspaces": members,
            })
        });
        Value::Array(groups.collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_groups_members_gather_where_its_first_member_was() {
        let members = [None, Some(1), None, Some(1), Some(2), None, Some(2)];
        assert_eq!(gathered(&members), [0, 1, 3, 2, 4, 6, 5]);

        // Nothing grouped, or already together: the order stays.
        assert_eq!(gathered(&[None, None]), [0, 1]);
        assert_eq!(gathered(&[Some(1), Some(1), None]), [0, 1, 2]);
    }

    #[test]
    fn pinned_workspaces_and_groups_go_first_with_each_group_together() {
        // List: a, b(g1, pinned group), c, d(g1), e(pinned).
        let members = [None, Some(1), None, Some(1), None];
        let pinned = [false, true, false, true, true];
        assert_eq!(arranged(&members, &pinned), [1, 3, 4, 0, 2]);
        assert_eq!(
            arranged(&members, &[false; 5]),
            [0, 1, 3, 2, 4],
            "nothing pinned: gathered"
        );
    }

    #[test]
    fn a_workspace_joins_after_the_last_member_or_stays_for_the_first() {
        let members = [None, Some(1), None, Some(1), None];
        assert_eq!(
            join_place(&members, 0, 1),
            3,
            "from above: its place shifts up by one"
        );
        assert_eq!(
            join_place(&members, 4, 1),
            4,
            "from below: right after the last member"
        );
        assert_eq!(
            join_place(&members, 2, 7),
            2,
            "a group with no members: stays"
        );
        assert_eq!(
            join_place(&members, 3, 1),
            2,
            "already the last member of the group"
        );
    }

    #[test]
    fn groups_are_named_by_the_first_free_number() {
        let names = ["Group 1", "Group 3", "Mine"];
        assert_eq!(next_name(names.into_iter()), "Group 2");
        assert_eq!(next_name([].into_iter()), "Group 1");
    }

    #[test]
    fn the_sidebar_shows_a_header_then_its_members_unless_folded() {
        let members = [None, Some(7), Some(7), None];
        let open = sidebar_lines(&members, &[(7, false)], None);
        let rows = [
            Line::Row(0),
            Line::Header(7),
            Line::Row(1),
            Line::Row(2),
            Line::Row(3),
        ];
        assert_eq!(open, rows);

        let folded = sidebar_lines(&members, &[(7, true)], None);
        assert_eq!(folded, [Line::Row(0), Line::Header(7), Line::Row(3)]);

        // The workspace on screen stays in the list even when its group is folded.
        let shown = sidebar_lines(&members, &[(7, true)], Some(2));
        assert_eq!(
            shown,
            [Line::Row(0), Line::Header(7), Line::Row(2), Line::Row(3)]
        );

        // A group with nobody in it still shows, last.
        let empty = sidebar_lines(&[None], &[(9, false)], Some(0));
        assert_eq!(empty, [Line::Row(0), Line::Header(9)]);
    }
}
