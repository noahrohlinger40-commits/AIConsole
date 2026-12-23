// 21. Other agents and the tmux shim
//
// Claude and Codex report through their own hooks (see 10). Gemini CLI, GitHub Copilot
// CLI, Cursor's agent and OpenCode have hook systems too: `aiconsole hooks setup` adds
// hooks to their settings that run `aiconsole agent-hook <agent> <event>`, which turns
// the agent's news into Claude's shape and passes it to the app, so their panes show
// Working, Needs you, Done and Error like Claude's. Factory, Qoder, CodeBuddy, Kiro, Pi,
// OMP, Hermes and Rovo Dev are in agentkit.rs (see 34). Any other agent (Amp, Grok,
// Antigravity, Campfire) is seen only through the escape sequences it prints (see 11a).
//
// The tmux shim: Claude Code's agent teams open each teammate in a tmux pane. The app
// links itself into its shim folder as tmux.exe; run as tmux inside a pane started by
// `claude-teams`, it answers tmux's commands by opening, typing into, reading and closing
// AIConsole panes. Anywhere else it hands the command to a real tmux, if there is one.
//
// Contents:
//   21.1 The hook bridge
//   21.2 Hook settings for each agent
//   21.3 The tmux shim
//   21.4 Tests

use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::{cli, hook_target, send_hook, settings_folder};

// 21.1 The hook bridge

/// The agents whose hooks AIConsole can add, and the program each one is.
const AGENTS: [(&str, &str); 4] = [
    ("gemini", "gemini"),
    ("copilot", "copilot"),
    ("cursor", "cursor-agent"),
    ("opencode", "opencode"),
];

/// Every agent `hooks setup` covers: these four, and the ones in agentkit.rs.
fn all_agents() -> impl Iterator<Item = (&'static str, &'static str)> {
    AGENTS.into_iter().chain(crate::agentkit::installable())
}

/// An agent's hook news in Claude's shape, which read_hook understands. None for news
/// that changes nothing. `agent_kind` names the agent for the notification command.
pub fn bridge(agent: &str, event: &str, input: &str) -> Option<Value> {
    if !AGENTS.iter().any(|(name, _)| *name == agent) {
        return crate::agentkit::bridge(agent, event, input);
    }
    let news: Value = serde_json::from_str(input).unwrap_or_default();
    let text = |value: &Value| value.as_str().map(String::from);

    let (claude_event, words) = match (agent, event) {
        // Gemini CLI's events, from its hooks reference.
        ("gemini", "BeforeAgent") => ("UserPromptSubmit", None),
        ("gemini", "AfterAgent") => ("Stop", text(&news["prompt_response"])),
        ("gemini", "BeforeTool") => ("PreToolUse", None),
        ("gemini", "AfterTool") => ("PostToolUse", None),
        ("gemini", "Notification") => ("Notification", text(&news["message"])),
        ("gemini", "SessionStart") => ("SessionStart", None),
        ("gemini", "SessionEnd") => ("SessionEnd", None),

        // GitHub Copilot CLI's events.
        ("copilot", "userPromptSubmitted") => ("UserPromptSubmit", None),
        ("copilot", "preToolUse") => ("PreToolUse", None),
        ("copilot", "postToolUse") => ("PostToolUse", None),
        ("copilot", "agentStop") => ("Stop", None),
        ("copilot", "errorOccurred") => ("StopFailure", text(&news["error"]["message"])),
        ("copilot", "sessionStart") => ("SessionStart", None),
        ("copilot", "sessionEnd") => ("SessionEnd", None),

        // Cursor's agent: its stop says how the turn ended.
        ("cursor", "beforeSubmitPrompt") => ("UserPromptSubmit", None),
        ("cursor", "afterShellExecution" | "afterFileEdit" | "afterMCPExecution") => {
            ("PostToolUse", None)
        }
        ("cursor", "stop") if news["status"] == "error" => ("StopFailure", None),
        ("cursor", "stop") if news["status"] == "aborted" => ("Interrupt", None),
        ("cursor", "stop") => ("Stop", None),

        // OpenCode's plugin passes its bus events (see opencode_plugin).
        ("opencode", "chat.message") => ("UserPromptSubmit", None),
        ("opencode", "tool") => ("PostToolUse", None),
        ("opencode", "permission") => ("PermissionRequest", None),
        ("opencode", "session.idle") => ("Stop", None),
        ("opencode", "session.error") => ("StopFailure", None),
        _ => return None,
    };

    let mut claude = json!({ "hook_event_name": claude_event, "agent_kind": agent });

    // A Gemini notice is a question only when it asks for a tool's permission.
    if claude_event == "Notification" {
        claude["notification_type"] = json!(match news["notification_type"].as_str() {
            Some("ToolPermission") => "elicitation_dialog",
            _ => "other",
        });
        claude["message"] = json!(words.clone().unwrap_or_default());
    }
    if claude_event == "Stop"
        && let Some(words) = &words
    {
        claude["last_assistant_message"] = json!(words);
    }
    if claude_event == "StopFailure" {
        claude["error"] = json!(words.unwrap_or_else(|| format!("{agent} stopped on an error")));
    }

    // Each tool name has its own key in each agent's news.
    let tool = [&news["tool_name"], &news["toolName"], &news["tool"]["name"]]
        .into_iter()
        .find_map(|name| name.as_str());
    if let Some(tool) = tool {
        claude["tool_name"] = json!(tool);
    }
    crate::agentkit::copy_common(&news, &mut claude);
    Some(claude)
}

/// `aiconsole agent-hook <agent> <event>`: an agent's hook. It reads the agent's news on
/// stdin and passes it on. Outside AIConsole it does nothing. Cursor asks before a
/// message is sent, so it gets its yes.
pub fn agent_hook(args: &[String]) {
    let word = |at: usize| args.get(at).map(String::as_str).unwrap_or_default();
    let (agent, event) = (word(1), word(2));

    if (agent, event) == ("cursor", "beforeSubmitPrompt") {
        println!("{}", json!({ "continue": true }));
    }
    let Some((chat, port, token)) = hook_target() else {
        return;
    };

    let mut input = String::new();
    if !std::io::stdin().is_terminal() {
        let _ = std::io::stdin().read_to_string(&mut input);
    }
    if let Some(news) = bridge(agent, event, &input) {
        send_hook(&chat, port, &token, &news.to_string());
    }
}

