//! The trash window: what is in the trash, with buttons to put it back or to
//! delete it for good.
//!
//! Every question to the host can wait for the network, so a thread asks and
//! posts [`ANSWERED`]. Until then the list is disabled, which is also how the
//! window knows that it waits.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use pdfs_core::control::{DirEntry, Request, Response};
use pdfs_core::timestamp::now_secs;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetKeyState, IsWindowEnabled, VK_A, VK_CONTROL,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PWSTR;

use super::template::{Class, Control, Rect, dialog};
use super::tray::{confirm, wide};
use super::window::{FRAME, begin, button, focus, named, set_text, show, state};
use crate::trash::{COLUMNS, count, question, row, sentence};

/// Answers a request, from any thread.
pub type Ask = Arc<dyn Fn(Request) -> Response + Send + Sync>;

const LIST: i32 = 101;
const RESTORE: MESSAGEBOX_RESULT = MESSAGEBOX_RESULT(102);
const DELETE: MESSAGEBOX_RESULT = MESSAGEBOX_RESULT(103);
const EMPTY: MESSAGEBOX_RESULT = MESSAGEBOX_RESULT(104);
const STATE: i32 = 105;

/// The host answered.
const ANSWERED: u32 = WM_APP + 1;

struct Trash {
    ask: Ask,
    entries: Vec<DirEntry>,
    answers: (Sender<Response>, Receiver<Response>),
    /// What was asked for last is the list itself.
    listing: bool,
    /// How the last change went, shown once the list is new.
    outcome: Option<String>,
}

/// Show the trash until the user closes it.
pub fn browse(owner: HWND, ask: Ask) {
    let classes = INITCOMMONCONTROLSEX {
        dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_LISTVIEW_CLASSES,
    };
    // SAFETY: `classes` is as large as it says and outlives the call.
    let _ = unsafe { InitCommonControlsEx(&classes) };
    let mut trash = Trash {
        ask,
        entries: Vec::new(),
        answers: channel(),
        listing: true,
        outcome: None,
    };
    let list = Control {
        class: Class::List,
        id: LIST as u32,
        style: LVS_REPORT | LVS_SHOWSELALWAYS | LVS_NOSORTHEADER | WS_BORDER.0 | WS_TABSTOP.0,
        ex_style: 0,
        at: Rect(12, 10, 376, 170),
        text: "Trash",
    };
    let template = dialog(
        "Proton Drive trash",
        FRAME,
        400,
        224,
        &[
            list,
            named(STATE, Rect(12, 185, 376, 9), ""),
            button(RESTORE, Rect(12, 202, 60, 14), "&Restore"),
            button(DELETE, Rect(76, 202, 80, 14), "&Delete forever…"),
            button(EMPTY, Rect(160, 202, 70, 14), "&Empty trash…"),
            button(IDCANCEL, Rect(338, 202, 50, 14), "Close"),
        ],
    );
    show(Some(owner), &template, &mut trash, Some(procedure));
}

unsafe extern "system" fn procedure(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    match message {
        WM_INITDIALOG => {
            begin(hwnd, lparam);
            add_columns(hwnd);
            ask(hwnd, Request::ListTrash);
            1
        }
        ANSWERED => {
            answered(hwnd);
            1
        }
        WM_NOTIFY => {
            // SAFETY: Windows gives a notification that lives as long as the
            // call, of the type its code says.
            unsafe {
                let header = &*(lparam.0 as *const NMHDR);
                if header.idFrom == LIST as usize {
                    match header.code {
                        LVN_ITEMCHANGED => enable_buttons(hwnd),
                        LVN_KEYDOWN => {
                            let key = (*(lparam.0 as *const NMLVKEYDOWN)).wVKey;
                            if key == VK_A.0 && GetKeyState(i32::from(VK_CONTROL.0)) < 0 {
                                select_all(hwnd);
                            }
                        }
                        _ => {}
                    }
                }
            }
            0
        }
        WM_COMMAND => {
            match MESSAGEBOX_RESULT((wparam.0 & 0xffff) as i32) {
                RESTORE => {
                    let uids = chosen(hwnd).into_iter().map(|entry| entry.uid).collect();
                    ask(hwnd, Request::Restore { uids });
                }
                DELETE => {
                    let entries = chosen(hwnd);
                    let text = question(&entries.iter().collect::<Vec<_>>());
                    if !entries.is_empty() && confirm(hwnd, &text) {
                        let uids = entries.into_iter().map(|entry| entry.uid).collect();
                        ask(hwnd, Request::DeleteForever { uids });
                    }
                }
                EMPTY => {
                    let text = "Permanently delete everything in the trash?\n\nThis cannot be \
                                undone.";
                    if confirm(hwnd, text) {
                        ask(hwnd, Request::EmptyTrash);
                    }
                }
                IDCANCEL => {
                    // SAFETY: the dialog is this one.
                    let _ = unsafe { EndDialog(hwnd, 0) };
                }
                _ => {}
            }
            1
        }
        _ => 0,
    }
}

