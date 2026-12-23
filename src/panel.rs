// 28. Preview and diff panes
//
// Two more kinds of pane beside the terminals and the browsers. Their ids come from the same
// counter as the chats, so the layout places them like any pane and a pane's tabs can hold
// them. Both are read-only views that scroll:
//   Preview: a text file with line numbers, or a picture fitted to the pane.
//            `aiconsole preview FILE`, or "Preview a file" in the palette.
//   Diff:    `git diff` of a folder, unstaged and then staged, a list of the changed files,
//            added lines green and removed lines red. `aiconsole diff [FOLDER]`, or "Show
//            the git diff" in the palette. R (or F5) reads it again; git runs only then.
// Both are saved with the session by their path (see session.rs).
//
// Keys, while one has the keys: Up and Down (or K and J) move a line, PageUp and PageDown a
// page, Home and End the ends, R or F5 read again, and in a diff N and P jump to the next
// and previous file.

use std::cell::Cell;
use std::io::Read;
use std::path::{Path, PathBuf};

use gpui::{
    Context, Div, Keystroke, ObjectFit, ScrollWheelEvent, SharedString, Stateful, StyledImage, div,
    img, prelude::*, px,
};
use serde_json::{Value, json};

use super::{AiConsole, BOX_PAD, CLOSE_HOVER, HEADER, Rect, TEXT, config, icon, rgb};

/// The most of a text file that is read. A bigger file shows its first part.
const TEXT_MAX: usize = 2 * 1024 * 1024;

/// A line longer than this many letters is cut when drawn; nobody reads beyond it.
const LINE_MAX: usize = 1000;

/// `line` cut to `room` letters, ending in "…" when it was longer.
fn cut_to(line: &str, room: usize) -> String {
    if line.chars().count() <= room {
        return line.to_string();
    }
    let kept: String = line.chars().take(room.saturating_sub(1)).collect();
    format!("{kept}…")
}

/// The width of the file list of a diff, and how wide a pane must be to show it.
const LIST_WIDTH: f32 = 210.;
const LIST_FROM: f32 = 560.;

const PICTURES: [&str; 8] = ["png", "jpg", "jpeg", "gif", "bmp", "webp", "ico", "tif"];

// 28.1 What a preview shows

