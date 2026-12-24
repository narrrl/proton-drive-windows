//! A host for the services with no daemon around them: no sleep gate and no
//! admission. The link is a flag its owner sets ([`StandaloneHost::set_online`]),
//! so a read or a listing while Drive cannot be reached fails at once instead
//! of keeping Explorer waiting for a timeout.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use pdfs_core::transfers::TransferRegistry;
use pdfs_drive::is_network_error;
use pdfs_vfs::listings::ListingsHost;
use pdfs_vfs::reads::ReadsHost;
use proton_drive_rs::proton_sdk::api::ResponseCode;
use proton_drive_rs::proton_sdk::error::{ProtonApiError, ProtonError};
use proton_drive_rs::proton_sdk::ids::NodeUid;
use tracing::warn;

/// Clones share one link and one set of limits.
#[derive(Clone)]
pub struct StandaloneHost {
    online: Arc<AtomicBool>,
    transfers: Arc<OnceLock<Arc<TransferRegistry>>>,
}

impl Default for StandaloneHost {
    fn default() -> Self {
        StandaloneHost {
            online: Arc::new(AtomicBool::new(true)),
            transfers: Arc::default(),
        }
    }
}

impl StandaloneHost {
    /// Say whether Drive can be reached.
    pub fn set_online(&self, online: bool) {
        self.online.store(online, Ordering::Release);
    }

    /// Count what is read toward the download limit kept in `transfers`. The
    /// first call counts; the reads start before the queue that keeps it.
    pub fn count_toward(&self, transfers: Arc<TransferRegistry>) {
        let _ = self.transfers.set(transfers);
    }

    fn reachable(&self) -> bool {
        self.online.load(Ordering::Acquire)
    }
}

fn lost_link(error: &ProtonError, what: &str) -> bool {
    let lost = is_network_error(error);
    if lost {
        warn!(%error, what, "Drive could not be reached");
    }
    lost
}

/// The error a call reports when it runs past `after` without an answer.
fn no_answer(after: Duration) -> ProtonError {
    ProtonError::Api(ProtonApiError {
        code: ResponseCode::RequestTimeout,
        http_status: 408,
        message: format!("no answer within {}s", after.as_secs()),
        details: None,
    })
}

impl ReadsHost for StandaloneHost {
    fn is_online(&self) -> bool {
        self.reachable()
    }

    fn wait_online(&self, _budget: Duration) -> bool {
        self.reachable()
    }

    fn lost_link(&self, error: &ProtonError, what: &str) -> bool {
        lost_link(error, what)
    }

    fn no_answer(&self, what: &str, waited: Duration) {
        warn!(what, ?waited, "Drive gave no answer in time");
    }

    fn going_to_sleep(&self) -> bool {
        false
    }

    fn sleep_entered(&self) -> impl Future<Output = ()> + Send {
        std::future::pending()
    }

    fn landed_uid(&self, _uid: &NodeUid) -> Option<NodeUid> {
        None
    }

    fn transfers(&self) -> Option<&TransferRegistry> {
        self.transfers.get().map(|transfers| &**transfers)
    }
}

impl ListingsHost for StandaloneHost {
    type Admission = ();

    fn is_online(&self) -> bool {
        self.reachable()
    }

    fn lost_link(&self, error: &ProtonError, what: &str) -> bool {
        lost_link(error, what)
    }

    async fn admit_listing(&self) {}

    async fn bounded<T: Send>(
        &self,
        limit: Duration,
        call: impl Future<Output = Result<T, ProtonError>> + Send,
    ) -> Result<T, ProtonError> {
        tokio::time::timeout(limit, call)
            .await
            .unwrap_or_else(|_| Err(no_answer(limit)))
    }
}
