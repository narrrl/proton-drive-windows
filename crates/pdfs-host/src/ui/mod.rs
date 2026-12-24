//! What the user sees of the host besides the folder: the icon in the
//! notification area with its menu, and the sign-in window. Plain Win32
//! windows, so it needs no graphics driver and screen readers can read it.
//!
//! [`look`], [`ico`] and [`template`] hold what does not need Windows.

#![cfg_attr(not(windows), allow(dead_code))]

mod ico;
pub mod look;
#[cfg(windows)]
mod signin;
mod template;
#[cfg(windows)]
pub mod tray;
