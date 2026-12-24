//! The control pipe: the same line-delimited JSON requests the Linux daemon
//! takes on its Unix socket, from `pdfs-host status`, `pin`, `unpin` and
//! `pins`. Requests the host cannot serve yet are answered with an error.
//!
//! The pipe takes no remote clients, and its first instance must be ours, so
//! no other process can listen in its place. The default security of a pipe
//! lets only its creator, the administrators and SYSTEM write to it.

use std::ffi::c_void;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::FromRawHandle as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use anyhow::{Context as _, Result};
use pdfs_cfapi::pin::Pin as PinState;
use pdfs_cfapi::pinning::{Pins, identity_at};
use pdfs_cfapi::watch::Problems;
use pdfs_cfapi::{Provider, StandaloneHost};
use pdfs_core::CoreError;
use pdfs_core::config::AppDirs;
use pdfs_core::control::{Request, Response};
use pdfs_core::timestamp::now_secs;
use pdfs_store::db::FAILING_ATTEMPTS;
use proton_drive_rs::proton_sdk::ids::NodeUid;
use tracing::{debug, warn};
use windows::Win32::Foundation::{ERROR_PIPE_CONNECTED, HANDLE};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAGS_AND_ATTRIBUTES, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::core::PCWSTR;

use crate::link::Hosts;
use crate::services::{NodeAt, Services, request_name};
use crate::settings::limits_text;

/// What a request reaches.
pub struct Served {
    pub username: String,
    pub root: PathBuf,
    pub provider: Arc<Provider<StandaloneHost>>,
    pub hosts: Hosts,
    pub pins: Pins,
    /// Changes here that did not even reach the queue.
    pub problems: Problems,
    pub signed_out: Arc<AtomicBool>,
    pub services: Services,
}

impl Served {
    /// Hold changes back until `until` (`None`: until resumed), or let them go.
    pub fn set_paused(&self, paused: bool, until: Option<i64>) -> Result<(), String> {
        let db = &self.provider.parts().db;
        self.hosts.pause.set(db, paused, until, now_secs())?;
        self.hosts.settle();
        tracing::info!(paused, until, "the user set the pause");
        Ok(())
    }

    /// Cap uploads and downloads at these bytes per second; 0 lifts a cap.
    pub fn set_limits(&self, upload: u64, download: u64) {
        self.hosts.changes.transfers().set_limits(upload, download);
        tracing::info!(upload, download, "the user set the bandwidth limits");
    }

    /// Every change that keeps failing, with why, as the user knows it.
    pub fn failing(&self) -> Vec<String> {
        let db = &self.provider.parts().db;
        let queued = db.pending_ops().unwrap_or_default();
        let queued = queued
            .into_iter()
            .filter(|op| op.attempts >= FAILING_ATTEMPTS)
            .map(|op| {
                let name = op.name.or_else(|| {
                    let node = db.node_by_uid(&op.uid).ok().flatten()?;
                    Some(node.name)
                });
                let why = op.last_error.unwrap_or_else(|| "no reason given".into());
                format!("{}: {why}", name.unwrap_or(op.kind))
            });
        let unqueued = self
            .problems
            .list()
            .into_iter()
            .map(|(path, why)| format!("{}: {why}", below(self, &path)));
        queued.chain(unqueued).collect()
    }
}

/// The pipe's listener; stopped on drop.
pub struct Control {
    pipe: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn create(pipe: &Path, first: bool) -> windows::core::Result<HANDLE> {
    let name: Vec<u16> = pipe
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut access = FILE_FLAGS_AND_ATTRIBUTES(PIPE_ACCESS_DUPLEX.0);
    if first {
        access |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    // SAFETY: `name` is NUL-terminated and outlives the call.
    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            access,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            64 << 10,
            64 << 10,
            0,
            None,
        )
    };
    if handle.is_invalid() {
        return Err(windows::core::Error::from_thread());
    }
    Ok(handle)
}

