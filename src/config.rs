// 15. Config and font zoom
//
// The terminal's look comes from the user's Ghostty config, the way cmux reads it, plus an
// optional %APPDATA%\AIConsole\aiconsole.json (cmux's own settings file is cmux.json). The
// first Ghostty config that exists wins: %XDG_CONFIG_HOME%\ghostty\config, then
// %USERPROFILE%\.config\ghostty\config, then %APPDATA%\ghostty\config. Unknown keys are
// ignored; a bad value is logged and keeps the default. background-opacity and blur are
// skipped on purpose.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::SystemTime;

use ghostty_vt::Terminal;
use ghostty_vt::style::{Palette, RgbColor};
use ghostty_vt::terminal::CursorStyle;

/// The terminal font size at zoom 0, and how far Ctrl+= and Ctrl+- can take it.
const DEFAULT_FONT_SIZE: f32 = 14.;
const LEAST_FONT: f32 = 6.;
const MOST_FONT: f32 = 40.;

/// A row is this much taller than the letters: 18 px at the default 14.
const ROW_RATIO: f32 = 18. / 14.;

const DEFAULT_FAMILY: &str = "Cascadia Mono";

/// How the cursor is drawn. A bar is drawn as an underline: a row of text has no thin bar.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cursor {
    Block,
    Bar,
    Underline,
    Hollow,
}

/// Everything the terminal's look takes from the config. Colors are 0xRRGGBB.
#[derive(Clone, PartialEq, Debug)]
pub struct Config {
    pub family: Arc<str>,
    pub font_size: f32,
    pub fg: Option<u32>,
    pub bg: Option<u32>,
    pub cursor_color: Option<u32>,
    pub cursor: Cursor,
    pub select_bg: Option<u32>,
    pub select_fg: Option<u32>,
    /// Palette entries in the order the file gave them, so a later one wins.
    pub palette: Vec<(u8, u32)>,
    /// Bytes of scrollback each pane keeps.
    pub scrollback: Option<usize>,
    pub copy_on_select: bool,
    pub pad_x: f32,
    pub pad_y: f32,
    /// The theme file's name, found in a themes folder next to the config.
    pub theme: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            family: DEFAULT_FAMILY.into(),
            font_size: DEFAULT_FONT_SIZE,
            fg: None,
            bg: None,
            cursor_color: None,
            cursor: Cursor::Block,
            select_bg: None,
            select_fg: None,
            palette: Vec::new(),
            scrollback: None,
            copy_on_select: false,
            pad_x: 0.,
            pad_y: 0.,
            theme: None,
        }
    }
}

/// A color as Ghostty writes it: #rrggbb, rrggbb, #rgb or rgb.
pub(crate) fn parse_color(text: &str) -> Option<u32> {
    let digits = text.trim().trim_start_matches('#');
    if !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    match digits.len() {
        6 => u32::from_str_radix(digits, 16).ok(),
        3 => {
            let short = u32::from_str_radix(digits, 16).ok()?;
            let (r, g, b) = ((short >> 8) & 15, (short >> 4) & 15, short & 15);
            Some((r * 17) << 16 | (g * 17) << 8 | (b * 17))
        }
        _ => None,
    }
}

/// A JSON string holding a color, read the same way as `parse_color`.
pub(crate) fn json_color(value: &serde_json::Value) -> Option<u32> {
    parse_color(value.as_str()?)
}

