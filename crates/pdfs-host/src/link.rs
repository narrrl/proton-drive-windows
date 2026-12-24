//! Whether Drive can be reached, and whether it still takes the session. The
//! drain holds its uploads while the link is down or the user paused, and
//! starts again when a probe gets an answer or the pause ends.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use pdfs_cfapi::StandaloneHost;
use pdfs_core::error::session_revoked;
use pdfs_core::timestamp::now_secs;
use pdfs_drive::{DriveApi, is_network_error};
use pdfs_vfs::standalone::DriveHost;
use proton_drive_rs::proton_sdk::ProtonError;
use proton_drive_rs::proton_sdk::ids::NodeUid;
use tokio::runtime::Handle;
use tracing::{info, warn};

use crate::pause::Pause;

/// How often a link that works is checked.
const WHILE_UP: Duration = Duration::from_secs(60);
/// How often a link that is down is tried again.
const WHILE_DOWN: Duration = Duration::from_secs(10);

/// What a probe says about the link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    Up,
    /// Nobody answers: retrying helps.
    Down,
    /// Proton ended the session: only a new sign-in helps.
    SignedOut,
}

impl Standing {
    /// What a failed request says.
    pub fn after(error: &ProtonError) -> Standing {
        if session_revoked(error) {
            Standing::SignedOut
        } else if is_network_error(error) {
            Standing::Down
        } else {
            Standing::Up
        }
    }
}

/// The two hosts that ask whether Drive can be reached, and the pause.
#[derive(Clone)]
pub struct Hosts {
    /// Behind the queue of local changes. Also told it is offline while the
    /// user paused, which is what holds the queue.
    pub changes: DriveHost,
    /// Behind listings and reads.
    pub reads: StandaloneHost,
    pub pause: Arc<Pause>,
    up: Arc<AtomicBool>,
    held: Arc<AtomicBool>,
}

impl Hosts {
    pub fn new(changes: DriveHost, reads: StandaloneHost, pause: Pause) -> Hosts {
        let hosts = Hosts {
            changes,
            reads,
            pause: Arc::new(pause),
            up: Arc::new(AtomicBool::new(true)),
            held: Arc::default(),
        };
        hosts.settle();
        hosts
    }

    pub fn set_online(&self, online: bool) {
        self.up.store(online, Ordering::Release);
        self.reads.set_online(online);
        self.settle();
    }

    /// Whether Drive answered last, paused or not.
    pub fn is_online(&self) -> bool {
        self.up.load(Ordering::Acquire)
    }

    /// Take a change of the pause, or its end, into account.
    pub fn settle(&self) {
        let held = self.pause.holds(now_secs());
        self.held.store(held, Ordering::Release);
        self.changes.set_online(self.is_online() && !held);
    }

    /// Set while the user paused, for the follower of Drive's changes.
    pub fn held(&self) -> Arc<AtomicBool> {
        self.held.clone()
    }
}

/// The probe thread; stopped on drop.
pub struct Link {
    signed_out: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Link {
    /// Probe the link, which stands as `standing` says now.
    pub fn start(
        hosts: Hosts,
        drive: Arc<dyn DriveApi>,
        rt: Handle,
        root: NodeUid,
        mut standing: Standing,
    ) -> Link {
        hosts.set_online(standing == Standing::Up);
        let signed_out = Arc::new(AtomicBool::new(standing == Standing::SignedOut));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (stop, signed_out) = (stop.clone(), signed_out.clone());
            std::thread::Builder::new()
                .name("link".into())
                .spawn(move || {
                    while !stop.load(Ordering::Acquire) {
                        let now = match rt.block_on(drive.get_node(&root)) {
                            Ok(_) => Standing::Up,
                            Err(error) => {
                                let now = Standing::after(&error);
                                if now == Standing::Up {
                                    warn!(%error, "Drive answered the link probe with an error");
                                }
                                now
                            }
                        };
                        if now != standing {
                            standing = now;
                            match now {
                                Standing::Up => info!("Drive can be reached again"),
                                Standing::Down => {
                                    warn!("Drive cannot be reached; changes wait here");
                                }
                                Standing::SignedOut => {
                                    warn!("Proton ended the session; sign in again");
                                }
                            }
                            signed_out.store(now == Standing::SignedOut, Ordering::Release);
                            hosts.set_online(now == Standing::Up);
                        }
                        let next = match now {
                            Standing::Up => WHILE_UP,
                            _ => WHILE_DOWN,
                        };
                        let ends = hosts
                            .pause
                            .until()
                            .map(|until| Duration::from_secs((until - now_secs()).max(0) as u64));
                        std::thread::park_timeout(ends.map_or(next, |ends| ends.min(next)));
                        if hosts.held().load(Ordering::Acquire) {
                            hosts.settle();
                        }
                    }
                })
                .expect("spawn the link thread")
        };
        Link {
            signed_out,
            stop,
            thread: Some(thread),
        }
    }

    /// Whether Proton ended the session.
    pub fn signed_out(&self) -> Arc<AtomicBool> {
        self.signed_out.clone()
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}
