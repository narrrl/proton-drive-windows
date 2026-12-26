//! A host that is killed at any moment loses nothing.
//!
//! The host of such a run is a process of its own: this test binary, started
//! again for [`the_host_of_a_kill_run`]. It ends the way a crash ends it, either
//! after a time drawn from the seed or right after the nth change Drive made,
//! before the host hears that it was made. Its Drive outlives it in a journal
//! on disk (`FakeDrive::on_disk`). This process is the user, who makes, edits,
//! moves and deletes files in the folder all the while.
//!
//! At the end the folder and Drive must hold the same, and every file as the
//! user left it. One thing may differ: what the user deleted around a kill can
//! be back. A file that is gone from the disk may as well have been lost there,
//! so the first scan brings back what Drive still has.

#![cfg(windows)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pdfs_cfapi::follow::{Follow, Gate};
use pdfs_cfapi::syncroot;
use pdfs_cfapi::test_support::TempDir;
use pdfs_cfapi::{Local, Provider, Remote};
use pdfs_drive::DriveApi;
use pdfs_drive::sim::fake_drive::{Entry, FakeDrive, Faults};
use pdfs_drive::sim::rng::Rng;
use pdfs_store::cache::ContentCache;
use pdfs_store::db::Db;
use pdfs_vfs::standalone::DriveHost;

/// Longer than any run takes. Windows itself gives up on a host after a
/// minute.
const STUCK: Duration = Duration::from_secs(300);

/// What the host's process reads from its environment.
const DIR: &str = "PDFS_KILL_DIR";
const SEED: &str = "PDFS_KILL_SEED";
/// The change Drive makes last, `0` for none.
const LAST_CHANGE: &str = "PDFS_KILL_LAST_CHANGE";
/// Replays one seed instead of the usual ones.
const ONLY_SEED: &str = "PDFS_SIM_SEED";

/// How often a run kills its host.
const KILLS: usize = 4;
/// How long a host may take to serve what the last one left.
const START: Duration = Duration::from_secs(60);
/// How long Drive and the folder may take to agree at the end.
const SETTLE: Duration = Duration::from_secs(90);
/// How long they must agree for. A path is looked at once it has been quiet
/// for a while.
const QUIET: Duration = Duration::from_secs(5);

/// A folder's contents by path, `None` for a folder.
type Tree = BTreeMap<String, Option<Vec<u8>>>;

/// When a host dies.
#[derive(Clone, Copy, Debug)]
enum Death {
    After(Duration),
    /// Once Drive has made this many changes for it.
    OnChange(u64),
    /// Not planned: the last host of a run.
    Never,
}

struct Run {
    dir: TempDir,
    host: Option<Child>,
    /// What the user has.
    model: Tree,
    /// What was deleted or moved away, which a kill can bring back.
    deleted: BTreeSet<String>,
    log: Vec<String>,
    started: Instant,
}

impl Run {
    fn root(&self) -> PathBuf {
        self.dir.0.join("Proton Drive")
    }

    fn at(&self, path: &str) -> PathBuf {
        self.root().join(path.replace('/', "\\"))
    }

