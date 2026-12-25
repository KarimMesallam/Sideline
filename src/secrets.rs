//! OS-native secret storage for BYOK API keys (zero plaintext keys in `brain.json`).
//!
//! - Windows: Windows Credential Manager (`CredWriteW` / `CredReadW` / `CredDeleteW`,
//!   `CRED_TYPE_GENERIC` + `CRED_PERSIST_LOCAL_MACHINE`).
//! - Unix (Linux/macOS dev): owner-only `0600` file under `<config_dir>/.secrets/`.

pub const BRAIN_API_KEY_TARGET: &str = "Sideline/BrainApiKey";

pub fn secret_storage_backend() -> &'static str {
    if cfg!(windows) {
        "windows_credential_manager"
    } else {
        "local_keyfile_0600"
    }
}

#[cfg(windows)]
pub fn store_secret(target: &str, secret: &str) -> Result<(), String> {
    if secret.trim().is_empty() {
        return delete_secret(target);
    }
    use windows::core::PWSTR;
    use windows::Win32::Security::Credentials::{
        CredWriteW, CREDENTIALW, CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
    };

    let mut target_w: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();
    let mut user_w: Vec<u16> = "sideline".encode_utf16().chain(std::iter::once(0)).collect();
    let mut blob: Vec<u8> = secret.as_bytes().to_vec();
    let cred = CREDENTIALW {
        Flags: CRED_FLAGS(0),
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(target_w.as_mut_ptr()),
        Comment: PWSTR::null(),
        LastWritten: Default::default(),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        AttributeCount: 0,
        Attributes: std::ptr::null_mut(),
        TargetAlias: PWSTR::null(),
        UserName: PWSTR(user_w.as_mut_ptr()),
    };
    unsafe { CredWriteW(&cred, 0) }.map_err(|e| format!("CredWriteW failed: {e}"))
}

#[cfg(windows)]
pub fn load_secret(target: &str) -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::Security::Credentials::{
        CredFree, CredReadW, CREDENTIALW, CRED_TYPE_GENERIC,
    };

    let target_w: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();
    let mut pcred: *mut CREDENTIALW = std::ptr::null_mut();
    unsafe {
        if CredReadW(PCWSTR(target_w.as_ptr()), CRED_TYPE_GENERIC, None, &mut pcred).is_err()
            || pcred.is_null()
        {
            return None;
        }
        let cred = &*pcred;
        let val = if !cred.CredentialBlob.is_null() && cred.CredentialBlobSize > 0 {
            let slice =
                std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize);
            String::from_utf8(slice.to_vec()).ok()
        } else {
            None
        };
        CredFree(pcred as *const std::ffi::c_void);
        val.filter(|s| !s.trim().is_empty())
    }
}

#[cfg(windows)]
pub fn delete_secret(target: &str) -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::Security::Credentials::{CredDeleteW, CRED_TYPE_GENERIC};

    let target_w: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();
    let _ = unsafe { CredDeleteW(PCWSTR(target_w.as_ptr()), CRED_TYPE_GENERIC, None) };
    Ok(())
}

#[cfg(not(windows))]
fn unix_secret_path(target: &str) -> std::path::PathBuf {
    let dir = crate::config::VisualConfig::default_path()
        .parent()
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(".secrets");
    let clean: String = target
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    dir.join(clean)
}

#[cfg(not(windows))]
pub fn store_secret(target: &str, secret: &str) -> Result<(), String> {
    if secret.trim().is_empty() {
        return delete_secret(target);
    }
    let path = unix_secret_path(target);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)
        .map_err(|e| e.to_string())?;
    f.write_all(secret.as_bytes()).map_err(|e| e.to_string())
}

#[cfg(not(windows))]
pub fn load_secret(target: &str) -> Option<String> {
    std::fs::read_to_string(unix_secret_path(target))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[cfg(not(windows))]
pub fn delete_secret(target: &str) -> Result<(), String> {
    let _ = std::fs::remove_file(unix_secret_path(target));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_store_roundtrip_and_delete() {
        let target = format!("SidelineTest/Key_{}", std::process::id());
        let _ = delete_secret(&target);
        assert_eq!(load_secret(&target), None);
        store_secret(&target, "sk-test-secret-1234567890").unwrap();
        assert_eq!(load_secret(&target).as_deref(), Some("sk-test-secret-1234567890"));
        store_secret(&target, "").unwrap();
        assert_eq!(load_secret(&target), None);
    }
}
