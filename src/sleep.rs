// 24. Agent sleep
//
// An agent that has sat idle for a while still holds its memory (Claude Code is a node
// process of a few hundred megabytes). A pane whose agent has been quiet for the time in
// aiconsole.json ("terminal": {"agentSleepMinutes": 30}; off when unset or 0) has its program
// stopped. The pane keeps its last screen, marked "Asleep", and its sidebar row says so.
// A key, or the pane getting the keys, starts the agent again with `claude --resume <id>`
// (`codex resume <id>`), the id its hooks reported, as session restore does.
//
// Only a pane whose hooks reported a session can sleep, because only then is there something
// to resume. A plain shell with an agent typed into it sleeps only while that agent's last
// news was a finished turn (Done or Idle), since stopping the shell stops everything in it.
// A pane on an SSH host never sleeps. A pane with the keys never sleeps.
//
// One background task looks at the panes every half second (wake) and every ten seconds
// (sleep); each look is a loop over a few panes and reads the settings file once.

use std::time::{Duration, Instant};

use gpui::{Context, Div, ParentElement, Styled, div, px, rgb};

use crate::session::{resume_line, resume_words};
use crate::{AiConsole, LiveChat, Status, Tool, chat_command, home_folder, settings_file};

/// Off unless the settings ask for it: a Claude that reads Done can still be running
/// background shells and agents, and stopping it would end their work.
const DEFAULT_MINUTES: f64 = 0.;

/// How often the panes are looked at to wake the one that has the keys, and how many of
/// those looks make one look for panes to put to sleep.
const LOOK: Duration = Duration::from_millis(500);
const LOOKS_PER_SLEEP_CHECK: u32 = 20;

/// The idle time after which an agent sleeps, from the settings file's text. None means
/// never (a setting of 0 or less). Minutes may be fractions, so a test can use 0.1.
pub fn sleep_limit(config: &str) -> Option<Duration> {
    let all = crate::config::read_json(config).unwrap_or_default();
    let minutes = all["terminal"]["agentSleepMinutes"]
        .as_f64()
        .unwrap_or(DEFAULT_MINUTES);
    (minutes > 0. && minutes.is_finite()).then(|| Duration::from_secs_f64(minutes * 60.))
}

/// What the check needs to know about a pane.
pub struct Looked {
    pub idle: Duration,
    pub status: Status,
    /// An agent's session id is known.
    pub has_session: bool,
    /// The pane is a plain shell with an agent typed into it.
    pub in_shell: bool,
    pub has_keys: bool,
    pub on_host: bool,
    pub asleep: bool,
}

/// Whether a pane's agent should sleep now.
pub fn ready_to_sleep(pane: &Looked, limit: Duration) -> bool {
    if pane.asleep || pane.has_keys || pane.on_host || !pane.has_session || pane.idle < limit {
        return false;
    }
    match pane.status {
        Status::Done | Status::Idle => true,
        // A chat pane that waits for its first message, or was stopped, can sleep too; a
        // shell cannot, since it may be running something else now.
        Status::Ready | Status::Error => !pane.in_shell,
        _ => false,
    }
}

/// The words that start a sleeping chat pane's agent again.
pub fn wake_words(tool: Tool, model: &str, session: &str) -> Vec<String> {
    let test_program = std::env::var("AICONSOLE_CMD").ok();
    let words = chat_command(test_program, tool, model, &crate::app_path());
    resume_words(tool, words, session)
}

