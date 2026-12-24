//! UIAccess activation can rebuild the child environment from HKCU. Only add
//! missing paths for the synchronous Shell call. Never broadcast temporary paths.
//! The Manager operation lock serializes launch and recovery across processes.
use std::path::{Path, PathBuf};

use windows_registry::{Key, Transaction, Type, Value, CURRENT_USER};
use windows_sys::Win32::{
    Foundation::ERROR_FILE_NOT_FOUND, System::Environment::ExpandEnvironmentStringsW,
};

use super::{
    user_paths::{self, NAMES},
    LaunchError,
};
use crate::portable_shortcut::wide;

const JOURNAL: &str = r"Software\Wangnov\CodexAppManager\PendingSkydive";

fn process_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| uuid::Uuid::new_v4().to_string())
}

fn optional<T>(
    value: windows_registry::Result<T>,
    name: &'static str,
) -> Result<Option<T>, LaunchError> {
    match value {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.code().0 as u32 == (0x80070000 | ERROR_FILE_NOT_FOUND) => Ok(None),
        Err(_) => Err(LaunchError::Environment(name)),
    }
}

fn configured_path(value: Value) -> Option<PathBuf> {
    let expand = value.ty() == Type::ExpandString;
    let path = PathBuf::from(String::try_from(value).ok()?);
    if !expand {
        return Some(path);
    }
    let raw = wide(&path);
    let mut result = vec![0; 32768];
    // SAFETY: the source is NUL-terminated. The destination has the given
    // capacity, and the returned size includes the terminating NUL.
    let size = unsafe {
        ExpandEnvironmentStringsW(raw.as_ptr(), result.as_mut_ptr(), result.len() as u32)
    } as usize;
    if size == 0 || size > result.len() {
        return None;
    }
    String::from_utf16(&result[..size - 1])
        .ok()
        .map(PathBuf::from)
}

// A case-sensitive Windows directory may contain distinct files whose names
// differ only in case. For alternate spellings require matching file IDs too.
fn matches_local(actual: &Path, expected: &Path) -> bool {
    super::launch::local(actual)
        && (actual == expected
            || (crate::same_windows_path(actual, expected)
                && same_file::is_same_file(actual, expected).unwrap_or(false)))
}

fn needs_path(key: &Key, name: &'static str, path: &Path) -> Result<bool, LaunchError> {
    let Some(existing) = optional(key.get_value(name), name)? else {
        return Ok(true);
    };
    let configured = configured_path(existing).ok_or(LaunchError::Environment(name))?;
    if !matches_local(&configured, path) {
        return Err(LaunchError::Environment(name));
    }
    Ok(false)
}

// Check both machine and user settings as Windows sees them. The Manager
// process can be older than those settings, especially after a path change.
fn check_shell(
    shell: &user_paths::Snapshot,
    home: &Path,
    cli: &Path,
    require_both: bool,
) -> Result<(), LaunchError> {
    if let Some(name) = shell.conflict {
        return Err(LaunchError::Environment(name));
    }
    for (name, expected) in [("CODEX_HOME", home), ("CODEX_CLI_PATH", cli)] {
        match shell.paths.get(name) {
            None if !require_both => {}
            Some(path) if matches_local(path, expected) => {}
            _ => return Err(LaunchError::Environment(name)),
        }
    }
    Ok(())
}

/// Fail before creating a profile or starting the CLI. Recheck both paths
/// during Shell activation in case another program changed them meanwhile.
pub(super) fn validate(home: &Path, cli: &Path) -> Result<(), LaunchError> {
    if let Some(inherited) = std::env::var_os("CODEX_CLI_PATH").filter(|v| !v.is_empty()) {
        let path = Path::new(&inherited);
        if !matches_local(path, cli) {
            return Err(LaunchError::Environment("CODEX_CLI_PATH"));
        }
    }
    if let Some(key) = optional(CURRENT_USER.open("Environment"), "HKCU\\Environment")? {
        needs_path(&key, "CODEX_HOME", home)?;
        needs_path(&key, "CODEX_CLI_PATH", cli)?;
    }
    check_shell(&user_paths::current()?, home, cli, false)
}

