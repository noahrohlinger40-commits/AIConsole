// 33. More commands for the command line and the socket
//
// What cmux's CLI has that cli.rs did not: moving between panes by direction, resizing,
// respawning, reading the selection, tab and workspace actions, reordering, closing windows,
// ports and processes, agent sleep and wake. cmux's docs name only some of these (see
// cmux.com/docs/api); the rest are named the way its surface.*, pane.* and workspace.* are.
//
// Three kinds run here:
//   1. The app side, `more_method`, answers a request on the window thread.
//   2. `build` turns a command line into such a request (cli.rs calls it first).
//   3. `cli_side` runs on the command line's own side, because it reads files (themes,
//      config, import) or reaches two windows at once (find-window, move-workspace-to-window).
// A command is added with one entry in HELP, one arm in `build` and one in `more_method`,
// and its method name in METHODS.

use std::path::{Path, PathBuf};
use std::time::Instant;

use gpui::Context;
use serde_json::{Map, Value, json};

use crate::AiConsole;
use crate::cli::{
    Target, ask, direction_named, find_port_for, given, live_windows, number_param, parse_color,
    split_args, text_param,
};

/// The commands below, as cli.rs lists its own: name, arguments, what it does.
pub const HELP: &[crate::cli::Entry] = &[
    (
        "current",
        "",
        "one line: the window, workspace, pane and tab that have the keys",
    ),
    (
        "new-pane",
        "[--type terminal|browser] [--direction left|right|up|down] [--url U] [--command C]",
        "split a new pane off this one (a browser opens beside it, whatever the direction)",
    ),
    (
        "last-pane",
        "",
        "go back to the pane that had the keys before this one",
    ),
    (
        "resize-pane",
        "left|right|up|down [--pane N] [--amount N]",
        "move a divider of a pane",
    ),
    (
        "respawn-pane",
        "[--pane N] [--command C]",
        "end a pane's program and start it again",
    ),
    (
        "read-selection",
        "[--chat N]",
        "print the text picked with the mouse in a pane",
    ),
    (
        "clear-history",
        "[--chat N]",
        "drop a pane's scrollback and keep what it shows",
    ),
    (
        "refresh-surfaces",
        "",
        "redraw every tab and look up each folder, branch and port now",
    ),
    (
        "jump-to-last-prompt",
        "",
        "focus the pane where an agent was last sent a message",
    ),
    (
        "jump-to-prompt",
        "up|down [--chat N]",
        "scroll to the shell's previous or next prompt",
    ),
    (
        "tab-action",
        "ACTION [--surface N] [--title T]",
        concat!(
            "do one thing to a tab: rename, clear-name, close, close-others, close-left, ",
            "close-right, new-terminal-right, move-left, move-right, mark-read, mark-unread",
        ),
    ),
    (
        "move-tab-to-new-workspace",
        "[--surface N]",
        "take a tab out into a workspace of its own",
    ),
    (
        "reorder-workspace",
        "[--workspace N] --index N | --before N | --after N",
        "move a workspace to another place in the list",
    ),
    (
        "workspace-action",
        "ACTION [--workspace N] [--title T] [--color C] [--description D]",
        concat!(
            "do one thing to a workspace: pin, unpin, rename, clear-name, move-up, move-down, ",
            "move-top, close-others, close-above, close-below, mark-read, mark-unread, ",
            "set-color, clear-color, set-description, clear-description",
        ),
    ),
    (
        "move-workspace-to-window",
        "--workspace N --window M [--from K]",
        "move a workspace to window M (its programs start again there, agents resume)",
    ),
    (
        "close-window",
        "[--window N] [--force]",
        "close a window (--force for the only one)",
    ),
    (
        "current-window",
        "[--window N]",
        "show a window's number, workspaces and chats",
    ),
    (
        "find-window",
        "[--content] QUERY",
        "list the windows with a workspace, pane or folder named like QUERY (or text on screen)",
    ),
    (
        "reload-config",
        "",
        "read aiconsole.json and the Ghostty config again, and list problems",
    ),
    (
        "config",
        "path | get KEY | set KEY VALUE | doctor",
        "show where the settings are, read or write one (SECTION.KEY), or check them",
    ),
    (
        "themes",
        "list | current | set NAME | import FILE [--name N]",
        "terminal themes (Ghostty theme files in the themes folder)",
    ),
    (
        "import",
        "windows-terminal [--file F] [--dry-run]",
        "copy Windows Terminal's font, cursor, padding and colors into aiconsole.json",
    ),
    ("ports", "", "list the ports each pane's programs listen on"),
    (
        "proc",
        "[--chat N]",
        "list the programs running in a pane (every pane when left off)",
    ),
    (
        "top",
        "",
        "for each pane: programs, threads, CPU time and memory",
    ),
    (
        "canvas",
        "on|off|toggle|overview|tidy",
        "the canvas layout: free boxes, an overview of every pane, tidy back into a grid",
    ),
    (
        "save-layout",
        "NAME",
        "save this workspace's panes and splits as a layout template (the same name replaces it)",
    ),
    (
        "select-layout",
        "NAME",
        "start a saved layout as a workspace (an empty workspace takes it in place)",
    ),
    ("layouts", "", "list the saved layouts"),
    (
        "sidebar",
        "templates|list|new NAME [--from T] [--force]|validate NAME|select NAME|default",
        "custom sidebars: JSON files in the sidebars folder that replace the workspace list",
    ),
];

/// The methods the app answers here, for `capabilities`.
pub const METHODS: &[&str] = &[
    "system.current",
    "pane.create",
    "pane.last",
    "pane.resize",
    "pane.respawn",
    "pane.focus_direction",
    "surface.read_selection",
    "surface.clear_history",
    "surface.refresh",
    "pane.jump_to_last_prompt",
    "pane.jump_to_prompt",
    "surface.action",
    "surface.move_to_new_workspace",
    "workspace.reorder",
    "workspace.action",
    "workspace.export",
    "workspace.import",
    "window.close",
    "config.reload",
    "system.ports",
    "system.processes",
    "system.top",
    "agent.sleep",
    "agent.wake",
    "workspace.canvas",
    "layout.save",
    "layout.select",
    "layout.list",
    "sidebar.call",
];

/// The commands that run on the command line's side (see `cli_side`).
pub fn is_cli_side(name: &str) -> bool {
    matches!(
        name,
        "themes" | "import" | "config" | "find-window" | "move-workspace-to-window"
    )
}

// 33.1 Command line to request

/// A short word for a side: left, right, up or down, also tmux's -L -R -U -D.
fn side(word: &str) -> Option<&'static str> {
    match word {
        "left" | "-L" => Some("left"),
        "right" | "-R" => Some("right"),
        "up" | "-U" => Some("up"),
        "down" | "-D" => Some("down"),
        _ => None,
    }
}

/// The method and params a command line of this file's commands means. None for any other
/// command, so cli.rs goes on to its own table.
pub fn build(
    command: &str,
    words: &[&str],
    flags: &Map<String, Value>,
    chat: Option<&str>,
) -> Option<Result<(&'static str, Value), String>> {
    let flag = |name: &str| flags.get(name).cloned();
    let named = || {
        ["chat", "surface", "panel"]
            .iter()
            .find_map(|name| flag(name))
    };
    let own = || named().or_else(|| chat.map(|chat| json!(chat)));
    let target = || own().ok_or_else(|| "which chat? use --chat N".to_string());
    let first = words.first().copied();
    let after_first = || words.iter().skip(1).copied().collect::<Vec<_>>().join(" ");
    let sub = |names: [&str; 2]| {
        first
            .filter(|word| names.contains(word))
            .ok_or_else(|| format!("say {} or {}", names[0], names[1]))
    };

    let call: Result<(&'static str, Value), String> = match command {
        "current" => Ok(("system.current", json!({ "chat": own() }))),

        // A direction (as a word or --direction) moves the keys that way; a number is a pane.
        "focus-pane" => {
            let way = flag("direction").and_then(|way| way.as_str().map(String::from));
            let way = way
                .or_else(|| first.map(String::from))
                .filter(|way| side(way).is_some());
            let way = way.as_deref().and_then(side)?;
            Ok((
                "pane.focus_direction",
                json!({ "chat": own(), "direction": way }),
            ))
        }

        "new-pane" => {
            let way = flag("direction").and_then(|way| way.as_str().map(String::from));
            let params = json!({
                "chat": own(), "type": flag("type"), "url": flag("url"),
                "command": flag("command"),
                "direction": way.unwrap_or_else(|| "right".into()),
            });
            Ok(("pane.create", params))
        }
        "last-pane" => Ok(("pane.last", json!({ "chat": own() }))),
        "resize-pane" => {
            let way = flag("direction").and_then(|way| way.as_str().map(String::from));
            let way = way.or_else(|| first.map(String::from));
            match way.as_deref().and_then(side) {
                Some(way) => {
                    let params = json!({
                        "chat": own(), "pane": flag("pane"), "direction": way,
                        "amount": flag("amount"),
                    });
                    Ok(("pane.resize", params))
                }
                None => Err("which way? say left, right, up or down".into()),
            }
        }
        "respawn-pane" => {
            let params = json!({ "chat": own(), "pane": flag("pane"), "command": flag("command") });
            Ok(("pane.respawn", params))
        }

        "read-selection" => {
            target().map(|chat| ("surface.read_selection", json!({ "chat": chat })))
        }
        "clear-history" => target().map(|chat| ("surface.clear_history", json!({ "chat": chat }))),
        "refresh-surfaces" => Ok(("surface.refresh", json!({}))),
        "jump-to-last-prompt" => Ok(("pane.jump_to_last_prompt", json!({}))),
        "jump-to-prompt" => match first
            .and_then(side)
            .filter(|way| matches!(*way, "up" | "down"))
        {
            Some(way) => target().map(|chat| {
                (
                    "pane.jump_to_prompt",
                    json!({ "chat": chat, "up": way == "up" }),
                )
            }),
            None => Err("say up or down".into()),
        },

        "tab-action" => {
            let action = flag("action").or_else(|| first.map(|word| json!(word)));
            let title = flag("title").unwrap_or_else(|| json!(after_first()));
            match action {
                Some(action) => {
                    let params = json!({ "chat": own(), "action": action, "title": title });
                    Ok(("surface.action", params))
                }
                None => Err("which action? give its name".into()),
            }
        }
        "move-tab-to-new-workspace" => {
            Ok(("surface.move_to_new_workspace", json!({ "chat": own() })))
        }

        "reorder-workspace" => {
            let workspace = flag("workspace").or_else(|| first.map(|word| json!(word)));
            let params = json!({
                "workspace": workspace, "index": flag("index"),
                "before": flag("before"), "after": flag("after"),
            });
            Ok(("workspace.reorder", params))
        }
        "workspace-action" => {
            let action = flag("action").or_else(|| first.map(|word| json!(word)));
            let title = flag("title").unwrap_or_else(|| json!(after_first()));
            match action {
                Some(action) => {
                    let params = json!({
                        "workspace": flag("workspace"), "chat": own(), "action": action,
                        "title": title, "color": flag("color"),
                        "description": flag("description"),
                    });
                    Ok(("workspace.action", params))
                }
                None => Err("which action? give its name".into()),
            }
        }

        "close-window" => Ok(("window.close", json!({ "force": flag("force") }))),
        "current-window" => Ok(("window.info", json!({}))),
        "reload-config" => Ok(("config.reload", json!({}))),
        "ports" => Ok(("system.ports", json!({}))),
        "proc" => Ok(("system.processes", json!({ "chat": named() }))),
        "top" => Ok(("system.top", json!({}))),

        // The canvas, layout templates and custom sidebars (see 38 to 40).
        "canvas" => {
            let action = flag("action").or_else(|| first.map(|word| json!(word)));
            Ok((
                "workspace.canvas",
                json!({ "action": action.unwrap_or_else(|| json!("toggle")) }),
            ))
        }
        "save-layout" | "select-layout" => {
            let name = flag("name").unwrap_or_else(|| json!(words.join(" ")));
            let method = if command == "save-layout" {
                "layout.save"
            } else {
                "layout.select"
            };
            Ok((method, json!({ "name": name })))
        }
        "layouts" => Ok(("layout.list", json!({}))),
        "sidebar" => {
            let name = flag("name").or_else(|| words.get(1).map(|word| json!(word)));
            let params = json!({
                "action": first, "name": name, "from": flag("from"), "force": flag("force"),
            });
            Ok(("sidebar.call", params))
        }

        // Only sleep and wake: agent message, inbox and sessions are agentcli.rs's (see 35).
        "agent" if matches!(first, Some("sleep" | "wake")) => {
            let chat = named().or_else(|| words.get(1).map(|word| json!(word)));
            let chat = chat.or_else(own);
            match sub(["sleep", "wake"]) {
                Ok("sleep") => chat
                    .ok_or("which chat? use --chat N".into())
                    .map(|c| ("agent.sleep", json!({ "chat": c }))),
                Ok(_) => chat
                    .ok_or("which chat? use --chat N".into())
                    .map(|c| ("agent.wake", json!({ "chat": c }))),
                Err(message) => Err(message),
            }
        }
        _ => return None,
    };
    Some(call)
}

