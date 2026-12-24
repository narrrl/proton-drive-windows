//! Serving the sync root: the session, the store, the Cloud Files connection,
//! the drain to Drive, the follower of Drive's changes and the link probe.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use pdfs_cfapi::follow::{Follow, populate};
use pdfs_cfapi::pinning::Pins;
use pdfs_cfapi::{Local, Provider, Remote, StandaloneHost, syncroot};
use pdfs_core::auth;
use pdfs_core::config::AppDirs;
use pdfs_drive::DriveApi;
use pdfs_store::cache::ContentCache;
use pdfs_store::db::Db;
use pdfs_vfs::standalone::DriveHost;
use proton_drive_rs::Node;
use proton_drive_rs::proton_sdk::ProtonError;
use tracing::{info, warn};

use crate::control::{Control, Served};
use crate::link::{Hosts, Link, Standing};

/// How often Drive's changes are read.
const FOLLOW_EVERY: Duration = Duration::from_secs(15);
/// How many uploads run at once.
const DRAIN_WORKERS: usize = 4;
/// How long the drain may take to land what is queued at the end.
const LAST_DRAIN: Duration = Duration::from_secs(20);

/// Where the store keeps the uid of the My files folder.
const TOP_UID_KEY: &str = "root_uid";

const PROVIDER_NAME: &str = "Proton Drive";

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

/// Turn the sync root back into a plain folder. Placeholders whose bytes
/// were never fetched stay as they are, and open as errors.
pub fn unregister(dirs: &AppDirs) -> Result<()> {
    let record = recorded_root(dirs);
    let path = match std::fs::read_to_string(&record) {
        Ok(path) => PathBuf::from(path.trim()),
        Err(_) => default_root()?,
    };
    match syncroot::unregister(&path) {
        Ok(()) => println!("{} is no longer a sync root.", path.display()),
        Err(error) => println!("{} was not a sync root: {error}", path.display()),
    }
    let _ = std::fs::remove_file(record);
    Ok(())
}

/// The My files folder, as Drive gives it or as the store remembers it, so the
/// host also starts without a network: what is on this device opens, and
/// changes wait until Drive can be reached.
fn top_folder(asked: Result<Node, ProtonError>, db: &Db) -> Result<(Node, Standing)> {
    let error = match asked {
        Ok(top) => {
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

pub fn run(dirs: &AppDirs, root: Option<PathBuf>) -> Result<()> {
    // Made first, so a `stop` that comes while the host starts is not lost.
    let stop = crate::single::StopSignal::new()?;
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
    let drive: Arc<dyn DriveApi> = Arc::new(client);
    let (top, standing) = top_folder(rt.block_on(drive.get_my_files_folder()), &db)?;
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
    let drain = host.start_drain(DRAIN_WORKERS);
    let link = Link::start(
        Hosts {
            changes: host.clone(),
            reads,
        },
        drive.clone(),
        rt.handle().clone(),
        root_uid,
        standing,
    );
    let local = Arc::new(Local::new(parts.clone(), host.clone()));
    let connection = syncroot::connect(&path, provider.clone(), local)
        .with_context(|| format!("connect the sync root {}", path.display()))?;
    let control = Control::start(
        dirs.control_socket(),
        Served {
            username: auth::load().map(|s| s.username).unwrap_or_default(),
            root: path.clone(),
            provider: provider.clone(),
            host: host.clone(),
            pins: Pins::new(&path, populate(provider.clone())),
            problems: connection.problems(),
            signed_out: link.signed_out(),
        },
    )?;
    let remote = Remote::open(provider.clone(), drive, rt.handle().clone())
        .context("read where Drive's changes stand")?;
    let follow = Follow::start_after(&path, remote, FOLLOW_EVERY, connection.scanned());
    info!(root = %path.display(), "serving the sync root");

    let (ended, end) = std::sync::mpsc::channel::<&str>();
    {
        let ended = ended.clone();
        std::thread::Builder::new()
            .name("stop".into())
            .spawn(move || {
                stop.wait();
                let _ = ended.send("asked to stop");
            })?;
    }
    rt.spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            let _ = ended.send("Ctrl+C");
        }
    });
    let why = end.recv().unwrap_or("the end");
    info!(why, "stopping");
    drop(control);
    drop(follow);
    drop(connection);
    if !host.wait_drained(LAST_DRAIN) {
        warn!("changes still queued; they go up at the next start");
    }
    drop(link);
    drop(drain);
    if let Err(error) = auth::persist(&session) {
        warn!(%error, "could not save the refreshed session tokens");
    }
    Ok(())
}