// 21.2 Hook settings for each agent

/// What each agent's hook runs: this app, by a path with forward slashes so a Windows
/// shell and Git Bash both read it.
fn hook_line(app: &str, agent: &str, event: &str) -> String {
    format!("\"{app}\" agent-hook {agent} {event}")
}

/// Whether a hook entry is one of ours (from any copy of the app).
fn is_ours(entry: &Value) -> bool {
    entry.to_string().contains("agent-hook")
}

/// The file each agent reads its hooks from, under `home` (the person's folder).
fn hook_file(agent: &str, home: &Path) -> PathBuf {
    match agent {
        "gemini" => home.join(".gemini").join("settings.json"),
        "copilot" => {
            let own = std::env::var_os("COPILOT_HOME").map(PathBuf::from);
            own.unwrap_or_else(|| home.join(".copilot"))
                .join("hooks")
                .join("aiconsole.json")
        }
        "cursor" => home.join(".cursor").join("hooks.json"),
        _ => home
            .join(".config")
            .join("opencode")
            .join("plugins")
            .join("aiconsole.js"),
    }
}

/// Read a JSON settings file. A missing one is empty; a broken one is an error, so it is
/// never replaced.
fn read_json(file: &Path) -> Result<Value, String> {
    match std::fs::read_to_string(file) {
        Ok(text) if !text.trim().is_empty() => serde_json::from_str(&text)
            .map_err(|err| format!("{} is not valid JSON ({err}), left alone", file.display())),
        _ => Ok(json!({})),
    }
}

/// Take our hooks out of each event's list, add `ours`, and drop lists left empty.
pub fn merge_hooks(hooks: &mut Value, ours: &[(&str, Value)]) {
    if !hooks.is_object() {
        *hooks = json!({});
    }
    let Some(events) = hooks.as_object_mut() else {
        return;
    };

    for list in events.values_mut() {
        if let Some(entries) = list.as_array_mut() {
            entries.retain(|entry| !is_ours(entry));
        }
    }
    for (event, entry) in ours {
        let list = events.entry(event.to_string()).or_insert_with(|| json!([]));
        if let Some(entries) = list.as_array_mut() {
            entries.push(entry.clone());
        }
    }
    events.retain(|_, list| list.as_array().is_none_or(|entries| !entries.is_empty()));
}

/// The hook entries for an agent, by event.
fn agent_entries(agent: &str, app: &str) -> Vec<(&'static str, Value)> {
    let gemini = ["BeforeAgent", "AfterAgent", "BeforeTool", "AfterTool"];
    let gemini = gemini
        .into_iter()
        .chain(["Notification", "SessionStart", "SessionEnd"]);
    let copilot = [
        "userPromptSubmitted",
        "preToolUse",
        "postToolUse",
        "agentStop",
    ];
    let copilot = copilot
        .into_iter()
        .chain(["errorOccurred", "sessionStart", "sessionEnd"]);
    let cursor = [
        "beforeSubmitPrompt",
        "afterShellExecution",
        "afterFileEdit",
        "stop",
    ];

    match agent {
        "gemini" => gemini
            .map(|event| {
                let hook = json!({
                    "name": "aiconsole",
                    "type": "command",
                    "command": hook_line(app, agent, event),
                    "timeout": 5000,
                });
                (event, json!({ "hooks": [hook] }))
            })
            .collect(),
        "copilot" => copilot
            .map(|event| {
                let line = hook_line(app, agent, event);
                let entry = json!({
                    "type": "command",
                    "bash": line,
                    "powershell": format!("& {line}"),
                    "timeoutSec": 10,
                });
                (event, entry)
            })
            .collect(),
        "cursor" => cursor
            .into_iter()
            .map(|event| (event, json!({ "command": hook_line(app, agent, event) })))
            .collect(),
        _ => Vec::new(),
    }
}

/// OpenCode's plugin: it runs inside OpenCode and passes its events to the app. It does
/// nothing in a terminal outside AIConsole.
fn opencode_plugin(app: &str) -> String {
    let app = serde_json::to_string(app).unwrap_or_default();
    [
        "// AIConsole: passes OpenCode's news to the AIConsole pane it runs in.",
        &format!("const app = {app};"),
        "const send = (event, data) => {",
        "  if (!process.env.AICONSOLE_CHAT) return;",
        "  try {",
        "    const stdin = new Blob([JSON.stringify(data ?? {})]);",
        "    Bun.spawn([app, \"agent-hook\", \"opencode\", event], {",
        "      stdin, stdout: \"ignore\", stderr: \"ignore\" });",
        "  } catch {}",
        "};",
        "export const AIConsole = async () => ({",
        "  event: async ({ event }) => {",
        "    const known = [\"session.idle\", \"session.error\"];",
        "    if (known.includes(event.type)) send(event.type, event.properties);",
        "    if (event.type.startsWith(\"permission.\")) send(\"permission\", event.properties);",
        "  },",
        "  \"chat.message\": async () => send(\"chat.message\", {}),",
        "  \"tool.execute.after\": async (input) => send(\"tool\", { tool_name: input?.tool }),",
        "});",
        "",
    ]
    .join("\n")
}

