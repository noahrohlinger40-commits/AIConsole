// 43. tmux and zellij
//
// `aiconsole mux open` shows the sessions of a terminal multiplexer as workspaces, the way
// cmux mirrors tmux: one workspace per session, one tab per window. It works for tmux or
// zellij on this PC (Windows has neither of its own, so use the name of a program that runs
// it, like "wsl tmux") and for a host reached over ssh. The listing of a host is asked of
// `aiconsole relay` on that host (see 42), so it needs only that one program there.
//
// Each tab runs the multiplexer's own client:
//   tmux:   new-session -t SESSION -s aic-SESSION-N  (a grouped session, so each tab has its
//           own current window), set destroy-unattached on, select-window N
//   zellij: attach SESSION
// The mirror lets tmux draw its splits itself inside the tab. cmux's mirror reads tmux's
// control mode and turns each tmux pane into a native split; that is not done here.
//
// 43.1 Listing, 43.2 Starting a tab, 43.3 The command, 43.4 In the app, 43.5 Tests.

use std::process::Command;

use gpui::Context;
use serde_json::{Value, json};

use crate::relay::split_words;
use crate::{AiConsole, home_folder, settings_folder};

/// One window of a session: tmux's window, or zellij's whole session.
#[derive(Clone, Debug, PartialEq)]
pub struct Win {
    pub index: u32,
    pub name: String,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MuxSession {
    pub tool: String,
    pub name: String,
    pub windows: Vec<Win>,
}

// 43.1 Listing

/// The format asked of `tmux list-windows -a`: session, window number, window name, active.
const TMUX_FORMAT: &str = "#{session_name}\t#{window_index}\t#{window_name}\t#{window_active}";

/// tmux's lines (see TMUX_FORMAT) as sessions, in the order tmux listed them.
pub fn parse_tmux(text: &str) -> Vec<MuxSession> {
    let mut all: Vec<MuxSession> = Vec::new();
    for line in text.lines() {
        let mut part = line.trim_end_matches('\r').split('\t');
        let (Some(session), Some(index), Some(name)) = (part.next(), part.next(), part.next())
        else {
            continue;
        };
        let Ok(index) = index.parse() else {
            continue;
        };
        let active = part.next() == Some("1");
        let win = Win {
            index,
            name: name.to_string(),
            active,
        };

        match all.iter_mut().find(|s| s.name == session) {
            Some(found) => found.windows.push(win),
            None => all.push(MuxSession {
                tool: "tmux".into(),
                name: session.into(),
                windows: vec![win],
            }),
        }
    }
    all
}

/// `zellij list-sessions --short --no-formatting`: one name a line; each is one tab.
pub fn parse_zellij(text: &str) -> Vec<MuxSession> {
    text.lines()
        .map(|line| line.trim_end_matches('\r').trim())
        .filter(|name| !name.is_empty() && !name.contains("No active"))
        .map(|name| MuxSession {
            tool: "zellij".into(),
            name: name.into(),
            windows: vec![Win {
                index: 0,
                name: name.into(),
                active: true,
            }],
        })
        .collect()
}

/// A tool's program as words: "tmux", or "wsl tmux" for one that runs inside WSL.
fn program_words(tool: &str, program: Option<&str>) -> Result<Vec<String>, String> {
    if !matches!(tool, "tmux" | "zellij") {
        return Err(format!("unknown tool: {tool} (tmux or zellij)"));
    }
    let words = program.map(split_words).filter(|words| !words.is_empty());
    Ok(words.unwrap_or_else(|| vec![tool.to_string()]))
}

/// The sessions of `tool` on this machine. A multiplexer with nothing running is an empty
/// list, not an error.
pub fn list(tool: &str, program: Option<&str>) -> Result<Vec<MuxSession>, String> {
    let words = program_words(tool, program)?;
    let (name, front) = words.split_first().ok_or("no program")?;
    let args: Vec<&str> = if tool == "tmux" {
        vec!["list-windows", "-a", "-F", TMUX_FORMAT]
    } else {
        vec!["list-sessions", "--short", "--no-formatting"]
    };

    let ran = Command::new(name)
        .args(front)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|err| format!("could not run {name}: {err}"))?;
    let out = String::from_utf8_lossy(&ran.stdout);
    let err = String::from_utf8_lossy(&ran.stderr);

