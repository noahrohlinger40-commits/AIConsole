// 34. More agents
//
// Beyond Claude and Codex (see 10) and the four in agents.rs (Gemini, Copilot, Cursor,
// OpenCode), this file knows the rest of cmux's list. Each agent is one row of EXTRA: its
// program, the words that continue a session, and how its hooks are installed.
//
// Hooks: Factory (droid), Qoder and CodeBuddy read Claude's hook format, Kiro reads one
// file per hook, Pi and OMP load a TypeScript extension, Hermes and Rovo Dev read a block
// of their YAML config. `aiconsole hooks setup <agent>` writes each, and `aiconsole
// agent-hook <agent> <event>` turns its news into Claude's shape for the app. Amp, Grok,
// Antigravity and Campfire have no hook system we could confirm, so they get no installer;
// a script that knows their session id records it with `aiconsole surface resume set`.
//
// Resume: a pane remembers an agent's session id (from its hooks) and a restart types the
// agent's own resume line into the fresh shell, as it does for Claude and Codex.
//
// Contents:
//   34.1 The agent table
//   34.2 Hook news in Claude's shape
//   34.3 Hook settings
//   34.4 Tests

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::session::valid_id;
use crate::{CLAUDE, CODEX, Tool};

// 34.1 The agent table

/// How an agent's hooks are installed.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Hooks {
    /// Claude's format in the agent's settings.json, under a "hooks" key.
    ClaudeJson(&'static str),
    /// One file of hooks, in Kiro's format.
    Kiro,
    /// A TypeScript extension, in the folder under the home folder.
    Extension(&'static str),
    /// A marked block in the agent's YAML config: its path and the key it adds.
    Yaml(&'static str, &'static str),
    /// No hook system we could confirm.
    None,
}

pub struct Extra {
    pub slug: &'static str,
    pub name: &'static str,
    pub program: &'static str,
    /// What follows the program to continue a session; {id} is the session id.
    pub resume: &'static [&'static str],
    pub hooks: Hooks,
}

const fn row(
    slug: &'static str,
    name: &'static str,
    program: &'static str,
    resume: &'static [&'static str],
    hooks: Hooks,
) -> Extra {
    Extra {
        slug,
        name,
        program,
        resume,
        hooks,
    }
}

/// The agents here, with cmux's resume commands (its session restore page).
pub const EXTRA: &[Extra] = &[
    row(
        "gemini",
        "Gemini",
        "gemini",
        &["--resume", "{id}"],
        Hooks::None,
    ),
    row(
        "copilot",
        "Copilot",
        "copilot",
        &["--resume", "{id}"],
        Hooks::None,
    ),
    row(
        "cursor",
        "Cursor",
        "cursor-agent",
        &["--resume", "{id}"],
        Hooks::None,
    ),
    row(
        "opencode",
        "OpenCode",
        "opencode",
        &["--session", "{id}"],
        Hooks::None,
    ),
    row(
        "factory",
        "Factory",
        "droid",
        &["--resume", "{id}"],
        Hooks::ClaudeJson(".factory"),
    ),
    row(
        "qoder",
        "Qoder",
        "qodercli",
        &["--resume", "{id}"],
        Hooks::ClaudeJson(".qoder"),
    ),
    row(
        "codebuddy",
        "CodeBuddy",
        "codebuddy",
        &["--resume", "{id}"],
        Hooks::ClaudeJson(".codebuddy"),
    ),
    row(
        "kiro",
        "Kiro",
        "kiro-cli",
        &["chat", "--resume"],
        Hooks::Kiro,
    ),
    row(
        "pi",
        "Pi",
        "pi",
        &["--session", "{id}"],
        Hooks::Extension(".pi/agent/extensions"),
    ),
    row(
        "omp",
        "OMP",
        "omp",
        &["--session", "{id}"],
        Hooks::Extension(".omp/agent/extensions"),
    ),
    row(
        "hermes",
        "Hermes",
        "hermes",
        &["--resume", "{id}"],
        Hooks::Yaml(".hermes/config.yaml", "hooks"),
    ),
    row(
        "rovodev",
        "Rovo Dev",
        "acli",
        &["rovodev", "run", "--restore", "{id}"],
        Hooks::Yaml(".rovodev/config.yml", "eventHooks"),
    ),
    row("grok", "Grok", "grok", &["-r", "{id}"], Hooks::None),
    row(
        "amp",
        "Amp",
        "amp",
        &["threads", "continue", "{id}"],
        Hooks::None,
    ),
    row(
        "antigravity",
        "Antigravity",
        "agy",
        &["--conversation", "{id}"],
        Hooks::None,
    ),
    row(
        "campfire",
        "Campfire",
        "campfire",
        &["--session", "{id}"],
        Hooks::None,
    ),
];

