//! The commands that ask the running host over its control pipe.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use pdfs_core::config::AppDirs;
use pdfs_core::control::{DirEntry, Request, Response, RevisionInfo, ShareEntryKind, send};
use pdfs_core::timestamp::now_secs;

use crate::activity::line;
use crate::args::{Command, Invitations, PublicLink, Versions};
use crate::settings::{Settings, limits_text};

fn ask(dirs: &AppDirs, request: &Request) -> Result<Response> {
    match send(&dirs.control_socket(), request).context("pdfs-host is not running")? {
        Response::Error { message, .. } => bail!("{message}"),
        response => Ok(response),
    }
}

pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn status(dirs: &AppDirs) -> Result<()> {
    let status = ask(dirs, &Request::Status)?;
    let Some(text) = status_text(&status) else {
        bail!("pdfs-host gave an answer that is not a status");
    };
    print!("{text}");
    Ok(())
}

fn pause(dirs: &AppDirs, paused: bool) -> Result<()> {
    let request = Request::SetSyncPaused {
        paused,
        until: None,
    };
    if let Response::Ok { message } = ask(dirs, &request)? {
        println!("{message}");
    }
    Ok(())
}

/// What `status` prints, or `None` for an answer that is no status.
fn status_text(status: &Response) -> Option<String> {
    let Response::Status {
        username,
        mountpoint,
        pinned,
        used,
        budget,
        online,
        pending_uploads,
        pending_changes,
        failing_ops,
        failing_error,
        session_expired,
        paused,
        ..
    } = status
    else {
        return None;
    };
    let drive = match (session_expired, online) {
        (true, _) => "signed out by Proton; run `pdfs-host login`",
        (false, true) => "reachable",
        (false, false) => "not reachable",
    };
    let budget = match budget {
        0 => "no limit".to_owned(),
        budget => size(*budget),
    };
    let mut lines = vec![
        format!("Account:  {username}"),
        format!("Folder:   {mountpoint}"),
        format!("Drive:    {drive}"),
        format!("Cache:    {} of {budget}", size(*used)),
        format!("Pinned:   {pinned}"),
        format!("Waiting:  {pending_uploads} uploads, {pending_changes} other changes"),
    ];
    if *paused {
        lines.push("Paused:   changes wait until `pdfs-host resume`".into());
    }
    if *failing_ops > 0 {
        let why = failing_error.as_deref().unwrap_or("see the log");
        lines.push(format!("Failing:  {failing_ops}, tried again later: {why}"));
    }
    Some(lines.join("\n") + "\n")
}

fn pins(dirs: &AppDirs) -> Result<()> {
    let Response::Pins { pins } = ask(dirs, &Request::ListPins)? else {
        bail!("pdfs-host gave an answer that is not a pin list");
    };
    if pins.is_empty() {
        println!("Nothing is pinned.");
    }
    for pin in pins {
        println!("{}", pin.path);
    }
    Ok(())
}

/// `path` for the host. One relative to the working folder is made absolute, as
/// a shell user means it; the host takes any other as below its folder.
fn item(path: String) -> String {
    match std::path::absolute(Path::new(&path)) {
        Ok(full) if Path::new(&path).exists() => full.display().to_string(),
        _ => path,
    }
}

fn pin(dirs: &AppDirs, path: String, keep: bool) -> Result<()> {
    let path = item(path);
    let request = if keep {
        Request::Pin { path }
    } else {
        Request::Unpin { path }
    };
    done(dirs, &request)
}

/// Ask for something that is only answered with a message.
fn done(dirs: &AppDirs, request: &Request) -> Result<()> {
    match ask(dirs, request)? {
        Response::Ok { message } => println!("{message}"),
        other => return Err(unexpected(&other)),
    }
    Ok(())
}

fn unexpected(answer: &Response) -> anyhow::Error {
    anyhow!("pdfs-host gave an answer that does not fit: {answer:?}")
}

/// Where to write a new file: the host has another working folder.
fn new_file(dest: &Path) -> Result<PathBuf> {
    let dest = std::path::absolute(dest)?;
    if dest.exists() {
        bail!("{} exists already", dest.display());
    }
    Ok(dest)
}

