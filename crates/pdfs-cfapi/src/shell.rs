//! The sync root's place in Explorer: its entry in the navigation pane, with
//! a name and an icon, as `StorageProviderSyncRootManager` makes it.
//!
//! The Cloud Files registration alone ([`crate::syncroot::register`]) gives a
//! folder that works, without the entry. A failure here is therefore no reason
//! not to serve it.

use std::path::Path;

use windows::Security::Cryptography::CryptographicBuffer;
use windows::Storage::Provider::*;
use windows::Storage::StorageFolder;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{HSTRING, PWSTR, Result};

use crate::identity::Identity;
use crate::syncroot::PROVIDER_ID;

/// What Explorer shows of a sync root.
pub struct Entry<'a> {
    /// Tells this provider's roots from each other, without a `!`.
    pub key: &'a str,
    pub name: &'a str,
    pub version: &'a str,
    /// An icon resource, such as `C:\app.exe,0`.
    pub icon: &'a str,
}

/// Give the folder at `path` its entry in Explorer. This registers it as a
/// sync root too, with the policies [`crate::syncroot::register`] uses. Call
/// that one afterwards: only it sets the root's file identity.
pub fn announce(path: &Path, entry: &Entry<'_>, root: &Identity) -> Result<()> {
    let folder = StorageFolder::GetFolderFromPathAsync(&HSTRING::from(path))?.join()?;
    let info = StorageProviderSyncRootInfo::new()?;
    info.SetId(&id(entry.key)?)?;
    info.SetPath(&folder)?;
    info.SetDisplayNameResource(&HSTRING::from(entry.name))?;
    info.SetIconResource(&HSTRING::from(entry.icon))?;
    info.SetVersion(&HSTRING::from(entry.version))?;
    info.SetProviderId(PROVIDER_ID)?;
    info.SetHydrationPolicy(StorageProviderHydrationPolicy::Progressive)?;
    info.SetHydrationPolicyModifier(StorageProviderHydrationPolicyModifier::None)?;
    info.SetPopulationPolicy(StorageProviderPopulationPolicy::Full)?;
    info.SetInSyncPolicy(StorageProviderInSyncPolicy::Default)?;
    info.SetHardlinkPolicy(StorageProviderHardlinkPolicy::None)?;
    info.SetAllowPinning(true)?;
    info.SetShowSiblingsAsGroup(false)?;
    info.SetContext(&CryptographicBuffer::CreateFromByteArray(&root.encode())?)?;
    StorageProviderSyncRootManager::Register(&info)
}

/// Take the entry for `key` out of Explorer. The folder is a plain one
/// afterwards, as with [`crate::syncroot::unregister`]. Windows refuses while
/// the root is connected.
pub fn withdraw(key: &str) -> Result<()> {
    StorageProviderSyncRootManager::Unregister(&id(key)?)
}

/// The id Windows wants: provider, user and account, joined by `!`.
fn id(key: &str) -> Result<HSTRING> {
    Ok(HSTRING::from(format!("io.narl.pdfs!{}!{key}", user_sid()?)))
}

fn user_sid() -> Result<String> {
    // SAFETY: the token is closed after its use, and the buffer is as large as
    // Windows asked for and aligned for the struct it is read as.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let mut size = 0;
        // Fails, and tells the size.
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut size);
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        let read = GetTokenInformation(
            token,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            size,
            &mut size,
        );
        let _ = CloseHandle(token);
        read?;
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut text)?;
        let sid = text.to_string();
        LocalFree(Some(HLOCAL(text.0.cast())));
        Ok(sid?)
    }
}
