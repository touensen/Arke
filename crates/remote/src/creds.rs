// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Saved passwords: Windows Credential Manager, generic credential
//! `Arke:<scheme>://<user>@<host>:<port>`, written only when the user ticks "Remember". Never in
//! settings or any file of Arke's.

use arke_core::remote::RemoteUrl;
#[cfg(windows)]
use arke_core::wide;

/// Where remembered secrets live.
pub trait SecretStore: Send + Sync + 'static {
    /// The secret saved for this location (scheme, user, host and port).
    fn load(&self, url: &RemoteUrl) -> Option<String>;
    /// Saves (replaces) the secret; failures are only logged.
    fn save(&self, url: &RemoteUrl, secret: &str);
    /// Removes a saved secret.
    fn forget(&self, url: &RemoteUrl);
    /// Moves passwords saved by host alone (before 0.12.3) to the names of the saved
    /// `places` they can only be for ([`owners_of_host_passwords`]). Touches the store: background
    /// thread.
    fn adopt_host_passwords(&self, _places: &[RemoteUrl]) {}
}

/// Remembers nothing (tests, benchmarks).
pub struct NoSecrets;

impl SecretStore for NoSecrets {
    fn load(&self, _: &RemoteUrl) -> Option<String> {
        None
    }
    fn save(&self, _: &RemoteUrl, _: &str) {}
    fn forget(&self, _: &RemoteUrl) {}
}

/// Credential Manager target name: `Arke:<scheme>://<user>@<host>:<port>`, so a password is only
/// read back for the location it was saved for.
pub fn target_name(url: &RemoteUrl) -> String {
    let host = if url.host.contains(':') {
        format!("[{}]", url.host)
    } else {
        url.host.clone()
    };
    format!(
        "{TARGET_PREFIX}{}://{}@{}:{}",
        url.scheme.as_str(),
        url.user.as_deref().unwrap_or_default(),
        host.to_ascii_lowercase(),
        url.port
    )
}

/// Where versions before 0.12.3 saved a password: by host alone.
#[cfg_attr(
    not(windows),
    expect(dead_code, reason = "only Credential Manager has passwords saved so")
)]
fn host_target_name(host: &str) -> String {
    format!("{TARGET_PREFIX}{host}")
}

/// The saved `places` a password saved by host alone can be moved to: one per host, when no
/// other saved place on that host has another scheme, user or port. Where one has, which one the
/// password was for can't be told; it isn't used, and the user is asked again.
#[must_use]
pub fn owners_of_host_passwords(places: &[RemoteUrl]) -> Vec<&RemoteUrl> {
    let mut owners: Vec<&RemoteUrl> = Vec::new();
    let mut shared: Vec<String> = Vec::new();
    for place in places.iter().filter(|p| p.user.is_some()) {
        let host = place.host.to_ascii_lowercase();
        if shared.contains(&host) {
            continue;
        }
        if let Some(at) = owners
            .iter()
            .position(|o| o.host.eq_ignore_ascii_case(&place.host))
        {
            if target_name(owners[at]) != target_name(place) {
                owners.remove(at);
                shared.push(host);
            }
            continue;
        }
        owners.push(place);
    }
    owners
}

/// Prefix of every target name Arke writes (`Arke:...`).
pub const TARGET_PREFIX: &str = "Arke:";

/// Whether a Credential Manager target name is one of Arke's (case as Windows compares them).
#[must_use]
pub fn is_arke_target(name: &str) -> bool {
    name.get(..TARGET_PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(TARGET_PREFIX))
        && name.len() > TARGET_PREFIX.len()
}

