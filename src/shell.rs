// 22. The window shell: the tray icon and the hide-all key, more windows, full screen, the
// quit question, the aiconsole:// links, the installer's registry entries and the update
// check.
//
// Anything here that could reach the person's real session from the test rig (a tray icon,
// a global key, a registry write, a web request) is skipped while AICONSOLE_NO_TOASTS is
// set, like toasts are.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::time::Duration;

use async_channel::Sender;
use gpui::{App, Context, Div, Window, WindowHandle, div, prelude::*, rgb};
use serde_json::{Value, json};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{MOD_ALT, MOD_NOREPEAT, MOD_WIN, RegisterHotKey};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, AppendMenuW, CreatePopupMenu, CreateWindowExW,
    DefWindowProcW, DestroyMenu, DispatchMessageW, GetCursorPos, GetMessageW, IDI_APPLICATION,
    IsIconic, IsWindowVisible, LoadIconW, MF_STRING, MSG, PostMessageW, RegisterClassW,
    RegisterWindowMessageW, SW_HIDE, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_APP, WM_CONTEXTMENU, WM_HOTKEY, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP,
    WNDCLASSW,
};
use windows::core::{HSTRING, w};

use super::{
    AiConsole, BACKGROUND, TEXT, button, cli, config, defterm, mid_turn, note_settings,
    settings_folder, window_hwnd,
};

/// Whether this is the test rig (AICONSOLE_NO_TOASTS set).
pub fn on_rig() -> bool {
    std::env::var_os("AICONSOLE_NO_TOASTS").is_some()
}

// 22.1 Windows

/// How many windows this run has opened. A closed window's number is not used again, so
/// `focus-window 2` never lands on a newer window.
static OPENED: AtomicU32 = AtomicU32::new(0);

pub fn next_window_number() -> u32 {
    let number = OPENED.fetch_add(1, Ordering::Relaxed) + 1;
    FIRST
        .compare_exchange(0, number, Ordering::Relaxed, Ordering::Relaxed)
        .ok();
    number
}

/// Take the number a saved window had, so it keeps it and the next new window comes after.
pub fn claim_window_number(number: u32) {
    OPENED.fetch_max(number, Ordering::Relaxed);
    FIRST
        .compare_exchange(0, number, Ordering::Relaxed, Ordering::Relaxed)
        .ok();
}

/// The number of the first window this run opened.
static FIRST: AtomicU32 = AtomicU32::new(0);

pub fn is_first_window(number: u32) -> bool {
    FIRST.load(Ordering::Relaxed) == number
}

/// How many windows are open now, and whether the whole app is going away.
static LIVE: AtomicU32 = AtomicU32::new(0);
static QUITTING: AtomicBool = AtomicBool::new(false);

/// A window is up. Says whether it is the first of the run.
pub fn note_opened(number: u32) -> bool {
    LIVE.fetch_add(1, Ordering::Relaxed);
    is_first_window(number)
}

pub fn note_quitting() {
    QUITTING.store(true, Ordering::Relaxed);
}

/// A window is gone. True when it was closed on purpose with others still open, so its saved
/// session should go too: closing the last window, or quitting, keeps every session.
pub fn note_closed() -> bool {
    let left = LIVE.fetch_sub(1, Ordering::Relaxed).saturating_sub(1);
    left > 0 && !QUITTING.load(Ordering::Relaxed)
}

/// What closing a window or the app waits to hear.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Leaving {
    Window,
    App,
}

/// The question over the window while agents are mid-turn.
pub fn leave_question(leaving: Leaving, busy: usize) -> String {
    if busy == 0 {
        return match leaving {
            Leaving::Window => "Close this window?".to_string(),
            Leaving::App => "Quit AIConsole?".to_string(),
        };
    }
    let who = match busy {
        1 => "1 chat is still working".to_string(),
        n => format!("{n} chats are still working"),
    };
    match leaving {
        Leaving::Window => format!("{who}. Close this window anyway?"),
        Leaving::App => format!("{who}. Quit AIConsole anyway?"),
    }
}

/// Whether leaving needs an answer first: agents are mid-turn and the warning is on (the
/// same setting as the pane close warning).
pub fn needs_answer(busy: usize, warn: bool) -> bool {
    busy > 0 && warn
}

fn hwnd(raw: isize) -> HWND {
    HWND(raw as *mut std::ffi::c_void)
}

/// Put a window in front, also when it was hidden by the hide-all key or minimized.
pub fn bring_front(window: &Window) {
    let handle = hwnd(window_hwnd(window));
    unsafe {
        let how = if IsIconic(handle).as_bool() {
            SW_RESTORE
        } else {
            SW_SHOW
        };
        let _ = ShowWindow(handle, how);
    }
    window.activate_window();
}

/// Every open window of this app.
pub fn consoles(cx: &App) -> Vec<WindowHandle<AiConsole>> {
    cx.windows()
        .into_iter()
        .filter_map(|window| window.downcast::<AiConsole>())
        .collect()
}

/// The handle of each window's native window.
fn native_windows(cx: &mut App) -> Vec<isize> {
    let handles = consoles(cx);
    handles
        .iter()
        .filter_map(|h| h.update(cx, |_, window, _| window_hwnd(window)).ok())
        .collect()
}

/// The hide-all key hides while any window shows, and shows them all otherwise.
pub fn should_hide(visible: &[bool]) -> bool {
    visible.iter().any(|&shown| shown)
}

fn toggle_all(cx: &mut App) {
    let all = native_windows(cx);
    let visible: Vec<bool> = all
        .iter()
        .map(|&raw| unsafe { IsWindowVisible(hwnd(raw)).as_bool() })
        .collect();

    if should_hide(&visible) {
        for raw in all {
            let _ = unsafe { ShowWindow(hwnd(raw), SW_HIDE) };
        }
    } else {
        show_all(cx);
    }
}

/// Show every window again and put the first in front.
fn show_all(cx: &mut App) {
    for (n, handle) in consoles(cx).into_iter().enumerate() {
        let _ = handle.update(cx, |_, window, _| {
            let raw = hwnd(window_hwnd(window));
            let _ = unsafe { ShowWindow(raw, SW_SHOW) };
            if n == 0 {
                bring_front(window);
            }
        });
    }
}

/// How many chats are mid-turn across every window.
fn busy_everywhere(cx: &App) -> usize {
    consoles(cx)
        .iter()
        .filter_map(|h| h.read(cx).ok())
        .map(AiConsole::busy_chats)
        .sum()
}

