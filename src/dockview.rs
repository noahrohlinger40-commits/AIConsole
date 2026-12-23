// 37. Drawing the right sidebar
//
// The tabs and the panels of dock.rs (36). Every row is clickable; the vault's rows can also be
// dragged onto a pane. Long text is cut before drawing, because gpui's own truncate only clips.

use std::time::SystemTime;

use gpui::{AnyElement, Context, Div, Render, SharedString, Stateful, Window, div, prelude::*, px};

use crate::dock::{
    DraggedSession, Found, PaneRow, Panel, ProcRow, SessionHit, Snapshot, Sort, sorted,
};
use crate::{AiConsole, Face, Status, ago, button, ellipsized, folder_name, icon, rgb};

const FACE: Face = (".SystemUIFont", 14.);
const DIM: u32 = 0x8b949e;

/// What the Find tab says before a search. It has to fit the panel's default width, where a
/// longer line was cut off.
const FIND_HINT: &str = "Enter searches files, panes, agents";
const EDGE: u32 = 0x30363d;
const RAISED: u32 = 0x21262d;

/// What follows the mouse while a session is dragged.
impl Render for DraggedSession {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(rgb(0x30363d))
            .text_color(rgb(crate::TEXT))
            .child(self.title.clone())
    }
}

/// "5m ago" for a time on disk.
fn age(time: SystemTime) -> String {
    ago(SystemTime::now()
        .duration_since(time)
        .map_or(0, |gone| gone.as_secs()))
}

/// 1.5 MB, 320 KB.
pub fn size_text(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{:.1} GB", bytes as f64 / f64::from(1u32 << 30))
    } else if bytes >= 1 << 20 {
        format!("{:.1} MB", bytes as f64 / f64::from(1u32 << 20))
    } else {
        format!("{} KB", bytes >> 10)
    }
}

/// A clickable row.
fn row(id: impl Into<gpui::ElementId>) -> Stateful<Div> {
    div()
        .id(id)
        .px_2()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .hover(|style| style.bg(rgb(RAISED)))
}

fn note(text: &str, cx: &gpui::App, width: f32) -> Div {
    div()
        .px_2()
        .py_1()
        .text_color(rgb(DIM))
        .child(ellipsized(text, px(width), FACE, cx))
}

impl AiConsole {
    /// The dock: tabs on top, the panel under them. None while it is closed.
    pub fn dock_view(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        if !self.dock.open {
            return None;
        }
        let width = self.dock.config.width;
        let inside = width - 28.;

        let tabs: Vec<_> = self
            .dock
            .tabs()
            .into_iter()
            .map(|panel| {
                let shown = panel == self.dock.panel;
                let tab = div()
                    .id(("dock-tab", panel as usize))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .text_sm()
                    .text_color(rgb(if shown { crate::TEXT } else { DIM }))
                    .when(shown, |tab| tab.bg(rgb(RAISED)))
                    .hover(|style| style.bg(rgb(0x30363d)))
                    .child(panel.title());
                tab.on_click(cx.listener(move |console, _, window, cx| {
                    console.dock_show(panel, cx);
                    window.focus(&console.focus);
                    cx.notify();
                }))
            })
            .collect();

        let close = icon("dock-close", "×", crate::CLOSE_HOVER).on_click(cx.listener(
            |console, _, window, cx| {
                console.dock.open = false;
                console.dock.typing = false;
                window.focus(&console.focus);
                cx.notify();
            },
        ));
        let top = div()
            .flex()
            .items_center()
            .gap_1()
            .p_1()
            .border_b_1()
            .border_color(rgb(EDGE))
            .child(div().flex().flex_wrap().flex_1().gap_1().children(tabs))
            .child(close);

        let body = match self.dock.panel {
            Panel::Files => self.files_panel(inside, cx),
            Panel::Find => self.find_panel(inside, cx),
            Panel::Sessions => self.sessions_panel(inside, cx),
            Panel::Feed => self.feed_panel(inside, cx),
            Panel::Tasks => self.tasks_panel(inside, cx),
            Panel::Vault => self.vault_panel(inside, cx),
            Panel::Todo => self.todo_panel(inside, cx),
            Panel::Inbox => self.inbox_panel(inside, cx),
        };
        let problem = self.dock.note.clone().map(|text| {
            div()
                .px_2()
                .text_xs()
                .text_color(rgb(0xf85149))
                .child(ellipsized(&text, px(inside), FACE, cx))
        });

        Some(
            div()
                .id("dock")
                .flex_none()
                .w(px(width))
                .h_full()
                .flex()
                .flex_col()
                .border_l_1()
                .border_color(rgb(EDGE))
                .bg(rgb(0x161b22))
                .text_color(rgb(crate::TEXT))
                .text_sm()
                .child(top)
                .children(problem)
                .child(
                    div()
                        .id(("dock-body", self.dock.panel as usize))
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .p_1()
                        .child(body),
                ),
        )
    }

