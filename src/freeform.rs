// 40. Canvas layout, overview and tidy (freeform.rs)
//
// cmux's canvas: a workspace's panes float as free boxes that overlap, move and resize by
// hand, instead of tiling. Ctrl+Alt+C turns it on and off; the splits or grid underneath are
// kept, so turning it off puts every pane back. In canvas mode each box has a ✥ handle at its
// top left (drag to move) and a ◢ handle at its bottom right (drag to resize). Ctrl+Alt+Q is
// the overview: every pane of the workspace at once, scaled to fit, as a card with its name
// and the end of its screen; a click on a card brings that pane up. Ctrl+Alt+U tidies: in a
// canvas the boxes go back into the grid, and in tiling the splits become the grid.
//
// This file also holds the state shared by the three surfaces of this part (see 41 and 42):
// the overview, the grab on a handle, the layout name box and the chosen sidebar.

use gpui::{
    AnyElement, Context, Div, InteractiveElement, IntoElement, MouseButton, ParentElement,
    Stateful, StatefulInteractiveElement, Styled, div, px,
};
use serde_json::{Value, json};

use crate::{AiConsole, GAP, Rect, Workspace, grid_rects, rgb};

/// The least a floating box can be, so its terminal keeps a few columns and rows.
const MIN_W: f32 = 280.;
const MIN_H: f32 = 140.;

/// The room an overview keeps free around its cards.
const MARGIN: f32 = 24.;

/// The size of the two handles.
const HANDLE: f32 = 14.;

// 40.1 The boxes

/// A workspace's floating boxes, in the order they are stacked (the last is on top), and how
/// far the whole canvas is moved.
#[derive(Clone, PartialEq, Debug)]
pub struct Canvas {
    rects: Vec<(u64, Rect)>,
    pan: (f32, f32),
}

impl Canvas {
    /// The boxes start where the layout put the panes, so turning the canvas on changes nothing
    /// you can see.
    pub fn from_places(places: Vec<(u64, Rect)>) -> Self {
        Canvas {
            rects: places,
            pan: (0., 0.),
        }
    }

    /// Drop the boxes of panes that are gone and give a new pane the place the layout gave it.
    pub fn sync(&mut self, base: &[(u64, Rect)]) {
        self.rects
            .retain(|(id, _)| base.iter().any(|(pane, _)| pane == id));
        for &(id, place) in base {
            if !self.rects.iter().any(|(pane, _)| *pane == id) {
                let at = Rect {
                    x: place.x - self.pan.0,
                    y: place.y - self.pan.1,
                    ..place
                };
                self.rects.push((id, at));
            }
        }
    }

    /// Where each pane of `base` is drawn: its box moved by the pan, lowest first. A pane with
    /// no box yet keeps the layout's place.
    pub fn placed(&self, base: &[(u64, Rect)]) -> Vec<(u64, Rect)> {
        let shifted = |place: &Rect| Rect {
            x: place.x + self.pan.0,
            y: place.y + self.pan.1,
            ..*place
        };
        let own = self
            .rects
            .iter()
            .filter(|(id, _)| base.iter().any(|(pane, _)| pane == id));
        let mut out: Vec<(u64, Rect)> = own.map(|(id, place)| (*id, shifted(place))).collect();

        for &(id, place) in base {
            if !out.iter().any(|(pane, _)| *pane == id) {
                out.push((id, place));
            }
        }
        out
    }

    /// Stack a pane's box on top of the others.
    pub fn raise(&mut self, id: u64) {
        if let Some(at) = self.rects.iter().position(|(pane, _)| *pane == id)
            && at + 1 != self.rects.len()
        {
            let found = self.rects.remove(at);
            self.rects.push(found);
        }
    }

    /// The box of a pane, before the pan.
    pub fn rect_of(&self, id: u64) -> Option<Rect> {
        self.rects
            .iter()
            .find(|(pane, _)| *pane == id)
            .map(|(_, place)| *place)
    }

    pub fn set_rect(&mut self, id: u64, place: Rect) {
        if let Some(found) = self.rects.iter_mut().find(|(pane, _)| *pane == id) {
            found.1 = Rect {
                w: place.w.max(MIN_W),
                h: place.h.max(MIN_H),
                ..place
            };
        }
    }

