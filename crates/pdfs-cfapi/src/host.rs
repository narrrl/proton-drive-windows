//! A host for the services with no daemon around them: always online, no
//! sleep gate, no admission. Enough for the prototype and its tests; the
//! Windows daemon (step 8) brings the link state and power events.

use std::future::Future;
use std::time::Duration;

use pdfs_drive::is_network_error;
use pdfs_vfs::listings::ListingsHost;
use pdfs_vfs::reads::ReadsHost;
use proton_drive_rs::proton_sdk::api::ResponseCode;
use proton_drive_rs::proton_sdk::error::{ProtonApiError, ProtonError};
use proton_drive_rs::proton_sdk::ids::NodeUid;
use tracing::warn;

#[derive(Clone, Copy, Debug, Default)]
pub struct StandaloneHost;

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
        true
    }

    fn wait_online(&self, _budget: Duration) -> bool {
        true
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
}

impl ListingsHost for StandaloneHost {
    type Admission = ();

    fn is_online(&self) -> bool {
        true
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
