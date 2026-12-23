// 20b. Browser settings, history and imports
//
// The "browser" section of aiconsole.json, with cmux's names (its docs, configuration):
// {"browser": {"defaultSearchEngine": "duckduckgo", "customSearchEngineURLTemplate": "https://x/?q={query}",
// "defaultZoomLevel": 1.0, "hostsToOpenInEmbeddedBrowser": [], "urlsToAlwaysOpenExternally": [],
// "urlAllowlist": [], "openTerminalLinksInBrowser": true, "proxy": "socks5://127.0.0.1:1080",
// "routeThroughSshHost": true}}.
// Anything left out keeps the default, which is how the browser acted before these keys.
//
// Also here: the address history that suggests addresses while one is typed, and the readers
// for what can be imported from other browsers (cookies and bookmarks files).

use std::path::Path;

use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq)]
pub struct BrowserSettings {
    /// Where words typed in the address bar are searched: a web address with `{query}` in it.
    pub search: String,
    /// How big a page opens, 1 is 100%.
    pub zoom: f64,
    /// Hosts whose terminal links open in the browser pane even with the switch below off.
    pub embedded: Vec<String>,
    /// Addresses that always open in the system browser.
    pub external: Vec<String>,
    /// When not empty, the only addresses a browser pane opens.
    pub allowlist: Vec<String>,
    /// Whether Ctrl+click on a terminal link opens the browser pane (cmux's default) or the
    /// system browser.
    pub terminal_links: bool,
    /// A proxy for every page, like "socks5://127.0.0.1:1080" or "http://host:3128".
    pub proxy: Option<String>,
    /// A browser pane in an SSH workspace reaches the web through that host.
    pub via_ssh: bool,
}

pub const GOOGLE: &str = "https://www.google.com/search?q={query}";

impl BrowserSettings {
    pub const fn new() -> Self {
        Self {
            search: String::new(),
            zoom: 1.0,
            embedded: Vec::new(),
            external: Vec::new(),
            allowlist: Vec::new(),
            terminal_links: true,
            proxy: None,
            via_ssh: true,
        }
    }

    /// The address to search `words` at.
    pub fn search_url(&self, words: &str) -> String {
        let template = if self.search.is_empty() {
            GOOGLE
        } else {
            &self.search
        };
        let query = encode(words);
        if template.contains("{query}") {
            template.replace("{query}", &query)
        } else if template.contains("%s") {
            template.replace("%s", &query)
        } else {
            // cmux appends q= when the template has no place for the words.
            let join = if template.contains('?') { '&' } else { '?' };
            format!("{template}{join}q={query}")
        }
    }

    /// Whether a browser pane may open `url`. With no allowlist, every address.
    pub fn allows(&self, url: &str) -> bool {
        self.allowlist.is_empty()
            || url.starts_with("about:")
            || self.allowlist.iter().any(|r| rule_matches(r, url))
    }

    /// Whether `url` always opens in the system browser.
    pub fn is_external(&self, url: &str) -> bool {
        self.external.iter().any(|rule| rule_matches(rule, url))
    }

    /// Whether Ctrl+click on a terminal link opens the browser pane.
    pub fn link_opens_here(&self, url: &str) -> bool {
        if self.is_external(url) {
            return false;
        }
        self.terminal_links || self.embedded.iter().any(|rule| rule_matches(rule, url))
    }
}

impl Default for BrowserSettings {
    fn default() -> Self {
        Self::new()
    }
}

/// cmux's search engines, by the names its setting takes.
const ENGINES: &[(&str, &str)] = &[
    ("google", GOOGLE),
    ("duckduckgo", "https://duckduckgo.com/?q={query}"),
    ("bing", "https://www.bing.com/search?q={query}"),
    ("kagi", "https://kagi.com/search?q={query}"),
    ("startpage", "https://www.startpage.com/do/search?q={query}"),
    ("brave", "https://search.brave.com/search?q={query}"),
    ("perplexity", "https://www.perplexity.ai/search?q={query}"),
    ("exa", "https://exa.ai/search?q={query}"),
    ("yahoo", "https://search.yahoo.com/search?p={query}"),
    ("ecosia", "https://www.ecosia.org/search?q={query}"),
    ("qwant", "https://www.qwant.com/?q={query}"),
    ("mojeek", "https://www.mojeek.com/search?q={query}"),
    (
        "wikipedia",
        "https://en.wikipedia.org/w/index.php?search={query}",
    ),
    ("github", "https://github.com/search?q={query}"),
    ("baidu", "https://www.baidu.com/s?wd={query}"),
    ("yandex", "https://yandex.com/search/?text={query}"),
];