// 33.2 Results as text

/// A result of this file's methods as plain text. None for any other method.
pub fn render(method: &str, result: &Value) -> Option<String> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    let rows = |value: &Value| value.as_array().cloned().unwrap_or_default();

    let shown = match method {
        "system.current" => {
            let (w, s) = (&result["window"], &result["workspace"]);
            format!(
                "window {w}  workspace {s}  pane {}  surface {}",
                result["pane"], result["surface"]
            )
        }
        "pane.create" => match result.get("surface") {
            Some(surface) => format!("surface {surface}"),
            None => format!("chat {}", result["chat"]),
        },
        "surface.read_selection" => text(&result["text"]),
        "surface.refresh" => format!("{} tabs refreshed", result["refreshed"]),
        "window.info" => format!(
            "window {}  {} workspaces  {} chats",
            result["window"], result["workspaces"], result["chats"]
        ),
        "workspace.reorder" => format!(
            "workspace {} is number {}",
            result["workspace"], result["number"]
        ),
        "workspace.import" | "surface.move_to_new_workspace" => {
            format!("workspace {}", result["workspace"])
        }
        "config.reload" => {
            let problems: Vec<String> = rows(&result["problems"]).iter().map(&text).collect();
            match problems.is_empty() {
                true => "reloaded".to_string(),
                false => format!("reloaded, with problems:\n{}", problems.join("\n")),
            }
        }
        "agent.sleep" => "asleep".into(),
        "agent.wake" => "awake".into(),
        "system.ports" => {
            let lines: Vec<String> = rows(&result["panes"])
                .iter()
                .map(|pane| {
                    let ports: Vec<String> = rows(&pane["ports"])
                        .iter()
                        .map(|port| format!(":{port}"))
                        .collect();
                    let (w, s) = (&pane["workspace"], &pane["surface"]);
                    format!(
                        "workspace {w}  surface {s}  {}  {}",
                        text(&pane["name"]),
                        ports.join(" ")
                    )
                })
                .collect();
            match lines.is_empty() {
                true => "no pane is listening on a port".into(),
                false => lines.join("\n"),
            }
        }
        "pane.last" | "pane.focus_direction" => format!("surface {}", result["surface"]),
        "pane.jump_to_last_prompt" => match result["jumped"] == true {
            true => format!("surface {}", result["surface"]),
            false => "no agent has been sent a message yet".into(),
        },
        "system.processes" => {
            let mut lines = Vec::new();
            for pane in rows(&result["panes"]) {
                lines.push(format!(
                    "surface {}  {}",
                    pane["surface"],
                    text(&pane["name"])
                ));
                for proc in rows(&pane["processes"]) {
                    let (pid, parent) = (&proc["pid"], &proc["parent"]);
                    lines.push(format!("  {pid}  parent {parent}  {}", text(&proc["name"])));
                }
            }
            lines.join("\n")
        }
        "system.top" => {
            let mut lines = vec![format!(
                "{:<8} {:<20} {:>5} {:>7} {:>9} {:>9}",
                "surface", "name", "progs", "threads", "cpu s", "memory MB"
            )];
            for pane in rows(&result["panes"]) {
                let cpu = pane["cpu_ms"].as_f64().unwrap_or(0.) / 1000.;
                let memory = pane["memory_bytes"].as_f64().unwrap_or(0.) / 1_048_576.;
                // A JSON number ignores a width, so each is turned into text first.
                let number = |name: &str| pane[name].to_string();
                lines.push(format!(
                    "{:<8} {:<20} {:>5} {:>7} {:>9.1} {:>9.1}",
                    number("surface"),
                    text(&pane["name"]),
                    number("processes"),
                    number("threads"),
                    cpu,
                    memory
                ));
            }
            lines.join("\n")
        }
        "find.windows" if result["windows"].as_array().is_some_and(Vec::is_empty) => {
            "nothing found".into()
        }
        "find.windows" => {
            let mut lines = Vec::new();
            for window in rows(&result["windows"]) {
                lines.push(format!("window {}", window["window"]));
                for found in rows(&window["matches"]) {
                    let (w, s, why) = (&found["workspace"], &found["surface"], text(&found["why"]));
                    lines.push(format!(
                        "  workspace {w}  surface {s}  {why}  {}",
                        text(&found["name"])
                    ));
                }
            }
            lines.join("\n")
        }
        "themes.list" => {
            let current = text(&result["current"]);
            let lines: Vec<String> = rows(&result["themes"])
                .iter()
                .map(|name| {
                    let mark = if text(name) == current { "*" } else { " " };
                    format!("{mark} {}", text(name))
                })
                .collect();
            let folder = text(&result["folder"]);
            if lines.is_empty() {
                format!("no themes yet; put Ghostty theme files in {folder}")
            } else {
                format!("{}\n(themes folder: {folder})", lines.join("\n"))
            }
        }
        "themes.current" => match result["current"].as_str() {
            Some(name) => name.to_string(),
            None => "no theme set".into(),
        },
        "themes.set" => format!("theme is now {}", text(&result["theme"])),
        "themes.import" => format!(
            "imported {} into {}",
            text(&result["theme"]),
            text(&result["folder"])
        ),
        "config.path" => format!(
            "settings   {}\nghostty    {}\nthemes     {}",
            text(&result["settings"]),
            result["ghostty"].as_str().unwrap_or("(none found)"),
            text(&result["themes"])
        ),
        "config.get" => match result["value"].as_str() {
            Some(value) => value.to_string(),
            None => result["value"].to_string(),
        },
        "config.set" => format!("{} = {}", text(&result["key"]), result["value"]),
        "config.doctor" => {
            let problems: Vec<String> = rows(&result["problems"]).iter().map(&text).collect();
            match problems.is_empty() {
                true => "no problems found".to_string(),
                false => problems.join("\n"),
            }
        }
        "import.windows-terminal" => {
            let mut lines = vec![format!("from {}", text(&result["file"]))];
            for note in rows(&result["notes"]) {
                lines.push(format!("  {}", text(&note)));
            }
            for (key, value) in result["settings"].as_object().into_iter().flatten() {
                lines.push(format!("  {key} = {value}"));
            }
            lines.push(if result["written"] == true {
                "written to aiconsole.json".into()
            } else {
                "nothing written (--dry-run)".into()
            });
            lines.join("\n")
        }
        "workspace.moved" => format!(
            "workspace {} is now workspace {} of window {}",
            result["from"], result["workspace"], result["window"]
        ),
        _ => return None,
    };
    Some(shown)
}

// 33.3 The app side

