//! Serving the sync root: the session, the store, the Cloud Files connection,
//! the drain to Drive, the follower of Drive's changes and the link probe.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use pdfs_cfapi::follow::{Follow, populate};
use pdfs_cfapi::pinning::Pins;
use pdfs_cfapi::{Local, Provider, Remote, syncroot};
use pdfs_core::auth;
use pdfs_core::config::AppDirs;
use pdfs_drive::DriveApi;
use pdfs_store::cache::ContentCache;
use pdfs_store::db::Db;
use pdfs_vfs::standalone::DriveHost;
use tracing::{info, warn};

use crate::control::{Control, Served};
use crate::link::Link;

/// How often Drive's changes are read.
const FOLLOW_EVERY: Duration = Duration::from_secs(15);
/// How many uploads run at once.
const DRAIN_WORKERS: usize = 4;
/// How long the drain may take to land what is queued at the end.
const LAST_DRAIN: Duration = Duration::from_secs(20);

const PROVIDER_NAME: &str = "Proton Drive";

/// The sync root's folder when none is given: `Proton Drive` in the
/// user's profile folder.
fn default_root() -> Result<PathBuf> {
    let profile = std::env::var_os("USERPROFILE").context("USERPROFILE is not set")?;
    Ok(PathBuf::from(profile).join(PROVIDER_NAME))
}

pub fn run(dirs: &AppDirs, root: Option<PathBuf>) -> Result<()> {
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
    let top = rt
        .block_on(drive.get_my_files_folder())
        .context("read the My files folder")?;
    let provider = Arc::new(Provider::standalone(
        top,
        drive.clone(),
        db,
        cache,
        rt.handle().clone(),
    ));
    let root_uid = provider.root().clone();

    std::fs::create_dir_all(&path)
        .with_context(|| format!("make the sync root {}", path.display()))?;
    syncroot::register(
        &path,
        PROVIDER_NAME,
        env!("CARGO_PKG_VERSION"),
        &provider.root_identity(),
    )
    .with_context(|| format!("register the sync root {}", path.display()))?;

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
    let link = Link::start(host.clone(), drive.clone(), rt.handle().clone(), root_uid);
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
        },
    )?;
    let remote = Remote::open(provider.clone(), drive, rt.handle().clone())
        .context("read where Drive's changes stand")?;
    let follow = Follow::start(&path, remote, FOLLOW_EVERY);
    info!(root = %path.display(), "serving the sync root");

    rt.block_on(tokio::signal::ctrl_c())
        .context("wait for the end")?;
    info!("stopping");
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