    /// Tidy: the boxes go into the grid, in the order of `ids`, and the pan goes back to none.
    pub fn tidy(&mut self, ids: &[u64], area: (f32, f32)) {
        self.rects = grid_rects(ids, area.0, area.1);
        self.pan = (0., 0.);
    }

    /// Move the canvas so a pane's box is inside the area. A box bigger than the area keeps
    /// its left and top edges in view.
    pub fn reveal(&mut self, id: u64, area: (f32, f32)) {
        let Some(place) = self.rect_of(id) else {
            return;
        };

        let (right, bottom) = (
            place.x + place.w + self.pan.0,
            place.y + place.h + self.pan.1,
        );
        if right > area.0 - GAP {
            self.pan.0 = area.0 - GAP - place.x - place.w;
        }
        if bottom > area.1 - GAP {
            self.pan.1 = area.1 - GAP - place.y - place.h;
        }
        if place.x + self.pan.0 < GAP {
            self.pan.0 = GAP - place.x;
        }
        if place.y + self.pan.1 < GAP {
            self.pan.1 = GAP - place.y;
        }
    }
}

// 40.2 The overview

/// Every place shrunk so all of them fit in the area, with a margin, never bigger than they
/// are. The cards keep their order.
pub fn overview(places: &[(u64, Rect)], area: (f32, f32)) -> Vec<(u64, Rect)> {
    if places.is_empty() {
        return Vec::new();
    }

    let left = places.iter().map(|(_, p)| p.x).fold(f32::MAX, f32::min);
    let top = places.iter().map(|(_, p)| p.y).fold(f32::MAX, f32::min);
    let right = places
        .iter()
        .map(|(_, p)| p.x + p.w)
        .fold(f32::MIN, f32::max);
    let bottom = places
        .iter()
        .map(|(_, p)| p.y + p.h)
        .fold(f32::MIN, f32::max);

    let (width, height) = ((right - left).max(1.), (bottom - top).max(1.));
    let scale = ((area.0 - 2. * MARGIN) / width)
        .min((area.1 - 2. * MARGIN) / height)
        .min(1.);
    let scale = scale.max(0.05);

    // What is left over after scaling centers the cards.
    let spare = (
        (area.0 - width * scale) / 2.,
        (area.1 - height * scale) / 2.,
    );
    places
        .iter()
        .map(|&(id, p)| {
            let card = Rect {
                x: spare.0 + (p.x - left) * scale,
                y: spare.1 + (p.y - top) * scale,
                w: p.w * scale,
                h: p.h * scale,
            };
            (id, card)
        })
        .collect()
}

// 40.3 State

/// What a handle is held for.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Grab {
    id: u64,
    resize: bool,
    /// Where the mouse went down, and the box before the move (canvas coordinates).
    from: (f32, f32),
    start: Rect,
}

/// The box that asks for a layout's name, and what is typed so far.
#[derive(Default)]
pub struct Naming {
    pub typed: String,
    pub error: Option<String>,
}

#[derive(Default)]
pub struct State {
    pub overview: bool,
    pub grab: Option<Grab>,
    pub naming: Option<Naming>,
    /// The pane that had the keys at the last draw, to bring a pane into view when it changes.
    last_focus: Option<u64>,
    pub side: crate::customside::Choice,
}

impl Workspace {
    /// Turn the canvas on or off. Says whether it is on now.
    pub fn toggle_canvas(&mut self, area: (f32, f32)) -> bool {
        self.canvas = match self.canvas {
            Some(_) => None,
            None => Some(Canvas::from_places(self.base_places(area.0, area.1))),
        };
        self.zoomed = None;
        self.canvas.is_some()
    }

    /// Keep the canvas's boxes in step with the panes. Cheap, and done at every draw.
    pub fn sync_canvas(&mut self, area: (f32, f32)) {
        if self.canvas.is_some() {
            let base = self.base_places(area.0, area.1);
            if let Some(canvas) = &mut self.canvas {
                canvas.sync(&base);
            }
        }
    }