fn extra(slug: &str) -> Option<&'static Extra> {
    EXTRA.iter().find(|row| row.slug == slug)
}

/// The agents whose hooks `hooks setup` installs, as (slug, program).
pub fn installable() -> impl Iterator<Item = (&'static str, &'static str)> {
    EXTRA
        .iter()
        .filter(|row| row.hooks != Hooks::None)
        .map(|row| (row.slug, row.program))
}

/// The program as the app's Tool, so a pane can remember the agent that ran in it.
pub fn tool_of(slug: &str) -> Option<Tool> {
    match slug {
        "claude" => Some(CLAUDE),
        "codex" => Some(CODEX),
        _ => extra(slug).map(|row| Tool {
            name: row.name,
            program: row.program,
            model_flag: "",
            models: &[],
            status_args: ["", ""],
        }),
    }
}

/// A saved program name ("droid") as its Tool.
pub fn tool_named(program: &str) -> Option<Tool> {
    [CLAUDE, CODEX]
        .into_iter()
        .find(|tool| tool.program == program)
        .or_else(|| {
            EXTRA
                .iter()
                .find(|row| row.program == program)
                .and_then(|row| tool_of(row.slug))
        })
}

/// The line typed into a shell to continue an agent's session. None for an id that isn't
/// plain (it goes into a command line) or an agent not here.
pub fn resume_line(tool: Tool, id: &str) -> Option<String> {
    let row = EXTRA.iter().find(|row| row.program == tool.program)?;
    if !valid_id(id) {
        return None;
    }
    let words: Vec<String> = row
        .resume
        .iter()
        .map(|word| word.replace("{id}", id))
        .collect();
    Some(format!("{} {}\r", row.program, words.join(" ")))
}

/// The line that continues a session as a copy of it, for the agents that can. Claude
/// forks with --fork-session, Codex with `codex fork`.
pub fn fork_line(tool: Tool, id: &str) -> Option<String> {
    if !valid_id(id) {
        return None;
    }
    match tool.program {
        "claude" => Some(format!("claude --resume {id} --fork-session\r")),
        "codex" => Some(format!("codex fork {id}\r")),
        _ => None,
    }
}

// 34.2 Hook news in Claude's shape

/// The fields every agent's news can carry that the app reads, copied across: the session
/// id (so a restart can continue it) and the prompt (so a workspace can be named from it).
pub fn copy_common(news: &Value, claude: &mut Value) {
    let id = [
        &news["session_id"],
        &news["sessionId"],
        &news["sessionID"],
        &news["conversation_id"],
        &news["thread_id"],
        &news["session"]["id"],
    ]
    .into_iter()
    .find_map(Value::as_str);
    if let Some(id) = id {
        claude["session_id"] = json!(id);
    }
    if let Some(prompt) = news["prompt"].as_str() {
        claude["prompt"] = json!(prompt);
    }
}

