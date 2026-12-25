//! The GUI and --launch-codex use the same headless Manager child. The parent
//! owns the launch lock through the startup acknowledgement. Each subsequent
//! Skydive launch takes its own lock and re-checks the saved installation.
use std::{
    io::{self, BufRead, Read, Write},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use codex_win_engine::{
    skydive::{
        controls::{Activation, Session, SkydiveTarget},
        ButtonFiles,
    },
    InstalledWindowsCodex, LaunchOptions,
};

use super::{
    atomic_file,
    config_health::ConfigStatus,
    oplock::{OperationError, OperationKind, OperationManager},
    paths,
    provenance::ProvenanceStore,
    settings_store, staging, win_update,
};
use crate::{domain::settings::AppSettings, errors::AppError};

pub(crate) const MODE: &str = "--portable-skydive-controls";

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Expectation {
    path: String,
    version: String,
    theme_port: Option<u16>,
}

fn internal(error: impl std::fmt::Display) -> AppError {
    AppError::Internal(format!("Skydive: {error}"))
}

mod receipt;
pub(super) use receipt::{different_build, seal};

// Only a failed handoff needs a separate recovery copy. The filename
// selects a candidate. Both paths verify the same protected receipt.
fn recovery_path(app: &InstalledWindowsCodex) -> Option<PathBuf> {
    let key = staging::fnv1a64(receipt::directory_key(app).as_bytes());
    Some(
        paths::cache_dir()?
            .join("portable-skydive")
            .join(format!("{key:016x}.receipt")),
    )
}

pub(super) fn remember_failed_install(app: &InstalledWindowsCodex, receipt: Option<&str>) {
    if !paths::uses_production_data_dir() {
        return;
    }
    let Some(path) = recovery_path(app) else {
        return;
    };
    if let Some(receipt) = receipt {
        if let Err(error) = atomic_file::write_atomic(&path, receipt.as_bytes()) {
            log::warn!("could not retain portable button verification for repair: {error}");
        }
    } else if path.is_file() {
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(atomic_file::backup_path(&path));
    }
}

// Only cache candidates have a marker. A repair from an existing receipt
// requires no package lookup or publisher verification.
struct RecoveredFiles {
    files: ButtonFiles,
    retry_marker: Option<PathBuf>,
}

impl RecoveredFiles {
    fn persist(
        self,
        previous: Option<&ButtonFiles>,
        save: impl FnOnce(&ButtonFiles) -> Option<()>,
    ) -> Option<ButtonFiles> {
        // A failed metadata refresh doesn't invalidate pins which were
        // rechecked against the payload and are already on disk.
        if save(&self.files).is_some() || previous == Some(&self.files) {
            return Some(self.files);
        }
        // Do not put the only evidence superseding stale pins on cooldown.
        // A second launch would then reject the verified replacement.
        if previous.is_none() {
            if let Some(marker) = self.retry_marker {
                let _ = std::fs::File::create_new(marker);
            }
        }
        None
    }
}

// The worker can outlive the deadline. Its only write is a failed-probe
// marker in the temporary download cache. Only the caller holding the
// operation lock can persist a trusted receipt or launch the application.
const RECOVERY_BUDGET: Duration = Duration::from_secs(15);

fn recover_files(
    app: &InstalledWindowsCodex,
    previous: Option<ButtonFiles>,
) -> Option<RecoveredFiles> {
    if app.source != "portable" || !paths::uses_production_data_dir() {
        return None;
    }
    let app = app.clone();
    let (tx, rx) = mpsc::sync_channel(1);
    let deadline = Instant::now() + RECOVERY_BUDGET;
    thread::Builder::new()
        .spawn(move || {
            let _ = tx.send(find_files(
                &app,
                recovery_path(&app).as_deref(),
                previous,
                deadline,
                &staging::download_cache_root(),
                ButtonFiles::from_cache,
            ));
        })
        .ok()?;
    rx.recv_timeout(RECOVERY_BUDGET).ok()?
}

fn matching_receipt(
    pending: Option<ButtonFiles>,
    previous: Option<ButtonFiles>,
    matches: impl Fn(&ButtonFiles) -> bool,
) -> Option<ButtonFiles> {
    // x64 and ARM64 can have the same version at the same path. A failed
    // replacement leaves a valid but obsolete record alongside the retry.
    pending.into_iter().chain(previous).find(matches)
}

// A broken cached download should not cost every launch another signature
// timeout. Only failed probes leave an empty hint beside the download.
// Cleanup already prunes this directory. A hint can never grant trust.
fn probe_cached_package(
    root: &Path,
    package: &Path,
    now: std::time::SystemTime,
    shared_deadline: Option<Instant>,
    verify: impl FnOnce() -> Option<ButtonFiles>,
) -> Option<RecoveredFiles> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut key = DefaultHasher::new();
    let entry = codex_win_engine::installed_app_exe(root)?;
    let resources = entry.parent()?.join("resources");
    for file in [
        package,
        &entry,
        &resources.join("app.asar"),
        &resources.join("webview.asar"),
        &resources.join("skydive/Skydive.exe"),
    ] {
        file.hash(&mut key);
        let meta = file.symlink_metadata().ok()?;
        (meta.len(), meta.modified().ok()).hash(&mut key);
    }
    let key = key.finish();
    // Check this and the preceding three-minute window. No replacement or
    // deletion of another process's marker, including across hour boundaries.
    let window = now.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() / 180;
    let marker = |n| package.with_file_name(format!(".skydive-{key:016x}-{n}.retry"));
    if marker(window).is_file() || marker(window.saturating_sub(1)).is_file() {
        return None;
    }
    let marker = marker(window);
    let Some(files) = verify() else {
        // If an earlier probe used up this candidate's time, let the next
        // launch try it immediately while earlier failures are cooling down.
        if shared_deadline.is_none_or(|limit| Instant::now() < limit) {
            let _ = std::fs::File::create_new(marker);
        }
        return None;
    };
    Some(RecoveredFiles {
        files,
        retry_marker: Some(marker),
    })
}

