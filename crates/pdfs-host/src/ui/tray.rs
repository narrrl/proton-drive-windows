//! The icon in the notification area, and the hidden window behind it, which
//! also hears that Windows is about to end the session.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt as _;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use pdfs_core::config::AppDirs;
use pdfs_core::control::{Request, Response};
use pdfs_core::timestamp::now_secs;
use tracing::{debug, warn};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use super::look::{Action, Item, Look, Standing, cut};
use super::{ico, settings, signin, trash};
use crate::activity::line;
use crate::control::answer;
use crate::run::End;
use crate::service::Service;
use crate::update::{self, Updates};

/// The icon was clicked, or its notification was.
const ICON: u32 = WM_APP + 1;
/// The service stands differently.
const CHANGED: u32 = WM_APP + 2;
/// The service has ended.
const ENDED: u32 = WM_APP + 3;
/// The user started the app while it runs.
const SHOW: u32 = WM_APP + 4;
/// GitHub was asked for the latest release.
const CHECKED: u32 = WM_APP + 5;

/// The icon was chosen with the keyboard (`NIN_SELECT | NINF_KEY`), which the
/// bindings leave out.
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;

const TIMER: usize = 1;
/// How often the icon is brought up to date.
const EVERY_MS: u32 = 2_000;

const HELP: &str = "https://github.com/narrrl/proton-drive-windows/blob/main/docs/README.md";

thread_local! {
    /// The one tray of this thread, while its window lives.
    static TRAY: RefCell<Option<Rc<Tray>>> = const { RefCell::new(None) };
}

struct Tray {
    hwnd: HWND,
    service: RefCell<Option<Service>>,
    look: RefCell<Option<Look>>,
    icon: Cell<HICON>,
    light: Cell<bool>,
    /// Explorer sends it when the taskbar is made again, without our icon.
    taskbar_created: u32,
    /// A window of ours is open; the menu waits for it.
    busy: Cell<bool>,
    /// The user started the app: open the folder once it is served, or the
    /// sign-in when that is what is missing.
    show: Cell<bool>,
    updates: Option<Updates>,
    /// The version of a newer release, for a user who wants to know.
    newer: RefCell<Option<String>>,
    /// What a click on the notification shown last does, when it is not what
    /// a click on the icon does.
    told: Cell<Option<Action>>,
}

fn newer_release() -> Option<String> {
    update::newer(&AppDirs::new().ok()?.load_config())
}

pub fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain(Some(0)).collect()
}

fn class() -> Vec<u16> {
    wide(format!(
        "io.narl.{}.tray",
        pdfs_core::config::app_dir_name()
    ))
}

/// Open a folder, a file or a page with the program Windows has for it.
pub fn open(target: impl AsRef<std::ffi::OsStr>) {
    let target = wide(target);
    // SAFETY: both strings are NUL-terminated and outlive the call.
    let answer = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(target.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        )
    };
    // Above 32 means it was opened.
    if answer.0 as usize <= 32 {
        warn!(code = answer.0 as usize, "Windows could not open it");
    }
}

fn message(owner: HWND, text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    let text = wide(text);
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe {
        MessageBoxW(
            Some(owner),
            PCWSTR(text.as_ptr()),
            w!("Proton Drive"),
            style | MB_SETFOREGROUND,
        )
    }
}

/// Whether the user agrees to `text`. Enter alone does not.
pub fn confirm(owner: HWND, text: &str) -> bool {
    message(owner, text, MB_OKCANCEL | MB_DEFBUTTON2 | MB_ICONWARNING) == IDOK
}

/// `file` as a small icon for the display `hwnd` is on.
pub fn small_icon(file: &[u8], hwnd: HWND) -> Option<HICON> {
    // SAFETY: plain calls; the image outlives the one that reads it.
    unsafe {
        let size = GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForWindow(hwnd).max(96));
        let image = ico::image(file, size as u32)?;
        CreateIconFromResourceEx(image, true, 0x0003_0000, size, size, LR_DEFAULTCOLOR).ok()
    }
}