    /// The box at the top of a panel that types: its words, a ▏ while it has the keys.
    fn dock_input(
        &self,
        text: &str,
        hint: &str,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let keys = self.dock.typing;
        let shown = if text.is_empty() && !keys {
            div().text_color(rgb(0x6e7681)).child(hint.to_string())
        } else {
            let mark = if keys { "▏" } else { "" };
            div().child(crate::sidebar::tail_fit(
                &format!("{text}{mark}"),
                px(width - 16.),
                FACE,
                cx,
            ))
        };
        div()
            .id("dock-input")
            .mx_1()
            .mb_1()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(rgb(if keys { 0x388bfd } else { EDGE }))
            .bg(rgb(0x0d1117))
            .cursor_text()
            .child(shown)
            .on_click(cx.listener(|console, _, window, cx| {
                console.dock.typing = true;
                window.focus(&console.focus);
                cx.notify();
            }))
    }

    fn files_panel(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let root = self.diff_folder();
        let rows = self
            .dock
            .files
            .borrow_mut()
            .rows(&root, &self.dock.expanded);

        let items: Vec<_> = rows
            .into_iter()
            .enumerate()
            .map(|(index, file)| {
                let mark = match (file.dir, file.open) {
                    (true, true) => "▾ ",
                    (true, false) => "▸ ",
                    _ => "  ",
                };
                let name = format!("{mark}{}", folder_name(&file.path));
                let indent = 4. + 12. * file.depth as f32;
                let path = file.path.clone();
                let dir = file.dir;
                row(("dock-file", index))
                    .pl(px(indent))
                    .child(ellipsized(&name, px(width - indent), FACE, cx))
                    .on_click(cx.listener(move |console, _, window, cx| {
                        if dir {
                            if !console.dock.expanded.remove(&path) {
                                console.dock.expanded.insert(path.clone());
                            }
                        } else if let Err(why) = console.open_preview(&path, console.focused_pane())
                        {
                            console.problem = Some(why.into());
                        }
                        console.dock.typing = false;
                        window.focus(&console.focus);
                        cx.notify();
                    }))
            })
            .collect();

        let empty = items
            .is_empty()
            .then(|| note("Nothing in this folder.", cx, width));
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .px_2()
                    .py_1()
                    .text_color(rgb(DIM))
                    .child(crate::sidebar::tail_fit(
                        &root.display().to_string(),
                        px(width),
                        FACE,
                        cx,
                    )),
            )
            .children(items)
            .children(empty)
    }

    fn find_panel(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let find = &self.dock.find;
        let mut list = div().flex().flex_col();

        let status = match (&find.typed.asked, find.typed.busy) {
            (None, _) => FIND_HINT.to_string(),
            (Some(_), true) => "Searching…".to_string(),
            (Some(_), false) => format!(
                "{} files, {} pane lines, {} sessions",
                find.files.len(),
                find.panes.len(),
                find.sessions.len()
            ),
        };

        let heading = |text: &str| {
            div()
                .px_2()
                .pt_2()
                .text_xs()
                .text_color(rgb(DIM))
                .child(text.to_string())
        };

        if !find.files.is_empty() {
            list = list.child(heading("FILES"));
            for (index, hit) in find.files.iter().enumerate() {
                let name = hit
                    .path
                    .strip_prefix(&find.root)
                    .unwrap_or(&hit.path)
                    .display()
                    .to_string();
                let path = hit.path.clone();
                list = list.child(
                    row(("dock-find-file", index))
                        .child(ellipsized(
                            &format!("{name}:{}", hit.line),
                            px(width),
                            FACE,
                            cx,
                        ))
                        .child(div().text_xs().text_color(rgb(DIM)).child(ellipsized(
                            &hit.text,
                            px(width),
                            FACE,
                            cx,
                        )))
                        .on_click(cx.listener(move |console, _, window, cx| {
                            if let Err(why) = console.open_preview(&path, console.focused_pane()) {
                                console.problem = Some(why.into());
                            }
                            window.focus(&console.focus);
                            cx.notify();
                        })),
                );
            }
        }

        if !find.panes.is_empty() {
            list = list.child(heading("PANES"));
            for (index, hit) in find.panes.iter().enumerate() {
                let chat = hit.chat;
                list = list.child(
                    row(("dock-find-pane", index))
                        .child(ellipsized(
                            &format!("{} · line {}", hit.name, hit.line),
                            px(width),
                            FACE,
                            cx,
                        ))
                        .child(div().text_xs().text_color(rgb(DIM)).child(ellipsized(
                            &hit.text,
                            px(width),
                            FACE,
                            cx,
                        )))
                        .on_click(cx.listener(move |console, _, window, cx| {
                            console.focus_chat(chat);
                            window.focus(&console.focus);
                            cx.notify();
                        })),
                );
            }
        }

        if !find.sessions.is_empty() {
            list = list.child(heading("AGENT SESSIONS"));
            for (index, hit) in find.sessions.iter().enumerate() {
                list = list.child(self.session_row(("dock-find-session", index), hit, width, cx));
            }
        }

        div()
            .flex()
            .flex_col()
            .child(self.dock_input(&find.typed.text, "Search everywhere", width, cx))
            .child(note(&status, cx, width))
            .child(list)
    }

    /// One past session as a row: click resumes it in a new terminal, drag it onto a pane.
    fn session_row(
        &self,
        id: (&'static str, usize),
        hit: &SessionHit,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let found = &hit.found;
        let title = if found.title.is_empty() {
            found.id.clone()
        } else {
            found.title.clone()
        };
        let meta = format!(
            "{} · {} · {}",
            found.agent,
            folder_name(std::path::Path::new(&found.folder)),
            age(found.modified)
        );
        self.found_row(id, found, &title, &meta, Some(&hit.snippet), width, cx)
    }

    #[allow(clippy::too_many_arguments)]
    fn found_row(
        &self,
        id: (&'static str, usize),
        found: &Found,
        title: &str,
        meta: &str,
        snippet: Option<&str>,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let dragged = DraggedSession {
            agent: found.agent,
            id: found.id.clone(),
            folder: found.folder.clone(),
            title: SharedString::from(ellipsized(title, px(240.), FACE, cx)),
        };
        let (agent, session, folder) = (found.agent, found.id.clone(), found.folder.clone());

        row(id)
            .child(ellipsized(title, px(width), FACE, cx))
            .child(div().text_xs().text_color(rgb(DIM)).child(ellipsized(
                meta,
                px(width),
                FACE,
                cx,
            )))
            .children(snippet.map(|text| {
                div().text_xs().text_color(rgb(0x6cb6ff)).child(ellipsized(
                    text,
                    px(width),
                    FACE,
                    cx,
                ))
            }))
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            .on_click(cx.listener(move |console, _, window, cx| {
                console.resume_found(agent, &session, &folder, None, cx);
                window.focus(&console.focus);
                cx.notify();
            }))
    }

    fn sessions_panel(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let mut list = div().flex().flex_col();

        for workspace in &self.workspaces {
            let mut section = Vec::new();
            for id in workspace.chats() {
                let Some(chat) = self.chats.iter().find(|chat| chat.id == id) else {
                    continue;
                };
                let status = chat.status;
                let dot = div().flex_none().text_color(rgb(status.color())).child("●");
                let last = chat.last.to_string();
                let line = if last.is_empty() {
                    status.label().to_string()
                } else {
                    format!("{} · {last}", status.label())
                };
                section.push(
                    row(("dock-session", id as usize))
                        .child(div().flex().gap_2().child(dot).child(ellipsized(
                            &chat.label(),
                            px(width - 24.),
                            FACE,
                            cx,
                        )))
                        .child(
                            div()
                                .pl_4()
                                .text_xs()
                                .text_color(rgb(DIM))
                                .child(ellipsized(&line, px(width - 24.), FACE, cx)),
                        )
                        .on_click(cx.listener(move |console, _, window, cx| {
                            console.focus_chat(id);
                            console.mark_read(id);
                            window.focus(&console.focus);
                            cx.notify();
                        })),
                );
            }
            if section.is_empty() {
                continue;
            }
            let title = workspace.title().to_string();
            list = list
                .child(
                    div()
                        .px_2()
                        .pt_2()
                        .text_xs()
                        .text_color(rgb(DIM))
                        .child(title.to_uppercase()),
                )
                .children(section);
        }
        list
    }

    fn feed_panel(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let clear =
            button("dock-feed-clear", "Clear all").on_click(cx.listener(|console, _, _, cx| {
                console.notes.clear();
                console.chats.iter_mut().for_each(|chat| chat.unread = 0);
                cx.notify();
            }));

        let items: Vec<_> = self
            .notes
            .iter()
            .enumerate()
            .rev()
            .map(|(index, item)| {
                let chat = item.chat;
                let title = if item.title.is_empty() {
                    item.body.clone()
                } else {
                    item.title.clone()
                };
                let head = format!("{} · {}", item.chat_name, ago(item.at.elapsed().as_secs()));
                row(("dock-feed", index))
                    .child(div().text_xs().text_color(rgb(DIM)).child(ellipsized(
                        &head,
                        px(width),
                        FACE,
                        cx,
                    )))
                    .child(ellipsized(&title, px(width), FACE, cx))
                    .on_click(cx.listener(move |console, _, window, cx| {
                        console.focus_chat(chat);
                        console.mark_read(chat);
                        window.focus(&console.focus);
                        cx.notify();
                    }))
            })
            .collect();

        let empty = items.is_empty().then(|| note("Nothing yet.", cx, width));
        div()
            .flex()
            .flex_col()
            .child(div().p_1().child(clear))
            .children(items)
            .children(empty)
    }

    fn tasks_panel(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let sort_button = |label: &'static str, sort: Sort| {
            let on = self.dock.sort == sort;
            div()
                .id(("dock-sort", sort as usize))
                .px_2()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .text_xs()
                .text_color(rgb(if on { crate::TEXT } else { DIM }))
                .when(on, |button| button.bg(rgb(RAISED)))
                .child(label)
                .on_click(cx.listener(move |console, _, _, cx| {
                    console.dock.sort = sort;
                    cx.notify();
                }))
        };
        let controls = div()
            .flex()
            .items_center()
            .gap_1()
            .px_1()
            .child(div().text_xs().text_color(rgb(DIM)).child("Sort"))
            .child(sort_button("Order", Sort::Order))
            .child(sort_button("Memory", Sort::Memory))
            .child(sort_button("CPU", Sort::Cpu));

        let Some((snapshot, at)) = &self.dock.snapshot else {
            return div()
                .flex()
                .flex_col()
                .child(controls)
                .child(note("Looking…", cx, width));
        };

        let Snapshot {
            panes,
            app,
            webviews,
        } = snapshot.clone();
        let mut list = div().flex().flex_col().child(controls);

        if let Some(app) = &app {
            list = list.child(self.proc_line("dock-app", app, "AIConsole", false, width, cx));
        }
        for pane in sorted(panes, self.dock.sort) {
            list = list.child(self.pane_block(&pane, width, cx));
        }
        if !webviews.is_empty() {
            let total: u64 = webviews.iter().map(|proc| proc.memory).sum();
            let pages: Vec<String> = self
                .web
                .list
                .iter()
                .map(|page| page.label().to_string())
                .collect();
            let head = format!(
                "WEB PAGES · {} helpers · {}",
                webviews.len(),
                size_text(total)
            );
            list = list.child(
                div()
                    .px_2()
                    .pt_2()
                    .text_xs()
                    .text_color(rgb(DIM))
                    .child(head),
            );
            if !pages.is_empty() {
                list = list.child(note(&pages.join(", "), cx, width));
            }
            for (index, proc) in webviews.iter().enumerate() {
                list = list.child(self.proc_line(
                    ("dock-web", index),
                    proc,
                    &proc.name,
                    true,
                    width,
                    cx,
                ));
            }
        }

        let waited = format!(
            "Looks again every 2 s · last look {}",
            ago(at.elapsed().as_secs())
        );
        list.child(note(&waited, cx, width))
    }

    /// One pane in the manager: its name and total, then its programs.
    fn pane_block(&self, pane: &PaneRow, width: f32, cx: &mut Context<Self>) -> Div {
        let chat = pane.chat;
        let agent = pane
            .agent
            .as_ref()
            .map(|agent| format!(" · {agent} agent"))
            .unwrap_or_default();
        let head = format!("{}{agent}", pane.name);
        let totals = format!(
            "{} · {:.0}% CPU · {} programs",
            size_text(pane.memory()),
            pane.percent(),
            pane.procs.len()
        );

        let header = row(("dock-pane", chat as usize))
            .child(ellipsized(&head, px(width), FACE, cx))
            .child(div().text_xs().text_color(rgb(DIM)).child(ellipsized(
                &format!("{} · {totals}", pane.workspace),
                px(width),
                FACE,
                cx,
            )))
            .on_click(cx.listener(move |console, _, window, cx| {
                console.focus_chat(chat);
                window.focus(&console.focus);
                cx.notify();
            }));

        let procs: Vec<_> = pane
            .procs
            .iter()
            .map(|proc| {
                self.proc_line(
                    ("dock-proc", proc.pid as usize),
                    proc,
                    &proc.name,
                    true,
                    width,
                    cx,
                )
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .child(div().pt_1())
            .child(header)
            .children(procs)
    }

    /// A program: indented by its depth, name, memory and CPU, and a × that ends it.
    fn proc_line(
        &self,
        id: impl Into<gpui::ElementId>,
        proc: &ProcRow,
        name: &str,
        can_end: bool,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let pid = proc.pid;
        let figures = format!("{} · {:.0}%", size_text(proc.memory), proc.percent);
        let indent = 12. + 10. * proc.depth as f32;
        let label = format!("{name} ({pid})");

        let end = can_end.then(|| {
            icon(("dock-end", pid as usize), "×", crate::CLOSE_HOVER).on_click(cx.listener(
                move |console, _, _, cx| {
                    console.end_listed(pid, cx);
                    cx.stop_propagation();
                    cx.notify();
                },
            ))
        });

        div()
            .id(id)
            .flex()
            .items_center()
            .gap_1()
            .pl(px(indent))
            .pr_1()
            .text_xs()
            .child(
                div()
                    .flex_1()
                    .child(ellipsized(&label, px(width - indent - 130.), FACE, cx)),
            )
            .child(div().flex_none().text_color(rgb(DIM)).child(figures))
            .children(end)
    }

    fn vault_panel(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let vault = &self.dock.vault;
        let searched = vault
            .typed
            .asked
            .as_ref()
            .is_some_and(|asked| !asked.is_empty());

        let (status, items): (String, Vec<AnyElement>) = if searched {
            let status = if vault.typed.busy {
                "Searching what was said…".to_string()
            } else if vault.hits.is_empty() {
                "No session says that".to_string()
            } else {
                format!("{} sessions · click or drag to resume", vault.hits.len())
            };
            let items = vault
                .hits
                .iter()
                .enumerate()
                .map(|(index, hit)| {
                    self.session_row(("dock-vault", index), hit, width, cx)
                        .into_any_element()
                })
                .collect();
            (status, items)
        } else {
            let status = if vault.loaded && vault.recent.is_empty() {
                "No Claude or Codex sessions found on this PC".to_string()
            } else {
                "Enter searches what was said. Newest:".to_string()
            };
            let items = vault
                .recent
                .iter()
                .enumerate()
                .map(|(index, found)| {
                    let title = if found.title.is_empty() {
                        found.id.clone()
                    } else {
                        found.title.clone()
                    };
                    let meta = format!(
                        "{} · {} · {}",
                        found.agent,
                        folder_name(std::path::Path::new(&found.folder)),
                        age(found.modified)
                    );
                    self.found_row(
                        ("dock-recent", index),
                        found,
                        &title,
                        &meta,
                        None,
                        width,
                        cx,
                    )
                    .into_any_element()
                })
                .collect();
            (status, items)
        };

        div()
            .flex()
            .flex_col()
            .child(self.dock_input(&vault.typed.text, "Search past agent sessions", width, cx))
            .child(note(&status, cx, width))
            .children(items)
    }

    fn todo_panel(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let folder = self.workspaces[self.active].folder.display().to_string();
        let mine: Vec<_> = self
            .dock
            .todos
            .iter()
            .enumerate()
            .filter(|(_, todo)| todo.folder == folder)
            .collect();

        let items: Vec<_> = mine
            .iter()
            .map(|&(index, todo)| {
                let done = todo.done;
                let sign = if done { "☑ " } else { "☐ " };
                let text = format!("{sign}{}", todo.text);
                let remove = icon(("dock-todo-x", index), "×", crate::CLOSE_HOVER).on_click(
                    cx.listener(move |console, _, _, cx| {
                        if index < console.dock.todos.len() {
                            console.dock.todos.remove(index);
                            console.save_todos_now();
                        }
                        cx.stop_propagation();
                        cx.notify();
                    }),
                );
                row(("dock-todo", index))
                    .flex()
                    .items_center()
                    .text_color(rgb(if done { DIM } else { crate::TEXT }))
                    .child(
                        div()
                            .flex_1()
                            .child(ellipsized(&text, px(width - 30.), FACE, cx)),
                    )
                    .child(remove)
                    .on_click(cx.listener(move |console, _, window, cx| {
                        if let Some(todo) = console.dock.todos.get_mut(index) {
                            todo.done = !todo.done;
                            console.save_todos_now();
                        }
                        window.focus(&console.focus);
                        cx.notify();
                    }))
            })
            .collect();

        let open = mine.iter().filter(|(_, todo)| !todo.done).count();
        let status = format!(
            "{open} open in {} · Enter adds one",
            crate::folder_name(std::path::Path::new(&folder))
        );
        div()
            .flex()
            .flex_col()
            .child(self.dock_input(&self.dock.todo, "Add a todo", width, cx))
            .child(note(&status, cx, width))
            .children(items)
    }

    /// What is waiting on him: agents that need him, ones that stopped on an error, messages
    /// other agents left, and finished turns he has not looked at.
    fn inbox_panel(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let mut list = div().flex().flex_col();
        let mut count = 0;

        let heading = |text: &str| {
            div()
                .px_2()
                .pt_2()
                .text_xs()
                .text_color(rgb(DIM))
                .child(text.to_string())
        };
        let kinds = [
            (Status::NeedsYou, "NEEDS YOU"),
            (Status::Error, "STOPPED ON AN ERROR"),
            (Status::Done, "FINISHED"),
        ];
        for (status, title) in kinds {
            let waiting: Vec<_> = self
                .chats
                .iter()
                .filter(|chat| chat.status == status)
                .collect();
            if waiting.is_empty() {
                continue;
            }
            list = list.child(heading(title));
            for chat in waiting {
                count += 1;
                let id = chat.id;
                list = list.child(
                    row(("dock-inbox", id as usize))
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(div().flex_none().text_color(rgb(status.color())).child("●"))
                                .child(ellipsized(&chat.label(), px(width - 24.), FACE, cx)),
                        )
                        .child(
                            div()
                                .pl_4()
                                .text_xs()
                                .text_color(rgb(DIM))
                                .child(ellipsized(&chat.last, px(width - 24.), FACE, cx)),
                        )
                        .on_click(cx.listener(move |console, _, window, cx| {
                            console.focus_chat(id);
                            console.mark_read(id);
                            window.focus(&console.focus);
                            cx.notify();
                        })),
                );
            }
        }

        let mut messages = Vec::new();
        for chat in &self.chats {
            for (index, message) in chat.agent_state.inbox.iter().enumerate() {
                messages.push((chat.id, chat.label().to_string(), index, message));
            }
        }
        if !messages.is_empty() {
            list = list.child(heading("MESSAGES FROM OTHER AGENTS"));
        }
        for (to, to_name, index, message) in messages {
            count += 1;
            let head = format!("{} to {to_name}", message.name);
            let dismiss = icon(
                ("dock-msg-x", (to as usize) * 100 + index),
                "×",
                crate::CLOSE_HOVER,
            )
            .on_click(cx.listener(move |console, _, _, cx| {
                if let Some(chat) = console.chats.iter_mut().find(|chat| chat.id == to)
                    && index < chat.agent_state.inbox.len()
                {
                    chat.agent_state.inbox.remove(index);
                }
                cx.stop_propagation();
                cx.notify();
            }));
            list = list.child(
                row(("dock-msg", (to as usize) * 100 + index))
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .child(div().text_xs().text_color(rgb(DIM)).child(ellipsized(
                                &head,
                                px(width - 30.),
                                FACE,
                                cx,
                            )))
                            .child(ellipsized(&message.text, px(width - 30.), FACE, cx)),
                    )
                    .child(dismiss)
                    .on_click(cx.listener(move |console, _, window, cx| {
                        console.focus_chat(to);
                        console.mark_read(to);
                        window.focus(&console.focus);
                        cx.notify();
                    })),
            );
        }

        if count == 0 {
            list = list.child(note("Nothing is waiting on you.", cx, width));
        }
        list
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_find_hint_fits_the_panel() {
        assert!(FIND_HINT.chars().count() <= 40, "{FIND_HINT}");
    }

    #[test]
    fn sizes_read_in_the_unit_people_expect() {
        assert_eq!(size_text(512 * 1024), "512 KB");
        assert_eq!(size_text(3 * 1024 * 1024 / 2), "1.5 MB");
        assert_eq!(size_text(5 << 30), "5.0 GB");
    }
}