fn send(hwnd: HWND, message: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: the list is this thread's; what `lparam` points to outlives the
    // call, as every caller has it in a local.
    unsafe { SendDlgItemMessageW(hwnd, LIST, message, WPARAM(wparam), LPARAM(lparam)) }.0
}

fn enable(hwnd: HWND, id: i32, enabled: bool) {
    // SAFETY: plain calls on a window of this thread.
    unsafe {
        if let Ok(control) = GetDlgItem(Some(hwnd), id) {
            let _ = EnableWindow(control, enabled);
        }
    }
}

/// Whether an answer is still to come.
fn waits(hwnd: HWND) -> bool {
    // SAFETY: plain calls on a window of this thread.
    unsafe { GetDlgItem(Some(hwnd), LIST).is_ok_and(|list| !IsWindowEnabled(list).as_bool()) }
}

/// Offer what can be done with the list and what is selected in it. Runs for
/// every notification of the list, so it leaves the window's state alone.
fn enable_buttons(hwnd: HWND) {
    let ready = !waits(hwnd);
    let selected = send(hwnd, LVM_GETSELECTEDCOUNT, 0, 0) > 0;
    enable(hwnd, RESTORE.0, ready && selected);
    enable(hwnd, DELETE.0, ready && selected);
    enable(
        hwnd,
        EMPTY.0,
        ready && send(hwnd, LVM_GETITEMCOUNT, 0, 0) > 0,
    );
}

/// Have a thread ask the host. The window hears of the answer.
fn ask(hwnd: HWND, request: Request) {
    if waits(hwnd) {
        return;
    }
    let listing = matches!(request, Request::ListTrash);
    enable(hwnd, LIST, false);
    enable_buttons(hwnd);
    let doing = if listing { "Loading…" } else { "Working…" };
    set_text(hwnd, STATE, doing);
    // SAFETY: `browse` shows this window with a `Trash`.
    let Some(trash) = (unsafe { state::<Trash>(hwnd) }) else {
        return;
    };
    trash.listing = listing;
    let (ask, answers) = (trash.ask.clone(), trash.answers.0.clone());
    let window = hwnd.0 as usize;
    std::thread::spawn(move || {
        // Without a window there is nobody to tell; the change is made anyway.
        if answers.send(ask(request)).is_ok() {
            let hwnd = HWND(window as *mut _);
            // SAFETY: a post to a window that is gone fails and does nothing.
            let _ = unsafe { PostMessageW(Some(hwnd), ANSWERED, WPARAM(0), LPARAM(0)) };
        }
    });
}