    if !ran.status.success() {
        // "no server running" and "No active zellij sessions" are how they say nothing is open.
        let said = format!("{out}{err}").to_lowercase();
        if said.contains("no server running")
            || said.contains("no active")
            || said.contains("no sessions")
        {
            return Ok(Vec::new());
        }
        return Err(format!("{name} said: {}", err.trim()));
    }
    Ok(if tool == "tmux" {
        parse_tmux(&out)
    } else {
        parse_zellij(&out)
    })
}

pub fn to_json(all: &[MuxSession]) -> Value {
    all.iter()
        .map(|s| {
            let windows: Vec<Value> = s
                .windows
                .iter()
                .map(|w| json!({ "index": w.index, "name": w.name, "active": w.active }))
                .collect();
            json!({ "tool": s.tool, "name": s.name, "windows": windows })
        })
        .collect()
}

pub fn from_json(list: &Value) -> Vec<MuxSession> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    list.as_array()
        .into_iter()
        .flatten()
        .map(|s| MuxSession {
            tool: text(&s["tool"]),
            name: text(&s["name"]),
            windows: s["windows"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|w| Win {
                    index: w["index"].as_u64().unwrap_or(0) as u32,
                    name: text(&w["name"]),
                    active: w["active"] == true,
                })
                .collect(),
        })
        .collect()
}

// 43.2 Starting a tab

/// The program that starts a tab on a host: ssh with a terminal, or nothing for this PC. The
/// host must be one `aiconsole ssh` accepts: a word like `-oProxyCommand=calc` would be an
/// ssh option, not a host.
pub fn ssh_prefix(host: &str) -> Result<Vec<String>, String> {
    let remote = crate::ssh::Remote::parse(&[host.to_string()])?;
    Ok(vec!["ssh".into(), "-t".into(), remote.target])
}

/// The words that start the client for one window. `front` is the ssh prefix (empty for this
/// PC), `program` the multiplexer's program words.
pub fn attach_words(
    tool: &str,
    session: &str,
    window: &Win,
    program: &[String],
    front: &[String],
) -> Vec<String> {
    let mut words: Vec<String> = program.to_vec();
    if tool == "tmux" {
        let mirror = format!("aic-{session}-{}", window.index);
        words.extend(
            [
                "new-session",
                "-t",
                session,
                "-s",
                &mirror,
                ";",
                "set-option",
                "destroy-unattached",
                "on",
                ";",
                "select-window",
                "-t",
            ]
            .map(String::from),
        );
        words.push(format!("{mirror}:{}", window.index));
    } else {
        words.extend(["attach".to_string(), session.to_string()]);
    }

    if front.is_empty() {
        return words;
    }
    // ssh gives the remote shell one line, so each word is quoted for it, and tmux's `;`
    // is escaped so the shell does not take it for its own.
    let mut all = front.to_vec();
    all.push(
        words
            .iter()
            .map(|word| shell_quote(word))
            .collect::<Vec<_>>()
            .join(" "),
    );
    all
}

/// A word for a POSIX shell: as it is when plain, else in single quotes. `;` is escaped.
pub fn shell_quote(word: &str) -> String {
    if word == ";" {
        return r"\;".into();
    }
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./:=@%+,".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        return word.into();
    }
    format!("'{}'", word.replace('\'', r"'\''"))
}

// 43.3 The command

/// `aiconsole mux list|open [--tool T] [--host H] [--via CMD] [--program P] [--session S]`
pub fn command(args: &[String]) -> i32 {
    match run(args) {
        Ok(text) => {
            println!("{text}");
            0
        }
        Err(error) => {
            eprintln!("aiconsole: {error}");
            1
        }
    }
}

