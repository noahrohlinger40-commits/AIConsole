// 23. Default terminal
//
// Windows 11 can hand a console program that starts on its own (cmd or a script opened from
// Explorer, Win+R) to another terminal, not only to its own console window. The console host
// reads HKCU\Console\%%Startup: DelegationConsole names the console server that takes over
// (Windows Terminal's OpenConsole, which brings the COM proxy that moves the pipe handles
// between programs) and DelegationTerminal names the program that shows it. The console host
// makes that program's COM class and calls ITerminalHandoff3::EstablishPtyHandoff with the
// pipes of the console. The interface is from Microsoft's own source,
// microsoft/terminal, src/host/proxy/ITerminalHandoff.idl, and an exe that is not packaged
// can do all of it: the class is a plain LocalServer32 entry in the user's own registry.
//
// `aiconsole default-terminal on|off|status` is the only thing that writes the registry,
// never at start, never on the test rig. `on` keeps what was there and `off` puts it back.
// Windows Terminal must be installed, because DelegationConsole is its console server.
//
// 23.1 the registry, 23.2 the pane the console arrives in, 23.3 the COM class, 23.4 tests.

#![allow(non_snake_case, clippy::too_many_arguments, unused_imports)]

use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle, RawHandle};
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_channel::{Receiver, Sender};
use gpui::Context;
use portable_pty::{ChildKiller, MasterPty, PtySize};
use windows_registry::Key;

use crate::{
    AiConsole, COLS, Hidden, LiveChat, MAX_CHATS, ROWS, Ring, distinct_name, home_folder, shell,
};

// 23.1 The registry

/// AIConsole's own handoff class. Never change it: Windows keeps it in the registry.
const TERMINAL_CLSID: &str = "{6A1C0D3E-84B2-4F57-9E21-5B7D0C93A4F8}";

/// Windows Terminal's console server (OpenConsole), which hands consoles to terminals.
const CONSOLE_CLSID: &str = "{2EACA947-7F5F-4CFA-BA87-8F7FBEEFBE69}";

/// "Let Windows decide": what the Windows settings write when nothing is picked.
const UNDECIDED: &str = "{00000000-0000-0000-0000-000000000000}";

/// The first Windows 11 build whose console host delegates (22H2).
const FIRST_BUILD: u32 = 22621;

const STARTUP: &str = r"Console\%%Startup";

/// Where `on` keeps the two values it replaces, so `off` can put them back.
const KEPT: &str = r"Software\AIConsole\DefaultTerminal";

/// What `on` keeps, and the registry value each is put back to.
const VALUES: [(&str, &str); 2] = [
    ("Console", "DelegationConsole"),
    ("Terminal", "DelegationTerminal"),
];

fn class_path() -> String {
    format!(r"Software\Classes\CLSID\{TERMINAL_CLSID}")
}

/// Who gets the consoles that start on their own.
#[derive(Debug, PartialEq)]
pub enum State {
    /// Nothing is set, so Windows decides.
    Windows,
    Ours,
    /// Another terminal's class.
    Other(String),
}

/// Read who is the default terminal, under `base` (the real one is HKEY_CURRENT_USER; the
/// tests pass a scratch key).
pub fn state(base: &Key) -> State {
    let value = base
        .open(STARTUP)
        .and_then(|key| key.get_string("DelegationTerminal"));
    match value {
        Ok(value) if value.eq_ignore_ascii_case(TERMINAL_CLSID) => State::Ours,
        Ok(value) if !value.is_empty() && value != UNDECIDED => State::Other(value),
        _ => State::Windows,
    }
}

/// Make AIConsole the default terminal. What was there before is kept.
pub fn turn_on(base: &Key, exe: &str) -> Result<(), String> {
    let failed = |err: windows::core::Error| err.to_string();
    let startup = base.create(STARTUP).map_err(failed)?;

    if state(base) != State::Ours {
        let kept = base.create(KEPT).map_err(failed)?;
        for (name, value) in VALUES {
            let _ = kept.remove_value(name);
            if let Ok(old) = startup.get_string(value) {
                kept.set_string(name, old).map_err(failed)?;
            }
        }
    }

    // COM starts `exe -Embedding` when a console arrives and the app is not running.
    let class = base.create(class_path()).map_err(failed)?;
    class.set_string("", "AIConsole").map_err(failed)?;
    let server = class.create("LocalServer32").map_err(failed)?;
    server
        .set_string("", format!("\"{exe}\" -Embedding"))
        .map_err(failed)?;

    startup
        .set_string("DelegationConsole", CONSOLE_CLSID)
        .map_err(failed)?;
    startup
        .set_string("DelegationTerminal", TERMINAL_CLSID)
        .map_err(failed)?;
    Ok(())
}

