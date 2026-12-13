//! Where the log goes: stderr for the sign-in commands, stderr and a file for
//! the host, which mostly runs with no console to read.

use std::fs::{File, OpenOptions};
use std::path::Path;
use std::sync::Mutex;

use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::writer::MakeWriterExt as _;

/// A log past this size is set aside as `host.log.old` at the next start.
const KEEP: u64 = 16 << 20;

fn filter() -> EnvFilter {
    EnvFilter::try_from_env("PDFS_LOG").unwrap_or_else(|_| EnvFilter::new("info"))
}

pub fn to_stderr() {
    tracing_subscriber::fmt()
        .with_env_filter(filter())
        .with_writer(std::io::stderr)
        .init();
}

pub fn to_file(state: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(state)?;
    let path = state.join("host.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > KEEP) {
        let _ = std::fs::rename(&path, state.join("host.log.old"));
    }
    let file: File = OpenOptions::new().create(true).append(true).open(&path)?;
    tracing_subscriber::fmt()
        .with_env_filter(filter())
        .with_ansi(false)
        .with_writer(Mutex::new(file).and(std::io::stderr))
        .init();
    Ok(())
}
