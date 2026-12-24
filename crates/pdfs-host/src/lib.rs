//! `pdfs-host`: the per-user process that serves the Proton Drive sync root
//! on Windows.
//!
//! - `pdfs-host login` signs in and keeps the session in Windows Credential
//!   Manager.
//! - `pdfs-host logout` forgets it.
//! - `pdfs-host` (or `pdfs-host run`) serves the sync root until Ctrl+C,
//!   `pdfs-host stop`, or the end of the user's session. One runs per user;
//!   a second one exits. `pdfs-hostw` does the same with an icon in the
//!   notification area and no console; it is what starts at sign-in.
//! - `pdfs-host pause` holds changes back until `pdfs-host resume`.
//! - `pdfs-host trash`, `versions`, `share`, `search` and others ask the
//!   running host; [`args`] has them all.
//! - `pdfs-host stop` ends the running host; `pdfs-host unregister` also
//!   turns the sync root back into a plain folder, for the uninstaller.
//! - `pdfs-host reset` sets the folder of an earlier account aside.
//!
//! The log goes to stderr and to `host.log` in the state folder, under
//! `%LOCALAPPDATA%`.

mod account;
mod activity;
mod args;
mod cli;
#[cfg(windows)]
mod control;
#[cfg(windows)]
mod link;
mod log;
#[cfg(windows)]
mod pause;
#[cfg(windows)]
mod run;
#[cfg(windows)]
mod service;
#[cfg(any(windows, test))]
mod services;
mod settings;
#[cfg(windows)]
mod single;
#[cfg(any(windows, test))]
mod trash;
mod ui;
#[cfg(any(windows, test))]
mod update;

use std::path::PathBuf;

use anyhow::Result;
#[cfg(not(windows))]
use anyhow::bail;
use clap::Parser as _;

use crate::args::{Cli, Command, RunArgs};

/// The console binary: the command its arguments name.
pub fn main() -> Result<()> {
    let cli = Cli::parse();
    let dirs = pdfs_core::config::AppDirs::new()?;
    match cli.command.unwrap_or(Command::Run(cli.run)) {
        Command::Run(RunArgs { root }) => {
            log::to_file(&dirs.state_dir())?;
            serve(&dirs, root)
        }
        Command::Login { server, username } => {
            log::to_stderr();
            account::login(&dirs, server, username)
        }
        Command::Logout => {
            log::to_stderr();
            account::logout()
        }
        Command::Stop => {
            log::to_stderr();
            stop()
        }
        Command::Reset => {
            log::to_stderr();
            reset(&dirs)
        }
        Command::Unregister => {
            log::to_stderr();
            unregister(&dirs)
        }
        command => cli::ask_host(&dirs, command),
    }
}

/// Start the windowless host installed next to this binary, in place of one
/// that runs on an older session. Without one (a build run from the source
/// tree), say how to start the host.
#[cfg(windows)]
fn start_host() {
    let windowless = std::env::current_exe()
        .ok()
        .map(|exe| exe.with_file_name("pdfs-hostw.exe"))
        .filter(|path| path.exists());
    let Some(windowless) = windowless else {
        println!("Run `pdfs-host` to serve the Proton Drive folder.");
        return;
    };
    if let Err(error) = single::stop() {
        eprintln!("warning: the running host did not stop: {error:#}");
    }
    match std::process::Command::new(&windowless)
        .arg("--background")
        .spawn()
    {
        Ok(_) => println!("The Proton Drive folder is being served."),
        Err(error) => eprintln!("warning: {} did not start: {error}", windowless.display()),
    }
}

#[cfg(not(windows))]
fn start_host() {}

/// The windowless binary: serve the sync root at its usual place, with an icon
/// in the notification area, logging to the file only. `--background` is how
/// Windows starts it at sign-in: it opens no window by itself.
pub fn main_windowless() -> Result<()> {
    let dirs = pdfs_core::config::AppDirs::new()?;
    log::to_file(&dirs.state_dir())?;
    let background = std::env::args().any(|arg| arg == "--background");
    let ended = windowless(dirs, background);
    if let Err(error) = &ended {
        tracing::error!("{error:#}");
    }
    ended
}

#[cfg(windows)]
fn windowless(dirs: pdfs_core::config::AppDirs, background: bool) -> Result<()> {
    let Some(_instance) = single::claim()? else {
        tracing::info!("pdfs-host already runs for this user");
        if !background {
            ui::tray::show_running();
        }
        return Ok(());
    };
    ui::tray::run(dirs, background)
}

#[cfg(not(windows))]
fn windowless(_dirs: pdfs_core::config::AppDirs, _background: bool) -> Result<()> {
    bail!("pdfs-host serves a Cloud Files sync root, which only Windows has")
}

#[cfg(windows)]
fn stop() -> Result<()> {
    if single::stop()? {
        println!("pdfs-host has stopped.");
    } else {
        println!("pdfs-host is not running.");
    }
    Ok(())
}

#[cfg(windows)]
fn unregister(dirs: &pdfs_core::config::AppDirs) -> Result<()> {
    single::stop()?;
    run::unregister(dirs)
}

#[cfg(windows)]
fn reset(dirs: &pdfs_core::config::AppDirs) -> Result<()> {
    single::stop()?;
    let aside = run::reset(dirs)?;
    if aside.exists() {
        println!("The earlier folder is kept as {}.", aside.display());
    }
    println!("The next start makes a new folder.");
    Ok(())
}

#[cfg(not(windows))]
fn reset(_dirs: &pdfs_core::config::AppDirs) -> Result<()> {
    bail!("pdfs-host runs only on Windows")
}

#[cfg(not(windows))]
fn stop() -> Result<()> {
    bail!("pdfs-host runs only on Windows")
}

#[cfg(not(windows))]
fn unregister(_dirs: &pdfs_core::config::AppDirs) -> Result<()> {
    bail!("pdfs-host runs only on Windows")
}

#[cfg(windows)]
fn serve(dirs: &pdfs_core::config::AppDirs, root: Option<PathBuf>) -> Result<()> {
    let Some(_instance) = single::claim()? else {
        tracing::info!("pdfs-host already runs for this user");
        return Ok(());
    };
    let (ends, ended) = std::sync::mpsc::channel();
    run::stop_when_asked(ends)?;
    run::run(dirs, root, &ended, |_| {})?;
    Ok(())
}

#[cfg(not(windows))]
fn serve(_dirs: &pdfs_core::config::AppDirs, _root: Option<PathBuf>) -> Result<()> {
    bail!("pdfs-host serves a Cloud Files sync root, which only Windows has")
}
