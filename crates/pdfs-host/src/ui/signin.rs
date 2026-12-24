//! The sign-in window, and what a sign-in may ask on the way: a 2FA code, the
//! mailbox password, a CAPTCHA in the browser.
//!
//! The sign-in itself runs on a thread of its own, so the window answers while
//! Proton does not. Its questions are windows of that thread, owned by the
//! sign-in window.

use std::ffi::c_void;
use std::sync::Arc;

use pdfs_core::auth::Mailbox;
use pdfs_core::config::AppDirs;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PCWSTR;
use zeroize::Zeroizing;

use super::template::{Class, Control, Rect, dialog};
use super::tray::{confirm, open, small_icon, wide};
use crate::account::{self, Ask};

const TITLE: &str = "Proton Drive";

const USERNAME: i32 = 101;
const PASSWORD: i32 = 102;
const STATE: i32 = 104;
const ANSWER: i32 = 105;

/// The sign-in thread is done; `LPARAM` owns its boxed [`Done`].
const SIGNED_IN: u32 = WM_APP + 1;

type Done = Result<(), String>;

const FRAME: u32 = WS_POPUP.0 | WS_CAPTION.0 | WS_SYSMENU.0 | DS_CENTER as u32;
const FIELD: u32 = WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32;
const SECRET: u32 = FIELD | ES_PASSWORD as u32;

fn label(at: Rect, text: &str) -> Control<'_> {
    named(0, at, text)
}

fn named(id: i32, at: Rect, text: &str) -> Control<'_> {
    Control {
        class: Class::Static,
        id: id as u32,
        style: 0,
        ex_style: 0,
        at,
        text,
    }
}

fn field(id: i32, style: u32, at: Rect) -> Control<'static> {
    Control {
        class: Class::Edit,
        id: id as u32,
        style,
        ex_style: 0,
        at,
        text: "",
    }
}

fn button(id: MESSAGEBOX_RESULT, at: Rect, text: &str) -> Control<'_> {
    let style = if id == IDOK { BS_DEFPUSHBUTTON } else { 0 };
    Control {
        class: Class::Button,
        id: id.0 as u32,
        style: style as u32 | WS_TABSTOP.0,
        ex_style: 0,
        at,
        text,
    }
}

/// Show `template` until it ends, with `state` for its procedure.
fn show<T>(owner: Option<HWND>, template: &[u32], state: &mut T, procedure: DLGPROC) -> isize {
    // SAFETY: the template is one `dialog` built and outlives the call, as
    // `state` does; only the procedure given with it reads it.
    unsafe {
        DialogBoxIndirectParamW(
            None,
            template.as_ptr().cast::<DLGTEMPLATE>(),
            owner,
            procedure,
            LPARAM(std::ptr::from_mut(state) as isize),
        )
    }
}

/// The state [`show`] was given, kept with the window from its first message.
///
/// # Safety
/// `T` must be what `show` got with this procedure, and no other reference to
/// it may be in use.
unsafe fn state<'a, T>(hwnd: HWND) -> Option<&'a mut T> {
    // SAFETY: set in WM_INITDIALOG to a `T` that outlives the dialog.
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut T).as_mut() }
}

fn begin(hwnd: HWND, lparam: LPARAM) {
    // SAFETY: the window is ours and in its first message.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, lparam.0);
        if let Some(icon) = small_icon(super::ico::APP, hwnd) {
            SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(icon.0 as isize)),
            );
        }
        // A window the tray opens is otherwise behind the others.
        let _ = SetForegroundWindow(hwnd);
    }
}

fn text_of(hwnd: HWND, id: i32) -> Zeroizing<String> {
    let mut buffer = Zeroizing::new(vec![0u16; 1024]);
    // SAFETY: the control belongs to `hwnd`; the buffer outlives the call.
    let length = unsafe { GetDlgItemTextW(hwnd, id, &mut buffer) } as usize;
    Zeroizing::new(String::from_utf16_lossy(&buffer[..length]))
}