    fn note(&mut self, line: String) {
        let at = self.started.elapsed().as_secs_f64();
        let line = format!("{at:>8.3}s {line}");
        // For the watchdog.
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.0.join("run.log"));
        if let Ok(mut log) = log {
            let _ = writeln!(log, "{line}");
        }
        self.log.push(line);
    }

    fn execute(&mut self, rng: &mut Rng) -> Result<(), String> {
        std::fs::create_dir(self.root()).map_err(|e| e.to_string())?;
        for _ in 0..KILLS {
            let death = match rng.chance(0.5) {
                // Long enough for the watch to look at what changed.
                true => Death::After(Duration::from_millis(rng.between(100, 9000))),
                false => Death::OnChange(rng.between(1, 10)),
            };
            self.start(rng.next_u64(), death)?;
            self.work(rng, death)?;
        }
        self.start(rng.next_u64(), Death::Never)?;
        self.agree()
    }

    fn start(&mut self, seed: u64, death: Death) -> Result<(), String> {
        let ready = self.dir.0.join("ready");
        let _ = std::fs::remove_file(&ready);
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.0.join("host.log"))
            .map_err(|e| e.to_string())?;
        let last_change = match death {
            Death::OnChange(n) => n,
            _ => 0,
        };
        let host = Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
            .args(["--ignored", "--exact", "--nocapture"])
            .arg("the_host_of_a_kill_run")
            .env(DIR, &self.dir.0)
            .env(SEED, seed.to_string())
            .env(LAST_CHANGE, last_change.to_string())
            // It ends with this process, whose end closes the pipe.
            .stdin(Stdio::piped())
            .stdout(log.try_clone().map_err(|e| e.to_string())?)
            .stderr(log)
            .spawn()
            .map_err(|e| format!("the host did not start: {e}"))?;
        let _ = std::fs::write(self.dir.0.join("host.pid"), host.id().to_string());
        self.host = Some(host);
        let deadline = Instant::now() + START;
        while !ready.exists() {
            // What the last host left can use up the changes of this one.
            if self.dead() && matches!(death, Death::OnChange(_)) {
                break;
            }
            if self.dead() || Instant::now() > deadline {
                return Err("restart: the host does not serve what was left".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        self.note(format!("a host is up (death: {death:?})"));
        Ok(())
    }

    fn dead(&mut self) -> bool {
        self.host
            .as_mut()
            .is_none_or(|host| !matches!(host.try_wait(), Ok(None)))
    }

    fn dies_within(&mut self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        while !self.dead() {
            if Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }

    /// Kill the host if it still runs.
    fn end(&mut self) {
        if let Some(mut host) = self.host.take() {
            let _ = host.kill();
            let _ = host.wait();
        }
    }

    /// Change the folder until the host is dead, and once more after that.
    fn work(&mut self, rng: &mut Rng, death: Death) -> Result<(), String> {
        let since = Instant::now();
        let limit = match death {
            Death::After(limit) => limit,
            _ => Duration::from_secs(12),
        };
        while !self.dead() && since.elapsed() < limit {
            // Now and then a rest, in which the watch gets to look.
            let rest = match rng.chance(0.15) {
                true => rng.between(1500, 3500),
                false => rng.below(250),
            };
            let until = Instant::now() + Duration::from_millis(rest);
            while Instant::now() < until && !self.dead() && since.elapsed() < limit {
                std::thread::sleep(Duration::from_millis(10));
            }
            self.change(rng)?;
        }
        self.end();
        self.note(format!("killed after {:?} ({death:?})", since.elapsed()));
        if rng.chance(0.5) {
            self.change(rng)?;
        }
        // The disk is the user's: a kill takes nothing from it, and what was
        // made here reads without a host. Only that is read. A deleted file
        // the kill brought back is online-only. So is, seldom, a file whose
        // upload landed just as a host before this one was killed: the next
        // one takes the new revision for another device's. Its content is on
        // Drive, and compared at the end.
        /// `ERROR_CLOUD_FILE_PROVIDER_NOT_RUNNING` and
        /// `ERROR_CLOUD_FILE_PROVIDER_TERMINATED`.
        const ONLINE_ONLY: [i32; 2] = [362, 404];
        let mut online_only = Vec::new();
        for (path, content) in &self.model {
            let at = self.at(path);
            let disk = match content {
                None => at.is_dir().then_some(None),
                Some(_) => match retried(|| std::fs::read(&at)) {
                    Ok(bytes) => Some(Some(bytes)),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                    Err(e) if e.raw_os_error().is_some_and(|e| ONLINE_ONLY.contains(&e)) => {
                        online_only.push(path.clone());
                        continue;
                    }
                    Err(e) => return Err(format!("no loss: {path} cannot be read: {e}")),
                },
            };
            if disk.as_ref() != Some(content) {
                return Err(format!(
                    "no loss: {path} is {} on the disk, and was {}",
                    shown(disk.as_ref()),
                    shown(Some(content))
                ));
            }
        }
        if !online_only.is_empty() {
            self.note(format!("online-only: {online_only:?}"));
        }
        Ok(())
    }

    /// Make one change, on the disk and in the model.
    fn change(&mut self, rng: &mut Rng) -> Result<(), String> {
        let files: Vec<String> = self.paths(|content| content.is_some());
        let folders: Vec<String> = self.paths(|content| content.is_none());
        let name = |rng: &mut Rng, names: &[&str]| (*rng.pick(names).expect("a name")).to_owned();
        let free = |run: &Run, rng: &mut Rng, names: &[&str]| {
            let name = name(rng, names);
            match rng.pick(&run.paths(|content| content.is_none())) {
                Some(folder) if rng.chance(0.5) => format!("{folder}/{name}"),
                _ => name,
            }
        };
        const FILES: [&str; 5] = ["a.txt", "b.txt", "c.bin", "d", "e.md"];
        const FOLDERS: [&str; 3] = ["x", "y", "z"];
        let content = |rng: &mut Rng| {
            let len = rng.below(60);
            let first = rng.below(26);
            (0..len).map(|i| b'a' + ((first + i) % 26) as u8).collect()
        };
        match rng.below(100) {
            0..40 => {
                let path = free(self, rng, &FILES);
                let bytes: Vec<u8> = content(rng);
                let at = self.at(&path);
                let what = format!("write {path} ({} bytes)", bytes.len());
                if !self.attempt(what, || std::fs::write(&at, &bytes))? {
                    return Ok(());
                }
                self.model.insert(path, Some(bytes));
            }
            40..55 => {
                let Some(path) = rng.pick(&files).cloned() else {
                    return Ok(());
                };
                let more: Vec<u8> = content(rng);
                let at = self.at(&path);
                let what = format!("append {} bytes to {path}", more.len());
                let add = || {
                    let mut file = OpenOptions::new().append(true).open(&at)?;
                    file.write_all(&more)
                };
                if !self.attempt(what, add)? {
                    return Ok(());
                }
                if let Some(Some(bytes)) = self.model.get_mut(&path) {
                    bytes.extend(more);
                }
            }
            55..75 => {
                let Some(from) = rng.pick(&files).cloned() else {
                    return Ok(());
                };
                let to = free(self, rng, &FILES);
                if from == to {
                    return Ok(());
                }
                let (old, new) = (self.at(&from), self.at(&to));
                let what = format!("rename {from} to {to}");
                if !self.attempt(what, || std::fs::rename(&old, &new))? {
                    return Ok(());
                }
                let bytes = self.model.remove(&from).expect("picked");
                self.model.insert(to, bytes);
                self.deleted.insert(from);
            }
            75..85 => {
                let Some(path) = rng.pick(&files).cloned() else {
                    return Ok(());
                };
                let at = self.at(&path);
                if !self.attempt(format!("delete {path}"), || std::fs::remove_file(&at))? {
                    return Ok(());
                }
                self.model.remove(&path);
                self.deleted.insert(path);
            }
            85..95 => {
                let path = name(rng, &FOLDERS);
                if self.model.contains_key(&path) {
                    return Ok(());
                }
                let at = self.at(&path);
                if !self.attempt(format!("mkdir {path}"), || std::fs::create_dir_all(&at))? {
                    return Ok(());
                }
                self.model.insert(path, None);
            }
            _ => {
                let to = name(rng, &FOLDERS);
                let Some(from) = rng.pick(&folders).cloned() else {
                    return Ok(());
                };
                // A folder a kill brought back can be in the way.
                if self.model.contains_key(&to) || self.at(&to).exists() {
                    return Ok(());
                }
                let (old, new) = (self.at(&from), self.at(&to));
                let what = format!("rename folder {from} to {to}");
                if !self.attempt(what, || std::fs::rename(&old, &new))? {
                    return Ok(());
                }
                let inside = format!("{from}/");
                for path in self.paths(|_| true) {
                    let Some(rest) = path.strip_prefix(&inside) else {
                        continue;
                    };
                    let content = self.model.remove(&path).expect("listed");
                    self.model.insert(format!("{to}/{rest}"), content);
                    self.deleted.insert(path);
                }
                self.model.remove(&from);
                // So does what a kill brought back in it.
                let back: Vec<String> = self
                    .deleted
                    .iter()
                    .filter_map(|path| path.strip_prefix(&inside))
                    .map(|rest| format!("{to}/{rest}"))
                    .collect();
                self.deleted.extend(back);
                self.model.insert(to, None);
                self.deleted.insert(from);
            }
        }
        Ok(())
    }

    fn paths(&self, wanted: impl Fn(&Option<Vec<u8>>) -> bool) -> Vec<String> {
        let wanted = self.model.iter().filter(|(_, content)| wanted(content));
        wanted.map(|(path, _)| path.clone()).collect()
    }

    /// Make a change, and once more under a new host if this one died in it, as
    /// its user would. The host may have noted the change before it died, and
    /// then the next one makes it. Returns whether it was made.
    fn attempt(
        &mut self,
        what: String,
        change: impl Fn() -> io::Result<()> + Sync,
    ) -> Result<bool, String> {
        /// `ERROR_CLOUD_FILE_PROVIDER_NOT_RUNNING`,
        /// `ERROR_CLOUD_FILE_REQUEST_ABORTED`,
        /// `ERROR_CLOUD_FILE_REQUEST_CANCELED`,
        /// `ERROR_CLOUD_FILE_PROVIDER_TERMINATED`,
        /// `ERROR_CLOUD_FILE_REQUEST_TIMEOUT`, `ERROR_INVALID_HANDLE` in the
        /// moment it dies, `ERROR_OPERATION_ABORTED` for a change the user
        /// cancelled, and `ERROR_FLT_INVALID_NAME_REQUEST`, which Windows gave
        /// a program three milliseconds after a kill.
        const NO_HOST: [i32; 8] = [362, 393, 398, 404, 426, 6, 995, 0x801F_0005_u32 as i32];
        let served = self.host.is_some();
        let (done, replaced) = self.made(&change)?;
        self.note(format!("{what} = {done:?}"));
        if replaced {
            // Seldom, and worth seeing in a run that passes too.
            eprintln!("{what} waited for a dead host and ended with {done:?}");
        }
        match done {
            Ok(()) => return Ok(true),
            Err(error)
                if error.raw_os_error().is_some_and(|e| NO_HOST.contains(&e))
                    && (replaced || self.dies_within(Duration::from_secs(2))) => {}
            Err(error) => return Err(format!("the folder refuses: {what}: {error}")),
        }
        // Without a host none can have noted it: the user has what they had.
        if !served {
            return Ok(false);
        }
        if !replaced {
            self.start(0, Death::Never)?;
        }
        match retried(change) {
            Ok(()) => self.note(format!("{what}, again = Ok(())")),
            // The new host was faster.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.note(format!("{what}, again: made already"));
            }
            Err(error) => return Err(format!("the folder refuses: {what}, again: {error}")),
        }
        Ok(true)
    }

    /// Make a change. If the host dies and the change goes on waiting for it,
    /// start the next one, and then cancel the change, as its user would:
    /// Windows does not give up on a delete by itself, and does not ask the
    /// next host about it. Also returns whether a next one was started.
    fn made(
        &mut self,
        change: &(impl Fn() -> io::Result<()> + Sync),
    ) -> Result<(io::Result<()>, bool), String> {
        let served = self.host.is_some();
        std::thread::scope(|scope| {
            let (tell, told) = std::sync::mpsc::channel();
            let program = scope.spawn(move || {
                let _ = tell.send(this_thread());
                retried(change)
            });
            let thread = told.recv().map_err(|_| "a change did not start")?;
            let mut gone = None;
            let mut replaced = false;
            while !program.is_finished() {
                if served && !replaced && self.dead() {
                    let since: Instant = *gone.get_or_insert_with(Instant::now);
                    if since.elapsed() > Duration::from_secs(3) {
                        self.note("a program still waits for the dead host".into());
                        self.start(0, Death::Never)?;
                        replaced = true;
                    }
                }
                let waited = gone.map(|since| since.elapsed());
                if replaced && waited.is_some_and(|waited| waited > Duration::from_secs(10)) {
                    self.note("the user cancels it".into());
                    cancel(thread);
                    gone = Some(Instant::now());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let done = program.join().map_err(|_| "a change panicked")?;
            Ok((done, replaced))
        })
    }

    /// Wait until the folder and Drive agree and stay so, then compare them
    /// with what the user left.
    fn agree(&mut self) -> Result<(), String> {
        let deadline = Instant::now() + SETTLE;
        let mut since = None;
        let (mut disk, mut drive) = (Tree::new(), Tree::new());
        loop {
            if self.dead() {
                return Err("the host ended by itself".into());
            }
            let now = (
                read(&self.root()).unwrap_or_default(),
                on_drive(&self.dir.0.join("drive.journal"))?,
            );
            if (&now.0, &now.1) != (&disk, &drive) {
                since = None;
            }
            (disk, drive) = now;
            let good = disk == drive && self.differs(&drive).is_none();
            match since {
                Some(at) if good && Instant::elapsed(&at) > QUIET => return Ok(()),
                Some(_) if good => {}
                _ => since = good.then(Instant::now),
            }
            if Instant::now() > deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        if let Some(lost) = self.differs(&drive) {
            return Err(format!("no loss: {lost} on Drive"));
        }
        let paths: BTreeSet<&String> = disk.keys().chain(drive.keys()).collect();
        let differs = paths
            .into_iter()
            .filter(|path| disk.get(*path) != drive.get(*path))
            .map(|path| {
                format!(
                    "{path} is {} on the disk and {} on Drive",
                    shown(disk.get(path)),
                    shown(drive.get(path))
                )
            });
        Err(format!(
            "convergence: {}",
            differs.collect::<Vec<_>>().join("; ")
        ))
    }

    /// The first thing in `tree` that is not as the user left it.
    fn differs(&self, tree: &Tree) -> Option<String> {
        for (path, content) in &self.model {
            if tree.get(path) != Some(content) {
                return Some(format!(
                    "{path} was {} and is {}",
                    shown(Some(content)),
                    shown(tree.get(path))
                ));
            }
        }
        let back = |path: &str| {
            // With a folder comes what was in it.
            self.deleted.iter().any(|gone| {
                path.strip_prefix(gone.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
                    || gone.starts_with(&format!("{path}/"))
            })
        };
        tree.keys()
            .find(|path| !self.model.contains_key(*path) && !back(path))
            .map(|path| format!("{path}, which nobody made, is {}", shown(tree.get(path))))
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        self.end();
        if let Err(error) = syncroot::unregister(&self.root()) {
            eprintln!("unregistering the test sync root failed: {error}");
        }
    }
}

fn shown(content: Option<&Option<Vec<u8>>>) -> String {
    match content {
        None => "missing".into(),
        Some(None) => "a folder".into(),
        Some(Some(bytes)) => format!("{:?}", String::from_utf8_lossy(bytes)),
    }
}

/// Do `call` again while the host or the system has the file open, as a
/// program or its user would.
fn retried<T>(call: impl Fn() -> io::Result<T>) -> io::Result<T> {
    /// `ERROR_ACCESS_DENIED`, `ERROR_SHARING_VIOLATION`, `ERROR_LOCK_VIOLATION`.
    const IN_USE: [i32; 3] = [5, 32, 33];
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match call() {
            Err(error)
                if error.raw_os_error().is_some_and(|e| IN_USE.contains(&e))
                    && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            done => return done,
        }
    }
}

fn read(root: &Path) -> io::Result<Tree> {
    fn below(dir: &Path, prefix: &str, tree: &mut Tree) -> io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = format!("{prefix}{}", entry.file_name().to_string_lossy());
            if entry.file_type()?.is_dir() {
                below(&entry.path(), &format!("{path}/"), tree)?;
                tree.insert(path, None);
            } else {
                let bytes = retried(|| std::fs::read(entry.path()))?;
                tree.insert(path, Some(bytes));
            }
        }
        Ok(())
    }
    let mut tree = Tree::new();
    below(root, "", &mut tree)?;
    Ok(tree)
}

fn on_drive(journal: &Path) -> Result<Tree, String> {
    let tree = FakeDrive::tree_on_disk(journal).map_err(|e| format!("read the journal: {e}"))?;
    Ok(tree
        .into_iter()
        .map(|(path, entry)| {
            let content = match entry {
                Entry::Folder => None,
                Entry::File(bytes) => Some(bytes.to_vec()),
            };
            (path, content)
        })
        .collect())
}

/// Run one seed, and keep its files when it fails.
fn run(seed: u64) -> Result<(), String> {
    let mut run = Run {
        dir: TempDir::new(&format!("kill-{seed}")),
        host: None,
        model: Tree::new(),
        deleted: BTreeSet::new(),
        log: Vec::new(),
        started: Instant::now(),
    };
    let dir = run.dir.0.clone();
    let (done, ended) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        if ended.recv_timeout(STUCK) != Err(RecvTimeoutError::Timeout) {
            return;
        }
        let read = |name| std::fs::read_to_string(dir.join(name)).unwrap_or_default();
        eprintln!(
            "seed {seed} failed: stuck for good\n{}\n\nthe host is {}\n\nthe host said:\n{}",
            read("run.log"),
            threads(&read("host.pid")),
            read("host.log")
        );
        die();
    });
    let ran = run.execute(&mut Rng::new(seed));
    drop(done);
    ran.map_err(|failure| {
        run.end();
        let host = std::fs::read_to_string(run.dir.0.join("host.log")).unwrap_or_default();
        format!(
            "seed {seed} failed: {failure}\nreplay with {ONLY_SEED}={seed}\n{}\n\nthe host said:\n{host}",
            run.log.join("\n")
        )
    })
}

