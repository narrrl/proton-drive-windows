//! Serving the sync root: the session, the store, the Cloud Files connection,
//! the drain to Drive, the follower of Drive's changes and the link probe.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use pdfs_cfapi::follow::{Follow, Gate, populate};
use pdfs_cfapi::pinning::Pins;
use pdfs_cfapi::shell::{self, Entry};
use pdfs_cfapi::{Identity, Local, Provider, Remote, StandaloneHost, syncroot};
use pdfs_core::auth;
use pdfs_core::config::{AppDirs, app_dir_name};
use pdfs_core::timestamp::now_secs;
use pdfs_drive::DriveApi;
use pdfs_store::cache::ContentCache;
use pdfs_store::db::Db;
use pdfs_vfs::sharing::Sharing;
use pdfs_vfs::standalone::DriveHost;
use proton_drive_rs::Node;
use proton_drive_rs::proton_sdk::ProtonError;
use tracing::{info, warn};

use crate::control::{Control, Served, node_at};
use crate::link::{Hosts, Link, Standing};
use crate::pause::Pause;
use crate::services::Services;

/// How often Drive's changes are read.
const FOLLOW_EVERY: Duration = Duration::from_secs(15);
/// How many uploads run at once.
const DRAIN_WORKERS: usize = 4;
/// How long the drain may take to land what is queued at the end.
const LAST_DRAIN: Duration = Duration::from_secs(20);
/// The same when Windows ends the session, which waits five seconds for a
/// program.
const LAST_DRAIN_AT_SIGN_OUT: Duration = Duration::from_secs(1);

/// Where the store keeps the uid of the My files folder.
const TOP_UID_KEY: &str = "root_uid";

const PROVIDER_NAME: &str = "Proton Drive";

/// Why serving ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// The user, an update or an uninstall asked the host to stop.
    Stop,
    /// The user signs out of Windows, or it shuts down.
    WindowsEnds,
    /// The user signed in: serve again on the new session.
    SignedIn,
    /// The user signed out of Proton.
    SignOut,
    /// Set the folder of another account aside and serve this one's.
    TakeOver,
}

/// The folder and the store hold the files of another account.
#[derive(Debug)]
pub struct OtherAccount;

impl std::fmt::Display for OtherAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "the Proton Drive folder on this device belongs to another account. Sign in to that \
             account again, or run `pdfs-host reset` to set its folder aside and start anew",
        )
    }
}

impl std::error::Error for OtherAccount {}

/// The sync root's folder when none is given: `Proton Drive` in the
/// user's profile folder.
fn default_root() -> Result<PathBuf> {
    let profile = std::env::var_os("USERPROFILE").context("USERPROFILE is not set")?;
    Ok(PathBuf::from(profile).join(PROVIDER_NAME))
}

/// Where the root last served is recorded, for `unregister`.
fn recorded_root(dirs: &AppDirs) -> PathBuf {
    dirs.state_dir().join("sync-root.txt")
}

/// Rename `root`, if it is there, to a free name next to it, and return that
/// name.
fn set_aside(root: &Path) -> std::io::Result<PathBuf> {
    let name = root.file_name().unwrap_or_default().to_string_lossy();
    let aside = (1..)
        .map(|n| match n {
            1 => root.with_file_name(format!("{name} (earlier account)")),
            n => root.with_file_name(format!("{name} (earlier account {n})")),
        })
        .find(|path| !path.exists())
        .expect("a free name");
    if root.exists() {
        std::fs::rename(root, &aside)?;
    }
    Ok(aside)
}

/// The root last served, or where it is by default.
fn served_root(dirs: &AppDirs) -> Result<PathBuf> {
    match std::fs::read_to_string(recorded_root(dirs)) {
        Ok(path) => Ok(PathBuf::from(path.trim())),
        Err(_) => default_root(),
    }
}

/// Show the folder at `path` in Explorer's navigation pane. It works without.
fn announce(path: &Path, root: &Identity) {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let icon = std::env::current_exe()
        .map(|exe| format!("{},0", exe.display()))
        .unwrap_or_default();
    let entry = Entry {
        key: &app_dir_name(),
        name: &name,
        version: env!("CARGO_PKG_VERSION"),
        icon: &icon,
    };
    if let Err(error) = shell::announce(path, &entry, root) {
        warn!(%error, "the folder has no entry in Explorer's navigation pane");
    }
}