/// An extra agent's news in Claude's shape. None for news that changes nothing.
pub fn bridge(agent: &str, event: &str, input: &str) -> Option<Value> {
    let news: Value = serde_json::from_str(input).unwrap_or_default();
    let text = |name: &str| news[name].as_str().map(String::from);

    let claude_event = match (agent, event) {
        // Claude's own format: the event keeps its name.
        ("factory" | "qoder" | "codebuddy" | "kiro", name) => match name {
            "UserPromptSubmit" | "PreToolUse" | "PostToolUse" | "PostToolUseFailure"
            | "Notification" | "PermissionRequest" | "Stop" | "StopFailure" | "SessionStart"
            | "SessionEnd" => name,
            // Kiro's other name for a session's start.
            "agentSpawn" | "AgentSpawn" => "SessionStart",
            _ => return None,
        },
        ("pi" | "omp", "agent_start") => "UserPromptSubmit",
        ("pi" | "omp", "tool") => "PostToolUse",
        ("pi" | "omp", "agent_end") => "Stop",
        ("pi" | "omp", "session_start") => "SessionStart",
        ("pi" | "omp", "session_shutdown") => "SessionEnd",
        ("hermes", "pre_llm_call") => "UserPromptSubmit",
        ("hermes", "pre_tool_call") => "PostToolUse",
        ("hermes", "post_llm_call") => "Stop",
        ("hermes", "on_session_start") => "SessionStart",
        ("hermes", "on_session_end") => "SessionEnd",
        ("rovodev", "on_complete") => "Stop",
        ("rovodev", "on_error") => "StopFailure",
        ("rovodev", "on_tool_permission") => "PermissionRequest",
        _ => return None,
    };

    let mut claude = json!({ "hook_event_name": claude_event, "agent_kind": agent });
    copy_common(&news, &mut claude);

    let kept = [
        "last_assistant_message",
        "message",
        "notification_type",
        "tool_name",
        "error",
        "transcript_path",
    ];
    for name in kept {
        if let Some(value) = text(name) {
            claude[name] = json!(value);
        }
    }
    if claude_event == "StopFailure" && claude.get("error").is_none() {
        claude["error"] = json!(format!("{agent} stopped on an error"));
    }
    // A question for him counts only as a question: the agent's notice is one when it says so.
    if claude_event == "Notification" && claude.get("notification_type").is_none() {
        claude["notification_type"] = json!("other");
    }
    Some(claude)
}

// 34.3 Hook settings

const BEGIN: &str = "# aiconsole begin";
const END: &str = "# aiconsole end";

/// The file an agent's hooks go in, under `home`. None for an agent with no installer here.
pub fn hook_file(slug: &str, home: &Path) -> Option<PathBuf> {
    Some(match extra(slug)?.hooks {
        Hooks::ClaudeJson(folder) => home.join(folder).join("settings.json"),
        Hooks::Kiro => home.join(".kiro").join("hooks").join("aiconsole.json"),
        Hooks::Extension(folder) => home.join(folder).join("aiconsole.ts"),
        Hooks::Yaml(file, _) => home.join(file),
        Hooks::None => return None,
    })
}

/// The events each Claude-format agent is asked for.
fn claude_events(slug: &str) -> &'static [&'static str] {
    match slug {
        "factory" => &[
            "UserPromptSubmit",
            "PostToolUse",
            "Notification",
            "Stop",
            "SessionStart",
            "SessionEnd",
        ],
        _ => &[
            "UserPromptSubmit",
            "PostToolUse",
            "PermissionRequest",
            "Notification",
            "Stop",
            "StopFailure",
            "SessionStart",
            "SessionEnd",
        ],
    }
}

const KIRO_EVENTS: [&str; 6] = [
    "UserPromptSubmit",
    "PostToolUse",
    "PermissionRequest",
    "Stop",
    "SessionStart",
    "SessionEnd",
];