fn answered(hwnd: HWND) {
    // SAFETY: `browse` shows this window with a `Trash`.
    let Some(trash) = (unsafe { state::<Trash>(hwnd) }) else {
        return;
    };
    let Ok(answer) = trash.answers.1.try_recv() else {
        return;
    };
    let listing = trash.listing;
    match answer {
        Response::Entries { mut entries } => {
            entries.sort_by(|a, b| (b.trashed_at, &a.name).cmp(&(a.trashed_at, &b.name)));
            let now = now_secs();
            let rows: Vec<_> = entries.iter().map(|entry| row(entry, now)).collect();
            trash.entries = entries;
            let said = trash.outcome.take();
            fill(hwnd, &rows);
            let text = match said {
                Some(outcome) if !rows.is_empty() => {
                    format!("{outcome} {} left.", count(rows.len()))
                }
                Some(outcome) => format!("{outcome} {}", count(0)),
                None => count(rows.len()),
            };
            set_text(hwnd, STATE, &text);
        }
        Response::Ok { message } | Response::Error { message, .. } if !listing => {
            // Part of a failed change may have been made, so the list is read
            // again either way.
            trash.outcome = Some(sentence(&message));
            enable(hwnd, LIST, true);
            return ask(hwnd, Request::ListTrash);
        }
        Response::Error { message, .. } => {
            let text = match trash.outcome.take() {
                Some(outcome) => format!("{outcome} {}", sentence(&message)),
                None => sentence(&message),
            };
            set_text(hwnd, STATE, &text);
        }
        _ => set_text(hwnd, STATE, "The trash could not be read."),
    }
    enable(hwnd, LIST, true);
    enable_buttons(hwnd);
    // A control that is disabled loses the keyboard.
    focus(hwnd, LIST);
}

fn add_columns(hwnd: HWND) {
    let styles = LVS_EX_FULLROWSELECT | LVS_EX_LABELTIP | LVS_EX_DOUBLEBUFFER;
    send(
        hwnd,
        LVM_SETEXTENDEDLISTVIEWSTYLE,
        styles as usize,
        styles as isize,
    );
    let mut area = RECT::default();
    // SAFETY: plain calls on a window of this thread, into a local.
    let width = unsafe {
        if let Ok(list) = GetDlgItem(Some(hwnd), LIST) {
            let _ = GetClientRect(list, &mut area);
        }
        area.right - GetSystemMetrics(SM_CXVSCROLL)
    };
    for (n, (title, share)) in COLUMNS.into_iter().enumerate() {
        let mut title = wide(title);
        let column = LVCOLUMNW {
            mask: LVCF_TEXT | LVCF_WIDTH,
            cx: width * share / 100,
            pszText: PWSTR(title.as_mut_ptr()),
            ..Default::default()
        };
        send(
            hwnd,
            LVM_INSERTCOLUMNW,
            n,
            std::ptr::from_ref(&column) as isize,
        );
    }
}

fn fill(hwnd: HWND, rows: &[[String; 4]]) {
    send(hwnd, WM_SETREDRAW, 0, 0);
    send(hwnd, LVM_DELETEALLITEMS, 0, 0);
    for (n, row) in rows.iter().enumerate() {
        for (column, text) in row.iter().enumerate() {
            let mut text = wide(text);
            let item = LVITEMW {
                mask: LVIF_TEXT,
                iItem: n as i32,
                iSubItem: column as i32,
                pszText: PWSTR(text.as_mut_ptr()),
                ..Default::default()
            };
            let message = match column {
                0 => LVM_INSERTITEMW,
                _ => LVM_SETITEMW,
            };
            send(hwnd, message, 0, std::ptr::from_ref(&item) as isize);
        }
    }
    send(hwnd, WM_SETREDRAW, 1, 0);
}

fn select_all(hwnd: HWND) {
    let item = LVITEMW {
        state: LVIS_SELECTED,
        stateMask: LVIS_SELECTED,
        ..Default::default()
    };
    // -1 stands for every item.
    send(
        hwnd,
        LVM_SETITEMSTATE,
        usize::MAX,
        std::ptr::from_ref(&item) as isize,
    );
}

/// The items that are selected.
fn chosen(hwnd: HWND) -> Vec<DirEntry> {
    let mut at = Vec::new();
    let mut last = -1;
    loop {
        last = send(hwnd, LVM_GETNEXTITEM, last as usize, LVNI_SELECTED as isize);
        let Ok(n) = usize::try_from(last) else { break };
        at.push(n);
    }
    // SAFETY: `browse` shows this window with a `Trash`.
    let Some(trash) = (unsafe { state::<Trash>(hwnd) }) else {
        return Vec::new();
    };
    at.iter()
        .filter_map(|&n| trash.entries.get(n).cloned())
        .collect()
}