impl AiConsole {
    /// The methods of this file, on the window thread.
    pub fn more_method(
        &mut self,
        method: &str,
        params: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        match method {
            "system.current" => {
                let place = self.identify(params)?["focused"].clone();
                let mut row = if place.is_null() { json!({}) } else { place };
                row["window"] = json!(self.number);
                Ok(row)
            }

            "pane.focus_direction" => {
                let dir = direction_named(text_param(params, "direction")?)?;
                let from = match self.opt_chat(params)? {
                    Some(chat) => chat,
                    None => self.focused.ok_or("no pane has the keys")?,
                };
                let (index, from) = self.place_of(from)?;
                let (w, h) = self.area;

                let places = self.workspaces[index].places(w, h);
                let next = crate::neighbor(&places, from, dir).ok_or("no pane that way")?;
                self.workspaces[index].zoomed = None;
                self.focus_chat(next);
                Ok(json!({ "surface": next }))
            }

            "pane.last" => {
                let here = self.focused.ok_or("no pane has the keys")?;
                let (index, _) = self.place_of(here)?;
                let holds = self.workspaces[index].chats();
                let alive = |id: &u64| holds.contains(id) && *id != here;
                let last = self.trail.seen.iter().rev().copied().find(alive);
                let last = last.ok_or("no earlier pane in this workspace")?;
                self.focus_chat(last);
                Ok(json!({ "surface": last }))
            }

            "pane.resize" => {
                let pane = self.pane_param(params)?;
                let dir = direction_named(text_param(params, "direction")?)?;
                let amount = match given(params, "amount") {
                    Some(_) => number_param(params, "amount")?.clamp(1, 20),
                    None => 1,
                };
                let (index, pane) = self.place_of(pane)?;
                // Each step moves as far as one press of the resize key does.
                let step = crate::settings::panes().resize_step_px;
                for _ in 0..amount {
                    self.workspaces[index].resize(pane, dir, step, self.area);
                }
                Ok(json!({}))
            }

            "pane.create" => self.pane_create(params, cx),

            "pane.respawn" => {
                let id = self.pane_param(params)?;
                let command = params.get("command").and_then(Value::as_str);
                self.respawn(id, command, cx)?;
                Ok(json!({ "surface": id }))
            }

            "surface.read_selection" => {
                let chat = self.chat_mut(params)?;
                let text = chat.selection.as_ref().map(|picked| picked.text.clone());
                Ok(json!({ "text": text.unwrap_or_default() }))
            }

            "surface.clear_history" => {
                let chat = self.chat_mut(params)?;
                // Erase the lines that scrolled off, and leave the screen as it is.
                chat.terminal.vt_write(b"\x1b[3J");
                chat.output_count += 1;
                chat.refresh_screen();
                Ok(json!({}))
            }

            "surface.refresh" => {
                let targets = (self.chats.iter())
                    .map(|chat| (chat.id, chat.info.pid, chat.info.folder.clone()))
                    .collect::<Vec<_>>();
                let refreshed = targets.len();
                for (id, git, ports) in crate::look_up_details(targets) {
                    if let Some(chat) = self.chats.iter_mut().find(|chat| chat.id == id) {
                        chat.info.set(git, ports);
                    }
                }
                self.chats
                    .iter_mut()
                    .for_each(crate::LiveChat::refresh_screen);
                Ok(json!({ "refreshed": refreshed }))
            }

            "pane.jump_to_last_prompt" => {
                let alive = |id: &u64| self.chats.iter().any(|chat| chat.id == *id);
                let jumped = self.alerts.last_prompt.filter(alive);
                if let Some(id) = jumped {
                    self.focus_chat(id);
                }
                Ok(json!({ "jumped": jumped.is_some(), "surface": jumped }))
            }

            "pane.jump_to_prompt" => {
                let up = params["up"] == true;
                self.chat_mut(params)?.jump_to_prompt(up);
                Ok(json!({}))
            }

            "surface.action" => self.tab_action(params, cx),

            "surface.move_to_new_workspace" => {
                let id = self.surface_param(params, "chat")?;
                self.tab_to_new_workspace(id)
            }

            "workspace.reorder" => self.reorder_by(params),
            "workspace.action" => self.workspace_action(params, cx),

            // The two halves of moving a workspace to another window: its save, and a start
            // from that save (the way Reopen starts a closed workspace).
            "workspace.export" => {
                let index = self.workspace_at(params)?;
                let saved = self.workspace_save(&self.workspaces[index], index == self.active);
                Ok(json!({ "save": crate::session::workspace_to_json(&saved) }))
            }
            "workspace.import" => {
                let save = params.get("save").ok_or("missing param: save")?;
                let saved =
                    crate::session::workspace_from_json(save).ok_or("not a saved workspace")?;
                let config = std::fs::read_to_string(crate::settings_file()).unwrap_or_default();
                let resume = crate::session::auto_resume(&config);

                self.restore_workspaces(&[saved], resume, cx);
                self.focused = self.workspaces[self.active].pane_for_keys();
                self.workspaces[self.active].focused = None;
                Ok(json!({ "workspace": self.workspaces[self.active].id }))
            }

            "config.reload" => {
                self.reload_config();
                Ok(json!({ "reloaded": true, "problems": config_problems() }))
            }

            "system.ports" => {
                let panes = self.chats.iter().filter(|chat| !chat.info.ports.is_empty());
                let rows = panes.map(|chat| {
                    let workspace = self.workspace_of(chat.id).map(|at| self.workspaces[at].id);
                    json!({
                        "workspace": workspace, "surface": chat.id,
                        "name": chat.label().as_ref(), "ports": chat.info.ports,
                    })
                });
                Ok(json!({ "panes": rows.collect::<Vec<_>>() }))
            }

            "system.processes" => {
                let table = process_table();
                let rows = self.panes_asked(params)?.into_iter().map(|(id, name, pid)| {
                    let found = pid.map(|pid| descendants(pid, &table)).unwrap_or_default();
                    let found = found.iter().map(|proc| {
                        json!({ "pid": proc.pid, "parent": proc.parent, "name": proc.name })
                    });
                    json!({ "surface": id, "name": name, "processes": found.collect::<Vec<_>>() })
                });
                Ok(json!({ "panes": rows.collect::<Vec<_>>() }))
            }

            "system.top" => {
                let table = process_table();
                let rows = self
                    .panes_asked(&json!({}))?
                    .into_iter()
                    .map(|(id, name, pid)| {
                        let found = pid.map(|pid| descendants(pid, &table)).unwrap_or_default();
                        let used: Vec<(u64, u64)> = found.iter().map(|p| usage_of(p.pid)).collect();
                        json!({
                            "surface": id, "name": name, "processes": found.len(),
                            "threads": found.iter().map(|p| u64::from(p.threads)).sum::<u64>(),
                            "cpu_ms": used.iter().map(|u| u.0).sum::<u64>(),
                            "memory_bytes": used.iter().map(|u| u.1).sum::<u64>(),
                        })
                    });
                let app = usage_of(std::process::id());
                Ok(json!({
                    "panes": rows.collect::<Vec<_>>(),
                    "app": { "pid": std::process::id(), "cpu_ms": app.0, "memory_bytes": app.1 },
                }))
            }

            "agent.sleep" => {
                let id = self.known_chat(params)?;
                let chat = self
                    .chats
                    .iter()
                    .find(|chat| chat.id == id)
                    .ok_or("it is not a terminal")?;
                if chat.asleep {
                    return Err("it is already asleep".into());
                }
                if chat.agent.is_none() {
                    return Err(
                        "no agent session is known for it, so there is nothing to resume".into(),
                    );
                }
                if self.remote_of(id).is_some() {
                    return Err("a pane on an SSH host does not sleep".into());
                }
                self.sleep_chat(id);
                Ok(json!({ "asleep": true }))
            }
            "agent.wake" => {
                let id = self.known_chat(params)?;
                let asleep = self.chats.iter().any(|chat| chat.id == id && chat.asleep);
                if !asleep {
                    return Err("it is not asleep".into());
                }
                match self.wake_chat(id, cx) {
                    true => Ok(json!({ "asleep": false })),
                    false => Err(self
                        .problem
                        .as_ref()
                        .map_or("could not wake it".into(), |p| p.to_string())),
                }
            }

            "workspace.canvas" => self.canvas_method(params),
            "layout.save" | "layout.select" | "layout.list" => {
                self.layout_method(method, params, cx)
            }
            "sidebar.call" => self.sidebar_method(params),

            _ => Err(format!("unknown method: {method}")),
        }
    }

    /// The terminals a request names (`chat`), or every terminal: id, name and program id.
    fn panes_asked(&self, params: &Value) -> Result<Vec<(u64, String, Option<u32>)>, String> {
        let only = self.opt_chat(params)?;
        let wanted = self
            .chats
            .iter()
            .filter(|chat| only.is_none_or(|id| id == chat.id));
        Ok(wanted
            .map(|chat| (chat.id, chat.label().to_string(), chat.info.pid))
            .collect())
    }

    /// `new-pane`: a terminal split like new-split, or a browser beside the pane.
    fn pane_create(&mut self, params: &Value, cx: &mut Context<Self>) -> Result<Value, String> {
        let kind = params
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("terminal");
        match kind {
            "terminal" => {
                let mut made = self.pane_split(params, cx)?;
                made["surface"] = made["chat"].clone();
                Ok(made)
            }
            "browser" => {
                let beside = match self.opt_chat(params)? {
                    Some(chat) => chat,
                    None => self.focused.ok_or("no pane to put it beside")?,
                };
                let url = params.get("url").and_then(Value::as_str);
                let url = url
                    .and_then(crate::browser::address_for)
                    .unwrap_or_default();
                Ok(json!({ "surface": self.open_browser(Some(beside), &url)? }))
            }
            other => Err(format!("type must be terminal or browser, not {other}")),
        }
    }

    /// End a pane's program and start it again, in the same folder. An agent starts fresh
    /// (use agent wake to continue a session). `command` is typed into a new shell.
    fn respawn(
        &mut self,
        id: u64,
        command: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let chat = self
            .chats
            .iter()
            .find(|chat| chat.id == id)
            .ok_or("only a terminal respawns")?;
        if self.remote_of(id).is_some() {
            return Err("a pane on an SSH host reconnects by itself".into());
        }

        let words = match chat.tool {
            Some(tool) => {
                let test_program = std::env::var("AICONSOLE_CMD").ok();
                crate::chat_command(test_program, tool, chat.model, &crate::app_path())
            }
            None => crate::shell_command().0,
        };
        let folder = Some(chat.info.folder.clone()).filter(|folder| folder.is_dir());
        let folder = folder.unwrap_or_else(crate::home_folder);
        let workspace = self.workspaces.iter().find(|w| w.chats().contains(&id));
        let env = self.pane_env(id, workspace.map_or(0, |w| w.id));

        let (mut hidden, output) = crate::start_hidden_terminal(&words, &folder, &env)?;
        let chat = self
            .chats
            .iter_mut()
            .find(|chat| chat.id == id)
            .ok_or("the pane is gone")?;
        crate::ssh::resize_like(&hidden, chat);
        if let Some(line) = command.filter(|_| chat.tool.is_none()) {
            let _ = std::io::Write::write_all(&mut hidden.writer, format!("{line}\r").as_bytes());
        }

        // The old program ends on its own; its watching task stops at the new generation.
        let _ = chat.hidden.killer.kill();
        chat.hidden = hidden;
        chat.info.pid = chat.hidden.pid;
        chat.asleep = false;
        chat.generation += 1;
        chat.status = crate::Status::Ready;
        chat.touched = Instant::now();
        self.watch_chat(id, output, cx);
        Ok(())
    }

    /// `tab-action ACTION`: one thing done to a tab.
    fn tab_action(&mut self, params: &Value, cx: &mut Context<Self>) -> Result<Value, String> {
        let id = self.surface_param(params, "chat")?;
        let action = text_param(params, "action")?;
        let (index, _) = self.place_of(id)?;
        let tabs = self.workspaces[index].tabs_of(id);
        let at = tabs.iter().position(|&tab| tab == id).unwrap_or(0);
        let title = params
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();

        match action {
            "rename" if title.is_empty() => return Err("rename needs --title".into()),
            "rename" => self.rename_tab(id, title),
            "clear-name" => self.rename_tab(id, ""),
            "close" => self.close_chat(id, cx),
            "close-others" => tabs
                .iter()
                .filter(|&&tab| tab != id)
                .for_each(|&tab| self.close_chat(tab, cx)),
            "close-left" => tabs[..at].iter().for_each(|&tab| self.close_chat(tab, cx)),
            "close-right" => tabs[at + 1..]
                .iter()
                .for_each(|&tab| self.close_chat(tab, cx)),
            "new-terminal-right" => {
                self.focus_chat(id);
                let made = self.new_tab(cx);
                let made = self.started(made)?;
                let index = self.place_of(made)?.0;
                self.workspaces[index].reorder_tab(made, at + 1);
                return Ok(json!({ "surface": made }));
            }
            "move-left" | "move-right" => {
                let to = if action == "move-left" {
                    at.checked_sub(1)
                } else {
                    Some(at + 1)
                };
                let to = to
                    .filter(|&to| to < tabs.len())
                    .ok_or("it is already at that end")?;
                self.workspaces[index].reorder_tab(id, to);
            }
            "mark-read" => self.mark_read(id),
            "mark-unread" => {
                let unread = self
                    .chats
                    .iter()
                    .any(|chat| chat.id == id && chat.unread > 0);
                if !unread {
                    self.toggle_unread(id);
                }
            }
            other => return Err(format!("unknown tab action: {other}")),
        }
        Ok(json!({}))
    }

