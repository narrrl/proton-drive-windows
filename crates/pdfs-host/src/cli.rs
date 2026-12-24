//! The commands that ask the running host over its control pipe.

use std::path::Path;

use anyhow::{Context as _, Result, bail};
use pdfs_core::config::AppDirs;
use pdfs_core::control::{Request, Response, send};

fn ask(dirs: &AppDirs, request: &Request) -> Result<Response> {
    match send(&dirs.control_socket(), request).context("pdfs-host is not running")? {
        Response::Error { message, .. } => bail!("{message}"),
        response => Ok(response),
    }
}

fn size(bytes: u64) -> String {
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

pub fn status(dirs: &AppDirs) -> Result<()> {
    let status = ask(dirs, &Request::Status)?;
    let Some(text) = status_text(&status) else {
        bail!("pdfs-host gave an answer that is not a status");
    };
    print!("{text}");
    Ok(())
}

pub fn pause(dirs: &AppDirs, paused: bool) -> Result<()> {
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

pub fn pins(dirs: &AppDirs) -> Result<()> {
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

pub fn pin(dirs: &AppDirs, path: String, keep: bool) -> Result<()> {
    // A path relative to the working folder, as a shell user means it; the
    // host takes paths below its root as they are.
    let path = match std::path::absolute(Path::new(&path)) {
        Ok(full) if Path::new(&path).exists() => full.display().to_string(),
        _ => path,
    };
    let request = if keep {
        Request::Pin { path }
    } else {
        Request::Unpin { path }
    };
    if let Response::Ok { message } = ask(dirs, &request)? {
        println!("{message}");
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
}
