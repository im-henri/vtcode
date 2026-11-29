//! Secrets for authenticated extension services.
//!
//! Windows keeps them in Credential Manager, encrypted for the signed-in user
//! and never roamed to other machines. Platforms without a supported store
//! keep them in memory until VTCode exits. Nothing falls back to a file.
use zeroize::Zeroize;

const PREFIX: &str = "VTCode/extension-service/";
/// Reserved up front so typing never reallocates and leaves copies behind.
pub(crate) const MAX_SECRET_BYTES: usize = 1024;

/// Text which is wiped when dropped and never printed.
#[derive(Clone)]
pub(crate) struct Secret(String);

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl Default for Secret {
    fn default() -> Self {
        Self(String::with_capacity(MAX_SECRET_BYTES))
    }
}

impl Secret {
    pub(crate) fn new(text: String) -> Self {
        Self(text)
    }
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
    pub(crate) fn chars(&self) -> usize {
        self.0.chars().count()
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    /// Append typed or pasted text. Tokens are single-line visible ASCII.
    pub(crate) fn push(&mut self, text: &str) {
        for ch in text.chars().filter(char::is_ascii_graphic) {
            if self.0.len() < MAX_SECRET_BYTES {
                self.0.push(ch);
            }
        }
    }
    pub(crate) fn pop(&mut self) {
        self.0.pop();
    }
    pub(crate) fn clear(&mut self) {
        self.0.zeroize();
    }
}

pub(crate) fn target(extension: &str, service: &str) -> String {
    format!("{PREFIX}{extension}/{service}")
}

/// Where a remembered account is kept, or `None` when it cannot be saved.
pub(crate) fn store_name() -> Option<&'static str> {
    cfg!(windows).then_some("Windows Credential Manager")
}

// Tests never touch the developer's real credentials, except the one that
// checks the native calls through `native` directly.
#[cfg(test)]
mod backend {
    use super::Secret;
    use std::{collections::BTreeMap, sync::Mutex};
    static STORE: Mutex<BTreeMap<String, Secret>> = Mutex::new(BTreeMap::new());

    pub(super) fn read(target: &str) -> Result<Option<Secret>, String> {
        Ok(STORE.lock().unwrap().get(target).cloned())
    }
    pub(super) fn write(target: &str, secret: &Secret) -> Result<(), String> {
        STORE.lock().unwrap().insert(target.into(), secret.clone());
        Ok(())
    }
    pub(super) fn delete(target: &str) -> Result<(), String> {
        STORE.lock().unwrap().remove(target);
        Ok(())
    }
    pub(super) fn targets(prefix: &str) -> Result<Vec<String>, String> {
        let store = STORE.lock().unwrap();
        Ok(store
            .keys()
            .filter(|key| key.starts_with(prefix))
            .cloned()
            .collect())
    }
}

#[cfg(all(windows, not(test)))]
use native as backend;

#[cfg(all(not(windows), not(test)))]
mod backend {
    use super::Secret;
    pub(super) fn read(_: &str) -> Result<Option<Secret>, String> {
        Ok(None)
    }
    pub(super) fn write(_: &str, _: &Secret) -> Result<(), String> {
        Err("Saving accounts is not supported on this system".into())
    }
    pub(super) fn delete(_: &str) -> Result<(), String> {
        Ok(())
    }
    pub(super) fn targets(_: &str) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
}

#[cfg(windows)]
mod native {
    use super::Secret;
    use windows_sys::Win32::{
        Foundation::{ERROR_NOT_FOUND, GetLastError},
        Security::Credentials::{
            CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
            CREDENTIALW, CredDeleteW, CredEnumerateW, CredFree, CredReadW, CredWriteW,
        },
    };
    use zeroize::Zeroize;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    /// The system code only: never the target or any part of the credential.
    fn error(action: &str, code: u32) -> String {
        format!("Windows Credential Manager could not {action} the account (error {code})")
    }