    /// Take a tab (or pane) out of its workspace into a new one. It keeps running; programs
    /// in it still read the old workspace number in AICONSOLE_WORKSPACE.
    fn tab_to_new_workspace(&mut self, id: u64) -> Result<Value, String> {
        let (index, _) = self.place_of(id)?;
        let others = self.workspaces[index]
            .chats()
            .into_iter()
            .any(|chat| chat != id);
        if !others {
            return Err("it is already the only tab of its workspace".into());
        }

        let folder = self
            .chats
            .iter()
            .find(|chat| chat.id == id)
            .map(|chat| chat.info.folder.clone());
        let folder = folder
            .filter(|folder| folder.is_dir())
            .unwrap_or_else(|| self.workspaces[index].folder.clone());
        self.workspaces[index].remove(id);

        let number = self.next_id;
        self.next_id += 1;
        let mut workspace = crate::Workspace::new(number, folder);
        workspace.layout = crate::Layout::Grid(vec![id]);
        self.workspaces.push(workspace);
        self.switch_to(self.workspaces.len() - 1);
        self.focused = Some(id);
        Ok(json!({ "workspace": number }))
    }

    /// `reorder-workspace`: by place (--index, counted from 0), or before or after another.
    fn reorder_by(&mut self, params: &Value) -> Result<Value, String> {
        let from = match given(params, "workspace") {
            Some(_) => self.workspace_at(params)?,
            None => self.active,
        };
        let place_of = |me: &Self, name: &str| -> Result<usize, String> {
            let id = number_param(params, name)?;
            me.workspace_index(id)
                .ok_or_else(|| format!("no workspace {id}"))
        };

        let to = if given(params, "index").is_some() {
            let last = self.workspaces.len() - 1;
            usize::try_from(number_param(params, "index")?)
                .unwrap_or(last)
                .min(last)
        } else if given(params, "before").is_some() {
            landing(from, place_of(self, "before")?, false)
        } else if given(params, "after").is_some() {
            landing(from, place_of(self, "after")?, true)
        } else {
            return Err("say --index N, --before W or --after W".into());
        };

        let id = self.workspaces[from].id;
        self.move_workspace(from, to);
        let number = self.workspace_index(id).unwrap_or(from);
        Ok(json!({ "workspace": id, "number": number }))
    }

    /// `workspace-action ACTION`.
    fn workspace_action(
        &mut self,
        params: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let index = self.workspace_at(params)?;
        let id = self.workspaces[index].id;
        let action = text_param(params, "action")?;
        let word = |name: &str| {
            params
                .get(name)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
        };
        let (title, description) = (word("title"), word("description"));

        match action {
            "pin" | "unpin" => {
                self.workspaces[index].look.pinned = action == "pin";
                let shown = self.workspaces[self.active].id;
                self.workspaces
                    .sort_by_key(|workspace| !workspace.look.pinned);
                self.active = self.workspace_index(shown).unwrap_or(0);
            }
            "rename" if title.is_empty() => return Err("rename needs --title".into()),
            "rename" => self.workspaces[index].name = Some(title.to_string().into()),
            "clear-name" => self.workspaces[index].name = None,
            "move-up" => self.move_workspace(index, index.saturating_sub(1)),
            "move-down" => self.move_workspace(index, index + 1),
            "move-top" => self.move_workspace(index, 0),
            "close-others" | "close-above" | "close-below" => {
                let doomed: Vec<u64> = self
                    .workspaces
                    .iter()
                    .enumerate()
                    .filter(|&(at, _)| match action {
                        "close-others" => at != index,
                        "close-above" => at < index,
                        _ => at > index,
                    })
                    .map(|(_, workspace)| workspace.id)
                    .collect();
                for doomed in doomed {
                    if let Some(at) = self.workspace_index(doomed) {
                        self.close_workspace(at, cx);
                    }
                }
            }
            "mark-read" => {
                let panes = self.workspaces[index].chats();
                panes.into_iter().for_each(|pane| self.mark_read(pane));
            }
            "mark-unread" => {
                for pane in self.workspaces[index].panes() {
                    let unread = self
                        .chats
                        .iter()
                        .any(|chat| chat.id == pane && chat.unread > 0);
                    if !unread {
                        self.toggle_unread(pane);
                    }
                }
            }
            "set-color" => {
                let color = word("color");
                let color = parse_color(color).ok_or_else(|| format!("unknown color: {color}"))?;
                self.workspaces[index].look.color = Some(color);
            }
            "clear-color" => self.workspaces[index].look.color = None,
            "set-description" => self.workspaces[index].look.note = description.to_string(),
            "clear-description" => self.workspaces[index].look.note.clear(),
            other => return Err(format!("unknown workspace action: {other}")),
        }
        Ok(json!({ "workspace": id }))
    }
}

/// Where workspace `from` lands to sit just before or after the one now at `at`.
fn landing(from: usize, at: usize, after: bool) -> usize {
    match (after, from < at) {
        (false, true) => at - 1,
        (false, false) => at,
        (true, true) => at,
        (true, false) => at + 1,
    }
}

// 33.4 Processes

/// One running program, from a snapshot.
pub struct Proc {
    pub pid: u32,
    pub parent: u32,
    pub threads: u32,
    pub name: String,
}

pub fn process_table() -> Vec<Proc> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    let mut table = Vec::new();
    let Ok(snapshot) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return table;
    };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut more = unsafe { Process32FirstW(snapshot, &mut entry) }.is_ok();
    while more {
        let length = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        table.push(Proc {
            pid: entry.th32ProcessID,
            parent: entry.th32ParentProcessID,
            threads: entry.cntThreads,
            name: String::from_utf16_lossy(&entry.szExeFile[..length]),
        });
        more = unsafe { Process32NextW(snapshot, &mut entry) }.is_ok();
    }
    let _ = unsafe { CloseHandle(snapshot) };
    table
}

/// `root` and every program it started, parents before children. A parent id Windows
/// reused for another program is no parent, so a program is only followed once.
pub fn descendants(root: u32, table: &[Proc]) -> Vec<&Proc> {
    let mut found: Vec<&Proc> = table
        .iter()
        .filter(|proc| proc.pid == root)
        .take(1)
        .collect();
    let mut at = 0;
    while at < found.len() {
        let parent = found[at].pid;
        let kids = table
            .iter()
            .filter(|proc| proc.parent == parent && proc.pid != parent);
        for kid in kids {
            if !found.iter().any(|seen| seen.pid == kid.pid) {
                found.push(kid);
            }
        }
        at += 1;
    }
    found
}

/// The CPU time (milliseconds) and memory (bytes in use) of one program; zeros when Windows
/// won't say.
pub fn usage_of(pid: u32) -> (u64, u64) {
    use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
    use windows::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    // The counters of kernel32's K32GetProcessMemoryInfo (PROCESS_MEMORY_COUNTERS).
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        size: u32,
        page_faults: u32,
        peak_working_set: usize,
        working_set: usize,
        rest: [usize; 6],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn K32GetProcessMemoryInfo(process: HANDLE, counters: *mut Counters, size: u32) -> i32;
    }

    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return (0, 0);
    };
    let ticks =
        |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    let mut times = [FILETIME::default(); 4];
    let [creation, exit, kernel, user] = &mut times;
    let cpu = match unsafe { GetProcessTimes(process, creation, exit, kernel, user) } {
        // Ticks are a hundred nanoseconds.
        Ok(()) => (ticks(times[2]) + ticks(times[3])) / 10_000,
        Err(_) => 0,
    };

    let mut counters = Counters {
        size: std::mem::size_of::<Counters>() as u32,
        ..Default::default()
    };
    let ok = unsafe { K32GetProcessMemoryInfo(process, &mut counters, counters.size) };
    let memory = if ok != 0 {
        counters.working_set as u64
    } else {
        0
    };
    let _ = unsafe { CloseHandle(process) };
    (cpu, memory)
}

// 33.5 Settings: themes, config and import

/// The theme files: the Ghostty config's own themes folder when it has one, else ours.
pub fn themes_folder() -> PathBuf {
    match crate::config::ghostty_config_path().and_then(|path| Some(path.parent()?.join("themes")))
    {
        Some(folder) => folder,
        None => crate::settings_folder().join("themes"),
    }
}

/// The names of the files in a themes folder, sorted.
fn theme_names(folder: &Path) -> Vec<String> {
    let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let mut names: Vec<String> = files
        .filter(|file| file.path().is_file())
        .map(|file| file.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort_by_key(|name| name.to_lowercase());
    names
}

/// A theme name that is a plain file name: no folders, no dots at the start.
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.contains(['/', '\\', ':'])
        && name.len() <= 100
}

/// The theme the settings name now, from the settings text and the Ghostty config's.
fn current_theme(settings: &str, ghostty: &str) -> Option<String> {
    let mut probe = crate::config::Config::default();
    let lines = crate::config::json_lines(settings).unwrap_or_default();
    crate::config::parse_into(&mut probe, &format!("{ghostty}\n{lines}"));
    probe.theme
}

/// Whether a theme file reads as Ghostty config lines with colors in them.
fn check_theme(text: &str) -> Result<(), String> {
    let mut probe = crate::config::Config::default();
    let problems = crate::config::parse_into(&mut probe, text);
    if let Some(first) = problems.first() {
        return Err(format!("not a theme file: {first}"));
    }
    let colored = probe.fg.is_some() || probe.bg.is_some() || !probe.palette.is_empty();
    colored
        .then_some(())
        .ok_or_else(|| "not a theme file: it sets no colors".into())
}

/// The sections of aiconsole.json that code outside the settings window reads.
pub const READ_SECTIONS: [&str; 12] = [
    "notifications",
    "app",
    "terminal",
    "keys",
    "commands",
    "theme",
    "ui",
    "browser",
    "sidebar",
    "ssh",
    "agents",
    "session",
];

/// The problems in the settings, one line each: the settings file, the Ghostty config, the
/// keys, commands and theme, and sections nothing reads.
pub fn doctor(settings: &str, ghostty: &str, themes: Option<&Path>) -> Vec<String> {
    let mut problems = Vec::new();
    if settings.trim().is_empty() {
        return crate::config::from_text(ghostty, themes).1;
    }

    match crate::config::read_json(settings) {
        Err(err) => problems.push(format!("aiconsole.json: {err}")),
        Ok(all) => {
            for key in all.as_object().into_iter().flat_map(Map::keys) {
                if !READ_SECTIONS.contains(&key.as_str()) {
                    problems.push(format!("aiconsole.json: nothing reads \"{key}\""));
                }
            }
            problems.extend(crate::settings::Loaded::from_text(settings).problems);
        }
    }

    let lines = crate::config::json_lines(settings).unwrap_or_default();
    let (_, bad) = crate::config::from_text(&format!("{ghostty}\n{lines}"), themes);
    problems.extend(bad);
    problems
}

/// The problems in the files on disk now.
fn config_problems() -> Vec<String> {
    let settings = std::fs::read_to_string(crate::settings_file()).unwrap_or_default();
    let ghostty = crate::config::ghostty_config_path();
    let ghostty = ghostty
        .and_then(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_default();
    doctor(&settings, &ghostty, Some(&themes_folder()))
}

/// The setting `key` (SECTION or SECTION.KEY) in the settings file's text. A file that is
/// missing or empty holds nothing, so every key in it is simply not set.
fn config_value(text: &str, key: &str) -> Result<Value, String> {
    if text.trim().is_empty() {
        return Err(format!("{key} is not set"));
    }
    let all = crate::config::read_json(text)?;
    let mut value = &all;
    for part in key.split('.') {
        value = value.get(part).ok_or_else(|| format!("{key} is not set"))?;
    }
    Ok(value.clone())
}

/// `section.key` as its two parts.
fn split_key(key: &str) -> Result<(&str, &str), String> {
    match key.split_once('.') {
        Some((section, name)) if !section.is_empty() && !name.is_empty() && !name.contains('.') => {
            Ok((section, name))
        }
        _ => Err(format!("{key} is not SECTION.KEY, like terminal.font-size")),
    }
}

/// A value typed on a command line: JSON when it reads as JSON, else the text.
fn typed_value(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|_| json!(text))
}