/// Quit the app now: each window saves its session first, as closing a window does.
pub fn quit_app(cx: &mut App) {
    for handle in consoles(cx) {
        let _ = handle.update(cx, |console, window, _| console.save_session(window));
    }
    note_quitting();
    cx.quit();
}

/// Quit, asking first (in the first window) when agents are mid-turn.
pub fn request_quit(cx: &mut App) {
    let busy = busy_everywhere(cx);
    if !needs_answer(busy, note_settings().warn_close) {
        quit_app(cx);
        return;
    }

    show_all(cx);
    if let Some(first) = consoles(cx).first() {
        let _ = first.update(cx, |console, _, cx| {
            console.leaving = Some(Leaving::App);
            cx.notify();
        });
    }
}

/// Open another window of the app, with workspaces of its own.
pub fn open_window(cx: &mut App) {
    super::open_console_window(cx);
}

impl AiConsole {
    /// How many chats of this window are mid-turn.
    pub fn busy_chats(&self) -> usize {
        self.chats
            .iter()
            .filter(|chat| mid_turn(chat.status))
            .count()
    }

    /// The window's close button: true to close now. With agents mid-turn it asks first.
    pub fn may_close(&mut self) -> bool {
        let asks = needs_answer(self.busy_chats(), note_settings().warn_close)
            || crate::comforts::current().warn_window;
        if self.leave_ok || !asks {
            return true;
        }
        self.leaving = Some(Leaving::Window);
        false
    }

    /// Run something on this window after the current update is over (a window can't be
    /// reached from inside its own update).
    pub fn on_window(&self, cx: &mut Context<Self>, job: impl FnOnce(&mut Window) + 'static) {
        let handle = self.handle;
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, _| job(window));
        });
    }

    /// F11: the window in or out of full screen.
    pub fn toggle_fullscreen(&self, cx: &mut Context<Self>) {
        self.on_window(cx, |window| window.toggle_fullscreen());
    }

    /// Ctrl+Alt+N: another window.
    pub fn new_window(&self, cx: &mut Context<Self>) {
        cx.defer(open_window);
    }

    /// Ctrl+Shift+Q: quit the app, with the question when it is needed.
    pub fn quit(&self, cx: &mut Context<Self>) {
        cx.defer(request_quit);
    }

    /// While the leave question waits: Enter leaves, Escape stays. Other keys do nothing.
    pub fn leaving_key(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(leaving) = self.leaving else {
            return;
        };
        match key {
            "enter" => {
                self.leaving = None;
                self.leave_ok = true;
                let handle = self.handle;
                cx.defer(move |cx| match leaving {
                    Leaving::App => quit_app(cx),
                    Leaving::Window => {
                        let _ = handle.update(cx, |console, window, _| {
                            console.save_session(window);
                            window.remove_window();
                        });
                    }
                });
            }
            "escape" => self.leaving = None,
            _ => {}
        }
    }

    /// The question over the whole window while a leave waits for the answer.
    pub fn leaving_prompt(&self, cx: &mut Context<Self>) -> Option<Div> {
        let leaving = self.leaving?;
        let question = leave_question(leaving, self.window_or_app_busy(leaving, cx));

        let leave = button("leave-anyway", "Leave (Enter)")
            .text_color(rgb(super::CLOSE_HOVER))
            .on_click(cx.listener(|console, _, _, cx| {
                console.leaving_key("enter", cx);
                cx.stop_propagation();
                cx.notify();
            }));
        let stay = button("stay-open", "Stay (Esc)").on_click(cx.listener(|console, _, _, cx| {
            console.leaving_key("escape", cx);
            cx.stop_propagation();
            cx.notify();
        }));

        let card = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded_md()
            .border_1()
            .border_color(rgb(0xf5c542))
            .bg(rgb(0x161b22))
            .text_color(rgb(TEXT))
            .max_w_full()
            .child(question)
            .child(div().flex().flex_wrap().gap_2().child(leave).child(stay));

        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .p_2()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui::Hsla::from(rgb(BACKGROUND)).opacity(0.85))
                .child(card),
        )
    }

    /// The count the question names: this window's, or every window's when quitting.
    fn window_or_app_busy(&self, leaving: Leaving, cx: &Context<Self>) -> usize {
        match leaving {
            Leaving::Window => self.busy_chats(),
            Leaving::App => busy_everywhere(cx).max(self.busy_chats()),
        }
    }

    /// Ask GitHub once, a few seconds after the first window opens, whether a newer release
    /// is out (see 44, which also installs it). One small request per start. The rig skips it
    /// unless a server on this PC stands in for GitHub.
    pub fn watch_updates(&mut self, cx: &mut Context<Self>) {
        if (on_rig() && !super::updater::local_server()) || !update_check_on() {
            return;
        }
        self.check_for_update(cx);
    }

    /// The window methods of the command channel (see 14.1), and the links (see 22.4).
    pub fn window_method(
        &mut self,
        method: &str,
        params: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        match method {
            "window.info" => Ok(json!({
                "window": self.number,
                "workspaces": self.workspaces.len(),
                "chats": self.chats.len(),
                "busy": self.busy_chats(),
            })),
            "window.new" => {
                self.new_window(cx);
                Ok(json!({}))
            }
            "window.show" => {
                self.on_window(cx, bring_front_window);
                Ok(json!({}))
            }
            // Closing the only window ends the app, so a script has to say it means that.
            "window.close" => {
                if LIVE.load(Ordering::Relaxed) <= 1 && params["force"] != true {
                    let why = "this is the only window; closing it ends the app (use --force)";
                    return Err(why.into());
                }
                self.leave_ok = true;
                self.on_window(cx, |window| window.remove_window());
                Ok(json!({}))
            }
            "window.fullscreen" => {
                self.toggle_fullscreen(cx);
                Ok(json!({}))
            }
            "window.url" => {
                let url = params["url"].as_str().ok_or("missing param: url")?;
                self.open_link(url, cx)
            }
            _ => Err(format!("unknown method: {method}")),
        }
    }

    /// Do what an aiconsole:// link says. It comes from outside the app, so it is checked
    /// here: a folder must be a real local folder, and no link can run a command.
    pub fn open_link(&mut self, url: &str, cx: &mut Context<Self>) -> Result<Value, String> {
        match parse_url(url)? {
            UrlAction::Show => {}
            UrlAction::NewWindow => self.new_window(cx),
            UrlAction::Focus(id) => {
                if !self.chats.iter().any(|chat| chat.id == id) && self.web.get(id).is_none() {
                    return Err(format!("no chat {id}"));
                }
                self.focus_chat(id);
            }
            UrlAction::NewChat { folder, model } => {
                check_folder(&folder)?;
                let model = model.unwrap_or_else(|| URL_MODEL.to_string());
                let params = json!({ "folder": folder.display().to_string(), "model": model });
                self.chat_new(&params, cx)?;
            }
            UrlAction::Terminal(folder) => {
                check_folder(&folder)?;
                self.new_workspace_at(folder, cx);
            }
            UrlAction::Preview(file) => {
                check_file(&file)?;
                self.open_preview(&file, None)?;
            }
        }
        self.on_window(cx, bring_front_window);
        Ok(json!({}))
    }
}