    /// Tidy into the grid: a canvas lines its boxes up again; tiling turns its splits into
    /// the grid.
    pub fn tidy(&mut self, area: (f32, f32)) {
        let panes = self.panes();
        self.zoomed = None;
        match &mut self.canvas {
            Some(canvas) => canvas.tidy(&panes, area),
            None => self.layout = crate::Layout::Grid(panes),
        }
    }
}

// 40.4 On screen

impl AiConsole {
    /// Run before each draw: boxes follow the panes, the box of the pane that has the keys is
    /// on top, and a pane that just got the keys is brought into view.
    pub fn canvas_frame(&mut self) {
        let area = self.area;
        let focused = self.focused;
        let changed = self.bsurf.last_focus != focused;
        self.bsurf.last_focus = focused;

        let workspace = &mut self.workspaces[self.active];
        workspace.sync_canvas(area);
        let here = focused.filter(|id| workspace.panes().contains(id));
        if let (Some(canvas), Some(id)) = (&mut workspace.canvas, here) {
            canvas.raise(id);
            if changed {
                canvas.reveal(id, area);
            }
        }
    }

    pub fn toggle_canvas(&mut self) {
        self.workspaces[self.active].toggle_canvas(self.area);
        self.bsurf.overview = false;
        self.bsurf.grab = None;
    }

    pub fn toggle_overview(&mut self) {
        let any = !self.workspaces[self.active].panes().is_empty();
        self.bsurf.overview = !self.bsurf.overview && any;
    }

    pub fn tidy_panes(&mut self) {
        let area = self.area;
        self.workspaces[self.active].tidy(area);
    }

    /// A click on an overview card: that pane gets the keys and the overview closes.
    fn pick_card(&mut self, id: u64) {
        self.bsurf.overview = false;
        self.focus_chat(id);
        let area = self.area;
        if let Some(canvas) = &mut self.workspaces[self.active].canvas {
            canvas.raise(id);
            canvas.reveal(id, area);
        }
    }

    /// The mouse went down on a handle.
    fn start_grab(&mut self, id: u64, resize: bool, spot: (f32, f32)) {
        self.focus_chat(id);
        let Some(canvas) = &mut self.workspaces[self.active].canvas else {
            return;
        };
        canvas.raise(id);
        if let Some(start) = canvas.rect_of(id) {
            self.bsurf.grab = Some(Grab {
                id,
                resize,
                from: spot,
                start,
            });
        }
    }

    /// The mouse moved while a handle is held: the box follows it. Says whether anything
    /// moved, so other moves redraw nothing.
    pub fn drag_canvas(&mut self, spot: (f32, f32), held: bool) -> bool {
        let Some(grab) = self.bsurf.grab else {
            return false;
        };
        if !held {
            self.bsurf.grab = None;
            return false;
        }

        let (dx, dy) = (spot.0 - grab.from.0, spot.1 - grab.from.1);
        let place = if grab.resize {
            Rect {
                w: grab.start.w + dx,
                h: grab.start.h + dy,
                ..grab.start
            }
        } else {
            Rect {
                x: grab.start.x + dx,
                y: grab.start.y + dy,
                ..grab.start
            }
        };
        match &mut self.workspaces[self.active].canvas {
            Some(canvas) => canvas.set_rect(grab.id, place),
            None => self.bsurf.grab = None,
        }
        true
    }

