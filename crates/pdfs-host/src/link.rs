//! Whether Drive can be reached. The drain holds its uploads while the link
//! is down, and starts again when a probe gets an answer.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use pdfs_drive::{DriveApi, is_network_error};
use pdfs_vfs::standalone::DriveHost;
use proton_drive_rs::proton_sdk::ids::NodeUid;
use tokio::runtime::Handle;
use tracing::{info, warn};

/// How often a link that works is checked.
const WHILE_UP: Duration = Duration::from_secs(60);
/// How often a link that is down is tried again.
const WHILE_DOWN: Duration = Duration::from_secs(10);

/// The probe thread; stopped on drop.
pub struct Link {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Link {
    pub fn start(host: DriveHost, drive: Arc<dyn DriveApi>, rt: Handle, root: NodeUid) -> Link {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let stop = stop.clone();
            std::thread::Builder::new()
                .name("link".into())
                .spawn(move || {
                    let mut up = true;
                    while !stop.load(Ordering::Acquire) {
                        let answered = match rt.block_on(drive.get_node(&root)) {
                            Ok(_) => true,
                            Err(error) if is_network_error(&error) => false,
                            Err(error) => {
                                warn!(%error, "Drive answered the link probe with an error");
                                true
                            }
                        };
                        if answered != up {
                            up = answered;
                            if up {
                                info!("Drive can be reached again");
                            } else {
                                warn!("Drive cannot be reached; changes wait here");
                            }
                            host.set_online(up);
                        }
                        std::thread::park_timeout(if up { WHILE_UP } else { WHILE_DOWN });
                    }
                })
                .expect("spawn the link thread")
        };
        Link {
            stop,
            thread: Some(thread),
        }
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