/// Give the choice back: the two values are what `on` kept (or gone, if there were none).
/// When another terminal took over since, its values are left alone.
pub fn turn_off(base: &Key) -> Result<(), String> {
    if state(base) == State::Ours {
        let startup = base.create(STARTUP).map_err(|err| err.to_string())?;
        let kept = base.open(KEPT);
        for (name, value) in VALUES {
            match kept
                .as_ref()
                .ok()
                .and_then(|kept| kept.get_string(name).ok())
            {
                Some(old) => startup
                    .set_string(value, old)
                    .map_err(|err| err.to_string())?,
                None => {
                    let _ = startup.remove_value(value);
                }
            }
        }
    }
    let _ = base.remove_tree(class_path());
    let _ = base.remove_tree(KEPT);
    Ok(())
}

/// Whether this Windows can delegate consoles at all.
fn windows_can_delegate() -> bool {
    let key = windows_registry::LOCAL_MACHINE.open(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let build = key.and_then(|key| key.get_string("CurrentBuildNumber"));
    build
        .ok()
        .and_then(|build| build.trim().parse::<u32>().ok())
        .is_some_and(|b| b >= FIRST_BUILD)
}

/// Windows Terminal puts wt.exe in the user's WindowsApps folder; its console server is
/// what DelegationConsole names.
fn windows_terminal_installed() -> bool {
    std::env::var_os("LOCALAPPDATA").is_some_and(|folder| {
        Path::new(&folder)
            .join(r"Microsoft\WindowsApps\wt.exe")
            .exists()
    })
}

/// Who the default terminal is, in words, or with --json as {"state": ours|windows|other}.
fn status_text(state: &State, json: bool) -> String {
    if json {
        let (name, class) = match state {
            State::Ours => ("ours", None),
            State::Windows => ("windows", None),
            State::Other(class) => ("other", Some(class)),
        };
        return serde_json::json!({ "state": name, "class": class }).to_string();
    }
    match state {
        State::Ours => "AIConsole is the default terminal".into(),
        State::Windows => "Windows decides which terminal opens (AIConsole is not set)".into(),
        State::Other(class) => format!("another terminal is the default ({class})"),
    }
}

/// `aiconsole default-terminal on|off|status`.
pub fn command(rig: bool, exe: &str, word: Option<&str>, json: bool) -> Result<String, String> {
    let base = windows_registry::CURRENT_USER;
    match word {
        Some("status") | None => Ok(status_text(&state(base), json)),
        Some("on" | "off") if rig => Err("not while AICONSOLE_NO_TOASTS is set".into()),
        Some("on") => {
            if !windows_can_delegate() {
                return Err("this Windows cannot hand consoles to another terminal \
                            (it needs Windows 11 22H2)"
                    .into());
            }
            if !windows_terminal_installed() {
                return Err("install Windows Terminal first (winget install \
                            Microsoft.WindowsTerminal): its console server does the handing \
                            over"
                    .into());
            }
            turn_on(base, exe)?;
            Ok(
                "AIConsole is now the default terminal. Start AIConsole once; a console program \
                opened from Explorer or Win+R then opens as a pane. `aiconsole default-terminal \
                off` puts back what was there."
                    .into(),
            )
        }
        Some("off") => {
            turn_off(base)?;
            Ok("the default terminal is back to what it was before".into())
        }
        Some(other) => Err(format!(
            "default-terminal takes on, off or status, not {other}"
        )),
    }
}

/// COM starts the app with this word when a console arrives and none is running.
pub fn is_embedding(word: &str) -> bool {
    word.eq_ignore_ascii_case("-Embedding") || word.eq_ignore_ascii_case("/Embedding")
}

// 23.2 The pane a console arrives in

/// A console the console host handed over: its pane's terminal, the doorbell for what it
/// prints, and the title it asked for.
pub struct Handed {
    pub hidden: Hidden,
    pub output: Receiver<Ring>,
    pub title: String,
    /// A console program started without a window (a hidden window in its startup info).
    pub unseen: bool,
}

/// The console server takes resizes on its signal pipe, as ConPTY does, as three 16-bit
/// numbers: 8 (resize), columns, rows.
fn resize_packet(cols: u16, rows: u16) -> [u8; 6] {
    let mut packet = [0u8; 6];
    for (at, number) in [8, cols, rows].into_iter().enumerate() {
        packet[at * 2..at * 2 + 2].copy_from_slice(&number.to_le_bytes());
    }
    packet
}

/// The terminal side of a handed console, in the shape the panes use for their pty.
struct HandedMaster {
    signal: Mutex<File>,
    size: Mutex<PtySize>,
    /// The handles that keep the console alive until the pane closes.
    _held: [OwnedHandle; 2],
}

impl MasterPty for HandedMaster {
    fn resize(&self, size: PtySize) -> Result<(), anyhow::Error> {
        let packet = resize_packet(size.cols, size.rows);
        let mut signal = self
            .signal
            .lock()
            .map_err(|_| anyhow::anyhow!("signal poisoned"))?;
        signal.write_all(&packet)?;
        *self
            .size
            .lock()
            .map_err(|_| anyhow::anyhow!("size poisoned"))? = size;
        Ok(())
    }

    fn get_size(&self) -> Result<PtySize, anyhow::Error> {
        Ok(*self
            .size
            .lock()
            .map_err(|_| anyhow::anyhow!("size poisoned"))?)
    }

    // The reader and writer are made once, when the console arrives.
    fn try_clone_reader(&self) -> Result<Box<dyn Read + Send>, anyhow::Error> {
        anyhow::bail!("the reader of a handed console is taken at the handoff")
    }

    fn take_writer(&self) -> Result<Box<dyn Write + Send>, anyhow::Error> {
        anyhow::bail!("the writer of a handed console is taken at the handoff")
    }
}

/// Ends the console program the way closing its pane should.
#[derive(Debug, Clone)]
struct ClientKiller(Arc<OwnedHandle>);

impl ChildKiller for ClientKiller {
    fn kill(&mut self) -> std::io::Result<()> {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::Threading::TerminateProcess;

        // SAFETY: the handle stays open as long as `self` does.
        let process = HANDLE(self.0.as_raw_handle());
        unsafe { TerminateProcess(process, 1) }.map_err(std::io::Error::other)
    }

    fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
        Box::new(self.clone())
    }
}

