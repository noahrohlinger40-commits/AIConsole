// 45. The relay and attach
//
// `aiconsole relay` runs on a host (this PC, or another machine behind `ssh host aiconsole
// relay`) and speaks the session host's protocol (see 44) over its standard input and output,
// one JSON request per line. It starts the host when none runs, so sessions made through it
// outlive the connection: drop the ssh link, connect again, and the same programs are there
// with their kept output replayed. cmux's remote daemon does the same job.
//
// The relay answers a few things itself, because they need no session: `hello` (version, os,
// architecture) and `mux.list` (the tmux or zellij sessions on that machine, see 46). Every
// other request goes to the host with its token added; the relay is the only thing that
// reads the host's host.json, so a remote caller never needs the token.
//
// `aiconsole attach [--via "ssh host aiconsole relay"] [--key K] [-- program...]` is the
// other end: it attaches the terminal it runs in to a session (a new one running `program`,
// or the one already under key K) like `tmux attach`. Ctrl+] lets go and leaves the program
// running. Put it in a pane and the pane shows a remote session that survives dropped links.
//
// 45.1 The relay, 45.2 Attach, 45.3 Tests.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;

use serde_json::{Value, json};

use crate::host::{self, DATA, EXIT, Link, OUT, SIZE, read_frame, size_payload, write_frame};
use crate::{mux, settings_folder};

// 45.1 The relay

pub fn relay_command() -> i32 {
    let settings = settings_folder();
    let stdin = std::io::stdin();
    serve(stdin.lock(), std::io::stdout(), &settings)
}

/// Serve one caller until its input ends. Returns the exit code.
pub fn serve(
    mut input: impl BufRead,
    mut output: impl Write + Send + 'static,
    settings: &Path,
) -> i32 {
    // Reaching the host starts it when needed; the relay then talks to it directly.
    if let Err(error) = host::connect(settings, true) {
        let _ = writeln!(output, "{}", json!({ "ok": false, "error": error }));
        return 1;
    }
    let Some(info) = host::read_info(settings) else {
        return 1;
    };
    let Ok(stream) = TcpStream::connect(("127.0.0.1", info.port)) else {
        return 1;
    };
    let Ok(read) = stream.try_clone() else {
        return 1;
    };
    let mut from_host = BufReader::new(read);
    let mut to_host = stream;

    let mut line = String::new();
    loop {
        line.clear();
        if input.read_line(&mut line).unwrap_or(0) == 0 {
            return 0;
        }
        let Ok(mut request) = serde_json::from_str::<Value>(&line) else {
            let _ = writeln!(output, r#"{{"ok":false,"error":"not json"}}"#);
            continue;
        };
        let op = request["op"].as_str().unwrap_or_default().to_string();

        if let Some(answer) = local_answer(&op, &request) {
            let text = match answer {
                Ok(mut result) => {
                    result["ok"] = json!(true);
                    result.to_string()
                }
                Err(error) => json!({ "ok": false, "error": error }).to_string(),
            };
            let _ = writeln!(output, "{text}").and_then(|()| output.flush());
            continue;
        }

        // Everything else is the host's, with its token on it.
        request["token"] = json!(info.token);
        if writeln!(to_host, "{request}").is_err() {
            return 1;
        }
        let mut answer = String::new();
        if from_host.read_line(&mut answer).unwrap_or(0) == 0 {
            return 1;
        }
        let _ = output
            .write_all(answer.as_bytes())
            .and_then(|()| output.flush());

        // After a good attach the two sides just pass frames.
        let attached = op == "attach"
            && serde_json::from_str::<Value>(&answer).is_ok_and(|reply| reply["ok"] == true);
        if attached {
            std::thread::spawn(move || {
                // Stdout holds back a line at a time; frames have no lines, so flush each read.
                let mut buf = [0u8; 8192];
                while let Ok(n) = from_host.read(&mut buf) {
                    if n == 0
                        || output
                            .write_all(&buf[..n])
                            .and_then(|()| output.flush())
                            .is_err()
                    {
                        break;
                    }
                }
            });
            let _ = std::io::copy(&mut input, &mut to_host);
            return 0;
        }
    }
}

/// What the relay answers without the host.
fn local_answer(op: &str, request: &Value) -> Option<Result<Value, String>> {
    match op {
        "hello" => Some(Ok(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "pid": std::process::id(),
        }))),
        "mux.list" => {
            let tool = request["tool"].as_str().unwrap_or("tmux");
            let program = request["program"].as_str();
            Some(mux::list(tool, program).map(|all| json!({ "sessions": mux::to_json(&all) })))
        }
        _ => None,
    }
}