fn strings(value: &Value) -> Option<Vec<String>> {
    let list = value.as_array()?;
    list.iter()
        .map(|item| {
            item.as_str()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .collect()
}

/// Read the section from the whole file. A value that is not right is reported and the
/// default stays.
pub fn parse(all: &Value, problems: &mut Vec<String>) -> BrowserSettings {
    let mut set = BrowserSettings::new();
    let Some(section) = all.get("browser").and_then(Value::as_object) else {
        return set;
    };

    let mut engine = "google".to_string();
    let mut custom = None;
    for (key, value) in section {
        let ok = match key.as_str() {
            "defaultSearchEngine" => value
                .as_str()
                .map(|name| engine = name.to_ascii_lowercase()),
            "customSearchEngineName" => value.as_str().map(|_| ()),
            "customSearchEngineURLTemplate" => {
                let ok = value
                    .as_str()
                    .filter(|t| t.starts_with("http://") || t.starts_with("https://"));
                ok.map(|template| custom = Some(template.to_string()))
            }
            "defaultZoomLevel" => {
                let n = value.as_f64().filter(|n| (0.25..=5.0).contains(n));
                n.map(|n| set.zoom = n)
            }
            "hostsToOpenInEmbeddedBrowser" => strings(value).map(|l| set.embedded = l),
            "urlsToAlwaysOpenExternally" => strings(value).map(|l| set.external = l),
            "urlAllowlist" => strings(value).map(|l| set.allowlist = l),
            "openTerminalLinksInBrowser" => value.as_bool().map(|b| set.terminal_links = b),
            "routeThroughSshHost" => value.as_bool().map(|b| set.via_ssh = b),
            "proxy" => {
                let ok = value.as_str().filter(|p| proxy_is_fine(p));
                ok.map(|proxy| set.proxy = Some(proxy.to_string()))
            }
            other => {
                problems.push(format!("browser: {other} is not a setting"));
                continue;
            }
        };
        if ok.is_none() {
            problems.push(format!("browser: {key}: {value} is not a right value"));
        }
    }

    match engine.as_str() {
        "custom" => match custom {
            Some(template) => set.search = template,
            None => {
                problems.push("browser: custom search needs customSearchEngineURLTemplate".into())
            }
        },
        name => match ENGINES.iter().find(|(known, _)| *known == name) {
            Some((_, template)) => set.search = (*template).to_string(),
            None => problems.push(format!(
                "browser: defaultSearchEngine: {name} is not a search engine"
            )),
        },
    }
    set
}

/// A proxy goes into the page engine's command line, so it is held to a plain address.
fn proxy_is_fine(proxy: &str) -> bool {
    let schemes = ["http://", "https://", "socks5://", "socks4://"];
    let rest = schemes.iter().find_map(|scheme| proxy.strip_prefix(scheme));
    rest.is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || ".-:[]_".contains(c))
    })
}

