//! What the user sees of the host besides the folder: the icon in the
//! notification area with its menu, the sign-in window, the trash and the settings.
//! Plain Win32 windows, so it needs no graphics driver and screen readers can read it.
//!
//! [`look`], [`ico`] and [`template`] hold what does not need Windows.

#![cfg_attr(not(windows), allow(dead_code))]

mod ico;
pub mod look;
#[cfg(windows)]
mod settings;
#[cfg(windows)]
mod signin;
mod template;
#[cfg(windows)]
mod trash;
#[cfg(windows)]
pub mod tray;
#[cfg(windows)]
mod window;
