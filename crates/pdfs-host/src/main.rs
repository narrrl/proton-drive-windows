//! `pdfs-host`: the per-user process that serves the Proton Drive sync root
//! on Windows.
//!
//! - `pdfs-host login` signs in and keeps the session in Windows Credential
//!   Manager.
//! - `pdfs-host logout` forgets it.
//! - `pdfs-host` (or `pdfs-host run`) serves the sync root until Ctrl+C or
//!   the end of the user's session. One runs per user; a second one exits.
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
mod run;
#[cfg(windows)]
mod single;

use std::path::PathBuf;

use anyhow::{Result, bail};

const USAGE: &str = "\
usage: pdfs-host [run] [--root <folder>]
       pdfs-host login [--server <url>] [<username>]
       pdfs-host logout
       pdfs-host status
       pdfs-host pin <path>
       pdfs-host unpin <path>
       pdfs-host pins";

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
            "-h" | "--help" => bail!("{USAGE}"),
            _ if command.is_none()
                && matches!(
                    arg.as_str(),
                    "run" | "login" | "logout" | "status" | "pin" | "unpin" | "pins"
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
        "pin" if positional.len() == 1 => Command::Pin {
            path: positional.remove(0),
        },
        "unpin" if positional.len() == 1 => Command::Unpin {
            path: positional.remove(0),
        },
        _ => bail!("{USAGE}"),
    })
}

fn main() -> Result<()> {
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
        Command::Status => cli::status(&dirs),
        Command::Pins => cli::pins(&dirs),
        Command::Pin { path } => cli::pin(&dirs, path, true),
        Command::Unpin { path } => cli::pin(&dirs, path, false),
        Command::Run { root } => {
            log::to_file(&dirs.state_dir())?;
            serve(&dirs, root)
        }
    }
}

#[cfg(windows)]
fn serve(dirs: &pdfs_core::config::AppDirs, root: Option<PathBuf>) -> Result<()> {
    let Some(_instance) = single::claim()? else {
        tracing::info!("pdfs-host already runs for this user");
        return Ok(());
    };
    run::run(dirs, root)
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
    }
}