/// Turn the sync root back into a plain folder. Placeholders whose bytes
/// were never fetched stay as they are, and open as errors.
pub fn unregister(dirs: &AppDirs) -> Result<()> {
    let path = served_root(dirs)?;
    let withdrawn = shell::withdraw(&app_dir_name());
    match syncroot::unregister(&path).or(withdrawn) {
        Ok(()) => println!("{} is no longer a sync root.", path.display()),
        Err(error) => println!("{} was not a sync root: {error}", path.display()),
    }
    let _ = std::fs::remove_file(recorded_root(dirs));
    Ok(())
}

/// Set the folder of the account served so far aside, and forget what the store
/// and the cache hold of it, so another account can use this device.
///
/// Refused while changes wait for Drive: they are nowhere else. The folder is
/// renamed, not removed. Downloaded files stay in it, and files that were only
/// online stay as entries that do not open.
pub fn reset(dirs: &AppDirs) -> Result<PathBuf> {
    Account {
        root: served_root(dirs)?,
        record: recorded_root(dirs),
        store: dirs.db_path(),
        cache: dirs.content_cache_dir(),
        pins: dirs.pins_path(),
    }
    .set_aside()
}

/// Where one account's files and what is known of them are.
struct Account {
    root: PathBuf,
    /// The file that names `root`.
    record: PathBuf,
    store: PathBuf,
    cache: PathBuf,
    pins: PathBuf,
}

impl Account {
    fn set_aside(self) -> Result<PathBuf> {
        let Account {
            root,
            record,
            store: db_path,
            cache,
            pins,
        } = self;
        if db_path.exists() {
            let db = Db::open(&db_path).context("open the store")?;
            let waiting = db.pending_ops().context("read the queue")?.len();
            if waiting > 0 {
                bail!(
                    "{waiting} changes in the folder have not reached Drive yet. Sign in to the \
                 account they belong to and wait until they are uploaded"
                );
            }
        }
        let _ = shell::withdraw(&app_dir_name());
        let _ = syncroot::unregister(&root);
        let aside = set_aside(&root).with_context(|| format!("rename {}", root.display()))?;
        let _ = std::fs::remove_file(record);
        // The store goes last: it is what says whose the folder is.
        // Bytes a crash left without a place are nowhere else either.
        for kept in ["recovery", "staging"] {
            let from = cache.join(kept);
            if std::fs::read_dir(&from).is_ok_and(|mut items| items.next().is_some()) {
                std::fs::create_dir_all(&aside)?;
                std::fs::rename(&from, aside.join(format!("pdfs {kept}")))
                    .with_context(|| format!("keep {}", from.display()))?;
            }
        }
        if cache.exists() {
            std::fs::remove_dir_all(&cache)
                .with_context(|| format!("empty {}", cache.display()))?;
        }
        let _ = std::fs::remove_file(pins);
        for suffix in ["-wal", "-shm", ""] {
            let file = PathBuf::from(format!("{}{suffix}", db_path.display()));
            if file.exists() {
                std::fs::remove_file(&file)
                    .with_context(|| format!("remove {}", file.display()))?;
            }
        }
        info!(aside = %aside.display(), "the folder of the earlier account is set aside");
        Ok(aside)
    }
}

/// The My files folder, as Drive gives it or as the store remembers it, so the
/// host also starts without a network: what is on this device opens, and
/// changes wait until Drive can be reached.
fn top_folder(asked: Result<Node, ProtonError>, db: &Db) -> Result<(Node, Standing)> {
    let error = match asked {
        Ok(top) => {
            // Another account's folder would be taken for changes to this
            // one's, and its files uploaded here.
            let before = db.state_str(TOP_UID_KEY).context("read the store")?;
            if before.is_some_and(|before| before != top.uid.to_string()) {
                return Err(OtherAccount.into());
            }
            let kept = db
                .upsert_node(&top)
                .and_then(|()| db.set_state_str(TOP_UID_KEY, &top.uid.to_string()));
            if let Err(error) = kept {
                warn!(%error, "the My files folder could not be kept for a start without a network");
            }
            return Ok((top, Standing::Up));
        }
        Err(error) => error,
    };
    let known = db
        .state_str(TOP_UID_KEY)
        .ok()
        .flatten()
        .and_then(|uid| db.node_by_uid(&uid).ok().flatten());
    match known {
        Some(top) => {
            warn!(%error, "My files comes from the store; Drive did not answer");
            Ok((top, Standing::after(&error)))
        }
        None => Err(error).context("read the My files folder"),
    }
}