impl AiConsole {
    /// One background task: wake the pane that has the keys, and put idle agents to sleep.
    pub fn watch_sleep(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut looks = 0u32;
            loop {
                cx.background_executor().timer(LOOK).await;
                looks = looks.wrapping_add(1);

                let alive = this.update(cx, |console, cx| {
                    let mut changed = console.wake_focused(cx);
                    if looks.is_multiple_of(LOOKS_PER_SLEEP_CHECK) {
                        changed |= console.sleep_idle();
                    }
                    if changed {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// Put every pane that has been idle long enough to sleep. True when one did.
    fn sleep_idle(&mut self) -> bool {
        let text = std::fs::read_to_string(settings_file()).unwrap_or_default();
        let Some(limit) = sleep_limit(&text) else {
            return false;
        };

        let tired: Vec<u64> = self
            .chats
            .iter()
            .filter(|chat| ready_to_sleep(&self.looked_at(chat), limit))
            .map(|chat| chat.id)
            .collect();
        for &id in &tired {
            self.sleep_chat(id);
        }
        !tired.is_empty()
    }

    fn looked_at(&self, chat: &LiveChat) -> Looked {
        Looked {
            idle: chat.touched.elapsed(),
            status: chat.status,
            has_session: chat.agent.is_some(),
            in_shell: chat.tool.is_none(),
            has_keys: self.focused == Some(chat.id),
            on_host: self.remote_of(chat.id).is_some(),
            asleep: chat.asleep,
        }
    }

    /// Stop a pane's program and mark the pane asleep. Its screen stays as it was.
    pub fn sleep_chat(&mut self, id: u64) {
        let Some(chat) = self.chats.iter_mut().find(|chat| chat.id == id) else {
            return;
        };
        chat.asleep = true;
        chat.status = Status::Asleep;
        let _ = chat.hidden.killer.kill();
    }

    /// The pane that has the keys wakes if it sleeps. True when it did.
    fn wake_focused(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.focused else {
            return false;
        };
        self.wake_chat(id, cx)
    }

    /// Start a sleeping pane's agent again from its session. True when it started.
    pub fn wake_chat(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        let Some(chat) = self.chats.iter().find(|chat| chat.id == id && chat.asleep) else {
            return false;
        };
        let Some((tool, session)) = chat.agent.clone() else {
            return false;
        };

        // A chat pane starts the agent with its resume words. A shell starts, and the line
        // that resumes the agent is typed into it, as session restore does.
        let (words, typed) = match chat.tool {
            Some(tool) => (wake_words(tool, chat.model, &session), None),
            None => (crate::shell_command().0, resume_line(tool, &session)),
        };
        let folder = Some(chat.info.folder.clone()).filter(|folder| folder.is_dir());
        let folder = folder.unwrap_or_else(home_folder);
        let workspace = self.workspaces.iter().find(|w| w.chats().contains(&id));
        let env = self.pane_env(id, workspace.map_or(0, |w| w.id));

        let started = crate::start_hidden_terminal(&words, &folder, &env);
        let Some(chat) = self.chats.iter_mut().find(|chat| chat.id == id) else {
            return false;
        };

        match started {
            Ok((mut hidden, output)) => {
                crate::ssh::resize_like(&hidden, chat);
                if let Some(line) = typed {
                    let _ = std::io::Write::write_all(&mut hidden.writer, line.as_bytes());
                }
                chat.hidden = hidden;
                chat.asleep = false;
                // The old program's task ends on the next news it sees, and this one is new.
                chat.generation += 1;
                chat.status = Status::Ready;
                chat.touched = Instant::now();
                self.watch_chat(id, output, cx);
                true
            }
            Err(problem) => {
                self.problem = Some(problem.into());
                false
            }
        }
    }

    /// A key for a sleeping pane wakes it, and goes no further: the agent is only starting.
    /// True when the key was used.
    pub fn wake_on_key(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.focused else {
            return false;
        };
        let asleep = self.chats.iter().any(|chat| chat.id == id && chat.asleep);
        if asleep {
            self.wake_chat(id, cx);
        }
        asleep
    }
}

/// The mark on a sleeping pane: what happened and how to undo it.
pub fn badge(chat: &LiveChat) -> Option<Div> {
    chat.asleep.then(|| {
        let mark = div()
            .px_3()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(rgb(0x6e7681))
            .bg(rgb(0x161b22))
            .text_color(rgb(0xe6edf3))
            .child("Asleep to save memory. Press a key to wake it.");

        div()
            .absolute()
            .bottom(px(14.))
            .left(px(14.))
            .right(px(14.))
            .flex()
            .justify_center()
            .child(mark)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane() -> Looked {
        Looked {
            idle: Duration::from_secs(3600),
            status: Status::Idle,
            has_session: true,
            in_shell: false,
            has_keys: false,
            on_host: false,
            asleep: false,
        }
    }

    #[test]
    fn the_limit_comes_from_the_settings() {
        assert_eq!(sleep_limit(""), None);
        assert_eq!(sleep_limit("{}"), None);
        let set = |minutes: &str| {
            sleep_limit(&format!(
                r#"{{ "terminal": {{ "agentSleepMinutes": {minutes} }} }}"#
            ))
        };
        assert_eq!(set("5"), Some(Duration::from_secs(300)));
        assert_eq!(set("0.1"), Some(Duration::from_secs(6)));
        // Zero and below mean never, and nonsense means the default, which is off.
        assert_eq!(set("0"), None);
        assert_eq!(set("-3"), None);
        assert_eq!(set("\"soon\""), None);
        // The file may carry comments and trailing commas, like the rest of aiconsole.json.
        let loose = "{ // sleep\n \"terminal\": { \"agentSleepMinutes\": 2, }, }";
        assert_eq!(sleep_limit(loose), Some(Duration::from_secs(120)));
    }

    #[test]
    fn only_an_idle_resumable_pane_without_the_keys_sleeps() {
        let limit = Duration::from_secs(1800);
        assert!(ready_to_sleep(&pane(), limit));

        let wrong = |change: fn(&mut Looked)| {
            let mut one = pane();
            change(&mut one);
            ready_to_sleep(&one, limit)
        };
        assert!(
            !wrong(|p| p.idle = Duration::from_secs(60)),
            "not idle long enough"
        );
        assert!(!wrong(|p| p.has_session = false), "nothing to resume");
        assert!(!wrong(|p| p.has_keys = true), "he is in it");
        assert!(!wrong(|p| p.on_host = true), "a host connection");
        assert!(!wrong(|p| p.asleep = true), "already asleep");
        assert!(!wrong(|p| p.status = Status::Working));
        assert!(!wrong(|p| p.status = Status::NeedsYou));
        assert!(!wrong(|p| p.status = Status::Ended));

        // A chat pane that waits for a first message can sleep; a shell that does cannot.
        assert!(wrong(|p| p.status = Status::Ready));
        assert!(!wrong(|p| (p.status, p.in_shell) = (Status::Ready, true)));
        assert!(wrong(|p| (p.status, p.in_shell) = (Status::Done, true)));
    }

    #[test]
    fn a_woken_chat_resumes_its_session() {
        let words = wake_words(crate::CLAUDE, "haiku", "abc-123");
        // Without a test program in AICONSOLE_CMD, claude gets --resume after its name.
        if std::env::var_os("AICONSOLE_CMD").is_none() {
            assert_eq!(words[..3], ["claude", "--resume", "abc-123"]);
            assert!(words.contains(&"--settings".to_string()));
        }
        let codex = wake_words(crate::CODEX, "gpt-6-sol", "0199-aa");
        if std::env::var_os("AICONSOLE_CMD").is_none() {
            assert_eq!(codex[codex.len() - 2..], ["resume", "0199-aa"]);
        }
    }

    /// A fake claude, a script that prints what it was started with, started the way a wake
    /// starts the agent. It must print the --resume and the session id.
    #[test]
    fn a_fake_claude_is_started_with_the_session_id() {
        let root = std::env::temp_dir().join(format!("aic-fake-claude-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("claude.cmd"),
            "@echo off\r\necho FAKE-CLAUDE %*\r\n",
        )
        .unwrap();

        let fake = root.join("claude.cmd").display().to_string();
        let mut words = vec![fake.clone(), "--model".into(), "haiku".into()];
        words = resume_words_for_fake(words, &fake, "abc-123");

        let (mut hidden, output) = crate::start_hidden_terminal(&words, &root, &[]).unwrap();
        let text = read_until(&mut hidden, &output, "abc-123");
        assert!(
            text.contains("FAKE-CLAUDE --resume abc-123 --model haiku"),
            "{text:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// resume_words only touches words that start with the tool's own name, so the fake
    /// takes the place of that name.
    fn resume_words_for_fake(mut words: Vec<String>, fake: &str, id: &str) -> Vec<String> {
        words[0] = "claude".into();
        let mut resumed = resume_words(crate::CLAUDE, words, id);
        resumed[0] = fake.to_string();
        resumed
    }

    /// What the program prints, until `wanted` shows or ten seconds pass.
    fn read_until(
        hidden: &mut crate::Hidden,
        output: &async_channel::Receiver<crate::Ring>,
        wanted: &str,
    ) -> String {
        let end = Instant::now() + Duration::from_secs(10);
        let mut text = Vec::new();
        while Instant::now() < end && !String::from_utf8_lossy(&text).contains(wanted) {
            match output.try_recv() {
                Ok(crate::Ring::Output(bytes)) => {
                    // ConPTY asks where the cursor is and waits for the answer.
                    if bytes.windows(4).any(|part| part == b"\x1b[6n") {
                        let _ = std::io::Write::write_all(&mut hidden.writer, b"\x1b[1;1R");
                    }
                    text.extend(bytes);
                }
                Ok(crate::Ring::Ended(_)) => {}
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        String::from_utf8_lossy(&text).into_owned()
    }
}
