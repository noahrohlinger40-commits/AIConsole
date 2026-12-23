// 44. The updater: a pill, an installer swap and a nightly channel
//
// shell.rs (22.6) already asks GitHub once for the newest release and says so under the
// title. This adds what cmux's updater does after that: a pill in the sidebar that installs
// the release, and a second channel.
//
//   app.updateChannel   "stable" (the default: the latest release) or "nightly" (the release
//                       tagged `nightly`, newer when its published time is later than the
//                       one last installed from it)
//   app.checkForUpdates false stops the one check at start (as before)
//
// A release carries `aiconsole.exe` and `aiconsole.exe.sha256` (the hash, as `certutil
// -hashfile aiconsole.exe SHA256` prints it). The pill downloads the exe next to the settings,
// checks its SHA-256 against the hash file, then swaps it in: the running exe is renamed to
// aiconsole.old.exe (Windows allows that while it runs) and the new one takes its name. The
// next start runs the new one; the pill then says Restart, which starts it after this one
// ends. A release with no hash file is never installed, only linked.
//
// What it does not do: check a signature. The hash comes from the same release as the exe,
// over TLS, so it catches a broken download, not a stolen account.
//
// For tests, AICONSOLE_UPDATE_URL points the release lookup at a server of your own, but only
// at http://127.0.0.1; any other value is ignored, so it can't send the app elsewhere.
//
// 44.1 Releases, 44.2 Fetching and installing, 44.3 The pill, 44.4 The command, 44.5 Tests.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

use gpui::{Context, Div, div, prelude::*, px};
use serde_json::{Value, json};

use crate::{AiConsole, config, rgb, settings_file, settings_folder, shell};

/// The public repo's API.
const BASE: &str = "https://api.github.com/repos/noahrohlinger40-commits/AIConsole";

/// The most an exe download may be.
const DOWNLOAD_MAX: u64 = 400 << 20;

// 44.1 Releases

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Channel {
    Stable,
    Nightly,
}

/// app.updateChannel: nightly only when it says so.
pub fn channel_in(text: &str) -> Channel {
    let all = config::read_json(text).unwrap_or_default();
    match all["app"]["updateChannel"].as_str() {
        Some(word) if word.eq_ignore_ascii_case("nightly") => Channel::Nightly,
        _ => Channel::Stable,
    }
}

pub fn channel() -> Channel {
    channel_in(&std::fs::read_to_string(settings_file()).unwrap_or_default())
}

/// A release the app could install.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub tag: String,
    pub page: String,
    pub published: String,
    pub exe_url: String,
    pub sha_url: Option<String>,
}

