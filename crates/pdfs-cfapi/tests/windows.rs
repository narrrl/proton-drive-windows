//! A sync root on a real NTFS volume, served from the fake Drive: Explorer's
//! view of it is what `std::fs` sees.

#![cfg(windows)]

use std::path::PathBuf;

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

    let mut names: Vec<String> = std::fs::read_dir(&root.path)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["a.txt", "big.bin", "docs", "what？.txt"]);

    let big = root.path.join("big.bin");
    assert_eq!(std::fs::metadata(&big).unwrap().len(), f.big.len() as u64);
    assert_eq!(std::fs::read(root.path.join("a.txt")).unwrap(), b"alpha");
    assert_eq!(std::fs::read(root.path.join("what？.txt")).unwrap(), b"why");
    assert_eq!(std::fs::read(&big).unwrap(), f.big);
    assert_eq!(
        std::fs::read(root.path.join("docs").join("b.txt")).unwrap(),
        b"beta"
    );
}