// 45.2 Attach

/// Words as a person types them: split on spaces, a double quoted piece kept whole.
pub fn split_words(text: &str) -> Vec<String> {
    let (mut words, mut word, mut quoted, mut has) = (Vec::new(), String::new(), false, false);
    for c in text.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                has = true;
            }
            c if c.is_whitespace() && !quoted => {
                if has {
                    words.push(std::mem::take(&mut word));
                    has = false;
                }
            }
            c => {
                word.push(c);
                has = true;
            }
        }
    }
    if has {
        words.push(word);
    }
    words
}

pub fn attach_command(args: &[String]) -> i32 {
    match run_attach(args) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("aiconsole: {error}");
            1
        }
    }
}

fn run_attach(args: &[String]) -> Result<i32, String> {
    let (mut via, mut key, mut rest) = (None, None, Vec::new());
    let mut words = args.iter().skip(1);
    while let Some(word) = words.next() {
        match word.as_str() {
            "--via" => via = Some(words.next().ok_or("--via needs a command")?.clone()),
            "--key" => key = Some(words.next().ok_or("--key needs a name")?.clone()),
            "--" => {
                rest = words.by_ref().cloned().collect();
            }
            other => {
                return Err(format!(
                    "unknown option: {other} (see `aiconsole help attach`)"
                ));
            }
        }
    }

    let mut link = match &via {
        Some(command) => Link::command(&split_words(command))?,
        None => host::connect(&settings_folder(), true)?,
    };
    let (rows, cols) = console_size().unwrap_or((30, 120));

    // The session already under the key, else a new one running the program.
    let found = match &key {
        Some(key) => link.request(json!({ "op": "list" }))?["sessions"]
            .as_array()
            .and_then(|all| {
                all.iter()
                    .find(|s| s["key"] == key.as_str() && s["alive"] == true)
                    .and_then(|s| s["id"].as_u64())
            }),
        None => None,
    };
    let id = match found {
        Some(id) => id,
        None => {
            let program = if rest.is_empty() {
                crate::shell_command().0
            } else {
                rest
            };
            let folder = std::env::current_dir().map_err(|err| err.to_string())?;
            let made = link.request(json!({
                "op": "spawn", "words": program, "folder": folder.display().to_string(),
                "env": [], "rows": rows, "cols": cols, "key": key.unwrap_or_default(),
            }))?;
            made["id"].as_u64().ok_or("the host gave no session")?
        }
    };

    link.request(json!({ "op": "attach", "id": id, "rows": rows, "cols": cols }))?;
    let (mut from_host, to_host, mut child) = link.into_parts();
    let to_host = std::sync::Arc::new(std::sync::Mutex::new(to_host));

    let saved = raw_console();

    // What is typed goes in; Ctrl+] lets go.
    let typed = std::sync::Arc::clone(&to_host);
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = std::io::stdin().read(&mut buf) {
            if n == 0 {
                break;
            }
            if let Some(at) = buf[..n].iter().position(|&byte| byte == 0x1d) {
                if at > 0
                    && let Ok(mut out) = typed.lock()
                {
                    let _ = write_frame(&mut *out, DATA, &buf[..at]);
                }
                restore_console(saved);
                eprintln!("\r\n[detached: the program keeps running]");
                std::process::exit(0);
            }
            let Ok(mut out) = typed.lock() else { break };
            if write_frame(&mut *out, DATA, &buf[..n]).is_err() {
                break;
            }
        }
    });

    // A new window size goes in too; looked at a few times a second.
    let sized = std::sync::Arc::clone(&to_host);
    std::thread::spawn(move || {
        let mut last = (rows, cols);
        loop {
            std::thread::sleep(std::time::Duration::from_millis(400));
            if let Some(now) = console_size().filter(|now| *now != last) {
                last = now;
                if let Ok(mut out) = sized.lock() {
                    let _ = write_frame(&mut *out, SIZE, &size_payload(now.0, now.1));
                }
            }
        }
    });

    let mut stdout = std::io::stdout();
    let code;
    loop {
        match read_frame(&mut from_host) {
            Ok((OUT, bytes)) => {
                let _ = stdout.write_all(&bytes).and_then(|()| stdout.flush());
            }
            Ok((EXIT, status)) => {
                let status: Option<u32> = status.try_into().ok().map(u32::from_le_bytes);
                code = status.filter(|&n| n != u32::MAX).map_or(0, |n| n as i32);
                break;
            }
            Ok(_) => {}
            Err(_) => {
                eprintln!("\r\n[the connection ended; the program keeps running if its host does]");
                code = 1;
                break;
            }
        }
    }
    restore_console(saved);
    if let Some(child) = child.as_mut() {
        let _ = child.kill();
    }
    Ok(code)
}