fn bring_front_window(window: &mut Window) {
    bring_front(window);
}

impl Drop for AiConsole {
    /// A closed window leaves the list of windows the command line can reach.
    fn drop(&mut self) {
        cli::remove_window_port_file(&settings_folder(), self.number);
        let deliberate = note_closed();
        if deliberate && !separate() {
            let _ = std::fs::remove_file(super::session::session_file_for(self.number));
        }
        // The last window or a quit lets the background host keep every program (see 41).
        if !deliberate {
            super::host::leaving();
        }
    }
}

// 22.2 The tray icon and the hide-all key

/// What the tray icon and the hide-all key ask for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    ToggleAll,
    Show,
    NewChat,
    NewWindow,
    Quit,
}

/// The menu: its numbers (never 0, which means nothing was picked), words and events.
const MENU: [(usize, &str, Event); 4] = [
    (1, "Show AIConsole", Event::Show),
    (2, "New chat", Event::NewChat),
    (3, "New window", Event::NewWindow),
    (4, "Quit", Event::Quit),
];

fn menu_event(id: usize) -> Option<Event> {
    MENU.iter()
        .find(|(number, ..)| *number == id)
        .map(|(.., event)| *event)
}

/// The hide-all key: Win+Alt+H (H for hide). Win+Alt letters are mostly free (the Xbox Game
/// Bar uses G, R and a few more), Ctrl+Alt letters are AltGr on many keyboards, and Win+H
/// alone is dictation.
pub const HIDE_ALL_KEY: &str = "Win+Alt+H";
const HIDE_ALL_ID: i32 = 1;

const TRAY_MESSAGE: u32 = WM_APP + 1;

/// Where the tray window sends its events.
static EVENTS: Mutex<Option<Sender<Event>>> = Mutex::new(None);

/// The tray window's handle, for taking the icon away at the end.
static TRAY: AtomicIsize = AtomicIsize::new(0);

/// Start the tray icon and the hide-all key on a thread of their own. Not on the test rig,
/// where an icon or a key would reach the real session. Says whether it started.
pub fn start_tray(events: Sender<Event>) -> bool {
    start_tray_unless(on_rig(), events)
}

fn start_tray_unless(rig: bool, events: Sender<Event>) -> bool {
    if rig {
        return false;
    }
    if let Ok(mut slot) = EVENTS.lock() {
        *slot = Some(events);
    }
    std::thread::spawn(|| unsafe { tray_loop() });
    true
}

fn send(event: Event) {
    let sender = EVENTS.lock().ok().and_then(|slot| slot.clone());
    if let Some(sender) = sender {
        let _ = sender.try_send(event);
    }
}

/// The icon's identity for Shell_NotifyIconW.
fn icon_data(window: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: 1,
        ..Default::default()
    }
}

/// The number Windows gives the "TaskbarCreated" message. Explorer sends it to every top
/// level window each time it starts, and a restarted Explorer has lost every icon.
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

/// Put the icon in the tray. Done at start and again whenever Explorer restarts.
unsafe fn add_icon(window: HWND) {
    unsafe {
        let mut icon = icon_data(window);
        icon.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        icon.uCallbackMessage = TRAY_MESSAGE;
        icon.hIcon = LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
        let tip = format!("AIConsole ({HIDE_ALL_KEY} hides all)");
        let tip: Vec<u16> = tip.encode_utf16().collect();
        icon.szTip[..tip.len()].copy_from_slice(&tip);
        let _ = Shell_NotifyIconW(NIM_ADD, &icon);
    }
}

/// Whether `message` is the one Explorer sends when it starts. Before the number is known
/// (it is 0) nothing is.
fn is_taskbar_created(message: u32, registered: u32) -> bool {
    registered != 0 && message == registered
}

/// The tray window's own message loop.
unsafe fn tray_loop() {
    unsafe {
        let class = w!("AIConsoleTray");
        let wanted = WNDCLASSW {
            lpfnWndProc: Some(tray_proc),
            lpszClassName: class,
            ..Default::default()
        };
        if RegisterClassW(&wanted) == 0 {
            return;
        }
        let made = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("AIConsole tray"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            // A top level window that is never shown, not a message-only one: Explorer
            // tells only top level windows that it has restarted (see add_icon).
            None,
            None,
            None,
            None,
        );
        let Ok(window) = made else {
            return;
        };
        TRAY.store(window.0 as isize, Ordering::Relaxed);

        TASKBAR_CREATED.store(
            RegisterWindowMessageW(w!("TaskbarCreated")),
            Ordering::Relaxed,
        );
        add_icon(window);

        // Another program may already own the key; then the icon still works.
        let mods = MOD_WIN | MOD_ALT | MOD_NOREPEAT;
        let _ = RegisterHotKey(Some(window), HIDE_ALL_ID, mods, u32::from(b'H'));

        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

unsafe extern "system" fn tray_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if is_taskbar_created(message, TASKBAR_CREATED.load(Ordering::Relaxed)) {
        unsafe { add_icon(window) };
        return LRESULT(0);
    }
    match message {
        WM_HOTKEY => send(Event::ToggleAll),
        TRAY_MESSAGE => match lparam.0 as u32 & 0xffff {
            WM_LBUTTONUP => send(Event::Show),
            WM_RBUTTONUP | WM_CONTEXTMENU => unsafe { show_menu(window) },
            _ => {}
        },
        _ => return unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
    LRESULT(0)
}

/// The right-click menu, shown where the pointer is.
unsafe fn show_menu(window: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        for (number, words, _) in MENU {
            let _ = AppendMenuW(menu, MF_STRING, number, &HSTRING::from(words));
        }

        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        // Without this the menu stays up after a click elsewhere.
        let _ = SetForegroundWindow(window);
        let how = TPM_RETURNCMD | TPM_RIGHTBUTTON;
        let picked = TrackPopupMenu(menu, how, at.x, at.y, None, window, None);
        let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);

        if let Some(event) = menu_event(picked.0 as usize) {
            send(event);
        }
    }
}