impl Control {
    pub fn start(pipe: PathBuf, served: Arc<Served>) -> Result<Control> {
        // A handle is no `Send`; the listener takes it as a number.
        let first = create(&pipe, true)
            .with_context(|| format!("listen on {}", pipe.display()))?
            .0 as usize;
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (stop, pipe) = (stop.clone(), pipe.clone());
            std::thread::Builder::new()
                .name("control".into())
                .spawn(move || listen(&pipe, HANDLE(first as *mut c_void), &stop, served))?
        };
        Ok(Control {
            pipe,
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Wake the listener out of its wait for a client.
        let _ = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.pipe);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn listen(pipe: &Path, first: HANDLE, stop: &AtomicBool, served: Arc<Served>) {
    let mut next = Some(first);
    loop {
        let handle = match next.take().map_or_else(|| create(pipe, false), Ok) {
            Ok(handle) => handle,
            Err(error) => {
                warn!(%error, "the control pipe cannot take another client");
                return;
            }
        };
        // SAFETY: the handle is a pipe instance of ours; no overlapped I/O.
        let connected = unsafe { ConnectNamedPipe(handle, None) };
        // SAFETY: the handle is ours; the file closes it.
        let stream = unsafe { File::from_raw_handle(handle.0) };
        if let Err(error) = connected
            && error.code() != ERROR_PIPE_CONNECTED.to_hresult()
        {
            warn!(%error, "a control client could not connect");
            continue;
        }
        if stop.load(Ordering::Acquire) {
            return;
        }
        let served = served.clone();
        let _ = std::thread::Builder::new()
            .name("control-client".into())
            .spawn(move || serve(stream, &served));
    }
}

fn serve(stream: File, served: &Served) {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let response = match serde_json::from_str::<Request>(line.trim()) {
        Ok(request) => {
            debug!(request = request_name(&request), "control request");
            answer(served, request)
        }
        Err(error) => self::error(format!("not a request: {error}")),
    };
    let mut stream = reader.into_inner();
    let Ok(mut out) = serde_json::to_vec(&response) else {
        return;
    };
    out.push(b'\n');
    let _ = stream.write_all(&out).and_then(|()| stream.flush());
}

/// `path` as the CLI gave it: absolute, or below `root`. Refused outside it.
fn in_root(root: &Path, path: &str) -> Result<PathBuf, String> {
    // An absolute path replaces the root it is joined to.
    let full = root.join(path);
    if full.starts_with(root) {
        Ok(full)
    } else {
        Err(format!("{} is not in {}", full.display(), root.display()))
    }
}

/// Finds the Drive node of a path below `root`. `known_as` gives the uid Drive
/// has for an item whose placeholder still carries the one it was made with.
pub fn node_at(
    root: PathBuf,
    known_as: impl Fn(&NodeUid) -> NodeUid + Send + Sync + 'static,
) -> NodeAt {
    Box::new(move |path| {
        let full = in_root(&root, path).map_err(CoreError::invalid)?;
        let identity = identity_at(&full).map_err(CoreError::not_found)?;
        Ok(known_as(&identity.uid))
    })
}

/// `path` as the user knows it: from the root down.
fn below(served: &Served, path: &Path) -> String {
    let names = pdfs_cfapi::below_root(&served.root.to_string_lossy(), &path.to_string_lossy());
    names.map_or_else(|| path.display().to_string(), |names| names.join("\\"))
}

fn error(message: impl Into<String>) -> Response {
    Response::Error {
        message: message.into(),
        kind: Default::default(),
    }
}

pub fn answer(served: &Served, request: Request) -> Response {
    let parts = served.provider.parts();
    match request {
        Request::Status => {
            let pins = parts.cache.list_pins();
            let queued = parts.db.pending_op_counts().unwrap_or_default();
            let problems = served.problems.list();
            let problem = problems
                .first()
                .map(|(path, why)| format!("{}: {why}", below(served, path)));
            Response::Status {
                username: served.username.clone(),
                mountpoint: served.root.display().to_string(),
                pinned: pins.len(),
                used: parts.cache.usage(),
                budget: parts.cache.budget(),
                pins,
                online: served.hosts.is_online(),
                pending_uploads: queued.uploads.max(0) as u64,
                pending_changes: queued.changes.max(0) as u64,
                parked_uploads: queued.parked.max(0) as u64,
                failing_ops: queued.failing.max(0) as u64 + problems.len() as u64,
                failing_error: queued.last_error.or(problem),
                staged_bytes: 0,
                staged_oldest_secs: 0,
                paused: served.hosts.pause.holds(now_secs()),
                paused_until: served.hosts.pause.until(),
                session_expired: served.signed_out.load(Ordering::Acquire),
                tokens_unsaved: pdfs_core::auth::tokens_unsaved(),
                // The host does not start without its root.
                root_error: None,
                version: env!("CARGO_PKG_VERSION").to_owned(),
            }
        }
        Request::Pin { path } => pin(served, &path, PinState::Pinned),
        Request::Unpin { path } => pin(served, &path, PinState::Unpinned),
        Request::ListPins => Response::Pins {
            pins: parts.cache.list_pins(),
        },
        Request::SetSyncPaused { paused, until } => match served.set_paused(paused, until) {
            Ok(()) if paused => Response::Ok {
                message: "Paused: changes wait until you resume.".into(),
            },
            Ok(()) => Response::Ok {
                message: "Resumed.".into(),
            },
            Err(message) => error(message),
        },
        Request::SetBandwidthLimits { upload, download } => {
            served.set_limits(upload, download);
            let kept = AppDirs::new().and_then(|dirs| {
                dirs.update_config(|config| {
                    config.upload_limit = Some(upload);
                    config.download_limit = Some(download);
                })
            });
            match kept {
                Ok(()) => Response::Ok {
                    message: format!("Limits set: {}", limits_text(upload, download)),
                },
                Err(why) => error(format!(
                    "the limits apply until the host stops; they could not be saved: {why}"
                )),
            }
        }
        other => served.services.answer(other),
    }
}

fn pin(served: &Served, path: &str, state: PinState) -> Response {
    let full = match in_root(&served.root, path) {
        Ok(full) => full,
        Err(message) => return error(message),
    };
    let shown = full
        .strip_prefix(&served.root)
        .unwrap_or(&full)
        .display()
        .to_string();
    let identity = match served.pins.set(&full, state) {
        Ok(identity) => identity,
        Err(message) => return error(message),
    };
    let cache = &served.provider.parts().cache;
    let recorded = match state {
        PinState::Pinned => cache.add_pin(&identity.uid, Path::new(&shown), full.is_dir()),
        _ => cache.remove_pin(&identity.uid),
    };
    if let Err(e) = recorded {
        warn!(error = %e, path = %full.display(), "the pin could not be recorded");
    }
    Response::Ok {
        message: match state {
            PinState::Pinned => format!("Pinned {shown}: kept on this device."),
            _ => format!("Unpinned {shown}: its space is freed."),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::os::windows::fs::MetadataExt as _;
    use std::time::{Duration, Instant};

    use pdfs_cfapi::follow::populate;
    use pdfs_cfapi::test_support::{Fixture, TempDir};
    use pdfs_cfapi::{Local, syncroot};
    use pdfs_core::control::send;
    use pdfs_vfs::drain::DrainHost as _;

    use crate::pause::Pause;

    use super::*;

    fn hydrated(path: &Path) -> bool {
        const RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
        std::fs::metadata(path).is_ok_and(|m| m.file_attributes() & RECALL_ON_DATA_ACCESS == 0)
    }

    fn eventually(what: &str, mut done: impl FnMut() -> bool) {
        let since = Instant::now();
        while !done() {
            assert!(since.elapsed() < Duration::from_secs(20), "{what}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    #[test]
    fn the_pipe_serves_status_and_pins() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter("debug")
            .with_test_writer()
            .try_init();
        let f = Fixture::new();
        let dir = TempDir::new("host-root");
        let root = dir.0.join("Proton Drive");
        std::fs::create_dir(&root).unwrap();
        syncroot::register(
            &root,
            "Proton Drive (host test)",
            "0.1",
            &f.provider.root_identity(),
        )
        .expect("register");
        let host = f.drive_host();
        let _drain = host.start_drain(1);
        let local = Arc::new(Local::new(f.provider.parts().clone(), host.clone()));
        let connection =
            syncroot::connect(&root, f.provider.clone(), local.clone()).expect("connect");
        let parts = f.provider.parts();
        let services = Services::new(
            host.clone(),
            parts.db.clone(),
            parts.cache.clone(),
            None,
            node_at(root.clone(), move |uid| local.known_as(uid)),
        );
        let pipe = PathBuf::from(format!(r"\\.\pipe\pdfs-host-test-{}", std::process::id()));
        let pause = Pause::load(&f.provider.parts().db);
        let hosts = Hosts::new(host, StandaloneHost::default(), pause);
        let control = Control::start(
            pipe.clone(),
            Arc::new(Served {
                username: "tester".into(),
                root: root.clone(),
                provider: f.provider.clone(),
                hosts: hosts.clone(),
                pins: Pins::new(&root, populate(f.provider.clone())),
                problems: connection.problems(),
                signed_out: Arc::new(AtomicBool::new(false)),
                services,
            }),
        )
        .expect("listen");
        // Listed from another process: Windows sends the process that
        // connected the root no callbacks for its own I/O.
        let listed = std::process::Command::new("cmd")
            .args(["/c", "dir", "/b"])
            .arg(&root)
            .status()
            .unwrap();
        assert!(listed.success());
        let a = root.join("a.txt");

        let Ok(Response::Status {
            username,
            mountpoint,
            online,
            ..
        }) = send(&pipe, &Request::Status)
        else {
            panic!("no status");
        };
        assert_eq!(username, "tester");
        assert_eq!(mountpoint, root.display().to_string());
        assert!(online);

        // Paused, the queue is held while files still open.
        let pause = |paused| Request::SetSyncPaused {
            paused,
            until: None,
        };
        let answer = send(&pipe, &pause(true));
        assert!(matches!(answer, Ok(Response::Ok { .. })), "{answer:?}");
        assert!(!hosts.changes.is_online() && hosts.held().load(Ordering::Acquire));
        let status = send(&pipe, &Request::Status);
        assert!(
            matches!(
                status,
                Ok(Response::Status {
                    paused: true,
                    online: true,
                    ..
                })
            ),
            "{status:?}"
        );
        let answer = send(&pipe, &pause(false));
        assert!(matches!(answer, Ok(Response::Ok { .. })), "{answer:?}");
        assert!(hosts.changes.is_online() && !hosts.held().load(Ordering::Acquire));

        let answer = send(
            &pipe,
            &Request::Pin {
                path: "a.txt".into(),
            },
        );
        assert!(matches!(answer, Ok(Response::Ok { .. })), "{answer:?}");
        eventually("a pinned file is hydrated", || hydrated(&a));
        let Ok(Response::Pins { pins }) = send(&pipe, &Request::ListPins) else {
            panic!("no pin list");
        };
        assert_eq!(pins.len(), 1);
        assert_eq!(pins[0].path, "a.txt");

        let full = a.display().to_string();
        let answer = send(&pipe, &Request::Unpin { path: full });
        assert!(matches!(answer, Ok(Response::Ok { .. })), "{answer:?}");
        eventually("an unpinned file drops its bytes", || !hydrated(&a));
        let Ok(Response::Pins { pins }) = send(&pipe, &Request::ListPins) else {
            panic!("no pin list");
        };
        assert!(pins.is_empty());

        // An item is found by its path in the folder, relative or not.
        for path in ["a.txt".to_owned(), a.display().to_string()] {
            let answer = send(&pipe, &Request::ListRevisions { path });
            assert!(
                matches!(&answer, Ok(Response::Revisions { items }) if items.len() == 1),
                "{answer:?}"
            );
        }
        let outside = Request::ListRevisions {
            path: r"C:\Windows\win.ini".into(),
        };
        let answer = send(&pipe, &outside);
        assert!(matches!(answer, Ok(Response::Error { .. })), "{answer:?}");

        let answer = send(
            &pipe,
            &Request::Pin {
                path: r"C:\Windows\win.ini".into(),
            },
        );
        assert!(matches!(answer, Ok(Response::Error { .. })), "{answer:?}");
        let answer = send(
            &pipe,
            &Request::ListDir {
                path: String::new(),
            },
        );
        assert!(matches!(answer, Ok(Response::Error { .. })), "{answer:?}");

        drop(control);
        drop(connection);
        let _ = syncroot::unregister(&root);
    }
}