/// The handles COM lends for the length of one call.
struct Lent {
    signal: windows::Win32::Foundation::HANDLE,
    reference: windows::Win32::Foundation::HANDLE,
    server: windows::Win32::Foundation::HANDLE,
    client: windows::Win32::Foundation::HANDLE,
}

/// A copy of a handle that is ours to keep: COM closes the lent one when the call ends.
fn own(handle: windows::Win32::Foundation::HANDLE) -> windows::core::Result<OwnedHandle> {
    use windows::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    use windows::Win32::System::Threading::GetCurrentProcess;

    let mut copy = HANDLE::default();
    // SAFETY: both handles are in this process, and `copy` gets a new handle that we own.
    unsafe {
        let me = GetCurrentProcess();
        DuplicateHandle(me, handle, me, &mut copy, 0, false, DUPLICATE_SAME_ACCESS)?;
        Ok(OwnedHandle::from_raw_handle(copy.0 as RawHandle))
    }
}

/// An anonymous pipe: its read end and its write end.
fn pipe() -> windows::core::Result<(OwnedHandle, OwnedHandle)> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Pipes::CreatePipe;

    let (mut read, mut write) = (HANDLE::default(), HANDLE::default());
    // SAFETY: CreatePipe fills both handles, which we then own.
    unsafe {
        CreatePipe(&mut read, &mut write, None, 0)?;
        let own = |handle: HANDLE| OwnedHandle::from_raw_handle(handle.0 as RawHandle);
        Ok((own(read), own(write)))
    }
}

/// Wait for the console program to end and say how.
fn wait_for(client: &OwnedHandle) -> Option<u32> {
    use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};

    let handle = HANDLE(client.as_raw_handle());
    // SAFETY: `client` keeps the handle open for both calls.
    unsafe {
        if WaitForSingleObject(handle, INFINITE) != WAIT_OBJECT_0 {
            return None;
        }
        let mut code = 0;
        GetExitCodeProcess(handle, &mut code).ok()?;
        Some(code)
    }
}

