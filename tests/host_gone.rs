// `aiconsole host` with no host running answers at once.

mod common;

use std::time::Duration;

use common::{Ran, run, scratch};

#[test]
fn no_host_is_said_at_once_even_when_its_file_was_left_behind() {
    let home = scratch("host");
    // A port nothing listens on, in the file a host that is gone left.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let file = format!(r#"{{"port":{port},"token":"x","pid":1}}"#);
    std::fs::write(home.join("AIConsole").join("host.json"), file).unwrap();

    // The best of three, since the first start of a fresh program can be slow by itself.
    for word in ["list", "stop"] {
        let runs: Vec<Ran> = (0..3).map(|_| run(&["host", word], &home)).collect();
        for ran in &runs {
            assert_eq!(ran.code, Some(1), "{word}: {}", ran.out);
            assert!(
                ran.err.contains("no session host is running"),
                "{word}: {}",
                ran.err
            );
        }
        let best = runs.iter().map(|ran| ran.took).min().unwrap();
        assert!(
            best < Duration::from_millis(1500),
            "{word} took {best:?} at best"
        );
    }
    let _ = std::fs::remove_dir_all(&home);
}