/// Whether the taskbar is light, so the icon has to be dark.
fn light_taskbar() -> bool {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: `value` and `size` outlive the call and are as large as said.
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast::<c_void>()),
            Some(&mut size),
        )
    };
    read.is_ok() && value != 0
}

/// Serve the folder with an icon in the notification area until the user
/// quits. In the `background`, no window opens by itself.
pub fn run(dirs: AppDirs, background: bool) -> Result<()> {
    let class = class();
    // SAFETY: the class and its name outlive the window; `procedure` is the
    // window's for as long as it lives.
    let hwnd = unsafe {
        let registered = RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(procedure),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        });
        if registered == 0 {
            return Err(windows::core::Error::from_thread()).context("register the tray's window");
        }
        // Never shown. A message-only window would not hear the end of the
        // session.
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            PCWSTR(class.as_ptr()),
            w!("Proton Drive"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        )
    }
    .context("make the tray's window")?;

    let window = hwnd.0 as usize;
    let post = move |message: u32| {
        // SAFETY: a post to a window that is gone fails and does nothing.
        let _ = unsafe {
            PostMessageW(
                Some(HWND(window as *mut c_void)),
                message,
                WPARAM(0),
                LPARAM(0),
            )
        };
    };
    let service = Service::start(dirs, move || post(CHANGED), move || post(ENDED))?;
    let updates = AppDirs::new()
        .map_err(anyhow::Error::from)
        .and_then(|dirs| Ok(Updates::start(dirs, move || post(CHECKED))?))
        .inspect_err(|error| warn!(%error, "no check for new versions"))
        .ok();
    let tray = Rc::new(Tray {
        hwnd,
        service: RefCell::new(Some(service)),
        look: RefCell::new(None),
        icon: Cell::new(HICON::default()),
        light: Cell::new(light_taskbar()),
        // SAFETY: the name is a literal.
        taskbar_created: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
        busy: Cell::new(false),
        show: Cell::new(!background),
        updates,
        newer: RefCell::new(newer_release()),
        told: Cell::new(None),
    });
    TRAY.set(Some(tray.clone()));
    tray.refresh();
    // SAFETY: the loop reads messages of this thread into a local.
    unsafe {
        SetTimer(Some(hwnd), TIMER, EVERY_MS, None);
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    TRAY.set(None);
    if let Some(service) = tray.service.take() {
        service.join();
    }
    Ok(())
}

/// Ask the host that already runs to show itself.
pub fn show_running() {
    let class = class();
    // SAFETY: the class name is NUL-terminated and outlives the calls.
    unsafe {
        match FindWindowW(PCWSTR(class.as_ptr()), None) {
            Ok(hwnd) => {
                // The user started this process, so only it may hand the
                // foreground on.
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = PostMessageW(Some(hwnd), SHOW, WPARAM(0), LPARAM(0));
            }
            Err(error) => debug!(%error, "the running host has no icon"),
        }
    }
}