fn expected_package_name(root: &Path) -> Option<String> {
    let mut xml = String::new();
    std::fs::File::open(root.join("AppxManifest.xml"))
        .ok()?
        .take(2 * 1024 * 1024)
        .read_to_string(&mut xml)
        .ok()?;
    let identity = codex_win_engine::msix::parse_appx_manifest_xml(&xml).ok()?;
    let moniker = codex_win_engine::canonical_codex_package_moniker(&identity).ok()?;
    Some(format!("{moniker}.msix"))
}

fn cached_candidate(filename: &str, expected: Option<&str>) -> bool {
    let Some((key, suffix)) = filename.split_once('-') else {
        return false;
    };
    key.len() == 16
        && key.bytes().all(|c| c.is_ascii_hexdigit())
        && staging::sanitize_file_name(suffix) == suffix
        && match expected {
            Some(name) => suffix.eq_ignore_ascii_case(name),
            None => suffix
                .rsplit_once('.')
                .is_some_and(|(name, ext)| !name.is_empty() && ext.eq_ignore_ascii_case("msix")),
        }
}

fn read_pending(app: &InstalledWindowsCodex, path: &Path) -> io::Result<ButtonFiles> {
    let mut text = String::new();
    std::fs::File::open(path)?
        .take((receipt::MAX_LENGTH + 1) as u64)
        .read_to_string(&mut text)?;
    receipt::open(app, &text)
        .map(|r| r.files)
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

fn cached_packages(root: &Path, cache: &Path, deadline: Instant) -> impl Iterator<Item = PathBuf> {
    let name = expected_package_name(root);
    std::fs::read_dir(cache)
        .into_iter()
        .flatten()
        .flatten()
        .take_while(move |_| Instant::now() < deadline)
        .filter(move |item| {
            item.file_name()
                .to_str()
                .is_some_and(|filename| cached_candidate(filename, name.as_deref()))
                && item.file_type().is_ok_and(|kind| kind.is_file())
        })
        .map(|item| item.path())
}

fn find_files(
    app: &InstalledWindowsCodex,
    pending_path: Option<&Path>,
    previous: Option<ButtonFiles>,
    deadline: Instant,
    cache: &Path,
    verify: impl Fn(&Path, Duration) -> Option<ButtonFiles>,
) -> Option<RecoveredFiles> {
    let root = Path::new(&app.path);
    // A corrupt retry copy still blocks shortcuts. Only retire it when we
    // can match the primary receipt or a verified package to the payload.
    let pending = pending_path.and_then(|path| read_pending(app, path).ok());
    let matches = Session::install_matcher(root, deadline);
    if let Some(files) = matching_receipt(pending, previous, &matches) {
        return Some(RecoveredFiles {
            files,
            retry_marker: None,
        });
    }
    // A manifest narrows the search. Older ASAR-only installs can still
    // match a signed download, but never by its name alone. The deadline
    // bounds the whole scan, including any number of cooled-down mirrors.
    // Only earlier package probes count. If the first signature check times
    // out after checking an old receipt, it must still yield to other mirrors.
    let mut shared = false;
    cached_packages(root, cache, deadline).find_map(|package| {
        deadline.checked_duration_since(Instant::now())?;
        probe_cached_package(
            root,
            &package,
            std::time::SystemTime::now(),
            shared.then_some(deadline),
            || {
                shared = true;
                let budget = deadline.checked_duration_since(Instant::now())?;
                let files = verify(&package, budget)?;
                matches(&files).then_some(files)
            },
        )
    })
}

fn recorded_files(
    store: &ProvenanceStore,
    app: &InstalledWindowsCodex,
) -> Option<(usize, Option<receipt::Receipt>)> {
    let index = store.managed.iter().position(|record| {
        record.path == app.path && record.build == codex_win_engine::version_key(&app.version)
    })?;
    let previous = store.managed[index]
        .skydive_receipt
        .as_deref()
        .and_then(|data| receipt::open(app, data));
    Some((index, previous))
}

// Two signed packages can share a path, version and architecture. Until a
// failed write is repaired, the old receipt can still decrypt successfully.
fn matches_pending(app: &InstalledWindowsCodex, saved: &ButtonFiles, path: &Path) -> bool {
    match read_pending(app, path) {
        Ok(pending) => &pending == saved,
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    }
}

pub(super) fn saved_files(
    store: &ProvenanceStore,
    app: &InstalledWindowsCodex,
) -> Option<ButtonFiles> {
    let (_, saved) = recorded_files(store, app)?;
    saved
        .filter(|receipt| receipt.is_current(app))
        .map(|receipt| receipt.files)
        .filter(|files| recovery_path(app).is_none_or(|path| matches_pending(app, files, &path)))
}

/// On a same-build reinstall, a transient signature-package read or DPAPI
/// failure must not erase a working receipt. Version and path alone are not
/// sufficient: the architecture or files may have changed in place.
pub(super) fn retained_receipt(
    store: &ProvenanceStore,
    app: &InstalledWindowsCodex,
    expected: Option<&ButtonFiles>,
) -> Option<String> {
    let (index, files) = recorded_files(store, app)?;
    let files = files?.files;
    if expected.is_some_and(|candidate| candidate != &files)
        || !Session::matches_install(
            Path::new(&app.path),
            &files,
            Instant::now() + RECOVERY_BUDGET,
        )
    {
        return None;
    }
    store.managed[index].skydive_receipt.clone()
}

fn files_for(app: &InstalledWindowsCodex, migrate: bool) -> Option<ButtonFiles> {
    let (mut store, health) = ProvenanceStore::load_with_health();
    if health.status != ConfigStatus::Ok || health.detail.is_some() {
        return None;
    }
    let (index, saved) = recorded_files(&store, app)?;
    if !migrate {
        return saved.map(|receipt| receipt.files);
    }
    // A leftover download alone must not trigger a second full read on
    // every launch. Changed files and unreadable retry copies need recovery.
    // The helper always compares all four hashes under locks before launch.
    let current = saved
        .as_ref()
        .is_some_and(|receipt| receipt.is_current(app));
    let previous = saved.map(|receipt| receipt.files);
    if current && recovery_path(app).is_none_or(|path| matches!(path.try_exists(), Ok(false))) {
        return previous;
    }
    let Some(recovered) = recover_files(app, previous.clone()) else {
        // If a pending repair could not be read, retain the existing pins.
        // Launch will still reject an actual mismatch under file locks.
        return previous;
    };
    // Recovery has verified the replacement against the actual payload. If
    // it cannot be handed to the helper, use ordinary launch this time.
    // A stale receipt must not veto a positively verified replacement.
    let files = recovered.persist(previous.as_ref(), |files| {
        if !current || previous.as_ref() != Some(files) {
            let sealed = seal(app, files)?;
            store.managed[index].skydive_receipt = Some(sealed);
            if store.save().is_err() {
                remember_failed_install(app, store.managed[index].skydive_receipt.as_deref());
                return None;
            }
        }
        Some(())
    })?;
    remember_failed_install(app, None);
    Some(files)
}

fn adoption_pins(store: &ProvenanceStore, app: &InstalledWindowsCodex) -> Option<ButtonFiles> {
    // Only explicit adoption accepts a different spelling. Recovery hashes
    // the selected directory before the caller records the new spelling.
    let build = codex_win_engine::version_key(&app.version);
    store.managed.iter().rev().find_map(|record| {
        let data = record.skydive_receipt.as_deref()?;
        if record.build != build
            || !codex_win_engine::same_windows_path(Path::new(&app.path), Path::new(&record.path))
        {
            return None;
        }
        Some(receipt::open(app, data)?.files)
    })
}

pub(super) fn files_for_adoption(app: &InstalledWindowsCodex) -> Option<ButtonFiles> {
    if app.source != "portable" {
        return None;
    }
    let (store, health) = ProvenanceStore::load_with_health();
    let previous = if health.status == ConfigStatus::Ok && health.detail.is_none() {
        adoption_pins(&store, app)
    } else {
        None
    };
    Some(recover_files(app, previous)?.files)
}

pub(super) fn ensure_files(app: &InstalledWindowsCodex) -> bool {
    files_for(app, true).is_some()
}

pub(super) fn ensure_shortcut_files(app: &InstalledWindowsCodex) -> bool {
    // Launch retains old pins on a failed probe to reject changed files.
    // Such pins must never qualify an installation for new shortcuts.
    ensure_files(app) && has_files(app)
}

fn current_receipt(app: &InstalledWindowsCodex) -> Option<ButtonFiles> {
    let (store, health) = ProvenanceStore::load_with_health();
    if health.status != ConfigStatus::Ok || health.detail.is_some() {
        return None;
    }
    saved_files(&store, app)
}

/// After a launch the caller already attempted migration. Do not retry it
/// while reconciling the shortcuts for that same launch.
pub(super) fn has_files(app: &InstalledWindowsCodex) -> bool {
    current_receipt(app).is_some()
}

pub(super) fn has_install_receipt(app: &InstalledWindowsCodex, files: &ButtonFiles) -> bool {
    current_receipt(app).as_ref() == Some(files)
}

/// If the package could not provide expected pins, the saved receipt may
/// still describe a different repack of the same build. Check the payload
/// before allowing the installer to discard the last candidate for repair.
pub(super) fn has_matching_files(app: &InstalledWindowsCodex) -> bool {
    current_receipt(app).is_some_and(|files| {
        Session::matches_install(
            Path::new(&app.path),
            &files,
            Instant::now() + RECOVERY_BUDGET,
        )
    })
}

pub(super) fn launch(app: &InstalledWindowsCodex, theme_port: Option<u16>) -> Result<(), AppError> {
    let mut helper = Command::new(std::env::current_exe().map_err(internal)?)
        .arg(MODE)
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(internal)?;
    let expected = Expectation {
        path: app.path.clone(),
        version: app.version.clone(),
        theme_port,
    };
    let mut input = helper
        .stdin
        .take()
        .ok_or_else(|| internal("missing request pipe"))?;
    let mut request = serde_json::to_vec(&expected).map_err(internal)?;
    request.push(b'\n');
    if request.len() > 4096 {
        return Err(internal("launch request too large"));
    }
    input.write_all(&request).map_err(internal)?;
    let line = Session::wait_for_startup(&mut helper).map_err(internal)?;
    drop(input);
    match serde_json::from_slice::<Result<(), String>>(&line) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(reason)) => Err(AppError::Engine(reason)),
        Err(_) => Err(internal("launcher exited without acknowledging startup")),
    }
}