/// The pi/omp extension: it runs inside the agent and passes its events to the app.
fn extension_text(slug: &str, app: &str) -> String {
    let app = serde_json::to_string(app).unwrap_or_default();
    [
        "// AIConsole: passes this agent's news to the AIConsole pane it runs in.".to_string(),
        "import { spawn } from \"node:child_process\";".to_string(),
        format!("const app = {app};"),
        "const send = (event: string, data: object) => {".to_string(),
        "  if (!process.env.AICONSOLE_CHAT) return;".to_string(),
        "  try {".to_string(),
        format!("    const run = spawn(app, [\"agent-hook\", \"{slug}\", event], {{"),
        "      stdio: [\"pipe\", \"ignore\", \"ignore\"], windowsHide: true });".to_string(),
        "    run.on(\"error\", () => {});".to_string(),
        "    run.stdin.end(JSON.stringify(data));".to_string(),
        "  } catch {}".to_string(),
        "};".to_string(),
        "const session = (ctx: any) => {".to_string(),
        "  try { return ctx?.sessionManager?.getSessionId?.() ?? ctx?.sessionManager?.sessionId; }"
            .to_string(),
        "  catch { return undefined; }".to_string(),
        "};".to_string(),
        "export default function (pi: any) {".to_string(),
        "  const on = (name: string, event: string) =>".to_string(),
        "    pi.on(name, async (_e: any, ctx: any) => send(event, { session_id: session(ctx) }));"
            .to_string(),
        "  on(\"session_start\", \"session_start\");".to_string(),
        "  on(\"agent_start\", \"agent_start\");".to_string(),
        "  on(\"tool_call\", \"tool\");".to_string(),
        "  on(\"agent_end\", \"agent_end\");".to_string(),
        "  on(\"session_shutdown\", \"session_shutdown\");".to_string(),
        "}".to_string(),
        String::new(),
    ]
    .join("\n")
}

/// The block added to a YAML config: our hook commands under the agent's key.
fn yaml_block(slug: &str, key: &str, app: &str) -> String {
    let line = |event: &str| format!("\"{app}\" agent-hook {slug} {event}").replace('"', "\\\"");
    let mut out = vec![BEGIN.to_string(), format!("{key}:")];

    if slug == "hermes" {
        for event in [
            "on_session_start",
            "pre_llm_call",
            "pre_tool_call",
            "post_llm_call",
            "on_session_end",
        ] {
            out.push(format!("  {event}:"));
            out.push(format!("    - command: \"{}\"", line(event)));
        }
    } else {
        out.push("  events:".to_string());
        for event in ["on_complete", "on_error", "on_tool_permission"] {
            out.push(format!("    - name: {event}"));
            out.push("      commands:".to_string());
            out.push(format!("        - command: \"{}\"", line(event)));
        }
    }
    out.push(END.to_string());
    out.join("\n") + "\n"
}

/// The text without our block (and the blank line it brought).
fn without_block(text: &str) -> String {
    let mut kept = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        match line.trim() {
            BEGIN => {
                inside = true;
                // The blank line that set the block apart goes with it.
                if kept.last() == Some(&"") {
                    kept.pop();
                }
            }
            END => inside = false,
            _ if !inside => kept.push(line),
            _ => {}
        }
    }
    let mut out = kept.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// Add (or with `add` false, take out) the hooks of an agent that has an installer here.
/// None when the agent is not one of them. Only our own entries change.
pub fn set_hooks(slug: &str, home: &Path, app: &str, add: bool) -> Option<Result<PathBuf, String>> {
    let file = hook_file(slug, home)?;
    let kind = extra(slug)?.hooks;
    Some(write_hooks(kind, slug, &file, app, add).map(|()| file))
}