/// Add (or with `add` false, take out) AIConsole's hooks for one agent. Only our own
/// entries change; the agent's other settings and hooks stay.
pub fn set_agent_hooks(agent: &str, home: &Path, app: &str, add: bool) -> Result<PathBuf, String> {
    if let Some(result) = crate::agentkit::set_hooks(agent, home, app, add) {
        return result;
    }
    let file = hook_file(agent, home);
    let save = |text: String| {
        let folder = file.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(folder).and_then(|()| std::fs::write(&file, text))
    };

    // Copilot's and OpenCode's files are ours alone.
    let whole_file = matches!(agent, "copilot" | "opencode");
    if whole_file && !add {
        let _ = std::fs::remove_file(&file);
        return Ok(file);
    }
    if agent == "opencode" {
        save(opencode_plugin(app)).map_err(|err| err.to_string())?;
        return Ok(file);
    }

    let mut settings = if whole_file {
        json!({})
    } else {
        read_json(&file)?
    };
    if !settings.is_object() {
        return Err(format!(
            "{} does not hold an object, left alone",
            file.display()
        ));
    }
    let ours = if add {
        agent_entries(agent, app)
    } else {
        Vec::new()
    };
    merge_hooks(&mut settings["hooks"], &ours);
    if agent != "gemini" {
        settings["version"] = json!(1);
    }

    let text = serde_json::to_string_pretty(&settings).map_err(|err| err.to_string())?;
    save(text).map_err(|err| err.to_string())?;
    Ok(file)
}

/// `aiconsole hooks setup|uninstall [agent]`. With no agent, setup covers each agent
/// whose program is on PATH, like cmux's.
pub fn hooks_command(args: &[String]) -> i32 {
    let (mut out, mut err) = cli::outputs();
    let add = match args.get(1).map(String::as_str) {
        Some("setup" | "install") => true,
        Some("uninstall" | "remove") => false,
        _ => {
            let names: Vec<&str> = all_agents().map(|(name, _)| name).collect();
            let usage = format!(
                "usage: aiconsole hooks setup|uninstall [{}]",
                names.join("|")
            );
            let _ = writeln!(err, "{usage}");
            return 2;
        }
    };
    let named = args.get(2).map(String::as_str);
    let path = crate::fresh_path().unwrap_or_default();
    let (home, app) = (crate::home_folder(), crate::app_path());

    let mut code = 0;
    for (agent, program) in all_agents() {
        if named.is_some_and(|named| named != agent) {
            continue;
        }
        if add && named.is_none() && crate::find_in(&path, program).is_none() {
            let _ = writeln!(out, "{agent}: skipped, {program} is not on PATH");
            continue;
        }
        match set_agent_hooks(agent, &home, &app, add) {
            Ok(file) => {
                let done = if add {
                    "hooks added to"
                } else {
                    "hooks taken out of"
                };
                let _ = writeln!(out, "{agent}: {done} {}", file.display());
            }
            Err(message) => {
                let _ = writeln!(err, "{agent}: {message}");
                code = 1;
            }
        }
    }
    if named.is_some_and(|named| all_agents().all(|(agent, _)| agent != named)) {
        let _ = writeln!(
            err,
            "aiconsole: no hooks for {}: it only shows its own escape \
            sequences (OSC 9, 99 and 777); `aiconsole surface resume set --agent NAME --session \
            ID` records its session so a restart can continue it",
            named.unwrap_or_default()
        );
        code = 1;
    }
    code
}

// 21.3 The tmux shim

/// What `claude-teams` runs: Claude with agent teams on, in a pane that looks like tmux to
/// it, so each teammate opens in an AIConsole pane (as cmux's claude-teams does).
fn claude_teams_text() -> String {
    let lines = [
        "@echo off",
        "rem AIConsole: Claude Code with agent teams, each teammate in its own pane.",
        "if not defined AICONSOLE_CHAT (",
        "  echo claude-teams: run this in an AIConsole pane 1>&2",
        "  exit /b 1",
        ")",
        "setlocal",
        "set \"AICONSOLE_TMUX=1\"",
        "set \"CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS=1\"",
        "set \"TMUX=aiconsole,%AICONSOLE_PORT%,0\"",
        "set \"TMUX_PANE=%%%AICONSOLE_CHAT%\"",
        "call claude --teammate-mode auto %*",
        "exit /b %ERRORLEVEL%",
    ];
    lines.join("\r\n") + "\r\n"
}

/// The tmux look-alike variables a wrapper sets, so the agent's teammates open in panes.
const TMUX_LINES: [&str; 5] = [
    "if not defined AICONSOLE_CHAT (",
    "  echo %~n0: run this in an AIConsole pane 1>&2",
    "  exit /b 1",
    ")",
    "set \"AICONSOLE_TMUX=1\"",
];

/// The wrappers beside claude-teams, as cmux has them: its name, and the program it runs.
/// codex-teams is Codex (through its own shim, which adds the hooks); the oh-my family is
/// each tool's own program, found further down PATH (never this shim: omp is both).
const WRAPPERS: [(&str, &str); 5] = [
    ("codex-teams", "codex"),
    ("omo", "opencode"),
    ("omx", "omx"),
    ("omc", "omc"),
    ("omp", "omp"),
];

/// Codex with its teammates in panes. It calls `codex`, so the shim's hook settings apply.
fn codex_teams_text() -> String {
    let mut lines: Vec<String> = ["@echo off".to_string(), "setlocal".to_string()].into();
    lines.extend(TMUX_LINES.map(String::from));
    lines.extend([
        "set \"TMUX=aiconsole,%AICONSOLE_PORT%,0\"".to_string(),
        "set \"TMUX_PANE=%%%AICONSOLE_CHAT%\"".to_string(),
        "call codex %*".to_string(),
        "exit /b %ERRORLEVEL%".to_string(),
    ]);
    lines.join("\r\n") + "\r\n"
}

fn wrapper_text(program: &str) -> String {
    let mut lines: Vec<String> = ["@echo off".to_string(), "setlocal".to_string()].into();
    lines.extend(TMUX_LINES.map(String::from));
    lines.extend([
        "set \"TMUX=aiconsole,%AICONSOLE_PORT%,0\"".to_string(),
        "set \"TMUX_PANE=%%%AICONSOLE_CHAT%\"".to_string(),
        "set \"REAL=\"".to_string(),
        format!("for /f \"delims=\" %%F in ('where $PATH:{program} 2^>nul') do ("),
        "  if not defined REAL if /i not \"%%~dpF\"==\"%~dp0\" (".to_string(),
        "    for %%X in (.exe .cmd .bat .com) do if /i \"%%~xF\"==\"%%X\" set \"REAL=%%F\"".into(),
        "  )".to_string(),
        ")".to_string(),
        "if not defined REAL (".to_string(),
        format!("  echo %~n0: could not find {program} on PATH 1>&2"),
        "  exit /b 9009".to_string(),
        ")".to_string(),
        "call \"%REAL%\" %*".to_string(),
        "exit /b %ERRORLEVEL%".to_string(),
    ]);
    lines.join("\r\n") + "\r\n"
}