/// Deletes every saved Arke password (uninstall). Returns how many were removed.
///
/// # Errors
/// Listing the saved credentials failed (other than there being none).
#[cfg(windows)]
pub fn forget_all() -> windows::core::Result<usize> {
    use windows::Win32::Foundation::ERROR_NOT_FOUND;
    use windows::Win32::Security::Credentials::{
        CRED_ENUMERATE_FLAGS, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredEnumerateW, CredFree,
    };
    use windows::core::PCWSTR;
    let filter = wide(format!("{TARGET_PREFIX}*"));
    let mut count = 0u32;
    let mut list: *mut *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: filter is NUL-terminated; on success `list` points to `count` entries freed below.
    let listed = unsafe {
        CredEnumerateW(
            PCWSTR(filter.as_ptr()),
            Some(CRED_ENUMERATE_FLAGS(0)),
            &raw mut count,
            &raw mut list,
        )
    };
    match listed {
        Ok(()) => {}
        Err(err) if err.code() == ERROR_NOT_FOUND.to_hresult() => return Ok(0),
        Err(err) => return Err(err),
    }
    let mut targets = Vec::new();
    // SAFETY: CredEnumerateW succeeded: `list` holds `count` valid pointers until CredFree.
    let entries = unsafe { raw_slice(list.cast_const(), count as usize) };
    for &entry in entries {
        // SAFETY: each entry points to a CREDENTIALW that is valid until CredFree.
        let cred = unsafe { &*entry };
        if cred.Type != CRED_TYPE_GENERIC {
            continue;
        }
        // SAFETY: TargetName is a NUL-terminated string inside the list, valid until CredFree.
        let name = unsafe { cred.TargetName.to_string() };
        if let Ok(name) = name
            && is_arke_target(&name)
        {
            targets.push(name);
        }
    }
    // SAFETY: the list CredEnumerateW allocated; nothing points into it after this.
    unsafe { CredFree(list.cast()) };
    let mut removed = 0;
    for name in targets {
        let target = wide(&name);
        // SAFETY: target is NUL-terminated.
        if unsafe { CredDeleteW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None) }.is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

/// Windows Credential Manager.
#[cfg(windows)]
pub struct CredentialManager;

/// `len` items at `ptr`, or none when `ptr` is null or `len` is 0.
///
/// Credential Manager hands back a null `CredentialBlob` for an empty secret, and
/// `from_raw_parts` needs a non-null, aligned pointer even for an empty slice.
///
/// # Safety
/// When `ptr` is non-null and `len` is not 0, `ptr` must be aligned and point to `len`
/// initialized items that stay valid and unchanged for `'a`.
#[cfg(windows)]
unsafe fn raw_slice<'a, T>(ptr: *const T, len: usize) -> &'a [T] {
    if ptr.is_null() || len == 0 {
        return &[];
    }
    // SAFETY: ptr is non-null; the caller guarantees it is aligned and points to `len` items
    // valid for 'a.
    unsafe { std::slice::from_raw_parts(ptr, len) }
}

#[cfg(windows)]
impl CredentialManager {
    /// The user name and secret saved under `target`.
    fn read(target: &str) -> Option<(String, String)> {
        use windows::Win32::Security::Credentials::{
            CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW,
        };
        use windows::core::PCWSTR;
        let target = wide(target);
        let mut found: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: target is NUL-terminated; on success `found` points to a buffer we free below.
        unsafe {
            CredReadW(
                PCWSTR(target.as_ptr()),
                CRED_TYPE_GENERIC,
                None,
                &raw mut found,
            )
        }
        .ok()?;
        // SAFETY: CredReadW succeeded, so `found` is a valid CREDENTIALW until CredFree.
        let cred = unsafe { &*found };
        // A credential written by another program may have no user name: to_string would read
        // through the null pointer.
        let user = if cred.UserName.is_null() {
            String::new()
        } else {
            // SAFETY: UserName is a non-null, NUL-terminated string inside the credential.
            unsafe { cred.UserName.to_string() }.unwrap_or_default()
        };
        // SAFETY: when not null, the blob is CredentialBlobSize bytes inside the credential,
        // valid until CredFree.
        let blob = unsafe {
            raw_slice(
                cred.CredentialBlob.cast_const(),
                cred.CredentialBlobSize as usize,
            )
        };
        let units: Vec<u16> = blob
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        let secret = String::from_utf16(&units).ok();
        // SAFETY: the buffer CredReadW allocated; `cred` and `blob` are not used after this.
        unsafe { CredFree(found.cast()) };
        secret.map(|secret| (user, secret))
    }

    /// Deletes what is saved under `target`; whether it was.
    fn delete(target: &str) -> bool {
        use windows::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CredDeleteW};
        use windows::core::PCWSTR;
        let target = wide(target);
        // SAFETY: target is NUL-terminated.
        unsafe { CredDeleteW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None) }.is_ok()
    }
}

#[cfg(windows)]
impl SecretStore for CredentialManager {
    fn load(&self, url: &RemoteUrl) -> Option<String> {
        let (user, secret) = Self::read(&target_name(url))?;
        // Another account: not ours to use.
        (url.user.as_deref() == Some(user.as_str())).then_some(secret)
    }