fn settings(expected: &Expectation) -> Result<AppSettings, AppError> {
    let saved = settings_store::AppSettings::load();
    if !saved.portable_skydive_controls
        || !paths::uses_production_data_dir()
        // Trying on a theme precedes saving it. Only the theme service's
        // fixed port is valid, even for that first preview.
        || expected.theme_port.is_some_and(|port| port != super::codex_theme::THEME_CDP_PORT)
    {
        return Err(AppError::UnsupportedPlatform);
    }
    let mut settings = AppSettings::new(String::new(), String::new());
    saved.apply_launch_preferences(&mut settings);
    Ok(settings)
}

fn begin() -> Result<(Option<Activation>, Expectation), AppError> {
    if !Session::launched_by_manager() {
        return Err(AppError::UnsupportedPlatform);
    }
    let mut request = Vec::new();
    io::stdin()
        .lock()
        .take(4096)
        .read_until(b'\n', &mut request)
        .map_err(internal)?;
    if !request.ends_with(b"\n") {
        return Err(internal("incomplete launch request"));
    }
    let expected: Expectation = serde_json::from_slice(&request).map_err(internal)?;
    let settings = settings(&expected)?;
    let installation = win_update::win_install_status(&settings);
    win_update::skydive_root(&installation, &expected.path, &expected.version)?;
    let app = installation
        .installed
        .ok_or(AppError::UnsupportedPlatform)?;
    let options = LaunchOptions {
        disable_codex_self_updates: settings.disable_codex_self_updates,
        remote_debugging_port: expected.theme_port,
        additional_arguments: &settings.codex_launch_arguments,
        additional_environment: &settings.codex_launch_environment,
    };
    // Identity was checked above. A transient second read of the store or
    // DPAPI must only disable the optional integration, never retry a launch.
    let files = files_for(&app, false);
    Session::launch(&app, options, files)
        .map(|activation| (activation, expected))
        .map_err(|error| AppError::Engine(error.to_string()))
}