/// Write claude-teams.cmd, and link the app in as tmux.exe (a hard link costs no space;
/// a copy when the folder is on another drive). A tmux.exe in use is left as it is.
pub fn write_agent_shims(folder: &Path, app: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)?;
    std::fs::write(folder.join("claude-teams.cmd"), claude_teams_text())?;
    for (name, program) in WRAPPERS {
        let text = if name == "codex-teams" {
            codex_teams_text()
        } else {
            wrapper_text(program)
        };
        std::fs::write(folder.join(format!("{name}.cmd")), text)?;
    }

    let tmux = folder.join("tmux.exe");
    let _ = std::fs::remove_file(&tmux);
    if !tmux.exists() && std::fs::hard_link(app, &tmux).is_err() {
        std::fs::copy(app, &tmux)?;
    }
    Ok(())
}

/// Whether this run is the tmux shim: the app under the name tmux.
pub fn is_tmux() -> bool {
    let exe = std::env::current_exe().unwrap_or_default();
    exe.file_stem()
        .is_some_and(|stem| stem.eq_ignore_ascii_case("tmux"))
}

/// One pane as tmux formats see it.
#[derive(Clone, Debug, PartialEq)]
struct Pane {
    id: u64,
    title: String,
    folder: String,
    active: bool,
    window: u64,
    window_index: usize,
    index: usize,
}

/// Every pane, from the app's chat and workspace lists. Each terminal is one, the tab a
/// pane shows or not (a teammate stays found under another tab); a browser isn't.
fn panes(ask: &mut Ask) -> Result<Vec<Pane>, String> {
    let chats = ask("chat.list", json!({}))?;
    let workspaces = ask("workspace.list", json!({}))?;
    let chats = chats.as_array().cloned().unwrap_or_default();
    let workspaces = workspaces.as_array().cloned().unwrap_or_default();

    let mut found = Vec::new();
    for (window_index, workspace) in workspaces.iter().enumerate() {
        let inside = chats
            .iter()
            .filter(|chat| chat["workspace"] == workspace["id"] && chat["kind"] == "terminal");
        for (index, chat) in inside.enumerate() {
            let Some(id) = chat["id"].as_u64() else {
                continue;
            };
            found.push(Pane {
                id,
                title: chat["name"].as_str().unwrap_or_default().to_string(),
                folder: chat["folder"].as_str().unwrap_or_default().to_string(),
                active: chat["focused"] == true,
                window: workspace["id"].as_u64().unwrap_or_default(),
                window_index,
                index,
            });
        }
    }
    Ok(found)
}

/// Fill in a tmux format, like "#{session_name}:#{window_id}.#{pane_id}". Names it
/// doesn't know become empty, as in tmux.
fn format_pane(format: &str, pane: &Pane) -> String {
    let mut text = String::new();
    let mut rest = format;

    while let Some(start) = rest.find("#{") {
        text.push_str(&rest[..start]);
        let Some(end) = rest[start..].find('}') else {
            break;
        };
        let value = match &rest[start + 2..start + end] {
            "pane_id" => format!("%{}", pane.id),
            "session_name" => "aiconsole".into(),
            "session_id" => "$0".into(),
            "window_id" => format!("@{}", pane.window),
            "window_index" => pane.window_index.to_string(),
            "pane_index" => pane.index.to_string(),
            "pane_title" => pane.title.clone(),
            "pane_current_path" => pane.folder.clone(),
            "pane_active" => u8::from(pane.active).to_string(),
            _ => String::new(),
        };
        text.push_str(&value);
        rest = &rest[start + end + 1..];
    }
    text.push_str(rest);
    text
}

/// A pane named by a tmux target: "%5", "aiconsole:@1.%5", or nothing for this pane.
fn target(flags: &Flags, current: Option<u64>) -> Result<u64, String> {
    match flags.value('t') {
        Some(name) => {
            let id = name.rsplit_once('%').map(|(_, id)| id);
            id.and_then(|id| id.parse().ok())
                .ok_or_else(|| format!("can't find pane: {name}"))
        }
        None => current.ok_or_else(|| "no current pane".to_string()),
    }
}

/// A command's flags and the words after them, tmux style: flags first, `--` ends them.
struct Flags {
    given: Vec<(char, String)>,
    words: Vec<String>,
}

impl Flags {
    /// `takes_value` lists the letters followed by a value.
    fn read(args: &[String], takes_value: &str) -> Self {
        let mut given = Vec::new();
        let mut at = 0;

        while let Some(arg) = args.get(at) {
            if arg == "--" {
                at += 1;
                break;
            }
            let Some(letters) = arg.strip_prefix('-').filter(|letters| !letters.is_empty()) else {
                break;
            };
            at += 1;
            for (place, letter) in letters.char_indices() {
                if !takes_value.contains(letter) {
                    given.push((letter, String::new()));
                    continue;
                }
                // The value is the rest of the word, or the next word.
                let joined = &letters[place + letter.len_utf8()..];
                let value = if joined.is_empty() {
                    at += 1;
                    args.get(at - 1).cloned().unwrap_or_default()
                } else {
                    joined.to_string()
                };
                given.push((letter, value));
                break;
            }
        }
        Self {
            given,
            words: args[at.min(args.len())..].to_vec(),
        }
    }

    fn has(&self, letter: char) -> bool {
        self.given.iter().any(|(given, _)| *given == letter)
    }

    fn value(&self, letter: char) -> Option<&str> {
        self.given
            .iter()
            .find(|(given, _)| *given == letter)
            .map(|(_, value)| value.as_str())
    }
}

/// A call to the app: a method and its parameters, and the answer.
type Ask<'a> = dyn FnMut(&str, Value) -> Result<Value, String> + 'a;