fn run(args: &[String]) -> Result<String, String> {
    let what = args.get(1).map(String::as_str).unwrap_or_default();
    if !matches!(what, "list" | "open") {
        return Err(
            "usage: aiconsole mux list|open [--tool tmux|zellij] [--host H] [--via CMD] \
                    [--program P] [--session S]"
                .into(),
        );
    }
    let (mut tool, mut host, mut via, mut program, mut only) =
        ("tmux".to_string(), None, None, None, None);
    let mut json = false;
    let mut words = args.iter().skip(2);
    while let Some(word) = words.next() {
        let mut value = || words.next().cloned().ok_or(format!("{word} needs a value"));
        match word.as_str() {
            "--tool" => tool = value()?,
            "--host" => host = Some(value()?),
            "--via" => via = Some(value()?),
            "--program" => program = Some(value()?),
            "--session" => only = Some(value()?),
            "--json" => json = true,
            other => return Err(format!("unknown option: {other}")),
        }
    }

    // The listing: through a relay when there is one, else straight on this PC.
    if let Some(host) = &host {
        ssh_prefix(host)?;
    }
    let relay = match (&host, &via) {
        (_, Some(via)) => Some(split_words(via)),
        (Some(host), None) => Some(
            ["ssh", host, "aiconsole", "relay"]
                .map(String::from)
                .to_vec(),
        ),
        _ => None,
    };
    let sessions = match relay {
        Some(words) => {
            let mut link = crate::host::Link::command(&words)?;
            let answer =
                link.request(json!({ "op": "mux.list", "tool": tool, "program": program }))?;
            from_json(&answer["sessions"])
        }
        None => list(&tool, program.as_deref())?,
    };
    let sessions: Vec<MuxSession> = sessions
        .into_iter()
        .filter(|s| only.as_ref().is_none_or(|name| *name == s.name))
        .collect();

    if what == "list" {
        return Ok(listed(&sessions, json));
    }
    if sessions.is_empty() {
        return Err("no sessions to open".into());
    }

    // Open: the running app makes the workspaces.
    let window = crate::cli::live_windows(&settings_folder())
        .into_iter()
        .next()
        .ok_or("AIConsole is not running")?;
    let params = json!({
        "sessions": to_json(&sessions),
        "program": program_words(&tool, program.as_deref())?,
        "host": host,
    });
    let answer = crate::cli::ask(window.port, &window.token, "mux.open", &params)?;
    Ok(format!("opened {} workspace(s)", answer["workspaces"]))
}

/// The sessions as lines, or with --json as the list itself.
fn listed(all: &[MuxSession], json: bool) -> String {
    match json {
        true => to_json(all).to_string(),
        false => describe(all),
    }
}

fn describe(all: &[MuxSession]) -> String {
    if all.is_empty() {
        return "no sessions".into();
    }
    let lines: Vec<String> = all
        .iter()
        .map(|s| {
            let names: Vec<String> = s
                .windows
                .iter()
                .map(|w| format!("{}:{}", w.index, w.name))
                .collect();
            format!("{} {}  [{}]", s.tool, s.name, names.join(" "))
        })
        .collect();
    lines.join("\n")
}

// 43.4 In the app

impl AiConsole {
    /// `mux.open`: a workspace for each session, a tab for each of its windows.
    pub fn mux_method(
        &mut self,
        method: &str,
        params: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        if method != "mux.open" {
            return Err(format!("unknown method: {method}"));
        }
        let sessions = from_json(&params["sessions"]);
        let program: Vec<String> = params["program"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|w| w.as_str().map(String::from))
            .collect();
        let host = params["host"].as_str().map(String::from);
        let front = host
            .as_deref()
            .map(ssh_prefix)
            .transpose()?
            .unwrap_or_default();

        let mut made = 0;
        for session in &sessions {
            let title = match &host {
                Some(host) => format!("{host}: {}", session.name),
                None => format!("{}: {}", session.tool, session.name),
            };
            let id = self.next_id;
            self.next_id += 1;
            let mut workspace = crate::Workspace::new(id, home_folder());
            workspace.name = Some(title.into());
            let at = self.add_workspace(workspace);
            self.switch_to(at);

            // The first tab tiles; the others join it as tabs.
            let mut first = None;
            for window in &session.windows {
                let words = attach_words(&session.tool, &session.name, window, &program, &front);
                self.opening_tab = first;
                let started = self
                    .open_box(
                        &words,
                        &home_folder(),
                        window.name.clone().into(),
                        "tmux",
                        None,
                        cx,
                    )
                    .map(|chat| {
                        chat.shown = true;
                        chat.id
                    });
                self.opening_tab = None;
                first = first.or(started);
            }
            made += 1;
        }
        Ok(json!({ "workspaces": made }))
    }
}

