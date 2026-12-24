//! The command line of `pdfs-host`. Its commands have the names they have in
//! the `pdfs` command of the Linux client.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use pdfs_core::control::ShareEntryKind;

use crate::settings::parse_rate;

/// Serves the Proton Drive folder, and asks the running host.
#[derive(Debug, Parser)]
#[command(
    name = "pdfs-host",
    version,
    args_conflicts_with_subcommands = true,
    disable_help_subcommand = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
    #[command(flatten)]
    pub run: RunArgs,
}

#[derive(Debug, Default, Args)]
pub struct RunArgs {
    /// The folder to serve. `Proton Drive` in the profile folder when left out.
    #[arg(long, value_name = "FOLDER")]
    pub root: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Serve the folder until `stop` or Ctrl+C. The default.
    Run(RunArgs),
    /// Sign in to Proton and keep the session in Windows Credential Manager.
    Login {
        /// Sign in to another server, by its address.
        #[arg(long, value_name = "URL")]
        server: Option<String>,
        username: Option<String>,
    },
    /// Forget the session.
    Logout,
    /// Show what the host is doing.
    Status,
    /// Keep a file or folder on this device.
    Pin { path: String },
    /// Free the space of a file or folder.
    Unpin { path: String },
    /// List what is kept on this device.
    Pins,
    /// Hold changes back until `resume`.
    Pause,
    /// Let changes go to Drive again.
    Resume,
    /// Show what was sent to Drive lately, newest first.
    Activity {
        /// How many entries to show at most.
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Cap uploads and downloads, or show the caps.
    Limit {
        /// Bytes per second, with K, M or G, such as `500K`. `0` for no limit.
        #[arg(long, value_name = "RATE", value_parser = parse_rate)]
        up: Option<u64>,
        /// The same for downloads.
        #[arg(long, value_name = "RATE", value_parser = parse_rate)]
        down: Option<u64>,
    },
    /// Search the names of files and folders that were listed on this device.
    Search {
        query: String,
        /// How many results to show at most.
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// List what is in the trash, with the uids `restore` and `delete-forever`
    /// take.
    Trash {
        /// List what a trashed folder holds, by its uid.
        #[arg(long, value_name = "UID")]
        folder: Option<String>,
    },
    /// Put trashed items back where they were.
    Restore {
        #[arg(required = true, value_name = "UID")]
        uids: Vec<String>,
    },
    /// Permanently delete trashed items. This cannot be undone.
    DeleteForever {
        #[arg(required = true, value_name = "UID")]
        uids: Vec<String>,
    },
    /// Permanently delete everything in the trash. This cannot be undone.
    EmptyTrash,
    /// See and restore earlier versions of a file.
    Versions {
        #[command(subcommand)]
        action: Versions,
    },
    /// Share a file or folder by email.
    Share {
        path: String,
        #[arg(required = true, value_name = "EMAIL")]
        emails: Vec<String>,
        #[arg(long, value_enum, default_value = "viewer")]
        role: Role,
        /// A message for the invitation.
        #[arg(long)]
        message: Option<String>,
    },
    /// List who a file or folder is shared with, and its public link.
    Members { path: String },
    /// Change the role of a member or an invitation.
    ShareRole {
        path: String,
        /// The id from `members`.
        id: String,
        #[arg(value_enum)]
        kind: EntryKind,
        #[arg(value_enum)]
        role: Role,
    },
    /// Stop sharing a file or folder, or remove one member or invitation.
    Unshare {
        path: String,
        /// The id from `members`. Without one, everybody and the public link.
        #[arg(requires = "kind")]
        id: Option<String>,
        #[arg(value_enum)]
        kind: Option<EntryKind>,
    },
    /// Make or remove the public link of a file or folder.
    PublicLink {
        #[command(subcommand)]
        action: PublicLink,
    },
    /// List what you share with others.
    Shared,
    /// List what others share with you, or a folder in it.
    SharedWithMe { uid: Option<String> },
    /// Download a file others share with you.
    SharedGet {
        uid: String,
        /// Where to write it. It must not exist yet.
        dest: PathBuf,
    },
    /// Leave something others share with you.
    Leave { uid: String },
    /// See, accept or reject invitations.
    Invitations {
        #[command(subcommand)]
        action: Invitations,
    },
    /// End the running host.
    Stop,
    /// Set the folder of an earlier account aside.
    Reset,
    /// Turn the folder back into a plain one. The uninstaller runs this.
    Unregister,
}

#[derive(Debug, Subcommand)]
pub enum Versions {
    /// List the versions of a file. `*` marks the current one.
    List { path: String },
    /// Make an earlier version the current one.
    Restore { path: String, id: String },
    /// Write an earlier version to another file.
    Save {
        path: String,
        id: String,
        /// Where to write it. It must not exist yet.
        dest: PathBuf,
    },
    /// Permanently delete an earlier version. This cannot be undone.
    Rm { path: String, id: String },
}

#[derive(Debug, Subcommand)]
pub enum PublicLink {
    /// Make a public link and print it.
    Create {
        path: String,
        #[arg(long, value_enum, default_value = "viewer")]
        role: LinkRole,
        /// Ask for a password as well.
        #[arg(long)]
        password: Option<String>,
        /// When the link ends, in seconds since 1970.
        #[arg(long)]
        expires: Option<i64>,
    },
    /// Remove a public link.
    Remove {
        path: String,
        /// The id from `members`.
        id: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum Invitations {
    List,
    Accept { id: String },
    Reject { id: String },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Role {
    Viewer,
    Editor,
    Admin,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Role::Viewer => "viewer",
            Role::Editor => "editor",
            Role::Admin => "admin",
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum LinkRole {
    Viewer,
    Editor,
}

impl LinkRole {
    pub fn name(self) -> &'static str {
        match self {
            LinkRole::Viewer => "viewer",
            LinkRole::Editor => "editor",
        }
    }
}

/// What `members` lists.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum EntryKind {
    /// Somebody who accepted.
    Member,
    /// An invitation to a Proton user.
    Proton,
    /// An invitation to somebody without a Proton account.
    External,
}

impl From<EntryKind> for ShareEntryKind {
    fn from(kind: EntryKind) -> Self {
        match kind {
            EntryKind::Member => ShareEntryKind::Member,
            EntryKind::Proton => ShareEntryKind::ProtonInvite,
            EntryKind::External => ShareEntryKind::ExternalInvite,
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory as _;

    use super::*;

    fn parse(line: &str) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("pdfs-host").chain(line.split_whitespace()))
    }

    fn command(line: &str) -> Command {
        parse(line).unwrap().command.expect("a command")
    }

    #[test]
    fn the_command_line_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn no_command_runs() {
        let cli = parse("").unwrap();
        assert!(cli.command.is_none() && cli.run.root.is_none());
        assert!(parse("--root D:\\Drive").unwrap().run.root.is_some());
        assert!(matches!(
            command("run --root D:\\Drive"),
            Command::Run(RunArgs { root: Some(_) })
        ));
    }

    #[test]
    fn login_takes_a_server_and_a_username() {
        let Command::Login { server, username } =
            command("login --server https://axion.example me")
        else {
            panic!("not a login");
        };
        assert_eq!(server.as_deref(), Some("https://axion.example"));
        assert_eq!(username.as_deref(), Some("me"));
    }

    #[test]
    fn what_does_not_belong_is_refused() {
        for line in [
            "logout --root x",
            "--root x pin a",
            "run --server x",
            "login a b",
            "--verbose",
            "pin",
            "stop now",
            "limit 2M",
            "limit --up fast",
            "restore",
            "share a.txt",
            "share a.txt b@example.org --role owner",
            "public-link create a.txt --role admin",
            // An id says nothing without its kind.
            "unshare a.txt some-id",
        ] {
            assert!(parse(line).is_err(), "{line}");
        }
    }

    #[test]
    fn commands_take_what_they_need() {
        assert!(matches!(command("pin docs"), Command::Pin { path } if path == "docs"));
        assert!(matches!(
            command("limit --up 2M"),
            Command::Limit {
                up: Some(2_097_152),
                down: None
            }
        ));
        assert!(matches!(command("restore a~b c~d"), Command::Restore { uids } if uids.len() == 2));
        assert!(matches!(
            command("versions save a.txt id old.txt"),
            Command::Versions {
                action: Versions::Save { .. }
            }
        ));
        assert!(matches!(
            command("unshare a.txt"),
            Command::Unshare { id: None, .. }
        ));
        assert!(matches!(
            command("unshare a.txt id proton"),
            Command::Unshare {
                id: Some(_),
                kind: Some(EntryKind::Proton),
                ..
            }
        ));
    }
}