/// Take the icon away as the app ends, so no ghost icon waits for the pointer.
pub fn stop_tray() {
    let raw = TRAY.swap(0, Ordering::Relaxed);
    if raw != 0 {
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &icon_data(hwnd(raw))) };
    }
}

/// Act on a tray or hide-all event, on the app's own thread.
pub fn handle(event: Event, cx: &mut App) {
    match event {
        Event::ToggleAll => toggle_all(cx),
        Event::Show => show_all(cx),
        Event::NewWindow => {
            show_all(cx);
            open_window(cx);
        }
        Event::NewChat => {
            show_all(cx);
            if let Some(first) = consoles(cx).first() {
                let _ = first.update(cx, |console, _, cx| {
                    console.pick_folder();
                    cx.notify();
                });
            }
        }
        Event::Quit => request_quit(cx),
    }
}

// 22.3 The window commands of the command line

/// The words that run on this side, with no single window to ask.
pub fn is_local(word: &str) -> bool {
    matches!(
        word,
        "list-windows"
            | "focus-window"
            | "install"
            | "uninstall"
            | "check-update"
            | "default-terminal"
            | "update"
    )
}

pub fn command(args: &[String]) -> i32 {
    let (mut out, mut err) = cli::outputs();
    let result = match args[0].as_str() {
        "list-windows" => list_windows(args.iter().any(|arg| arg == "--json")),
        "focus-window" => focus_window(window_word(&args[1..])),
        "install" => install(on_rig(), &exe_path()).and_then(|()| {
            let on_path = super::cmds::put_on_path(on_rig(), &settings_folder(), &exe_path())?;
            Ok(format!(
                "aiconsole:// links now open {}\n{on_path}",
                exe_path()
            ))
        }),
        "uninstall" => uninstall(on_rig()).and_then(|()| {
            super::cmds::take_off_path(on_rig(), &settings_folder())?;
            Ok("aiconsole:// links and the PATH entry removed".to_string())
        }),
        "check-update" => check_update_text(),
        "update" => super::updater::command_text(&args[1..]),
        "default-terminal" => {
            let word = args[1..]
                .iter()
                .map(String::as_str)
                .find(|word| !word.starts_with("--"));
            let json = args.iter().any(|arg| arg == "--json");
            defterm::command(on_rig(), &exe_path(), word, json)
        }
        other => Err(format!("unknown command: {other}")),
    };

    match result {
        Ok(text) => {
            let _ = std::io::Write::write_all(&mut out, format!("{text}\n").as_bytes());
            0
        }
        Err(message) => {
            let message = format!("aiconsole: {message}\n");
            let _ = std::io::Write::write_all(&mut err, message.as_bytes());
            1
        }
    }
}

/// The window number in `focus-window 2` or `focus-window --window 2`.
fn window_word(words: &[String]) -> Option<&str> {
    words
        .iter()
        .map(String::as_str)
        .find(|word| !word.starts_with("--"))
}

fn exe_path() -> String {
    std::env::current_exe()
        .map(|exe| exe.display().to_string())
        .unwrap_or_default()
}

/// One line per open window: its number, workspaces and chats. `AICONSOLE_WINDOW=N` makes
/// any other command act on window N.
fn list_windows(json: bool) -> Result<String, String> {
    let mut windows = cli::live_windows(&settings_folder());
    windows.sort_by_key(|window| window.number);
    if windows.is_empty() {
        return Err("AIConsole is not running".into());
    }

    let rows: Vec<Value> = windows
        .iter()
        .map(|window| {
            let info = cli::ask(window.port, &window.token, "window.info", &json!({}));
            let info = info.unwrap_or_default();
            json!({
                "window": window.number, "workspaces": info["workspaces"], "chats": info["chats"],
            })
        })
        .collect();
    Ok(windows_report(&rows, json))
}

/// The windows' rows as one line each, or with --json as the list itself.
fn windows_report(rows: &[Value], json: bool) -> String {
    if json {
        return Value::Array(rows.to_vec()).to_string();
    }
    let lines: Vec<String> = rows
        .iter()
        .map(|row| {
            let (number, spaces, chats) = (&row["window"], &row["workspaces"], &row["chats"]);
            format!("window {number}  {spaces} workspaces  {chats} chats")
        })
        .collect();
    lines.join("\n")
}

fn focus_window(number: Option<&str>) -> Result<String, String> {
    let number: u32 = number
        .and_then(|number| number.parse().ok())
        .ok_or("which window? give its number (see list-windows)")?;
    let windows = cli::live_windows(&settings_folder());
    let window = windows
        .iter()
        .find(|window| window.number == number)
        .ok_or_else(|| format!("window {number} is not open"))?;

    // This program was started by the person, so Windows lets it hand the right to come to
    // the front to the app.
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    cli::ask(window.port, &window.token, "window.show", &json!({}))?;
    Ok("ok".into())
}

// 22.4 The aiconsole:// links

/// The model a link without one starts. A link comes from outside, so it gets a middle
/// model, not the dearest.
const URL_MODEL: &str = "Sonnet";

/// What a link asks for.
#[derive(Debug, PartialEq)]
pub enum UrlAction {
    /// aiconsole://open or aiconsole://focus: bring the window up.
    Show,
    /// aiconsole://new-window
    NewWindow,
    /// aiconsole://focus?chat=3
    Focus(u64),
    /// aiconsole://new?folder=C%3A%5Cproject[&model=Opus]
    NewChat {
        folder: PathBuf,
        model: Option<String>,
    },
    /// aiconsole://terminal?folder=...: a workspace with a plain terminal in the folder (what
    /// Explorer's "Open AIConsole here" sends).
    Terminal(PathBuf),
    /// aiconsole://preview?file=...: the file in a preview pane ("Open with AIConsole").
    Preview(PathBuf),
}

pub fn is_url(word: &str) -> bool {
    word.get(..12)
        .is_some_and(|start| start.eq_ignore_ascii_case("aiconsole://"))
}

