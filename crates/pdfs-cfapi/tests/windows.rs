//! A sync root on a real NTFS volume, served from the fake Drive.
//!
//! Windows sends no callback for I/O by the process that connected the root,
//! so what a user would do runs in a child `cmd`: a `dir` populates a folder
//! and a `copy` hydrates a file. This process then checks the result.

#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::Command;

use pdfs_cfapi::StandaloneHost;
use pdfs_cfapi::syncroot::{self, Connection};
use pdfs_cfapi::test_support::{Fixture, TempDir};

/// A registered, connected sync root; unregistered on drop.
struct Root {
    connection: Option<Connection<StandaloneHost>>,
    path: PathBuf,
    _dir: TempDir,
}

impl Drop for Root {
    fn drop(&mut self) {
        drop(self.connection.take());
        if let Err(error) = syncroot::unregister(&self.path) {
            eprintln!("unregistering the test sync root failed: {error}");
        }
    }
}

/// Run `cmd /c` with `args` as another process, as Explorer would.
fn cmd(args: &[&std::ffi::OsStr]) {
    let status = Command::new("cmd").arg("/c").args(args).status().unwrap();
    assert!(status.success(), "cmd {args:?}: {status}");
}

/// List `folder` from another process, which populates it.
fn list(folder: &Path) {
    cmd(&["dir".as_ref(), "/b".as_ref(), folder.as_os_str()]);
}

/// Copy `file` out of the root from another process, which hydrates it, and
/// read the copy.
fn fetch(file: &Path, out: &Path) -> Vec<u8> {
    let copy = out.join(file.file_name().unwrap());
    cmd(&[
        "copy".as_ref(),
        "/b".as_ref(),
        "/y".as_ref(),
        file.as_os_str(),
        copy.as_os_str(),
    ]);
    std::fs::read(copy).unwrap()
}

fn root(f: &Fixture) -> Root {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("debug")
        .with_test_writer()
        .try_init();
    let dir = TempDir::new("root");
    let path = dir.0.join("Proton Drive");
    std::fs::create_dir(&path).unwrap();
    syncroot::register(
        &path,
        "Proton Drive (test)",
        "0.1",
        &f.provider.root_identity(),
    )
    .expect("register the sync root");
    let connection = syncroot::connect(&path, f.provider.clone()).expect("connect");
    Root {
        connection: Some(connection),
        path,
        _dir: dir,
    }
}

#[test]
fn a_folder_lists_and_its_files_hydrate() {
    let f = Fixture::new();
    let root = root(&f);
    let out = TempDir::new("out");

    list(&root.path);
    let mut names: Vec<String> = std::fs::read_dir(&root.path)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["a.txt", "big.bin", "docs", "what？.txt"]);

    let big = root.path.join("big.bin");
    assert_eq!(std::fs::metadata(&big).unwrap().len(), f.big.len() as u64);
    assert_eq!(fetch(&root.path.join("a.txt"), &out.0), b"alpha");
    assert_eq!(fetch(&root.path.join("what？.txt"), &out.0), b"why");
    assert_eq!(fetch(&big, &out.0), f.big);
    list(&root.path.join("docs"));
    assert_eq!(
        fetch(&root.path.join("docs").join("b.txt"), &out.0),
        b"beta"
    );
}