/// Windows Terminal's settings as aiconsole.json `terminal` keys, and what could not be
/// carried over. The default profile's values win over the defaults'.
pub fn windows_terminal(text: &str) -> Result<(Map<String, Value>, Vec<String>), String> {
    let all = crate::config::read_json(text).map_err(|err| format!("settings.json: {err}"))?;
    let mut notes = Vec::new();
    let mut out = Map::new();

    // The profile in use: the one `defaultProfile` names, over `profiles.defaults`.
    let profiles = &all["profiles"];
    let list = profiles
        .get("list")
        .or(Some(profiles))
        .and_then(Value::as_array);
    let default_id = all["defaultProfile"].as_str();
    let chosen = list.and_then(|list| {
        list.iter()
            .find(|profile| profile["guid"].as_str() == default_id)
            .or(list.first())
    });
    let look = |name: &str| {
        let own = chosen.and_then(|profile| profile.get(name));
        own.or_else(|| profiles["defaults"].get(name)).cloned()
    };

    // The font: `font.face` and `font.size`, or the older `fontFace` and `fontSize`.
    let font = look("font").unwrap_or(Value::Null);
    let face = font["face"]
        .as_str()
        .map(String::from)
        .or_else(|| look("fontFace")?.as_str().map(String::from));
    let size = font["size"].as_f64().or_else(|| look("fontSize")?.as_f64());
    if let Some(face) = face {
        out.insert("font-family".into(), json!(face));
    }
    if let Some(size) = size {
        out.insert("font-size".into(), json!(size));
    }

    if let Some(shape) = look("cursorShape").and_then(|shape| shape.as_str().map(String::from)) {
        let style = match shape.as_str() {
            "bar" => Some("bar"),
            "filledBox" => Some("block"),
            "emptyBox" => Some("block_hollow"),
            "underscore" | "vintage" | "doubleUnderscore" => Some("underline"),
            _ => None,
        };
        match style {
            Some(style) => out.insert("cursor-style".into(), json!(style)),
            None => {
                notes.push(format!("cursorShape {shape} has no match here"));
                None
            }
        };
    }

    // Padding is "all", "horizontal, vertical" or "left, top, right, bottom".
    if let Some(padding) = look("padding") {
        let text = padding
            .as_str()
            .map(String::from)
            .unwrap_or_else(|| padding.to_string());
        let numbers: Vec<f64> = text
            .split(',')
            .filter_map(|part| part.trim().parse().ok())
            .collect();
        let (x, y) = match numbers.as_slice() {
            [all] => (Some(*all), Some(*all)),
            [x, y] => (Some(*x), Some(*y)),
            [left, top, ..] => (Some(*left), Some(*top)),
            [] => (None, None),
        };
        if let (Some(x), Some(y)) = (x, y) {
            out.insert("window-padding-x".into(), json!(x));
            out.insert("window-padding-y".into(), json!(y));
        }
    }

    // The color scheme, when the file holds it (Windows Terminal's own schemes are built in).
    if let Some(name) = look("colorScheme").and_then(|name| name.as_str().map(String::from)) {
        let scheme = all["schemes"].as_array().and_then(|list| {
            list.iter()
                .find(|scheme| scheme["name"].as_str() == Some(name.as_str()))
        });
        match scheme {
            Some(scheme) => scheme_into(scheme, &mut out),
            None => notes.push(format!(
                "colors of \"{name}\" are built into Windows Terminal, not in the file"
            )),
        }
    }
    Ok((out, notes))
}

/// The colors of one Windows Terminal scheme as Ghostty keys.
fn scheme_into(scheme: &Value, out: &mut Map<String, Value>) {
    let color = |name: &str| {
        let hex = scheme[name].as_str()?.trim().to_string();
        let digits = hex.strip_prefix('#')?;
        (digits.len() == 6 && digits.chars().all(|c| c.is_ascii_hexdigit())).then_some(hex)
    };
    for (from, to) in [
        ("foreground", "foreground"),
        ("background", "background"),
        ("cursorColor", "cursor-color"),
        ("selectionBackground", "selection-background"),
    ] {
        if let Some(hex) = color(from) {
            out.insert(to.into(), json!(hex));
        }
    }

    // ANSI order: black, red, green, yellow, blue, purple, cyan, white, then the bright ones.
    let names = [
        "black", "red", "green", "yellow", "blue", "purple", "cyan", "white",
    ];
    let ansi = names.iter().map(|name| name.to_string());
    let bright = names
        .iter()
        .map(|name| format!("bright{}{}", name[..1].to_uppercase(), &name[1..]));
    let palette: Vec<Value> = ansi
        .chain(bright)
        .enumerate()
        .filter_map(|(number, name)| Some(json!(format!("{number}={}", color(&name)?))))
        .collect();
    if !palette.is_empty() {
        out.insert("palette".into(), Value::Array(palette));
    }
}

/// Where Windows Terminal keeps its settings, the packaged ones first.
fn windows_terminal_files() -> Vec<PathBuf> {
    let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) else {
        return Vec::new();
    };
    let packages = local.join("Packages");
    let stable = packages.join("Microsoft.WindowsTerminal_8wekyb3d8bbwe");
    let preview = packages.join("Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe");
    vec![
        stable.join("LocalState").join("settings.json"),
        preview.join("LocalState").join("settings.json"),
        local
            .join("Microsoft")
            .join("Windows Terminal")
            .join("settings.json"),
    ]
}

/// Run one of the commands that read or write files: a pseudo-method name for `render`, and
/// the result.
fn settings_command(
    command: &str,
    words: &[&str],
    flags: &Map<String, Value>,
) -> Result<(&'static str, Value), String> {
    let settings_path = crate::settings_file();
    let read = |path: &Path| std::fs::read_to_string(path).unwrap_or_default();
    let sub = words.first().copied().unwrap_or_default();

    match (command, sub) {
        ("themes", "list" | "") | ("themes", "current") => {
            let folder = themes_folder();
            let ghostty = crate::config::ghostty_config_path()
                .map(|path| read(&path))
                .unwrap_or_default();
            let current = current_theme(&read(&settings_path), &ghostty);
            let result = json!({
                "themes": theme_names(&folder), "current": current,
                "folder": folder.display().to_string(),
            });
            let method = if sub == "current" {
                "themes.current"
            } else {
                "themes.list"
            };
            Ok((method, result))
        }
        ("themes", "set") => {
            let name = words.get(1..).unwrap_or_default().join(" ");
            let folder = themes_folder();
            if !plain_name(&name) || !folder.join(&name).is_file() {
                return Err(format!("no theme named {name} in {}", folder.display()));
            }
            crate::settings::save(&settings_path, "terminal", "theme", json!(name))
                .map_err(|err| err.to_string())?;
            Ok(("themes.set", json!({ "theme": name })))
        }
        ("themes", "import") => {
            let from = PathBuf::from(words.get(1..).unwrap_or_default().join(" "));
            let text = std::fs::read_to_string(&from)
                .map_err(|err| format!("{}: {err}", from.display()))?;
            check_theme(&text)?;

            let name = match flags.get("name").and_then(Value::as_str) {
                Some(name) => name.to_string(),
                None => from
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            };
            if !plain_name(&name) {
                return Err(format!("{name} is not a usable theme file name"));
            }
            let folder = themes_folder();
            std::fs::create_dir_all(&folder).map_err(|err| err.to_string())?;
            std::fs::write(folder.join(&name), text).map_err(|err| err.to_string())?;
            Ok((
                "themes.import",
                json!({ "theme": name, "folder": folder.display().to_string() }),
            ))
        }
        ("themes", other) => Err(format!(
            "themes takes list, current, set or import, not {other}"
        )),

        ("config", "path" | "") => Ok((
            "config.path",
            json!({
                "settings": settings_path.display().to_string(),
                "ghostty": crate::config::ghostty_config_path()
                    .map(|path| path.display().to_string()),
                "themes": themes_folder().display().to_string(),
            }),
        )),
        ("config", "get") => {
            let key = words
                .get(1)
                .copied()
                .ok_or("which key? give SECTION or SECTION.KEY")?;
            let value = config_value(&read(&settings_path), key)?;
            Ok(("config.get", json!({ "key": key, "value": value })))
        }
        ("config", "set") => {
            let key = words.get(1).copied().ok_or("which key? give SECTION.KEY")?;
            let (section, name) = split_key(key)?;
            if let Some(problem) = crate::settings_ui::key_problem(section, name) {
                return Err(problem);
            }
            let value = typed_value(&words.get(2..).unwrap_or_default().join(" "));
            crate::settings::save(&settings_path, section, name, value.clone())
                .map_err(|err| err.to_string())?;
            Ok(("config.set", json!({ "key": key, "value": value })))
        }
        ("config", "doctor") => Ok(("config.doctor", json!({ "problems": config_problems() }))),
        ("config", other) => Err(format!(
            "config takes path, get, set or doctor, not {other}"
        )),

        ("import", "windows-terminal") => {
            let given = flags.get("file").and_then(Value::as_str).map(PathBuf::from);
            let file = given.or_else(|| {
                windows_terminal_files()
                    .into_iter()
                    .find(|path| path.is_file())
            });
            let file = file.ok_or("Windows Terminal's settings.json was not found (use --file)")?;
            let text = std::fs::read_to_string(&file)
                .map_err(|err| format!("{}: {err}", file.display()))?;

            let (settings, notes) = windows_terminal(&text)?;
            let dry = flags.contains_key("dry-run");
            if !dry {
                for (key, value) in &settings {
                    crate::settings::save(&settings_path, "terminal", key, value.clone())
                        .map_err(|err| err.to_string())?;
                }
            }
            Ok((
                "import.windows-terminal",
                json!({
                    "file": file.display().to_string(), "settings": settings, "notes": notes,
                    "written": !dry,
                }),
            ))
        }
        ("import", other) => Err(format!("import takes windows-terminal, not {other:?}")),
        _ => Err(format!("unknown command: {command}")),
    }
}

// 33.6 Commands that reach windows

/// The commands that run on this side: a pseudo-method name for `render` and the result.
/// None for every other command.
pub fn cli_side(
    args: &[String],
    target: &Target,
    settings: &Path,
) -> Option<Result<(&'static str, Value), String>> {
    let command = args
        .first()
        .map(String::as_str)
        .filter(|name| is_cli_side(name))?;
    let (words, flags, _) = match split_args(&args[1..]) {
        Ok(split) => split,
        Err(message) => return Some(Err(message)),
    };

    Some(match command {
        "find-window" => find_windows(settings, &words.join(" "), flags.contains_key("content")),
        "move-workspace-to-window" => move_to_window(settings, target, &flags),
        _ => settings_command(command, &words, &flags),
    })
}