/// Take over a console. `writer` carries what the person types to it and `reader` brings
/// its output back. Threads like those of a program the app starts itself ring the same
/// doorbell, so the pane works like any other.
fn adopt(
    writer: OwnedHandle,
    reader: OwnedHandle,
    lent: &Lent,
    title: String,
    unseen: bool,
) -> windows::core::Result<Handed> {
    use windows::Win32::System::Threading::GetProcessId;

    let signal = own(lent.signal)?;
    let reference = own(lent.reference)?;
    let server = own(lent.server)?;
    let client = Arc::new(own(lent.client)?);

    // The pane starts at the size of a new chat; the first fit to its box changes it.
    let size = PtySize {
        rows: ROWS,
        cols: COLS,
        ..Default::default()
    };
    let master = HandedMaster {
        signal: Mutex::new(File::from(signal)),
        size: Mutex::new(size),
        _held: [reference, server],
    };
    let _ = master.resize(size);

    // SAFETY: the client handle is ours and open.
    let pid = unsafe { GetProcessId(windows::Win32::Foundation::HANDLE(client.as_raw_handle())) };
    let hidden = Hidden {
        pty: Box::new(master),
        writer: Box::new(File::from(writer)),
        killer: Box::new(ClientKiller(client.clone())),
        pid: (pid != 0).then_some(pid),
    };

    let (doorbell, output) = async_channel::unbounded();
    let ended = doorbell.clone();
    std::thread::spawn(move || {
        let _ = ended.send_blocking(Ring::Ended(wait_for(&client)));
    });
    let mut reader = File::from(reader);
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        while let Ok(n @ 1..) = reader.read(&mut buf) {
            if doorbell
                .send_blocking(Ring::Output(buf[..n].to_vec()))
                .is_err()
            {
                break;
            }
        }
    });

    Ok(Handed {
        hidden,
        output,
        title,
        unseen,
    })
}

/// A console arrived: open its pane in the first window and bring the app forward.
pub fn receive(handed: Handed, cx: &mut gpui::App) {
    if shell::consoles(cx).is_empty() {
        shell::open_window(cx);
    }
    let Some(first) = shell::consoles(cx).into_iter().next() else {
        return;
    };
    let mut handed = Some(handed);
    let _ = first.update(cx, |console, _, cx| {
        if let Some(handed) = handed.take() {
            console.take_console(handed, cx);
        }
        cx.notify();
    });
    if handed.as_ref().is_none_or(|handed| !handed.unseen) {
        shell::handle(shell::Event::Show, cx);
    }
}

impl AiConsole {
    /// The pane of a handed console, tiled in the workspace on screen like a new terminal.
    fn take_console(&mut self, handed: Handed, cx: &mut Context<Self>) {
        let Handed {
            mut hidden,
            output,
            title,
            ..
        } = handed;
        if self.workspaces[self.active].panes().len() >= MAX_CHATS {
            let _ = hidden.killer.kill();
            self.problem = Some("This workspace is full: a console program could not open.".into());
            return;
        }

        let id = self.next_id;
        self.next_id += 1;
        let (w, h) = self.area;
        self.workspaces[self.active].tile(id, w, h);

        let name = if title.is_empty() {
            "Console".to_string()
        } else {
            title
        };
        let name = distinct_name(&name, self.chats.iter().map(|chat| &chat.name));
        let mut chat = LiveChat::new(id, name, "console", None, hidden);
        chat.info.folder = home_folder();
        chat.shown = true;
        self.chats.push(chat);
        self.focused = Some(id);
        self.problem = None;
        self.watch_chat(id, output, cx);
    }
}

// 23.3 The COM class

use windows::Win32::Foundation::{CLASS_E_NOAGGREGATION, E_INVALIDARG, HANDLE, S_OK};
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoInitializeEx, CoRegisterClassObject,
    IClassFactory, IClassFactory_Impl, REGCLS_MULTIPLEUSE,
};
use windows::core::{
    BOOL, GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, Ref, implement, interface,
};

/// TERMINAL_STARTUP_INFO from the IDL.
#[repr(C)]
pub struct TerminalStartupInfo {
    title: *const u16,
    icon_path: *const u16,
    icon_index: i32,
    x: u32,
    y: u32,
    x_size: u32,
    y_size: u32,
    x_count_chars: u32,
    y_count_chars: u32,
    fill_attribute: u32,
    flags: u32,
    show_window: u16,
}

