// `aiconsole relay` speaks the session host's protocol over its standard input and output
// (see 42). This starts the real program twice, the way two ssh logins would: the first
// makes a session and attaches, the second finds the same running program with its output
// kept. Everything is in a scratch APPDATA, and the host it starts is told to stop at the end.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

struct Relay {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Relay {
    fn start(appdata: &std::path::Path) -> Relay {
        let mut child = Command::new(env!("CARGO_BIN_EXE_aiconsole"))
            .arg("relay")
            .env("APPDATA", appdata)
            .env("LOCALAPPDATA", appdata.join("local"))
            .env_remove("AICONSOLE_PORT")
            .env_remove("AICONSOLE_TOKEN")
            .env_remove("AICONSOLE_CHAT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        Relay {
            child,
            input,
            output,
        }
    }

    fn ask(&mut self, request: Value) -> Value {
        writeln!(self.input, "{request}").unwrap();
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|_| panic!("not json: {line:?}"))
    }

    /// Frames until `word` shows in the output. The terminal host asks where the cursor is
    /// and waits, so the answer is typed, as the app's engine would.
    fn read_until(&mut self, word: &str) -> String {
        let mut seen = String::new();
        let until = Instant::now() + Duration::from_secs(25);
        while !seen.contains(word) && Instant::now() < until {
            let mut head = [0u8; 5];
            if self.output.read_exact(&mut head).is_err() {
                break;
            }
            let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
            let mut payload = vec![0u8; len];
            self.output.read_exact(&mut payload).unwrap();
            if head[0] != b'O' {
                continue;
            }
            let text = String::from_utf8_lossy(&payload).into_owned();
            if text.contains("\x1b[6n") {
                self.input.write_all(&frame(b'D', b"\x1b[1;1R")).unwrap();
            }
            seen.push_str(&text);
        }
        seen
    }
}

fn frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![kind];
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

#[test]
fn two_relays_reach_the_same_running_session() {
    let appdata = std::env::temp_dir().join(format!("aic-relay-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&appdata);
    std::fs::create_dir_all(appdata.join("AIConsole")).unwrap();
    let folder = std::env::temp_dir();

    // First login: hello, a session, its output.
    let mut first = Relay::start(&appdata);
    let hello = first.ask(json!({ "op": "hello" }));
    assert_eq!(hello["ok"], true);
    assert!(hello["os"].is_string());

    let made = first.ask(json!({
        "op": "spawn", "key": "relay-test", "folder": folder.display().to_string(),
        "words": ["cmd", "/d", "/q", "/k", "echo seen-by-first"], "env": [],
    }));
    assert_eq!(made["ok"], true, "{made}");
    let (id, pid) = (made["id"].as_u64().unwrap(), made["pid"].as_u64().unwrap());

    let attached = first.ask(json!({ "op": "attach", "id": id, "rows": 30, "cols": 100 }));
    assert_eq!(attached["pid"].as_u64(), Some(pid));
    assert!(first.read_until("seen-by-first").contains("seen-by-first"));

    // The link drops: the relay goes, the program must not.
    let _ = first.child.kill();
    let _ = first.child.wait();

    // Second login: the same process id, the output replayed.
    let mut second = Relay::start(&appdata);
    let list = second.ask(json!({ "op": "list" }));
    assert_eq!(list["sessions"][0]["pid"].as_u64(), Some(pid), "{list}");
    assert_eq!(list["sessions"][0]["key"], "relay-test");
    assert_eq!(list["sessions"][0]["alive"], true);

    // A fake tmux answers the relay's own mux.list.
    let fake = appdata.join("faketmux.cmd");
    std::fs::write(&fake, "@echo off\r\necho work\t0\teditor\t1\r\n").unwrap();
    let muxed = second
        .ask(json!({ "op": "mux.list", "tool": "tmux", "program": fake.display().to_string() }));
    assert_eq!(muxed["sessions"][0]["name"], "work", "{muxed}");

    let again = second.ask(json!({ "op": "attach", "id": id, "rows": 30, "cols": 100 }));
    assert_eq!(again["pid"].as_u64(), Some(pid));
    assert!(second.read_until("seen-by-first").contains("seen-by-first"));

    // Leave nothing behind: kill the session, stop the host through a third connection.
    let _ = second.child.kill();
    let _ = second.child.wait();
    let mut last = Relay::start(&appdata);
    last.ask(json!({ "op": "shutdown" }));
    let _ = last.child.kill();
    let _ = last.child.wait();

    let info = std::fs::read_to_string(appdata.join("AIConsole").join("host.json")).ok();
    let until = Instant::now() + Duration::from_secs(10);
    while info.is_some()
        && appdata.join("AIConsole").join("host.json").exists()
        && Instant::now() < until
    {
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(
        !appdata.join("AIConsole").join("host.json").exists(),
        "the host should have stopped"
    );
    let _ = std::fs::remove_dir_all(&appdata);
}