/// The console's text size, when standard output is a console.
fn console_size() -> Option<(u16, u16)> {
    use windows::Win32::System::Console::{
        CONSOLE_SCREEN_BUFFER_INFO, GetConsoleScreenBufferInfo, GetStdHandle, STD_OUTPUT_HANDLE,
    };
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE).ok()?;
        let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
        GetConsoleScreenBufferInfo(out, &mut info).ok()?;
        let rows = info.srWindow.Bottom - info.srWindow.Top + 1;
        let cols = info.srWindow.Right - info.srWindow.Left + 1;
        Some((u16::try_from(rows).ok()?, u16::try_from(cols).ok()?))
    }
}

/// The console's modes before attach changed them: input then output. None when the
/// streams are not a console (a pipe in a test), where nothing is changed.
type Modes = Option<(u32, u32)>;

/// Pass every key through (no line editing, no echo, no Ctrl+C handling here) and let the
/// program's own colors and cursor codes work.
fn raw_console() -> Modes {
    use windows::Win32::System::Console::{
        CONSOLE_MODE, ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT,
        ENABLE_PROCESSED_OUTPUT, ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING,
        GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleMode,
    };
    unsafe {
        let input = GetStdHandle(STD_INPUT_HANDLE).ok()?;
        let output = GetStdHandle(STD_OUTPUT_HANDLE).ok()?;
        let (mut was_in, mut was_out) = (CONSOLE_MODE(0), CONSOLE_MODE(0));
        GetConsoleMode(input, &mut was_in).ok()?;
        GetConsoleMode(output, &mut was_out).ok()?;

        let raw_in = (was_in.0
            & !(ENABLE_LINE_INPUT.0 | ENABLE_ECHO_INPUT.0 | ENABLE_PROCESSED_INPUT.0))
            | ENABLE_VIRTUAL_TERMINAL_INPUT.0;
        let raw_out = was_out.0 | ENABLE_PROCESSED_OUTPUT.0 | ENABLE_VIRTUAL_TERMINAL_PROCESSING.0;
        SetConsoleMode(input, CONSOLE_MODE(raw_in)).ok()?;
        SetConsoleMode(output, CONSOLE_MODE(raw_out)).ok()?;
        Some((was_in.0, was_out.0))
    }
}

fn restore_console(modes: Modes) {
    use windows::Win32::System::Console::{
        CONSOLE_MODE, GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleMode,
    };
    let Some((was_in, was_out)) = modes else {
        return;
    };
    unsafe {
        if let Ok(input) = GetStdHandle(STD_INPUT_HANDLE) {
            let _ = SetConsoleMode(input, CONSOLE_MODE(was_in));
        }
        if let Ok(output) = GetStdHandle(STD_OUTPUT_HANDLE) {
            let _ = SetConsoleMode(output, CONSOLE_MODE(was_out));
        }
    }
}

// 45.3 Tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_split_on_spaces_and_keep_quoted_pieces() {
        assert_eq!(
            split_words("ssh host aiconsole relay"),
            ["ssh", "host", "aiconsole", "relay"]
        );
        assert_eq!(
            split_words(r#""C:\Program Files\x\aiconsole.exe" relay"#),
            [r"C:\Program Files\x\aiconsole.exe", "relay"]
        );
        assert_eq!(split_words("  a   b "), ["a", "b"]);
        assert!(split_words("").is_empty());
    }

    #[test]
    fn the_relay_answers_hello_without_a_host() {
        let answer = local_answer("hello", &json!({})).unwrap().unwrap();
        assert_eq!(answer["version"], env!("CARGO_PKG_VERSION"));
        assert!(answer["os"].is_string());
        assert!(local_answer("list", &json!({})).is_none());
        assert!(local_answer("attach", &json!({})).is_none());
    }
}