/// The release in GitHub's JSON, with its exe and hash file when it has them.
pub fn release_found(text: &str) -> Option<Found> {
    let release: Value = serde_json::from_str(text).ok()?;
    let assets = release["assets"].as_array().cloned().unwrap_or_default();
    let url_of = |wanted: &dyn Fn(&str) -> bool| {
        assets.iter().find_map(|asset| {
            let name = asset["name"].as_str()?.to_ascii_lowercase();
            wanted(&name).then(|| asset["browser_download_url"].as_str().map(String::from))?
        })
    };
    let is_exe =
        |name: &str| name.ends_with(".exe") && name.contains("aiconsole") && !name.contains(".old");
    Some(Found {
        tag: release["tag_name"].as_str()?.to_string(),
        page: release["html_url"].as_str()?.to_string(),
        published: release["published_at"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        exe_url: url_of(&is_exe)?,
        sha_url: url_of(&|name| name.ends_with(".exe.sha256") && name.contains("aiconsole")),
    })
}

/// Whether a release is worth offering. Stable: a newer version than this one. Nightly: one
/// published after the last nightly installed.
pub fn is_offer(channel: Channel, found: &Found, current: &str, installed: &str) -> bool {
    match channel {
        Channel::Stable => shell::newer(&found.tag, current),
        Channel::Nightly => !found.published.is_empty() && found.published.as_str() > installed,
    }
}

/// Where the release lookup goes: the repo's API, or a server on this PC named by the test
/// setting (and nothing else).
pub fn base_for(override_url: Option<&str>) -> String {
    match override_url {
        Some(url) if is_this_pc(url) => url.trim_end_matches('/').to_string(),
        _ => BASE.to_string(),
    }
}

/// True when the address is http on exactly 127.0.0.1 or localhost, with any port.
fn is_this_pc(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#', '\\']).next().unwrap_or("");
    let (host, port) = authority.split_once(':').unwrap_or((authority, ""));

    let port_ok = port.bytes().all(|b| b.is_ascii_digit());
    port_ok && (host == "127.0.0.1" || host == "localhost")
}

fn base() -> String {
    base_for(std::env::var("AICONSOLE_UPDATE_URL").ok().as_deref())
}

/// Whether the lookup has been pointed at a local server (the test rig allows that one).
pub fn local_server() -> bool {
    base() != BASE
}

fn updates_folder() -> PathBuf {
    settings_folder().join("updates")
}

/// The published time of the nightly last installed, or empty.
fn installed_stamp() -> String {
    std::fs::read_to_string(updates_folder().join("installed-nightly.txt"))
        .map(|text| text.trim().to_string())
        .unwrap_or_default()
}

// 44.2 Fetching and installing

fn agent(seconds: u64) -> ureq::Agent {
    // Windows' own TLS, the one provider this build has.
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .build();
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(seconds)))
        .tls_config(tls)
        .build()
        .into()
}

pub(crate) fn get_text(url: &str) -> Result<String, String> {
    let mut answer = agent(10)
        .get(url)
        .header("User-Agent", "AIConsole")
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|err| match err {
            ureq::Error::StatusCode(404) => "no such release is published".to_string(),
            other => other.to_string(),
        })?;
    answer
        .body_mut()
        .read_to_string()
        .map_err(|err| err.to_string())
}

/// The release the channel points at, if it can be installed from.
pub fn fetch(base: &str, channel: Channel) -> Result<Found, String> {
    let path = match channel {
        Channel::Stable => "releases/latest",
        Channel::Nightly => "releases/tags/nightly",
    };
    let text = get_text(&format!("{base}/{path}"))?;
    release_found(&text).ok_or_else(|| "the release has no aiconsole.exe to install".to_string())
}

/// The hash from a `.sha256` file: its first 64 hex letters, lower case. certutil prints the
/// hash on its own line, sha256sum puts it first on the line.
pub fn hash_in(text: &str) -> Option<String> {
    text.split_whitespace()
        .map(|word| word.to_ascii_lowercase())
        .find(|word| word.len() == 64 && word.chars().all(|c| c.is_ascii_hexdigit()))
}

/// A file's SHA-256, by Windows' own certutil (no window).
pub fn sha256_of(file: &Path) -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    let out = Command::new("certutil")
        .args(["-hashfile"])
        .arg(file)
        .arg("SHA256")
        .creation_flags(0x0800_0000)
        .output()
        .map_err(|err| format!("could not run certutil: {err}"))?;
    hash_in(&String::from_utf8_lossy(&out.stdout))
        .ok_or_else(|| "certutil gave no hash".to_string())
}

fn download(url: &str, to: &Path) -> Result<(), String> {
    let mut answer = agent(300)
        .get(url)
        .header("User-Agent", "AIConsole")
        .call()
        .map_err(|err| err.to_string())?;
    let mut body = answer.body_mut().with_config().limit(DOWNLOAD_MAX).reader();
    let mut file = std::fs::File::create(to).map_err(|err| err.to_string())?;
    let mut buf = [0u8; 65536];
    loop {
        let n = body.read(&mut buf).map_err(|err| err.to_string())?;
        if n == 0 {
            return file.flush().map_err(|err| err.to_string());
        }
        file.write_all(&buf[..n]).map_err(|err| err.to_string())?;
    }
}

