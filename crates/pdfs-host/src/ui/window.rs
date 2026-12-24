//! What the windows of the tray are made of: labels, fields and buttons for a
//! [`dialog`](super::template::dialog), and reading and writing them.

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PCWSTR;
use zeroize::Zeroizing;

use super::template::{Class, Control, Rect};
use super::tray::{small_icon, wide};

pub const FRAME: u32 = WS_POPUP.0 | WS_CAPTION.0 | WS_SYSMENU.0 | DS_CENTER as u32;
pub const FIELD: u32 = WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32;
pub const SECRET: u32 = FIELD | ES_PASSWORD as u32;

pub fn label(at: Rect, text: &str) -> Control<'_> {
    named(0, at, text)
}

pub fn named(id: i32, at: Rect, text: &str) -> Control<'_> {
    Control {
        class: Class::Static,
        id: id as u32,
        style: 0,
        ex_style: 0,
        at,
        text,
    }
}

pub fn field(id: i32, style: u32, at: Rect) -> Control<'static> {
    Control {
        class: Class::Edit,
        id: id as u32,
        style,
        ex_style: 0,
        at,
        text: "",
    }
}

pub fn button(id: MESSAGEBOX_RESULT, at: Rect, text: &str) -> Control<'_> {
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

/// A box to tick, with its text.
pub fn tick_box(id: i32, at: Rect, text: &str) -> Control<'_> {
    Control {
        class: Class::Button,
        id: id as u32,
        style: BS_AUTOCHECKBOX as u32 | WS_TABSTOP.0,
        ex_style: 0,
        at,
        text,
    }
}

/// Show `template` until it ends, with `state` for its procedure.
pub fn show<T>(owner: Option<HWND>, template: &[u32], state: &mut T, procedure: DLGPROC) -> isize {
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
pub unsafe fn state<'a, T>(hwnd: HWND) -> Option<&'a mut T> {
    // SAFETY: set in WM_INITDIALOG to a `T` that outlives the dialog.
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut T).as_mut() }
}

pub fn begin(hwnd: HWND, lparam: LPARAM) {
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

pub fn text_of(hwnd: HWND, id: i32) -> Zeroizing<String> {
    let mut buffer = Zeroizing::new(vec![0u16; 1024]);
    // SAFETY: the control belongs to `hwnd`; the buffer outlives the call.
    let length = unsafe { GetDlgItemTextW(hwnd, id, &mut buffer) } as usize;
    Zeroizing::new(String::from_utf16_lossy(&buffer[..length]))
}

pub fn set_text(hwnd: HWND, id: i32, text: &str) {
    let text = wide(text);
    // SAFETY: `text` is NUL-terminated and outlives the call.
    let _ = unsafe { SetDlgItemTextW(hwnd, id, PCWSTR(text.as_ptr())) };
}

pub fn focus(hwnd: HWND, id: i32) {
    // SAFETY: plain calls on a window of this thread.
    unsafe {
        if let Ok(control) = GetDlgItem(Some(hwnd), id) {
            let _ = SetFocus(Some(control));
        }
    }
}

pub fn is_ticked(hwnd: HWND, id: i32) -> bool {
    // SAFETY: a plain message to a control of this thread.
    let state = unsafe { SendDlgItemMessageW(hwnd, id, BM_GETCHECK, WPARAM(0), LPARAM(0)) };
    state.0 != 0
}

pub fn set_ticked(hwnd: HWND, id: i32, ticked: bool) {
    // SAFETY: a plain message to a control of this thread.
    unsafe { SendDlgItemMessageW(hwnd, id, BM_SETCHECK, WPARAM(ticked.into()), LPARAM(0)) };
}