/// %20 and the like back to letters.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = bytes
            .get(at + 1..at + 3)
            .and_then(|pair| std::str::from_utf8(pair).ok());
        match (
            bytes[at],
            hex.and_then(|pair| u8::from_str_radix(pair, 16).ok()),
        ) {
            (b'%', Some(byte)) => {
                out.push(byte);
                at += 3;
            }
            (byte, _) => {
                out.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A link into what it asks for. Nothing here can name a command to run.
pub fn parse_url(url: &str) -> Result<UrlAction, String> {
    if !is_url(url) {
        return Err("not an aiconsole:// link".into());
    }
    let rest = &url[12..];
    let (verb, query) = rest.split_once('?').unwrap_or((rest, ""));
    let verb = verb.trim_matches('/').to_ascii_lowercase();

    let asked = |name: &str| {
        query.split('&').find_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            (key == name).then(|| percent_decode(value))
        })
    };

    match verb.as_str() {
        "" | "open" => Ok(UrlAction::Show),
        "new-window" => Ok(UrlAction::NewWindow),
        "focus" => match asked("chat") {
            Some(chat) => chat
                .trim()
                .parse()
                .map(UrlAction::Focus)
                .map_err(|_| "chat must be a number".to_string()),
            None => Ok(UrlAction::Show),
        },
        "new" => {
            let folder = asked("folder").ok_or("new needs ?folder=...")?;
            Ok(UrlAction::NewChat {
                folder: PathBuf::from(folder),
                model: asked("model"),
            })
        }
        "terminal" => Ok(UrlAction::Terminal(PathBuf::from(
            asked("folder").ok_or("terminal needs ?folder=...")?,
        ))),
        "preview" => Ok(UrlAction::Preview(PathBuf::from(
            asked("file").ok_or("preview needs ?file=...")?,
        ))),
        other => Err(format!("unknown link: {other}")),
    }
}

/// %-encode a path for a link: letters, digits and - _ . ~ stay, every other byte is %XX.
fn percent_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// What a path on the command line means, as the link that says it: a folder opens a terminal
/// there, a file opens its preview. Explorer's menu entries start the app this way. Only a
/// full path counts (it has a drive or a slash), so a mistyped command is still an error.
pub fn path_url(word: &str) -> Option<String> {
    // Explorer's "%V" on a drive root reads `C:"`: the backslash quoted the closing quote.
    let root;
    let word = match word.strip_suffix('"') {
        Some(drive) => {
            root = format!("{drive}\\");
            &root
        }
        None => word,
    };
    if is_network_path(word) {
        return None;
    }
    let path = Path::new(word);
    if !word.contains(['\\', '/', ':']) || !path.exists() {
        return None;
    }
    // A trailing slash goes, except on a bare drive ("C:\"), which needs it to be a folder.
    let whole = if word.len() > 3 {
        word.trim_end_matches(['\\', '/'])
    } else {
        word
    };
    let encoded = percent_encode(whole);
    Some(match path.is_dir() {
        true => format!("aiconsole://terminal?folder={encoded}"),
        false => format!("aiconsole://preview?file={encoded}"),
    })
}

/// Whether a path names another computer (\\server\share, or the same with forward slashes,
/// which Windows reads alike). Asking whether such a path exists makes Windows contact that
/// computer and send it the user's credentials, so nothing may look one up.
pub fn is_network_path(text: &str) -> bool {
    text.starts_with(r"\\") || text.starts_with("//")
}

/// A link may preview only a file that exists on this PC.
pub fn check_file(file: &Path) -> Result<(), String> {
    if is_network_path(&file.to_string_lossy()) || !file.is_file() {
        return Err(format!("no local file {}", file.display()));
    }
    Ok(())
}

/// A link may start a chat only in a folder that exists on this PC: a network path would
/// let a web page point Claude at a share.
pub fn check_folder(folder: &Path) -> Result<(), String> {
    let text = folder.to_string_lossy();
    if is_network_path(&text) {
        return Err("network folders are not opened from links".into());
    }
    if !folder.is_absolute() || !folder.is_dir() {
        return Err(format!("no folder {text}"));
    }
    Ok(())
}

/// A link was opened with no app running: it waits here until the first window is up.
static START_URL: Mutex<Option<String>> = Mutex::new(None);

pub fn take_start_url() -> Option<String> {
    START_URL.lock().ok().and_then(|mut slot| slot.take())
}

/// Hand a link to the app that is running. False means none is: the link is kept and the
/// caller starts the app, which then follows it.
pub fn send_url(url: &str) -> bool {
    if hand_over(url) {
        return true;
    }
    if let Ok(mut slot) = START_URL.lock() {
        *slot = Some(url.to_string());
    }
    false
}

// 22.3b One running copy

/// The word that makes a run a copy of its own, set as AICONSOLE_SEPARATE=1: it never hands
/// its start to a running app, and it neither reads nor writes the saved session.
pub const SEPARATE_WORD: &str = "AICONSOLE_SEPARATE";

pub fn separate() -> bool {
    std::env::var(SEPARATE_WORD).is_ok_and(|value| !value.is_empty() && value != "0")
}

/// The window of a running app to talk to, found only through the port files in `settings`.
/// The pane's own AICONSOLE_PORT is not looked at, so a test with a settings folder of its
/// own can never reach the app a person is using.
fn running_window(settings: &Path) -> Option<cli::Window> {
    cli::live_windows(settings).into_iter().next()
}

/// Ask the app that is already running to follow `url` (aiconsole://open just brings its
/// newest window forward) and say whether one answered. This run was started by the person,
/// so Windows lets that app take the front.
fn hand_over_to(settings: &Path, url: &str) -> bool {
    let Some(window) = running_window(settings) else {
        return false;
    };
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    let asked = cli::ask(
        window.port,
        &window.token,
        "window.url",
        &json!({ "url": url }),
    );
    if let Err(message) = &asked {
        eprintln!("aiconsole: {message}");
    }

    // Only a real answer counts: a stale port taken by another program must not end this run.
    asked.is_ok()
}

pub fn hand_over(url: &str) -> bool {
    hand_over_to(&settings_folder(), url)
}

/// A plain start of the app: when one is running, it comes forward and this run ends. A
/// copy started with AICONSOLE_SEPARATE=1 does not.
pub fn hand_over_start() -> bool {
    !separate() && hand_over("aiconsole://open")
}

// 22.5 The installer's registry entries

/// Where the links live in the user's own registry.
const LINKS_KEY: &str = r"Software\Classes\aiconsole";

/// The registry values that make aiconsole:// open this exe: key, value name, value.
pub fn link_entries(root: &str, exe: &str) -> Vec<(String, &'static str, String)> {
    vec![
        (root.to_string(), "", "URL:AIConsole".to_string()),
        (root.to_string(), "URL Protocol", String::new()),
        (
            format!(r"{root}\shell\open\command"),
            "",
            format!("\"{exe}\" \"%1\""),
        ),
    ]
}