/// Download the release's exe into the updates folder and check it against its hash file.
/// Gives the checked file, or says why it is not to be installed.
pub fn prepare(found: &Found, folder: &Path) -> Result<PathBuf, String> {
    let sha_url = found
        .sha_url
        .as_deref()
        .ok_or("the release has no .sha256 file, so it is not installed")?;
    let wanted = hash_in(&get_text(sha_url)?).ok_or("the .sha256 file holds no hash")?;

    std::fs::create_dir_all(folder).map_err(|err| err.to_string())?;
    let file = folder.join(format!(
        "aiconsole-{}.exe",
        found.tag.trim_start_matches('v')
    ));
    download(&found.exe_url, &file)?;

    let got = sha256_of(&file)?;
    if got != wanted {
        let _ = std::fs::remove_file(&file);
        return Err(format!(
            "the download's hash {got} is not the release's {wanted}"
        ));
    }
    Ok(file)
}

/// Put `new` where `exe` is: the old one becomes aiconsole.old.exe beside it. A failed copy
/// puts the old one back.
pub fn swap_in(new: &Path, exe: &Path) -> Result<(), String> {
    // winget owns what it installed (it checks the file's hash when it uninstalls).
    let place = exe.to_string_lossy().to_lowercase().replace('/', "\\");
    if place.contains(r"\winget\packages\") || place.contains(r"\winget\links\") {
        return Err("this copy came from winget: run `winget upgrade aiconsole` instead".into());
    }

    // The session host may still run as the last update's aiconsole.old.exe, which Windows
    // will not delete, so the next name is tried.
    let mut old = exe.with_file_name("aiconsole.old.exe");
    for number in 1..20 {
        if !old.exists() || std::fs::remove_file(&old).is_ok() {
            break;
        }
        old = exe.with_file_name(format!("aiconsole.old-{number}.exe"));
    }
    std::fs::rename(exe, &old)
        .map_err(|err| format!("could not move the running exe aside: {err}"))?;
    if let Err(err) = std::fs::copy(new, exe) {
        let _ = std::fs::rename(&old, exe);
        return Err(format!("could not put the new exe in place: {err}"));
    }
    Ok(())
}

/// Download, check and swap in, then remember which nightly this was.
pub fn install(found: &Found, channel: Channel) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|err| err.to_string())?;
    let file = prepare(found, &updates_folder())?;
    swap_in(&file, &exe)?;
    let _ = std::fs::remove_file(&file);
    if channel == Channel::Nightly {
        let _ = std::fs::write(
            updates_folder().join("installed-nightly.txt"),
            &found.published,
        );
    }
    Ok(())
}

/// What starts the app again once this one has ended: a short wait, then the exe. The wait
/// matters because a second start while this one runs only hands over to it. The line goes
/// to cmd as it is (`raw_arg`): Rust's own quoting would put a backslash before each quote,
/// which cmd does not understand.
pub fn restart_command(exe: &str) -> Command {
    use std::os::windows::process::CommandExt;
    let mut command = Command::new("cmd");
    command.raw_arg(format!("/d /c ping -n 4 127.0.0.1 >nul & \"{exe}\""));
    command.creation_flags(0x0800_0000 | 0x0000_0200);
    command
}

fn restart() {
    let exe = std::env::current_exe()
        .map(|exe| exe.display().to_string())
        .unwrap_or_default();
    let _ = restart_command(&exe).spawn();
}

// 44.3 The pill

/// What the pill says and does.
#[derive(Clone, Debug, PartialEq)]
pub enum Pill {
    None,
    Offer(Found),
    Working(String),
    Done(String),
    Failed(String, Found),
}

static PILL: Mutex<Pill> = Mutex::new(Pill::None);

fn set(pill: Pill) {
    if let Ok(mut now) = PILL.lock() {
        *now = pill;
    }
}

pub fn pill() -> Pill {
    PILL.lock().map(|now| now.clone()).unwrap_or(Pill::None)
}