/// tmux's key names, as the app's keys (see 6).
fn key_name(word: &str) -> Option<String> {
    let named = match word {
        "Enter" | "C-m" => "enter",
        "Escape" | "C-[" => "escape",
        "Tab" => "tab",
        "BSpace" => "backspace",
        "Space" => "space",
        "Up" => "up",
        "Down" => "down",
        "Left" => "left",
        "Right" => "right",
        _ => {
            let letter = word.strip_prefix("C-").filter(|letter| letter.len() == 1)?;
            return Some(format!("ctrl-{}", letter.to_lowercase()));
        }
    };
    Some(named.to_string())
}

/// Run one tmux command against the app. `current` is the pane it runs in. Returns what
/// tmux would print.
fn run_tmux(args: &[String], current: Option<u64>, ask: &mut Ask) -> Result<String, String> {
    // tmux's own flags (socket, config file) come before the command.
    let globals = Flags::read(args, "LSfc");
    let Some((command, rest)) = globals.words.split_first() else {
        return Err("no command given".into());
    };

    let read = |takes_value| Flags::read(rest, takes_value);
    let first_pane = |panes: Vec<Pane>, id: u64| {
        panes
            .into_iter()
            .find(|pane| pane.id == id)
            .ok_or(format!("can't find pane: %{id}"))
    };

    match command.as_str() {
        "split-window" | "splitw" | "new-window" | "neww" => {
            let flags = read("celpFtn");
            let here = std::env::current_dir()
                .unwrap_or_default()
                .display()
                .to_string();
            let folder = flags.value('c').map_or(here, String::from);
            let mut params = json!({ "folder": folder });

            // A split goes beside its target pane, in that pane's workspace: -h side by
            // side, else below, and -b before it. Its command is typed into the new shell.
            // A new window is a pane of its own, running the command.
            let split = command.starts_with("split");
            let method = if split {
                let direction = match (flags.has('h'), flags.has('b')) {
                    (true, false) => "right",
                    (true, true) => "left",
                    (false, false) => "down",
                    (false, true) => "up",
                };
                params["chat"] = json!(target(&flags, current)?);
                params["direction"] = json!(direction);
                if !flags.words.is_empty() {
                    params["command"] = json!(flags.words.join(" "));
                }
                "pane.split"
            } else {
                if !flags.words.is_empty() {
                    params["command"] = json!(format!("cmd /d /c {}", flags.words.join(" ")));
                }
                "chat.new"
            };

            let id = ask(method, params)?["chat"].as_u64().unwrap_or_default();
            if flags.has('d')
                && let Some(back) = current
            {
                let _ = ask("chat.focus", json!({ "chat": back }));
            }
            if !flags.has('P') {
                return Ok(String::new());
            }
            let place = "#{session_name}:#{window_index}.#{pane_index}";
            let format = flags.value('F').unwrap_or(place);
            Ok(format_pane(format, &first_pane(panes(ask)?, id)?))
        }

        "send-keys" | "send" => {
            let flags = read("Nt");
            let chat = target(&flags, current)?;
            for word in &flags.words {
                match key_name(word).filter(|_| !flags.has('l')) {
                    Some(key) => ask("chat.send_key", json!({ "chat": chat, "key": key }))?,
                    None => ask("chat.send_text", json!({ "chat": chat, "text": word }))?,
                };
            }
            Ok(String::new())
        }

        "capture-pane" | "capturep" => {
            let chat = target(&read("bEMSt"), current)?;
            let screen = ask("chat.read_screen", json!({ "chat": chat }))?;
            Ok(screen["text"].as_str().unwrap_or_default().to_string())
        }

        "kill-pane" | "killp" | "kill-window" | "killw" => {
            let chat = target(&read("t"), current)?;
            ask("chat.close", json!({ "chat": chat }))?;
            Ok(String::new())
        }

        // Only focus: titles and styles (-T, -P) change nothing here.
        "select-pane" | "selectp" => {
            let flags = read("tTP");
            if !flags.has('T') && !flags.has('P') {
                ask("chat.focus", json!({ "chat": target(&flags, current)? }))?;
            }
            Ok(String::new())
        }

        "list-panes" | "lsp" | "list-windows" | "lsw" => {
            let flags = read("Fft");
            let format = flags
                .value('F')
                .unwrap_or("#{pane_index}: #{pane_id} #{pane_title}");
            let panes = panes(ask)?;

            // Without -a or -s, only the panes in the target's workspace.
            let window = target(&flags, current).ok().and_then(|id| {
                panes
                    .iter()
                    .find(|pane| pane.id == id)
                    .map(|pane| pane.window)
            });
            let all = flags.has('a') || flags.has('s');
            let lines: Vec<String> = panes
                .iter()
                .filter(|pane| all || window.is_none_or(|window| pane.window == window))
                .map(|pane| format_pane(format, pane))
                .collect();
            Ok(lines.join("\n"))
        }

        "display-message" | "display" => {
            let flags = read("cdtF");
            let format = flags
                .value('F')
                .map(String::from)
                .unwrap_or(flags.words.join(" "));
            let pane = first_pane(panes(ask)?, target(&flags, current)?)?;
            Ok(format_pane(&format, &pane))
        }

        "has-session" | "has" => ask("system.ping", json!({})).map(|_| String::new()),

        // Layout, sizes, options and hooks are the app's own business.
        "select-layout" | "selectl" | "resize-pane" | "resizep" | "set-option" | "set"
        | "set-window-option" | "setw" | "set-hook" | "refresh-client" | "rename-window"
        | "renamew" | "select-window" | "selectw" | "source-file" | "bind-key" => Ok(String::new()),

        _ => Err(format!("{command} is not supported in AIConsole")),
    }
}

/// The real tmux further down PATH, never this shim.
fn real_tmux() -> Option<PathBuf> {
    let own = std::env::current_exe().ok()?.parent()?.to_path_buf();
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|dir| !same_folder(dir, &own))
        .map(|dir| dir.join("tmux.exe"))
        .find(|file| file.is_file())
}

