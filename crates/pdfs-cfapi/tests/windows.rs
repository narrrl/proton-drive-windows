//! A sync root on a real NTFS volume, served from the fake Drive.
//!
//! Windows sends no callback for I/O by the process that connected the root,
//! so what a user would do runs in a child `cmd`: a `dir` populates a folder
//! and a `copy` hydrates a file. This process then checks the result.

#![cfg(windows)]

use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use pdfs_cfapi::follow::Follow;
use pdfs_cfapi::shell;
use pdfs_cfapi::syncroot::{self, Connection};
use pdfs_cfapi::test_support::{Fixture, TempDir};
use pdfs_cfapi::{Local, Remote, StandaloneHost};
use pdfs_drive::sim::fake_drive::{Entry, Faults};
use pdfs_vfs::standalone::{DrainWorkers, DriveHost};
use proton_drive_rs::proton_sdk::ids::NodeUid;

/// Held by each test for as long as its sync root is registered. Roots of
/// one provider registered and unregistered in parallel fail the
/// registration with `ERROR_NOT_FOUND` (0x80070490).
static ONE_ROOT_AT_A_TIME: Mutex<()> = Mutex::new(());

/// A registered, connected sync root; unregistered on drop.
struct Root {
    connection: Option<Connection<StandaloneHost, DriveHost>>,
    path: PathBuf,
    /// Sends what the local side queues to the fake Drive.
    _drain: DrainWorkers,
    _dir: TempDir,
    /// Last, so it is let go after the unregister in `drop`.
    _serial: MutexGuard<'static, ()>,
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
    root_at(f, "Proton Drive")
}

fn root_at(f: &Fixture, name: &str) -> Root {
    root_after(f, name, |_| {})
}

