//! One host per user: a named mutex in the session's namespace. A named
//! event next to it asks the host to stop.

use anyhow::Result;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};

use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent,
    WaitForSingleObject,
};
use windows::core::PCWSTR;

/// Held while this process is the user's host.
pub struct Instance(HANDLE);

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: the handle is ours and still open.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn name(what: &str) -> Vec<u16> {
    format!(
        "Local\\io.narl.{}.{what}",
        pdfs_core::config::app_dir_name()
    )
    .encode_utf16()
    .chain(Some(0))
    .collect()
}

/// This user's claim, or `None` when another host holds it.
pub fn claim() -> Result<Option<Instance>> {
    let name = name("host");
    // SAFETY: `name` is NUL-terminated and outlives the call.
    let handle = unsafe { CreateMutexW(None, true, PCWSTR(name.as_ptr())) }?;
    // SAFETY: read right after the call that set it.
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        // SAFETY: the handle is ours.
        let _ = unsafe { CloseHandle(handle) };
        return Ok(None);
    }
    Ok(Some(Instance(handle)))
}

/// How long `stop` waits for the host to end.
const STOP_WAIT: Duration = Duration::from_secs(60);

/// The event that asks this user's host to stop. The host makes it before it
/// serves, and waits on it.
pub struct StopSignal(HANDLE);

// SAFETY: an event handle may be waited on from any thread.
unsafe impl Send for StopSignal {}

impl StopSignal {
    pub fn new() -> Result<StopSignal> {
        let name = name("host.stop");
        // SAFETY: `name` is NUL-terminated and outlives the call.
        let handle = unsafe { CreateEventW(None, false, false, PCWSTR(name.as_ptr())) }?;
        Ok(StopSignal(handle))
    }

    /// Block until a `stop` sets the event.
    pub fn wait(&self) {
        // SAFETY: the handle is open while `self` lives.
        unsafe { WaitForSingleObject(self.0, INFINITE) };
    }
}

impl Drop for StopSignal {
    fn drop(&mut self) {
        // SAFETY: the handle is ours and still open.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Ask this user's host to stop and wait until it has. False when none runs.
pub fn stop() -> Result<bool> {
    let name = name("host.stop");
    // SAFETY: `name` is NUL-terminated and outlives the call.
    let Ok(event) = (unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(name.as_ptr())) })
    else {
        return Ok(false);
    };
    // SAFETY: the handle was just opened with the right to set it.
    let set = unsafe { SetEvent(event) };
    // SAFETY: the handle is ours.
    let _ = unsafe { CloseHandle(event) };
    set?;
    let since = Instant::now();
    while since.elapsed() < STOP_WAIT {
        if claim()?.is_some() {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    anyhow::bail!("pdfs-host did not stop within {}s", STOP_WAIT.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_claim_is_refused_until_the_first_ends() {
        let first = claim().unwrap().expect("the first claim");
        assert!(claim().unwrap().is_none());
        drop(first);
        assert!(claim().unwrap().is_some());
    }

    #[test]
    fn stop_with_no_host_says_so() {
        assert!(!stop().unwrap());
    }
}