/// A window by its number, as the way to ask it.
fn window_asker(
    settings: &Path,
    number: u32,
) -> Result<impl Fn(&str, Value) -> Result<Value, String>, String> {
    let windows = live_windows(settings);
    let window = windows.iter().find(|window| window.number == number);
    let window = window.ok_or_else(|| format!("window {number} is not open"))?;
    let (port, token) = (window.port, window.token.clone());
    Ok(move |method: &str, params: Value| ask(port, &token, method, &params))
}

/// Windows with a workspace, pane or folder named like `query`; with `content`, a pane whose
/// screen holds it too.
fn find_windows(
    settings: &Path,
    query: &str,
    content: bool,
) -> Result<(&'static str, Value), String> {
    if query.trim().is_empty() {
        return Err("find what? give some text".into());
    }
    let mut numbers: Vec<u32> = live_windows(settings)
        .iter()
        .map(|window| window.number)
        .collect();
    numbers.sort_unstable();
    if numbers.is_empty() {
        return Err("AIConsole is not running".into());
    }

    let mut found = Vec::new();
    for number in numbers {
        let ask_it = window_asker(settings, number)?;
        let tree = ask_it("system.tree", json!({}))?;
        let mut matches = tree_matches(&tree, query);
        if content {
            for pane in panes_of(&tree) {
                let screen = ask_it("chat.read_screen", json!({ "chat": pane["id"] }));
                if screen.is_ok_and(|screen| {
                    text_has(screen["text"].as_str().unwrap_or_default(), query)
                }) {
                    matches.push(json!({
                        "workspace": pane["workspace"], "surface": pane["id"],
                        "why": "content", "name": pane["name"],
                    }));
                }
            }
        }
        if !matches.is_empty() {
            found.push(json!({ "window": number, "matches": matches }));
        }
    }
    Ok(("find.windows", json!({ "windows": found })))
}

fn text_has(haystack: &str, query: &str) -> bool {
    haystack.to_lowercase().contains(&query.to_lowercase())
}

/// Every pane of a `system.tree` result with the workspace it is in.
fn panes_of(tree: &Value) -> Vec<Value> {
    let mut panes = Vec::new();
    for workspace in tree["workspaces"].as_array().into_iter().flatten() {
        for pane in workspace["panes"].as_array().into_iter().flatten() {
            let mut pane = pane.clone();
            pane["workspace"] = workspace["id"].clone();
            panes.push(pane);
        }
    }
    panes
}

/// What in a window's tree is named like `query`: workspaces, panes and their folders.
pub fn tree_matches(tree: &Value, query: &str) -> Vec<Value> {
    let mut matches = Vec::new();
    for workspace in tree["workspaces"].as_array().into_iter().flatten() {
        let name = workspace["name"].as_str().unwrap_or_default();
        if text_has(name, query) {
            matches.push(json!({
                "workspace": workspace["id"], "surface": Value::Null,
                "why": "workspace", "name": name,
            }));
        }
    }
    for pane in panes_of(tree) {
        let name = pane["name"].as_str().unwrap_or_default();
        let folder = pane["folder"].as_str().unwrap_or_default();
        let why = match (text_has(name, query), text_has(folder, query)) {
            (true, _) => "name",
            (false, true) => "folder",
            _ => continue,
        };
        let shown = if why == "name" { name } else { folder };
        matches.push(json!({
            "workspace": pane["workspace"], "surface": pane["id"], "why": why, "name": shown,
        }));
    }
    matches
}

/// `move-workspace-to-window`: save the workspace in its window, start it from that save in
/// the other, then close the first. Programs start again there (agents resume their
/// sessions, shells keep their screen text), because a running program is tied to its own
/// window.
fn move_to_window(
    settings: &Path,
    target: &Target,
    flags: &Map<String, Value>,
) -> Result<(&'static str, Value), String> {
    let number = |name: &str| -> Result<Option<u32>, String> {
        match flags.get(name) {
            Some(value) => {
                let text = value.as_str().unwrap_or_default();
                let number = text.rsplit(':').next().and_then(|n| n.parse().ok());
                number
                    .map(Some)
                    .ok_or_else(|| format!("--{name} takes a number"))
            }
            None => Ok(None),
        }
    };
    let to = number("window")?
        .or(number("to")?)
        .ok_or("which window? use --window N")?;
    let workspace = flags
        .get("workspace")
        .cloned()
        .ok_or("which workspace? use --workspace N")?;

    // The workspace's window: --from, else the window this is typed in. Typed outside any
    // pane with several windows open, the number of the workspace could be in any of them.
    let in_a_pane = std::env::var_os("AICONSOLE_PORT").is_some();
    let several = live_windows(settings).len() > 1;
    if number("from")?.is_none() && target.window.is_none() && !in_a_pane && several {
        return Err("which window has the workspace? use --from N".into());
    }
    let from_target = Target {
        window: number("from")?.or(target.window),
        socket: target.socket,
    };
    let (port, token) = find_port_for(settings, &from_target)?;
    let source = move |method: &str, params: Value| ask(port, &token, method, &params);
    let dest = window_asker(settings, to)?;

    let here = source("window.info", json!({}))?["window"].as_u64();
    if here == Some(u64::from(to)) {
        return Err("that workspace is already in that window".into());
    }
    let moved = move_flow(&source, &dest, &workspace)?;
    Ok((
        "workspace.moved",
        json!({ "from": workspace, "workspace": moved, "window": to }),
    ))
}

/// The three requests of a move, given a way to ask each window. The old workspace is only
/// closed once the new one started.
pub fn move_flow(
    source: &dyn Fn(&str, Value) -> Result<Value, String>,
    dest: &dyn Fn(&str, Value) -> Result<Value, String>,
    workspace: &Value,
) -> Result<Value, String> {
    let saved = source("workspace.export", json!({ "workspace": workspace }))?;
    let started = dest("workspace.import", json!({ "save": saved["save"] }))?;
    source("workspace.close", json!({ "workspace": workspace }))?;
    Ok(started["workspace"].clone())
}

// 33.7 The aiconsole command on PATH
//
// Inside a pane the shims folder is already first on PATH. `aiconsole install` also puts a
// folder of its own (only aiconsole.cmd and cmux.cmd, never the claude and codex shims, which
// would add hooks to every Claude the person starts anywhere) on the user's PATH, so the
// command works from any terminal. It is the user's own PATH value in the registry.

/// The folder under the settings folder that holds the two command shims.
pub const CLI_FOLDER: &str = "cli";

/// The user's environment key.
const ENVIRONMENT: &str = "Environment";

/// aiconsole.cmd and cmux.cmd, pointing at `app`.
pub fn write_cli_shims(folder: &Path, app: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)?;
    for name in ["aiconsole.cmd", "cmux.cmd"] {
        std::fs::write(folder.join(name), crate::cli::cli_shim_text(app))?;
    }
    Ok(())
}

/// Whether two folder names are the same place as PATH reads them.
fn same_folder(a: &str, b: &str) -> bool {
    let plain = |text: &str| {
        text.trim()
            .trim_end_matches(['\\', '/'])
            .replace('/', "\\")
            .to_lowercase()
    };
    plain(a) == plain(b)
}

/// A PATH value with `folder` added at the end. None when it is there already.
pub fn path_with(path: &str, folder: &str) -> Option<String> {
    let there = path.split(';').any(|part| same_folder(part, folder));
    if there {
        return None;
    }
    let path = path.trim_end_matches(';');
    Some(if path.is_empty() {
        folder.to_string()
    } else {
        format!("{path};{folder}")
    })
}

/// A PATH value without `folder`. None when it was not there.
pub fn path_without(path: &str, folder: &str) -> Option<String> {
    let parts: Vec<&str> = path
        .split(';')
        .filter(|part| !same_folder(part, folder))
        .collect();
    let changed = parts.len() != path.split(';').count();
    changed.then(|| parts.join(";"))
}

/// Write the shims and add their folder to the user's PATH under `key`.
fn put_on_path_in(key: &str, settings: &Path, exe: &str) -> Result<String, String> {
    let folder = settings.join(CLI_FOLDER);
    write_cli_shims(&folder, exe).map_err(|err| err.to_string())?;
    let shown = folder.display().to_string();

    let env = windows_registry::CURRENT_USER
        .create(key)
        .map_err(|err| err.to_string())?;
    let now = env.get_string("Path").unwrap_or_default();
    match path_with(&now, &shown) {
        Some(next) => {
            env.set_expand_string("Path", &next)
                .map_err(|err| err.to_string())?;
            Ok(format!(
                "{shown} is on your PATH now; open a new terminal to use `aiconsole`"
            ))
        }
        None => Ok(format!("{shown} is already on your PATH")),
    }
}

/// Take the folder off the user's PATH under `key`, and delete the shims.
fn take_off_path_in(key: &str, settings: &Path) -> Result<(), String> {
    let folder = settings.join(CLI_FOLDER);
    let env = windows_registry::CURRENT_USER
        .create(key)
        .map_err(|err| err.to_string())?;
    let now = env.get_string("Path").unwrap_or_default();
    if let Some(next) = path_without(&now, &folder.display().to_string()) {
        env.set_expand_string("Path", &next)
            .map_err(|err| err.to_string())?;
    }
    let _ = std::fs::remove_dir_all(folder);
    Ok(())
}

/// Tell open programs the environment changed, so new terminals read the new PATH.
fn announce_environment() {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
    };
    let what = windows::core::HSTRING::from(ENVIRONMENT);
    let _ = unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(what.as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            2000,
            None,
        )
    };
}

/// `aiconsole install`'s PATH step. Never on the test rig.
pub fn put_on_path(rig: bool, settings: &Path, exe: &str) -> Result<String, String> {
    if rig {
        return Err("not while AICONSOLE_NO_TOASTS is set".into());
    }
    let said = put_on_path_in(ENVIRONMENT, settings, exe)?;
    announce_environment();
    Ok(said)
}