    pub(super) fn read(target: &str) -> Result<Option<Secret>, String> {
        let name = wide(target);
        let mut found: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: `name` is NUL-terminated and `found` is a valid out pointer.
        if unsafe { CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut found) } == 0 {
            // SAFETY: reads this thread's last error.
            return match unsafe { GetLastError() } {
                ERROR_NOT_FOUND => Ok(None),
                code => Err(error("read", code)),
            };
        }
        // SAFETY: on success Windows returns one credential whose blob covers
        // `CredentialBlobSize` writable bytes until CredFree. The blob may be
        // null when its size is zero, so it is only borrowed when present.
        let text = unsafe {
            let credential = &*found;
            let size = credential.CredentialBlobSize as usize;
            let text = if credential.CredentialBlob.is_null() || size == 0 {
                None
            } else {
                let blob = std::slice::from_raw_parts_mut(credential.CredentialBlob, size);
                let text = std::str::from_utf8(blob).ok().map(str::to_owned);
                blob.zeroize();
                text
            };
            CredFree(found.cast());
            text
        };
        text.map(|text| Some(Secret::new(text)))
            .ok_or_else(|| "The saved account is damaged. Sign in again".into())
    }

    pub(super) fn write(target: &str, secret: &Secret) -> Result<(), String> {
        if secret.expose().len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
            return Err("The account details are too long to save".into());
        }
        let mut name = wide(target);
        let mut user = wide("VTCode");
        let mut blob = secret.expose().as_bytes().to_vec();
        // SAFETY: every field of this plain C struct accepts zero.
        let mut credential: CREDENTIALW = unsafe { std::mem::zeroed() };
        credential.Type = CRED_TYPE_GENERIC;
        credential.TargetName = name.as_mut_ptr();
        credential.UserName = user.as_mut_ptr();
        credential.CredentialBlob = blob.as_mut_ptr();
        credential.CredentialBlobSize = blob.len() as u32;
        // This machine only: never synchronized through a roaming profile.
        credential.Persist = CRED_PERSIST_LOCAL_MACHINE;
        // SAFETY: all pointers refer to buffers which outlive the call.
        let saved = unsafe { CredWriteW(&credential, 0) } != 0;
        // SAFETY: reads this thread's last error before anything else runs.
        let code = unsafe { GetLastError() };
        blob.zeroize();
        if saved {
            Ok(())
        } else {
            Err(error("save", code))
        }
    }

    pub(super) fn delete(target: &str) -> Result<(), String> {
        let name = wide(target);
        // SAFETY: `name` is NUL-terminated.
        if unsafe { CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) } != 0 {
            return Ok(());
        }
        // SAFETY: reads this thread's last error.
        match unsafe { GetLastError() } {
            ERROR_NOT_FOUND => Ok(()),
            code => Err(error("remove", code)),
        }
    }

    pub(super) fn targets(prefix: &str) -> Result<Vec<String>, String> {
        let filter = wide(&format!("{prefix}*"));
        let mut count = 0;
        let mut found: *mut *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: `filter` is NUL-terminated and both out pointers are valid.
        if unsafe { CredEnumerateW(filter.as_ptr(), 0, &mut count, &mut found) } == 0 {
            // SAFETY: reads this thread's last error.
            return match unsafe { GetLastError() } {
                ERROR_NOT_FOUND => Ok(Vec::new()),
                code => Err(error("list", code)),
            };
        }
        let mut targets = Vec::new();
        // SAFETY: on success `found` holds `count` credential pointers, each
        // with a NUL-terminated name, until CredFree releases them all.
        unsafe {
            for &credential in std::slice::from_raw_parts(found, count as usize) {
                let credential = &*credential;
                if !credential.CredentialBlob.is_null() {
                    std::slice::from_raw_parts_mut(
                        credential.CredentialBlob,
                        credential.CredentialBlobSize as usize,
                    )
                    .zeroize();
                }
                if credential.Type == CRED_TYPE_GENERIC && !credential.TargetName.is_null() {
                    let mut len = 0;
                    while *credential.TargetName.add(len) != 0 {
                        len += 1;
                    }
                    targets.push(String::from_utf16_lossy(std::slice::from_raw_parts(
                        credential.TargetName,
                        len,
                    )));
                }
            }
            CredFree(found.cast());
        }
        targets.retain(|target| target.starts_with(prefix));
        Ok(targets)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn credential_manager_saves_replaces_lists_and_removes_secrets() {
            let prefix = format!("VTCode/test/{}/", std::process::id());
            let target = format!("{prefix}round-trip");
            assert!(read(&target).unwrap().is_none());
            for text in ["first-fake-value", "second-fake-value"] {
                write(&target, &Secret::new(text.into())).unwrap();
                assert_eq!(read(&target).unwrap().unwrap().expose(), text);
            }
            assert_eq!(targets(&prefix).unwrap(), [target.clone()]);
            delete(&target).unwrap();
            delete(&target).unwrap();
            assert!(read(&target).unwrap().is_none());
            assert!(targets(&prefix).unwrap().is_empty());
            assert!(write(&target, &Secret::new("x".repeat(9000))).is_err());
        }
    }
}

pub(crate) fn read(target: &str) -> Result<Option<Secret>, String> {
    backend::read(target)
}
pub(crate) fn write(target: &str, secret: &Secret) -> Result<(), String> {
    backend::write(target, secret)
}
pub(crate) fn delete(target: &str) -> Result<(), String> {
    backend::delete(target)
}

/// Every saved account, or only those of one extension.
pub(crate) fn targets(extension: Option<&str>) -> Result<Vec<String>, String> {
    backend::targets(&extension.map_or_else(|| PREFIX.to_owned(), |id| target(id, "")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_redacted_bounded_and_keep_their_first_buffer() {
        let mut secret = Secret::default();
        let buffer = secret.expose().as_ptr();
        secret.push(" tok\r\nen\u{1b}[31m\u{202e}é ");
        assert_eq!(secret.expose(), "token[31m");
        secret.push(&"x".repeat(5000));
        assert_eq!(secret.expose().len(), MAX_SECRET_BYTES);
        assert_eq!(secret.expose().as_ptr(), buffer);
        assert_eq!(format!("{secret:?}"), "Secret(***)");
        secret.clear();
        assert!(secret.is_empty());
    }
}