fn set_text(hwnd: HWND, id: i32, text: &str) {
    let text = wide(text);
    // SAFETY: `text` is NUL-terminated and outlives the call.
    let _ = unsafe { SetDlgItemTextW(hwnd, id, PCWSTR(text.as_ptr())) };
}

fn focus(hwnd: HWND, id: i32) {
    // SAFETY: plain calls on a window of this thread.
    unsafe {
        if let Ok(control) = GetDlgItem(Some(hwnd), id) {
            let _ = SetFocus(Some(control));
        }
    }
}

struct SignIn {
    dirs: Arc<AppDirs>,
    busy: bool,
}

/// Show the sign-in window. True when the user signed in.
pub fn sign_in(owner: HWND, dirs: AppDirs) -> bool {
    let mut state = SignIn {
        dirs: Arc::new(dirs),
        busy: false,
    };
    let template = dialog(
        "Sign in to Proton Drive",
        FRAME,
        236,
        129,
        &[
            label(Rect(12, 10, 212, 9), "&Email or username"),
            field(USERNAME, FIELD, Rect(12, 20, 212, 13)),
            label(Rect(12, 39, 212, 9), "&Password"),
            field(PASSWORD, SECRET, Rect(12, 49, 212, 13)),
            named(
                STATE,
                Rect(12, 68, 212, 34),
                "An unofficial client, not made or supported by Proton. Your password is not sent \
                 to anyone: Proton checks it without seeing it.",
            ),
            button(IDOK, Rect(118, 107, 50, 14), "Sign in"),
            button(IDCANCEL, Rect(174, 107, 50, 14), "Cancel"),
        ],
    );
    show(Some(owner), &template, &mut state, Some(signing_in)) == 1
}

unsafe extern "system" fn signing_in(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    match message {
        WM_INITDIALOG => {
            begin(hwnd, lparam);
            1
        }
        SIGNED_IN => {
            // SAFETY: the sign-in thread boxed it for this message alone.
            let done = *unsafe { Box::from_raw(lparam.0 as *mut Done) };
            match done {
                Ok(()) => {
                    // SAFETY: the dialog is this one.
                    let _ = unsafe { EndDialog(hwnd, 1) };
                }
                Err(why) => {
                    set_busy(hwnd, false);
                    set_text(hwnd, STATE, &why);
                    focus(hwnd, PASSWORD);
                }
            }
            1
        }
        WM_COMMAND => {
            let id = MESSAGEBOX_RESULT((wparam.0 & 0xffff) as i32);
            // SAFETY: as in WM_INITDIALOG; the reference ends here.
            let busy = unsafe { state::<SignIn>(hwnd) }.is_none_or(|state| state.busy);
            // A sign-in on its way cannot be called back: it would keep the
            // session after the window is gone.
            if busy {
                return 0;
            }
            if id == IDOK {
                start(hwnd);
            } else if id == IDCANCEL {
                // SAFETY: the dialog is this one.
                let _ = unsafe { EndDialog(hwnd, 0) };
            }
            1
        }
        _ => 0,
    }
}

fn set_busy(hwnd: HWND, busy: bool) {
    // SAFETY: `sign_in` shows this window with a `SignIn`.
    if let Some(state) = unsafe { state::<SignIn>(hwnd) } {
        state.busy = busy;
    }
    for id in [USERNAME, PASSWORD, IDOK.0, IDCANCEL.0] {
        // SAFETY: plain calls on a window of this thread.
        unsafe {
            if let Ok(control) = GetDlgItem(Some(hwnd), id) {
                let _ = EnableWindow(control, !busy);
            }
        }
    }
}