/// Register the links and Explorer's menu entries for this user (no admin needed). Only an
/// explicit `aiconsole install` does this: never at start, never on the rig.
pub fn install(rig: bool, exe: &str) -> Result<(), String> {
    if rig {
        return Err("not while AICONSOLE_NO_TOASTS is set".into());
    }
    write_links(LINKS_KEY, exe)?;
    write_explorer(CLASSES, exe)
}

// 22.5b Explorer's menu: Open AIConsole here, Open with AIConsole

/// Where the user's own classes are.
const CLASSES: &str = r"Software\Classes";

/// The three places under `classes` that get an AIConsole entry: a right click on a folder,
/// on the empty part of a folder's window, and on any file.
const EXPLORER_PLACES: [(&str, &str, &str); 3] = [
    (r"Directory\shell\AIConsole", "Open AIConsole here", "%V"),
    (
        r"Directory\Background\shell\AIConsole",
        "Open AIConsole here",
        "%V",
    ),
    (r"*\shell\AIConsole", "Open with AIConsole", "%1"),
];

/// The registry values for those entries: key, value name, value. The command passes the
/// folder or file as the only argument, which `path_url` turns into a link.
pub fn explorer_entries(classes: &str, exe: &str) -> Vec<(String, &'static str, String)> {
    let mut all = Vec::new();
    for (place, words, what) in EXPLORER_PLACES {
        let key = format!(r"{classes}\{place}");
        all.push((key.clone(), "", words.to_string()));
        all.push((key.clone(), "Icon", format!("\"{exe}\",0")));
        all.push((
            format!(r"{key}\command"),
            "",
            format!("\"{exe}\" \"{what}\""),
        ));
    }
    all
}

fn write_explorer(classes: &str, exe: &str) -> Result<(), String> {
    for (key, name, value) in explorer_entries(classes, exe) {
        let made = windows_registry::CURRENT_USER
            .create(key)
            .map_err(|err| err.to_string())?;
        made.set_string(name, &value)
            .map_err(|err| err.to_string())?;
    }
    Ok(())
}

/// Take only AIConsole's own three keys away, never their parents (Directory and * are
/// Windows' own).
fn remove_explorer(classes: &str) {
    for (place, ..) in EXPLORER_PLACES {
        let _ = windows_registry::CURRENT_USER.remove_tree(format!(r"{classes}\{place}"));
    }
}

fn write_links(root: &str, exe: &str) -> Result<(), String> {
    for (key, name, value) in link_entries(root, exe) {
        let made = windows_registry::CURRENT_USER
            .create(key)
            .map_err(|err| err.to_string())?;
        made.set_string(name, &value)
            .map_err(|err| err.to_string())?;
    }
    Ok(())
}

pub fn uninstall(rig: bool) -> Result<(), String> {
    if rig {
        return Err("not while AICONSOLE_NO_TOASTS is set".into());
    }
    remove_explorer(CLASSES);
    windows_registry::CURRENT_USER
        .remove_tree(LINKS_KEY)
        .map_err(|err| err.to_string())
}

// 22.6 The update check

/// The newest release of the public repo.
const LATEST: &str =
    "https://api.github.com/repos/noahrohlinger40-commits/AIConsole/releases/latest";

/// The setting app.checkForUpdates in aiconsole.json: on unless it says false.
fn update_check_on() -> bool {
    let text = std::fs::read_to_string(super::settings_file()).unwrap_or_default();
    let all = config::read_json(&text).unwrap_or_default();
    all["app"]["checkForUpdates"].as_bool().unwrap_or(true)
}

/// "v1.2.3-beta" as (1, 2, 3). A missing part is 0.
fn version_of(text: &str) -> Option<(u64, u64, u64)> {
    let core = text.trim().trim_start_matches(['v', 'V']);
    let core = core.split(['-', '+']).next()?;
    let mut parts = core.split('.').map(|part| part.parse::<u64>().ok());
    let mut next = || parts.next().unwrap_or(Some(0));
    Some((next()?, next()?, next()?))
}

/// Whether a release tag is newer than the running version. A tag that isn't a version is
/// never newer.
pub fn newer(tag: &str, current: &str) -> bool {
    match (version_of(tag), version_of(current)) {
        (Some(tag), Some(current)) => tag > current,
        _ => false,
    }
}

/// The tag and page of a release, from GitHub's JSON.
pub fn release_of(text: &str) -> Option<(String, String)> {
    let release: Value = serde_json::from_str(text).ok()?;
    let tag = release["tag_name"].as_str()?.to_string();
    let page = release["html_url"].as_str()?.to_string();
    Some((tag, page))
}

/// One request to GitHub. A person starts it, or the window does a few seconds after it
/// opens (see watch_updates).
pub fn latest_release() -> Result<(String, String), String> {
    // Windows' own TLS (schannel): it is the one provider this build has.
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .build();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(8)))
        .tls_config(tls)
        .build()
        .into();
    let mut answer = agent
        .get(LATEST)
        .header("User-Agent", "AIConsole")
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|err| match err {
            ureq::Error::StatusCode(404) => "no release is published yet".to_string(),
            other => other.to_string(),
        })?;
    let text = answer
        .body_mut()
        .read_to_string()
        .map_err(|err| err.to_string())?;
    release_of(&text).ok_or_else(|| "GitHub's answer had no release".to_string())
}