// Keep the existence check, the journal and the environment update in the same
// registry transaction. Conflicting external writes must never be overwritten.
struct Keys<'a> {
    parent: &'a Key,
    tx: &'a Transaction,
    journal: Key,
}

fn transaction<T>(
    parent: &Key,
    journal: &str,
    action: impl FnOnce(&Keys<'_>) -> Result<T, LaunchError>,
) -> Result<T, LaunchError> {
    let failed = |_| LaunchError::Environment("HKCU\\Environment");
    let tx = Transaction::new().map_err(failed)?;
    let mut options = parent.options();
    options.read().write().transaction(&tx);
    let keys = Keys {
        parent,
        tx: &tx,
        journal: options.create().open(journal).map_err(failed)?,
    };
    let result = action(&keys)?;
    drop(keys);
    tx.commit().map_err(failed)?;
    Ok(result)
}

impl Keys<'_> {
    fn user_options(&self) -> windows_registry::OpenOptions<'_> {
        let mut options = self.parent.options();
        options.read().write().transaction(self.tx);
        options
    }

    fn add(&self, name: &'static str, path: &Path) -> Result<(), LaunchError> {
        let user = self
            .user_options()
            .create()
            .open("Environment")
            .map_err(|_| LaunchError::Environment("HKCU\\Environment"))?;
        if needs_path(&user, name, path)? {
            let conflict = || LaunchError::Environment(name);
            let value = Value::from(path.to_str().ok_or_else(conflict)?);
            // A failed Shell refresh can leave both paths in the journal.
            // Republish only this missing path, preserving the other path's
            // completed withdrawal and the user setting it may now shadow.
            optional(
                self.journal.remove_value(format!("Reconciling_{name}")),
                name,
            )?;
            self.journal
                .set_string(format!("Owner_{name}"), process_id())
                .map_err(|_| conflict())?;
            // A terminal may have supplied this exact path before any
            // registry change. Remember its origin without copying settings.
            let explicit = std::env::var_os(name).as_deref() == Some(path.as_os_str());
            self.journal
                .set_u64(
                    format!("Explicit_{name}"),
                    if explicit { user_paths::logon_id()? } else { 0 },
                )
                .map_err(|_| conflict())?;
            self.journal
                .set_value(name, &value)
                .map_err(|_| conflict())?;
            user.set_value(name, &value)
                .map_err(|_| LaunchError::Environment("HKCU\\Environment"))?;
        }
        Ok(())
    }

    // Commit removal before notifying Explorer. Mark each path separately
    // so a later launch can reuse one without deleting a newer user edit
    // to the other. Missing user keys never need to be recreated here.
    fn begin_recovery(&self) -> Result<Vec<(&'static str, String)>, LaunchError> {
        let mut journaled = Vec::new();
        for name in NAMES {
            let Some(written) = optional(self.journal.get_value(name), name)? else {
                continue;
            };
            let conflict = |_| LaunchError::Environment(name);
            let marker = format!("Reconciling_{name}");
            if optional(self.journal.get_value(&marker), name)?.is_none() {
                let user = optional(self.user_options().open("Environment"), "HKCU\\Environment")?;
                if let Some(key) = user {
                    if optional(key.get_value(name), name)?.as_ref() == Some(&written) {
                        key.remove_value(name).map_err(conflict)?;
                    }
                }
                self.journal.set_u32(&marker, 1).map_err(conflict)?;
            }
            // Explorer may still carry a journaled path even after the user
            // edited or removed the setting. Reconcile that inherited copy too.
            journaled.push((name, String::try_from(written).map_err(conflict)?));
        }
        Ok(journaled)
    }

    fn clear_journal(&self) -> Result<(), LaunchError> {
        for name in NAMES {
            for prefix in ["Explicit_", "Owner_", "Reconciling_", ""] {
                optional(self.journal.remove_value(format!("{prefix}{name}")), name)?;
            }
        }
        Ok(())
    }

    fn owns_journal(&self, name: &'static str) -> bool {
        self.journal
            .get_string(format!("Owner_{name}"))
            .is_ok_and(|owner| owner == process_id())
    }

    fn reconcile(&self, name: &'static str) -> Result<bool, LaunchError> {
        if self.owns_journal(name) {
            return Ok(false);
        }
        let explicit = optional(self.journal.get_u64(format!("Explicit_{name}")), name)?;
        Ok(match explicit {
            Some(id) if id != 0 => id != user_paths::logon_id()?,
            _ => true,
        })
    }
}