/// Run a command the running host answers.
pub fn ask_host(dirs: &AppDirs, command: Command) -> Result<()> {
    match command {
        Command::Status => status(dirs),
        Command::Pins => pins(dirs),
        Command::Pin { path } => pin(dirs, path, true),
        Command::Unpin { path } => pin(dirs, path, false),
        Command::Pause => pause(dirs, true),
        Command::Resume => pause(dirs, false),
        Command::Activity { limit } => {
            match ask(dirs, &Request::ListActivity { limit })? {
                Response::Activity { items } if items.is_empty() => {
                    println!("Nothing was sent to Drive lately.");
                }
                Response::Activity { items } => {
                    let now = now_secs();
                    for item in &items {
                        println!("{}", line(item, now));
                    }
                }
                other => return Err(unexpected(&other)),
            }
            Ok(())
        }
        Command::Limit { up, down } => {
            let now = Settings::of(&dirs.load_config());
            let upload = up.unwrap_or(now.upload_limit);
            let download = down.unwrap_or(now.download_limit);
            if up.is_none() && down.is_none() {
                println!("Limits: {}", limits_text(upload, download));
                return Ok(());
            }
            done(dirs, &Request::SetBandwidthLimits { upload, download })
        }
        Command::Search { query, limit } => {
            let request = Request::Search {
                query,
                limit,
                scope: None,
            };
            match ask(dirs, &request)? {
                Response::SearchResults { hits } if hits.is_empty() => println!("Nothing found."),
                Response::SearchResults { hits } => {
                    for hit in hits {
                        println!("{}", hit.path.replace('/', "\\"));
                    }
                }
                other => return Err(unexpected(&other)),
            }
            Ok(())
        }
        Command::Trash { folder } => {
            let request = match folder {
                Some(uid) => Request::ListTrashedFolder { uid },
                None => Request::ListTrash,
            };
            entries(dirs, &request, "The trash is empty.")
        }
        Command::Restore { uids } => done(dirs, &Request::Restore { uids }),
        Command::DeleteForever { uids } => done(dirs, &Request::DeleteForever { uids }),
        Command::EmptyTrash => done(dirs, &Request::EmptyTrash),
        Command::Versions { action } => versions(dirs, action),
        Command::Share {
            path,
            emails,
            role,
            message,
        } => done(
            dirs,
            &Request::ShareNode {
                path: item(path),
                emails,
                role: role.name().into(),
                message,
            },
        ),
        Command::Members { path } => members(dirs, item(path)),
        Command::ShareRole {
            path,
            id,
            kind,
            role,
        } => done(
            dirs,
            &Request::UpdateShareRole {
                path: item(path),
                id,
                kind: kind.into(),
                role: role.name().into(),
            },
        ),
        Command::Unshare { path, id, kind } => {
            let path = item(path);
            done(
                dirs,
                &match (id, kind) {
                    (Some(id), Some(kind)) => Request::RemoveShareEntry {
                        path,
                        id,
                        kind: kind.into(),
                    },
                    _ => Request::StopSharing { path },
                },
            )
        }
        Command::PublicLink { action } => public_link(dirs, action),
        Command::Shared => shared(dirs),
        Command::SharedWithMe { uid } => {
            let request = match uid {
                Some(uid) => Request::ListSharedFolder { uid },
                None => Request::ListSharedWithMe,
            };
            entries(dirs, &request, "Nothing is shared with you.")
        }
        Command::SharedGet { uid, dest } => {
            let dest = new_file(&dest)?;
            match ask(dirs, &Request::OpenSharedFile { uid })? {
                Response::FilePath { path } => {
                    std::fs::copy(&path, &dest)
                        .with_context(|| format!("write {}", dest.display()))?;
                    println!("{}", dest.display());
                }
                other => return Err(unexpected(&other)),
            }
            Ok(())
        }
        Command::Leave { uid } => done(dirs, &Request::LeaveShared { uid }),
        Command::Invitations { action } => invitations(dirs, action),
        Command::Run(_)
        | Command::Login { .. }
        | Command::Logout
        | Command::Stop
        | Command::Reset
        | Command::Unregister => bail!("not a question for the running host"),
    }
}

