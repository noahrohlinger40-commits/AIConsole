// A command given something it cannot do says so, and changes nothing.

mod common;

use common::{run, scratch};

#[test]
fn a_setting_in_no_section_is_refused() {
    let home = scratch("set");
    let ran = run(&["config", "set", "nope.key", "1"], &home);
    assert_eq!(ran.code, Some(1), "{}", ran.out);
    assert!(ran.err.contains("is not a section"), "{}", ran.err);
    assert!(!home.join("AIConsole").join("aiconsole.json").exists());
    let _ = std::fs::remove_dir_all(&home);
}
