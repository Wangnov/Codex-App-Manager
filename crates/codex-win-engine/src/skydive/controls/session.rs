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
    skydive::{launch, payload},
    sys, EngineError, InstalledWindowsCodex, LaunchOptions,
};

// app.asar, webview.asar and the desktop executable are not independently
// signed. Only enable this experimental UI contract on the tested payload.
const DESKTOP: &str = "213e9f9d4ed7aef6be06b202e2744950180b738fc3e5d5f1f0e463c344fbc008";
const APP: &str = "989c8e9108b1cc6c60e794d6ab3269371a77a18e3cd2de274294219b9e2b3475";
const WEBVIEW: &str = "8e54adc3b708eadda820e26873107b793e1c56575cd3cf5752722a67459699f0";
const SKYDIVE: &str = "889a934f2d68cb5109c9bd70bc2dc812cd0b8c76342bd1e9e2c909fa94f7366a";

enum PinError {
    Unavailable,
    Mismatch,
}

fn verified(path: &Path, expected: &str) -> Result<File, PinError> {
    let file = launch::lock_binary(path).map_err(|_| PinError::Unavailable)?;
    if crate::download::sha256_file(path).map_err(|_| PinError::Unavailable)? != expected {
        return Err(PinError::Mismatch);
    }
    Ok(file)
}

fn pin_desktop(exe: &Path, skydive: &Path) -> Result<Vec<File>, PinError> {
    let resources = exe.parent().ok_or(PinError::Mismatch)?.join("resources");
    let mut held = launch::hold_directories(skydive.parent().ok_or(PinError::Mismatch)?, false)
        .map_err(|_| PinError::Unavailable)?;
    for (path, digest) in [
        (exe.to_owned(), DESKTOP),
        (resources.join("app.asar"), APP),
        (resources.join("webview.asar"), WEBVIEW),
        (skydive.to_owned(), SKYDIVE),
    ] {
        held.push(verified(&path, digest)?);
    }
    Ok(held)
}

pub enum Activation {
    Connected(Session),
    Existing,
    Unavailable,
}

pub struct Session {
    host: u32,
    connected: Arc<AtomicBool>,
    status: Arc<Mutex<Snapshot>>,
    actions: mpsc::Receiver<Request>,
    skydive: PathBuf,
}

const BUTTON_WAIT: Duration = Duration::from_secs(45);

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
            INSTALL_TIMEOUT + PORTABLE_STARTUP_WINDOW + 2 * DEFAULT_PROBE_TIMEOUT + BUTTON_WAIT,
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

    pub fn supported(app: &InstalledWindowsCodex, arguments: &str) -> bool {
        if app.source != "portable" {
            return false;
        }
        let arch = app.arch.as_deref().or_else(|| {
            let exe = crate::portable::installed_app_exe(Path::new(&app.path))?;
            super::x64_image(File::open(exe).ok()?).then_some("x64")
        });
        supported_payload(&app.version, arch, arguments)
    }

    pub fn standard_user() -> bool {
        // SAFETY: only reads the current token.
        !unsafe { IsUserAnAdmin() }.as_bool()
    }

    pub fn supports_update(version: &str, architecture: &str, arguments: &str) -> bool {
        supported_payload(version, Some(architecture), arguments) && Self::standard_user()
    }

    /// Must be called in the dedicated, single-threaded Manager launcher.
    /// Signature checks and the operation lock for Skydive itself are kept
    /// in the ordinary Manager action, and only run on a real button press.
    pub fn launch(
        app: &InstalledWindowsCodex,
        options: LaunchOptions<'_>,
    ) -> Result<Activation, EngineError> {
        let unsupported = || {
            EngineError::Io("Skydive button integration requires the supported portable build, a standard user and no other debugging flags".into())
        };
        if !Self::supported(app, options.additional_arguments) || !Self::standard_user() {
            return Err(unsupported());
        }
        sys::validate_launch_arguments(options.additional_arguments)?;
        let environment = sys::parse_launch_environment(options.additional_environment)?;
        let root = Path::new(&app.path);
        let files = payload(root).ok_or_else(unsupported)?;
        // This pinned desktop served /json/version and the same app target
        // over the theme port while our pipe was live. Recheck both when
        // adding a build, see docs/investigations/portable-skydive-button.md.
        let (ready, session) = mpsc::sync_channel(1);
        let mut prepared = None;
        let mut locks = Vec::new();
        let mut child = sys::launch_portable(
            app,
            options,
            environment,
            Self::launch_pending,
            |command| {
                // The transport adds flags only after every handle is ready.
                // On a transient setup error, use the untouched command once.
                // A known digest mismatch must still stop the launch.
                let transport = match pin_desktop(Path::new(command.get_program()), &files.skydive) {
                    Ok(held) => {
                        locks = held;
                        Pipes::prepare(command).ok()
                    }
                    Err(PinError::Unavailable) => None,
                    Err(PinError::Mismatch) => return Err(EngineError::Io("Portable Codex files do not match the verified Skydive build. Reinstall the official package.".into())),
                };
                prepared = Some(transport.is_some());
                Ok(move |child: &Child| {
                    let Some((pipes, inherited)) = transport else {
                        return;
                    };
                    drop(inherited);
                    if desktop::unpackaged(child.as_raw_handle()) {
                        if let Ok(handle) = child.as_handle().try_clone_to_owned() {
                            Self::connect(child.id(), handle, pipes, files.skydive, ready);
                        }
                    }
                })
            },
        )?;
        if prepared == Some(false) {
            return Ok(Activation::Unavailable);
        }
        if child.is_none() || prepared.is_none() {
            // Warm activation or upstream self-relaunch. Never adopt a
            // pre-existing process or transfer its session to this helper.
            return Ok(Activation::Existing);
        }
        // Startup checks succeeded. A transport failure must not cause
        // another desktop launch, particularly with an active theme.
        // Browser.getVersion can succeed well before the main window or
        // even when this account has no launcher. Await a real button.
        Ok(match session.recv_timeout(BUTTON_WAIT) {
            Ok(active) if active.connected.load(Ordering::Acquire) => Activation::Connected(active),
            _ if child
                .as_mut()
                .is_some_and(|app| matches!(app.try_wait(), Ok(Some(_)))) =>
            {
                Activation::Existing
            }
            _ => Activation::Unavailable,
        })
    }

    // Bind while the window is starting. An early click can be queued but
    // cannot launch anything until the startup checks and acknowledgement.
    fn connect(
        pid: u32,
        handle: OwnedHandle,
        pipes: Pipes,
        skydive: PathBuf,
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
            let mut view = None;
            let mut shown = Snapshot::default();
            while desktop::running(&handle) {
                let displayed = *render.lock().unwrap();
                let Some(request) = client.poll(&mut view, displayed.state) else {
                    break;
                };
                if view.as_ref().is_some_and(|page| page.bound()) {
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
                let interval = match &view {
                    Some(_) => 120,
                    None if began.elapsed() < Duration::from_secs(12) => 45,
                    None => 350,
                };
                thread::sleep(Duration::from_millis(interval));
            }
            live.store(false, Ordering::Release);
        });
    }

    pub fn run(self, start: impl Fn(&dyn Fn() -> bool) -> bool) {
        desktop::run(
            self.host,
            &self.skydive,
            &self.status,
            self.actions,
            |focused| start(&|| self.connected.load(Ordering::Acquire) && focused()),
        );
    }
}

pub(super) fn verified_skydive(path: &Path) -> bool {
    verified(path, SKYDIVE).is_ok()
}
