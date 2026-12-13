//! One host per user: a named mutex in the session's namespace.

use anyhow::Result;
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::PCWSTR;

/// Held while this process is the user's host.
pub struct Instance(HANDLE);

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: the handle is ours and still open.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// This user's claim, or `None` when another host holds it.
pub fn claim() -> Result<Option<Instance>> {
    let name: Vec<u16> = format!("Local\\io.narl.{}.host", pdfs_core::config::app_dir_name())
        .encode_utf16()
        .chain(Some(0))
        .collect();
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
}