/// Percent-encode words for an address, a space as a plus.
fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.trim().bytes() {
        match byte {
            b' ' => out.push('+'),
            b if b.is_ascii_alphanumeric() || b"-._~".contains(&b) => out.push(b as char),
            b => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

// 20b.1 Which addresses a rule means

/// The host of an address, lower case, without port or sign-in part. None when it has none.
pub fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    // WebView2 reads a backslash as a slash, so it ends the authority too.
    let authority = rest.split(['/', '\\', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?;
    let host = if let Some(end) = authority.find(']') {
        &authority[..=end]
    } else {
        authority.split(':').next()?
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// Whether `text` fits `pattern`, where `*` stands for any run of letters.
fn glob(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    let Some((first, rest)) = parts.split_first() else {
        return false;
    };
    let Some(mut left) = text.strip_prefix(first) else {
        return false;
    };
    let Some((last, middle)) = rest.split_last() else {
        return left.is_empty();
    };
    for part in middle {
        let Some(at) = left.find(part) else {
            return false;
        };
        left = &left[at + part.len()..];
    }
    left.ends_with(last)
}

/// A rule is a host ("example.com", "*.example.com", "localhost") or an address with a
/// scheme or path ("https://example.com/docs/*"). `*` stands for any run of letters.
pub fn rule_matches(rule: &str, url: &str) -> bool {
    let (rule, url) = (rule.to_ascii_lowercase(), url.trim().to_ascii_lowercase());
    if rule.contains("://") || rule.contains('/') {
        // An address rule matches from its start, and to the end of a part of the address:
        // "https://example.com" is not "https://example.com.evil.net" or "...com@evil.com".
        if glob(&rule, &url) || rule.ends_with('/') {
            return glob(&format!("{rule}*"), &url);
        }
        return ['/', '?', '#', ':']
            .iter()
            .any(|end| glob(&format!("{rule}{end}*"), &url));
    }
    host_of(&url).is_some_and(|host| glob(&rule, &host))
}

// 20b.2 Address history

const KEPT: usize = 3000;

#[derive(Clone, Debug, PartialEq)]
pub struct Visit {
    pub url: String,
    pub title: String,
    pub visits: u32,
}

/// The history file: one line per address, "url TAB title TAB visits".
pub fn load_history(file: &Path) -> Vec<Visit> {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    text.lines().filter_map(parse_visit).collect()
}

fn parse_visit(line: &str) -> Option<Visit> {
    let mut parts = line.splitn(3, '\t');
    let url = parts
        .next()
        .filter(|url| crate::browser::is_web_address(url))?
        .to_string();
    let title = parts.next().unwrap_or_default().to_string();
    let visits = parts
        .next()
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or(1);
    Some(Visit { url, title, visits })
}

pub fn save_history(file: &Path, history: &[Visit]) {
    let lines: Vec<String> = history
        .iter()
        .map(|v| format!("{}\t{}\t{}", v.url, v.title, v.visits))
        .collect();
    let _ = std::fs::write(file, lines.join("\n"));
}

/// Count a visit: a known address moves to the end (newest), a new one is added. The oldest
/// go once there are more than the most kept.
pub fn visit(history: &mut Vec<Visit>, url: &str, title: &str, more: u32) {
    if !crate::browser::is_web_address(url) || url.starts_with("about:") || url.contains('\t') {
        return;
    }
    let title: String = title.chars().filter(|c| !c.is_control()).collect();
    let mut entry = match history.iter().position(|v| v.url == url) {
        Some(at) => history.remove(at),
        None => Visit {
            url: url.to_string(),
            title: String::new(),
            visits: 0,
        },
    };
    entry.visits += more;
    if !title.is_empty() {
        entry.title = title;
    }
    history.push(entry);
    if history.len() > KEPT {
        history.remove(0);
    }
}

/// The address to suggest for what is typed: the most visited one whose address, without its
/// scheme and "www.", starts with the words; else the most visited that holds them. None
/// when nothing fits or too little is typed.
pub fn suggest(history: &[Visit], typed: &str) -> Option<String> {
    let typed = typed.trim().to_ascii_lowercase();
    if typed.len() < 2 || typed.contains(char::is_whitespace) {
        return None;
    }
    let bare = |url: &str| {
        let lower = url.to_ascii_lowercase();
        let rest = lower
            .split_once("://")
            .map_or(lower.as_str(), |(_, rest)| rest)
            .to_string();
        rest.strip_prefix("www.")
            .map(str::to_string)
            .unwrap_or(rest)
    };
    let best = |fits: &dyn Fn(&str) -> bool| {
        let found = history.iter().filter(|v| fits(&bare(&v.url)));
        found.max_by_key(|v| v.visits).map(|v| v.url.clone())
    };
    best(&|url| url.starts_with(&typed)).or_else(|| best(&|url| url.contains(&typed)))
}

// 20b.3 Imports

/// One cookie, as DevTools' Network.setCookies takes it.
#[derive(Debug, PartialEq)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    /// Seconds since 1970; None for a cookie that ends with the session.
    pub expires: Option<f64>,
}

impl Cookie {
    pub fn to_json(&self) -> Value {
        let mut cookie = json!({
            "name": self.name, "value": self.value, "domain": self.domain, "path": self.path,
            "secure": self.secure, "httpOnly": self.http_only,
        });
        if let Some(expires) = self.expires {
            cookie["expires"] = json!(expires);
        }
        cookie
    }
}

/// Cookies from a file another browser or tool wrote: Netscape's cookies.txt (what the
/// "cookies.txt" extensions and curl write) or a JSON list like the cookie extensions export
/// (name, value, domain, path, secure, httpOnly, expirationDate). A line that is not a cookie
/// is skipped; the second number says how many.
pub fn parse_cookies(text: &str) -> (Vec<Cookie>, usize) {
    if text.trim_start().starts_with('[') {
        return parse_cookies_json(text);
    }

    let (mut cookies, mut skipped) = (Vec::new(), 0);
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        let (line, http_only) = match line.strip_prefix("#HttpOnly_") {
            Some(rest) => (rest, true),
            None => (line, false),
        };
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        let [domain, _, path, secure, expires, name, value] = fields[..] else {
            skipped += 1;
            continue;
        };
        if name.is_empty() || domain.is_empty() {
            skipped += 1;
            continue;
        }
        let expires = expires.parse::<f64>().ok().filter(|&e| e > 0.0);
        cookies.push(Cookie {
            name: name.into(),
            value: value.into(),
            domain: domain.into(),
            path: if path.is_empty() {
                "/".into()
            } else {
                path.into()
            },
            secure: secure.eq_ignore_ascii_case("true"),
            http_only,
            expires,
        });
    }
    (cookies, skipped)
}

fn parse_cookies_json(text: &str) -> (Vec<Cookie>, usize) {
    let list: Vec<Value> = serde_json::from_str(text).unwrap_or_default();
    let (mut cookies, mut skipped) = (Vec::new(), 0);
    for item in &list {
        let text = |key: &str| item[key].as_str().map(str::to_string);
        let (Some(name), Some(value), Some(domain)) = (text("name"), text("value"), text("domain"))
        else {
            skipped += 1;
            continue;
        };
        let expires = item["expirationDate"]
            .as_f64()
            .or(item["expires"].as_f64())
            .filter(|&e| e > 0.0);
        cookies.push(Cookie {
            name,
            value,
            domain,
            path: text("path").unwrap_or_else(|| "/".into()),
            secure: item["secure"].as_bool().unwrap_or(false),
            http_only: item["httpOnly"].as_bool().unwrap_or(false),
            expires,
        });
    }
    (cookies, skipped)
}

/// Addresses from a bookmarks file: the HTML every browser exports (links with HREF), Chrome
/// and Edge's own "Bookmarks" file (JSON), or a plain list of addresses, one a line. Each
/// comes with its title. Only web addresses are kept.
pub fn parse_bookmarks(text: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let trimmed = text.trim_start();

    if trimmed.starts_with('{') {
        let all: Value = serde_json::from_str(text).unwrap_or_default();
        fn walk(node: &Value, found: &mut Vec<(String, String)>) {
            if let Some(url) = node["url"].as_str() {
                found.push((
                    url.to_string(),
                    node["name"].as_str().unwrap_or_default().to_string(),
                ));
            }
            for child in node["children"].as_array().into_iter().flatten() {
                walk(child, found);
            }
        }
        for root in all["roots"]
            .as_object()
            .into_iter()
            .flat_map(|roots| roots.values())
        {
            walk(root, &mut found);
        }
    } else if trimmed.starts_with('<') || text.to_ascii_lowercase().contains("href=") {
        let lower = text.to_ascii_lowercase();
        let mut from = 0;
        while let Some(at) = lower[from..].find("<a ") {
            let start = from + at;
            let Some(close) = lower[start..].find("</a>") else {
                break;
            };
            let tag = &text[start..start + close];
            let tag_lower = &lower[start..start + close];
            from = start + close + 4;

            let Some(href) = tag_lower.find("href=\"") else {
                continue;
            };
            let url_start = href + 6;
            let Some(url_end) = tag[url_start..].find('"') else {
                continue;
            };
            let url = &tag[url_start..url_start + url_end];
            let title = tag[url_start + url_end..]
                .split_once('>')
                .map_or("", |(_, title)| title);
            found.push((unescape(url), unescape(title)));
        }
    } else {
        for line in text.lines() {
            found.push((line.trim().to_string(), String::new()));
        }
    }
    found.retain(|(url, _)| crate::browser::is_web_address(url) && !url.starts_with("about:"));
    found
}

fn unescape(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(all: Value) -> (BrowserSettings, Vec<String>) {
        let mut problems = Vec::new();
        (parse(&all, &mut problems), problems)
    }

    #[test]
    fn nothing_set_keeps_the_old_browser() {
        let (set, problems) = read(json!({}));
        assert!(problems.is_empty());
        assert_eq!(set, BrowserSettings::new());
        assert_eq!(
            set.search_url("two words"),
            "https://www.google.com/search?q=two+words"
        );
        assert!(set.allows("https://anything.example/") && set.link_opens_here("http://a.b"));
    }

    #[test]
    fn every_key_is_read() {
        let (set, problems) = read(json!({"browser": {
            "defaultSearchEngine": "duckduckgo", "defaultZoomLevel": 1.5,
            "hostsToOpenInEmbeddedBrowser": ["docs.rs"], "urlsToAlwaysOpenExternally": ["*.bank.com"],
            "urlAllowlist": ["localhost", "*.example.com"], "openTerminalLinksInBrowser": false,
            "proxy": "socks5://127.0.0.1:1080", "routeThroughSshHost": false,
        }}));
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(set.search_url("a b"), "https://duckduckgo.com/?q=a+b");
        assert_eq!(set.zoom, 1.5);
        assert_eq!(set.proxy.as_deref(), Some("socks5://127.0.0.1:1080"));
        assert!(!set.terminal_links && !set.via_ssh);
    }

    #[test]
    fn a_wrong_value_is_reported_and_the_rest_still_load() {
        let (set, problems) = read(json!({"browser": {
            "defaultSearchEngine": "nowhere", "defaultZoomLevel": 9, "proxy": "socks5://a b; --x",
            "urlAllowlist": ["ok.com"], "nonsense": 1,
        }}));
        assert_eq!(problems.len(), 4, "{problems:?}");
        assert_eq!(set.zoom, 1.0);
        assert_eq!(set.proxy, None);
        assert_eq!(set.allowlist, ["ok.com"]);
    }

    #[test]
    fn a_custom_engine_takes_either_mark_or_gets_q_added() {
        let custom = |template: &str| {
            let all = json!({"browser": {"defaultSearchEngine": "custom",
                "customSearchEngineURLTemplate": template}});
            read(all).0.search_url("a&b c")
        };
        assert_eq!(
            custom("https://s.example/?q={query}"),
            "https://s.example/?q=a%26b+c"
        );
        assert_eq!(
            custom("https://s.example/find/%s"),
            "https://s.example/find/a%26b+c"
        );
        assert_eq!(
            custom("https://s.example/s"),
            "https://s.example/s?q=a%26b+c"
        );
        assert_eq!(
            custom("https://s.example/s?lang=en"),
            "https://s.example/s?lang=en&q=a%26b+c"
        );
        let (_, problems) = read(json!({"browser": {"defaultSearchEngine": "custom"}}));
        assert_eq!(problems.len(), 1);
    }

    #[test]
    fn rules_match_hosts_and_addresses() {
        assert!(rule_matches("example.com", "https://example.com/a?b=1"));
        assert!(rule_matches(
            "EXAMPLE.com",
            "https://user@example.com:8443/a"
        ));
        assert!(!rule_matches("example.com", "https://sub.example.com/"));
        assert!(!rule_matches("example.com", "https://evil.com/example.com"));
        assert!(rule_matches("*.example.com", "https://a.b.example.com/"));
        assert!(!rule_matches("*.example.com", "https://example.com/"));
        assert!(rule_matches("localhost", "http://localhost:3000/x"));
        assert!(rule_matches("[::1]", "http://[::1]:8080/"));
        assert!(rule_matches(
            "https://example.com/docs",
            "https://example.com/docs/page"
        ));
        assert!(!rule_matches(
            "https://example.com/docs",
            "https://example.com/other"
        ));
        assert!(rule_matches("*://example.com/*", "http://example.com/x"));
    }

    #[test]
    fn an_address_rule_ends_at_a_part_of_the_address() {
        let rule = "https://example.com";
        for ok in [
            "https://example.com",
            "https://example.com/x",
            "https://example.com:8443/",
            "https://example.com?q=1",
            "https://example.com#top",
        ] {
            assert!(rule_matches(rule, ok), "{ok}");
        }
        for bad in [
            "https://example.com@evil.com/",
            "https://example.com.evil.net/x",
            "https://example.comevil.net/",
        ] {
            assert!(!rule_matches(rule, bad), "{bad}");
        }
        assert!(!rule_matches(
            "https://example.com/docs",
            "https://example.com/docs2"
        ));
    }

    #[test]
    fn a_backslash_ends_the_host_as_webview2_reads_it() {
        let url = r"https://evil.com\@example.com/";
        assert_eq!(host_of(url).as_deref(), Some("evil.com"));
        assert!(!rule_matches("example.com", url));
    }

    #[test]
    fn the_allowlist_and_the_external_rules_decide() {
        let set = BrowserSettings {
            allowlist: vec!["localhost".into(), "*.example.com".into()],
            external: vec!["pay.example.com".into()],
            terminal_links: false,
            embedded: vec!["docs.rs".into()],
            ..BrowserSettings::new()
        };
        assert!(set.allows("http://localhost:3000/") && set.allows("https://a.example.com/"));
        assert!(set.allows("about:blank"));
        assert!(!set.allows("https://other.org/"));
        assert!(set.is_external("https://pay.example.com/x"));
        // Terminal links stay out of the pane unless the host is listed, and external wins.
        assert!(!set.link_opens_here("https://other.org/"));
        assert!(set.link_opens_here("https://docs.rs/serde"));
        let both = BrowserSettings {
            embedded: vec!["pay.example.com".into()],
            ..set
        };
        assert!(!both.link_opens_here("https://pay.example.com/"));
    }

    #[test]
    fn history_counts_visits_and_suggests() {
        let mut history = Vec::new();
        visit(&mut history, "https://www.rust-lang.org/", "Rust", 1);
        visit(&mut history, "https://docs.rs/serde", "serde", 1);
        visit(&mut history, "https://docs.rs/serde", "serde docs", 1);
        visit(&mut history, "javascript:alert(1)", "bad", 1);
        visit(&mut history, "about:blank", "", 1);
        assert_eq!(history.len(), 2);
        assert_eq!(
            history[1],
            Visit {
                url: "https://docs.rs/serde".into(),
                title: "serde docs".into(),
                visits: 2
            }
        );

        assert_eq!(
            suggest(&history, "rust-l").as_deref(),
            Some("https://www.rust-lang.org/")
        );
        assert_eq!(
            suggest(&history, "docs").as_deref(),
            Some("https://docs.rs/serde")
        );
        assert_eq!(
            suggest(&history, "serde").as_deref(),
            Some("https://docs.rs/serde")
        );
        assert_eq!(suggest(&history, "d"), None);
        assert_eq!(suggest(&history, "nothing here"), None);

        let file = std::env::temp_dir().join("aic-history-test.tsv");
        save_history(&file, &history);
        assert_eq!(load_history(&file), history);
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn netscape_and_json_cookies_are_read() {
        let text = "# Netscape HTTP Cookie File\n\
            .example.com\tTRUE\t/\tTRUE\t1893456000\tsid\tabc\n\
            #HttpOnly_.example.com\tTRUE\t/app\tFALSE\t0\ttoken\txyz\n\
            broken line\n";
        let (cookies, skipped) = parse_cookies(text);
        assert_eq!(skipped, 1);
        assert_eq!(cookies.len(), 2);
        assert_eq!(
            (cookies[0].secure, cookies[0].http_only, cookies[0].expires),
            (true, false, Some(1893456000.0))
        );
        assert_eq!(
            (
                cookies[1].http_only,
                cookies[1].expires,
                cookies[1].path.as_str()
            ),
            (true, None, "/app")
        );

        let json = r#"[{"name":"a","value":"b","domain":"x.org","expirationDate":1893456000.5,"secure":true},
            {"name":"half"}]"#;
        let (cookies, skipped) = parse_cookies(json);
        assert_eq!((cookies.len(), skipped), (1, 1));
        assert_eq!(cookies[0].to_json()["expires"], json!(1893456000.5));
    }

    #[test]
    fn bookmarks_come_from_html_json_or_a_list() {
        let html = r#"<DL><DT><A HREF="https://a.example/x?y=1&amp;z=2" ADD_DATE="1">A &amp; B</A>
            <DT><A HREF="javascript:void(0)">no</A><DT><a href="http://b.example/">b</a></DL>"#;
        let found = parse_bookmarks(html);
        assert_eq!(
            found,
            [
                (
                    "https://a.example/x?y=1&z=2".to_string(),
                    "A & B".to_string()
                ),
                ("http://b.example/".to_string(), "b".to_string()),
            ]
        );

        let chrome = r#"{"roots":{"bookmark_bar":{"children":[
            {"name":"One","url":"https://one.example/"},
            {"name":"Folder","children":[{"name":"Two","url":"https://two.example/"}]}]}}}"#;
        assert_eq!(parse_bookmarks(chrome).len(), 2);
        assert_eq!(parse_bookmarks("https://x.example/\nnot a link\n").len(), 1);
    }
}
