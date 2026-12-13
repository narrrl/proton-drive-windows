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
    let Response::Status {
        username,
        mountpoint,
        pinned,
        used,
        budget,
        online,
        pending_uploads,
        pending_changes,
        ..
    } = ask(dirs, &Request::Status)?
    else {
        bail!("pdfs-host gave an answer that is not a status");
    };
    println!("Account:  {username}");
    println!("Folder:   {mountpoint}");
    println!(
        "Drive:    {}",
        if online { "reachable" } else { "not reachable" }
    );
    let budget = if budget == 0 {
        "no limit".to_owned()
    } else {
        size(budget)
    };
    println!("Cache:    {} of {budget}", size(used));
    println!("Pinned:   {pinned}");
    println!("Waiting:  {pending_uploads} uploads, {pending_changes} other changes");
    Ok(())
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
