//! The settings window.

use pdfs_core::config::AppDirs;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::template::{Rect, dialog};
use super::window::{
    FIELD, FRAME, begin, button, field, is_ticked, label, named, set_text, set_ticked, show, state,
    text_of, tick_box,
};
use crate::settings::{Fields, Settings};

const CACHE: i32 = 101;
const UPLOAD: i32 = 102;
const DOWNLOAD: i32 = 103;
const UPDATES: i32 = 104;
const STATE: i32 = 105;

struct Editing<'a> {
    dirs: &'a AppDirs,
    settings: Settings,
}

/// Show the settings. Returns them when the user saved them.
pub fn edit(owner: HWND, dirs: &AppDirs) -> Option<Settings> {
    let mut editing = Editing {
        dirs,
        settings: Settings::of(&dirs.load_config()),
    };
    let template = dialog(
        "Proton Drive settings",
        FRAME,
        236,
        186,
        &[
            label(Rect(12, 12, 150, 9), "&Cache for files read online, in GiB"),
            field(CACHE, FIELD, Rect(174, 10, 50, 13)),
            label(
                Rect(12, 25, 212, 18),
                "Files kept or downloaded in the folder do not count.",
            ),
            label(Rect(12, 46, 150, 9), "&Upload limit, in MiB per second"),
            field(UPLOAD, FIELD, Rect(174, 44, 50, 13)),
            label(Rect(12, 63, 150, 9), "&Download limit, in MiB per second"),
            field(DOWNLOAD, FIELD, Rect(174, 61, 50, 13)),
            label(
                Rect(12, 77, 212, 9),
                "0 means no limit, here and for the cache.",
            ),
            tick_box(
                UPDATES,
                Rect(12, 98, 212, 10),
                "&Tell me when a new version is out",
            ),
            label(
                Rect(23, 110, 201, 26),
                "Asks GitHub once a day. GitHub sees this PC's network address and the version of \
                 this app.",
            ),
            named(STATE, Rect(12, 140, 212, 18), ""),
            button(IDOK, Rect(118, 164, 50, 14), "Save"),
            button(IDCANCEL, Rect(174, 164, 50, 14), "Cancel"),
        ],
    );
    (show(Some(owner), &template, &mut editing, Some(procedure)) == 1).then_some(editing.settings)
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
            // SAFETY: `edit` shows this procedure with an `Editing`.
            if let Some(editing) = unsafe { state::<Editing>(hwnd) } {
                let fields = editing.settings.fields();
                set_text(hwnd, CACHE, &fields.cache);
                set_text(hwnd, UPLOAD, &fields.upload);
                set_text(hwnd, DOWNLOAD, &fields.download);
                set_ticked(hwnd, UPDATES, fields.update_check);
            }
            1
        }
        WM_COMMAND => {
            let id = MESSAGEBOX_RESULT((wparam.0 & 0xffff) as i32);
            if id == IDOK {
                match save(hwnd) {
                    Ok(()) => {
                        // SAFETY: the dialog is this one.
                        let _ = unsafe { EndDialog(hwnd, 1) };
                    }
                    Err(why) => set_text(hwnd, STATE, &why),
                }
            } else if id == IDCANCEL {
                // SAFETY: the dialog is this one.
                let _ = unsafe { EndDialog(hwnd, 0) };
            }
            1
        }
        _ => 0,
    }
}

/// Write what the window says to `config.json`.
fn save(hwnd: HWND) -> Result<(), String> {
    let text = |id| text_of(hwnd, id).to_string();
    let fields = Fields {
        cache: text(CACHE),
        upload: text(UPLOAD),
        download: text(DOWNLOAD),
        update_check: is_ticked(hwnd, UPDATES),
    };
    // SAFETY: `edit` shows this window with an `Editing`.
    let editing = unsafe { state::<Editing>(hwnd) }.ok_or("The window is closing.")?;
    let settings = editing.settings.changed(&fields)?;
    editing
        .dirs
        .update_config(|config| settings.put(config))
        .map_err(|error| format!("The settings could not be saved: {error}"))?;
    editing.settings = settings;
    Ok(())
}