fn open(
    expected: &Expectation,
    target: &SkydiveTarget,
    before_open: &dyn Fn() -> bool,
) -> Result<(), AppError> {
    let dir = paths::data_dir().ok_or(AppError::UnsupportedPlatform)?;
    let operations = OperationManager::new(dir.join("operation.lock"));
    // A click queued during startup may beat the parent releasing the
    // launch lock after our acknowledgement. Never bypass that lock.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let _guard = loop {
        match operations.begin(OperationKind::LaunchSkydive) {
            Err(OperationError::BusyOtherProcess)
                if std::time::Instant::now() < deadline && before_open() =>
            {
                thread::sleep(std::time::Duration::from_millis(100));
            }
            result => break result?,
        }
    };
    let settings = settings(expected)?;
    let root = win_update::skydive_root(
        &win_update::win_install_status(&settings),
        &expected.path,
        &expected.version,
    )?;
    use codex_win_engine::skydive::{self, LaunchError};
    let result = target.start(
        &root,
        paths::codex_home_dir(),
        &settings.codex_launch_environment,
        before_open,
    );
    // A failed activation can leave the same journal as a successful one.
    // Recover under the operation lock, retaining the actual launch result.
    if result.is_err()
        && (skydive::recover().is_err() || !matches!(skydive::recovery_pending(), Ok(false)))
    {
        thread::spawn(|| {
            warning("Skydive 的临时环境变量可能尚未清理。请重新打开 Codex App Manager 重试清理。")
        });
    }
    match result {
        Err(LaunchError::PendingCleanup) => Ok(()),
        other => other.map_err(Into::into),
    }
}

