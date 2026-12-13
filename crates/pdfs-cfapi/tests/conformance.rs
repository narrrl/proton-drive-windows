//! The `pdfs-vfs` conformance scenarios through a Cloud Files sync root.
//!
//! Windows calls the provider back only for I/O by other processes, so the
//! provider runs in a child: this test binary again, running the ignored
//! `serve_a_root_for_another_process`. This process then does what a program
//! would, with plain file calls, and the scenarios check what it sees.
//!
//! Where Windows itself answers differently from POSIX, the difference is
//! written down in [`WINDOWS_DIFFERS`] with the reason, and the scenario is
//! expected to fail with that answer. Anything else failing is a defect.

#![cfg(windows)]

use std::fs::{File, OpenOptions};
use std::io::ErrorKind;
use std::os::windows::fs::FileExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pdfs_cfapi::Local;
use pdfs_cfapi::syncroot;
use pdfs_cfapi::test_support::{Fixture, TempDir};
use pdfs_vfs::conformance::{Adapter, run};
use pdfs_vfs::headless::Failure;

/// The child serves the root at this path while it runs.
const SERVE_ENV: &str = "PDFS_CFAPI_SERVE_ROOT";

/// Scenarios Windows answers differently, with the reason. Each is expected
/// to fail; one that passes is reported, so the list stays true.
const WINDOWS_DIFFERS: &[(&str, &str)] = &[
    (
        "folders_list_their_children",
        "CreateDirectory below a file fails with ERROR_PATH_NOT_FOUND, not ENOTDIR: \
         Win32 has no error for a path component that is a file",
    ),
    (
        "a_rename_refuses_what_posix_refuses",
        "MoveFileEx of a folder into itself fails with ERROR_ACCESS_DENIED, not EINVAL; \
         the other refusals match",
    ),
    (
        "removing_follows_posix",
        "DeleteFile of a folder fails with ERROR_ACCESS_DENIED, not EISDIR; the other \
         refusals match",
    ),
];

/// File calls by path below the sync root, as a program makes them.
struct Win {
    root: PathBuf,
}

impl Win {
    fn path(&self, path: &str) -> PathBuf {
        path.split('/')
            .filter(|name| !name.is_empty())
            .fold(self.root.clone(), |at, name| at.join(name))
    }
}

/// The failure a Windows file call stands for, as the FUSE adapter would
/// answer it.
fn failure(error: std::io::Error) -> Failure {
    match error.kind() {
        ErrorKind::NotFound => Failure::NotFound,
        ErrorKind::AlreadyExists => Failure::Exists,
        ErrorKind::IsADirectory => Failure::IsDirectory,
        ErrorKind::NotADirectory => Failure::NotDirectory,
        ErrorKind::DirectoryNotEmpty => Failure::NotEmpty,
        ErrorKind::InvalidInput => Failure::InvalidArgument,
        ErrorKind::PermissionDenied => Failure::Denied,
        ErrorKind::ResourceBusy => Failure::Busy,
        ErrorKind::StorageFull => Failure::NoSpace,
        ErrorKind::Unsupported => Failure::Unsupported,
        _ => {
            eprintln!("unmapped error: {error:?}");
            Failure::Io
        }
    }
}

impl Adapter for Win {
    type Fd = File;

