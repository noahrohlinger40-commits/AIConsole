// `aiconsole frobnicate` must say so and exit with 2, not open the window.

use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn an_unknown_first_word_is_an_error_not_a_window() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_aiconsole"))
        .arg("frobnicate")
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    // Opening the window would never end by itself: give it a few seconds, then stop it.
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if start.elapsed() > Duration::from_secs(10) {
            let _ = child.kill();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    let output = child.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&output.stderr);
    assert_eq!(status.and_then(|s| s.code()), Some(2), "{said}");
    assert!(said.contains("unknown command: frobnicate"), "{said}");
}