pub(super) struct ShellEnvironment {
    active: bool,
}

impl ShellEnvironment {
    pub(super) fn prepare(home: &Path, cli: &Path) -> Result<Self, LaunchError> {
        let before = user_paths::current()?;
        check_shell(&before, home, cli, false)?;
        if NAMES.iter().all(|name| before.paths.contains_key(name)) {
            // Already configured, including via machine policy. A read-only
            // user environment must not require write access or a journal.
            check_shell(&user_paths::current()?, home, cli, true)?;
            return Ok(Self { active: false });
        }
        transaction(CURRENT_USER, JOURNAL, |keys| {
            for (name, path) in [("CODEX_HOME", home), ("CODEX_CLI_PATH", cli)] {
                if !before.paths.contains_key(name) {
                    keys.add(name, path)?;
                }
            }
            Ok(())
        })?;
        let published = Self { active: true };
        // Recheck expanded strings and reject races before sending "open".
        check_shell(&user_paths::current()?, home, cli, true)?;
        Ok(published)
    }

    pub(super) fn restore(&mut self) -> Result<(), LaunchError> {
        if self.active {
            restore_paths()?;
            self.active = false;
        }
        Ok(())
    }
}

impl Drop for ShellEnvironment {
    fn drop(&mut self) {
        if let Err(error) = self.restore() {
            log::warn!("{error}");
        }
    }
}

