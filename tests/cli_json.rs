// --json is printed by every command, and an unset setting is "not set" with or without it.

mod common;

use common::{json_of, run, scratch};

#[test]
fn json_is_printed_by_the_commands_that_ran_outside_the_app() {
    let home = scratch("json");

    let status = json_of(&run(&["default-terminal", "status", "--json"], &home));
    assert!(status["state"].is_string(), "{status}");

    let skills = json_of(&run(&["skills", "list", "--json"], &home));
    assert_eq!(skills.as_array().map(Vec::len), Some(2), "{skills}");
    assert_eq!(skills[0]["installed"], false);

    let host = json_of(&run(&["host", "status", "--json"], &home));
    assert_eq!(host["running"], false);

    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn an_unset_key_is_not_set_with_or_without_json() {
    let home = scratch("unset");
    let plain = &["config", "get", "terminal.font"][..];
    let json = &["config", "get", "terminal.font", "--json"][..];
    for args in [plain, json] {
        let ran = run(args, &home);
        assert_eq!(ran.code, Some(1), "{args:?}");
        assert!(
            ran.err.contains("terminal.font is not set"),
            "{args:?}: {}",
            ran.err
        );
    }
    let _ = std::fs::remove_dir_all(&home);
}