/// The current version of the interface: the terminal makes the two pipes and hands their
/// console ends back.
#[interface("6F23DA90-15C5-4203-9DB0-64E73F1B1B00")]
unsafe trait ITerminalHandoff3: IUnknown {
    fn EstablishPtyHandoff(
        &self,
        input: *mut HANDLE,
        output: *mut HANDLE,
        signal: HANDLE,
        reference: HANDLE,
        server: HANDLE,
        client: HANDLE,
        startup_info: *const TerminalStartupInfo,
    ) -> HRESULT;
}

/// A BSTR read without taking it: COM frees it after the call.
///
/// # Safety
/// `text` is null or a BSTR, which keeps its length in bytes in the four bytes before it.
unsafe fn read_bstr(text: *const u16) -> String {
    if text.is_null() {
        return String::new();
    }
    let bytes = unsafe { *text.cast::<u32>().sub(1) } as usize;
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, bytes / 2) })
}

#[implement(ITerminalHandoff3)]
struct Handoff(Sender<Handed>);

impl ITerminalHandoff3_Impl for Handoff_Impl {
    unsafe fn EstablishPtyHandoff(
        &self,
        input: *mut HANDLE,
        output: *mut HANDLE,
        signal: HANDLE,
        reference: HANDLE,
        server: HANDLE,
        client: HANDLE,
        startup_info: *const TerminalStartupInfo,
    ) -> HRESULT {
        if input.is_null() || output.is_null() {
            return E_INVALIDARG;
        }
        let made: windows::core::Result<_> = (|| {
            // The console reads what we type from one pipe and writes what it prints to the
            // other; we keep the other end of each.
            let (console_input, our_input) = pipe()?;
            let (our_output, console_output) = pipe()?;

            // SAFETY: the console host passes a valid startup info for the length of the call.
            let (title, unseen) = match unsafe { startup_info.as_ref() } {
                // STARTF_USESHOWWINDOW (1) with SW_HIDE (0): started without a window.
                Some(info) => (
                    unsafe { read_bstr(info.title) },
                    info.flags & 1 != 0 && info.show_window == 0,
                ),
                None => (String::new(), false),
            };
            let lent = Lent {
                signal,
                reference,
                server,
                client,
            };
            let handed = adopt(our_input, our_output, &lent, title, unseen)?;
            self.0
                .try_send(handed)
                .map_err(|_| windows::core::Error::from(E_INVALIDARG))?;
            Ok((console_input, console_output))
        })();

        match made {
            Ok((console_input, console_output)) => {
                // COM closes these two once it has passed them to the console host.
                unsafe {
                    *input = HANDLE(console_input.into_raw_handle());
                    *output = HANDLE(console_output.into_raw_handle());
                }
                S_OK
            }
            Err(error) => error.code(),
        }
    }
}

#[implement(IClassFactory)]
struct Factory(Sender<Handed>);

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<IUnknown>,
        iid: *const GUID,
        object: *mut *mut std::ffi::c_void,
    ) -> windows::core::Result<()> {
        if outer.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        if iid.is_null() || object.is_null() {
            return Err(E_INVALIDARG.into());
        }
        let handoff: IUnknown = Handoff(self.0.clone()).into();
        // SAFETY: `iid` and `object` were checked above and come from COM.
        unsafe { handoff.query(&*iid, object).ok() }
    }

    fn LockServer(&self, _lock: BOOL) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Register the class for as long as the app runs, on a thread of its own in the
/// multithreaded apartment, so a console arriving never waits for the window thread. Not on
/// the test rig and not in a copy started on its own, which must not take consoles from the
/// real app. Says whether it started.
pub fn listen(rig: bool, separate: bool, handed: Sender<Handed>) -> bool {
    if rig || separate {
        return false;
    }
    std::thread::spawn(move || {
        let clsid = GUID::from_u128(0x6A1C0D3E_84B2_4F57_9E21_5B7D0C93A4F8);
        // SAFETY: plain COM calls on this thread; the factory lives until the process ends.
        let registered = unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED)
                .ok()
                .and_then(|()| {
                    let factory: IClassFactory = Factory(handed).into();
                    CoRegisterClassObject(&clsid, &factory, CLSCTX_LOCAL_SERVER, REGCLS_MULTIPLEUSE)
                })
        };
        if registered.is_ok() {
            // The registration lasts as long as this thread's apartment does.
            loop {
                std::thread::park();
            }
        }
    });
    true
}