/// Send [`End::Stop`] when `pdfs-host stop` or Ctrl+C asks for it. Called
/// before anything else starts, so a `stop` that comes meanwhile is not lost.
pub fn stop_when_asked(ends: Sender<End>) -> Result<()> {
    let stop = crate::single::StopSignal::new()?;
    let asked = ends.clone();
    std::thread::Builder::new()
        .name("stop".into())
        .spawn(move || {
            stop.wait();
            let _ = asked.send(End::Stop);
        })?;
    std::thread::Builder::new()
        .name("ctrl-c".into())
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            if rt.block_on(tokio::signal::ctrl_c()).is_ok() {
                let _ = ends.send(End::Stop);
            }
        })?;
    Ok(())
}

/// Serve the sync root until `ends` says why to stop, which is returned. `up`
/// is called once it is served.
pub fn run(
    dirs: &AppDirs,
    root: Option<PathBuf>,
    ends: &Receiver<End>,
    up: impl FnOnce(&Arc<Served>),
) -> Result<End> {
    let path = match root {
        Some(path) => path,
        None => default_root()?,
    };
    let config = dirs.load_config();
    std::fs::create_dir_all(dirs.state_dir())?;
    let db = Arc::new(Db::open(&dirs.db_path()).context("open the store")?);
    let cache = Arc::new(
        ContentCache::open(
            dirs.content_cache_dir(),
            dirs.pins_path(),
            config.resolved_cache_budget(),
            db.clone(),
        )
        .context("open the content cache")?,
    );

    let rt = tokio::runtime::Runtime::new()?;
    let (client, session) = rt
        .block_on(auth::resume_client())
        .context("resume the session (run `pdfs-host login` first)")?;
    let client = client.with_small_file_upload(config.small_uploads.unwrap_or(true));
    let drive: Arc<dyn DriveApi> = Arc::new(client.clone());
    let (top, standing) = top_folder(rt.block_on(drive.get_my_files_folder()), &db)?;
    let pause = Pause::load(&db);
    let reads = StandaloneHost::default();
    reads.set_online(standing == Standing::Up);
    let provider = Arc::new(Provider::standalone_on(
        top,
        drive.clone(),
        db,
        cache,
        rt.handle().clone(),
        reads.clone(),
    ));
    let root_uid = provider.root().clone();
    let restored = provider.restore();
    info!(
        restored,
        "folders listed at an earlier start are known again"
    );

    std::fs::create_dir_all(&path)
        .with_context(|| format!("make the sync root {}", path.display()))?;
    announce(&path, &provider.root_identity());
    syncroot::register(
        &path,
        PROVIDER_NAME,
        env!("CARGO_PKG_VERSION"),
        &provider.root_identity(),
    )
    .with_context(|| format!("register the sync root {}", path.display()))?;

    if let Err(error) = std::fs::write(recorded_root(dirs), path.display().to_string()) {
        warn!(%error, "the sync root's place could not be recorded");
    }

    let parts = provider.parts();
    let host = DriveHost::new(
        drive.clone(),
        rt.handle().clone(),
        parts.tree.clone(),
        parts.db.clone(),
        parts.cache.clone(),
        parts.writes.clone(),
        root_uid.clone(),
    );
    host.transfers().set_limits(
        config.upload_limit.unwrap_or(0),
        config.download_limit.unwrap_or(0),
    );
    reads.count_toward(host.transfers().clone());
    let drain = host.start_drain(DRAIN_WORKERS);
    let hosts = Hosts::new(host.clone(), reads, pause);
    let link = Link::start(
        hosts.clone(),
        drive.clone(),
        rt.handle().clone(),
        root_uid,
        standing,
    );
    let local = Arc::new(Local::new(parts.clone(), host.clone()));
    let connection = syncroot::connect(&path, provider.clone(), local.clone())
        .with_context(|| format!("connect the sync root {}", path.display()))?;
    let sharing = Sharing::new(
        client,
        drive.clone(),
        rt.handle().clone(),
        parts.cache.clone(),
        host.transfers().clone(),
        parts.tree.clone(),
    );
    let services = Services::new(
        host.clone(),
        parts.db.clone(),
        parts.cache.clone(),
        Some(sharing),
        node_at(path.clone(), move |uid| local.known_as(uid)),
    );
    let served = Arc::new(Served {
        username: auth::load().map(|s| s.username).unwrap_or_default(),
        root: path.clone(),
        provider: provider.clone(),
        hosts: hosts.clone(),
        pins: Pins::new(&path, populate(provider.clone())),
        problems: connection.problems(),
        signed_out: link.signed_out(),
        services,
    });
    let control = Control::start(dirs.control_socket(), served.clone())?;
    let remote = Remote::open(provider.clone(), drive, rt.handle().clone())
        .context("read where Drive's changes stand")?;
    let gate = Gate {
        ready: connection.scanned(),
        held: hosts.held(),
    };
    let follow = Follow::start_behind(&path, remote, FOLLOW_EVERY, gate);
    info!(root = %path.display(), "serving the sync root");

    up(&served);
    drop(served);

    let why = ends.recv().unwrap_or(End::Stop);
    info!(?why, "stopping");
    drop(control);
    drop(follow);
    drop(connection);
    let limit = match why {
        End::WindowsEnds => LAST_DRAIN_AT_SIGN_OUT,
        // Held or out of reach, nothing would go up however long it waits.
        _ if !hosts.is_online() || hosts.pause.holds(now_secs()) => Duration::ZERO,
        _ => LAST_DRAIN,
    };
    if !host.wait_drained(limit) {
        warn!("changes still queued; they go up at the next start");
    }
    drop(link);
    drop(drain);
    if let Err(error) = auth::persist(&session) {
        warn!(%error, "could not save the refreshed session tokens");
    }
    Ok(why)
}