/// `aiconsole uninstall`'s PATH step.
pub fn take_off_path(rig: bool, settings: &Path) -> Result<(), String> {
    if rig {
        return Err("not while AICONSOLE_NO_TOASTS is set".into());
    }
    take_off_path_in(ENVIRONMENT, settings)?;
    announce_environment();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn a_missing_or_empty_settings_file_has_no_key_set() {
        for text in ["", "  \n"] {
            let said = config_value(text, "terminal.font").unwrap_err();
            assert_eq!(said, "terminal.font is not set");
        }
        let text = r#"{ "terminal": { "font": "Cascadia" } }"#;
        assert_eq!(
            config_value(text, "terminal.font").unwrap(),
            json!("Cascadia")
        );
        assert_eq!(
            config_value(text, "terminal.size").unwrap_err(),
            "terminal.size is not set"
        );
    }

    fn line(text: &str) -> Vec<String> {
        text.split(' ').map(String::from).collect()
    }

    /// A command line as the (method, params) it builds, through cli.rs like a real run.
    fn built(text: &str, chat: Option<&str>) -> Result<(&'static str, Value), String> {
        crate::cli::build_call(&line(text), chat, r"C:\here")
            .map(|(method, params, _)| (method, params))
    }

    #[test]
    fn every_command_here_is_listed_once_and_has_a_method() {
        let mut names: Vec<&str> = HELP.iter().map(|(name, ..)| *name).collect();
        names.sort_unstable();
        let before = names.len();
        names.dedup();
        assert_eq!(before, names.len());

        // A name that cli.rs lists as well would make two help lines.
        for (name, ..) in HELP {
            assert!(
                crate::cli::HELP.iter().all(|(old, ..)| old != name),
                "{name} is listed twice"
            );
        }
        let mut methods = METHODS.to_vec();
        methods.sort_unstable();
        methods.dedup();
        assert_eq!(methods.len(), METHODS.len());
    }

    #[test]
    fn pane_commands_become_requests() {
        let (method, params) = built("focus-pane left", Some("3")).unwrap();
        assert_eq!(
            (method, params),
            (
                "pane.focus_direction",
                json!({ "chat": "3", "direction": "left" })
            )
        );
        assert_eq!(
            built("focus-pane --direction up", Some("3")).unwrap().1["direction"],
            "up"
        );
        // A number is still a pane to focus.
        assert_eq!(
            built("focus-pane 4", None).unwrap(),
            ("chat.focus", json!({ "chat": "4" }))
        );

        let (method, params) = built("resize-pane -R --pane 5 --amount 3", Some("3")).unwrap();
        assert_eq!(method, "pane.resize");
        assert_eq!(
            params,
            json!({ "chat": "3", "pane": "5", "direction": "right", "amount": "3" })
        );
        assert_eq!(
            built("resize-pane", None).unwrap_err(),
            "which way? say left, right, up or down"
        );

        let (method, params) =
            built("new-pane --type browser --url example.com", Some("3")).unwrap();
        assert_eq!(method, "pane.create");
        assert_eq!(params["type"], "browser");
        assert_eq!(params["direction"], "right");

        assert_eq!(built("last-pane", None).unwrap().0, "pane.last");
        let (method, params) = built("respawn-pane --command dir", Some("2")).unwrap();
        assert_eq!(
            (method, params),
            ("pane.respawn", json!({ "chat": "2", "command": "dir" }))
        );
        assert_eq!(built("current", Some("2")).unwrap().0, "system.current");
    }

    #[test]
    fn terminal_commands_become_requests() {
        assert_eq!(
            built("read-selection", Some("2")).unwrap(),
            ("surface.read_selection", json!({ "chat": "2" }))
        );
        assert_eq!(
            built("clear-history --chat 6", None).unwrap().1,
            json!({ "chat": "6" })
        );
        assert_eq!(
            built("read-selection", None).unwrap_err(),
            "which chat? use --chat N"
        );
        assert_eq!(
            built("refresh-surfaces", None).unwrap().0,
            "surface.refresh"
        );
        assert_eq!(
            built("jump-to-last-prompt", None).unwrap().0,
            "pane.jump_to_last_prompt"
        );
        let (method, params) = built("jump-to-prompt up", Some("2")).unwrap();
        assert_eq!(
            (method, params),
            ("pane.jump_to_prompt", json!({ "chat": "2", "up": true }))
        );
        assert_eq!(
            built("jump-to-prompt down", Some("2")).unwrap().1["up"],
            false
        );
        assert_eq!(
            built("jump-to-prompt left", Some("2")).unwrap_err(),
            "say up or down"
        );
    }

    #[test]
    fn tab_and_workspace_actions_become_requests() {
        let (method, params) = built("tab-action rename build tab --surface 4", None).unwrap();
        assert_eq!(method, "surface.action");
        assert_eq!(
            params,
            json!({ "chat": "4", "action": "rename", "title": "build tab" })
        );
        assert_eq!(
            built("tab-action --action close-others", Some("1"))
                .unwrap()
                .1["action"],
            "close-others"
        );
        assert_eq!(
            built("tab-action", Some("1")).unwrap_err(),
            "which action? give its name"
        );
        assert_eq!(
            built("move-tab-to-new-workspace", Some("3")).unwrap().0,
            "surface.move_to_new_workspace"
        );

        let (method, params) =
            built("workspace-action set-color --workspace 2 --color red", None).unwrap();
        assert_eq!(method, "workspace.action");
        assert_eq!(params["action"], "set-color");
        assert_eq!(params["workspace"], "2");
        assert_eq!(params["color"], "red");
        assert!(built("workspace-action", None).is_err());

        let (method, params) = built("reorder-workspace --workspace 3 --before 1", None).unwrap();
        assert_eq!(
            (method, params),
            (
                "workspace.reorder",
                json!({ "workspace": "3", "before": "1" })
            )
        );
    }

    #[test]
    fn window_and_system_commands_become_requests() {
        assert_eq!(
            built("close-window --force", None).unwrap(),
            ("window.close", json!({ "force": true }))
        );
        assert_eq!(built("current-window", None).unwrap().0, "window.info");
        assert_eq!(built("reload-config", None).unwrap().0, "config.reload");
        assert_eq!(built("ports", None).unwrap().0, "system.ports");
        assert_eq!(built("top", None).unwrap().0, "system.top");
        // proc without a pane asks about every pane, not this one only.
        assert_eq!(built("proc", Some("2")).unwrap().1, json!({}));
        assert_eq!(
            built("proc --chat 5", Some("2")).unwrap().1,
            json!({ "chat": "5" })
        );
    }

    #[test]
    fn agent_sleep_and_wake_name_their_chat() {
        assert_eq!(
            built("agent sleep 4", None).unwrap(),
            ("agent.sleep", json!({ "chat": "4" }))
        );
        assert_eq!(
            built("agent wake --chat 4", None).unwrap(),
            ("agent.wake", json!({ "chat": "4" }))
        );
        assert_eq!(
            built("agent sleep", Some("7")).unwrap().1,
            json!({ "chat": "7" })
        );
        assert_eq!(
            built("agent sleep", None).unwrap_err(),
            "which chat? use --chat N"
        );
        // Any other word goes on to agentcli.rs, whose usage line names sleep and wake too.
        assert!(
            built("agent nap 1", None)
                .unwrap_err()
                .contains("sleep | wake")
        );
    }

    #[test]
    fn a_cmux_style_ref_names_a_chat() {
        let said = json!({ "chat": "surface:7", "workspace": "workspace:2" });
        assert_eq!(number_param(&said, "chat").unwrap(), 7);
        assert_eq!(number_param(&said, "workspace").unwrap(), 2);
        assert_eq!(number_param(&json!({ "chat": 9 }), "chat").unwrap(), 9);
        assert!(number_param(&json!({ "chat": "surface:x" }), "chat").is_err());
    }

    #[test]
    fn a_workspace_lands_before_or_after_another() {
        // Positions 0..4; moving 1 before 3 lands at 2; moving 3 before 1 lands at 1.
        assert_eq!(landing(1, 3, false), 2);
        assert_eq!(landing(3, 1, false), 1);
        assert_eq!(landing(1, 3, true), 3);
        assert_eq!(landing(3, 1, true), 2);
    }

    fn table() -> Vec<Proc> {
        let one = |pid, parent, name: &str| Proc {
            pid,
            parent,
            threads: 2,
            name: name.into(),
        };
        vec![
            one(1, 0, "System"),
            one(10, 1, "app.exe"),
            one(11, 10, "pwsh.exe"),
            one(12, 11, "node.exe"),
            one(13, 12, "git.exe"),
            one(20, 1, "other.exe"),
        ]
    }

    #[test]
    fn a_pane_lists_the_programs_below_it() {
        let table = table();
        let names: Vec<&str> = descendants(11, &table)
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(names, ["pwsh.exe", "node.exe", "git.exe"]);
        assert!(descendants(999, &table).is_empty());

        // A parent id that loops back (a reused id) ends instead of running forever.
        let mut looped = table;
        looped[2].parent = 13;
        assert_eq!(descendants(11, &looped).len(), 3);
    }

    #[test]
    fn this_program_shows_in_the_process_table_with_its_usage() {
        let me = std::process::id();
        assert!(process_table().iter().any(|proc| proc.pid == me));
        let (_, memory) = usage_of(me);
        assert!(memory > 1_000_000, "{memory}");
        assert_eq!(usage_of(0), (0, 0));
    }

    #[test]
    fn find_window_matches_names_and_folders() {
        let tree = json!({ "workspaces": [
            { "id": 1, "name": "Notes", "panes": [
                { "id": 5, "name": "build", "folder": r"C:\work\site" },
                { "id": 6, "name": "Terminal", "folder": r"C:\other" } ] },
            { "id": 2, "name": "Site work", "panes": [] },
        ]});
        let found = tree_matches(&tree, "SITE");
        let whys: Vec<&str> = found.iter().map(|m| m["why"].as_str().unwrap()).collect();
        assert_eq!(whys, ["workspace", "folder"]);
        assert_eq!(found[1]["surface"], 5);
        assert!(tree_matches(&tree, "nothing").is_empty());
        assert_eq!(tree_matches(&tree, "term")[0]["name"], "Terminal");
    }

    #[test]
    fn moving_a_workspace_exports_imports_then_closes() {
        let log = RefCell::new(Vec::new());
        let source = |method: &str, params: Value| {
            log.borrow_mut().push(format!("source {method}"));
            match method {
                "workspace.export" => Ok(json!({ "save": { "name": "Notes" }, "asked": params })),
                _ => Ok(json!({})),
            }
        };
        let dest = |method: &str, params: Value| {
            log.borrow_mut()
                .push(format!("dest {method} {}", params["save"]["name"]));
            Ok(json!({ "workspace": 9 }))
        };
        let moved = move_flow(&source, &dest, &json!("3")).unwrap();
        assert_eq!(moved, json!(9));
        let order = log.borrow().clone();
        assert_eq!(
            order,
            [
                "source workspace.export",
                "dest workspace.import \"Notes\"",
                "source workspace.close"
            ]
        );
    }

    #[test]
    fn a_failed_start_leaves_the_old_workspace_open() {
        let closed = RefCell::new(false);
        let source = |method: &str, _: Value| {
            if method == "workspace.close" {
                *closed.borrow_mut() = true;
            }
            Ok(json!({ "save": {} }))
        };
        let dest = |_: &str, _: Value| Err("window is busy".to_string());
        assert_eq!(
            move_flow(&source, &dest, &json!(1)).unwrap_err(),
            "window is busy"
        );
        assert!(!*closed.borrow(), "the workspace must stay where it was");
    }

    #[test]
    fn windows_terminal_settings_carry_over() {
        let text = r##"{
            // a comment
            "defaultProfile": "{b}",
            "profiles": {
                "defaults": { "font": { "face": "Cascadia Code", "size": 11 }, "padding": "6, 4" },
                "list": [ { "guid": "{a}", "name": "Old" },
                          { "guid": "{b}", "colorScheme": "Mine", "cursorShape": "bar" } ]
            },
            "schemes": [ { "name": "Mine", "foreground": "#CCCCCC", "background": "#101010",
                           "cursorColor": "#FFFFFF", "black": "#000000", "red": "#ff0000",
                           "brightWhite": "#ffffff" } ],
        }"##;
        let (out, notes) = windows_terminal(text).unwrap();
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(out["font-family"], "Cascadia Code");
        assert_eq!(out["font-size"], 11.0);
        assert_eq!(out["cursor-style"], "bar");
        assert_eq!(out["window-padding-x"], 6.0);
        assert_eq!(out["window-padding-y"], 4.0);
        assert_eq!(out["foreground"], "#CCCCCC");
        assert_eq!(out["cursor-color"], "#FFFFFF");
        assert_eq!(
            out["palette"],
            json!(["0=#000000", "1=#ff0000", "15=#ffffff"])
        );

        // Its own built-in schemes are named in a note, not guessed at.
        let builtin = r#"{ "profiles": { "defaults": {
            "colorScheme": "Campbell", "fontFace": "Consolas", "fontSize": 12 } } }"#;
        let (out, notes) = windows_terminal(builtin).unwrap();
        assert_eq!(out["font-family"], "Consolas");
        assert!(notes[0].contains("Campbell"));
        assert!(windows_terminal("not json").is_err());
    }

    #[test]
    fn imported_settings_become_ghostty_lines() {
        let (out, _) = windows_terminal(
            r##"{ "profiles": { "defaults": { "font": { "face": "Hack", "size": 10 } },
            "list": [] }, "schemes": [] }"##,
        )
        .unwrap();
        let json = json!({ "terminal": out }).to_string();
        let lines = crate::config::json_lines(&json).unwrap();
        assert!(lines.contains("font-family = Hack"), "{lines}");
        let mut cfg = crate::config::Config::default();
        assert!(crate::config::parse_into(&mut cfg, &lines).is_empty());
        assert_eq!(cfg.font_size, 10.0);
    }

    #[test]
    fn a_theme_file_is_checked_before_it_is_kept() {
        assert!(check_theme("background = #101010\nforeground = #eeeeee\n").is_ok());
        assert!(check_theme("palette = 1=#ff0000").is_ok());
        assert!(
            check_theme("font-size = abc")
                .unwrap_err()
                .contains("not a theme file")
        );
        assert!(check_theme("# empty").unwrap_err().contains("no colors"));
        assert!(plain_name("Nord") && plain_name("my theme"));
        assert!(
            !plain_name("..\\x") && !plain_name("a/b") && !plain_name(".hid") && !plain_name("")
        );
    }

    #[test]
    fn the_current_theme_comes_from_either_file() {
        assert_eq!(current_theme("", "theme = Nord\n"), Some("Nord".into()));
        let json = r#"{ "terminal": { "theme": "Dracula" } }"#;
        assert_eq!(current_theme(json, "theme = Nord"), Some("Dracula".into()));
        assert_eq!(current_theme("", ""), None);
    }

    #[test]
    fn the_doctor_names_each_kind_of_problem() {
        assert!(doctor("", "", None).is_empty());
        let good = r#"{ "terminal": { "font-size": 12 }, "app": {} }"#;
        assert!(doctor(good, "", None).is_empty());

        let broken = doctor("{ not json", "", None);
        assert!(broken[0].starts_with("aiconsole.json:"), "{broken:?}");
        let odd = doctor(r#"{ "weird": 1 }"#, "", None);
        assert_eq!(odd, ["aiconsole.json: nothing reads \"weird\""]);
        let bad_value = doctor(r#"{ "terminal": { "font-size": "big" } }"#, "", None);
        assert!(
            bad_value.iter().any(|p| p.contains("font-size")),
            "{bad_value:?}"
        );
        let theme = doctor(r#"{ "theme": "pink" }"#, "", None);
        assert!(theme.iter().any(|p| p.contains("pink")), "{theme:?}");
    }

    #[test]
    fn config_keys_are_two_parts() {
        assert_eq!(
            split_key("terminal.font-size").unwrap(),
            ("terminal", "font-size")
        );
        assert!(split_key("terminal").is_err());
        assert!(split_key("a.b.c").is_err());
        assert!(split_key(".x").is_err());
        assert_eq!(typed_value("12"), json!(12));
        assert_eq!(typed_value("true"), json!(true));
        assert_eq!(typed_value("Cascadia Mono"), json!("Cascadia Mono"));
    }

    /// The settings commands against a scratch folder: set keeps comments, get reads back.
    #[test]
    fn config_set_and_get_keep_the_file_readable() {
        let folder = std::env::temp_dir().join(format!("aic-config-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("aiconsole.json");
        std::fs::write(
            &file,
            "{\n  // mine\n  \"terminal\": { \"font-size\": 12 }\n}",
        )
        .unwrap();

        crate::settings::save(&file, "terminal", "theme", json!("Nord")).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("// mine"));
        let all = crate::config::read_json(&text).unwrap();
        assert_eq!(all["terminal"]["theme"], "Nord");
        assert_eq!(all["terminal"]["font-size"], 12);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn the_cli_side_names_only_its_own_commands() {
        let target = Target::default();
        let nowhere = Path::new("C:/no/such/folder");
        assert!(cli_side(&line("list"), &target, nowhere).is_none());
        assert!(cli_side(&line("ping"), &target, nowhere).is_none());
        let error = cli_side(&line("themes frobnicate"), &target, nowhere)
            .unwrap()
            .unwrap_err();
        assert!(error.contains("frobnicate"), "{error}");
        let error = cli_side(
            &line("move-workspace-to-window --workspace 1"),
            &target,
            nowhere,
        );
        assert_eq!(error.unwrap().unwrap_err(), "which window? use --window N");
        let error = cli_side(&line("find-window"), &target, nowhere)
            .unwrap()
            .unwrap_err();
        assert_eq!(error, "find what? give some text");
        assert!(is_cli_side("themes") && !is_cli_side("ports"));
    }

    #[test]
    fn results_read_as_plain_text() {
        let top = json!({ "panes": [
            { "surface": 3, "name": "build", "processes": 2, "threads": 9,
              "cpu_ms": 2500, "memory_bytes": 52428800 } ]});
        let text = render("system.top", &top).unwrap();
        assert!(
            text.contains("build") && text.contains("2.5") && text.contains("50.0"),
            "{text}"
        );
        assert_eq!(render("agent.sleep", &json!({})).unwrap(), "asleep");
        assert_eq!(
            render("pane.create", &json!({ "surface": 8, "chat": 8 })).unwrap(),
            "surface 8"
        );
        assert_eq!(render("ping-like", &json!({})), None);
        let current = json!({ "window": 1, "workspace": 2, "pane": 5, "surface": 5 });
        assert_eq!(
            render("system.current", &current).unwrap(),
            "window 1  workspace 2  pane 5  surface 5"
        );
        let ports = json!({ "panes": [
            { "workspace": 1, "surface": 4, "name": "dev", "ports": [3000, 8080] } ] });
        assert_eq!(
            render("system.ports", &ports).unwrap(),
            "workspace 1  surface 4  dev  :3000 :8080"
        );
    }

    #[test]
    fn global_options_pick_the_window_and_port() {
        let args = line("--window 2 list --json");
        let lifted = crate::cli::lift_globals(args);
        assert_eq!(lifted, line("list --json --window 2"));
        let (rest, target) = crate::cli::take_globals(&lifted).unwrap();
        assert_eq!(rest, line("list --json"));
        assert_eq!(
            target,
            Target {
                window: Some(2),
                socket: None
            }
        );

        let (rest, target) =
            crate::cli::take_globals(&line("ping --socket=4555 --id-format uuids")).unwrap();
        assert_eq!(rest, line("ping"));
        assert_eq!(
            target,
            Target {
                window: None,
                socket: Some(4555)
            }
        );

        // A window as the place to move to is not an option about where to ask.
        let (rest, target) =
            crate::cli::take_globals(&line("move-workspace-to-window --workspace 1 --window 3"))
                .unwrap();
        assert_eq!(rest.len(), 5);
        assert_eq!(target, Target::default());

        assert!(crate::cli::take_globals(&line("list --window")).is_err());
        assert!(crate::cli::take_globals(&line("list --window x")).is_err());
        assert!(crate::cli::take_globals(&line("list --socket high")).is_err());
        assert_eq!(
            crate::cli::lift_globals(line("list --json")),
            line("list --json")
        );
    }

    #[test]
    fn a_socket_port_needs_a_token() {
        let nowhere = Path::new("C:/no/such/folder");
        let target = Target {
            window: None,
            socket: Some(1),
        };
        if std::env::var_os("AICONSOLE_TOKEN").is_none() {
            assert!(
                find_port_for(nowhere, &target)
                    .unwrap_err()
                    .contains("no token")
            );
        }
    }

    #[test]
    fn every_command_has_help_that_names_it() {
        for (name, usage, what) in crate::cli::every_command() {
            let text = crate::cli::command_help(name).unwrap();
            assert!(text.starts_with(&format!("aiconsole {name}")), "{name}");

            // Long lines wrap, so compare the words, not where the lines break.
            let squeezed = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(squeezed(&text).contains(&squeezed(what)), "{name}");
            assert!(squeezed(&text).contains(&squeezed(usage)), "{name}");
            assert!(text.contains("--window"), "{name}");
        }
        assert!(crate::cli::command_help("nope").is_none());
    }

    #[test]
    fn a_folder_is_added_to_path_once_and_taken_off_again() {
        let folder = r"C:\Users\me\AppData\Roaming\AIConsole\cli";
        assert_eq!(path_with("", folder).unwrap(), folder);
        assert_eq!(
            path_with(r"C:\a;C:\b;", folder).unwrap(),
            format!(r"C:\a;C:\b;{folder}")
        );
        // Present already, in any case, with a slash on the end or a forward slash.
        let there = r"C:\a;c:\users\ME\appdata\roaming\aiconsole\cli\;C:\b";
        assert!(path_with(there, folder).is_none());
        assert!(path_with(&folder.replace('\\', "/"), folder).is_none());

        assert_eq!(path_without(there, folder).unwrap(), r"C:\a;C:\b");
        assert!(path_without(r"C:\a;C:\b", folder).is_none());
        assert_eq!(path_without(folder, folder).unwrap(), "");
    }

    /// The registry steps against a scratch key of their own, so the real PATH is never touched.
    #[test]
    fn the_install_step_writes_shims_and_a_path_entry() {
        let scratch = format!(r"Software\AIConsoleTest-install-{}", std::process::id());
        let key = format!(r"{scratch}\Environment");
        let settings = std::env::temp_dir().join(format!("aic-install-{}", std::process::id()));

        let first = put_on_path_in(&key, &settings, r"C:\Apps\aiconsole.exe").unwrap();
        assert!(first.contains("is on your PATH now"), "{first}");
        let again = put_on_path_in(&key, &settings, r"C:\Apps\aiconsole.exe").unwrap();
        assert!(again.contains("already"), "{again}");

        let folder = settings.join(CLI_FOLDER);
        let shim = std::fs::read_to_string(folder.join("aiconsole.cmd")).unwrap();
        assert!(shim.contains(r"C:\Apps\aiconsole.exe"));
        assert!(
            !folder.join("claude.cmd").exists(),
            "no claude shim goes on the global PATH"
        );

        let env = windows_registry::CURRENT_USER.open(&key).unwrap();
        let path = env.get_string("Path").unwrap();
        assert_eq!(path, folder.display().to_string());

        take_off_path_in(&key, &settings).unwrap();
        let path = windows_registry::CURRENT_USER
            .open(&key)
            .unwrap()
            .get_string("Path")
            .unwrap();
        assert_eq!(path, "");
        assert!(!folder.exists());

        let _ = windows_registry::CURRENT_USER.remove_tree(&scratch);
        let _ = std::fs::remove_dir_all(&settings);
        assert!(put_on_path(true, &settings, "x").is_err());
        assert!(take_off_path(true, &settings).is_err());
    }
}