#[test]
fn a_killed_host_loses_nothing() {
    /// How many runs go on at once. Each mostly waits.
    const AT_ONCE: usize = 4;
    let seeds = match std::env::var(ONLY_SEED) {
        Ok(seeds) => match seeds.split_once('-') {
            Some((first, last)) => first.parse().expect("a seed")..=last.parse().expect("a seed"),
            None => seeds.parse().map(|seed| seed..=seed).expect("a seed"),
        },
        Err(_) => 1..=8,
    };
    let seeds = Mutex::new(seeds);
    let failed = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..AT_ONCE {
            scope.spawn(|| {
                loop {
                    let Some(seed) = seeds.lock().unwrap().next() else {
                        return;
                    };
                    if let Err(failure) = run(seed) {
                        failed.lock().unwrap().push(failure);
                    }
                }
            });
        }
    });
    let failed = failed.into_inner().unwrap();
    assert!(failed.is_empty(), "{}", failed.join("\n\n"));
}

/// Not a test: what [`Run::start`] starts this binary for.
#[test]
#[ignore = "the host of the kill runs, which start it themselves"]
fn the_host_of_a_kill_run() {
    if let Some(dir) = std::env::var_os(DIR) {
        serve(Path::new(&dir));
    }
}

/// What the threads of process `pid` wait for, or that it is gone.
fn threads(pid: &str) -> String {
    let script = format!(
        "$p = Get-Process -Id {pid} -ErrorAction SilentlyContinue; if ($p) {{ \
         \"there, exited: $($p.HasExited)\"; $p.Threads | \
         ForEach-Object {{ \"$($_.Id) $($_.ThreadState) $($_.WaitReason)\" }} }} else {{ 'gone' }}"
    );
    let asked = Command::new("powershell")
        .args(["-NoProfile", "-Command", &script])
        .output();
    match asked {
        Ok(out) => String::from_utf8_lossy(&out.stdout).into_owned(),
        Err(error) => format!("not known: {error}"),
    }
}

