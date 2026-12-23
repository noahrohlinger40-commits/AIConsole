// Shared by the command line tests: the real program, run with its settings in a scratch
// folder.

// Each test file uses only some of these.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// What one run printed, and how long it took.
pub struct Ran {
    pub code: Option<i32>,
    pub out: String,
    pub err: String,
    pub took: Duration,
}

/// A folder of its own standing in for the user's profile and %APPDATA%, with the app's
/// settings folder made in it.
pub fn scratch(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("aic-checks-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(folder.join("AIConsole")).unwrap();
    folder
}

pub fn run(args: &[&str], home: &Path) -> Ran {
    let mut command = Command::new(env!("CARGO_BIN_EXE_aiconsole"));
    command
        .args(args)
        .env("APPDATA", home)
        .env("LOCALAPPDATA", home)
        .env("USERPROFILE", home);
    // A run inside the app must not reach the app that runs this test.
    for name in [
        "AICONSOLE_PORT",
        "AICONSOLE_TOKEN",
        "AICONSOLE_CHAT",
        "AICONSOLE_WORKSPACE",
    ] {
        command.env_remove(name);
    }
    command
        .env_remove("CMUX_SURFACE_ID")
        .env_remove("CMUX_WORKSPACE_ID");

    let started = Instant::now();
    let output = command.output().unwrap();
    Ran {
        code: output.status.code(),
        out: String::from_utf8_lossy(&output.stdout).into_owned(),
        err: String::from_utf8_lossy(&output.stderr).into_owned(),
        took: started.elapsed(),
    }
}

pub fn json_of(ran: &Ran) -> serde_json::Value {
    serde_json::from_str(ran.out.trim()).unwrap_or_else(|why| panic!("{why}: {:?}", ran.out))
}