fn entries(dirs: &AppDirs, request: &Request, none: &str) -> Result<()> {
    match ask(dirs, request)? {
        Response::Entries { entries } if entries.is_empty() => println!("{none}"),
        Response::Entries { entries } => {
            for entry in &entries {
                println!("{}", entry_text(entry));
            }
        }
        other => return Err(unexpected(&other)),
    }
    Ok(())
}

/// One line about an item of the trash or of a share. Its uid is how the other
/// commands name it.
fn entry_text(entry: &DirEntry) -> String {
    let size = if entry.is_dir {
        "folder".to_owned()
    } else {
        size(entry.size)
    };
    let mut text = format!("{size:>10}  {}  [{}]", entry.name, entry.uid);
    if let Some(from) = &entry.trashed_from {
        let from = from.replace('/', "\\");
        text += &format!("  from \\{from}");
    }
    if !entry.role.is_empty() {
        text += &format!("  as {}", entry.role);
    }
    if !entry.shared_by.is_empty() {
        text += &format!("  by {}", entry.shared_by);
        if entry.shared_by_unverified {
            text += " (WARNING: the signature is wrong, the sender may be forged)";
        }
    }
    text
}

fn versions(dirs: &AppDirs, action: Versions) -> Result<()> {
    let (path, id) = match action {
        Versions::List { path } => {
            let path = item(path);
            match ask(dirs, &Request::ListRevisions { path })? {
                Response::Revisions { items } => {
                    for version in &items {
                        println!("{}", version_text(version));
                    }
                }
                other => return Err(unexpected(&other)),
            }
            return Ok(());
        }
        Versions::Save { path, id, dest } => {
            let request = Request::SaveRevisionAs {
                path: item(path),
                revision_id: id,
                dest: new_file(&dest)?.display().to_string(),
            };
            return done(dirs, &request);
        }
        Versions::Rm { path, id } => {
            let request = Request::DeleteRevision {
                path: item(path),
                revision_id: id,
            };
            return done(dirs, &request);
        }
        Versions::Restore { path, id } => (item(path), id),
    };
    done(
        dirs,
        &Request::RestoreRevision {
            path,
            revision_id: id,
        },
    )
}

fn version_text(version: &RevisionInfo) -> String {
    let mark = if version.is_active { '*' } else { ' ' };
    let bytes = version
        .claimed_size
        .filter(|size| *size >= 0)
        .unwrap_or(version.size_on_storage)
        .max(0) as u64;
    let day = day(version.created);
    format!("{mark} {day}  {:>10}  [{}]", size(bytes), version.id)
}

