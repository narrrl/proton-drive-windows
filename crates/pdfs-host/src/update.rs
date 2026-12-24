//! Whether a newer release of this client is out, for a user who turned the
//! check on in the settings. GitHub is asked once a day at most, also across
//! restarts. The rules are the Linux client's, in [`pdfs_core::update`].

#![cfg_attr(not(windows), allow(dead_code))]

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use pdfs_core::config::{AppConfig, AppDirs};
use pdfs_core::timestamp::now_secs;
use pdfs_core::update::{is_newer, latest_version, next_check_in};
use reqwest::StatusCode;
use tracing::{info, warn};

/// The latest published release. Drafts and pre-releases never show up here.
const LATEST: &str = "https://api.github.com/repos/narrrl/proton-drive-windows/releases/latest";
const TIMEOUT: Duration = Duration::from_secs(10);
/// How long a check that failed, such as one made offline, waits to be made
/// again.
const RETRY: Duration = Duration::from_secs(60 * 60);

/// The release page of `version`.
pub fn page(version: &str) -> String {
    format!("https://github.com/narrrl/proton-drive-windows/releases/tag/v{version}")
}

/// The release the last check found, when it is newer than this program and
/// the user wants to know.
pub fn newer(config: &AppConfig) -> Option<String> {
    config
        .update_latest
        .clone()
        .filter(|latest| config.update_check && is_newer(latest, env!("CARGO_PKG_VERSION")))
}

/// The daily check. It ends when this is dropped.
pub struct Updates {
    wake: Sender<()>,
}

impl Updates {
    /// Start checking, for as long as the settings say so. `checked` is called
    /// from the check's own thread after each answer.
    pub fn start(dirs: AppDirs, checked: impl Fn() + Send + 'static) -> std::io::Result<Updates> {
        let (wake, woken) = channel();
        std::thread::Builder::new()
            .name("updates".into())
            .spawn(move || {
                watch(&woken, &|| dirs.load_config(), &ask, &|at, latest| {
                    let kept = dirs.update_config(|config| {
                        config.update_last_checked = Some(at);
                        config.update_latest = latest;
                    });
                    if let Err(error) = kept {
                        warn!(%error, "the result of the update check could not be saved");
                    }
                    checked();
                });
            })?;
        Ok(Updates { wake })
    }

    /// Read the settings again.
    pub fn settings_changed(&self) {
        let _ = self.wake.send(());
    }
}

/// Check when it is due until the other end of `woken` is gone.
fn watch(
    woken: &Receiver<()>,
    settings: &dyn Fn() -> AppConfig,
    ask: &dyn Fn() -> Result<Option<String>, String>,
    keep: &dyn Fn(i64, Option<String>),
) {
    // Also kept here: a result that cannot be saved must not make every pass
    // ask again.
    let mut last = None;
    loop {
        let config = settings();
        let wait = if config.update_check {
            let due = next_check_in(config.update_last_checked.max(last), now_secs());
            if due.is_zero() {
                match ask() {
                    Ok(latest) => {
                        let now = now_secs();
                        last = Some(now);
                        info!(latest, "asked for the latest release");
                        keep(now, latest);
                        continue;
                    }
                    Err(error) => {
                        warn!(error, "the update check failed");
                        Some(RETRY)
                    }
                }
            } else {
                Some(due)
            }
        } else {
            None
        };
        let next = match wait {
            Some(wait) => woken.recv_timeout(wait),
            None => woken.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        if next == Err(RecvTimeoutError::Disconnected) {
            return;
        }
    }
}

/// The latest release's version. `Ok(None)` when there is none, or its tag is
/// not `vX.Y.Z`.
fn ask() -> Result<Option<String>, String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    let client = reqwest::Client::builder()
        .user_agent(concat!("proton-drive-windows/", env!("CARGO_PKG_VERSION")))
        .timeout(TIMEOUT)
        .build()
        .map_err(|error| error.to_string())?;
    rt.block_on(async {
        let answer = client
            .get(LATEST)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(|error| error.to_string())?;
        match answer.status() {
            // Nothing is released yet.
            StatusCode::NOT_FOUND => Ok(None),
            status if status.is_success() => {
                let body = answer.bytes().await.map_err(|error| error.to_string())?;
                Ok(latest_version(&body))
            }
            status => Err(format!("GitHub answered {status}")),
        }
    })
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    fn wants(latest: Option<&str>) -> AppConfig {
        AppConfig {
            update_check: true,
            update_latest: latest.map(str::to_owned),
            ..AppConfig::default()
        }
    }

    #[test]
    fn only_a_newer_release_is_told_and_only_when_asked_for() {
        assert_eq!(newer(&wants(Some("999.0.0"))).as_deref(), Some("999.0.0"));
        assert_eq!(newer(&wants(Some(env!("CARGO_PKG_VERSION")))), None);
        assert_eq!(newer(&wants(None)), None);
        let off = AppConfig {
            update_check: false,
            ..wants(Some("999.0.0"))
        };
        assert_eq!(newer(&off), None);
    }

    /// Run [`watch`] on `config` with one wake-up, and return how often it
    /// asked and what it kept.
    fn watched(
        config: AppConfig,
        answer: Result<Option<String>, String>,
    ) -> (u32, Vec<Option<String>>) {
        let (wake, woken) = channel();
        wake.send(()).unwrap();
        drop(wake);
        let asked = Cell::new(0);
        let kept = RefCell::new(Vec::new());
        watch(
            &woken,
            &|| config.clone(),
            &|| {
                asked.set(asked.get() + 1);
                answer.clone()
            },
            &|_, latest| kept.borrow_mut().push(latest),
        );
        (asked.get(), kept.into_inner())
    }

    #[test]
    fn nothing_is_asked_unless_the_user_turned_it_on() {
        let (asked, kept) = watched(AppConfig::default(), Ok(Some("999.0.0".into())));
        assert_eq!((asked, kept.len()), (0, 0));
    }

    #[test]
    fn a_result_that_was_not_saved_is_not_asked_for_again() {
        // `config` never changes here, as if every save failed.
        let (asked, kept) = watched(wants(None), Ok(Some("999.0.0".into())));
        assert_eq!(asked, 1);
        assert_eq!(kept, [Some("999.0.0".to_owned())]);
    }

    #[test]
    fn a_check_made_today_is_not_repeated_after_a_restart() {
        let config = AppConfig {
            update_last_checked: Some(now_secs()),
            ..wants(None)
        };
        assert_eq!(watched(config, Ok(None)).0, 0);
    }

    #[test]
    fn a_failed_check_keeps_nothing() {
        let (asked, kept) = watched(wants(None), Err("offline".into()));
        // Once at the start, and once for the wake-up.
        assert_eq!((asked, kept.len()), (2, 0));
    }
}