pub fn check_update_text() -> Result<String, String> {
    let current = env!("CARGO_PKG_VERSION");
    let (tag, page) = latest_release()?;
    match newer(&tag, current) {
        true => Ok(format!(
            "AIConsole {tag} is out (this is {current}): {page}"
        )),
        false => Ok(format!("AIConsole {current} is the latest ({tag})")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hide_all_hides_while_any_window_shows() {
        assert!(should_hide(&[true, false]));
        assert!(should_hide(&[true]));
        assert!(!should_hide(&[false, false]));
        // No window at all: nothing to hide, so the key shows.
        assert!(!should_hide(&[]));
    }

    #[test]
    fn list_windows_prints_json_when_asked() {
        let rows = vec![json!({ "window": 1, "workspaces": 2, "chats": 3 })];
        assert_eq!(
            windows_report(&rows, false),
            "window 1  2 workspaces  3 chats"
        );

        let said = windows_report(&rows, true);
        assert_eq!(
            serde_json::from_str::<Value>(&said).unwrap(),
            Value::Array(rows)
        );
    }

    #[test]
    fn the_tray_and_the_key_stay_off_the_rig() {
        let (events, _heard) = async_channel::unbounded();
        assert!(!start_tray_unless(true, events));
        assert!(EVENTS.lock().unwrap().is_none());
    }

    #[test]
    fn registry_writes_stay_off_the_rig() {
        assert!(install(true, r"C:\x\aiconsole.exe").is_err());
        assert!(uninstall(true).is_err());
    }

    #[test]
    fn the_menu_has_the_four_things_cmux_has() {
        assert_eq!(menu_event(1), Some(Event::Show));
        assert_eq!(menu_event(2), Some(Event::NewChat));
        assert_eq!(menu_event(3), Some(Event::NewWindow));
        assert_eq!(menu_event(4), Some(Event::Quit));
        // 0 is what the menu answers when nothing was picked.
        assert_eq!(menu_event(0), None);
    }

    /// A folder of its own with one port file in it, and a stand-in for the app listening on
    /// that port: it keeps the first request line it hears and answers "ok".
    fn fake_app(name: &str) -> (PathBuf, std::sync::mpsc::Receiver<String>) {
        use std::io::{BufRead, BufReader, Write};

        let folder = std::env::temp_dir().join(format!("aic-single-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        cli::write_port_file(&folder, port, "secret", 2).unwrap();

        let (heard, request) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut line = String::new();
                let mut reader = BufReader::new(stream);
                if reader.read_line(&mut line).unwrap_or(0) > 0 {
                    let _ = writeln!(reader.get_mut(), r#"{{"ok":true,"result":{{}}}}"#);
                    let _ = heard.send(line);
                }
            }
        });
        (folder, request)
    }

    #[test]
    fn a_second_start_hands_over_to_the_running_app() {
        let (folder, request) = fake_app("hand");
        assert!(hand_over_to(&folder, "aiconsole://open"));

        let line = request.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(line.contains("window.url") && line.contains("aiconsole://open"));
        assert!(line.contains("secret"));
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_stranger_on_a_stale_port_is_not_a_hand_over() {
        // A port file left by a crash, its port now taken by some other program that
        // never answers: the start must go on and open its own window.
        let folder = std::env::temp_dir().join(format!("aic-single-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        cli::write_port_file(&folder, port, "secret", 1).unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                drop(stream)
            }
        });

        assert!(!hand_over_to(&folder, "aiconsole://open"));
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn with_no_app_running_nothing_is_handed_over() {
        let empty = std::env::temp_dir().join(format!("aic-single-none-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&empty);
        assert!(!hand_over_to(&empty, "aiconsole://open"));
    }

    #[test]
    fn a_separate_copy_is_asked_for_by_name() {
        // SAFETY: the only test that touches this name.
        unsafe {
            std::env::set_var(SEPARATE_WORD, "1");
            assert!(separate());
            std::env::set_var(SEPARATE_WORD, "0");
            assert!(!separate());
            std::env::remove_var(SEPARATE_WORD);
        }
        assert!(!separate());
    }

    #[test]
    fn only_the_registered_message_means_explorer_restarted() {
        assert!(is_taskbar_created(0xC123, 0xC123));
        assert!(!is_taskbar_created(0xC124, 0xC123));
        // Before the number is known, message 0 must not count.
        assert!(!is_taskbar_created(0, 0));
    }

    #[test]
    fn a_closed_window_loses_its_session_unless_it_was_the_last_or_the_app_quits() {
        // The only test that opens or closes windows, so the counts are its own.
        let before = LIVE.load(Ordering::Relaxed);
        note_opened(7);
        note_opened(8);
        assert!(note_closed(), "one of two windows closed: its session goes");
        assert!(
            !note_closed() || before > 0,
            "the last window closed: sessions stay"
        );

        note_opened(9);
        note_opened(10);
        note_quitting();
        assert!(!note_closed(), "while quitting every session stays");
        QUITTING.store(false, Ordering::Relaxed);
        note_closed();
    }

    #[test]
    fn window_numbers_count_up() {
        let first = next_window_number();
        assert_eq!(next_window_number(), first + 1);
    }

    #[test]
    fn the_question_names_who_is_working() {
        assert_eq!(
            leave_question(Leaving::Window, 1),
            "1 chat is still working. Close this window anyway?"
        );
        assert_eq!(
            leave_question(Leaving::App, 3),
            "3 chats are still working. Quit AIConsole anyway?"
        );
        assert!(needs_answer(2, true));
        assert!(!needs_answer(2, false));
        assert!(!needs_answer(0, true));
    }

    #[test]
    fn links_say_open_new_and_focus() {
        assert_eq!(parse_url("aiconsole://open"), Ok(UrlAction::Show));
        assert_eq!(parse_url("AIConsole://open/"), Ok(UrlAction::Show));
        assert_eq!(parse_url("aiconsole://focus"), Ok(UrlAction::Show));
        assert_eq!(
            parse_url("aiconsole://focus?chat=7"),
            Ok(UrlAction::Focus(7))
        );
        assert!(parse_url("aiconsole://focus?chat=x").is_err());
        assert_eq!(
            parse_url("aiconsole://new-window"),
            Ok(UrlAction::NewWindow)
        );

        let new = parse_url("aiconsole://new?folder=C%3A%5Cmy%20project&model=Opus");
        let want = UrlAction::NewChat {
            folder: PathBuf::from(r"C:\my project"),
            model: Some("Opus".into()),
        };
        assert_eq!(new, Ok(want));
        assert!(parse_url("aiconsole://new").is_err());
        assert!(parse_url("aiconsole://run?command=calc").is_err());
        assert!(parse_url("https://example.com").is_err());
    }

    #[test]
    fn a_link_cannot_name_a_command() {
        // A command param is ignored: the action has no place to hold it.
        let action = parse_url(r"aiconsole://new?folder=C%3A%5C&command=calc.exe").unwrap();
        assert_eq!(
            action,
            UrlAction::NewChat {
                folder: PathBuf::from(r"C:\"),
                model: None
            }
        );
    }

    #[test]
    fn a_link_opens_only_real_local_folders() {
        let here = std::env::temp_dir();
        assert!(check_folder(&here).is_ok());
        assert!(check_folder(&here.join("aic-no-such-folder-xyz")).is_err());
        assert!(check_folder(Path::new(r"\\server\share")).is_err());
        assert!(check_folder(Path::new("relative")).is_err());
    }

    #[test]
    fn percent_signs_that_are_not_codes_stay() {
        assert_eq!(percent_decode("a%20b"), "a b");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
        assert_eq!(percent_decode("%C3%A9"), "é");
    }

    #[test]
    fn the_registry_entries_open_the_exe_with_the_link() {
        let entries = link_entries(LINKS_KEY, r"C:\a b\aiconsole.exe");
        assert_eq!(entries.len(), 3);
        assert!(entries.iter().any(|(_, name, _)| *name == "URL Protocol"));
        let command = entries.last().unwrap();
        assert!(command.0.ends_with(r"shell\open\command"));
        assert_eq!(command.2, r#""C:\a b\aiconsole.exe" "%1""#);
        // Everything is under the user's own classes.
        assert!(
            entries
                .iter()
                .all(|(key, ..)| key.starts_with(r"Software\Classes\"))
        );
    }

    #[test]
    fn the_entries_reach_the_registry_and_go_again() {
        // A scratch key of its own, so the real aiconsole:// links are never touched.
        let root = format!(r"Software\AIConsoleTest-links-{}", std::process::id());
        write_links(&root, r"C:\x\aiconsole.exe").unwrap();

        let open = format!(r"{root}\shell\open\command");
        let key = windows_registry::CURRENT_USER.open(&open).unwrap();
        assert_eq!(key.get_string("").unwrap(), r#""C:\x\aiconsole.exe" "%1""#);

        windows_registry::CURRENT_USER.remove_tree(&root).unwrap();
        assert!(windows_registry::CURRENT_USER.open(&open).is_err());
    }

    #[test]
    fn explorer_entries_open_a_folder_or_a_file_with_the_exe() {
        let entries = explorer_entries(r"Software\Classes", r"C:\a b\aiconsole.exe");
        assert_eq!(entries.len(), 9);
        let commands: Vec<&str> = entries
            .iter()
            .filter(|(key, ..)| key.ends_with("command"))
            .map(|e| e.2.as_str())
            .collect();
        assert_eq!(commands[0], r#""C:\a b\aiconsole.exe" "%V""#);
        assert_eq!(commands[2], r#""C:\a b\aiconsole.exe" "%1""#);
        // Only AIConsole's own keys are named: never Directory or * themselves.
        assert!(
            entries
                .iter()
                .all(|(key, ..)| key.contains(r"\shell\AIConsole"))
        );
    }

    #[test]
    fn the_explorer_entries_reach_a_scratch_key_and_go_again() {
        // A top level scratch key of its own, so the real Classes keys are never touched.
        let root = format!(r"Software\AIConsoleTest-explorer-{}", std::process::id());
        write_explorer(&root, r"C:\x\aiconsole.exe").unwrap();

        let open = format!(r"{root}\Directory\shell\AIConsole\command");
        let key = windows_registry::CURRENT_USER.open(&open).unwrap();
        assert_eq!(key.get_string("").unwrap(), r#""C:\x\aiconsole.exe" "%V""#);
        let file = format!(r"{root}\*\shell\AIConsole");
        let key = windows_registry::CURRENT_USER.open(&file).unwrap();
        assert_eq!(key.get_string("").unwrap(), "Open with AIConsole");

        remove_explorer(&root);
        assert!(windows_registry::CURRENT_USER.open(&open).is_err());
        // What was not ours stays: the parent key is still there to remove by hand.
        windows_registry::CURRENT_USER.remove_tree(&root).unwrap();
    }

    #[test]
    fn a_folder_or_file_on_the_command_line_becomes_a_link() {
        let here = std::env::temp_dir();
        let folder = path_url(&here.display().to_string()).unwrap();
        assert!(
            folder.starts_with("aiconsole://terminal?folder=C%3A%5C"),
            "{folder}"
        );
        // The link reads back to the same folder.
        assert_eq!(parse_url(&folder), Ok(UrlAction::Terminal(here.clone())));

        let file = here.join(format!("aic path test {}.txt", std::process::id()));
        std::fs::write(&file, "x").unwrap();
        let link = path_url(&file.display().to_string()).unwrap();
        assert!(link.contains("preview?file=") && link.contains("%20"));
        assert_eq!(parse_url(&link), Ok(UrlAction::Preview(file.clone())));
        let _ = std::fs::remove_file(&file);

        // A mistyped command is not a path, and neither is a name that is only in this folder.
        assert!(path_url("frobnicate").is_none());
        assert!(path_url("Cargo.toml").is_none());
        assert!(path_url(r"C:\no\such\folder\xyz").is_none());
    }

    #[test]
    fn a_network_path_is_not_looked_up_by_a_link() {
        // This PC's admin share exists, so a lookup would say yes.
        for path in [
            r"\\localhost\C$\Windows\win.ini",
            "//localhost/C$/Windows/win.ini",
        ] {
            assert!(is_network_path(path));
            assert!(check_file(Path::new(path)).is_err(), "{path}");
            assert_eq!(path_url(path), None, "{path}");
        }
        assert!(!is_network_path(r"C:\Windows"));
        assert!(check_file(Path::new(r"C:\Windows\win.ini")).is_ok());
    }

    #[test]
    fn a_drive_root_from_explorers_menu_becomes_a_link() {
        // `"%V"` on C:\ reaches the program as C:" (the backslash quotes the quote).
        let link = path_url(r#"C:""#).unwrap();
        assert_eq!(
            parse_url(&link),
            Ok(UrlAction::Terminal(PathBuf::from(r"C:\")))
        );
    }

    #[test]
    fn newer_releases_compare_as_versions_not_words() {
        assert!(newer("v0.2.0", "0.1.0"));
        assert!(newer("1.0.0", "0.9.9"));
        assert!(newer("v0.10.0", "0.9.0"));
        assert!(!newer("v0.1.0", "0.1.0"));
        assert!(!newer("v0.0.9", "0.1.0"));
        assert!(newer("v0.2", "0.1.9"));
        assert!(!newer("nightly", "0.1.0"));
        assert!(!newer("v0.2.0-beta", "0.2.0"));
    }

    #[test]
    fn a_release_answer_gives_its_tag_and_page() {
        let text = r#"{"tag_name":"v0.2.0","html_url":"https://x.test/v0.2.0","draft":false}"#;
        let (tag, page) = release_of(text).unwrap();
        assert_eq!(tag, "v0.2.0");
        assert_eq!(page, "https://x.test/v0.2.0");
        assert!(release_of(r#"{"message":"Not Found"}"#).is_none());
        assert!(release_of("not json").is_none());
    }
}
