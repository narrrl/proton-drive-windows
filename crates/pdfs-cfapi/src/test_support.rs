//! A provider over a fake Drive, for this crate's tests and the Windows
//! integration test.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use pdfs_drive::DriveApi;
use pdfs_drive::sim::fake_drive::{FakeClient, FakeDrive, Faults};
use pdfs_store::cache::ContentCache;
use pdfs_store::db::Db;
use pdfs_vfs::standalone::DriveHost;

use crate::host::StandaloneHost;
use crate::provider::Provider;

/// A fresh directory under the system temp dir, removed on drop.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(what: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "pdfs-cfapi-{what}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A Drive with `a.txt`, `big.bin` (3 MiB over 1 MiB blocks), `docs/b.txt`
/// and `what?.txt`, whose name Windows refuses.
pub struct Fixture {
    pub provider: Arc<Provider<StandaloneHost>>,
    pub drive: Arc<FakeDrive>,
    /// The provider's connection to the fake Drive, for holds and faults.
    pub client: FakeClient,
    pub big: Vec<u8>,
    pub rt: tokio::runtime::Runtime,
    pub dir: TempDir,
}

impl Default for Fixture {
    fn default() -> Self {
        Self::new()
    }
}

impl Fixture {
    pub fn new() -> Self {
        let drive = FakeDrive::new();
        drive.set_block_pattern(vec![1 << 20]);
        let big: Vec<u8> = (0..3u32 << 20).map(|i| (i % 251) as u8).collect();
        drive.device().write("a.txt", b"alpha");
        drive.device().write("big.bin", &big);
        drive.device().mkdir("docs");
        drive.device().write("docs/b.txt", b"beta");
        drive.device().write("what?.txt", b"why");
        Fixture {
            big,
            ..Self::over(drive)
        }
    }

    /// A Drive nobody has put anything on, as a new account's is.
    pub fn empty() -> Self {
        Self::over(FakeDrive::new())
    }

    fn over(drive: Arc<FakeDrive>) -> Self {
        let dir = TempDir::new("state");
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let client = drive.client(3, Faults::none());
        let db = Arc::new(Db::open(&dir.0.join("cache.db")).unwrap());
        let root = drive.root();
        let node = rt
            .block_on(DriveApi::get_node(&client, &root))
            .unwrap()
            .expect("the root exists");
        let cache = Arc::new(
            ContentCache::open(dir.0.join("content"), dir.0.join("pins"), 0, db.clone()).unwrap(),
        );
        let provider = Provider::standalone(
            node,
            Arc::new(client.clone()),
            db,
            cache,
            rt.handle().clone(),
        );
        Fixture {
            provider: Arc::new(provider),
            drive,
            client,
            big: Vec::new(),
            rt,
            dir,
        }
    }

    /// A host for the local side over the provider's tree and store, which
    /// queues each change and drains it to the fake Drive once its workers
    /// are started.
    pub fn drive_host(&self) -> DriveHost {
        let parts = self.provider.parts();
        DriveHost::new(
            Arc::new(self.client.clone()),
            self.rt.handle().clone(),
            parts.tree.clone(),
            parts.db.clone(),
            parts.cache.clone(),
            parts.writes.clone(),
            self.drive.root(),
        )
    }
}