/// The day, in UTC, of a time in seconds since 1970.
fn day(seconds: i64) -> String {
    // Days to a date, after Howard Hinnant's `civil_from_days`.
    let days = seconds.div_euclid(86_400) + 719_468;
    let era = days.div_euclid(146_097);
    let of_era = days.rem_euclid(146_097);
    let year_of_era = (of_era - of_era / 1_460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * of_year + 2) / 153;
    let day = of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

fn members(dirs: &AppDirs, path: String) -> Result<()> {
    let Response::Share { entries, link } = ask(dirs, &Request::ListShare { path })? else {
        bail!("pdfs-host gave an answer that is not a list of members");
    };
    if entries.is_empty() && link.is_none() {
        println!("Not shared.");
    }
    for entry in entries {
        // The word `share-role` and `unshare` take.
        let kind = match entry.kind {
            ShareEntryKind::Member => "member",
            ShareEntryKind::ProtonInvite => "proton",
            ShareEntryKind::ExternalInvite => "external",
        };
        println!(
            "{kind:<8}  {:<6}  {}  [{}]",
            entry.role, entry.email, entry.id
        );
    }
    if let Some(link) = link {
        let url = link.url.as_deref().unwrap_or("(address hidden)");
        let password = if link.has_password { ", password" } else { "" };
        let ends = link
            .expires
            .map(|at| format!(", until {}", day(at)))
            .unwrap_or_default();
        println!("link ({}{password}{ends})  {url}  [{}]", link.role, link.id);
    }
    Ok(())
}

fn public_link(dirs: &AppDirs, action: PublicLink) -> Result<()> {
    let request = match action {
        PublicLink::Create {
            path,
            role,
            password,
            expires,
        } => Request::CreatePublicLink {
            path: item(path),
            role: role.name().into(),
            password,
            expires,
        },
        PublicLink::Remove { path, id } => {
            let path = item(path);
            return done(dirs, &Request::RemovePublicLink { path, id });
        }
    };
    match ask(dirs, &request)? {
        Response::PublicLink { link } => {
            println!("{}", link.url.as_deref().unwrap_or("(address hidden)"));
            Ok(())
        }
        other => Err(unexpected(&other)),
    }
}

fn shared(dirs: &AppDirs) -> Result<()> {
    let Response::SharedByMe { items } = ask(dirs, &Request::ListSharedByMe)? else {
        bail!("pdfs-host gave an answer that is not a list of shares");
    };
    if items.is_empty() {
        println!("You share nothing.");
    }
    for item in items {
        let link = if item.link.is_some() { ", link" } else { "" };
        println!(
            "{}  ({} members, {} invited{link})  [{}]",
            item.name, item.member_count, item.invite_count, item.uid
        );
    }
    Ok(())
}

fn invitations(dirs: &AppDirs, action: Invitations) -> Result<()> {
    match action {
        Invitations::Accept { id } => return done(dirs, &Request::AcceptInvitation { id }),
        Invitations::Reject { id } => return done(dirs, &Request::RejectInvitation { id }),
        Invitations::List => {}
    }
    let Response::Invitations { items } = ask(dirs, &Request::ListInvitations)? else {
        bail!("pdfs-host gave an answer that is not a list of invitations");
    };
    if items.is_empty() {
        println!("No invitations.");
    }
    for invitation in items {
        let name = invitation.name.as_deref().unwrap_or("(name hidden)");
        println!(
            "{name}  from {}  [{}]",
            invitation.inviter_email, invitation.id
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(online: bool, session_expired: bool, failing: Option<&str>) -> String {
        status_text(&Response::Status {
            username: "tester".into(),
            mountpoint: "root".into(),
            pinned: 0,
            used: 0,
            budget: 0,
            pins: Vec::new(),
            online,
            pending_uploads: 2,
            pending_changes: 0,
            parked_uploads: 0,
            failing_ops: failing.is_some().into(),
            failing_error: failing.map(str::to_owned),
            staged_bytes: 0,
            staged_oldest_secs: 0,
            paused: false,
            paused_until: None,
            session_expired,
            tokens_unsaved: false,
            root_error: None,
            version: "0".into(),
        })
        .unwrap()
    }

    #[test]
    fn status_tells_a_lost_link_from_an_ended_session() {
        assert!(status(true, false, None).contains("Drive:    reachable\n"));
        assert!(status(false, false, None).contains("Drive:    not reachable\n"));
        assert!(status(false, true, None).contains("run `pdfs-host login`"));
    }

    #[test]
    fn status_names_what_fails_only_when_something_does() {
        assert!(!status(true, false, None).contains("Failing"));
        let text = status(true, false, Some("a.txt: you may not change this item"));
        assert!(text.contains("Failing:  1, tried again later: a.txt: you may not"));
    }

    #[test]
    fn a_version_shows_its_day_and_whether_it_is_the_current_one() {
        let version = RevisionInfo {
            id: "rev".into(),
            is_active: true,
            created: 1_709_164_800,
            size_on_storage: 4096,
            claimed_size: Some(2048),
            claimed_modified: None,
            signed_by: None,
            has_thumbnails: false,
        };
        assert_eq!(version_text(&version), "* 2024-02-29     2.0 KiB  [rev]");
        assert_eq!(day(-1), "1969-12-31");
    }
}