    fn adopt_host_passwords(&self, places: &[RemoteUrl]) {
        for place in owners_of_host_passwords(places) {
            let old = host_target_name(&place.host);
            let Some((user, secret)) = Self::read(&old) else {
                continue;
            };
            // Saved for another account on that host: left as it was, unused.
            if place.user.as_deref() != Some(user.as_str()) {
                continue;
            }
            if Self::read(&target_name(place)).is_none() {
                self.save(place, &secret);
            }
            if Self::read(&target_name(place)).is_some() && Self::delete(&old) {
                log::info!(
                    "saved password for {} moved to its location's name",
                    place.host
                );
            }
        }
    }

    fn save(&self, url: &RemoteUrl, secret: &str) {
        use windows::Win32::Security::Credentials::{
            CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredWriteW,
        };
        use windows::core::PWSTR;
        let Some(user) = &url.user else { return };
        let mut target = wide(target_name(url));
        let mut name = wide(user);
        let mut blob: Vec<u8> = secret.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(target.as_mut_ptr()),
            CredentialBlobSize: u32::try_from(blob.len()).unwrap_or(0),
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: PWSTR(name.as_mut_ptr()),
            ..Default::default()
        };
        // SAFETY: the buffers credential points to are valid for the call.
        if let Err(err) = unsafe { CredWriteW(&raw const credential, 0) } {
            log::warn!(
                "Credential Manager did not save credentials for {}: {err}",
                url.host
            );
        }
        blob.fill(0);
    }

    fn forget(&self, url: &RemoteUrl) {
        if self.load(url).is_none() {
            return;
        }
        // Logged, not returned: forgetting is a best effort, as saving is.
        if !Self::delete(&target_name(url)) {
            log::warn!(
                "Credential Manager did not delete the credentials for {}",
                url.host
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{is_arke_target, owners_of_host_passwords, target_name};
    use arke_core::remote::RemoteUrl;

    fn url(text: &str) -> RemoteUrl {
        RemoteUrl::parse_input(text).unwrap()
    }

    /// A password is saved under its location's scheme, user, host and port, so another one
    /// on the same host never reads it.
    #[test]
    fn a_password_is_saved_for_its_location() {
        assert_eq!(
            target_name(&url("sftp://bob@NAS.local/home")),
            "Arke:sftp://bob@nas.local:22"
        );
        let names = [
            target_name(&url("sftp://bob@nas.local")),
            target_name(&url("sftp://bob@nas.local:2222")),
            target_name(&url("sftp://alice@nas.local")),
            target_name(&url("davs://bob@nas.local")),
        ];
        for (i, a) in names.iter().enumerate() {
            assert!(is_arke_target(a), "{a}");
            for b in &names[i + 1..] {
                assert_ne!(a, b);
            }
        }
        assert_eq!(
            target_name(&url("sftp://bob@[::1]:2222")),
            "Arke:sftp://bob@[::1]:2222"
        );
    }

    /// A password saved by host alone goes to the one saved location on that host; with
    /// several (another scheme, port or user), or none with a user, to none.
    #[test]
    fn a_host_password_goes_only_where_it_can_only_be_for() {
        let places = [
            url("sftp://bob@solo.local/a"),
            // The same location twice (another folder) is still one.
            url("sftp://bob@solo.local/b"),
            url("sftp://bob@shared.local"),
            url("davs://bob@SHARED.local/dav"),
            url("davs://anon.local/dav"),
        ];
        let owners: Vec<String> = owners_of_host_passwords(&places)
            .into_iter()
            .map(target_name)
            .collect();
        assert_eq!(owners, ["Arke:sftp://bob@solo.local:22"]);
    }

    #[cfg(windows)]
    #[test]
    fn an_empty_secret_has_no_blob_to_read() {
        use super::raw_slice;
        // SAFETY: a null pointer is never read.
        let empty: &[u8] = unsafe { raw_slice(std::ptr::null(), 0) };
        assert!(empty.is_empty());
        // SAFETY: a null pointer is never read, whatever the size says.
        let lying: &[u8] = unsafe { raw_slice(std::ptr::null(), 4) };
        assert!(lying.is_empty());
        let bytes = [1u8, 0, 2, 0];
        // SAFETY: bytes holds 4 initialized bytes for the whole test.
        let read = unsafe { raw_slice(bytes.as_ptr(), bytes.len()) };
        assert_eq!(read, &bytes);
    }

    #[test]
    fn only_arke_targets_are_forgotten() {
        assert!(is_arke_target("Arke:nas.local"));
        assert!(is_arke_target("arke:files.example.com"));
        assert!(!is_arke_target("Arke:"));
        assert!(!is_arke_target("Arkey:host"));
        assert!(!is_arke_target("git:https://github.com"));
        assert!(!is_arke_target("Ark"));
    }
}