/// What a file turned out to be.
#[derive(Clone, Debug, PartialEq)]
pub enum What {
    /// Its lines, and whether only the first part of a big file was read.
    Text { lines: Vec<String>, cut: bool },
    /// A picture of this size in pixels.
    Picture { size: (u32, u32) },
    /// Why there is nothing to show.
    Note(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Preview {
    pub path: PathBuf,
    pub bytes: u64,
    pub what: What,
}

impl Preview {
    /// Read a file. Never fails: a file that can't be shown says why.
    pub fn load(path: &Path) -> Self {
        let bytes = std::fs::metadata(path).map_or(0, |meta| meta.len());
        let what = match what_is(path) {
            Ok(what) => what,
            Err(why) => What::Note(why),
        };
        Self {
            path: path.to_path_buf(),
            bytes,
            what,
        }
    }

    pub fn name(&self) -> String {
        self.path.file_name().map_or_else(
            || self.path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        )
    }
}

fn what_is(path: &Path) -> Result<What, String> {
    let extension = path.extension().map(|e| e.to_string_lossy().to_lowercase());
    if extension.as_deref().is_some_and(|e| PICTURES.contains(&e)) {
        return match image::image_dimensions(path) {
            Ok(size) => Ok(What::Picture { size }),
            Err(why) => Err(format!("This picture can't be read: {why}")),
        };
    }

    let mut file = std::fs::File::open(path).map_err(|why| format!("Can't open it: {why}"))?;
    let mut bytes = Vec::new();
    let read = std::io::Read::take(&mut file, TEXT_MAX as u64 + 1).read_to_end(&mut bytes);
    read.map_err(|why| format!("Can't read it: {why}"))?;

    let cut = bytes.len() > TEXT_MAX;
    bytes.truncate(TEXT_MAX);
    if bytes.iter().take(8000).any(|&byte| byte == 0) {
        return Err("This looks like a binary file, so it isn't shown.".into());
    }
    Ok(What::Text {
        lines: lines_of(&String::from_utf8_lossy(&bytes)),
        cut,
    })
}

/// A text's lines, with tabs spread to four letters so the columns read as in an editor.
fn lines_of(text: &str) -> Vec<String> {
    text.lines()
        .map(|line| line.replace('\t', "    "))
        .collect()
}

// 28.2 What a diff shows

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Row {
    /// "Changes" or "Staged changes", above the files of each.
    Section,
    /// A file's name, above its hunks.
    File,
    Hunk,
    Add,
    Del,
    Context,
    /// A note from git: binary files, renames, no newline at the end.
    Note,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiffLine {
    pub row: Row,
    pub text: String,
}

/// One changed file in the list.
#[derive(Clone, Debug, PartialEq)]
pub struct Changed {
    pub name: String,
    pub staged: bool,
    /// M changed, A added, D deleted, R renamed.
    pub status: char,
    pub added: usize,
    pub removed: usize,
    /// Where its lines start in the diff.
    pub line: usize,
}

/// A diff once read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Parsed {
    pub files: Vec<Changed>,
    pub lines: Vec<DiffLine>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Load {
    Reading,
    Done,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Diff {
    pub folder: PathBuf,
    pub load: Load,
    pub got: Parsed,
}

impl Parsed {
    /// Add the files of one `git diff` output. `staged` says which of the two it is.
    pub fn add(&mut self, text: &str, staged: bool) {
        if text.trim().is_empty() {
            return;
        }
        let title = if staged { "Staged changes" } else { "Changes" };
        self.lines.push(DiffLine {
            row: Row::Section,
            text: title.into(),
        });

        let mut in_hunk = false;
        for line in text.lines() {
            if let Some(header) = line.strip_prefix("diff --git ") {
                in_hunk = false;
                let name = name_in(header);
                let at = self.lines.len();
                self.lines.push(DiffLine {
                    row: Row::File,
                    text: name.clone(),
                });
                self.files.push(Changed {
                    name,
                    staged,
                    status: 'M',
                    added: 0,
                    removed: 0,
                    line: at,
                });
                continue;
            }
            let Some(file) = self.files.last_mut() else {
                continue;
            };

            if line.starts_with("@@") {
                in_hunk = true;
                self.lines.push(DiffLine {
                    row: Row::Hunk,
                    text: line.into(),
                });
            } else if in_hunk {
                let row = match line.chars().next() {
                    Some('+') => {
                        file.added += 1;
                        Row::Add
                    }
                    Some('-') => {
                        file.removed += 1;
                        Row::Del
                    }
                    Some('\\') => Row::Note,
                    _ => Row::Context,
                };
                self.lines.push(DiffLine {
                    row,
                    text: line.replace('\t', "    "),
                });
            } else if line.starts_with("new file mode") {
                file.status = 'A';
            } else if line.starts_with("deleted file mode") {
                file.status = 'D';
            } else if let Some(name) = line.strip_prefix("rename to ") {
                file.status = 'R';
                file.name = name.to_string();
                let at = file.line;
                self.lines[at].text = format!("{name} (renamed)");
            } else if line.starts_with("Binary files") || line.starts_with("GIT binary patch") {
                self.lines.push(DiffLine {
                    row: Row::Note,
                    text: "Binary file changed.".into(),
                });
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// "3 files  +12  -5".
    pub fn summary(&self) -> String {
        let added: usize = self.files.iter().map(|file| file.added).sum();
        let removed: usize = self.files.iter().map(|file| file.removed).sum();
        let files = self.files.len();
        let plural = if files == 1 { "" } else { "s" };
        format!("{files} file{plural}  +{added}  -{removed}")
    }
}

/// The file's name in the rest of a `diff --git a/NAME b/NAME` line. When both names are the
/// same, the line splits in the middle, which holds even for a name with spaces.
fn name_in(header: &str) -> String {
    let half = header.len().saturating_sub(1) / 2;
    if header.len() % 2 == 1
        && let (Some(old), Some(new)) = (header.get(..half), header.get(half + 1..))
        && old.strip_prefix("a/").is_some()
        && old.strip_prefix("a/") == new.strip_prefix("b/")
    {
        return new[2..].to_string();
    }
    header
        .rsplit_once(" b/")
        .map_or(header, |(_, name)| name)
        .to_string()
}

/// Run git in `folder`, as the sidebar does for its branch: with no console window and no
/// locks taken. Its output, or what it said when it failed.
fn git(folder: &Path, args: &[&str]) -> Result<String, String> {
    use std::os::windows::process::CommandExt;

    let output = std::process::Command::new("git")
        .args(["--no-optional-locks", "-C"])
        .arg(folder)
        .args(args)
        .creation_flags(0x0800_0000)
        .output()
        .map_err(|why| format!("Can't run git: {why}"))?;

    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        return Err(said.lines().next().unwrap_or("git failed").to_string());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The diff of a folder: its unstaged changes, then its staged ones.
pub fn read_diff(folder: &Path) -> Result<Parsed, String> {
    let plain = ["diff", "--no-color", "--no-ext-diff"];
    let staged = ["diff", "--cached", "--no-color", "--no-ext-diff"];

    let mut parsed = Parsed::default();
    parsed.add(&git(folder, &plain)?, false);
    parsed.add(&git(folder, &staged)?, true);
    Ok(parsed)
}

// 28.3 The panes

pub enum Body {
    Preview(Preview),
    Diff(Diff),
}

pub struct Panel {
    pub id: u64,
    pub body: Body,
    /// The first line shown.
    top: usize,
    /// How many lines fit, as drawn last; scrolling stops with the last line at the bottom.
    rows: Cell<usize>,
    /// Part of a line the wheel moved but didn't scroll yet (touchpads move in bits).
    wheel: f32,
}

#[derive(Default)]
pub struct Panels {
    pub list: Vec<Panel>,
}

impl Panels {
    pub fn get(&self, id: u64) -> Option<&Panel> {
        self.list.iter().find(|panel| panel.id == id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut Panel> {
        self.list.iter_mut().find(|panel| panel.id == id)
    }

    pub fn close(&mut self, id: u64) {
        self.list.retain(|panel| panel.id != id);
    }
}

impl Panel {
    pub fn new(id: u64, body: Body) -> Self {
        Self {
            id,
            body,
            top: 0,
            rows: Cell::new(20),
            wheel: 0.,
        }
    }

    /// Its tab's name.
    pub fn label(&self) -> SharedString {
        match &self.body {
            Body::Preview(preview) => preview.name().into(),
            Body::Diff(diff) => format!("diff · {}", folder_name(&diff.folder)).into(),
        }
    }

    /// What the session keeps: the file or the folder.
    pub fn path(&self) -> &Path {
        match &self.body {
            Body::Preview(preview) => &preview.path,
            Body::Diff(diff) => &diff.folder,
        }
    }

    fn line_count(&self) -> usize {
        match &self.body {
            Body::Preview(preview) => match &preview.what {
                What::Text { lines, .. } => lines.len(),
                _ => 0,
            },
            Body::Diff(diff) => diff.got.lines.len(),
        }
    }

    /// Move the view `lines` down (up when negative), never past the ends.
    fn scroll_by(&mut self, lines: isize) {
        let last = self.line_count().saturating_sub(self.rows.get().max(1));
        self.top = self.top.saturating_add_signed(lines).min(last);
    }

    /// The wheel: positive pixels are a turn up, which shows earlier lines.
    fn wheel_by(&mut self, pixels: f32) {
        self.wheel += pixels / config::row_height();
        let lines = self.wheel.trunc();
        self.wheel -= lines;
        self.scroll_by(-lines as isize);
    }

    /// Show the file whose name is `step` places on from the one at the top (the next file
    /// when 1, the previous when -1).
    fn jump_file(&mut self, step: isize) {
        let Body::Diff(diff) = &self.body else {
            return;
        };
        let files = &diff.got.files;
        if files.is_empty() {
            return;
        }
        let here = files
            .iter()
            .rposition(|file| file.line <= self.top)
            .map_or(0, |at| at as isize);
        let at = if self.top < files.first().map_or(0, |file| file.line) {
            -1
        } else {
            here
        };
        let to = (at + step).clamp(0, files.len() as isize - 1);
        if let Some(file) = files.get(to.max(0) as usize) {
            self.top = file.line;
            self.scroll_by(0);
        }
    }
}

fn folder_name(folder: &Path) -> String {
    folder.file_name().map_or_else(
        || folder.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// Whether the window is drawn in the light theme: its background is light.
fn is_light() -> bool {
    let background = settings_background();
    let (r, g, b) = (
        background >> 16 & 255,
        background >> 8 & 255,
        background & 255,
    );
    (r * 299 + g * 587 + b * 114) / 1000 > 127
}

fn settings_background() -> u32 {
    super::settings::remap(super::BACKGROUND)
}

/// The colors of the changed lines: text, then the faint wash behind it. Chosen by theme.
fn tint(row: Row) -> (u32, Option<u32>) {
    let light = is_light();
    match (row, light) {
        (Row::Add, false) => (0x7ee787, Some(0x12261e)),
        (Row::Add, true) => (0x116329, Some(0xdafbe1)),
        (Row::Del, false) => (0xffa198, Some(0x2d1618)),
        (Row::Del, true) => (0x82071e, Some(0xffebe9)),
        (Row::Hunk, false) => (0x58a6ff, Some(0x14233a)),
        (Row::Hunk, true) => (0x0969da, Some(0xddf4ff)),
        (Row::Note, false) => (0x8b949e, None),
        (Row::Note, true) => (0x57606a, None),
        _ => (0, None),
    }
}

/// The color of a file's status letter in the list.
fn status_color(status: char) -> u32 {
    let light = is_light();
    match (status, light) {
        ('A', false) => 0x7ee787,
        ('A', true) => 0x116329,
        ('D', false) => 0xffa198,
        ('D', true) => 0x82071e,
        (_, false) => 0xd29922,
        (_, true) => 0x9a6700,
    }
}

// 28.4 Opening, reading again, keys

impl AiConsole {
    /// A preview or a diff as a new tab of the pane `tab_of`, or a new pane when that is None.
    /// It takes the keys. Returns its id.
    pub(crate) fn open_panel(&mut self, body: Body, tab_of: Option<u64>) -> Result<u64, String> {
        let holds = |w: &super::Workspace| tab_of.is_some_and(|pane| w.chats().contains(&pane));
        let index = self
            .workspaces
            .iter()
            .position(holds)
            .unwrap_or(self.active);
        let (w, h) = self.area;

        let id = self.next_id;
        let workspace = &mut self.workspaces[index];
        let tab_of = tab_of.filter(|&pane| workspace.shown_of(pane).is_some());
        match tab_of {
            Some(pane) => workspace.add_tab(pane, id, usize::MAX),
            None if workspace.panes().len() >= super::MAX_CHATS => {
                return Err(format!(
                    "this workspace already has {} panes",
                    super::MAX_CHATS
                ));
            }
            None => workspace.tile(id, w, h),
        }
        self.next_id += 1;

        if index == self.active {
            self.focused = Some(id);
        } else {
            workspace.focused = Some(id);
        }
        self.panels.list.push(Panel::new(id, body));
        Ok(id)
    }

    /// Open a file's preview.
    pub(crate) fn open_preview(&mut self, path: &Path, tab_of: Option<u64>) -> Result<u64, String> {
        if !path.is_file() {
            return Err(format!("no such file: {}", path.display()));
        }
        self.open_panel(Body::Preview(Preview::load(path)), tab_of)
    }

    /// Open a folder's diff, and read it.
    pub(crate) fn open_diff(
        &mut self,
        folder: &Path,
        tab_of: Option<u64>,
        cx: &mut Context<Self>,
    ) -> Result<u64, String> {
        if !folder.is_dir() {
            return Err(format!("no such folder: {}", folder.display()));
        }
        let diff = Diff {
            folder: folder.to_path_buf(),
            load: Load::Reading,
            got: Parsed::default(),
        };
        let id = self.open_panel(Body::Diff(diff), tab_of)?;
        self.refresh_panel(id, cx);
        Ok(id)
    }

    /// The folder a new diff opens on: the pane with the keys' folder, else the workspace's.
    pub(crate) fn diff_folder(&self) -> PathBuf {
        let chat = self.chats.iter().find(|chat| Some(chat.id) == self.focused);
        let folder = chat
            .map(|chat| chat.info.folder.clone())
            .filter(|folder| folder.is_dir());
        folder.unwrap_or_else(|| self.workspaces[self.active].folder.clone())
    }

    /// Read a preview's file again, or a diff's git output (in the background: git can take
    /// a moment, and the window must not wait for it).
    pub(crate) fn refresh_panel(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(panel) = self.panels.get_mut(id) else {
            return;
        };
        let folder = match &mut panel.body {
            Body::Preview(preview) => {
                *preview = Preview::load(&preview.path);
                panel.scroll_by(0);
                return;
            }
            Body::Diff(diff) => {
                diff.load = Load::Reading;
                diff.folder.clone()
            }
        };

        cx.spawn(async move |this, cx| {
            let work = cx
                .background_executor()
                .spawn(async move { read_diff(&folder) });
            let result = work.await;

            let _ = this.update(cx, |console, cx| {
                if let Some(panel) = console.panels.get_mut(id)
                    && let Body::Diff(diff) = &mut panel.body
                {
                    match result {
                        Ok(got) => {
                            diff.got = got;
                            diff.load = Load::Done;
                        }
                        Err(why) => diff.load = Load::Failed(why),
                    }
                    panel.scroll_by(0);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The palette's "Preview a file": pick one in the file dialog and open it.
    pub(crate) fn pick_preview(&mut self, cx: &mut Context<Self>) {
        let options = gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Pick a file to preview".into()),
        };
        let answer = cx.prompt_for_paths(options);

        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = answer.await else {
                return;
            };
            let Some(file) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |console, cx| {
                let tab_of = console.focused_pane();
                if let Err(problem) = console.open_preview(&file, tab_of) {
                    console.problem = Some(problem.into());
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The command channel's `preview.open` and `diff.open`.
    pub(crate) fn panel_call(
        &mut self,
        method: &str,
        params: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let named = params.get("chat").and_then(|chat| {
            chat.as_u64()
                .or_else(|| chat.as_str()?.trim_start_matches("surface:").parse().ok())
        });
        let beside = named.or_else(|| self.focused_pane());
        let text = |name: &str| {
            params
                .get(name)
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
        };

        let id = if method == "preview.open" {
            let path = text("path").ok_or("which file? give its path")?;
            self.open_preview(Path::new(path), beside)?
        } else {
            let folder = text("folder").map_or_else(|| self.diff_folder(), PathBuf::from);
            self.open_diff(&folder, beside, cx)?
        };
        Ok(json!({ "surface": id }))
    }

    /// A key while a preview or a diff has the keys. Says whether one did.
    pub(crate) fn panel_key(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.focused.filter(|&id| self.panels.get(id).is_some()) else {
            return false;
        };
        let mods = &keystroke.modifiers;
        if mods.control || mods.alt || mods.platform {
            return false;
        }

        let page = self
            .panels
            .get(id)
            .map_or(1, |panel| panel.rows.get().saturating_sub(1).max(1));
        let Some(panel) = self.panels.get_mut(id) else {
            return false;
        };
        match keystroke.key.as_str() {
            "up" | "k" => panel.scroll_by(-1),
            "down" | "j" => panel.scroll_by(1),
            "pageup" => panel.scroll_by(-(page as isize)),
            "pagedown" | "space" => panel.scroll_by(page as isize),
            "home" => panel.top = 0,
            "end" => panel.scroll_by(isize::MAX / 2),
            "n" => panel.jump_file(1),
            "p" => panel.jump_file(-1),
            "r" | "f5" => self.refresh_panel(id, cx),
            _ => return false,
        }
        true
    }

    // 28.5 Drawing

    /// A pane's box: its name and signs on top, its body below.
    pub(crate) fn panel_box(
        &self,
        panel: &Panel,
        place: Rect,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let id = panel.id;
        let border = if self.focused == Some(id) {
            0x388bfd
        } else {
            0x30363d
        };

        let refresh = icon(("refresh", id as usize), "⟳", TEXT).on_click(cx.listener(
            move |console, _, window, cx| {
                console.focus_chat(id);
                console.refresh_panel(id, cx);
                window.focus(&console.focus);
                cx.stop_propagation();
                cx.notify();
            },
        ));
        let zoom = icon(("zoom", id as usize), "⤢", TEXT).on_click(cx.listener(
            move |console, _, window, cx| {
                console.focus_chat(id);
                console.toggle_zoom();
                window.focus(&console.focus);
                cx.stop_propagation();
                cx.notify();
            },
        ));
        let close = icon(("close", id as usize), "×", CLOSE_HOVER).on_click(cx.listener(
            move |console, _, window, cx| {
                console.close_chat(id, cx);
                window.focus(&console.focus);
                cx.stop_propagation();
                cx.notify();
            },
        ));

        // The name is the pane's only tab, or the strip of its tabs.
        let room = place.w - 2. * BOX_PAD - 2. - super::SIGN_WIDTH * 4.;
        let words = format!("{} · {}", kind_name(panel), self.panel_detail(panel));
        let words = super::ellipsized(&words, px(room.max(0.)), super::MONO, cx);
        let title = self.pane_title(id, place.w, words, room, cx);

        let header = div()
            .h(px(HEADER))
            .flex()
            .items_center()
            .border_b_1()
            .border_color(rgb(0x30363d))
            .text_color(rgb(0x8b949e))
            .child(title)
            .child(refresh)
            .child(self.new_tab_icon(id, cx))
            .child(zoom)
            .child(close);

        // The box's edges, its top line and the note line take their room; the rest is lines.
        let row_h = config::row_height();
        let body_h = place.h - 2. * BOX_PAD - 2. - HEADER - row_h;
        panel.rows.set((body_h / row_h).floor().max(1.) as usize);

        let (note, body) = match &panel.body {
            Body::Preview(preview) => {
                let inside = place.w - 2. * BOX_PAD - 2.;
                self.preview_body(panel, preview, id, inside, cx)
            }
            Body::Diff(diff) => self.diff_body(panel, diff, place.w >= LIST_FROM, id, cx),
        };

        div()
            .id(("box", id as usize))
            .absolute()
            .left(px(place.x))
            .top(px(place.y))
            .w(px(place.w))
            .h(px(place.h))
            .flex()
            .flex_col()
            .p_2()
            .border_1()
            .border_color(rgb(border))
            .rounded_md()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .h(px(row_h))
                    .flex_none()
                    .text_color(rgb(0x8b949e))
                    .child(note),
            )
            .child(body)
            .children(cx.has_active_drag().then(|| self.drop_zones(id, cx)))
            .on_click(cx.listener(move |console, _, window, cx| {
                console.focused = Some(id);
                window.focus(&console.focus);
                cx.notify();
            }))
    }

    /// What the top line says after the kind: the folder of a diff, the file's folder.
    fn panel_detail(&self, panel: &Panel) -> String {
        match &panel.body {
            Body::Preview(preview) => preview.name(),
            Body::Diff(diff) => folder_name(&diff.folder),
        }
    }

    /// A panel's row in the sidebar.
    pub(crate) fn panel_row(&self, panel: &Panel, open: bool, cx: &gpui::App) -> Div {
        let focused = self.focused == Some(panel.id);
        let row = div()
            .rounded_md()
            .bg(rgb(super::row_background(focused)))
            .text_color(rgb(0xe6edf3));
        let sign = if matches!(panel.body, Body::Diff(_)) {
            "±"
        } else {
            "▤"
        };
        if !open {
            return row.flex().justify_center().py_2().child(sign);
        }

        // The name and the path each end in "…" when the row is too narrow, like a browser row.
        let room = px(super::row_name_width());
        let label = super::ellipsized(&panel.label(), room, super::UI, cx);
        let name = div().flex().gap_2().child(sign).child(label);
        let path = panel.path().display().to_string();
        let path = super::ellipsized(&path, room, (super::UI.0, 14.), cx);
        let path = div().text_sm().text_color(rgb(0x8b949e)).child(path);
        row.flex().flex_col().p_2().child(name).child(path)
    }

    /// The scrolling lines and the wheel: a div exactly as tall as the lines that fit.
    fn lines_area(&self, panel: &Panel, id: u64, cx: &mut Context<Self>) -> Stateful<Div> {
        let row_h = config::row_height();
        let cfg = config::now();
        div()
            .id(("lines", id as usize))
            .flex_1()
            .min_w(px(0.))
            .h(px(panel.rows.get() as f32 * row_h))
            .overflow_hidden()
            .font_family(SharedString::from(cfg.family.to_string()))
            .text_size(px(config::font_size()))
            .line_height(px(row_h))
            .on_scroll_wheel(
                cx.listener(move |console, event: &ScrollWheelEvent, _, cx| {
                    let pixels = event.delta.pixel_delta(px(config::row_height())).y;
                    if let Some(panel) = console.panels.get_mut(id) {
                        panel.wheel_by(f32::from(pixels));
                    }
                    cx.notify();
                }),
            )
    }

    /// A preview's one-line note and its body.
    fn preview_body(
        &self,
        panel: &Panel,
        preview: &Preview,
        id: u64,
        inside: f32,
        cx: &mut Context<Self>,
    ) -> (String, Div) {
        let size = size_text(preview.bytes);
        let row_h = config::row_height();
        let area = self.lines_area(panel, id, cx);

        match &preview.what {
            What::Text { lines, cut } => {
                let note = match cut {
                    true => format!("{size}, {} lines, only the start is shown", lines.len()),
                    false => format!("{size}, {} lines", lines.len()),
                };
                let width = lines.len().to_string().len();
                // The letters that fit after the line number, so a long line ends in "…".
                let cell = super::media::cell_width().max(1.);
                let fit = ((inside / cell).floor() as usize)
                    .saturating_sub(width + 2)
                    .max(1);
                let shown = lines
                    .iter()
                    .enumerate()
                    .skip(panel.top)
                    .take(panel.rows.get());
                let rows = shown.map(|(at, line)| {
                    let number = format!("{:>width$}  ", at + 1);
                    let line = cut_to(&line.chars().take(LINE_MAX).collect::<String>(), fit);
                    div()
                        .h(px(row_h))
                        .flex()
                        .whitespace_nowrap()
                        .child(div().flex_none().text_color(rgb(0x484f58)).child(number))
                        .child(div().flex_1().min_w(px(0.)).overflow_hidden().child(line))
                });
                (
                    note,
                    div()
                        .flex_1()
                        .flex()
                        .child(area.text_color(rgb(TEXT)).children(rows)),
                )
            }
            What::Picture { size: (w, h) } => {
                let note = format!("{size}, {w} by {h} pixels");
                // Fitted to the pane, and never made bigger than it is.
                let picture = img(preview.path.clone()).object_fit(ObjectFit::ScaleDown);
                let high = px(panel.rows.get() as f32 * row_h);
                let holder = div().flex_1().min_w(px(0.)).h(high).overflow_hidden().p_2();
                (
                    note,
                    div()
                        .flex_1()
                        .flex()
                        .child(holder.child(picture.size_full())),
                )
            }
            What::Note(why) => {
                let words = div()
                    .flex_1()
                    .pt_2()
                    .text_color(rgb(0x8b949e))
                    .child(why.clone());
                (size, div().flex_1().flex().child(words))
            }
        }
    }

    /// A diff's one-line note, and its body: the file list beside the lines.
    fn diff_body(
        &self,
        panel: &Panel,
        diff: &Diff,
        with_list: bool,
        id: u64,
        cx: &mut Context<Self>,
    ) -> (String, Div) {
        let row_h = config::row_height();
        let area = self.lines_area(panel, id, cx);

        let (note, rows): (String, Vec<Div>) = match &diff.load {
            Load::Failed(why) => (format!("Can't read the diff: {why}"), Vec::new()),
            Load::Reading if diff.got.is_empty() => ("Reading the diff…".into(), Vec::new()),
            _ if diff.got.is_empty() => ("No changes.".into(), Vec::new()),
            load => {
                let busy = if *load == Load::Reading {
                    "  (reading again…)"
                } else {
                    ""
                };
                let summary = diff.got.summary();
                let note = format!("{summary}{busy}   R reads again, N and P change file");
                let shown = diff.got.lines.iter().skip(panel.top).take(panel.rows.get());
                (note, shown.map(|line| line_view(line, row_h)).collect())
            }
        };

        let list = with_list.then(|| self.file_list(panel, diff, id, cx));
        let body = div()
            .flex_1()
            .flex()
            .children(list)
            .child(area.children(rows));
        (note, body)
    }

    /// The changed files, each a row that scrolls the diff to it.
    fn file_list(
        &self,
        panel: &Panel,
        diff: &Diff,
        id: u64,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let here = diff
            .got
            .files
            .iter()
            .rposition(|file| file.line <= panel.top);
        let rows: Vec<_> = diff
            .got
            .files
            .iter()
            .enumerate()
            .map(|(at, file)| {
                let line = file.line;
                let shown = here == Some(at);
                let stats = format!("+{} -{}", file.added, file.removed);
                let name = match file.staged {
                    true => format!("{} (staged)", file.name),
                    false => file.name.clone(),
                };

                div()
                    .id(("file", (id as usize) << 16 | at))
                    .flex()
                    .gap_1()
                    .px_1()
                    .cursor_pointer()
                    .when(shown, |row| row.bg(rgb(0x21262d)))
                    .hover(|style| style.bg(rgb(0x30363d)))
                    .child(
                        div()
                            .flex_none()
                            .text_color(gpui::rgb(status_color(file.status)))
                            .child(file.status.to_string()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(name),
                    )
                    .child(div().flex_none().text_color(rgb(0x8b949e)).child(stats))
                    .on_click(cx.listener(move |console, _, window, cx| {
                        console.focus_chat(id);
                        if let Some(panel) = console.panels.get_mut(id) {
                            panel.top = line;
                            panel.scroll_by(0);
                        }
                        window.focus(&console.focus);
                        cx.stop_propagation();
                        cx.notify();
                    }))
            })
            .collect();

        div()
            .id(("files", id as usize))
            .flex_none()
            .w(px(LIST_WIDTH))
            .h(px(panel.rows.get() as f32 * config::row_height()))
            .overflow_y_scroll()
            .pr_2()
            .mr_2()
            .border_r_1()
            .border_color(rgb(0x30363d))
            .text_size(px(config::font_size() - 1.))
            .text_color(rgb(TEXT))
            .children(rows)
    }
}

/// One line of a diff, tinted by what it is.
fn line_view(line: &DiffLine, row_h: f32) -> Div {
    let text: String = line.text.chars().take(LINE_MAX).collect();
    let base = div().h(px(row_h)).whitespace_nowrap().overflow_hidden();
    match line.row {
        Row::Section => base.text_color(rgb(0x8b949e)).child(text.to_uppercase()),
        Row::File => base
            .bg(rgb(0x21262d))
            .text_color(rgb(TEXT))
            .font_weight(gpui::FontWeight::BOLD)
            .child(text),
        Row::Context => base.text_color(rgb(TEXT)).child(text),
        row => {
            let (color, wash) = tint(row);
            let base = base.text_color(gpui::rgb(color));
            match wash {
                Some(wash) => base.bg(gpui::rgb(wash)).child(text),
                None => base.child(text),
            }
        }
    }
}

fn kind_name(panel: &Panel) -> &'static str {
    match panel.body {
        Body::Preview(_) => "Preview",
        Body::Diff(_) => "Diff",
    }
}

/// "812 B", "3.4 KB", "1.2 MB".
fn size_text(bytes: u64) -> String {
    match bytes {
        0..=1023 => format!("{bytes} B"),
        1024..=1_048_575 => format!("{:.1} KB", bytes as f64 / 1024.),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_too_long_for_the_box_ends_in_an_ellipsis() {
        assert_eq!(cut_to("abcdef", 4), "abc…");
        assert_eq!(cut_to("abcd", 4), "abcd");
        assert_eq!(cut_to("abc", 4), "abc");
        assert_eq!(cut_to("abcdef", 0), "…");
    }

    const UNSTAGED: &str = "diff --git a/src/one.rs b/src/one.rs\n\
index 111..222 100644\n--- a/src/one.rs\n+++ b/src/one.rs\n\
@@ -1,3 +1,3 @@ fn main\n keep\n-old line\n+new line\n+extra\n\
\\ No newline at end of file\n\
diff --git a/with space.txt b/with space.txt\nnew file mode 100644\nindex 000..333\n\
--- /dev/null\n+++ b/with space.txt\n@@ -0,0 +1 @@\n+hello\n\
diff --git a/pic.png b/pic.png\nindex 1..2 100644\nBinary files a/pic.png and b/pic.png differ\n";

    #[test]
    fn a_diff_reads_into_files_and_colored_lines() {
        let mut parsed = Parsed::default();
        parsed.add(UNSTAGED, false);
        let gone = "diff --git a/gone.txt b/gone.txt\ndeleted file mode 100644\n\
                    @@ -1 +0,0 @@\n-x\n";
        parsed.add(gone, true);

        let names: Vec<_> = parsed
            .files
            .iter()
            .map(|f| (f.name.as_str(), f.status, f.staged))
            .collect();
        assert_eq!(
            names,
            [
                ("src/one.rs", 'M', false),
                ("with space.txt", 'A', false),
                ("pic.png", 'M', false),
                ("gone.txt", 'D', true)
            ]
        );
        assert_eq!((parsed.files[0].added, parsed.files[0].removed), (2, 1));
        assert_eq!((parsed.files[1].added, parsed.files[1].removed), (1, 0));
        assert_eq!(parsed.summary(), "4 files  +3  -2");

        let rows: Vec<Row> = parsed.lines.iter().map(|l| l.row).collect();
        assert_eq!(
            &rows[..8],
            &[
                Row::Section,
                Row::File,
                Row::Hunk,
                Row::Context,
                Row::Del,
                Row::Add,
                Row::Add,
                Row::Note,
            ]
        );
        // The line a file starts at is its name's line.
        for file in &parsed.files {
            assert_eq!(parsed.lines[file.line].row, Row::File);
        }
        assert!(
            parsed
                .lines
                .iter()
                .any(|l| l.text == "Binary file changed.")
        );
    }

    #[test]
    fn nothing_changed_reads_as_empty_and_a_rename_is_named() {
        let mut parsed = Parsed::default();
        parsed.add("", false);
        assert!(parsed.is_empty() && parsed.lines.is_empty());

        let moved = "diff --git a/a.txt b/b.txt\nsimilarity index 100%\n\
                     rename from a.txt\nrename to b.txt\n";
        parsed.add(moved, false);
        assert_eq!(
            (parsed.files[0].name.as_str(), parsed.files[0].status),
            ("b.txt", 'R')
        );
        assert_eq!(parsed.lines[1].text, "b.txt (renamed)");
    }

    #[test]
    fn a_files_name_comes_out_of_its_header() {
        assert_eq!(name_in("a/x.rs b/x.rs"), "x.rs");
        assert_eq!(name_in("a/my file b/my file"), "my file");
        assert_eq!(name_in("a/old b/new"), "new");
    }

    #[test]
    fn a_text_file_is_read_by_lines_and_tabs_are_spread() {
        let dir = std::env::temp_dir().join(format!("aic-preview-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let text = dir.join("a.txt");
        std::fs::write(&text, "one\n\ttwo\nthree").unwrap();
        let preview = Preview::load(&text);
        let lines = vec!["one".into(), "    two".into(), "three".into()];
        assert_eq!(preview.what, What::Text { lines, cut: false });

        let binary = dir.join("b.bin");
        std::fs::write(&binary, [1u8, 0, 2]).unwrap();
        assert!(matches!(Preview::load(&binary).what, What::Note(_)));

        let picture = dir.join("p.png");
        image::RgbaImage::from_pixel(3, 2, image::Rgba([1, 2, 3, 255]))
            .save(&picture)
            .unwrap();
        assert_eq!(Preview::load(&picture).what, What::Picture { size: (3, 2) });

        assert!(matches!(
            Preview::load(&dir.join("missing.txt")).what,
            What::Note(_)
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn scrolling_stops_at_the_ends_and_files_are_jumped_to() {
        let mut parsed = Parsed::default();
        parsed.add(UNSTAGED, false);
        let total = parsed.lines.len();
        let mut panel = Panel::new(
            1,
            Body::Diff(Diff {
                folder: PathBuf::from("."),
                load: Load::Done,
                got: parsed.clone(),
            }),
        );
        panel.rows.set(5);

        panel.scroll_by(-3);
        assert_eq!(panel.top, 0);
        panel.scroll_by(1000);
        assert_eq!(panel.top, total - 5);
        panel.top = 0;

        let starts: Vec<usize> = parsed.files.iter().map(|f| f.line).collect();
        panel.jump_file(1);
        assert_eq!(panel.top, starts[0]);
        panel.jump_file(1);
        assert_eq!(panel.top, starts[1]);
        panel.jump_file(-1);
        assert_eq!(panel.top, starts[0]);
    }

    #[test]
    fn jumping_a_file_with_no_files_listed_does_nothing() {
        let folder = PathBuf::from(".");
        let empty = Diff {
            folder,
            load: Load::Reading,
            got: Parsed::default(),
        };
        let mut panel = Panel::new(1, Body::Diff(empty));
        panel.jump_file(1);
        panel.jump_file(-1);
        assert_eq!(panel.top, 0);
    }

    #[test]
    fn a_real_repository_gives_its_unstaged_and_staged_changes() {
        use std::process::Command;
        let dir = std::env::temp_dir().join(format!("aic-diff-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| {
            let ok = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .unwrap();
            assert!(
                ok.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&ok.stderr)
            );
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "t"]);
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(dir.join("b.txt"), "b\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "first"]);

        std::fs::write(dir.join("a.txt"), "one\nTWO\n").unwrap();
        std::fs::write(dir.join("b.txt"), "b\nmore\n").unwrap();
        run(&["add", "b.txt"]);

        let parsed = read_diff(&dir).unwrap();
        let seen: Vec<_> = parsed
            .files
            .iter()
            .map(|f| (f.name.as_str(), f.staged))
            .collect();
        assert_eq!(seen, [("a.txt", false), ("b.txt", true)]);
        assert!(
            parsed
                .lines
                .iter()
                .any(|l| l.row == Row::Add && l.text == "+TWO")
        );

        assert!(read_diff(&std::env::temp_dir().join("aic-not-a-repo-xyz")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