// 23.4 Tests

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A scratch key under HKEY_CURRENT_USER standing in for the whole user hive; it is
    /// deleted when the test ends. Nothing here touches the real Console key. Each test has
    /// a key of its own, with no shared parent, so one test ending never deletes another's.
    struct Scratch(Key, String);

    impl Scratch {
        fn new(name: &str) -> Self {
            let path = format!(r"Software\AIConsoleTest-{name}-{}", std::process::id());
            let key = windows_registry::CURRENT_USER.create(&path).unwrap();
            Scratch(key, path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = windows_registry::CURRENT_USER.remove_tree(&self.1);
        }
    }

    #[test]
    fn on_then_off_puts_back_what_was_there() {
        let scratch = Scratch::new("back");
        let base = &scratch.0;
        let startup = base.create(STARTUP).unwrap();
        startup.set_string("DelegationConsole", "{AAAA}").unwrap();
        startup.set_string("DelegationTerminal", "{BBBB}").unwrap();
        assert_eq!(state(base), State::Other("{BBBB}".into()));

        turn_on(base, r"C:\x\aiconsole.exe").unwrap();
        assert_eq!(state(base), State::Ours);
        assert_eq!(
            startup.get_string("DelegationConsole").unwrap(),
            CONSOLE_CLSID
        );
        let server = base
            .open(format!(r"{}\LocalServer32", class_path()))
            .unwrap();
        assert_eq!(
            server.get_string("").unwrap(),
            r#""C:\x\aiconsole.exe" -Embedding"#
        );

        // Turning it on twice must not keep our own values as "what was there".
        turn_on(base, r"C:\x\aiconsole.exe").unwrap();

        turn_off(base).unwrap();
        assert_eq!(state(base), State::Other("{BBBB}".into()));
        assert_eq!(startup.get_string("DelegationConsole").unwrap(), "{AAAA}");
        assert!(base.open(class_path()).is_err(), "the class is gone");
        assert!(base.open(KEPT).is_err(), "the kept values are gone");
    }

    #[test]
    fn off_with_nothing_before_leaves_nothing_set() {
        let scratch = Scratch::new("empty");
        let base = &scratch.0;
        assert_eq!(state(base), State::Windows);

        turn_on(base, r"C:\x\aiconsole.exe").unwrap();
        assert_eq!(state(base), State::Ours);
        turn_off(base).unwrap();

        assert_eq!(state(base), State::Windows);
        let startup = base.open(STARTUP).unwrap();
        assert!(startup.get_string("DelegationTerminal").is_err());
        assert!(startup.get_string("DelegationConsole").is_err());
    }

    #[test]
    fn off_leaves_another_terminal_that_took_over_alone() {
        let scratch = Scratch::new("other");
        let base = &scratch.0;
        turn_on(base, r"C:\x\aiconsole.exe").unwrap();
        let startup = base.create(STARTUP).unwrap();
        startup.set_string("DelegationTerminal", "{CCCC}").unwrap();

        turn_off(base).unwrap();
        assert_eq!(startup.get_string("DelegationTerminal").unwrap(), "{CCCC}");
    }

    #[test]
    fn undecided_means_windows_decides() {
        let scratch = Scratch::new("undecided");
        let startup = scratch.0.create(STARTUP).unwrap();
        startup.set_string("DelegationTerminal", UNDECIDED).unwrap();
        assert_eq!(state(&scratch.0), State::Windows);
    }

    #[test]
    fn the_registry_stays_alone_on_the_rig() {
        assert!(command(true, r"C:\x\aiconsole.exe", Some("on"), false).is_err());
        assert!(command(true, r"C:\x\aiconsole.exe", Some("off"), false).is_err());
        assert!(command(false, r"C:\x\aiconsole.exe", Some("maybe"), false).is_err());
    }

    #[test]
    fn the_status_is_json_when_asked() {
        let other = State::Other("{X}".into());
        let said: serde_json::Value = serde_json::from_str(&status_text(&other, true)).unwrap();
        assert_eq!(
            said,
            serde_json::json!({ "state": "other", "class": "{X}" })
        );

        let ours = status_text(&State::Ours, true);
        let said: serde_json::Value = serde_json::from_str(&ours).unwrap();
        assert_eq!(said["state"], "ours");
        assert_eq!(
            status_text(&State::Ours, false),
            "AIConsole is the default terminal"
        );
    }

    #[test]
    fn the_class_is_not_registered_on_the_rig_or_in_a_separate_copy() {
        let (handed, _heard) = async_channel::unbounded();
        assert!(!listen(true, false, handed.clone()));
        assert!(!listen(false, true, handed));
    }

    #[test]
    fn com_starts_the_app_with_embedding() {
        assert!(is_embedding("-Embedding"));
        assert!(is_embedding("/embedding"));
        assert!(!is_embedding("--embedding"));
    }

    #[test]
    fn a_resize_is_eight_then_columns_then_rows() {
        assert_eq!(resize_packet(120, 40), [8, 0, 120, 0, 40, 0]);
    }

    /// A console program that ends at once with code 3, and its process handle.
    fn short_program() -> (std::process::Child, HANDLE) {
        let child = std::process::Command::new("cmd")
            .args(["/c", "exit", "3"])
            .spawn()
            .unwrap();
        let handle = HANDLE(child.as_raw_handle());
        (child, handle)
    }

    #[test]
    fn a_handed_console_types_prints_resizes_and_ends() {
        use windows::Win32::System::Threading::GetCurrentProcess;

        let (handed, arrived) = async_channel::unbounded();
        let object: ITerminalHandoff3 = Handoff(handed).into();

        // The signal pipe: the test reads what the pane writes to it.
        let (signal_read, signal_write) = pipe().unwrap();
        let (child, client) = short_program();
        let me = unsafe { GetCurrentProcess() };
        let (mut input, mut output) = (HANDLE::default(), HANDLE::default());
        let signal = HANDLE(signal_write.as_raw_handle());
        let none = std::ptr::null();
        let call = unsafe {
            object.EstablishPtyHandoff(&mut input, &mut output, signal, me, me, client, none)
        };
        assert_eq!(call, S_OK);

        let handed = arrived.try_recv().expect("a console arrived");
        let Handed {
            mut hidden,
            output: doorbell,
            ..
        } = handed;

        // What the person types reaches the console's input.
        hidden.writer.write_all(b"dir\r").unwrap();
        let mut typed = File::from(unsafe { OwnedHandle::from_raw_handle(input.0 as RawHandle) });
        let mut got = [0u8; 4];
        std::io::Read::read_exact(&mut typed, &mut got).unwrap();
        assert_eq!(&got, b"dir\r");

        // What the console prints rings the doorbell.
        let output_end = unsafe { OwnedHandle::from_raw_handle(output.0 as RawHandle) };
        let mut printed = File::from(output_end);
        printed.write_all(b"hello").unwrap();
        let mut heard = Vec::new();
        while heard.len() < 5 {
            match doorbell.recv_blocking().unwrap() {
                Ring::Output(bytes) => heard.extend(bytes),
                Ring::Ended(_) => {}
            }
        }
        assert_eq!(heard, b"hello");

        // A resize goes down the signal pipe, as the pane's box would ask.
        hidden
            .pty
            .resize(PtySize {
                rows: 30,
                cols: 100,
                ..Default::default()
            })
            .unwrap();
        let mut signalled = File::from(signal_read);
        let mut packets = [0u8; 12];
        std::io::Read::read_exact(&mut signalled, &mut packets).unwrap();
        assert_eq!(
            packets[..6],
            resize_packet(COLS, ROWS),
            "the first resize matches the pane"
        );
        assert_eq!(packets[6..], resize_packet(100, 30));

        // The program ending rings it with its exit code.
        let code = loop {
            match doorbell.recv_timeout_blocking() {
                Some(Ring::Ended(code)) => break code,
                Some(Ring::Output(_)) => {}
                None => panic!("the console program's end was not heard"),
            }
        };
        assert_eq!(code, Some(3));
        drop(child);
    }

    /// Wait up to ten seconds for the next ring.
    trait RingWait {
        fn recv_timeout_blocking(&self) -> Option<Ring>;
    }

    impl RingWait for Receiver<Ring> {
        fn recv_timeout_blocking(&self) -> Option<Ring> {
            for _ in 0..100 {
                if let Ok(ring) = self.try_recv() {
                    return Some(ring);
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            None
        }
    }
}