    fn create(&self, path: &str) -> Result<File, Failure> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(self.path(path))
            .map_err(failure)
    }
    fn open_write(&self, path: &str) -> Result<File, Failure> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(self.path(path))
            .map_err(failure)
    }
    fn write(&self, fd: &File, offset: u64, data: &[u8]) -> Result<(), Failure> {
        let mut done = 0;
        while done < data.len() {
            done += fd
                .seek_write(&data[done..], offset + done as u64)
                .map_err(failure)?;
        }
        Ok(())
    }
    fn set_len(&self, fd: &File, size: u64) -> Result<(), Failure> {
        fd.set_len(size).map_err(failure)
    }
    fn fsync(&self, fd: &File) -> Result<(), Failure> {
        fd.sync_all().map_err(failure)
    }
    fn close(&self, fd: File) -> Result<(), Failure> {
        drop(fd);
        Ok(())
    }
    fn read(&self, path: &str) -> Result<Vec<u8>, Failure> {
        std::fs::read(self.path(path)).map_err(failure)
    }
    fn mkdir(&self, path: &str) -> Result<(), Failure> {
        std::fs::create_dir(self.path(path)).map_err(failure)
    }
    fn unlink(&self, path: &str) -> Result<(), Failure> {
        std::fs::remove_file(self.path(path)).map_err(failure)
    }
    fn rmdir(&self, path: &str) -> Result<(), Failure> {
        std::fs::remove_dir(self.path(path)).map_err(failure)
    }
    fn rename(&self, from: &str, to: &str) -> Result<(), Failure> {
        std::fs::rename(self.path(from), self.path(to)).map_err(failure)
    }
    fn list(&self, path: &str) -> Result<Vec<String>, Failure> {
        let mut names: Vec<String> = std::fs::read_dir(self.path(path))
            .map_err(failure)?
            .map(|entry| entry.map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect::<Result<_, _>>()
            .map_err(failure)?;
        names.sort();
        Ok(names)
    }
}

/// The provider in a child process, serving the root until told to stop.
struct Served {
    child: Child,
    root: PathBuf,
}

impl Served {
    fn start(root: &Path) -> Served {
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "serve_a_root_for_another_process",
                "--exact",
                "--ignored",
                "--nocapture",
            ])
            .env(SERVE_ENV, root)
            .spawn()
            .unwrap();
        let ready = root.with_extension("ready");
        let deadline = Instant::now() + Duration::from_secs(60);
        while !ready.exists() {
            assert!(Instant::now() < deadline, "the provider never came up");
            std::thread::sleep(Duration::from_millis(100));
        }
        Served {
            child,
            root: root.to_path_buf(),
        }
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = std::fs::write(self.root.with_extension("stop"), b"");
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.child.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = syncroot::unregister(&self.root);
        }
    }
}

/// The provider's side, run by [`Served`] in a child process.
#[test]
#[ignore = "run by the conformance test in a child process"]
fn serve_a_root_for_another_process() {
    let Some(root) = std::env::var_os(SERVE_ENV).map(PathBuf::from) else {
        return;
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter("debug")
        .with_test_writer()
        .try_init();
    let f = Fixture::new();
    syncroot::register(
        &root,
        "Proton Drive (conformance)",
        "0.1",
        &f.provider.root_identity(),
    )
    .expect("register the sync root");
    let host = f.drive_host();
    // What the scenarios change is sent to the fake Drive as they run.
    let _drain = host.start_drain(2);
    let local = Arc::new(Local::new(f.provider.parts().clone(), host));
    let connection = syncroot::connect(&root, f.provider.clone(), local).expect("connect");
    std::fs::write(root.with_extension("ready"), b"").unwrap();
    let stop = root.with_extension("stop");
    while !stop.exists() {
        std::thread::sleep(Duration::from_millis(100));
    }
    drop(connection);
    if let Err(error) = syncroot::unregister(&root) {
        eprintln!("unregistering the conformance root failed: {error}");
    }
}

#[test]
fn the_sync_root_passes_the_conformance_scenarios() {
    let dir = TempDir::new("conformance");
    let root = dir.0.join("Proton Drive");
    std::fs::create_dir(&root).unwrap();
    let served = Served::start(&root);
    let win = Win { root: root.clone() };
    // Lists the root, as Explorer would first.
    win.list("").unwrap();
    win.mkdir("conformance").unwrap();
    let failed = run(&win, "conformance");
    drop(served);

    let mut unexpected = Vec::new();
    for (name, why) in &failed {
        match WINDOWS_DIFFERS.iter().find(|(differs, _)| differs == name) {
            Some((_, reason)) => println!("differs as written down: {name}: {why} ({reason})"),
            None => unexpected.push(format!("{name}: {why}")),
        }
    }
    for (name, _) in WINDOWS_DIFFERS {
        if !failed.iter().any(|(failed, _)| failed == name) {
            unexpected.push(format!("{name} passes now; take it out of WINDOWS_DIFFERS"));
        }
    }
    assert!(unexpected.is_empty(), "{unexpected:#?}");
}