/// The height the pill's row takes from the panes below it: 8 above and a pill 28 high. The
/// row has exactly this height, so the pane area can give it up.
const PILL_ROOM: f32 = 36.;

/// How much of the window's height the update pill takes, when it shows.
pub fn room_for(showing: bool) -> f32 {
    if showing { PILL_ROOM } else { 0. }
}

/// The words on the pill.
pub fn pill_words(pill: &Pill) -> Option<String> {
    match pill {
        Pill::None => None,
        Pill::Offer(found) => Some(format!("AIConsole {} is out. Update", found.tag)),
        Pill::Working(what) => Some(what.clone()),
        Pill::Done(tag) => Some(format!("Updated to {tag}. Restart")),
        Pill::Failed(why, _) => Some(format!("Update failed: {why}. Try again")),
    }
}

impl AiConsole {
    /// The height the pill's row takes from the pane area, none while there is no pill.
    pub fn update_room(&self) -> f32 {
        room_for(pill_words(&pill()).is_some() || self.update.is_some())
    }

    /// The look of the check at start: ask once, a few seconds after the window opens, and
    /// show the pill when there is something to install.
    pub fn check_for_update(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(8)).await;
            let channel = channel();
            let found = cx
                .background_executor()
                .spawn(async move { fetch(&base(), channel) })
                .await;