fn same_folder(one: &Path, other: &Path) -> bool {
    let full = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    full(one) == full(other)
}

/// Run as tmux. Only a pane started by claude-teams (AICONSOLE_TMUX) talks to the app;
/// anywhere else the command goes to a real tmux.
pub fn tmux_main(args: &[String]) -> i32 {
    let (mut out, mut err) = cli::outputs();

    if std::env::var_os("AICONSOLE_TMUX").is_none() {
        let Some(tmux) = real_tmux() else {
            let _ = writeln!(
                err,
                "tmux: not installed (AIConsole's works under claude-teams)"
            );
            return 127;
        };
        let status = std::process::Command::new(tmux).args(args).status();
        return status.ok().and_then(|status| status.code()).unwrap_or(1);
    }

    if args.first().is_some_and(|arg| arg == "-V") {
        let _ = writeln!(out, "tmux 3.4");
        return 0;
    }

    let pane = std::env::var("TMUX_PANE").ok();
    let pane = pane
        .as_deref()
        .and_then(|pane| pane.trim_start_matches('%').parse().ok());
    let current = pane.or_else(|| std::env::var("AICONSOLE_CHAT").ok()?.parse().ok());

    let outcome = cli::find_port(&settings_folder()).and_then(|(port, token)| {
        let mut ask = |method: &str, params: Value| cli::ask(port, &token, method, &params);
        run_tmux(args, current, &mut ask)
    });
    match outcome {
        Ok(text) => {
            if !text.is_empty() {
                let _ = writeln!(out, "{text}");
            }
            0
        }
        Err(message) => {
            let _ = writeln!(err, "tmux: {message}");
            1
        }
    }
}