/// Sign in with what the fields say, on a thread of its own.
fn start(hwnd: HWND) {
    let username = text_of(hwnd, USERNAME).trim().to_owned();
    let password = text_of(hwnd, PASSWORD);
    if username.is_empty() || password.is_empty() {
        set_text(hwnd, STATE, "Enter your email and your password.");
        focus(
            hwnd,
            if username.is_empty() {
                USERNAME
            } else {
                PASSWORD
            },
        );
        return;
    }
    // SAFETY: `sign_in` shows this window with a `SignIn`.
    let Some(dirs) = unsafe { state::<SignIn>(hwnd) }.map(|state| state.dirs.clone()) else {
        return;
    };
    set_busy(hwnd, true);
    set_text(hwnd, STATE, "Signing in…");
    let window = hwnd.0 as isize;
    std::thread::spawn(move || {
        let done = attempt(&dirs, &username, &password, window);
        let done = Box::into_raw(Box::new(done));
        // SAFETY: the window waits for this message before it ends, and takes
        // the box back.
        let sent = unsafe {
            PostMessageW(
                Some(HWND(window as *mut c_void)),
                SIGNED_IN,
                WPARAM(0),
                LPARAM(done as isize),
            )
        };
        if sent.is_err() {
            // SAFETY: nobody else got the box.
            drop(unsafe { Box::from_raw(done) });
        }
    });
}

fn attempt(dirs: &AppDirs, username: &str, password: &str, window: isize) -> Done {
    account::sign_in(dirs, None, username, password, &Windows(window)).map_err(|error| {
        tracing::warn!(%error, "a sign-in failed");
        error.to_string()
    })
}

/// Asks in windows over the sign-in window.
struct Windows(isize);

impl Windows {
    fn owner(&self) -> HWND {
        HWND(self.0 as *mut c_void)
    }

    fn ask(&self, what: &str, secret: bool) -> pdfs_core::Result<Zeroizing<String>> {
        ask(self.owner(), what, secret)
            .ok_or_else(|| pdfs_core::Error::Other("The sign-in was cancelled.".into()))
    }
}

impl Ask for Windows {
    fn totp(&self) -> pdfs_core::Result<String> {
        let code = self.ask("Enter the 6-digit code from your authenticator app.", false)?;
        Ok(code.trim().to_owned())
    }

    fn mailbox(&self, attempt: u32) -> pdfs_core::Result<Mailbox> {
        let what = if attempt == 0 {
            "This account has a separate mailbox password. It is kept in Windows Credential Manager."
        } else {
            "That mailbox password did not unlock the account. Try again."
        };
        Ok(Mailbox {
            password: self.ask(what, true)?,
            remember: true,
        })
    }

    fn captcha(&self, url: &str) -> pdfs_core::Result<()> {
        open(url);
        let solved = confirm(
            self.owner(),
            "Proton asks for a CAPTCHA before it accepts this sign-in. The page is open in your \
             browser.\n\nChoose OK once the page says you are verified.",
        );
        if solved {
            Ok(())
        } else {
            Err(pdfs_core::Error::Other("The sign-in was cancelled.".into()))
        }
    }
}

struct Question {
    answer: Option<Zeroizing<String>>,
}

/// Ask for one line. `None` when the user cancelled.
fn ask(owner: HWND, what: &str, secret: bool) -> Option<Zeroizing<String>> {
    let mut question = Question { answer: None };
    let style = if secret { SECRET } else { FIELD };
    let template = dialog(
        TITLE,
        FRAME,
        210,
        76,
        &[
            label(Rect(12, 10, 186, 18), what),
            field(ANSWER, style, Rect(12, 32, 186, 13)),
            button(IDOK, Rect(92, 54, 50, 14), "OK"),
            button(IDCANCEL, Rect(148, 54, 50, 14), "Cancel"),
        ],
    );
    show(Some(owner), &template, &mut question, Some(asking));
    question.answer
}

unsafe extern "system" fn asking(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    match message {
        WM_INITDIALOG => {
            begin(hwnd, lparam);
            1
        }
        WM_COMMAND => {
            let id = MESSAGEBOX_RESULT((wparam.0 & 0xffff) as i32);
            if id == IDOK {
                let answer = text_of(hwnd, ANSWER);
                if answer.trim().is_empty() {
                    return 1;
                }
                // SAFETY: `ask` shows this procedure with a `Question`.
                if let Some(question) = unsafe { state::<Question>(hwnd) } {
                    question.answer = Some(answer);
                }
            }
            if id == IDOK || id == IDCANCEL {
                // SAFETY: the dialog is this one.
                let _ = unsafe { EndDialog(hwnd, 0) };
            }
            1
        }
        _ => 0,
    }
}
