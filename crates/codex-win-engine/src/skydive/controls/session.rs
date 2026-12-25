use std::{
    fs::File,
    os::windows::io::{AsHandle, AsRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    process::Child,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use windows::Win32::UI::Shell::IsUserAnAdmin;

use super::{desktop, pipe::Pipes, supported_payload, Request, Snapshot, State};
use crate::{
    skydive::{launch, payload, ButtonFiles, LaunchError},
    sys, EngineError, InstalledWindowsCodex, LaunchOptions,
};

/// Bound to this desktop's package for the entire session, even if the
/// Manager subsequently records another build at the same path.
pub struct SkydiveTarget {
    pub(super) path: PathBuf,
    digest: String,
}

impl SkydiveTarget {
    pub(super) fn verified(&self) -> bool {
        verified(&self.path, &self.digest).is_ok()
    }

    pub fn start(
        &self,
        root: &Path,
        home: Option<PathBuf>,
        environment: &str,
        active: &dyn Fn() -> bool,
    ) -> Result<(), LaunchError> {
        launch::start_checked(root, home, environment, active, active, |path| {
            path == self.path && self.verified()
        })
    }
}

enum PinError {
    Unavailable,
    Mismatch,
}

fn verified(path: &Path, expected: &str) -> Result<File, PinError> {
    let file = launch::lock_binary(path).map_err(|_| PinError::Unavailable)?;
    if crate::download::sha256_reader(&file).map_err(|_| PinError::Unavailable)? != expected {
        return Err(PinError::Mismatch);
    }
    Ok(file)
}

fn desktop_files<'a>(
    exe: &Path,
    skydive: &Path,
    pins: &'a ButtonFiles,
) -> Result<[(PathBuf, &'a str); 4], PinError> {
    let resources = exe.parent().ok_or(PinError::Mismatch)?.join("resources");
    Ok([
        (exe.to_owned(), &pins.desktop),
        (resources.join("app.asar"), &pins.app),
        (resources.join("webview.asar"), &pins.webview),
        (skydive.to_owned(), &pins.skydive),
    ])
}

fn pin_desktop(exe: &Path, skydive: &Path, pins: &ButtonFiles) -> Result<Vec<File>, PinError> {
    let mut held = launch::hold_directories(skydive.parent().ok_or(PinError::Mismatch)?, false)
        .map_err(|_| PinError::Unavailable)?;
    for (path, digest) in desktop_files(exe, skydive, pins)? {
        held.push(verified(&path, digest)?);
    }
    Ok(held)
}

/// Desktop startup is acknowledged before waiting for the optional button.
/// Keep the verified files locked during startup. A login or network retry
/// can delay the first button far beyond the initial file-lock window.
pub struct Activation {
    ready: mpsc::Receiver<Session>,
    locks: Vec<File>,
    exe: PathBuf,
    pins: ButtonFiles,
}

impl Activation {
    fn wait(self, lock_window: Duration) -> Option<Session> {
        let initial = self.ready.recv_timeout(lock_window);
        drop(self.locks);
        match initial {
            Ok(session) => Some(session),
            Err(mpsc::RecvTimeoutError::Disconnected) => None,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // The sender belongs solely to this child's pipe loop. It
                // closes on exit or disconnect. Re-check all four pins before
                // accepting even a queued click after releasing the locks.
                let session = self.ready.recv().ok()?;
                pin_desktop(&self.exe, &session.skydive.path, &self.pins).ok()?;
                Some(session)
            }
        }
    }

    pub fn run(self, start: impl Fn(&SkydiveTarget, &dyn Fn() -> bool) -> bool) {
        let Some(session) = self.wait(STARTUP_LOCK_WINDOW) else {
            return;
        };
        if session.connected.load(Ordering::Acquire) {
            session.run(start);
        }
    }
}

pub struct Session {
    host: u32,
    connected: Arc<AtomicBool>,
    status: Arc<Mutex<Snapshot>>,
    actions: mpsc::Receiver<Request>,
    skydive: SkydiveTarget,
}

const STARTUP_LOCK_WINDOW: Duration = Duration::from_secs(45);

impl Session {
    /// Keep the request writer open while waiting. Closing it cancels any
    /// launch still in preflight, without killing a live desktop or interrupting
    /// a bounded Windows metadata repair in the middle of its cleanup.
    pub fn wait_for_startup(helper: &mut Child) -> std::io::Result<Vec<u8>> {
        use crate::process::{DEFAULT_PROBE_TIMEOUT, INSTALL_TIMEOUT, PORTABLE_STARTUP_WINDOW};
        let reply = helper.stdout.take().ok_or(std::io::ErrorKind::BrokenPipe)?;
        super::read_ack(
            reply,
            || helper.try_wait().map(|status| status.is_some()),
            INSTALL_TIMEOUT + PORTABLE_STARTUP_WINDOW + 2 * DEFAULT_PROBE_TIMEOUT,
        )
    }

    fn launch_pending() -> bool {
        // The complete request was consumed before launch. With no more data
        // expected, WouldBlock uniquely identifies a still-open parent pipe.
        matches!(crate::process::read_available(&mut std::io::stdin(), &mut [0]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
    }

    /// Only the GUI or shortcut launcher can ask for the theme's loopback
    /// port. Their private stdin pipe was created by this same executable.
    pub fn launched_by_manager() -> bool {
        use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
        let input = std::io::stdin();
        let mut pid = 0;
        // SAFETY: a borrowed handle and a writable DWORD, no input read.
        (unsafe { GetNamedPipeServerProcessId(input.as_raw_handle(), &mut pid) != 0 })
            && std::env::current_exe().is_ok_and(|exe| desktop::process_at(pid, &exe).is_some())
    }

    /// Use the package's architecture, never the host's. An ARM64 host can
    /// run either payload. Older adopted folders may have no manifest.
    pub fn architecture(app: &InstalledWindowsCodex) -> Option<&str> {
        if app.source != "portable" {
            return None;
        }
        app.arch.as_deref().or_else(|| {
            let root = Path::new(&app.path);
            payload(root)?;
            let exe = crate::portable::installed_app_exe(root)?;
            super::image_architecture(File::open(exe).ok()?)
        })
    }

    pub fn supported(app: &InstalledWindowsCodex, arguments: &str) -> bool {
        supported_payload(Self::architecture(app), arguments)
    }

    /// A cheap change detector for receipt migration and status, never a
    /// substitute for the locked digest checks in launch(). Replacing files
    /// can preserve their sizes and write times, so include Windows file IDs.
    pub fn install_stamp(root: &Path, files: &ButtonFiles) -> Option<[[u64; 5]; 4]> {
        use windows::Win32::{
            Foundation::HANDLE,
            Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION},
        };
        let exe = crate::portable::installed_app_exe(root)?;
        let paths = desktop_files(&exe, &payload(root)?.skydive, files).ok()?;
        let mut stamp = [[0; 5]; 4];
        let join = |hi: u32, lo: u32| ((hi as u64) << 32) | lo as u64;
        for (item, (path, _)) in stamp.iter_mut().zip(paths) {
            if !crate::skydive::plain(&path, false) {
                return None;
            }
            let file = File::open(path).ok()?;
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            // SAFETY: the handle stays open and info is a writable output buffer.
            unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.ok()?;
            *item = [
                info.dwVolumeSerialNumber as u64,
                join(info.nFileIndexHigh, info.nFileIndexLow),
                join(info.nFileSizeHigh, info.nFileSizeLow),
                join(
                    info.ftCreationTime.dwHighDateTime,
                    info.ftCreationTime.dwLowDateTime,
                ),
                join(
                    info.ftLastWriteTime.dwHighDateTime,
                    info.ftLastWriteTime.dwLowDateTime,
                ),
            ];
        }
        Some(stamp)
    }

    /// An older Manager may have left a signed download in its cache.
    /// Never associate it with an existing installation by filename alone.
    pub fn matches_install(root: &Path, pins: &ButtonFiles, deadline: Instant) -> bool {
        Self::install_matcher(root, deadline)(pins)
    }

    /// Compare several trusted sources in one recovery window. A stale
    /// receipt can differ only in the last file. Read each file at most
    /// once, and never return the computed digests as a source of trust.
    pub fn install_matcher(root: &Path, deadline: Instant) -> impl Fn(&ButtonFiles) -> bool + '_ {
        use std::cell::OnceCell;
        let stamp = OnceCell::new();
        let digests: [OnceCell<Option<String>>; 4] = Default::default();
        move |pins| {
            if Instant::now() >= deadline {
                return false;
            }
            let Some(before) = Self::install_stamp(root, pins) else {
                return false;
            };
            if *stamp.get_or_init(|| before) != before {
                return false;
            }
            let Some(exe) = crate::portable::installed_app_exe(root) else {
                return false;
            };
            let Some(files) = payload(root) else {
                return false;
            };
            let Ok(paths) = desktop_files(&exe, &files.skydive, pins) else {
                return false;
            };
            // This is a read-only migration probe. Use normal delete sharing so
            // a slow disk cannot block an update after the caller has moved on.
            // The actual launch always reopens and verifies under exclusive pins.
            paths
                .into_iter()
                .zip(&digests)
                .all(|((path, digest), cached)| {
                    Instant::now() < deadline
                        && crate::skydive::plain(&path, false)
                        && cached
                            .get_or_init(|| {
                                File::open(path)
                                    .and_then(|file| {
                                        crate::download::sha256_reader_until(file, Some(deadline))
                                    })
                                    .ok()
                            })
                            .as_deref()
                            == Some(digest)
                })
                && Self::install_stamp(root, pins) == Some(before)
        }
    }

    pub fn standard_user() -> bool {
        // SAFETY: only reads the current token.
        !unsafe { IsUserAnAdmin() }.as_bool()
    }

    pub fn supports_update(root: &Path, architecture: &str, arguments: &str) -> bool {
        // The new payload is not in place yet. Check the same drive and
        // parent directories that will gate the post-install launch.
        supported_payload(Some(architecture), arguments)
            && Self::standard_user()
            && launch::local(root)
    }

    /// Must be called in the dedicated, single-threaded Manager launcher.
    /// Signature checks and the operation lock for Skydive itself are kept
    /// in the ordinary Manager action, and only run on a real button press.
    pub fn launch(
        app: &InstalledWindowsCodex,
        options: LaunchOptions<'_>,
        pins: Option<ButtonFiles>,
    ) -> Result<Option<Activation>, EngineError> {
        let unsupported = || {
            EngineError::Io("Skydive button integration requires the supported portable build, a standard user and no other debugging flags".into())
        };
        if !Self::supported(app, options.additional_arguments) || !Self::standard_user() {
            return Err(unsupported());
        }
        sys::validate_launch_arguments(options.additional_arguments)?;
        let environment = sys::parse_launch_environment(options.additional_environment)?;
        let Some(pins) = pins else {
            sys::launch_portable(app, options, environment, Self::launch_pending, |_| {
                Ok(|_: &Child| {})
            })?;
            return Ok(None);
        };
        let root = Path::new(&app.path);
        let files = payload(root).ok_or_else(unsupported)?;
        let (ready, session) = mpsc::sync_channel(1);
        let mut prepared = None;
        let mut locks = Vec::new();
        let digest = pins.skydive.clone();
        let child = sys::launch_portable(
            app,
            options,
            environment,
            Self::launch_pending,
            |command| {
                // The transport adds flags only after every handle is ready.
                // On a transient setup error, use the untouched command once.
                // A known digest mismatch must still stop the launch.
                let transport = match pin_desktop(Path::new(command.get_program()), &files.skydive, &pins) {
                    Ok(held) => {
                        locks = held;
                        Pipes::prepare(command).ok()
                    }
                    Err(PinError::Unavailable) => None,
                    Err(PinError::Mismatch) => return Err(EngineError::Io("Portable Codex files do not match the verified Skydive build. Reinstall the official package.".into())),
                };
                prepared = transport
                    .as_ref()
                    .map(|_| PathBuf::from(command.get_program()));
                Ok(move |child: &Child| {
                    let Some((pipes, inherited)) = transport else {
                        return;
                    };
                    drop(inherited);
                    if desktop::unpackaged(child.as_raw_handle()) {
                        if let Ok(handle) = child.as_handle().try_clone_to_owned() {
                            let target = SkydiveTarget {
                                path: files.skydive,
                                digest,
                            };
                            Self::connect(child.id(), handle, pipes, target, ready);
                        }
                    }
                })
            },
        )?;
        // A warm activation or upstream self-relaunch cannot transfer an
        // existing desktop to this helper. Never launch a second copy.
        Ok(prepared.filter(|_| child.is_some()).map(|exe| Activation {
            ready: session,
            locks,
            exe,
            pins,
        }))
    }

    // Bind while the window is starting. An early click can be queued but
    // cannot launch anything until the startup checks and acknowledgement.
    fn connect(
        pid: u32,
        handle: OwnedHandle,
        pipes: Pipes,
        skydive: SkydiveTarget,
        ready: mpsc::SyncSender<Self>,
    ) {
        thread::spawn(move || {
            let mut client = pipes.connect();
            if !client.ready() {
                return;
            }
            let (tx, actions) = mpsc::sync_channel(1);
            let render = Arc::new(Mutex::new(Snapshot::default()));
            let live = Arc::new(AtomicBool::new(true));
            let session = Self {
                host: pid,
                connected: Arc::clone(&live),
                status: Arc::clone(&render),
                actions,
                skydive,
            };
            let mut waiting = Some((ready, session));
            let began = Instant::now();
            let mut last_bound = began;
            let mut view = None;
            let mut shown = Snapshot::default();
            while desktop::running(&handle) {
                let displayed = *render.lock().unwrap();
                let was_attached = view.is_some();
                let Some(request) = client.poll(&mut view, displayed.state) else {
                    break;
                };
                if view.as_ref().is_some_and(|page| page.bound()) {
                    last_bound = Instant::now();
                    if let Some((sender, session)) = waiting.take() {
                        if sender.send(session).is_err() {
                            break;
                        }
                    }
                }
                if !request.is_empty() && desktop::foreground() == pid {
                    let mut state = render.lock().unwrap();
                    // A click was made against the previous heartbeat. A newer
                    // task may have appeared before this request was read.
                    if let Some(action) = state.request(shown, &request) {
                        state.state = State::Pending;
                        if tx.try_send(action).is_err() {
                            break;
                        }
                    }
                }
                shown = displayed;
                if was_attached && view.is_none() {
                    // Try the next eligible page immediately after detach.
                    continue;
                }
                let interval = match &view {
                    _ if last_bound.elapsed() >= STARTUP_LOCK_WINDOW => 800,
                    Some(_) => 120,
                    None if began.elapsed() < Duration::from_secs(12) => 45,
                    None => 350,
                };
                thread::sleep(Duration::from_millis(interval));
            }
            live.store(false, Ordering::Release);
        });
    }

    fn run(self, start: impl Fn(&SkydiveTarget, &dyn Fn() -> bool) -> bool) {
        desktop::run(
            self.host,
            &self.skydive,
            &self.status,
            self.actions,
            |focused| {
                start(&self.skydive, &|| {
                    self.connected.load(Ordering::Acquire) && focused()
                })
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn late_button_releases_startup_locks_and_rechecks_the_files() {
        let root = std::env::temp_dir().join(format!("late-button-{}", uuid::Uuid::new_v4()));
        let exe = root.join("ChatGPT.exe");
        let sky = root.join("resources/skydive/Skydive.exe");
        let asar = root.join("resources/app.asar");
        fs::create_dir_all(sky.parent().unwrap()).unwrap();
        for file in [&exe, &sky, &asar, &root.join("resources/webview.asar")] {
            fs::write(file, "original").unwrap();
        }
        let hash = crate::sha256_file(&exe).unwrap();
        for replacement in ["original", "changed"] {
            let pins = ButtonFiles {
                desktop: hash.clone(),
                skydive: hash.clone(),
                app: hash.clone(),
                webview: hash.clone(),
            };
            let (sender, ready) = mpsc::sync_channel(1);
            let activation = Activation {
                ready,
                locks: pin_desktop(&exe, &sky, &pins).ok().unwrap(),
                exe: exe.clone(),
                pins,
            };
            assert!(fs::write(&asar, "busy").is_err());
            let waiting = thread::spawn(move || activation.wait(Duration::ZERO).is_some());
            let until = Instant::now() + Duration::from_secs(5);
            while fs::write(&asar, replacement).is_err() {
                assert!(Instant::now() < until);
                thread::sleep(Duration::from_millis(10));
            }
            sender
                .send(Session {
                    host: 0,
                    connected: Arc::new(AtomicBool::new(true)),
                    status: Arc::new(Mutex::new(Snapshot::default())),
                    actions: mpsc::channel().1,
                    skydive: SkydiveTarget {
                        path: sky.clone(),
                        digest: hash.clone(),
                    },
                })
                .unwrap();
            assert_eq!(waiting.join().unwrap(), replacement == "original");
        }
        fs::remove_dir_all(root).unwrap();
    }
}