pub fn recovery_pending() -> Result<bool, LaunchError> {
    let Some(key) = optional(CURRENT_USER.open(JOURNAL), JOURNAL)? else {
        return Ok(false);
    };
    for name in NAMES {
        if optional(key.get_value(name), JOURNAL)?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn restore_inherited(name: &str, written: &str, current: Option<&PathBuf>) {
    // The temporary user value could have shadowed a machine setting. Also
    // preserve any newer process override unrelated to the interrupted launch.
    if std::env::var_os(name).as_deref() == Some(std::ffi::OsStr::new(written)) {
        match current {
            Some(path) => std::env::set_var(name, path),
            None => std::env::remove_var(name),
        }
    }
}

/// Called with the Manager operation lease. A sign-in after a crash can also
/// leave the temporary paths in Explorer and the Manager's inherited block.
pub fn recover() -> Result<(), LaunchError> {
    if recovery_pending()? {
        restore_paths()?;
    }
    Ok(())
}

fn restore_paths() -> Result<(), LaunchError> {
    let (dirty, reconcile) = transaction(CURRENT_USER, JOURNAL, |keys| {
        let journaled = keys.begin_recovery()?;
        let dirty = !journaled.is_empty();
        let mut reconcile = Vec::new();
        for (name, value) in journaled {
            if keys.reconcile(name)? {
                reconcile.push((name, value));
            }
        }
        Ok((dirty, reconcile))
    })?;
    if !dirty {
        return Ok(());
    }
    if !reconcile.is_empty() {
        let current = user_paths::current()?;
        for (name, value) in reconcile {
            restore_inherited(name, &value, current.paths.get(name));
        }
    }
    if !notify_shell() {
        // The registry is already restored. Keep the reconciling marker
        // for a retry, without blocking an otherwise successful launch.
        log::warn!("Explorer environment refresh deferred until next launch");
        return Ok(());
    }
    transaction(CURRENT_USER, JOURNAL, |keys| keys.clear_journal())
}

fn notify_shell() -> bool {
    use std::time::{Duration, Instant};
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM},
        UI::WindowsAndMessaging::{
            EnumWindows, GetShellWindow, GetWindowThreadProcessId, SendMessageTimeoutW,
            SMTO_ABORTIFHUNG, SMTO_ERRORONEXIT, WM_SETTINGCHANGE,
        },
    };

    // An unrelated settings change could have made Explorer cache the
    // temporary paths. Only refresh the shell after restoring the registry.
    // HWND_BROADCAST applies its timeout separately to every application.
    struct Refresh {
        shell: HWND,
        shell_pid: u32,
        deadline: Instant,
        saw_shell: bool,
        failed: bool,
    }
    unsafe extern "system" fn refresh(hwnd: HWND, data: LPARAM) -> i32 {
        // SAFETY: EnumWindows calls us synchronously with our live Refresh.
        let state = unsafe { &mut *(data as *mut Refresh) };
        let mut pid = 0;
        // SAFETY: pid is a writable output for this top-level window.
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid != state.shell_pid {
            return 1;
        }
        let remaining = state.deadline.saturating_duration_since(Instant::now());
        let millis = remaining.as_millis().min(1_000) as u32;
        if millis == 0 {
            return 0;
        }
        // SAFETY: the NUL-terminated environment name has static storage.
        let sent = unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_SETTINGCHANGE,
                0,
                windows_sys::w!("Environment") as isize,
                SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
                millis,
                std::ptr::null_mut(),
            )
        };
        // Explorer can have several UI threads. A responding folder
        // window cannot vouch for a hung shell or another missed window.
        state.saw_shell |= hwnd == state.shell;
        state.failed |= sent == 0;
        1
    }
    // SAFETY: GetShellWindow returns a borrowed handle, possibly null.
    let shell = unsafe { GetShellWindow() };
    let mut state = Refresh {
        shell,
        shell_pid: 0,
        deadline: Instant::now() + Duration::from_secs(5),
        saw_shell: false,
        failed: false,
    };
    // SAFETY: the PID output and callback state live through enumeration.
    unsafe {
        !shell.is_null()
            && GetWindowThreadProcessId(shell, &mut state.shell_pid) != 0
            && EnumWindows(Some(refresh), (&mut state as *mut Refresh) as LPARAM) != 0
            && state.saw_shell
            && !state.failed
            && GetShellWindow() == shell
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_keys(test: impl FnOnce(&Key, &Key, &Key)) {
        let root = format!(r"Software\CodexAppManagerTest\{}", uuid::Uuid::new_v4());
        let dir = CURRENT_USER.create(&root).unwrap();
        test(
            &dir,
            &dir.create("Environment").unwrap(),
            &dir.create("Journal").unwrap(),
        );
        drop(dir);
        CURRENT_USER.remove_tree(&root).unwrap();
    }

    #[test]
    fn shell_checks_machine_values_before_publication_and_both_paths_after() {
        let home = Path::new(r"C:\Test");
        let cli = Path::new(r"C:\Test\codex.exe");
        let mut shell = user_paths::Snapshot::default();
        assert!(check_shell(&shell, home, cli, false).is_ok());
        assert!(check_shell(&shell, home, cli, true).is_err());
        shell.paths.insert("CODEX_HOME", PathBuf::from(r"C:\Other"));
        assert!(check_shell(&shell, home, cli, false).is_err());
        shell.paths.insert("CODEX_HOME", home.to_owned());
        shell.paths.insert("CODEX_CLI_PATH", cli.to_owned());
        assert!(check_shell(&shell, home, cli, true).is_ok());
        shell.conflict = Some("SKYDIVE_SETTINGS_SOCKET");
        assert!(check_shell(&shell, home, cli, true).is_err());
    }

    #[test]
    fn missing_user_key_is_created_only_for_publication_and_not_recreated_during_recovery() {
        let root = format!(r"Software\CodexAppManagerTest\{}", uuid::Uuid::new_v4());
        let dir = CURRENT_USER.create(&root).unwrap();
        assert!(dir.open("Environment").is_err());
        transaction(&dir, "Journal", |keys| {
            keys.add("CODEX_HOME", Path::new(r"C:\Test"))
        })
        .unwrap();
        assert_eq!(
            dir.open("Environment")
                .unwrap()
                .get_string("CODEX_HOME")
                .unwrap(),
            r"C:\Test"
        );
        dir.remove_tree("Environment").unwrap();
        let removed = transaction(&dir, "Journal", |keys| keys.begin_recovery()).unwrap();
        assert_eq!(removed.len(), 1);
        transaction(&dir, "Journal", |keys| keys.clear_journal()).unwrap();
        assert!(dir.open("Environment").is_err());
        drop(dir);
        CURRENT_USER.remove_tree(&root).unwrap();
    }

    #[test]
    fn conflicts_rollback_both_paths_and_recovery_preserves_later_edits() {
        with_keys(|dir, user, journal| {
            let home = Path::new(r"C:\Test");
            let cli = Path::new(r"C:\Test\codex.exe");
            let publish = || {
                transaction(dir, "Journal", |keys| {
                    keys.add("CODEX_HOME", home)?;
                    keys.add("CODEX_CLI_PATH", cli)
                })
            };
            user.set_string("CODEX_CLI_PATH", "original").unwrap();
            assert!(needs_path(user, "CODEX_CLI_PATH", cli).is_err());
            assert!(publish().is_err());
            assert!(user.get_value("CODEX_HOME").is_err());
            assert_eq!(user.get_string("CODEX_CLI_PATH").unwrap(), "original");
            assert!(journal.get_value("CODEX_HOME").is_err());

            user.remove_value("CODEX_CLI_PATH").unwrap();
            publish().unwrap();
            assert_eq!(user.get_string("CODEX_HOME").unwrap(), r"C:\Test");
            // Emulate a crash followed by a user editing one of the paths.
            user.set_string("CODEX_HOME", "changed").unwrap();
            let journaled = transaction(dir, "Journal", |keys| keys.begin_recovery()).unwrap();
            transaction(dir, "Journal", |keys| keys.clear_journal()).unwrap();
            assert_eq!(
                journaled,
                vec![
                    ("CODEX_CLI_PATH", r"C:\Test\codex.exe".into()),
                    ("CODEX_HOME", r"C:\Test".into())
                ]
            );
            assert_eq!(user.get_string("CODEX_HOME").unwrap(), "changed");
            assert!(user.get_value("CODEX_CLI_PATH").is_err());
            assert!(NAMES.iter().all(|name| journal.get_value(name).is_err()));
        });
    }

    #[test]
    fn a_pending_shell_refresh_does_not_block_a_second_launch_or_erase_user_edits() {
        with_keys(|dir, user, journal| {
            let home = Path::new(r"C:\Test");
            let cli = Path::new(r"C:\Test\codex.exe");
            transaction(dir, "Journal", |keys| {
                keys.add("CODEX_HOME", home)?;
                keys.add("CODEX_CLI_PATH", cli)
            })
            .unwrap();
            transaction(dir, "Journal", |keys| keys.begin_recovery()).unwrap();
            // Explorer did not respond. The user set HOME between launches.
            user.set_string("CODEX_HOME", r"C:\Test").unwrap();
            journal.set_string("Owner_CODEX_HOME", "previous").unwrap();
            transaction(dir, "Journal", |keys| keys.add("CODEX_CLI_PATH", cli)).unwrap();
            assert_eq!(
                user.get_string("CODEX_CLI_PATH").unwrap(),
                r"C:\Test\codex.exe"
            );
            assert_eq!(journal.get_string("Owner_CODEX_HOME").unwrap(), "previous");
            let paths = transaction(dir, "Journal", |keys| keys.begin_recovery()).unwrap();
            assert_eq!(paths.len(), 2);
            assert!(user.get_value("CODEX_CLI_PATH").is_err());
            assert_eq!(user.get_string("CODEX_HOME").unwrap(), r"C:\Test");
            transaction(dir, "Journal", |keys| keys.clear_journal()).unwrap();
            assert!(journal.get_value("Reconciling_CODEX_HOME").is_err());
            assert!(journal.get_value("Owner_CODEX_CLI_PATH").is_err());
        });
    }

    #[test]
    fn retry_after_environment_read_failure_does_not_remove_a_new_user_setting() {
        with_keys(|dir, user, journal| {
            let home = Path::new(r"C:\Test");
            transaction(dir, "Journal", |keys| keys.add("CODEX_HOME", home)).unwrap();
            let first = transaction(dir, "Journal", |keys| keys.begin_recovery()).unwrap();
            assert!(user.get_value("CODEX_HOME").is_err());
            assert!(journal.get_value("CODEX_HOME").is_ok());
            assert!(
                transaction(dir, "Journal", |keys| Ok(keys.owns_journal("CODEX_HOME"))).unwrap()
            );
            journal
                .set_string("Owner_CODEX_HOME", "previous-instance")
                .unwrap();
            assert!(
                !transaction(dir, "Journal", |keys| Ok(keys.owns_journal("CODEX_HOME"))).unwrap()
            );
            let login = user_paths::logon_id().unwrap();
            journal.set_u64("Explicit_CODEX_HOME", login).unwrap();
            assert!(!transaction(dir, "Journal", |keys| keys.reconcile("CODEX_HOME")).unwrap());
            journal
                .set_u64("Explicit_CODEX_HOME", login.wrapping_add(1))
                .unwrap();
            assert!(transaction(dir, "Journal", |keys| keys.reconcile("CODEX_HOME")).unwrap());
            user.set_string("CODEX_HOME", r"C:\Test").unwrap();
            let retry = transaction(dir, "Journal", |keys| keys.begin_recovery()).unwrap();
            assert_eq!(retry, first);
            transaction(dir, "Journal", |keys| keys.clear_journal()).unwrap();
            assert_eq!(user.get_string("CODEX_HOME").unwrap(), r"C:\Test");
            assert!(journal.get_value("CODEX_HOME").is_err());
            assert!(journal.get_value("Reconciling_CODEX_HOME").is_err());
            assert!(journal.get_value("Explicit_CODEX_HOME").is_err());
        });
    }

    #[test]
    fn crash_recovery_keeps_machine_paths_and_new_process_overrides() {
        const TEST: &str = "CAM_TEST_SKYDIVE_RECOVERY_VALUE";
        const WRITTEN: &str = r"C:\Temporary";
        std::env::set_var(TEST, WRITTEN);
        restore_inherited(TEST, WRITTEN, Some(&PathBuf::from(WRITTEN)));
        assert_eq!(std::env::var(TEST).unwrap(), WRITTEN);
        let custom = PathBuf::from(r"C:\NewUserSetting");
        restore_inherited(TEST, WRITTEN, Some(&custom));
        assert_eq!(PathBuf::from(std::env::var_os(TEST).unwrap()), custom);
        restore_inherited(TEST, WRITTEN, None);
        assert_eq!(PathBuf::from(std::env::var_os(TEST).unwrap()), custom);
        std::env::set_var(TEST, WRITTEN);
        restore_inherited(TEST, WRITTEN, None);
        assert!(std::env::var_os(TEST).is_none());
    }

    #[test]
    fn preserves_matching_expand_strings_and_rejects_literal_placeholders() {
        with_keys(|dir, user, journal| {
            let home = PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(".codex");
            let raw = r"%USERPROFILE%\.codex\";
            user.set_expand_string("CODEX_HOME", raw).unwrap();
            let publish = || transaction(dir, "Journal", |keys| keys.add("CODEX_HOME", &home));
            publish().unwrap();
            assert!(user.get_value("CODEX_HOME").unwrap().ty() == Type::ExpandString);
            assert_eq!(user.get_string("CODEX_HOME").unwrap(), raw);
            assert!(journal.get_value("CODEX_HOME").is_err());
            user.set_string("CODEX_HOME", raw).unwrap();
            assert!(publish().is_err());
        });
    }
}
