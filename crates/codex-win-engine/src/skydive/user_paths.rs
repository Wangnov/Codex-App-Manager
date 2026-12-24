//! Ask Windows for the environment of a new process for the current user.
//! Only retain the two paths used by the standalone launcher.
use std::{collections::HashMap, ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf, ptr};

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows::core::PCWSTR;
use windows_sys::Win32::{
    Security::{
        GetTokenInformation, TokenStatistics, TOKEN_DUPLICATE, TOKEN_QUERY, TOKEN_STATISTICS,
    },
    System::{
        Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock},
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

use super::LaunchError;

pub(super) const NAMES: [&str; 2] = ["CODEX_CLI_PATH", "CODEX_HOME"];
pub(super) const SESSION_VARS: [&str; 3] = [
    "CODEX_WINDOWS_REGISTERED_CORE",
    "SKYDIVE_SETTINGS_SOCKET",
    "SKYDIVE_SETTINGS_TOKEN",
];

#[derive(Default)]
pub(super) struct Snapshot {
    pub paths: HashMap<&'static str, PathBuf>,
    pub conflict: Option<&'static str>,
}

impl Snapshot {
    fn observe(&mut self, line: &[u16]) {
        let Some(eq) = line.iter().position(|v| *v == b'=' as u16) else {
            return;
        };
        let key = String::from_utf16_lossy(&line[..eq]);
        if let Some(name) = NAMES.into_iter().find(|k| key.eq_ignore_ascii_case(k)) {
            let path = OsString::from_wide(&line[eq + 1..]);
            self.paths.insert(name, PathBuf::from(path));
        } else if let Some(name) = SESSION_VARS
            .into_iter()
            .find(|k| key.eq_ignore_ascii_case(k))
        {
            // A rebuilt environment must not reintroduce a registered core
            // or a stale settings channel. Never copy these values.
            self.conflict = Some(name);
        }
    }
}

fn current_token() -> Result<OwnedHandle, LaunchError> {
    let mut token = ptr::null_mut();
    // SAFETY: the returned handle belongs to this process. OwnedHandle closes it.
    unsafe {
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY | TOKEN_DUPLICATE,
            &mut token,
        ) == 0
        {
            return Err(LaunchError::Environment("Windows"));
        }
        Ok(OwnedHandle::from_raw_handle(token))
    }
}

/// Overrides can survive a restart from the same terminal. They should not
/// survive a new Windows sign-in that inherited a crashed worker's paths.
pub(super) fn logon_id() -> Result<u64, LaunchError> {
    let token = current_token()?;
    let mut stats = TOKEN_STATISTICS::default();
    let mut returned = 0;
    // SAFETY: the token remains open and the buffer matches TokenStatistics.
    let ok = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenStatistics,
            ptr::from_mut(&mut stats).cast(),
            std::mem::size_of_val(&stats) as u32,
            &mut returned,
        )
    };
    if ok == 0 {
        return Err(LaunchError::Environment("Windows"));
    }
    let id = stats.AuthenticationId;
    Ok(((id.HighPart as u64) << 32) | id.LowPart as u64)
}

pub(super) fn current() -> Result<Snapshot, LaunchError> {
    let token = current_token()?;
    let mut block = ptr::null_mut();
    // SAFETY: False prevents inheriting stale paths from Manager. The token
    // stays open for the call and Windows initializes the output on success.
    let ok = unsafe { CreateEnvironmentBlock(&mut block, token.as_raw_handle(), 0) };
    if ok == 0 || block.is_null() {
        return Err(LaunchError::Environment("Windows"));
    }
    let mut snapshot = Snapshot::default();
    let mut cursor = block.cast::<u16>();
    // SAFETY: CreateEnvironmentBlock returns consecutive NUL-terminated wide
    // strings with a final empty string. Copy values before freeing the block.
    unsafe {
        loop {
            let string = PCWSTR(cursor);
            let line = string.as_wide();
            if line.is_empty() {
                break;
            }
            snapshot.observe(line);
            cursor = cursor.add(line.len() + 1);
        }
        DestroyEnvironmentBlock(block);
    }
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_only_the_two_user_paths_without_process_inheritance() {
        let snapshot = current().unwrap();
        assert!(snapshot.paths.keys().all(|key| NAMES.contains(key)));
    }
    #[test]
    fn detects_stale_session_variables_without_retaining_values() {
        for name in SESSION_VARS {
            let mut snapshot = Snapshot::default();
            for line in [
                "PATH=ignored",
                r"codex_home=C:\Path=1",
                &format!("{}=ignored", name.to_lowercase()),
            ] {
                snapshot.observe(&line.encode_utf16().collect::<Vec<_>>());
            }
            assert_eq!(snapshot.conflict, Some(name));
            assert_eq!(snapshot.paths.len(), 1);
            assert_eq!(snapshot.paths["CODEX_HOME"], PathBuf::from(r"C:\Path=1"));
        }
    }
}