fn this_thread() -> u32 {
    // SAFETY: it only reads the id.
    unsafe { windows::Win32::System::Threading::GetCurrentThreadId() }
}

/// Cancel what thread `id` waits for in the system, as "Cancel" in Explorer
/// does.
fn cancel(id: u32) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::IO::CancelSynchronousIo;
    use windows::Win32::System::Threading::{OpenThread, THREAD_TERMINATE};
    // SAFETY: the handle is closed once, after its last use.
    unsafe {
        if let Ok(thread) = OpenThread(THREAD_TERMINATE, false, id) {
            let _ = CancelSynchronousIo(thread);
            let _ = CloseHandle(thread);
        }
    }
}

/// End this process as a crash does: at once, with nothing cleaned up.
fn die() -> ! {
    use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
    // SAFETY: a process may end itself.
    let _ = unsafe { TerminateProcess(GetCurrentProcess(), 9) };
    std::process::abort()
}

/// The host's process: serve the folder until it is killed, as `pdfs-host`
/// does.
fn serve(dir: &Path) -> ! {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("info,pdfs_cfapi=debug")
        .with_ansi(false)
        .with_writer(io::stderr)
        .try_init();
    std::thread::spawn(|| {
        let _ = io::copy(&mut io::stdin(), &mut io::sink());
        die();
    });
    let number = |name| -> u64 { std::env::var(name).unwrap().parse().unwrap() };
    let last_change = number(LAST_CHANGE);
    let drive = FakeDrive::on_disk(&dir.join("drive.journal"), move |made| {
        if made == last_change {
            die();
        }
    })
    .expect("open the Drive journal");
    let client = Arc::new(drive.client(number(SEED), Faults::lan()));
    let rt = tokio::runtime::Runtime::new().unwrap();
    let db = Arc::new(Db::open(&dir.join("cache.db")).unwrap());
    let cache = ContentCache::open(dir.join("content"), dir.join("pins"), 0, db.clone()).unwrap();
    let top = loop {
        match rt.block_on(client.get_my_files_folder()) {
            Ok(top) => break top,
            Err(error) => eprintln!("reading the top folder failed, trying again: {error}"),
        }
    };
    let provider = Arc::new(Provider::standalone(
        top,
        client.clone(),
        db,
        Arc::new(cache),
        rt.handle().clone(),
    ));
    provider.restore();
    let root = dir.join("Proton Drive");
    syncroot::register(
        &root,
        "Proton Drive (kill runs)",
        "0.1",
        &provider.root_identity(),
    )
    .expect("register the sync root");
    let parts = provider.parts();
    let host = DriveHost::new(
        client.clone(),
        rt.handle().clone(),
        parts.tree.clone(),
        parts.db.clone(),
        parts.cache.clone(),
        parts.writes.clone(),
        drive.root(),
    );
    let _drain = host.start_drain(4);
    let local = Arc::new(Local::new(parts.clone(), host));
    let connection = syncroot::connect(&root, provider.clone(), local).expect("connect");
    let remote = Remote::open(provider, client, rt.handle().clone()).unwrap();
    let gate = Gate {
        ready: connection.scanned(),
        held: Arc::default(),
    };
    let _follow = Follow::start_behind(&root, remote, Duration::from_secs(1), gate);
    std::fs::write(dir.join("ready"), b"").unwrap();
    loop {
        std::thread::park();
    }
}
