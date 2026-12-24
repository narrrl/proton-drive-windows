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
//! - `pdfs-host stop` ends the running host; `pdfs-host unregister` also
//!   turns the sync root back into a plain folder, for the uninstaller.
//! - `pdfs-host reset` sets the folder of an earlier account aside.
//!
//! The log goes to stderr and to `host.log` in the state folder, under
//! `%LOCALAPPDATA%`.

mod account;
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
#[cfg(windows)]
mod single;
mod ui;

use std::path::PathBuf;

use anyhow::{Result, bail};

const USAGE: &str = "\
usage: pdfs-host [run] [--root <folder>]
       pdfs-host login [--server <url>] [<username>]
       pdfs-host logout
       pdfs-host status
       pdfs-host pin <path>
       pdfs-host unpin <path>
       pdfs-host pins
       pdfs-host pause
       pdfs-host resume
       pdfs-host stop
       pdfs-host reset
       pdfs-host unregister
       pdfs-host --version";

enum Command {
    Run {
        root: Option<PathBuf>,
    },
    Login {
        server: Option<String>,
        username: Option<String>,
    },
    Logout,
    Status,
    Pin {
        path: String,
    },
    Unpin {
        path: String,
    },
    Pins,
    Pause,
    Resume,
    Stop,
    Reset,
    Unregister,
    Help,
    Version,
}

fn parse(mut args: impl Iterator<Item = String>) -> Result<Command> {
    let mut command = None::<String>;
    let mut root = None;
    let mut server = None;
    let mut positional = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--root" => root = args.next().map(PathBuf::from),
            "--server" => server = args.next(),
            "-h" | "--help" => return Ok(Command::Help),
            "-V" | "--version" => return Ok(Command::Version),
            _ if command.is_none()
                && matches!(
                    arg.as_str(),
                    "run"
                        | "login"
                        | "logout"
                        | "status"
                        | "pin"
                        | "unpin"
                        | "pins"
                        | "pause"
                        | "resume"
                        | "stop"
                        | "reset"
                        | "unregister"
                ) =>
            {
                command = Some(arg)
            }
            _ if arg.starts_with('-') => bail!("unknown option {arg}\n{USAGE}"),
            _ => positional.push(arg),
        }
    }
    let too_many = |n: usize| positional.len() > n;
    Ok(match command.as_deref().unwrap_or("run") {
        "login" if !too_many(1) && root.is_none() => Command::Login {
            server,
            username: positional.pop(),
        },
        "logout" if !too_many(0) && root.is_none() && server.is_none() => Command::Logout,
        "run" if !too_many(0) && server.is_none() => Command::Run { root },
        _ if root.is_some() || server.is_some() => bail!("{USAGE}"),
        "status" if positional.is_empty() => Command::Status,
        "pins" if positional.is_empty() => Command::Pins,
        "pause" if positional.is_empty() => Command::Pause,
        "resume" if positional.is_empty() => Command::Resume,
        "stop" if positional.is_empty() => Command::Stop,
        "reset" if positional.is_empty() => Command::Reset,
        "unregister" if positional.is_empty() => Command::Unregister,
        "pin" if positional.len() == 1 => Command::Pin {
            path: positional.remove(0),
        },
        "unpin" if positional.len() == 1 => Command::Unpin {
            path: positional.remove(0),
        },
        _ => bail!("{USAGE}"),
    })
}

/// The console binary: the command its arguments name.
pub fn main() -> Result<()> {
    let command = parse(std::env::args().skip(1))?;
    let dirs = pdfs_core::config::AppDirs::new()?;
    match command {
        Command::Login { server, username } => {
            log::to_stderr();
            account::login(&dirs, server, username)
        }
        Command::Logout => {
            log::to_stderr();
            account::logout()
        }
        Command::Help => {
            println!("{USAGE}");
            Ok(())
        }
        Command::Version => {
            println!("pdfs-host {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Command::Status => cli::status(&dirs),
        Command::Pins => cli::pins(&dirs),
        Command::Pin { path } => cli::pin(&dirs, path, true),
        Command::Unpin { path } => cli::pin(&dirs, path, false),
        Command::Pause => cli::pause(&dirs, true),
        Command::Resume => cli::pause(&dirs, false),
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
        Command::Run { root } => {
            log::to_file(&dirs.state_dir())?;
            serve(&dirs, root)
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> impl Iterator<Item = String> {
        line.split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>()
            .into_iter()
    }

    #[test]
    fn no_command_runs() {
        assert!(matches!(parse(args("")), Ok(Command::Run { root: None })));
        assert!(matches!(
            parse(args("--root D:\\Drive")),
            Ok(Command::Run { root: Some(_) })
        ));
    }

    #[test]
    fn login_takes_a_server_and_a_username() {
        let Ok(Command::Login { server, username }) =
            parse(args("login --server https://axion.example me"))
        else {
            panic!("not a login");
        };
        assert_eq!(server.as_deref(), Some("https://axion.example"));
        assert_eq!(username.as_deref(), Some("me"));
    }

    #[test]
    fn options_that_do_not_belong_are_refused() {
        assert!(parse(args("logout --root x")).is_err());
        assert!(parse(args("run --server x")).is_err());
        assert!(parse(args("login a b")).is_err());
        assert!(parse(args("--verbose")).is_err());
        assert!(parse(args("pin")).is_err());
        assert!(parse(args("pin a --root x")).is_err());
    }

    #[test]
    fn pin_takes_one_path() {
        assert!(matches!(parse(args("pin docs")), Ok(Command::Pin { path }) if path == "docs"));
        assert!(matches!(
            parse(args("unpin a.txt")),
            Ok(Command::Unpin { .. })
        ));
        assert!(matches!(parse(args("status")), Ok(Command::Status)));
        assert!(matches!(parse(args("stop")), Ok(Command::Stop)));
        assert!(matches!(parse(args("unregister")), Ok(Command::Unregister)));
        assert!(matches!(parse(args("pause")), Ok(Command::Pause)));
        assert!(matches!(parse(args("resume")), Ok(Command::Resume)));
        assert!(matches!(parse(args("reset")), Ok(Command::Reset)));
        assert!(matches!(parse(args("--version")), Ok(Command::Version)));
        assert!(matches!(parse(args("pin --help")), Ok(Command::Help)));
        assert!(parse(args("stop now")).is_err());
    }
}