/// A root on which `before` ran before it was registered.
fn root_after(f: &Fixture, name: &str, before: impl FnOnce(&Path)) -> Root {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("debug")
        .with_test_writer()
        .try_init();
    // A test that panicked still unregistered its root on the way out.
    let serial = ONE_ROOT_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = TempDir::new("root");
    let path = dir.0.join(name);
    std::fs::create_dir(&path).unwrap();
    before(&path);
    syncroot::register(
        &path,
        "Proton Drive (test)",
        "0.1",
        &f.provider.root_identity(),
    )
    .expect("register the sync root");
    let host = f.drive_host();
    let drain = host.start_drain(2);
    let local = Arc::new(Local::new(f.provider.parts().clone(), host));
    let connection = syncroot::connect(&path, f.provider.clone(), local).expect("connect");
    Root {
        connection: Some(connection),
        path,
        _drain: drain,
        _dir: dir,
        _serial: serial,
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

/// A reader that goes away mid-fetch cancels it, and a later read of the same
/// file still hydrates it whole.
#[test]
fn a_cancelled_fetch_stops_and_a_retry_completes() {
    let f = Fixture::new();
    let root = root_at(&f, "Proton Drive cancel");
    let out = TempDir::new("out");
    list(&root.path);
    let big = root.path.join("big.bin");

    // Every Drive call now takes 3 s, so the copy is still waiting on its
    // first block when its reader goes away.
    let mut slow = Faults::none();
    slow.latency_ms = (3000, 3000);
    f.client.set_faults(slow);
    let copy = out.0.join("partial.bin");
    let mut child = Command::new("cmd")
        .arg("/c")
        .args([
            "copy".as_ref(),
            "/b".as_ref(),
            "/y".as_ref(),
            big.as_os_str(),
            copy.as_os_str(),
        ])
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    child.kill().unwrap();
    let _ = child.wait();
    let deadline = Instant::now() + Duration::from_secs(30);
    while root.connection.as_ref().unwrap().cancels() == 0 {
        assert!(Instant::now() < deadline, "Windows sent no cancel");
        std::thread::sleep(Duration::from_millis(20));
    }
    f.client.set_faults(Faults::none());

    assert_eq!(fetch(&big, &out.0), f.big);
}

/// The Drive names the tree holds in the root, or in its folder `folder`,
/// sorted.
fn tree_names(f: &Fixture, folder: &str) -> Vec<String> {
    let parts = f.provider.parts();
    let st = parts.state();
    let mut ino = *st.roots.iter().next().unwrap();
    if !folder.is_empty() {
        ino = st.children[&ino]
            .iter()
            .copied()
            .find(|kid| st.entries[kid].node.name == folder)
            .unwrap();
    }
    let mut names: Vec<String> = st
        .children
        .get(&ino)
        .into_iter()
        .flatten()
        .filter_map(|kid| st.entries.get(kid))
        .filter(|entry| !entry.unlinked)
        .map(|entry| entry.node.name.clone())
        .collect();
    names.sort();
    names
}

#[test]
fn a_delete_and_a_rename_in_the_root_reach_the_tree() {
    let f = Fixture::new();
    let root = root(&f);
    list(&root.path);
    list(&root.path.join("docs"));

    cmd(&["del".as_ref(), root.path.join("a.txt").as_os_str()]);
    assert!(!root.path.join("a.txt").exists());
    assert_eq!(tree_names(&f, ""), ["big.bin", "docs", "what?.txt"]);

    // Into a folder and under a name only the escape can show: Drive gets
    // the name it allows.
    let target = root.path.join("docs").join("moved？.bin");
    cmd(&[
        "move".as_ref(),
        root.path.join("big.bin").as_os_str(),
        target.as_os_str(),
    ]);
    assert!(target.exists());
    assert_eq!(tree_names(&f, "docs"), ["b.txt", "moved?.bin"]);
    assert_eq!(tree_names(&f, ""), ["docs", "what?.txt"]);
}

#[test]
fn a_folder_with_files_left_in_it_is_not_deleted() {
    let f = Fixture::new();
    let root = root(&f);
    list(&root.path);
    list(&root.path.join("docs"));
    // `rd` without `/s` refuses on its own; the provider must refuse too when
    // asked to delete the folder while the tree still has its file.
    let status = Command::new("cmd")
        .args(["/c", "rd"])
        .arg(root.path.join("docs"))
        .status()
        .unwrap();
    assert!(!status.success());
    assert!(root.path.join("docs").join("b.txt").exists());
    assert_eq!(tree_names(&f, "docs"), ["b.txt"]);
}

/// Wait up to 20 s for `what` to hold, as the watch settles a path only once
/// it has been quiet.
fn eventually(what: &str, mut holds: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !holds() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The uid the tree holds for `name` in the root, or in its folder `folder`.
fn uid_of(f: &Fixture, folder: &str, name: &str) -> Option<NodeUid> {
    let parts = f.provider.parts();
    let st = parts.state();
    let mut ino = *st.roots.iter().next().unwrap();
    if !folder.is_empty() {
        ino = st
            .children
            .get(&ino)?
            .iter()
            .copied()
            .find(|kid| st.entries[kid].node.name == folder)?;
    }
    st.children
        .get(&ino)?
        .iter()
        .map(|kid| &st.entries[kid])
        .find(|entry| entry.node.name == name && !entry.unlinked)
        .map(|entry| entry.uid.clone())
}

/// Whether the fake Drive holds `content` at `path`.
fn on_drive(f: &Fixture, path: &str, content: &[u8]) -> bool {
    f.drive.tree().get(path) == Some(&Entry::File(Arc::new(content.to_vec())))
}

#[test]
fn a_new_file_and_a_new_folder_with_a_file_land_on_drive() {
    let f = Fixture::new();
    let root = root(&f);
    list(&root.path);
    let outside = TempDir::new("outside");

    let note = outside.0.join("note.txt");
    std::fs::write(&note, b"made here").unwrap();
    cmd(&[
        "copy".as_ref(),
        "/b".as_ref(),
        note.as_os_str(),
        root.path.as_os_str(),
    ]);
    eventually("the new file lands on Drive", || {
        on_drive(&f, "note.txt", b"made here")
    });

    // A folder moved in arrives as one event; what it holds comes with it.
    let folder = outside.0.join("trip");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("day1.txt"), b"sun").unwrap();
    cmd(&[
        "move".as_ref(),
        folder.as_os_str(),
        root.path.join("trip").as_os_str(),
    ]);
    eventually("the new folder and its file land on Drive", || {
        on_drive(&f, "trip/day1.txt", b"sun")
    });
}

/// A program that keeps a log opens it only to append. Windows then leaves the
/// placeholder in sync.
#[test]
fn what_is_only_appended_lands_on_drive() {
    let f = Fixture::new();
    let root = root(&f);
    list(&root.path);
    let log = root.path.join("a.txt");
    powershell(&log, "[void][IO.File]::ReadAllText($p)");
    powershell(
        &log,
        "$s = New-Object IO.FileStream($p, [IO.FileMode]::Append, \
           [Security.AccessControl.FileSystemRights]::AppendData, \
           [IO.FileShare]::ReadWrite, 4096, [IO.FileOptions]::None); \
         $b = [Text.Encoding]::ASCII.GetBytes(' and more'); \
         $s.Write($b, 0, $b.Length); $s.Close()",
    );
    eventually("the longer log lands", || {
        on_drive(&f, "a.txt", b"alpha and more")
    });
}

/// A new account has nothing on Drive. The folder still opens, and takes files.
#[test]
fn an_empty_drive_lists_and_takes_a_file() {
    let f = Fixture::empty();
    let root = root(&f);
    lists_nothing(&root.path);
    overwrite(&root.path.join("first.txt"), "first");
    eventually("the first file lands", || {
        on_drive(&f, "first.txt", b"first")
    });
}

/// A folder with nothing in it opens, and takes files.
#[test]
fn an_empty_folder_from_drive_lists_and_takes_a_file() {
    let f = Fixture::new();
    f.drive.device().mkdir("new folder");
    let root = root(&f);
    list(&root.path);
    let folder = root.path.join("new folder");
    lists_nothing(&folder);
    overwrite(&folder.join("first.txt"), "first");
    eventually("the first file lands", || {
        on_drive(&f, "new folder/first.txt", b"first")
    });
}

/// Nobody has listed the folder when a program saves into it.
#[test]
fn a_file_saved_before_the_folder_was_ever_listed_lands() {
    let f = Fixture::new();
    let root = root(&f);
    overwrite(&root.path.join("first.txt"), "first");
    eventually("the first file lands", || {
        on_drive(&f, "first.txt", b"first")
    });
}

#[test]
fn an_edit_of_a_hydrated_file_lands_on_drive() {
    let f = Fixture::new();
    let root = root(&f);
    list(&root.path);
    let a = root.path.join("a.txt");
    assert!(uid_of(&f, "", "a.txt").is_some(), "a.txt is listed");
    // Appending hydrates the file first, then writes, which takes it out of
    // sync.
    // `raw_arg`: cmd does not read the backslash escapes `arg` would add
    // around the quotes.
    let status = Command::new("cmd")
        .raw_arg(format!("/c echo more>> \"{}\"", a.display()))
        .status()
        .unwrap();
    assert!(status.success());
    eventually("the edit lands on Drive", || {
        on_drive(&f, "a.txt", b"alphamore\r\n")
    });
}

#[test]
fn changes_on_drive_show_in_the_root() {
    let f = Fixture::new();
    let root = root(&f);
    list(&root.path);
    let remote = Remote::open(
        f.provider.clone(),
        Arc::new(f.client.clone()),
        f.rt.handle().clone(),
    )
    .expect("follow the fake Drive");
    let _follow = Follow::start(&root.path, remote, Duration::from_millis(200));
    let out = TempDir::new("out");
    let a = root.path.join("a.txt");
    assert_eq!(fetch(&a, &out.0), b"alpha");

    f.drive.device().write("remote.txt", b"from elsewhere");
    let made = root.path.join("remote.txt");
    eventually("a file made on Drive shows", || made.exists());
    assert_eq!(fetch(&made, &out.0), b"from elsewhere");

    // A hydrated file edited elsewhere drops its old bytes and reads the
    // new ones.
    f.drive.device().write("a.txt", b"alpha, changed elsewhere");
    eventually("the edit shows", || {
        std::fs::metadata(&a).ok().map(|m| m.len()) == Some(24)
    });
    assert_eq!(fetch(&a, &out.0), b"alpha, changed elsewhere");

    f.drive.device().rename("remote.txt", "moved?.txt");
    let moved = root.path.join("moved？.txt");
    eventually("a rename on Drive moves the placeholder", || {
        moved.exists() && !made.exists()
    });

    f.drive.device().trash("moved?.txt");
    eventually("a trash on Drive removes it", || !moved.exists());

    f.drive.device().mkdir("trip");
    f.drive.device().write("trip/day1.txt", b"sun");
    let trip = root.path.join("trip");
    eventually("a folder made on Drive shows", || trip.is_dir());
    list(&trip);
    assert_eq!(fetch(&trip.join("day1.txt"), &out.0), b"sun");
}

/// Whether every byte of the file at `path` is on disk: a placeholder that
/// is not fully hydrated has its data recalled on access.
fn hydrated(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
    std::fs::metadata(path)
        .is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS == 0)
}

/// Set a pin state from another process, as Explorer's menu does:
/// `+P` is "Always keep on this device", `-P +U` is "Free up space".
fn attrib(flags: &[&str], path: &Path) {
    let mut args: Vec<&std::ffi::OsStr> = vec!["attrib".as_ref()];
    args.extend(flags.iter().map(|f| std::ffi::OsStr::new(*f)));
    args.push(path.as_os_str());
    cmd(&args);
}

#[test]
fn always_keep_hydrates_and_free_up_space_drops_the_bytes() {
    let f = Fixture::new();
    let root = root(&f);
    list(&root.path);
    let a = root.path.join("a.txt");
    assert!(!hydrated(&a), "a listed file starts as a placeholder");

    attrib(&["+P"], &a);
    eventually("a pinned file is hydrated", || hydrated(&a));

    attrib(&["-P", "+U"], &a);
    eventually("a freed file drops its bytes", || !hydrated(&a));

    // A folder Windows never listed: pinning it lists and keeps what it holds.
    let docs = root.path.join("docs");
    attrib(&["+P"], &docs);
    let b = docs.join("b.txt");
    eventually("a file in a pinned folder is hydrated", || {
        b.exists() && hydrated(&b)
    });
    let out = TempDir::new("out");
    assert_eq!(fetch(&b, &out.0), b"beta");
}

/// Start a host that ended: a new provider over the same store, whose tree
/// knows nothing until it is restored, and Windows lists nothing again.
fn start_again(f: &Fixture, root: &mut Root) -> DrainWorkers {
    let node =
        f.rt.block_on(pdfs_drive::DriveApi::get_node(&f.client, &f.drive.root()))
            .unwrap()
            .unwrap();
    let parts = f.provider.parts();
    let provider = Arc::new(pdfs_cfapi::Provider::standalone(
        node,
        Arc::new(f.client.clone()),
        parts.db.clone(),
        parts.cache.clone(),
        f.rt.handle().clone(),
    ));
    assert_eq!(provider.restore(), 2);
    let parts = provider.parts();
    let host = DriveHost::new(
        Arc::new(f.client.clone()),
        f.rt.handle().clone(),
        parts.tree.clone(),
        parts.db.clone(),
        parts.cache.clone(),
        parts.writes.clone(),
        f.drive.root(),
    );
    let drain = host.start_drain(2);
    let local = Arc::new(Local::new(parts.clone(), host));
    let connection = syncroot::connect(&root.path, provider, local).expect("connect again");
    root.connection = Some(connection);
    drain
}

/// Wait for the scan a connected root starts with.
fn scanned(root: &Root) {
    let done = root.connection.as_ref().unwrap().scanned();
    eventually("the first scan ends", || {
        done.load(std::sync::atomic::Ordering::SeqCst)
    });
}

/// What the user did while the host was not running reaches Drive at the next
/// start, and nothing is trashed there for being gone from the disk.
#[test]
fn changes_made_while_the_host_was_off_land_at_the_next_start() {
    let f = Fixture::new();
    let mut root = root(&f);
    let out = TempDir::new("out");
    list(&root.path);
    list(&root.path.join("docs"));
    let a = root.path.join("a.txt");
    let b = root.path.join("docs").join("b.txt");
    assert_eq!(fetch(&a, &out.0), b"alpha");
    assert_eq!(fetch(&b, &out.0), b"beta");
    let before = revision_on_drive(&f, "docs/b.txt");
    std::thread::sleep(SETTLED);

    drop(root.connection.take());
    write_in_place(&a, "omega");
    overwrite(&root.path.join("new.txt"), "made offline");
    std::fs::create_dir(root.path.join("trip")).unwrap();
    overwrite(&root.path.join("trip").join("day1.txt"), "sun");
    cmd(&[
        "move".as_ref(),
        b.as_os_str(),
        root.path.join("c.txt").as_os_str(),
    ]);
    cmd(&["del".as_ref(), root.path.join("what？.txt").as_os_str()]);
    assert!(!root.path.join("what？.txt").exists());

    let _drain = start_again(&f, &mut root);
    scanned(&root);
    eventually("the edit lands", || on_drive(&f, "a.txt", b"omega"));
    eventually("the new file lands", || {
        on_drive(&f, "new.txt", b"made offline")
    });
    eventually("the new folder lands", || {
        on_drive(&f, "trip/day1.txt", b"sun")
    });
    eventually("the move lands", || on_drive(&f, "c.txt", b"beta"));
    eventually("what was deleted is back", || {
        root.path.join("what？.txt").exists()
    });
    std::thread::sleep(SETTLED);
    assert_eq!(
        revision_on_drive(&f, "c.txt"),
        before,
        "a move sends no bytes"
    );
    let mut all: Vec<String> = f.drive.tree().into_keys().collect();
    all.sort();
    assert_eq!(
        all,
        [
            "a.txt",
            "big.bin",
            "c.txt",
            "docs",
            "new.txt",
            "trip",
            "trip/day1.txt",
            "what?.txt"
        ]
    );
    assert_eq!(fetch(&root.path.join("what？.txt"), &out.0), b"why");
    assert!(
        root.connection
            .as_ref()
            .unwrap()
            .problems()
            .list()
            .is_empty()
    );
}

/// A folder renamed while the host was off is renamed on Drive, and what it
/// holds stays where it is.
#[test]
fn a_folder_renamed_while_the_host_was_off_is_renamed_on_drive() {
    let f = Fixture::new();
    let mut root = root(&f);
    list(&root.path);
    list(&root.path.join("docs"));
    drop(root.connection.take());
    let papers = root.path.join("papers");
    cmd(&[
        "move".as_ref(),
        root.path.join("docs").as_os_str(),
        papers.as_os_str(),
    ]);
    let _drain = start_again(&f, &mut root);
    scanned(&root);
    eventually("the rename lands", || on_drive(&f, "papers/b.txt", b"beta"));
    std::thread::sleep(SETTLED);
    assert!(f.drive.lookup("docs").is_none());
    assert!(!root.path.join("docs").exists());
    assert!(papers.join("b.txt").exists());
}

#[test]
fn a_root_connected_again_after_a_restart_still_takes_changes() {
    let f = Fixture::new();
    let mut root = root(&f);
    list(&root.path);
    list(&root.path.join("docs"));

    drop(root.connection.take());
    let _drain = start_again(&f, &mut root);

    let b = root.path.join("docs").join("b.txt");
    cmd(&["del".as_ref(), b.as_os_str()]);
    eventually(
        "a file deleted after the restart is gone from Drive",
        || f.drive.lookup("docs/b.txt").is_none(),
    );
    assert!(!b.exists());
}

/// The revision Drive has for `name` in its root folder.
fn revision_on_drive(f: &Fixture, name: &str) -> Option<String> {
    let uid = f.drive.lookup(name)?;
    let node =
        f.rt.block_on(pdfs_drive::DriveApi::get_node(&f.client, &uid))
            .unwrap()?;
    pdfs_drive::node_revision_id(&node)
}

/// Longer than the watch waits before it settles a path, and its next try.
const SETTLED: Duration = Duration::from_secs(4);

/// Run a PowerShell `script` as another process, with `$p` the path `file`.
fn powershell(file: &Path, script: &str) {
    let status = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg(format!(
            "$ErrorActionPreference = 'Stop'; $p = '{}'; {script}",
            file.display()
        ))
        .status()
        .unwrap();
    assert!(status.success(), "powershell {script}: {status}");
}

/// List `folder` from another process, which must find it empty.
fn lists_nothing(folder: &Path) {
    powershell(
        folder,
        "if ([IO.Directory]::GetFileSystemEntries($p).Count -ne 0) { exit 3 }",
    );
}

/// Write `content` over the start of `file`, which stays the same file, as a
/// database does.
fn write_in_place(file: &Path, content: &str) {
    powershell(
        file,
        &format!(
            "$s = [IO.File]::Open($p, 'Open', 'Write'); \
             $b = [Text.Encoding]::ASCII.GetBytes('{content}'); \
             $s.Write($b, 0, $b.Length); $s.Close()"
        ),
    );
}

/// Write `file` anew with `content` (`CREATE_ALWAYS`), as most programs save.
fn overwrite(file: &Path, content: &str) {
    powershell(file, &format!("[IO.File]::WriteAllText($p, '{content}')"));
}

/// What Drive has at the top, sorted.
fn top_of_drive(f: &Fixture) -> Vec<String> {
    let mut names: Vec<String> = f.drive.tree().into_keys().collect();
    names.retain(|name| !name.contains('/'));
    names.sort();
    names
}

/// A rename takes a placeholder out of sync as an edit does, but it must not
/// download the file, nor send it again.
#[test]
fn a_renamed_file_is_not_transferred_again() {
    let f = Fixture::new();
    let root = root(&f);
    let out = TempDir::new("out");
    list(&root.path);
    let before = revision_on_drive(&f, "big.bin");
    assert!(before.is_some());

    let from = root.path.join("big.bin");
    let to = root.path.join("online-only.bin");
    assert!(!hydrated(&from));
    cmd(&["move".as_ref(), from.as_os_str(), to.as_os_str()]);
    eventually("the rename lands", || {
        f.drive.lookup("online-only.bin").is_some()
    });
    std::thread::sleep(SETTLED);
    assert!(!hydrated(&to), "a rename downloads nothing");
    assert_eq!(revision_on_drive(&f, "online-only.bin"), before);
    assert_eq!(fetch(&to, &out.0), f.big);

    let a = root.path.join("a.txt");
    let again = root.path.join("hydrated.txt");
    let before = revision_on_drive(&f, "a.txt");
    assert_eq!(fetch(&a, &out.0), b"alpha");
    assert!(hydrated(&a));
    cmd(&["move".as_ref(), a.as_os_str(), again.as_os_str()]);
    eventually("the second rename lands", || {
        f.drive.lookup("hydrated.txt").is_some()
    });
    std::thread::sleep(SETTLED);
    assert_eq!(revision_on_drive(&f, "hydrated.txt"), before);
    assert!(hydrated(&again), "and it keeps its bytes");
}

/// The other side of the test above: an edit that keeps the length, and one
/// renamed before it was settled, are edits all the same.
#[test]
fn an_edit_that_keeps_the_length_lands_on_drive() {
    let f = Fixture::new();
    let root = root(&f);
    let out = TempDir::new("out");
    list(&root.path);
    let a = root.path.join("a.txt");
    assert_eq!(fetch(&a, &out.0), b"alpha");

    write_in_place(&a, "omega");
    eventually("the edit lands on Drive", || {
        on_drive(&f, "a.txt", b"omega")
    });

    std::thread::sleep(SETTLED);
    let moved = root.path.join("moved.txt");
    write_in_place(&a, "gamma");
    cmd(&["move".as_ref(), a.as_os_str(), moved.as_os_str()]);
    eventually("an edit renamed at once lands on Drive", || {
        on_drive(&f, "moved.txt", b"gamma")
    });
}

/// The ways programs save a file: written anew, or a temporary file moved over
/// it. Neither leaves a second file on Drive.
#[test]
fn a_file_saved_anew_stays_one_file_on_drive() {
    let f = Fixture::new();
    let root = root(&f);
    list(&root.path);
    let names = ["a.txt", "big.bin", "docs", "what?.txt"];
    let uid = f.drive.lookup("a.txt");
    let a = root.path.join("a.txt");

    overwrite(&a, "omega");
    eventually("the save lands on Drive", || {
        on_drive(&f, "a.txt", b"omega")
    });
    assert_eq!(f.drive.lookup("a.txt"), uid, "as the same file");
    std::thread::sleep(SETTLED);
    overwrite(&a, "saved twice");
    eventually("the next save lands too", || {
        on_drive(&f, "a.txt", b"saved twice")
    });
    std::thread::sleep(SETTLED);
    assert_eq!(top_of_drive(&f), names);

    let outside = TempDir::new("outside");
    let temporary = outside.0.join("a.tmp");
    std::fs::write(&temporary, b"moved over it").unwrap();
    cmd(&[
        "move".as_ref(),
        "/y".as_ref(),
        temporary.as_os_str(),
        a.as_os_str(),
    ]);
    eventually("a file moved over it lands on Drive", || {
        on_drive(&f, "a.txt", b"moved over it")
    });
    std::thread::sleep(SETTLED);
    assert_eq!(top_of_drive(&f), names);
}

/// A folder renamed here and then trashed elsewhere goes: the rename left
/// nothing that counts as a local change.
#[test]
fn a_renamed_folder_still_follows_drive() {
    let f = Fixture::new();
    let root = root(&f);
    list(&root.path);
    list(&root.path.join("docs"));
    let remote = Remote::open(
        f.provider.clone(),
        Arc::new(f.client.clone()),
        f.rt.handle().clone(),
    )
    .expect("follow the fake Drive");
    let _follow = Follow::start(&root.path, remote, Duration::from_millis(200));
    let papers = root.path.join("papers");
    cmd(&[
        "move".as_ref(),
        root.path.join("docs").as_os_str(),
        papers.as_os_str(),
    ]);
    eventually("the rename lands", || f.drive.lookup("papers").is_some());
    std::thread::sleep(SETTLED);
    f.drive.device().trash("papers");
    eventually("the folder goes", || !papers.exists());
}

/// The user's keys below `Desktop\NameSpace`, where Explorer finds the entries
/// of its navigation pane, by the id of their sync root.
/// `GetCurrentSyncRoots` lists only a packaged app's own roots.
fn navigation_pane() -> String {
    let out = Command::new("reg")
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Desktop\NameSpace",
            "/s",
        ])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn a_root_in_explorers_navigation_pane_is_served_like_any_other() {
    let f = Fixture::new();
    let entry = shell::Entry {
        key: "pdfs-test",
        name: "Proton Drive (entry test)",
        version: "0.1",
        icon: r"%SystemRoot%\System32\imageres.dll,3",
    };
    let identity = f.provider.root_identity();
    let mut root = root_after(&f, "Proton Drive", |path| {
        shell::announce(path, &entry, &identity).expect("announce");
        // Again, as at every start of the host.
        shell::announce(path, &entry, &identity).expect("announce again");
    });
    let entries = navigation_pane();
    assert_eq!(entries.matches("!pdfs-test").count(), 1, "{entries}");

    let out = TempDir::new("out");
    list(&root.path);
    assert_eq!(fetch(&root.path.join("a.txt"), &out.0), b"alpha");
    list(&root.path.join("docs"));

    // Refused while the root is connected.
    drop(root.connection.take());
    shell::withdraw(entry.key).expect("withdraw");
    let entries = navigation_pane();
    assert!(!entries.contains("!pdfs-test"), "{entries}");
}
