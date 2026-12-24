//! The host behind the notification area icon: it serves the sync root on a
//! thread of its own, ends and starts again as the user signs in and out, and
//! says how it stands.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Weak};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::Result;
use pdfs_core::auth;
use pdfs_core::config::AppDirs;
use pdfs_core::control::{Request, Response};
use tracing::{error, info, warn};

use crate::control::{Served, answer};
use crate::run::{self, End, OtherAccount};
use crate::ui::look::{Standing, Summary};

/// How long a start that failed waits before the next try.
const RETRY: Duration = Duration::from_secs(60);

enum State {
    Starting,
    Up(Weak<Served>),
    SignedOut,
    OtherAccount,
    Failed(String),
    Ending,
}

type Shared = Arc<std::sync::Mutex<State>>;

pub struct Service {
    state: Shared,
    ends: Sender<End>,
    thread: Option<JoinHandle<()>>,
}

impl Service {
    /// Start serving. `changed` is called when the state changes, and `ended`
    /// once nothing is served any more, both from the service's thread.
    pub fn start(
        dirs: AppDirs,
        changed: impl Fn() + Send + 'static,
        ended: impl FnOnce() + Send + 'static,
    ) -> Result<Service> {
        let (ends, asked) = channel();
        run::stop_when_asked(ends.clone())?;
        let state: Shared = Arc::new(std::sync::Mutex::new(State::Starting));
        let thread = {
            let state = state.clone();
            std::thread::Builder::new()
                .name("service".into())
                .spawn(move || {
                    serve(&dirs, &asked, &|new| {
                        *lock(&state) = new;
                        changed();
                    });
                    ended();
                })?
        };
        Ok(Service {
            state,
            ends,
            thread: Some(thread),
        })
    }

    /// Ask the service to end or to go on differently.
    pub fn send(&self, end: End) {
        if matches!(end, End::Stop | End::WindowsEnds) {
            *lock(&self.state) = State::Ending;
        }
        let _ = self.ends.send(end);
    }

    /// What is served now, if anything is.
    pub fn served(&self) -> Option<Arc<Served>> {
        match &*lock(&self.state) {
            State::Up(served) => served.upgrade(),
            _ => None,
        }
    }

    pub fn standing(&self) -> Standing {
        let served = match &*lock(&self.state) {
            State::Starting => return Standing::Starting,
            State::SignedOut => return Standing::SignedOut,
            State::OtherAccount => return Standing::OtherAccount,
            State::Failed(why) => return Standing::Failed(why.clone()),
            State::Ending => return Standing::Ending,
            State::Up(served) => served.upgrade(),
        };
        // Asked for outside the lock: it reads the store.
        let Some(served) = served else {
            return Standing::Starting;
        };
        match answer(&served, Request::Status) {
            Response::Status {
                username,
                online,
                pending_uploads,
                pending_changes,
                failing_ops,
                failing_error,
                paused,
                session_expired,
                ..
            } => Standing::Up(Summary {
                username,
                online,
                waiting: pending_uploads + pending_changes,
                failing: failing_ops,
                failing_error,
                paused,
                session_expired,
            }),
            _ => Standing::Starting,
        }
    }

    /// Wait for the service to end, once it was asked to.
    pub fn join(mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn lock(state: &Shared) -> std::sync::MutexGuard<'_, State> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// How a start that failed stands.
fn after(error: &anyhow::Error) -> State {
    if error.is::<OtherAccount>() {
        return State::OtherAccount;
    }
    match error.downcast_ref::<pdfs_core::Error>() {
        Some(pdfs_core::Error::NotLoggedIn | pdfs_core::Error::Locked) => State::SignedOut,
        _ => State::Failed(format!("{error:#}")),
    }
}

fn serve(dirs: &AppDirs, asked: &Receiver<End>, set: &dyn Fn(State)) {
    loop {
        set(State::Starting);
        let end = run::run(dirs, None, asked, |served| {
            set(State::Up(Arc::downgrade(served)));
        });
        let mut next = match end {
            Ok(end) => Some(end),
            Err(error) => {
                let state = after(&error);
                match state {
                    State::SignedOut => info!("nobody is signed in: {error:#}"),
                    _ => error!("the Proton Drive folder is not served: {error:#}"),
                }
                let retry = matches!(state, State::Failed(_));
                set(state);
                wait(asked, retry)
            }
        };
        loop {
            match next {
                Some(End::Stop | End::WindowsEnds) => return,
                Some(End::SignedIn) | None => break,
                Some(End::SignOut) => {
                    match auth::logout() {
                        Ok(true) => info!("signed out"),
                        Ok(false) => warn!("signed out here; Proton could not be told"),
                        Err(error) => error!(%error, "signing out failed"),
                    }
                    set(State::SignedOut);
                    next = wait(asked, false);
                }
                Some(End::TakeOver) => match run::reset(dirs) {
                    Ok(_) => break,
                    Err(error) => {
                        error!("the earlier folder could not be set aside: {error:#}");
                        set(State::Failed(format!("{error:#}")));
                        next = wait(asked, false);
                    }
                },
            }
        }
    }
}

/// Wait for what the user does next; `None` when it is time to try again.
fn wait(asked: &Receiver<End>, retry: bool) -> Option<End> {
    if !retry {
        return Some(asked.recv().unwrap_or(End::Stop));
    }
    match asked.recv_timeout(RETRY) {
        Ok(end) => Some(end),
        Err(RecvTimeoutError::Timeout) => None,
        Err(RecvTimeoutError::Disconnected) => Some(End::Stop),
    }
}