// 43.5 Tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_listing_is_json_when_asked() {
        let all = parse_tmux("work\t0\teditor\t1\n");
        assert_eq!(listed(&all, false), "tmux work  [0:editor]");

        let said: Value = serde_json::from_str(&listed(&all, true)).unwrap();
        assert_eq!(said, to_json(&all));
        assert_eq!(said[0]["name"], "work");
    }

    #[test]
    fn tmux_lines_become_sessions_with_their_windows() {
        let text = "work\t0\teditor\t1\r\nwork\t1\tbuild\t0\r\nnotes\t0\tzsh\t1\r\nbroken line\n";
        let all = parse_tmux(text);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].name, "work");
        assert_eq!(all[0].windows.len(), 2);
        assert_eq!(
            all[0].windows[1],
            Win {
                index: 1,
                name: "build".into(),
                active: false
            }
        );
        assert!(all[1].windows[0].active);
    }

    #[test]
    fn zellij_names_become_one_tab_each() {
        let all = parse_zellij("dev\nops\n\nNo active zellij sessions found.\n");
        assert_eq!(
            all.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["dev", "ops"]
        );
        assert_eq!(all[0].windows.len(), 1);
    }

    #[test]
    fn a_tmux_tab_is_a_grouped_session_on_its_own_window() {
        let win = Win {
            index: 2,
            name: "logs".into(),
            active: false,
        };
        let words = attach_words("tmux", "work", &win, &["tmux".into()], &[]);
        let line = words.join(" ");
        assert!(line.starts_with("tmux new-session -t work -s aic-work-2 ;"));
        assert!(line.contains("set-option destroy-unattached on"));
        assert!(line.ends_with("select-window -t aic-work-2:2"));
    }

    #[test]
    fn a_zellij_tab_attaches_and_wsl_comes_first() {
        let win = Win {
            index: 0,
            name: "dev".into(),
            active: true,
        };
        let words = attach_words("zellij", "dev", &win, &["wsl".into(), "zellij".into()], &[]);
        assert_eq!(words, ["wsl", "zellij", "attach", "dev"]);
    }

    #[test]
    fn a_host_tab_is_one_quoted_line_for_the_far_shell() {
        let win = Win {
            index: 1,
            name: "x".into(),
            active: false,
        };
        let words = attach_words(
            "tmux",
            "my work",
            &win,
            &["tmux".into()],
            &ssh_prefix("dev@box").unwrap(),
        );
        assert_eq!(&words[..3], ["ssh", "-t", "dev@box"]);
        assert_eq!(words.len(), 4);
        // The space is quoted and each `;` is escaped, so the far shell sees tmux's own.
        assert!(words[3].contains("'my work'"));
        assert!(words[3].contains(r" \; set-option"));
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
        assert_eq!(shell_quote("plain-1.2"), "plain-1.2");
    }

    #[test]
    fn a_host_that_is_an_ssh_option_is_refused() {
        assert_eq!(ssh_prefix("dev@box").unwrap(), ["ssh", "-t", "dev@box"]);
        for bad in ["-oProxyCommand=calc", "-p", "a b", "box;calc", ""] {
            assert!(ssh_prefix(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_unknown_tool_is_refused() {
        assert!(list("screen", None).is_err());
    }

    #[test]
    fn json_round_trips_the_sessions() {
        let all = parse_tmux("a\t0\tone\t1\na\t1\ttwo\t0\n");
        assert_eq!(from_json(&to_json(&all)), all);
    }

    /// A stand-in for tmux: a script that logs what it was asked and prints two windows.
    fn fake_tmux(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let folder = std::env::temp_dir().join(format!("aic-mux-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let log = folder.join("asked.txt");
        let script = format!(
            "@echo off\r\necho %* >> \"{}\"\r\necho work\t0\teditor\t1\r\necho work\t1\tbuild\t0\r\n",
            log.display()
        );
        let program = folder.join("faketmux.cmd");
        std::fs::write(&program, script).unwrap();
        (program, log)
    }

    #[test]
    fn a_fake_tmux_is_asked_for_every_window_and_its_answer_is_read() {
        let (program, log) = fake_tmux("list");
        let all = list("tmux", Some(&format!("\"{}\"", program.display()))).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].windows.len(), 2);

        let asked = std::fs::read_to_string(&log).unwrap();
        assert!(asked.contains("list-windows -a -F"), "{asked}");
        assert!(asked.contains("#{session_name}"), "{asked}");
        let _ = std::fs::remove_dir_all(program.parent().unwrap());
    }

    #[test]
    fn nothing_running_is_an_empty_list_not_an_error() {
        let folder = std::env::temp_dir().join(format!("aic-mux-none-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let program = folder.join("quiet.cmd");
        std::fs::write(
            &program,
            "@echo off\r\necho no server running on x 1>&2\r\nexit /b 1\r\n",
        )
        .unwrap();

        let all = list("tmux", Some(&format!("\"{}\"", program.display()))).unwrap();
        assert!(all.is_empty());
        let _ = std::fs::remove_dir_all(&folder);
    }
}