#[cfg(test)]
mod tests {
    use pdfs_cfapi::test_support::TempDir;
    use pdfs_store::db::{OP_MKDIR, PendingOp};

    use super::*;

    fn account(dir: &Path) -> Account {
        let root = dir.join("Proton Drive");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("kept.txt"), "bytes").unwrap();
        let cache = dir.join("content");
        std::fs::create_dir_all(cache.join("recovery")).unwrap();
        std::fs::write(cache.join("recovery").join("lost"), "found").unwrap();
        std::fs::write(dir.join("sync-root.txt"), root.display().to_string()).unwrap();
        Account {
            root,
            record: dir.join("sync-root.txt"),
            store: dir.join("cache.db"),
            cache,
            pins: dir.join("pins.json"),
        }
    }

    #[test]
    fn an_earlier_account_is_set_aside_with_its_files() {
        let dir = TempDir::new("reset");
        // A folder set aside before keeps its name.
        std::fs::create_dir(dir.0.join("Proton Drive (earlier account)")).unwrap();
        drop(Db::open(&dir.0.join("cache.db")).unwrap());
        let aside = account(&dir.0).set_aside().unwrap();
        assert_eq!(aside, dir.0.join("Proton Drive (earlier account 2)"));
        assert_eq!(std::fs::read(aside.join("kept.txt")).unwrap(), b"bytes");
        let recovered = aside.join("pdfs recovery").join("lost");
        assert_eq!(std::fs::read(recovered).unwrap(), b"found");
        for gone in ["Proton Drive", "content", "cache.db", "sync-root.txt"] {
            assert!(!dir.0.join(gone).exists(), "{gone} is still there");
        }
    }

    #[test]
    fn a_change_that_waits_for_drive_keeps_everything_in_place() {
        let dir = TempDir::new("reset-waiting");
        let db = Db::open(&dir.0.join("cache.db")).unwrap();
        db.enqueue_op(&PendingOp {
            id: 0,
            kind: OP_MKDIR.into(),
            uid: "local~folder".into(),
            parent_uid: Some("vol~parent".into()),
            name: Some("New".into()),
            blob_path: None,
            meta_json: None,
            created_at: 1,
            attempts: 0,
            last_error: None,
            next_attempt_at: 0,
        })
        .unwrap();
        drop(db);
        assert!(account(&dir.0).set_aside().is_err());
        for kept in ["Proton Drive", "content", "cache.db", "sync-root.txt"] {
            assert!(dir.0.join(kept).exists(), "{kept} is gone");
        }
    }
}