    /// The two handles of every box, drawn over the boxes. Empty with no canvas.
    pub fn canvas_handles(&self, drawn: &[(u64, Rect)], cx: &mut Context<Self>) -> Vec<AnyElement> {
        if self.workspaces[self.active].canvas.is_none()
            || self.workspaces[self.active].zoomed.is_some()
        {
            return Vec::new();
        }

        let mut out = Vec::new();
        for &(id, place) in drawn {
            let spot = |event: &gpui::MouseDownEvent, console: &Self| {
                let from = console.panes_at.get();
                (
                    f32::from(event.position.x - from.x),
                    f32::from(event.position.y - from.y),
                )
            };

            let (grab_move, grab_size) = (id as usize * 2, id as usize * 2 + 1);
            let sign = |index: usize, text: &'static str, resize: bool, x: f32, y: f32| {
                div()
                    .id(("canvas-handle", index))
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(HANDLE))
                    .h(px(HANDLE))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_sm()
                    .bg(rgb(0x21262d))
                    .text_size(px(10.))
                    .text_color(rgb(0xe6edf3))
                    .cursor(if resize {
                        gpui::CursorStyle::ResizeUpLeftDownRight
                    } else {
                        gpui::CursorStyle::ClosedHand
                    })
                    .child(text)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |console, event: &gpui::MouseDownEvent, _, cx| {
                            let at = spot(event, console);
                            console.start_grab(id, resize, at);
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .into_any_element()
            };

            // The ✥ straddles the box's top edge, above the top line so it hides no name; the
            // ◢ sits in the bottom right corner.
            out.push(sign(
                grab_move,
                "✥",
                false,
                place.x + 10.,
                place.y - HANDLE / 2.,
            ));
            out.push(sign(
                grab_size,
                "◢",
                true,
                place.x + place.w - HANDLE - 2.,
                place.y + place.h - HANDLE - 2.,
            ));
        }
        out
    }

    /// The overview: a card for each pane, scaled to fit, with its name and the end of its
    /// screen. A click on one brings that pane up.
    pub fn overview_view(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let (w, h) = self.area;
        let places = self.workspaces[self.active].places(w, h);
        let cards = overview(&places, self.area);

        let rows: Vec<AnyElement> = cards
            .into_iter()
            .map(|(id, card)| {
                let focused = self.focused == Some(id);
                let border = if focused { 0x388bfd } else { 0x30363d };
                let lines = self.card_lines(id);

                let body = div()
                    .flex_1()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .text_size(px(9.))
                    .text_color(rgb(0x8b949e))
                    .children(lines.into_iter().map(|line| {
                        div()
                            .h(px(11.))
                            .flex_none()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(line)
                    }));

                div()
                    .id(("overview-card", id as usize))
                    .absolute()
                    .left(px(card.x))
                    .top(px(card.y))
                    .w(px(card.w))
                    .h(px(card.h))
                    .flex()
                    .flex_col()
                    .p_1()
                    .gap_1()
                    .rounded_md()
                    .border_2()
                    .border_color(rgb(border))
                    .bg(rgb(0x0d1117))
                    .overflow_hidden()
                    .cursor_pointer()
                    .child(
                        div()
                            .flex_none()
                            .h(px(16.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(12.))
                            .text_color(rgb(0xe6edf3))
                            .child(self.card_title(id)),
                    )
                    .child(body)
                    .on_click(cx.listener(move |console, _, window, cx| {
                        console.pick_card(id);
                        window.focus(&console.focus);
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();

        div()
            .id("overview")
            .relative()
            .w(px(w))
            .h(px(h))
            .bg(rgb(0x010409))
            .children(rows)
            .child(
                div()
                    .absolute()
                    .left(px(MARGIN))
                    .bottom(px(4.))
                    .text_size(px(11.))
                    .text_color(rgb(0x6e7681))
                    .child("Overview: click a pane to open it, Esc to close"),
            )
    }

    /// A card's top line: the pane's name and, for an agent, where it is at.
    fn card_title(&self, id: u64) -> String {
        let name = self.tab_label(id);
        match self.chats.iter().find(|chat| chat.id == id) {
            Some(chat) => format!("{name} · {}", chat.status.label()),
            None => name.to_string(),
        }
    }

    /// The last lines of a pane's screen that have something on them, for its card.
    fn card_lines(&self, id: u64) -> Vec<String> {
        let Some(chat) = self.chats.iter().find(|chat| chat.id == id) else {
            return Vec::new();
        };
        last_lines(chat.screen.iter().map(|row| row.text.as_ref()), 12)
    }

    // 40.5 The layout name box

    /// A key while the box that asks for a layout's name is open: it takes all of them.
    pub fn naming_key(&mut self, keystroke: &gpui::Keystroke, cx: &mut Context<Self>) {
        let Some(naming) = &mut self.bsurf.naming else {
            return;
        };
        let plain = !keystroke.modifiers.control && !keystroke.modifiers.alt;
        naming.error = None;

        match keystroke.key.as_str() {
            "escape" => self.bsurf.naming = None,
            "enter" => {
                let name = naming.typed.clone();
                match self.save_layout(&name) {
                    Ok(_) => self.bsurf.naming = None,
                    Err(why) => {
                        if let Some(naming) = &mut self.bsurf.naming {
                            naming.error = Some(why);
                        }
                    }
                }
            }
            "backspace" => {
                naming.typed.pop();
            }
            "space" if plain => naming.typed.push(' '),
            _ if plain => naming
                .typed
                .push_str(keystroke.key_char.as_deref().unwrap_or_default()),
            _ => {}
        }
        cx.notify();
    }

    /// The box over the window that asks for a layout's name.
    pub fn naming_view(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let naming = self.bsurf.naming.as_ref()?;
        let typed = if naming.typed.is_empty() {
            div().text_color(rgb(0x6e7681)).child("name of the layout")
        } else {
            div().child(format!("{}▏", naming.typed))
        };
        let help = match &naming.error {
            Some(why) => div().px_3().text_color(rgb(0xf85149)).child(why.clone()),
            None => div().px_3().text_color(rgb(0x8b949e)).child(concat!(
                "Enter saves this workspace's panes as a layout, Escape cancels. ",
                "Same name replaces it.",
            )),
        };

        let panel = div()
            .id("naming-panel")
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
                    .text_color(rgb(0x8b949e))
                    .child("Save layout as"),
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
                .id("naming-backdrop")
                .absolute()
                .size_full()
                .flex()
                .justify_center()
                .items_start()
                .pt(px(60.))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|console, _, window, cx| {
                        console.bsurf.naming = None;
                        window.focus(&console.focus);
                        cx.notify();
                    }),
                )
                .child(panel),
        )
    }

    // 40.6 For the command line

    /// `aiconsole canvas on|off|toggle|overview|tidy`.
    pub fn canvas_method(&mut self, params: &Value) -> Result<Value, String> {
        let action = crate::cli::text_param(params, "action")?;
        let on = self.workspaces[self.active].canvas.is_some();

        match action {
            "on" if !on => self.toggle_canvas(),
            "off" if on => self.toggle_canvas(),
            "on" | "off" => {}
            "toggle" => self.toggle_canvas(),
            "overview" => self.toggle_overview(),
            "tidy" => self.tidy_panes(),
            other => return Err(format!("{other} is not on, off, toggle, overview or tidy")),
        }
        Ok(json!({
            "canvas": self.workspaces[self.active].canvas.is_some(),
            "overview": self.bsurf.overview,
        }))
    }
}

/// The last `count` lines that have letters on them, oldest first, each trimmed on the right.
pub fn last_lines<'a>(rows: impl Iterator<Item = &'a str>, count: usize) -> Vec<String> {
    let mut kept: Vec<String> = rows
        .map(|row| row.trim_end().to_string())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .skip_while(String::is_empty)
        .take(count)
        .collect();
    kept.reverse();
    kept
}

// 40.7 Tests

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    fn two() -> Vec<(u64, Rect)> {
        vec![(1, at(8., 8., 400., 300.)), (2, at(416., 8., 400., 300.))]
    }

    #[test]
    fn a_new_canvas_looks_like_the_layout_it_came_from() {
        let canvas = Canvas::from_places(two());
        assert_eq!(canvas.placed(&two()), two());
    }

    #[test]
    fn a_new_pane_gets_its_layout_place_and_a_gone_pane_loses_its_box() {
        let mut canvas = Canvas::from_places(two());
        let base = vec![(2, at(416., 8., 400., 300.)), (3, at(8., 316., 300., 200.))];
        canvas.sync(&base);

        let ids: Vec<u64> = canvas.placed(&base).iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, vec![2, 3]);
        assert_eq!(canvas.rect_of(3), Some(at(8., 316., 300., 200.)));
        assert_eq!(canvas.rect_of(1), None);
    }

    #[test]
    fn raising_a_pane_draws_it_last() {
        let mut canvas = Canvas::from_places(two());
        canvas.raise(1);
        let order: Vec<u64> = canvas.placed(&two()).iter().map(|(id, _)| *id).collect();
        assert_eq!(order, vec![2, 1]);
    }

    #[test]
    fn a_box_cannot_shrink_below_a_few_rows() {
        let mut canvas = Canvas::from_places(two());
        canvas.set_rect(1, at(10., 10., 20., 20.));
        assert_eq!(canvas.rect_of(1), Some(at(10., 10., MIN_W, MIN_H)));
    }

    #[test]
    fn tidy_puts_the_boxes_back_in_the_grid_and_ends_the_pan() {
        let mut canvas = Canvas::from_places(two());
        canvas.pan = (50., 50.);
        canvas.set_rect(1, at(900., 700., 300., 200.));
        canvas.tidy(&[1, 2], (1000., 600.));

        assert_eq!(canvas.pan, (0., 0.));
        assert_eq!(canvas.placed(&two()), grid_rects(&[1, 2], 1000., 600.));
    }

    #[test]
    fn reveal_moves_the_canvas_until_the_box_is_in_the_area() {
        let mut canvas = Canvas::from_places(vec![(1, at(1500., 100., 400., 300.))]);
        canvas.reveal(1, (1000., 600.));
        let shown = canvas.placed(&[(1, at(0., 0., 1., 1.))])[0].1;
        assert!(shown.x + shown.w <= 1000. - GAP + 0.01);
        assert!(shown.x >= GAP - 0.01);

        // A box off to the left comes in from the left edge.
        let mut canvas = Canvas::from_places(vec![(1, at(-300., 100., 200., 200.))]);
        canvas.reveal(1, (1000., 600.));
        assert_eq!(canvas.placed(&[(1, at(0., 0., 1., 1.))])[0].1.x, GAP);
    }

    #[test]
    fn the_overview_fits_every_card_in_the_area() {
        let wide = vec![
            (1, at(0., 0., 2000., 1000.)),
            (2, at(2100., 0., 2000., 1000.)),
        ];
        let cards = overview(&wide, (800., 600.));

        for (_, card) in &cards {
            assert!(card.x >= 0. && card.y >= 0.);
            assert!(card.x + card.w <= 800. && card.y + card.h <= 600.);
        }
        // The two keep their order and their size relative to each other.
        assert!(cards[0].1.x < cards[1].1.x);
        assert!((cards[0].1.w - cards[1].1.w).abs() < 0.01);
    }

    #[test]
    fn a_small_layout_is_never_blown_up_by_the_overview() {
        let cards = overview(&[(1, at(8., 8., 100., 100.))], (800., 600.));
        assert_eq!((cards[0].1.w, cards[0].1.h), (100., 100.));
        assert!(overview(&[], (800., 600.)).is_empty());
    }

    fn workspace_of(panes: Vec<u64>) -> Workspace {
        let mut workspace = Workspace::new(1, std::path::PathBuf::new());
        workspace.layout = crate::Layout::Grid(panes);
        workspace
    }

    #[test]
    fn the_canvas_toggles_without_moving_a_pane_and_gives_the_layout_back() {
        let mut workspace = workspace_of(vec![1, 2, 3]);
        let tiled = workspace.places(1000., 600.);

        assert!(workspace.toggle_canvas((1000., 600.)));
        assert_eq!(workspace.places(1000., 600.), tiled);

        // A box moved on the canvas is drawn there; turning the canvas off tiles again.
        let moved = Rect {
            x: 500.,
            y: 400.,
            w: 300.,
            h: 200.,
        };
        workspace.canvas.as_mut().unwrap().set_rect(2, moved);
        assert!(workspace.places(1000., 600.).contains(&(2, moved)));
        assert!(!workspace.toggle_canvas((1000., 600.)));
        assert_eq!(workspace.places(1000., 600.), tiled);
    }

    #[test]
    fn tidy_in_tiling_turns_the_splits_into_the_grid() {
        let mut workspace = workspace_of(vec![1, 2]);
        workspace.layout = crate::Layout::Splits(crate::Node::Split {
            across: false,
            share: 0.8,
            first: Box::new(crate::Node::Pane(1)),
            second: Box::new(crate::Node::Pane(2)),
        });
        workspace.tidy((1000., 600.));
        assert_eq!(workspace.layout, crate::Layout::Grid(vec![1, 2]));
    }

    #[test]
    fn a_card_shows_the_last_lines_that_have_text() {
        let rows = ["one", "two  ", "three", "", "   ", ""];
        assert_eq!(last_lines(rows.into_iter(), 2), vec!["two", "three"]);
        assert!(last_lines(["", ""].into_iter(), 3).is_empty());
    }
}