// 21.4 Tests

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Status, read_hook};

    fn words(text: &str) -> Vec<String> {
        text.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn each_agent_reads_as_claude() {
        let status = |agent, event, input| {
            let news = bridge(agent, event, input).unwrap();
            read_hook(&news.to_string())
        };

        // Gemini: its turn and its question (shapes from Gemini CLI's hooks reference).
        let working = Some((Status::Working, None));
        assert_eq!(
            status("gemini", "BeforeAgent", r#"{"prompt":"hi"}"#),
            working
        );
        let after = r#"{"prompt":"hi","prompt_response":"All done","stop_hook_active":false}"#;
        let done = Some((Status::Done, Some("All done".into())));
        assert_eq!(status("gemini", "AfterAgent", after), done);
        let ask = r#"{"notification_type":"ToolPermission","message":"Allow run_shell_command?"}"#;
        let asked = Some((Status::NeedsYou, Some("Allow run_shell_command?".into())));
        assert_eq!(status("gemini", "Notification", ask), asked);
        assert_eq!(
            status("gemini", "Notification", r#"{"notification_type":"Info"}"#),
            None
        );

        // Copilot: an error ends the turn as an error.
        let error = r#"{"error":{"message":"Model overloaded","name":"Error"}}"#;
        let failed = Some((Status::Error, Some("Model overloaded".into())));
        assert_eq!(status("copilot", "errorOccurred", error), failed);
        assert_eq!(
            status("copilot", "agentStop", "{}"),
            Some((Status::Done, None))
        );
        let tool = r#"{"toolName":"bash","toolArgs":"{}"}"#;
        assert_eq!(
            status("copilot", "preToolUse", tool),
            Some((Status::Working, None))
        );

        // Cursor: how its turn ended.
        let (done, ready) = (Some((Status::Done, None)), Some((Status::Ready, None)));
        assert_eq!(status("cursor", "stop", r#"{"status":"completed"}"#), done);
        assert_eq!(status("cursor", "stop", r#"{"status":"aborted"}"#), ready);
        let err = status("cursor", "stop", r#"{"status":"error"}"#);
        assert_eq!(
            err,
            Some((Status::Error, Some("cursor stopped on an error".into())))
        );

        // OpenCode's plugin events.
        assert_eq!(
            status("opencode", "session.idle", "{}"),
            Some((Status::Done, None))
        );
        let permission = status("opencode", "permission", r#"{"tool":{"name":"bash"}}"#);
        assert_eq!(
            permission,
            Some((Status::NeedsYou, Some("Wants to use bash".into())))
        );

        // Unknown news changes nothing, and each names its agent.
        assert_eq!(bridge("gemini", "BeforeModel", "{}"), None);
        assert_eq!(bridge("amp", "anything", "{}"), None);
        let named = bridge("copilot", "agentStop", "").unwrap();
        assert_eq!(named["agent_kind"], "copilot");
    }

    fn scratch(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("aiconsole-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        folder
    }

    #[test]
    fn hook_settings_keep_the_agents_own() {
        let home = scratch("home");
        let app = "C:/Apps/aiconsole.exe";

        // Gemini's settings and another hook stay; ours are added once, even twice over.
        let gemini = home.join(".gemini").join("settings.json");
        std::fs::create_dir_all(gemini.parent().unwrap()).unwrap();
        let theirs = r#"{"theme":"Dracula","hooks":{"AfterAgent":[
            {"hooks":[{"type":"command","command":"say done"}]}]}}"#;
        std::fs::write(&gemini, theirs).unwrap();
        set_agent_hooks("gemini", &home, app, true).unwrap();
        set_agent_hooks("gemini", &home, app, true).unwrap();

        let saved = read_json(&gemini).unwrap();
        assert_eq!(saved["theme"], "Dracula");
        let after = saved["hooks"]["AfterAgent"].as_array().unwrap();
        assert_eq!(after.len(), 2);
        let command = &after[1]["hooks"][0]["command"];
        assert_eq!(
            command,
            "\"C:/Apps/aiconsole.exe\" agent-hook gemini AfterAgent"
        );
        assert_eq!(saved["hooks"]["BeforeTool"].as_array().unwrap().len(), 1);

        // Taking them out leaves theirs.
        set_agent_hooks("gemini", &home, app, false).unwrap();
        let saved = read_json(&gemini).unwrap();
        assert_eq!(saved["hooks"]["AfterAgent"].as_array().unwrap().len(), 1);
        assert!(saved["hooks"].get("BeforeTool").is_none());

        // A broken file is never replaced.
        std::fs::write(&gemini, "{ broken").unwrap();
        assert!(set_agent_hooks("gemini", &home, app, true).is_err());
        assert_eq!(std::fs::read_to_string(&gemini).unwrap(), "{ broken");

        // Copilot's file is ours, in its version 1 shape, for bash and PowerShell.
        let copilot = set_agent_hooks("copilot", &home, app, true).unwrap();
        let saved = read_json(&copilot).unwrap();
        assert_eq!(saved["version"], 1);
        let stop = &saved["hooks"]["agentStop"][0];
        assert_eq!(
            stop["powershell"],
            "& \"C:/Apps/aiconsole.exe\" agent-hook copilot agentStop"
        );
        set_agent_hooks("copilot", &home, app, false).unwrap();
        assert!(!copilot.exists());

        // Cursor's and OpenCode's.
        let cursor = set_agent_hooks("cursor", &home, app, true).unwrap();
        assert_eq!(
            read_json(&cursor).unwrap()["hooks"]["stop"][0]["command"],
            "\"C:/Apps/aiconsole.exe\" agent-hook cursor stop"
        );
        let plugin = set_agent_hooks("opencode", &home, app, true).unwrap();
        let text = std::fs::read_to_string(&plugin).unwrap();
        assert!(
            text.contains(r#"const app = "C:/Apps/aiconsole.exe";"#),
            "{text}"
        );
        assert!(text.contains("session.idle"));

        let _ = std::fs::remove_dir_all(&home);
    }

    /// A stand-in for the app: two workspaces, chat 2 focused, and every call recorded.
    fn fake_app(calls: &mut Vec<String>) -> impl FnMut(&str, Value) -> Result<Value, String> {
        move |method: &str, params: Value| {
            calls.push(format!("{method} {params}"));
            Ok(match method {
                "chat.list" => json!([
                    {"id": 2, "kind": "terminal", "name": "lead", "folder": "C:/repo",
                        "focused": true, "workspace": 1},
                    {"id": 5, "kind": "terminal", "name": "repo", "folder": "C:/repo",
                        "focused": false, "workspace": 1},
                    {"id": 6, "kind": "browser", "name": "docs", "folder": "https://x/",
                        "focused": false, "workspace": 1},
                    {"id": 9, "kind": "terminal", "name": "other", "folder": "C:/x",
                        "focused": false, "workspace": 7},
                ]),
                "workspace.list" => json!([
                    {"id": 1, "panes": [2, 5]},
                    {"id": 7, "panes": [9]},
                ]),
                "chat.new" | "pane.split" => json!({ "chat": 5 }),
                "chat.read_screen" => json!({ "text": "PS> echo hi\nhi" }),
                _ => json!({}),
            })
        }
    }

    fn tmux(line: &str, calls: &mut Vec<String>) -> Result<String, String> {
        let mut app = fake_app(calls);
        run_tmux(&words(line), Some(2), &mut app)
    }

    #[test]
    fn tmux_commands_become_pane_calls() {
        let mut calls = Vec::new();

        // Claude's split: a new pane beside the target, its id printed in the asked format.
        let printed = tmux("split-window -t %2 -h -P -F #{pane_id}", &mut calls).unwrap();
        assert_eq!(printed, "%5");
        assert!(calls[0].starts_with("pane.split "), "{calls:?}");
        let split: Value = serde_json::from_str(&calls[0]["pane.split ".len()..]).unwrap();
        assert_eq!(
            (&split["chat"], &split["direction"]),
            (&json!(2), &json!("right"))
        );
        calls.clear();
        tmux("split-window -b -- claude --agent-id a1", &mut calls).unwrap();
        let split: Value = serde_json::from_str(&calls[0]["pane.split ".len()..]).unwrap();
        assert_eq!(split["direction"], "up");
        assert_eq!(split["command"], "claude --agent-id a1");
        calls.clear();
        tmux("new-window", &mut calls).unwrap();
        assert!(calls[0].starts_with("chat.new {\"folder\":"), "{calls:?}");

        // Typing a command, then Enter as a key; -l keeps names as text.
        calls.clear();
        tmux("send-keys -t %5 claude Enter", &mut calls).unwrap();
        assert_eq!(
            calls,
            [
                r#"chat.send_text {"chat":5,"text":"claude"}"#,
                r#"chat.send_key {"chat":5,"key":"enter"}"#,
            ]
        );
        calls.clear();
        tmux("send-keys -l -t %5 Enter C-c", &mut calls).unwrap();
        assert_eq!(calls[1], r#"chat.send_text {"chat":5,"text":"C-c"}"#);
        calls.clear();
        tmux("send-keys C-c", &mut calls).unwrap();
        assert_eq!(calls, [r#"chat.send_key {"chat":2,"key":"ctrl-c"}"#]);

        // Reading, closing, focusing; a title change only is no call.
        assert_eq!(
            tmux("capture-pane -p -t %5", &mut calls).unwrap(),
            "PS> echo hi\nhi"
        );
        calls.clear();
        tmux("kill-pane -t aiconsole:@1.%5", &mut calls).unwrap();
        tmux("select-pane -t %5", &mut calls).unwrap();
        tmux("select-pane -t %5 -T researcher", &mut calls).unwrap();
        assert_eq!(
            calls,
            [r#"chat.close {"chat":5}"#, r#"chat.focus {"chat":5}"#]
        );

        // Listing this workspace's panes, and the current pane's names.
        let listed = tmux(
            "list-panes -F #{pane_id}:#{pane_index}:#{pane_active}",
            &mut calls,
        );
        assert_eq!(listed.unwrap(), "%2:0:1\n%5:1:0");
        let all = tmux("list-panes -a -F #{pane_id}", &mut calls).unwrap();
        assert_eq!(all, "%2\n%5\n%9");
        let here = tmux(
            "display-message -p #{session_name}:#{window_id}.#{pane_id}",
            &mut calls,
        );
        assert_eq!(here.unwrap(), "aiconsole:@1.%2");

        // Layout is a no-op; something else is refused plainly.
        assert_eq!(tmux("select-layout main-vertical", &mut calls).unwrap(), "");
        let refused = tmux("-L sock attach-session", &mut calls);
        assert_eq!(
            refused,
            Err("attach-session is not supported in AIConsole".into())
        );
    }

    #[test]
    fn tmux_flags_are_read_like_tmux() {
        let flags = Flags::read(&words("-hP -t%3 -F #{pane_id} -- echo -n hi"), "tF");
        assert!(flags.has('h') && flags.has('P'));
        assert_eq!(flags.value('t'), Some("%3"));
        assert_eq!(flags.value('F'), Some("#{pane_id}"));
        assert_eq!(flags.words, ["echo", "-n", "hi"]);
        assert_eq!(target(&flags, None), Ok(3));
        assert!(target(&Flags::read(&words("-t lead"), "t"), Some(1)).is_err());
    }

    #[test]
    fn claude_teams_looks_like_tmux_to_claude() {
        // A fake claude prints what it got; claude-teams runs it in a pane's settings.
        let folder = scratch("teams");
        let bin = folder.join("bin");
        write_agent_shims(&bin, &std::env::current_exe().unwrap()).unwrap();
        assert!(bin.join("tmux.exe").is_file());

        let fake = "@echo TMUX=%TMUX% PANE=%TMUX_PANE% \
            TEAMS=%CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS% SHIM=%AICONSOLE_TMUX% ARGS=%*\r\n";
        std::fs::write(bin.join("claude.cmd"), fake).unwrap();

        // Both are found through PATH, as in a pane (the folder isn't searched first when
        // NoDefaultCurrentDirectoryInExePath is set).
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut dirs = vec![bin.clone()];
        dirs.extend(std::env::split_paths(&path));
        let path = std::env::join_paths(dirs).unwrap();

        let output = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "claude-teams", "--model", "opus"])
            .env("PATH", &path)
            .env("AICONSOLE_CHAT", "4")
            .env("AICONSOLE_PORT", "5150")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        let want = "TMUX=aiconsole,5150,0 PANE=%4 TEAMS=1 SHIM=1 \
            ARGS=--teammate-mode auto --model opus";
        assert_eq!(text.trim(), want);

        // Outside a pane it says so.
        let outside = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "claude-teams"])
            .env("PATH", &path)
            .env_remove("AICONSOLE_CHAT")
            .output()
            .unwrap();
        assert_eq!(outside.status.code(), Some(1));

        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn the_wrappers_run_their_program_with_tmux_variables() {
        let folder = scratch("wrappers");
        let (bin, real) = (folder.join("bin"), folder.join("real"));
        write_agent_shims(&bin, &std::env::current_exe().unwrap()).unwrap();
        std::fs::create_dir_all(&real).unwrap();

        // Each program is a fake further down PATH that says it ran. omp is both a wrapper
        // here and a program, so the wrapper must find the other one, not itself.
        let fake = "@echo RAN %~n0 TMUX=%TMUX% PANE=%TMUX_PANE% SHIM=%AICONSOLE_TMUX% ARGS=%*\r\n";
        for program in ["opencode", "omx", "omc", "omp", "codex"] {
            std::fs::write(real.join(format!("{program}.cmd")), fake).unwrap();
        }
        // codex-teams goes through the codex shim first, as in a pane; stand in for it.
        std::fs::copy(real.join("codex.cmd"), bin.join("codex.cmd")).unwrap();

        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut dirs = vec![bin.clone(), real.clone()];
        dirs.extend(std::env::split_paths(&path));
        let path = std::env::join_paths(dirs).unwrap();

        let run = |name: &str| {
            let output = std::process::Command::new("cmd.exe")
                .args(["/d", "/c", name, "--flag"])
                .env("PATH", &path)
                .env("AICONSOLE_CHAT", "6")
                .env("AICONSOLE_PORT", "4100")
                .output()
                .unwrap();
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };
        let tmux = "TMUX=aiconsole,4100,0 PANE=%6 SHIM=1 ARGS=--flag";
        assert_eq!(run("codex-teams"), format!("RAN codex {tmux}"));
        assert_eq!(run("omo"), format!("RAN opencode {tmux}"));
        assert_eq!(run("omx"), format!("RAN omx {tmux}"));
        assert_eq!(run("omc"), format!("RAN omc {tmux}"));
        assert_eq!(run("omp"), format!("RAN omp {tmux}"));

        // With the program missing it says so, and ends (it must not call itself).
        std::fs::remove_file(real.join("omx.cmd")).unwrap();
        let missing = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "omx"])
            .env("PATH", &path)
            .env("AICONSOLE_CHAT", "6")
            .output()
            .unwrap();
        assert_eq!(missing.status.code(), Some(9009));
        assert!(String::from_utf8_lossy(&missing.stderr).contains("could not find omx"));

        let _ = std::fs::remove_dir_all(&folder);
    }
}

// Property tests (proptest).
#[cfg(test)]
mod props {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn tmux_words_never_panic(
            words in prop::collection::vec(
                prop_oneof![
                    "\\PC{0,10}",
                    prop::sample::select(vec![
                        "split-window", "send-keys", "capture-pane", "list-panes", "display-message",
                        "new-window", "kill-pane", "select-pane", "-t", "-h", "-v", "-P", "-F",
                        "-p", "-l", "-c", "%2", "%x", "#{pane_id}", "Enter", "C-c", "--", "-e",
                    ]).prop_map(String::from),
                ],
                0..10,
            ),
            current in prop::option::of(0u64..9),
        ) {
            let mut ask = |_: &str, _: Value| -> Result<Value, String> {
                Ok(json!([{"id": 2, "kind": "terminal", "name": "a", "folder": "C:/x",
                    "focused": true, "workspace": 1}]))
            };
            let _ = run_tmux(&words, current, &mut ask);
        }

        #[test]
        fn tmux_key_names_never_panic(word in "\\PC{0,12}") {
            let _ = key_name(&word);
        }
    }
}
