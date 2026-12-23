// The winget manifest in packaging/winget is hand written, so this checks what winget's own
// validation would trip on first: the three files agree with each other and with Cargo.toml.

use std::path::Path;

fn read(name: &str) -> String {
    let file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("packaging/winget")
        .join(name);
    let text =
        std::fs::read_to_string(&file).unwrap_or_else(|err| panic!("{}: {err}", file.display()));
    text.replace("\r\n", "\n")
}

fn value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines()
        .find_map(|line| line.strip_prefix(&format!("{key}: ")).map(str::trim))
}

#[test]
fn the_three_files_agree_with_each_other_and_with_cargo() {
    let files = [
        ("NoahRohlinger.AIConsole.yaml", "version"),
        ("NoahRohlinger.AIConsole.installer.yaml", "installer"),
        ("NoahRohlinger.AIConsole.locale.en-US.yaml", "defaultLocale"),
    ];
    for (name, kind) in files {
        let text = read(name);
        assert_eq!(
            value(&text, "PackageIdentifier"),
            Some("NoahRohlinger.AIConsole"),
            "{name}"
        );
        assert_eq!(
            value(&text, "PackageVersion"),
            Some(env!("CARGO_PKG_VERSION")),
            "{name}"
        );
        assert_eq!(value(&text, "ManifestType"), Some(kind), "{name}");
        assert_eq!(value(&text, "ManifestVersion"), Some("1.6.0"), "{name}");
    }
}

#[test]
fn the_installer_is_a_portable_exe_with_a_sha_field_and_a_command() {
    let text = read("NoahRohlinger.AIConsole.installer.yaml");
    assert_eq!(value(&text, "InstallerType"), Some("portable"));
    assert!(text.contains("Commands:\n- aiconsole"));

    let url = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("InstallerUrl: "))
        .unwrap();
    assert!(
        url.starts_with("https://github.com/") && url.ends_with("/aiconsole.exe"),
        "{url}"
    );

    let sha = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("InstallerSha256: "))
        .unwrap();
    assert!(
        sha.len() == 64 && sha.chars().all(|c| c.is_ascii_hexdigit()),
        "{sha}"
    );
}

#[test]
fn the_locale_file_has_what_winget_requires() {
    let text = read("NoahRohlinger.AIConsole.locale.en-US.yaml");
    for key in [
        "PackageLocale",
        "Publisher",
        "PackageName",
        "License",
        "ShortDescription",
    ] {
        assert!(value(&text, key).is_some_and(|v| !v.is_empty()), "{key}");
    }
}