/// Read the lines of a Ghostty config into `cfg`. Returns what was wrong, one line each.
pub fn parse_into(cfg: &mut Config, text: &str) -> Vec<String> {
    let mut problems = Vec::new();

    for line in text.lines() {
        let line = line.trim();
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if line.starts_with('#') {
            continue;
        }
        let (key, value) = (key.trim(), value.trim().trim_matches('"'));

        // An empty value means "back to the default" in Ghostty; the default is already here.
        if value.is_empty() {
            continue;
        }

        let ok = match key {
            "font-family" => {
                cfg.family = value.into();
                true
            }
            "font-size" => set_number(value, 4., 96., &mut cfg.font_size),
            "foreground" => set_color(value, &mut cfg.fg),
            "background" => set_color(value, &mut cfg.bg),
            "cursor-color" => set_color(value, &mut cfg.cursor_color),
            "selection-background" => set_color(value, &mut cfg.select_bg),
            "selection-foreground" => set_color(value, &mut cfg.select_fg),
            "palette" => value
                .split_once('=')
                .and_then(|(n, color)| Some((n.trim().parse::<u8>().ok()?, parse_color(color)?)))
                .map(|entry| cfg.palette.push(entry))
                .is_some(),
            "cursor-style" => {
                let style = match value {
                    "block" => Some(Cursor::Block),
                    "bar" => Some(Cursor::Bar),
                    "underline" => Some(Cursor::Underline),
                    "block_hollow" => Some(Cursor::Hollow),
                    _ => None,
                };
                style.map(|style| cfg.cursor = style).is_some()
            }
            "scrollback-limit" => value
                .parse::<usize>()
                .map(|bytes| cfg.scrollback = Some(bytes))
                .is_ok(),
            "copy-on-select" => match value {
                "true" | "clipboard" => {
                    cfg.copy_on_select = true;
                    true
                }
                "false" => {
                    cfg.copy_on_select = false;
                    true
                }
                _ => false,
            },
            // Ghostty also takes "left,right"; the first number is used for both sides.
            "window-padding-x" => set_number(first_of(value), 0., 200., &mut cfg.pad_x),
            "window-padding-y" => set_number(first_of(value), 0., 200., &mut cfg.pad_y),
            "theme" => {
                cfg.theme = Some(value.to_string());
                true
            }
            _ => true,
        };
        if !ok {
            problems.push(format!("bad value for {key}: {value}"));
        }
    }
    problems
}

fn first_of(value: &str) -> &str {
    value.split(',').next().unwrap_or(value).trim()
}

fn set_number(value: &str, least: f32, most: f32, into: &mut f32) -> bool {
    match value.parse::<f32>() {
        Ok(number) if (least..=most).contains(&number) => {
            *into = number;
            true
        }
        _ => false,
    }
}

fn set_color(value: &str, into: &mut Option<u32>) -> bool {
    parse_color(value)
        .map(|color| *into = Some(color))
        .is_some()
}

/// aiconsole.json read the way cmux reads its own file: // comment lines and trailing
/// commas are allowed. Every reader of the file goes through this.
pub fn read_json(text: &str) -> Result<serde_json::Value, String> {
    // A // comment runs to the end of its line, whether it has the line to itself or follows
    // a value. Slashes inside a string are not one (a link).
    let mut clean = String::new();
    let (mut quoted, mut escaped, mut comment) = (false, false, false);
    let mut last = ' ';
    for c in text.chars() {
        if comment {
            if c == '\n' {
                comment = false;
                clean.push(c);
            }
            continue;
        }
        if !quoted && c == '/' && last == '/' {
            clean.pop();
            comment = true;
            last = ' ';
            continue;
        }
        match (quoted, escaped, c) {
            (true, true, _) => escaped = false,
            (true, false, '\\') => escaped = true,
            (_, false, '"') => quoted = !quoted,
            _ => {}
        }
        clean.push(c);
        last = c;
    }

    // A comma before a closing bracket is allowed in cmux's file, not in JSON.
    let chars: Vec<char> = clean.chars().collect();
    let clean: String = chars
        .iter()
        .enumerate()
        .filter(|&(at, &c)| {
            let next = chars[at + 1..].iter().find(|c| !c.is_whitespace());
            !(c == ',' && matches!(next, Some('}' | ']')))
        })
        .map(|(_, &c)| c)
        .collect();

    serde_json::from_str(&clean).map_err(|err| err.to_string())
}

