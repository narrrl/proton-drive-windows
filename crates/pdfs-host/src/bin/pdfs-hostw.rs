//! `pdfs-hostw`: the host with no console window, as it starts at sign-in.
//! It logs to `host.log` in the state folder only.

#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() -> anyhow::Result<()> {
    pdfs_host::main_windowless()
}
