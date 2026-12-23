// 8f. Pane and tab settings
//
// The "panes" section of aiconsole.json, as cmux has them in its configuration:
// {"panes": {"unfocusedOpacity": 0.6, "borderColor": "#30363d", "activeBorderColor": "#388bfd",
// "resizeStepPixels": 60, "focusOnFirstClick": true, "equalizeOnCreate": false,
// "hideTabCloseButton": false, "tabBar": "auto", "warnBeforeClosingTab": false}}.
// Anything left out keeps the default, which is how the window looked before these keys.

use serde_json::Value;

/// When a pane's top line shows its tabs as a strip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TabBar {
    /// Only while the pane has two tabs or more; one tab shows as the pane's name.
    Auto,
    /// Also for a pane with one tab.
    Always,
    /// Never: the top line names the shown tab, and the keys change tabs.
    Hidden,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaneSettings {
    /// How solid a pane without the keys is drawn: 1 is as bright as the others.
    pub unfocused_opacity: f32,
    pub border: Option<u32>,
    pub active_border: Option<u32>,
    /// How far Alt+Shift+arrow moves a divider. None is a twentieth of the split.
    pub resize_step_px: Option<f32>,
    /// Whether the click that gives a pane the keys also reaches its program.
    pub focus_on_first_click: bool,
    /// Every split shares its room equally after a new pane splits one.
    pub equalize_on_create: bool,
    pub hide_tab_close: bool,
    pub tab_bar: TabBar,
    /// Ask before closing any tab, not only one whose agent is working.
    pub warn_close_tab: bool,
}

impl PaneSettings {
    pub const DEFAULT: PaneSettings = PaneSettings {
        unfocused_opacity: 0.6,
        border: None,
        active_border: None,
        resize_step_px: None,
        focus_on_first_click: true,
        equalize_on_create: false,
        hide_tab_close: false,
        tab_bar: TabBar::Auto,
        warn_close_tab: false,
    };
}

impl Default for PaneSettings {
    fn default() -> Self {
        Self::DEFAULT
    }
}

fn color(value: &Value) -> Option<u32> {
    let text = value.as_str()?.trim().trim_start_matches('#');
    (text.len() == 6)
        .then(|| u32::from_str_radix(text, 16).ok())
        .flatten()
}

/// Read the section from the whole file. A value that is not right is reported and the
/// default stays.
pub fn parse(all: &Value, problems: &mut Vec<String>) -> PaneSettings {
    let mut settings = PaneSettings::DEFAULT;
    let Some(section) = all.get("panes").and_then(Value::as_object) else {
        return settings;
    };

    for (key, value) in section {
        let ok = match key.as_str() {
            "unfocusedOpacity" => value.as_f64().filter(|n| (0.0..=1.0).contains(n)).map(|n| {
                // Under 0.1 a pane would be unreadable.
                settings.unfocused_opacity = (n as f32).max(0.1);
            }),
            "borderColor" => color(value).map(|c| settings.border = Some(c)),
            "activeBorderColor" => color(value).map(|c| settings.active_border = Some(c)),
            "resizeStepPixels" => {
                let pixels = value.as_f64().filter(|n| (1.0..=2000.0).contains(n));
                pixels.map(|n| settings.resize_step_px = Some(n as f32))
            }
            "focusOnFirstClick" => value.as_bool().map(|b| settings.focus_on_first_click = b),
            "equalizeOnCreate" => value.as_bool().map(|b| settings.equalize_on_create = b),
            "hideTabCloseButton" => value.as_bool().map(|b| settings.hide_tab_close = b),
            "warnBeforeClosingTab" => value.as_bool().map(|b| settings.warn_close_tab = b),
            "tabBar" => {
                let bar = match value.as_str() {
                    Some("auto") => Some(TabBar::Auto),
                    Some("always") => Some(TabBar::Always),
                    Some("hidden") => Some(TabBar::Hidden),
                    _ => None,
                };
                bar.map(|bar| settings.tab_bar = bar)
            }
            other => {
                problems.push(format!("panes: {other} is not a setting"));
                continue;
            }
        };
        if ok.is_none() {
            problems.push(format!("panes: {key}: {value} is not a right value"));
        }
    }
    settings
}

/// How much of a split's room one press of the resize keys moves its divider, as a share.
/// `extent` is the split's width or height in pixels.
pub fn resize_share(step_px: Option<f32>, extent: f32, default: f32) -> f32 {
    match step_px {
        Some(pixels) if extent > 0. => (pixels / extent).clamp(0.01, 0.5),
        _ => default,
    }
}

/// The tabs closed lately, newest last, with the workspace each was in.
pub const CLOSED_TABS: usize = 20;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(all: Value) -> (PaneSettings, Vec<String>) {
        let mut problems = Vec::new();
        (parse(&all, &mut problems), problems)
    }

    #[test]
    fn nothing_set_keeps_the_old_look() {
        assert_eq!(read(json!({})), (PaneSettings::DEFAULT, vec![]));
        // The old dimming was a 0.4 shade, so 0.6 is what is left of the pane.
        assert_eq!(PaneSettings::DEFAULT.unfocused_opacity, 0.6);
    }

    #[test]
    fn every_key_is_read() {
        let (set, problems) = read(json!({"panes": {
            "unfocusedOpacity": 0.8, "borderColor": "#102030", "activeBorderColor": "ff0000",
            "resizeStepPixels": 40, "focusOnFirstClick": false, "equalizeOnCreate": true,
            "hideTabCloseButton": true, "tabBar": "hidden", "warnBeforeClosingTab": true,
        }}));
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(set.unfocused_opacity, 0.8);
        assert_eq!(
            (set.border, set.active_border),
            (Some(0x102030), Some(0xff0000))
        );
        assert_eq!(set.resize_step_px, Some(40.));
        assert!(!set.focus_on_first_click && set.equalize_on_create && set.warn_close_tab);
        assert!(set.hide_tab_close);
        assert_eq!(set.tab_bar, TabBar::Hidden);
    }

    #[test]
    fn a_wrong_value_is_reported_and_the_rest_still_load() {
        let (set, problems) = read(json!({"panes": {
            "unfocusedOpacity": 3, "borderColor": "blue", "tabBar": "sideways",
            "equalizeOnCreate": true, "nonsense": 1,
        }}));
        assert_eq!(problems.len(), 4, "{problems:?}");
        assert_eq!(set.unfocused_opacity, 0.6);
        assert_eq!(set.border, None);
        assert!(set.equalize_on_create);
    }

    #[test]
    fn a_resize_step_in_pixels_is_a_share_of_the_split() {
        assert_eq!(resize_share(Some(100.), 1000., 0.05), 0.1);
        assert_eq!(resize_share(None, 1000., 0.05), 0.05);
        // A tiny split never gives a step bigger than half of it.
        assert_eq!(resize_share(Some(100.), 50., 0.05), 0.5);
    }
}