unsafe extern "system" fn procedure(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Taken out for the call: a menu or a window handles messages in here
    // again.
    let tray = TRAY.with(|tray| tray.try_borrow().ok()?.clone());
    if let Some(tray) = tray
        && let Some(answer) = tray.handle(message, wparam, lparam)
    {
        return answer;
    }
    // SAFETY: the arguments are the ones Windows gave.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

impl Tray {
    fn handle(&self, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match message {
            WM_TIMER | CHANGED => self.refresh(),
            ENDED => {
                self.remove_icon();
                // SAFETY: the window is this thread's.
                let _ = unsafe { DestroyWindow(self.hwnd) };
            }
            SHOW => {
                self.show.set(true);
                self.refresh();
            }
            CHECKED => self.checked(),
            ICON => self.icon_event(wparam, lparam),
            WM_SETTINGCHANGE => {
                if self.light.replace(light_taskbar()) != self.light.get() {
                    self.look.replace(None);
                    self.refresh();
                }
                return None;
            }
            WM_ENDSESSION if wparam.0 != 0 => {
                // Windows ends the process once this returns.
                if let Some(service) = self.service.take() {
                    service.send(End::WindowsEnds);
                    service.join();
                }
                self.remove_icon();
            }
            // SAFETY: ends this thread's message loop.
            WM_DESTROY => unsafe { PostQuitMessage(0) },
            other if other == self.taskbar_created => {
                self.look.replace(None);
                self.refresh();
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }

    fn standing(&self) -> Standing {
        self.service
            .borrow()
            .as_ref()
            .map_or(Standing::Ending, Service::standing)
    }

    fn send(&self, end: End) {
        if let Some(service) = &*self.service.borrow() {
            service.send(end);
        }
        self.refresh();
    }

    /// Bring the icon in line with how the service stands.
    fn refresh(&self) {
        let standing = self.standing();
        let look = Look::of(&standing, self.newer.borrow().as_deref());
        let before = self.look.replace(Some(look.clone()));
        if before.as_ref() != Some(&look) {
            self.put_icon(&look, before.as_ref());
        }
        if self.show.get() && !self.busy.get() {
            match standing {
                Standing::Up(up) if !up.session_expired => {
                    self.show.set(false);
                    self.act(Action::OpenFolder);
                }
                Standing::Up(_) | Standing::SignedOut => {
                    self.show.set(false);
                    self.act(Action::SignIn);
                }
                Standing::Starting => {}
                _ => self.show.set(false),
            }
        }
    }

    fn data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            ..Default::default()
        }
    }

    fn put_icon(&self, look: &Look, before: Option<&Look>) {
        let mut data = self.data();
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        data.uCallbackMessage = ICON;
        let icon = small_icon(ico::file(look.icon, self.light.get()), self.hwnd);
        data.hIcon = icon.unwrap_or_default();
        fill(&mut data.szTip, &look.tip());
        if let Some(notice) = look.notice
            && before.is_none_or(|before| before.notice != look.notice)
        {
            data.uFlags |= NIF_INFO;
            data.dwInfoFlags = NIIF_WARNING | NIIF_RESPECT_QUIET_TIME;
            fill(&mut data.szInfo, notice);
            fill(&mut data.szInfoTitle, "Proton Drive");
            self.told.set(None);
        }
        // SAFETY: `data` is as large as it says and outlives the calls.
        unsafe {
            if !Shell_NotifyIconW(NIM_MODIFY, &data).as_bool() {
                if !Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
                    // No taskbar yet, or none at all: tried again.
                    self.look.replace(None);
                }
                data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                let _ = Shell_NotifyIconW(NIM_SETVERSION, &data);
            }
            let old = self.icon.replace(data.hIcon);
            if !old.is_invalid() {
                let _ = DestroyIcon(old);
            }
        }
    }

    /// Tell the user about a release the check just found, once: the menu
    /// names it from then on.
    fn checked(&self) {
        let newer = newer_release();
        let before = self.newer.replace(newer.clone());
        if let Some(version) = newer.filter(|version| before.as_ref() != Some(version)) {
            let mut data = self.data();
            data.uFlags = NIF_INFO;
            data.dwInfoFlags = NIIF_INFO | NIIF_RESPECT_QUIET_TIME;
            let text = format!("Version {version} is out. Click here to see what is new.");
            fill(&mut data.szInfo, &text);
            fill(&mut data.szInfoTitle, "Proton Drive");
            // SAFETY: `data` is as large as it says and outlives the call.
            if unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) }.as_bool() {
                self.told.set(Some(Action::Update));
            }
        }
        self.refresh();
    }

    fn remove_icon(&self) {
        // SAFETY: the data is as large as it says and outlives the call.
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &self.data()) };
    }

    fn icon_event(&self, wparam: WPARAM, lparam: LPARAM) {
        if self.busy.get() {
            return;
        }
        match lparam.0 as u32 & 0xffff {
            event @ (NIN_SELECT | NIN_KEYSELECT | NIN_BALLOONUSERCLICK) => {
                let told = (event == NIN_BALLOONUSERCLICK)
                    .then(|| self.told.take())
                    .flatten();
                let click = self.look.borrow().as_ref().and_then(|look| look.click);
                if let Some(action) = told.or(click) {
                    self.act(action);
                }
            }
            WM_CONTEXTMENU => {
                let at = POINT {
                    x: i32::from(wparam.0 as u16 as i16),
                    y: i32::from((wparam.0 >> 16) as u16 as i16),
                };
                match self.menu(at) {
                    Ok(Some(action)) => self.act(action),
                    Ok(None) => {}
                    Err(error) => warn!(%error, "the menu could not be shown"),
                }
            }
            _ => {}
        }
    }

    /// Show the menu and return what the user chose.
    fn menu(&self, at: POINT) -> windows::core::Result<Option<Action>> {
        let items = Look::of(&self.standing(), self.newer.borrow().as_deref()).menu;
        // SAFETY: the menu is made, shown and destroyed here; the texts
        // outlive the calls that copy them.
        unsafe {
            let menu = CreatePopupMenu()?;
            for item in &items {
                match item {
                    Item::Line(text) => {
                        // An ampersand would underline the letter after it.
                        let text = wide(cut(text, 80).replace('&', "&&"));
                        AppendMenuW(menu, MF_GRAYED, 0, PCWSTR(text.as_ptr()))?;
                    }
                    Item::Separator => AppendMenuW(menu, MF_SEPARATOR, 0, None)?,
                    Item::Do(action, text) => {
                        let text = wide(text);
                        AppendMenuW(menu, MF_STRING, id(*action), PCWSTR(text.as_ptr()))?;
                    }
                }
            }
            // Without the foreground, a click elsewhere leaves the menu open.
            let _ = SetForegroundWindow(self.hwnd);
            let chosen = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                at.x,
                at.y,
                None,
                self.hwnd,
                None,
            );
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            DestroyMenu(menu)?;
            let chosen = chosen.0 as usize;
            Ok(Action::ALL.into_iter().find(|&action| id(action) == chosen))
        }
    }

    fn act(&self, action: Action) {
        let was = self.busy.replace(true);
        self.carry_out(action);
        self.busy.set(was);
        self.refresh();
    }

    fn carry_out(&self, action: Action) {
        let served = self.service.borrow().as_ref().and_then(Service::served);
        match action {
            Action::OpenFolder => {
                if let Some(served) = served {
                    open(&served.root);
                }
            }
            Action::ShowFailing => {
                let Some(served) = served else { return };
                let failing = served.failing();
                const SHOWN: usize = 10;
                let mut text =
                    String::from("Drive did not take these changes. They are tried again:\n");
                for line in failing.iter().take(SHOWN) {
                    text.push_str(&format!("\n• {}", cut(line, 200)));
                }
                if failing.len() > SHOWN {
                    text.push_str(&format!("\n\nand {} more.", failing.len() - SHOWN));
                }
                message(self.hwnd, &text, MB_OK | MB_ICONINFORMATION);
            }
            Action::Activity => {
                let Some(served) = served else { return };
                const SHOWN: usize = 15;
                let asked = Request::ListActivity { limit: SHOWN };
                let text = match answer(&served, asked) {
                    Response::Activity { items } if items.is_empty() => {
                        "Nothing was sent to Drive from this PC lately.".into()
                    }
                    Response::Activity { items } => {
                        let now = now_secs();
                        let lines = items.iter().map(|item| cut(&line(item, now), 200));
                        format!(
                            "What was sent to Drive lately:\n\n• {}",
                            lines.collect::<Vec<_>>().join("\n• ")
                        )
                    }
                    Response::Error { message, .. } => message,
                    _ => return,
                };
                message(self.hwnd, &text, MB_OK | MB_ICONINFORMATION);
            }
            Action::Trash => {
                let Some(served) = served else { return };
                // The window can stay open for long, and must not keep a
                // folder served that is about to end.
                let weak = Arc::downgrade(&served);
                drop(served);
                let ask = move |request| match weak.upgrade() {
                    Some(served) => answer(&served, request),
                    None => Response::Error {
                        message: "The folder is not served right now.".into(),
                        kind: Default::default(),
                    },
                };
                trash::browse(self.hwnd, Arc::new(ask));
            }
            Action::Pause | Action::Resume => {
                let Some(served) = served else { return };
                if let Err(why) = served.set_paused(action == Action::Pause, None) {
                    message(self.hwnd, &why, MB_OK | MB_ICONWARNING);
                }
            }
            Action::SignIn => {
                // The window stays open while the folder is served or tried
                // again, so nothing of the service is held here.
                drop(served);
                let Ok(dirs) = AppDirs::new() else { return };
                if signin::sign_in(self.hwnd, dirs) {
                    self.show.set(true);
                    self.send(End::SignedIn);
                }
            }
            Action::SignOut => {
                drop(served);
                let waiting = match self.standing() {
                    Standing::Up(up) if up.waiting > 0 => {
                        "Changes that are not uploaded yet wait here until you sign in to this \
                         account again.\n\n"
                    }
                    _ => "",
                };
                let text = format!(
                    "{waiting}The Proton Drive folder stays on this PC. Files that are online \
                     only do not open until you sign in again.\n\nSign out?"
                );
                if confirm(self.hwnd, &text) {
                    self.send(End::SignOut);
                }
            }
            Action::TakeOver => {
                let text = "The Proton Drive folder on this PC belongs to another account. It is \
                            renamed and kept, and a new folder is made for this account.\n\nFiles \
                            of the other account that are online only do not open any more; they \
                            are still on Drive.";
                if confirm(self.hwnd, text) {
                    self.show.set(true);
                    self.send(End::TakeOver);
                }
            }
            Action::Update => {
                // Cloned: opening it handles messages, which may set it anew.
                let newer = self.newer.borrow().clone();
                if let Some(version) = &newer {
                    open(update::page(version));
                }
            }
            Action::Settings => {
                drop(served);
                let Ok(dirs) = AppDirs::new() else { return };
                let Some(saved) = settings::edit(self.hwnd, &dirs) else {
                    return;
                };
                let served = self.service.borrow().as_ref().and_then(Service::served);
                if let Some(served) = served {
                    served.set_limits(saved.upload_limit, saved.download_limit);
                    let cache = served.provider.parts().cache.clone();
                    // A smaller cache is emptied down to its size at once,
                    // which can be thousands of files.
                    std::thread::spawn(move || cache.set_budget(saved.cache_budget));
                }
                self.newer.replace(newer_release());
                if let Some(updates) = &self.updates {
                    updates.settings_changed();
                }
            }
            Action::OpenLog => {
                if let Ok(dirs) = AppDirs::new() {
                    open(dirs.state_dir().join("host.log"));
                }
            }
            Action::Help => open(HELP),
            Action::Quit => self.send(End::Stop),
        }
    }
}

/// A menu item's id. 0 is what the menu returns for none.
fn id(action: Action) -> usize {
    action as usize + 1
}

/// `text` into a field of fixed size, cut to fit with its NUL.
fn fill<const N: usize>(field: &mut [u16; N], text: &str) {
    for (slot, unit) in field.iter_mut().zip(wide(cut(text, N - 1))) {
        *slot = unit;
    }
}