fn warning(message: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING};
    let text: Vec<u16> = message.encode_utf16().chain([0]).collect();
    let title: Vec<u16> = "Codex App Manager\0".encode_utf16().collect();
    // SAFETY: both nul-terminated buffers live through this synchronous call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_ICONWARNING,
        )
    };
}

pub(crate) fn serve() {
    let result = begin();
    let status = result.as_ref().map(|_| ()).map_err(|e| e.to_string());
    {
        let mut reply = io::stdout().lock();
        if serde_json::to_writer(&mut reply, &status).is_err()
            || reply.write_all(b"\n").is_err()
            || reply.flush().is_err()
        {
            return;
        }
    }
    // A missing or changed launcher is not a desktop startup failure. The
    // ordinary Manager action is always available for supported payloads.
    if let Ok((Some(activation), expected)) = result {
        activation.run(|target, check| open(&expected, target, check).is_ok());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn test_install() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let app = root.join("app");
        std::fs::create_dir_all(app.join("resources/skydive")).unwrap();
        for file in [
            "resources/codex.exe",
            "resources/app.asar",
            "resources/webview.asar",
            "resources/skydive/Skydive.exe",
        ] {
            std::fs::write(app.join(file), b"common").unwrap();
        }
        std::fs::write(app.join("ChatGPT.exe"), b"arm64").unwrap();
        dir
    }

    #[test]
    fn manifestless_installs_can_probe_only_complete_manager_downloads() {
        let dir = test_install();
        assert_eq!(expected_package_name(dir.path()), None);
        let name = "123456789abcdef0-Codex.Msix";
        assert!(cached_candidate(name, None));
        assert!(cached_candidate(name, Some("codex.msix")));
        assert!(!cached_candidate(name, Some("another.msix")));
        for bad in [
            "bad-key.msix",
            "123456789abcdef0-Codex.Msix.part",
            "Codex.msix",
            "123456789abcdef0-.msix",
            "123456789abcdef0-.hidden.msix",
            "123456789abcdef0-Codex (1).msix",
            "123456789abcdef0-O’Neill.msix",
            "123456789abcdef0-O'Neill.msix",
            "123456789abcdef0-子目录/Codex.msix",
        ] {
            assert!(!cached_candidate(bad, None));
        }
    }

    #[test]
    fn failed_cache_probe_backs_off_until_content_changes_or_cooldown_expires() {
        let dir = test_install();
        let root = dir.path();
        let package = root.join("old.msix");
        std::fs::write(&package, b"old").unwrap();
        let now = std::time::SystemTime::now();
        let attempts = std::cell::Cell::new(0);
        let probe = |seconds| {
            probe_cached_package(
                root,
                &package,
                now + Duration::from_secs(seconds),
                None,
                || {
                    attempts.set(attempts.get() + 1);
                    None
                },
            );
            attempts.get()
        };
        assert_eq!(probe(0), 1);
        assert_eq!(probe(100), 1);
        std::fs::write(&package, b"changed package").unwrap();
        assert_eq!(probe(101), 2);
        std::fs::write(root.join("app/resources/app.asar"), b"changed files").unwrap();
        assert_eq!(probe(102), 3);
        assert_eq!(probe(103), 3);
        assert_eq!(probe(480), 4);
    }

    #[test]
    fn a_candidate_cut_short_by_an_earlier_probe_can_retry_immediately() {
        let dir = test_install();
        let root = dir.path();
        let package = root.join("next.msix");
        std::fs::write(&package, b"next").unwrap();
        let now = std::time::SystemTime::now();
        assert!(probe_cached_package(root, &package, now, Some(Instant::now()), || None).is_none());
        assert!(
            probe_cached_package(root, &package, now, None, || Some(test_files("x64"))).is_some()
        );
    }

    #[test]
    fn failed_save_throttles_the_verified_download_without_granting_trust() {
        let dir = test_install();
        let root = dir.path();
        let package = root.join("verified.msix");
        std::fs::write(&package, b"first").unwrap();
        let now = std::time::SystemTime::now();
        let files: ButtonFiles = serde_json::from_value(serde_json::json!({
            "desktop": "d", "app": "a", "webview": "w", "skydive": "s"
        }))
        .unwrap();
        let probe = || probe_cached_package(root, &package, now, None, || Some(files.clone()));
        assert_eq!(
            probe().unwrap().persist(Some(&files), |_| None),
            Some(files.clone())
        );
        assert!(probe()
            .unwrap()
            .persist(Some(&test_files("old")), |_| None)
            .is_none());
        assert!(probe().unwrap().persist(None, |_| None).is_none());
        assert!(probe_cached_package(root, &package, now, None, || panic!(
            "repeated verification"
        ))
        .is_none());
        std::fs::write(&package, b"replacement").unwrap();
        assert_eq!(
            probe().unwrap().persist(None, |_| Some(())),
            Some(files.clone())
        );
        assert!(probe().is_some());
    }

    fn test_files(arch: &str) -> ButtonFiles {
        let hash = |s: &str| {
            Sha256::digest(s.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        serde_json::from_value(serde_json::json!({
            "desktop": hash(arch), "app": hash("common"),
            "webview": hash("common"), "skydive": hash("common")
        }))
        .unwrap()
    }

    #[test]
    fn a_repack_can_recover_from_a_verified_download_after_both_writes_failed() {
        let dir = test_install();
        let root = dir.path();
        let app = InstalledWindowsCodex {
            path: root.to_string_lossy().into_owned(),
            version: "27.101.1000".into(),
            arch: Some("arm64".into()),
            source: "portable".into(),
            package_family_name: None,
            installed_at: None,
        };
        let deadline = Instant::now() + RECOVERY_BUDGET;
        let old = test_files("older repack");
        let new = test_files("arm64");
        assert!(find_files(
            &app,
            None,
            Some(old.clone()),
            deadline,
            root,
            |_, _| panic!("no cache")
        )
        .is_none());
        let corrupt = root.join("corrupt.receipt");
        std::fs::write(&corrupt, b"unreadable").unwrap();
        let from_saved = |pins| {
            find_files(&app, Some(&corrupt), Some(pins), deadline, root, |_, _| {
                panic!("no cache")
            })
        };
        assert!(from_saved(old.clone()).is_none());
        assert_eq!(from_saved(new.clone()).unwrap().files, new);
        let package = root.join("0123456789abcdef-test.msix");
        std::fs::write(&package, b"cached").unwrap();
        let found = find_files(&app, None, Some(old.clone()), deadline, root, |path, _| {
            assert_eq!(path, package);
            Some(new.clone())
        })
        .unwrap();
        assert_eq!(found.files, new);
        // An obsolete saved record does not count as an earlier download.
        // When the first package probe itself runs out of time, cool it down.
        let limit = Instant::now() + Duration::from_millis(500);
        assert!(
            find_files(&app, None, Some(old.clone()), limit, root, |_, budget| {
                thread::sleep(budget + Duration::from_millis(10));
                None
            })
            .is_none()
        );
        assert!(
            find_files(&app, None, Some(old.clone()), deadline, root, |_, _| {
                panic!("first timed-out package must be cooling down")
            })
            .is_none()
        );
        std::fs::write(&package, b"other package").unwrap();
        // A signed download with different bytes cannot authorize this tree.
        assert!(
            find_files(&app, None, Some(old.clone()), deadline, root, |_, _| Some(
                old.clone()
            ))
            .is_none()
        );
    }

    #[test]
    fn pending_repack_requires_the_new_hashes_even_for_the_same_build() {
        let dir = test_install();
        let app = InstalledWindowsCodex {
            path: dir.path().to_string_lossy().into_owned(),
            version: "27.101.1000".into(),
            arch: Some("x64".into()),
            source: "portable".into(),
            package_family_name: None,
            installed_at: None,
        };
        let path = dir.path().join("pending.receipt");
        let old = test_files("first");
        let new = test_files("repacked");
        assert!(matches_pending(&app, &old, &path));
        std::fs::write(&path, seal(&app, &new).unwrap()).unwrap();
        assert!(!matches_pending(&app, &old, &path));
        assert!(matches_pending(&app, &new, &path));
        std::fs::write(&path, "unreadable").unwrap();
        assert!(!matches_pending(&app, &new, &path));
    }

    #[test]
    fn reinstall_reuses_a_sealed_receipt_only_for_the_unchanged_install() {
        let dir = test_install();
        let mut app = InstalledWindowsCodex {
            path: dir.path().to_string_lossy().into_owned(),
            version: "27.101.1000".into(),
            arch: Some("arm64".into()),
            source: "portable".into(),
            package_family_name: None,
            installed_at: None,
        };
        let mut store = ProvenanceStore::default();
        let files = test_files("arm64");
        let sealed = seal(&app, &files).unwrap();
        store
            .record(
                app.path.clone(),
                codex_win_engine::version_key(&app.version),
                "test",
            )
            .skydive_receipt = Some(sealed.clone());
        assert_eq!(retained_receipt(&store, &app, None), Some(sealed.clone()));
        assert_eq!(retained_receipt(&store, &app, Some(&files)), Some(sealed));
        assert!(retained_receipt(&store, &app, Some(&test_files("x64"))).is_none());
        app.arch = Some("x64".into());
        // A restored record for another architecture must allow cache repair.
        assert_eq!(recorded_files(&store, &app), Some((0, None)));
        app.arch = Some("ARM64".into());
        let original = recorded_files(&store, &app).unwrap().1.unwrap();
        assert_eq!(original.files, files);
        assert!(original.is_current(&app));
        assert_eq!(saved_files(&store, &app), Some(files.clone()));
        let selected = InstalledWindowsCodex {
            path: app.path.to_ascii_uppercase(),
            ..app.clone()
        };
        assert_ne!(selected.path, app.path);
        assert!(recorded_files(&store, &selected).is_none());
        let recovered = adoption_pins(&store, &selected).unwrap();
        assert_eq!(recovered, files);
        assert!(Session::matches_install(
            Path::new(&selected.path),
            &recovered,
            Instant::now() + RECOVERY_BUDGET
        ));
        let resealed = seal(&selected, &recovered).unwrap();
        assert!(receipt::open(&selected, &resealed)
            .unwrap()
            .is_current(&selected));
        assert_eq!(receipt::open(&app, &resealed).unwrap().files, files);
        assert_eq!(
            receipt::directory_key(&app),
            receipt::directory_key(&selected)
        );
        assert_eq!(recovery_path(&app), recovery_path(&selected));
        let pending = dir.path().join("retry.receipt");
        std::fs::write(&pending, seal(&app, &files).unwrap()).unwrap();
        let found = find_files(
            &selected,
            Some(&pending),
            Some(test_files("old")),
            Instant::now() + RECOVERY_BUDGET,
            dir.path(),
            |_, _| panic!("local reinstall has no cache"),
        )
        .unwrap();
        assert_eq!(found.files, files);
        assert!(read_pending(
            &InstalledWindowsCodex {
                path: dir.path().join("different").to_string_lossy().into_owned(),
                ..selected.clone()
            },
            &pending
        )
        .is_err());
        // A same-size replacement with another Windows file ID must invalidate
        // status even if the old package had no expected receipt ID.
        let path = dir.path().join("app/resources/webview.asar");
        std::fs::rename(&path, dir.path().join("old.asar")).unwrap();
        std::fs::write(&path, b"common").unwrap();
        assert!(!original.is_current(&app));
        assert!(saved_files(&store, &app).is_none());
        assert!(retained_receipt(&store, &app, None).is_some());
        store.managed[0].skydive_receipt = seal(&app, &files);
        assert_eq!(saved_files(&store, &app), Some(files));
        app.version.push('1');
        assert!(retained_receipt(&store, &app, None).is_none());
        app.version.pop();
        std::fs::write(dir.path().join("app/resources/webview.asar"), b"modified").unwrap();
        assert!(retained_receipt(&store, &app, None).is_none());
    }

    #[test]
    fn same_version_repair_checks_payload_before_reusing_either_receipt() {
        let dir = test_install();
        let root = dir.path();
        let deadline = Instant::now() + RECOVERY_BUDGET;
        let old = Some(test_files("x64"));
        let new = Some(test_files("arm64"));
        let matches = Session::install_matcher(root, deadline);
        let mut repack = serde_json::to_value(&new).unwrap();
        repack["skydive"] = serde_json::json!("different");
        let repack = serde_json::from_value(repack).unwrap();
        assert_eq!(matching_receipt(Some(repack), new.clone(), &matches), new);
        assert_eq!(matching_receipt(new.clone(), old.clone(), &matches), new);
        assert_eq!(matching_receipt(old.clone(), new.clone(), &matches), new);
        assert_eq!(matching_receipt(None, old, &matches), None);
        assert_eq!(
            matching_receipt(
                new.clone(),
                None,
                Session::install_matcher(root, Instant::now())
            ),
            None
        );
        std::fs::write(root.join("app/resources/skydive/Skydive.exe"), b"changed").unwrap();
        assert_eq!(matching_receipt(new, None, matches), None);
    }
}