            let _ = this.update(cx, |_, cx| {
                if let Ok(found) = found
                    && is_offer(
                        channel,
                        &found,
                        env!("CARGO_PKG_VERSION"),
                        &installed_stamp(),
                    )
                {
                    set(Pill::Offer(found));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The pill under the title, or nothing.
    pub fn update_pill(&self, cx: &mut Context<Self>) -> Option<Div> {
        // The menu's own check shows as plain words, as before the pill.
        let Some(words) = pill_words(&pill()) else {
            let words = self.update.clone()?;
            return Some(
                div()
                    .px_4()
                    .pt_2()
                    .h(px(PILL_ROOM))
                    .flex_none()
                    .overflow_hidden()
                    .text_color(rgb(crate::RING))
                    .child(words),
            );
        };
        let busy = matches!(pill(), Pill::Working(_));
        let mut sign = div()
            .id("update-pill")
            .px_3()
            .h(px(PILL_ROOM - 8.))
            .flex()
            .items_center()
            .rounded_full()
            .bg(rgb(0x1f6feb))
            .text_color(rgb(0xffffff))
            .text_sm()
            .child(words);
        if !busy {
            sign = sign
                .cursor_pointer()
                .hover(|style| style.bg(rgb(0x388bfd)))
                .on_click(cx.listener(|console, _, _, cx| {
                    console.update_click(cx);
                    cx.stop_propagation();
                    cx.notify();
                }));
        }
        Some(
            div()
                .px_4()
                .pt_2()
                .h(px(PILL_ROOM))
                .flex_none()
                .flex()
                .child(sign),
        )
    }

    /// A click on the pill: install an offer, try a failure again, restart after an install.
    pub fn update_click(&mut self, cx: &mut Context<Self>) {
        match pill() {
            Pill::Offer(found) | Pill::Failed(_, found) => {
                set(Pill::Working("Downloading the update...".into()));
                cx.spawn(async move |this, cx| {
                    let channel = channel();
                    let again = found.clone();
                    let done = cx
                        .background_executor()
                        .spawn(async move { install(&again, channel) })
                        .await;
                    let _ = this.update(cx, |_, cx| {
                        set(match done {
                            Ok(()) => Pill::Done(found.tag.clone()),
                            Err(why) => Pill::Failed(why, found),
                        });
                        cx.notify();
                    });
                })
                .detach();
            }
            Pill::Done(_) => {
                restart();
                cx.defer(shell::request_quit);
            }
            Pill::Working(_) | Pill::None => {}
        }
    }
}

// 44.4 The command

/// `aiconsole update [check|install] [--channel stable|nightly]`
pub fn command_text(args: &[String]) -> Result<String, String> {
    command_at(&base(), args)
}

/// `command_text` against the release server at `base`.
fn command_at(base: &str, args: &[String]) -> Result<String, String> {
    let mut what = "check";
    let mut json = false;
    let mut chosen = channel();
    let mut words = args.iter();
    while let Some(word) = words.next() {
        match word.as_str() {
            "check" | "install" => what = if word == "check" { "check" } else { "install" },
            "--json" => json = true,
            "--channel" => {
                chosen = match words.next().map(String::as_str) {
                    Some("nightly") => Channel::Nightly,
                    Some("stable") => Channel::Stable,
                    _ => return Err("--channel is stable or nightly".into()),
                };
            }
            other => {
                return Err(format!(
                    "unknown option: {other} (check, install, --channel)"
                ));
            }
        }
    }

    let found = fetch(base, chosen)?;
    let current = env!("CARGO_PKG_VERSION");
    let offered = is_offer(chosen, &found, current, &installed_stamp());
    if json && what == "check" {
        let said = json!({
            "current": current, "latest": found.tag, "update": offered, "page": found.page,
        });
        return Ok(said.to_string());
    }
    if !offered {
        return Ok(format!(
            "AIConsole {current} is up to date on the {chosen:?} channel ({})",
            found.tag
        ));
    }
    if what == "check" {
        return Ok(format!(
            "AIConsole {} is out (this is {current}): {}",
            found.tag, found.page
        ));
    }
    install(&found, chosen)?;
    Ok(format!(
        "AIConsole {} is installed. Start it again to use it.",
        found.tag
    ))
}

// 44.5 Tests

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    fn release_json(tag: &str, published: &str, port: u16, with_hash: bool) -> String {
        let site = format!("http://127.0.0.1:{port}");
        let mut assets = vec![json!({
            "name": "aiconsole.exe", "browser_download_url": format!("{site}/aiconsole.exe"),
        })];
        if with_hash {
            assets.push(json!({
                "name": "aiconsole.exe.sha256",
                "browser_download_url": format!("{site}/aiconsole.exe.sha256"),
            }));
        }
        json!({ "tag_name": tag, "html_url": format!("{site}/page"), "published_at": published,
                "assets": assets })
        .to_string()
    }

    /// A server on this PC that answers by path from `files`, as a folder of release files
    /// would. Returns its port.
    fn serve(make: impl FnOnce(u16) -> Vec<(&'static str, Vec<u8>)> + Send + 'static) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let files = make(port);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap_or(0);
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 || header.trim().is_empty() {
                        break;
                    }
                }
                let mut stream = stream;
                match files.iter().find(|(name, _)| *name == path) {
                    Some((_, body)) => {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream
                            .write_all(head.as_bytes())
                            .and_then(|()| stream.write_all(body));
                    }
                    None => {
                        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                }
            }
        });
        port
    }

    fn scratch(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("aic-upd-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn the_channel_is_stable_unless_the_file_says_nightly() {
        assert_eq!(channel_in(""), Channel::Stable);
        assert_eq!(
            channel_in(r#"{"app":{"updateChannel":"nightly"}}"#),
            Channel::Nightly
        );
        assert_eq!(
            channel_in(r#"{"app":{"updateChannel":"Nightly"}}"#),
            Channel::Nightly
        );
        assert_eq!(
            channel_in(r#"{"app":{"updateChannel":"beta"}}"#),
            Channel::Stable
        );
    }

    #[test]
    fn a_release_gives_its_exe_and_hash_files() {
        let found =
            release_found(&release_json("v0.3.0", "2026-12-01T00:00:00Z", 1, true)).unwrap();
        assert_eq!(found.tag, "v0.3.0");
        assert!(found.exe_url.ends_with("/aiconsole.exe"));
        assert!(found.sha_url.unwrap().ends_with("/aiconsole.exe.sha256"));

        let bare = release_found(&release_json("v0.3.0", "", 1, false)).unwrap();
        assert!(bare.sha_url.is_none());
        assert!(release_found(r#"{"tag_name":"v1","html_url":"x","assets":[]}"#).is_none());
    }

    #[test]
    fn stable_wants_a_newer_version_and_nightly_a_later_time() {
        let found =
            release_found(&release_json("v0.3.0", "2026-12-20T10:00:00Z", 1, true)).unwrap();
        assert!(is_offer(Channel::Stable, &found, "0.1.0", ""));
        assert!(!is_offer(Channel::Stable, &found, "0.3.0", ""));
        assert!(is_offer(
            Channel::Nightly,
            &found,
            "9.9.9",
            "2026-12-19T00:00:00Z"
        ));
        assert!(is_offer(Channel::Nightly, &found, "9.9.9", ""));
        assert!(!is_offer(
            Channel::Nightly,
            &found,
            "0.1.0",
            "2026-12-20T10:00:00Z"
        ));
    }

    #[test]
    fn only_a_server_on_this_pc_can_replace_github() {
        assert_eq!(
            base_for(Some("http://127.0.0.1:8080/repo/")),
            "http://127.0.0.1:8080/repo"
        );
        assert_eq!(base_for(Some("https://evil.example/x")), BASE);
        for bad in [
            "http://127.0.0.1.evil.example",
            "http://localhost.evil.example/x",
            "http://127.0.0.1@evil.example/",
            "http://127.0.0.1:80@evil.example/",
            "http://127.0.0.1:x/",
            "https://127.0.0.1/",
        ] {
            assert_eq!(base_for(Some(bad)), BASE, "{bad}");
        }
        assert_eq!(
            base_for(Some("http://localhost:9/x")),
            "http://localhost:9/x"
        );
        assert_eq!(base_for(Some("http://127.0.0.1")), "http://127.0.0.1");
        assert_eq!(base_for(None), BASE);
    }

    #[test]
    fn a_hash_file_gives_its_hash_either_way_it_is_written() {
        let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(
            hash_in(&format!("SHA256 hash of x:\r\n{hash}\r\nCertUtil: done")).as_deref(),
            Some(hash)
        );
        assert_eq!(
            hash_in(&format!("{} *aiconsole.exe", hash.to_uppercase())).as_deref(),
            Some(hash)
        );
        assert!(hash_in("not a hash").is_none());
    }

    #[test]
    fn a_file_is_hashed_the_way_certutil_does() {
        let folder = scratch("hash");
        let file = folder.join("abc.txt");
        std::fs::write(&file, "abc").unwrap();
        assert_eq!(
            sha256_of(&file).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// A folder of release files on a server of this PC: the release, the exe, its hash.
    fn release_server(tag: &'static str, body: &[u8], hash_line: String, with_hash: bool) -> u16 {
        let body = body.to_vec();
        serve(move |port| {
            let mut files = vec![
                (
                    "/releases/latest",
                    release_json(tag, "2026-12-23T00:00:00Z", port, with_hash).into_bytes(),
                ),
                ("/aiconsole.exe", body),
            ];
            if with_hash {
                files.push(("/aiconsole.exe.sha256", hash_line.into_bytes()));
            }
            files
        })
    }

    fn hash_of(body: &[u8]) -> String {
        let folder = scratch("probe");
        let file = folder.join("probe.bin");
        std::fs::write(&file, body).unwrap();
        let hash = sha256_of(&file).unwrap();
        let _ = std::fs::remove_dir_all(&folder);
        hash
    }

    #[test]
    fn the_update_is_found_downloaded_checked_and_swapped_in_from_a_server_on_this_pc() {
        let body = b"pretend this is a new aiconsole.exe";
        let port = release_server("v0.9.0", body, format!("{}\r\n", hash_of(body)), true);

        let found = fetch(&format!("http://127.0.0.1:{port}"), Channel::Stable).unwrap();
        assert_eq!(found.tag, "v0.9.0");
        assert!(is_offer(Channel::Stable, &found, "0.1.0", ""));

        let folder = scratch("flow");
        let file = prepare(&found, &folder.join("updates")).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), body);

        // The running exe goes aside, the new one takes its name.
        let exe = folder.join("aiconsole.exe");
        std::fs::write(&exe, "the running one").unwrap();
        swap_in(&file, &exe).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), body);
        assert_eq!(
            std::fs::read_to_string(folder.join("aiconsole.old.exe")).unwrap(),
            "the running one"
        );
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_download_whose_hash_is_wrong_is_removed_and_not_installed() {
        let wrong = "0".repeat(64);
        let port = release_server("v0.9.0", b"tampered", wrong, true);
        let found = fetch(&format!("http://127.0.0.1:{port}"), Channel::Stable).unwrap();

        let folder = scratch("bad");
        let error = prepare(&found, &folder).unwrap_err();
        assert!(error.contains("is not the release's"), "{error}");
        assert!(
            std::fs::read_dir(&folder).unwrap().next().is_none(),
            "the bad file is deleted"
        );
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_release_with_no_hash_file_is_never_installed() {
        let port = release_server("v0.9.0", b"x", String::new(), false);
        let found = fetch(&format!("http://127.0.0.1:{port}"), Channel::Stable).unwrap();
        let folder = scratch("nohash");
        assert!(prepare(&found, &folder).unwrap_err().contains("no .sha256"));
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_swap_with_nothing_to_copy_puts_the_running_exe_back() {
        let folder = scratch("back");
        let exe = folder.join("aiconsole.exe");
        std::fs::write(&exe, "the running one").unwrap();
        assert!(swap_in(&folder.join("missing.exe"), &exe).is_err());
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "the running one");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn the_pill_takes_room_from_the_panes_only_while_it_shows() {
        assert_eq!(room_for(false), 0.);
        assert_eq!(room_for(true), PILL_ROOM);
    }

    #[test]
    fn a_check_prints_json_when_asked() {
        let port = release_server("v99.0.0", b"x", String::new(), false);
        let base = format!("http://127.0.0.1:{port}");

        let args = ["check".to_string(), "--json".to_string()];
        let said: Value = serde_json::from_str(&command_at(&base, &args).unwrap()).unwrap();
        assert_eq!(said["latest"], "v99.0.0");
        assert_eq!(said["update"], true);
    }

    #[test]
    fn the_nightly_channel_reads_the_nightly_tag() {
        let port = serve(|port| {
            vec![(
                "/releases/tags/nightly",
                release_json("nightly", "2026-12-23T03:00:00Z", port, true).into_bytes(),
            )]
        });
        let found = fetch(&format!("http://127.0.0.1:{port}"), Channel::Nightly).unwrap();
        assert_eq!(found.tag, "nightly");
        assert!(is_offer(
            Channel::Nightly,
            &found,
            "0.1.0",
            "2026-12-22T03:00:00Z"
        ));
        assert!(fetch(&format!("http://127.0.0.1:{port}"), Channel::Stable).is_err());
    }

    #[test]
    fn the_pill_says_what_a_click_will_do() {
        let found = release_found(&release_json("v0.3.0", "", 1, true)).unwrap();
        assert_eq!(pill_words(&Pill::None), None);
        assert!(
            pill_words(&Pill::Offer(found.clone()))
                .unwrap()
                .ends_with("Update")
        );
        assert!(
            pill_words(&Pill::Done("v0.3.0".into()))
                .unwrap()
                .ends_with("Restart")
        );
        assert!(
            pill_words(&Pill::Failed("no".into(), found))
                .unwrap()
                .contains("Try again")
        );
    }

    #[test]
    fn restart_really_starts_the_exe_even_with_a_space_in_its_path() {
        // whoami stands for the app: if cmd runs it, its output comes back.
        let folder = scratch("restart");
        let exe = folder.join("who ami.exe");
        std::fs::copy(r"C:\Windows\System32\whoami.exe", &exe).unwrap();

        let done = restart_command(&exe.display().to_string())
            .output()
            .unwrap();
        let (out, err) = (
            String::from_utf8_lossy(&done.stdout),
            String::from_utf8_lossy(&done.stderr),
        );
        assert!(out.contains('\\'), "stdout {out:?}, stderr {err:?}");
        assert!(!err.contains("not recognized"), "{err}");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_second_update_works_while_the_first_old_exe_still_runs() {
        let folder = scratch("second");
        let exe = folder.join("aiconsole.exe");
        let new = folder.join("new.exe");
        std::fs::write(&exe, "second").unwrap();
        std::fs::write(&new, "third").unwrap();
        // A running exe cannot be deleted; a file held open without sharing stands for it.
        let old = folder.join("aiconsole.old.exe");
        std::fs::write(&old, "first").unwrap();
        use std::os::windows::fs::OpenOptionsExt;
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&old)
            .unwrap();

        swap_in(&new, &exe).unwrap();
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "third");
        assert_eq!(
            std::fs::read_to_string(folder.join("aiconsole.old-1.exe")).unwrap(),
            "second"
        );
        drop(held);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_copy_that_winget_installed_is_not_swapped() {
        let folder = scratch("winget");
        let links = folder.join("Microsoft").join("WinGet").join("Links");
        std::fs::create_dir_all(&links).unwrap();
        let exe = links.join("aiconsole.exe");
        std::fs::write(&exe, "the running one").unwrap();
        let new = folder.join("new.exe");
        std::fs::write(&new, "new").unwrap();

        let error = swap_in(&new, &exe).unwrap_err();
        assert!(error.contains("winget upgrade"), "{error}");
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "the running one");
        assert!(!links.join("aiconsole.old.exe").exists());
        let _ = std::fs::remove_dir_all(&folder);
    }

    // Second mutation pass: which asset is the exe and which is its hash.

    fn release_with(names: &[&str]) -> String {
        let assets: Vec<Value> = names
            .iter()
            .map(|n| json!({"name": n, "browser_download_url": format!("http://x/{n}")}))
            .collect();
        json!({"tag_name": "v1", "html_url": "http://x/p", "assets": assets}).to_string()
    }

    #[test]
    fn the_exe_is_the_aiconsole_exe_and_nothing_else() {
        let text = release_with(&[
            "notes-aiconsole.txt",
            "other.exe",
            "aiconsole.old.exe",
            "aiconsole.exe.sha256",
            "AIConsole.EXE",
        ]);
        let found = release_found(&text).unwrap();
        assert_eq!(found.exe_url, "http://x/AIConsole.EXE");
    }

    #[test]
    fn a_release_with_no_aiconsole_exe_is_not_offered() {
        for names in [
            vec!["other.exe"],
            vec!["aiconsole.old.exe"],
            vec!["aiconsole.zip", "aiconsole.exe.sha256"],
            vec![],
        ] {
            assert!(release_found(&release_with(&names)).is_none(), "{names:?}");
        }
    }

    #[test]
    fn the_hash_file_is_the_aiconsole_sha256_and_is_optional() {
        let text = release_with(&[
            "other.exe.sha256",
            "aiconsole.sha256",
            "aiconsole.exe",
            "aiconsole.exe.sha256",
        ]);
        let found = release_found(&text).unwrap();
        assert_eq!(
            found.sha_url.as_deref(),
            Some("http://x/aiconsole.exe.sha256")
        );

        let none = release_found(&release_with(&["aiconsole.exe", "other.exe.sha256"])).unwrap();
        assert_eq!(none.sha_url, None);
    }

    #[test]
    fn only_a_server_on_this_pc_can_replace_the_release_address() {
        assert_eq!(base_for(Some("http://127.0.0.1:9/")), "http://127.0.0.1:9");
        assert_eq!(base_for(Some("http://example.com")), BASE);
        assert_eq!(base_for(None), BASE);
    }
}