fn write_hooks(kind: Hooks, slug: &str, file: &Path, app: &str, add: bool) -> Result<(), String> {
    let save = |text: String| {
        std::fs::create_dir_all(file.parent().unwrap_or(Path::new(".")))
            .and_then(|()| std::fs::write(file, text))
            .map_err(|err| err.to_string())
    };
    let line = |event: &str| format!("\"{app}\" agent-hook {slug} {event}");

    match kind {
        Hooks::ClaudeJson(_) => {
            let mut settings = match std::fs::read_to_string(file) {
                Ok(text) if !text.trim().is_empty() => {
                    serde_json::from_str(&text).map_err(|err| {
                        format!("{} is not valid JSON ({err}), left alone", file.display())
                    })?
                }
                _ => json!({}),
            };
            if !settings.is_object() {
                return Err(format!(
                    "{} does not hold an object, left alone",
                    file.display()
                ));
            }
            let ours: Vec<(&str, Value)> = if add {
                claude_events(slug)
                    .iter()
                    .map(|event| {
                        let hook =
                            json!({ "type": "command", "command": line(event), "timeout": 10 });
                        (*event, json!({ "hooks": [hook] }))
                    })
                    .collect()
            } else {
                Vec::new()
            };
            crate::agents::merge_hooks(&mut settings["hooks"], &ours);
            let text = serde_json::to_string_pretty(&settings).map_err(|err| err.to_string())?;
            save(text)
        }
        Hooks::Kiro => {
            if !add {
                let _ = std::fs::remove_file(file);
                return Ok(());
            }
            let hooks: Vec<Value> = KIRO_EVENTS
                .iter()
                .map(|event| {
                    json!({
                        "name": format!("aiconsole-{event}"),
                        "trigger": event,
                        "action": { "type": "command", "command": line(event) },
                        "timeout": 10,
                    })
                })
                .collect();
            let text = json!({ "version": "v1", "hooks": hooks });
            save(serde_json::to_string_pretty(&text).map_err(|err| err.to_string())?)
        }
        Hooks::Extension(_) => {
            if !add {
                let _ = std::fs::remove_file(file);
                return Ok(());
            }
            save(extension_text(slug, app))
        }
        Hooks::Yaml(_, key) => {
            let old = std::fs::read_to_string(file).unwrap_or_default();
            let rest = without_block(&old);

            // A config that already has the key can't be merged by hand safely.
            let has_key = rest
                .lines()
                .any(|line| line.starts_with(&format!("{key}:")));
            if !add {
                return if old == rest { Ok(()) } else { save(rest) };
            }
            if has_key {
                return Err(format!(
                    "{} already has its own {key}: section; add these lines to it yourself:\n{}",
                    file.display(),
                    yaml_block(slug, key, app)
                ));
            }
            let gap = if rest.is_empty() || rest.ends_with("\n\n") {
                ""
            } else {
                "\n"
            };
            save(format!("{rest}{gap}{}", yaml_block(slug, key, app)))
        }
        Hooks::None => Ok(()),
    }
}