/// The `terminal` section of aiconsole.json as Ghostty config lines. Values may be text,
/// numbers or true/false; a list gives one line per entry (the palette).
pub fn json_lines(text: &str) -> Result<String, String> {
    let json = read_json(text)?;
    let Some(section) = json.get("terminal").and_then(|section| section.as_object()) else {
        return Ok(String::new());
    };

    let mut lines = String::new();
    for (key, value) in section {
        let values = match value {
            serde_json::Value::Array(list) => list.iter().collect(),
            single => vec![single],
        };
        for value in values {
            let text = match value {
                serde_json::Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            lines.push_str(&format!("{key} = {text}\n"));
        }
    }
    Ok(lines)
}

/// The Ghostty config that is used: the first of the three places that has a file.
pub fn ghostty_config_path() -> Option<PathBuf> {
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let places = [
        var("XDG_CONFIG_HOME").map(|dir| dir.join("ghostty").join("config")),
        var("USERPROFILE").map(|dir| dir.join(".config").join("ghostty").join("config")),
        var("APPDATA").map(|dir| dir.join("ghostty").join("config")),
    ];
    places.into_iter().flatten().find(|path| path.is_file())
}

fn json_path() -> Option<PathBuf> {
    let app_data = std::env::var_os("APPDATA")?;
    Some(
        PathBuf::from(app_data)
            .join("AIConsole")
            .join("aiconsole.json"),
    )
}

/// The two files' modified times, to see whether either changed.
pub fn stamp() -> Vec<Option<SystemTime>> {
    let paths = [ghostty_config_path(), json_path()];
    let time = |path: &Option<PathBuf>| path.as_ref()?.metadata().ok()?.modified().ok();
    paths.iter().map(time).collect()
}

/// Build a config from config text. A theme is read first, so the config's own lines win.
pub fn from_text(text: &str, themes: Option<&Path>) -> (Config, Vec<String>) {
    let mut probe = Config::default();
    parse_into(&mut probe, text);

    let mut cfg = Config::default();
    let mut problems = Vec::new();
    if let (Some(name), Some(folder)) = (&probe.theme, themes) {
        match std::fs::read_to_string(folder.join(name)) {
            Ok(theme) => problems.extend(parse_into(&mut cfg, &theme)),
            Err(_) => problems.push(format!("no theme file named {name}")),
        }
    }
    problems.extend(parse_into(&mut cfg, text));
    (cfg, problems)
}

/// Read the files and build the config. Problems are logged to stderr and the rest still loads.
pub fn load() -> Config {
    let path = ghostty_config_path();
    let mut text = path
        .as_ref()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_default();

    if let Some(json) = json_path().and_then(|path| std::fs::read_to_string(path).ok()) {
        match json_lines(&json) {
            Ok(lines) => text.push_str(&format!("\n{lines}")),
            Err(err) => eprintln!("aiconsole.json: {err}"),
        }
    }

    let (cfg, problems) = from_text(&text, Some(&crate::cmds::themes_folder()));
    for problem in problems {
        eprintln!("config: {problem}");
    }
    cfg
}

// The config in use and the zoom of the workspace on screen. Everything that draws or
// measures the terminal asks here, so a reload or a zoom reaches every pane at once.
static LIVE: RwLock<Option<Arc<Config>>> = RwLock::new(None);
static ZOOM: AtomicU32 = AtomicU32::new(0);

pub fn set(cfg: Config) {
    *LIVE.write().unwrap() = Some(Arc::new(cfg));
}

pub fn now() -> Arc<Config> {
    if let Some(cfg) = LIVE.read().unwrap().as_ref() {
        return cfg.clone();
    }
    static DEFAULT: OnceLock<Arc<Config>> = OnceLock::new();
    DEFAULT.get_or_init(|| Arc::new(Config::default())).clone()
}

pub fn set_zoom(points: f32) {
    ZOOM.store(points.to_bits(), Ordering::Relaxed);
}

/// The font size on screen: the config's size plus the workspace's zoom.
pub fn font_size() -> f32 {
    let zoom = f32::from_bits(ZOOM.load(Ordering::Relaxed));
    (base_size() + zoom).clamp(LEAST_FONT, MOST_FONT)
}

/// The config's size with the global magnification of the appearance section (see 30).
pub fn base_size() -> f32 {
    now().font_size * crate::comforts::current().font_scale
}

pub fn row_height() -> f32 {
    (font_size() * ROW_RATIO).round()
}

pub fn text_color() -> u32 {
    now()
        .fg
        .unwrap_or_else(|| crate::settings::remap(crate::TEXT))
}

pub fn background() -> u32 {
    now()
        .bg
        .unwrap_or_else(|| crate::settings::remap(crate::BACKGROUND))
}

/// The zoom after Ctrl+=, Ctrl+- (a step of 1 point) or Ctrl+0 (`None`), kept inside the limits.
pub fn zoom_step(base: f32, zoom: f32, step: Option<f32>) -> f32 {
    match step {
        None => 0.,
        Some(step) => (base + zoom + step).clamp(LEAST_FONT, MOST_FONT) - base,
    }
}

/// Give a terminal the config's colors, cursor and scrollback size.
pub fn apply(terminal: &mut Terminal, cfg: &Config) {
    let color = |c: u32| RgbColor {
        r: (c >> 16) as u8,
        g: (c >> 8) as u8,
        b: c as u8,
    };

    let mut palette = Palette::default();
    for &(index, c) in &cfg.palette {
        palette.0[usize::from(index)] = color(c);
    }
    let style = match cfg.cursor {
        Cursor::Block => CursorStyle::Block,
        Cursor::Bar => CursorStyle::Bar,
        Cursor::Underline => CursorStyle::Underline,
        Cursor::Hollow => CursorStyle::BlockHollow,
    };

    let _ = terminal.set_default_color_palette(Some(palette));
    let _ = terminal.set_default_fg_color(cfg.fg.map(color));
    let _ = terminal.set_default_bg_color(cfg.bg.map(color));
    let _ = terminal.set_default_cursor_color(cfg.cursor_color.map(color));
    let _ = terminal.set_default_cursor_style(Some(style));
    if let Some(bytes) = cfg.scrollback {
        let _ = terminal.set_scrollback_max_bytes(Some(bytes));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_color_reads_long_and_short_hex() {
        use serde_json::json;
        assert_eq!(json_color(&json!("#1a2b3c")), Some(0x1a2b3c));
        assert_eq!(json_color(&json!(" 1a2b3c ")), Some(0x1a2b3c));
        assert_eq!(json_color(&json!("#fa0")), Some(0xffaa00));
        assert_eq!(json_color(&json!("#12345")), None);
        assert_eq!(json_color(&json!(5)), None);
    }

    #[test]
    fn reads_the_supported_keys() {
        let text = "\
# a comment
font-family = \"JetBrains Mono\"
font-size = 18
foreground = #c0caf5
background = 1a1b26
palette = 1=#ff0000
palette = 4 = #0000ff
cursor-color = #fff
cursor-style = underline
selection-background = #33467c
selection-foreground = #c0caf5
scrollback-limit = 5000000
copy-on-select = clipboard
window-padding-x = 6,8
window-padding-y = 4
background-opacity = 0.5
some-unknown-key = whatever
";
        let mut cfg = Config::default();
        let problems = parse_into(&mut cfg, text);

        assert_eq!(problems, Vec::<String>::new());
        assert_eq!(&*cfg.family, "JetBrains Mono");
        assert_eq!(cfg.font_size, 18.);
        assert_eq!(cfg.fg, Some(0xc0caf5));
        assert_eq!(cfg.bg, Some(0x1a1b26));
        assert_eq!(cfg.palette, [(1, 0xff0000), (4, 0x0000ff)]);
        assert_eq!(cfg.cursor_color, Some(0xffffff));
        assert_eq!(cfg.cursor, Cursor::Underline);
        assert_eq!(cfg.select_bg, Some(0x33467c));
        assert_eq!(cfg.select_fg, Some(0xc0caf5));
        assert_eq!(cfg.scrollback, Some(5_000_000));
        assert!(cfg.copy_on_select);
        assert_eq!((cfg.pad_x, cfg.pad_y), (6., 4.));
    }

    #[test]
    fn a_bad_value_is_reported_and_keeps_the_default() {
        let text = "font-size = huge\nbackground = #zzz\npalette = 300=#fff\ncursor-style = wavy\n";
        let mut cfg = Config::default();
        let problems = parse_into(&mut cfg, text);

        assert_eq!(problems.len(), 4, "{problems:?}");
        assert_eq!(cfg, Config::default());
    }

    #[test]
    fn a_theme_sits_under_the_config() {
        let folder = std::env::temp_dir().join(format!("aic-themes-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let theme = "background = #101010\nforeground = #eeeeee\n";
        std::fs::write(folder.join("night"), theme).unwrap();

        let (cfg, problems) = from_text("theme = night\nforeground = #ffffff\n", Some(&folder));
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(cfg.bg, Some(0x101010));
        assert_eq!(
            cfg.fg,
            Some(0xffffff),
            "the config's own line beats the theme"
        );

        let (_, problems) = from_text("theme = missing\n", Some(&folder));
        assert_eq!(problems.len(), 1);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn the_json_file_becomes_config_lines() {
        let json = "{\n  // a comment\n  \"schemaVersion\": 1,\n  \"terminal\": {\n    \"font-size\": 16,\n\
                    \"palette\": [\"0=#000000\", \"1=#ff0000\",],\n  },\n}\n";
        let lines = json_lines(json).unwrap();

        let mut cfg = Config::default();
        assert!(parse_into(&mut cfg, &lines).is_empty());
        assert_eq!(cfg.font_size, 16.);
        assert_eq!(cfg.palette, [(0, 0), (1, 0xff0000)]);
    }

    #[test]
    fn zoom_stays_between_its_limits() {
        // 14 points is the default: it can grow to 40 and shrink to 6, and 0 resets.
        let mut zoom = 0.;
        for _ in 0..100 {
            zoom = zoom_step(14., zoom, Some(1.));
        }
        assert_eq!(14. + zoom, MOST_FONT);

        for _ in 0..100 {
            zoom = zoom_step(14., zoom, Some(-1.));
        }
        assert_eq!(14. + zoom, LEAST_FONT);
        assert_eq!(zoom_step(14., zoom, None), 0.);
    }
}

#[cfg(test)]
mod json_tests {
    use super::read_json;

    #[test]
    fn comments_may_follow_a_value_and_links_are_not_comments() {
        let text = "// top\n{\n  \"a\": 1, // after\n  \"url\": \"http://x.y/z\", // c\n  \"q\": \"say \\\"//\\\"\",\n}\n";
        let all = read_json(text).unwrap();
        assert_eq!(all["a"], 1);
        assert_eq!(all["url"], "http://x.y/z");
        assert_eq!(all["q"], "say \"//\"");
    }
}

// Property tests (proptest).
#[cfg(test)]
mod props {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn config_text_never_panics(text in "\\PC{0,400}") {
            let _ = from_text(&text, None);
            let _ = json_lines(&text);
            let _ = read_json(&text);
        }

        #[test]
        fn config_lines_with_real_keys_and_junk_values_never_panic(
            key in prop::sample::select(vec![
                "font-size", "background", "foreground", "cursor-color", "theme", "palette",
                "scrollback-limit", "font-family", "cursor-style", "window-padding-x",
            ]),
            value in "\\PC{0,40}",
        ) {
            let _ = from_text(&format!("{key} = {value}\n{key}={value}"), None);
        }

        #[test]
        fn colors_never_panic(text in "\\PC{0,20}") {
            let _ = parse_color(&text);
        }

        #[test]
        fn zoom_stays_within_the_font_limits(
            base in 6f32..40., zoom in -50f32..50., step in prop::option::of(-10f32..10.),
        ) {
            let out = zoom_step(base, zoom, step);
            if step.is_some() {
                prop_assert!(base + out >= LEAST_FONT - 1e-3 && base + out <= MOST_FONT + 1e-3);
            } else {
                prop_assert_eq!(out, 0.);
            }
        }
    }
}