// 34.4 Tests

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("aic-agentkit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn every_agent_resumes_by_its_own_words() {
        let line = |slug: &str, id: &str| resume_line(tool_of(slug).unwrap(), id).unwrap();
        assert_eq!(line("gemini", "abc-1"), "gemini --resume abc-1\r");
        assert_eq!(line("grok", "abc-1"), "grok -r abc-1\r");
        assert_eq!(line("opencode", "ses_1"), "opencode --session ses_1\r");
        assert_eq!(line("pi", "p1"), "pi --session p1\r");
        assert_eq!(line("omp", "p1"), "omp --session p1\r");
        assert_eq!(line("campfire", "c1"), "campfire --session c1\r");
        assert_eq!(line("amp", "T-1"), "amp threads continue T-1\r");
        assert_eq!(line("cursor", "u1"), "cursor-agent --resume u1\r");
        assert_eq!(line("antigravity", "a1"), "agy --conversation a1\r");
        assert_eq!(line("rovodev", "r1"), "acli rovodev run --restore r1\r");
        assert_eq!(line("hermes", "h1"), "hermes --resume h1\r");
        assert_eq!(line("copilot", "k1"), "copilot --resume k1\r");
        assert_eq!(line("codebuddy", "b1"), "codebuddy --resume b1\r");
        assert_eq!(line("factory", "f1"), "droid --resume f1\r");
        assert_eq!(line("qoder", "q1"), "qodercli --resume q1\r");
        assert_eq!(line("kiro", "ignored"), "kiro-cli chat --resume\r");
    }

    #[test]
    fn an_id_with_shell_words_is_never_typed() {
        let gemini = tool_of("gemini").unwrap();
        assert_eq!(resume_line(gemini, "x; calc"), None);
        assert_eq!(resume_line(gemini, "-rf"), None);
        assert_eq!(fork_line(tool_of("claude").unwrap(), "a b"), None);
    }

    #[test]
    fn fork_lines_exist_for_claude_and_codex_only() {
        assert_eq!(
            fork_line(CLAUDE, "abc").as_deref(),
            Some("claude --resume abc --fork-session\r")
        );
        assert_eq!(
            fork_line(CODEX, "0199").as_deref(),
            Some("codex fork 0199\r")
        );
        assert_eq!(fork_line(tool_of("pi").unwrap(), "abc"), None);
    }

    #[test]
    fn a_saved_program_finds_its_tool() {
        assert_eq!(tool_named("droid").unwrap().name, "Factory");
        assert_eq!(tool_named("claude"), Some(CLAUDE));
        assert!(tool_named("nothing").is_none());
    }

    #[test]
    fn claude_format_news_keeps_its_event_and_gains_the_agent_name() {
        let stdin =
            r#"{"session_id":"s-1","prompt":"fix the tests","last_assistant_message":"Done it"}"#;
        let news = bridge("factory", "Stop", stdin).unwrap();
        assert_eq!(news["hook_event_name"], "Stop");
        assert_eq!(news["agent_kind"], "factory");
        assert_eq!(news["session_id"], "s-1");
        assert_eq!(news["last_assistant_message"], "Done it");
        assert!(news.get("transcript_path").is_none());
        let with = bridge("qoder", "Stop", r#"{"transcript_path":"C:/t/x.jsonl"}"#).unwrap();
        assert_eq!(with["transcript_path"], "C:/t/x.jsonl");

        let asked = bridge("qoder", "PermissionRequest", r#"{"tool_name":"Bash"}"#).unwrap();
        assert_eq!(asked["hook_event_name"], "PermissionRequest");
        assert_eq!(asked["tool_name"], "Bash");

        let failed = bridge("codebuddy", "StopFailure", "{}").unwrap();
        assert_eq!(failed["error"], "codebuddy stopped on an error");
        assert!(bridge("factory", "SubagentStart", "{}").is_none());
    }

    #[test]
    fn other_agents_events_map_to_claudes() {
        let event = |agent: &str, name: &str| {
            bridge(agent, name, "{}")
                .map(|news| news["hook_event_name"].as_str().unwrap().to_string())
        };
        assert_eq!(
            event("pi", "agent_start").as_deref(),
            Some("UserPromptSubmit")
        );
        assert_eq!(event("omp", "agent_end").as_deref(), Some("Stop"));
        assert_eq!(event("pi", "tool").as_deref(), Some("PostToolUse"));
        assert_eq!(event("hermes", "post_llm_call").as_deref(), Some("Stop"));
        assert_eq!(
            event("hermes", "on_session_end").as_deref(),
            Some("SessionEnd")
        );
        assert_eq!(event("rovodev", "on_complete").as_deref(), Some("Stop"));
        assert_eq!(
            event("rovodev", "on_tool_permission").as_deref(),
            Some("PermissionRequest")
        );
        assert_eq!(event("kiro", "agentSpawn").as_deref(), Some("SessionStart"));
        assert_eq!(event("pi", "nonsense"), None);
    }

    #[test]
    fn hook_session_reads_an_extra_agents_id_not_claudes() {
        let news = bridge("pi", "agent_start", r#"{"session_id":"pi-77"}"#).unwrap();
        let (tool, id) = crate::session::hook_session(&news.to_string()).unwrap();
        assert_eq!((tool.program, id.as_str()), ("pi", "pi-77"));

        // An agent that names no session says nothing to remember.
        let news = bridge("pi", "agent_start", "{}").unwrap();
        assert!(crate::session::hook_session(&news.to_string()).is_none());
    }

    #[test]
    fn claude_format_hooks_are_added_once_and_taken_out_cleanly() {
        let home = scratch("claudejson");
        let file = home.join(".factory").join("settings.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mine = r#"{"model":"x","hooks":{"Stop":[{"hooks":[{"type":"command","command":"mine.cmd"}]}]}}"#;
        std::fs::write(&file, mine).unwrap();

        set_hooks("factory", &home, "C:/app/aiconsole.exe", true)
            .unwrap()
            .unwrap();
        set_hooks("factory", &home, "C:/app/aiconsole.exe", true)
            .unwrap()
            .unwrap();
        let after: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(after["model"], "x");
        let stop = after["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 2, "his hook stays, ours is there once");
        assert!(
            stop[1]
                .to_string()
                .contains("\"C:/app/aiconsole.exe\\\" agent-hook factory Stop")
                || stop[1].to_string().contains("agent-hook factory Stop")
        );
        assert_eq!(after["hooks"]["SessionEnd"].as_array().unwrap().len(), 1);

        set_hooks("factory", &home, "C:/app/aiconsole.exe", false)
            .unwrap()
            .unwrap();
        let after: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(
            after["hooks"],
            serde_json::from_str::<Value>(mine).unwrap()["hooks"]
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_broken_settings_file_is_left_alone() {
        let home = scratch("broken");
        let file = home.join(".qoder").join("settings.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "{ not json").unwrap();
        let result = set_hooks("qoder", &home, "app", true).unwrap();
        assert!(result.unwrap_err().contains("left alone"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{ not json");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn kiro_gets_its_own_hook_file_in_its_schema() {
        let home = scratch("kiro");
        let file = set_hooks("kiro", &home, "C:/a/aiconsole.exe", true)
            .unwrap()
            .unwrap();
        assert!(
            file.ends_with(".kiro/hooks/aiconsole.json")
                || file.ends_with(r".kiro\hooks\aiconsole.json")
        );
        let json: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(json["version"], "v1");
        let stop = json["hooks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["trigger"] == "Stop")
            .unwrap();
        assert_eq!(stop["action"]["type"], "command");
        assert!(
            stop["action"]["command"]
                .as_str()
                .unwrap()
                .ends_with("agent-hook kiro Stop")
        );

        set_hooks("kiro", &home, "x", false).unwrap().unwrap();
        assert!(!file.exists());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn the_pi_extension_names_its_agent_and_the_app() {
        let home = scratch("pi");
        let file = set_hooks("omp", &home, "C:/a/aiconsole.exe", true)
            .unwrap()
            .unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("const app = \"C:/a/aiconsole.exe\";"));
        assert!(text.contains("\"agent-hook\", \"omp\", event"));
        assert!(text.contains("process.env.AICONSOLE_CHAT"));
        assert!(file.to_string_lossy().contains(".omp"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_yaml_config_gets_one_marked_block_and_loses_only_that() {
        let home = scratch("yaml");
        let file = home.join(".rovodev").join("config.yml");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "version: 1\nagent:\n  model: x\n").unwrap();

        set_hooks("rovodev", &home, "C:/a/aiconsole.exe", true)
            .unwrap()
            .unwrap();
        set_hooks("rovodev", &home, "C:/a/aiconsole.exe", true)
            .unwrap()
            .unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(text.matches(BEGIN).count(), 1);
        assert!(text.starts_with("version: 1\nagent:\n  model: x\n"));
        assert!(text.contains("eventHooks:\n  events:\n    - name: on_complete"));
        assert!(text.contains("agent-hook rovodev on_error"));

        set_hooks("rovodev", &home, "x", false).unwrap().unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "version: 1\nagent:\n  model: x\n"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_yaml_config_with_its_own_section_is_not_merged_by_hand() {
        let home = scratch("yamlown");
        let file = home.join(".hermes").join("config.yaml");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let own = "hooks:\n  pre_tool_call:\n    - command: mine\n";
        std::fs::write(&file, own).unwrap();
        let err = set_hooks("hermes", &home, "app", true)
            .unwrap()
            .unwrap_err();
        assert!(err.contains("add these lines"));
        assert!(err.contains("agent-hook hermes pre_llm_call"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), own);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn agents_without_hooks_have_no_installer() {
        for slug in ["amp", "grok", "antigravity", "campfire"] {
            assert!(hook_file(slug, Path::new("h")).is_none(), "{slug}");
            assert!(tool_of(slug).is_some());
        }
        assert!(installable().all(|(slug, _)| hook_file(slug, Path::new("h")).is_some()));
    }
}
