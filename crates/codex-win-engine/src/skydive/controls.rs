//! Original button controls for a Manager-launched, unpackaged desktop session.
//! A dedicated Manager process owns the two anonymous pipes for this launch.
//! It never attaches to a debugger port or accepts programs, URLs or scripts.
#[cfg(windows)]
mod desktop;
#[cfg(windows)]
mod pipe;
#[cfg(windows)]
mod session;

#[cfg(windows)]
pub use session::{Activation, Session, SkydiveTarget};

// The reply pipe stays open while the desktop runs. A descendant can also
// inherit it. Neither EOF nor a blocking read is a reliable startup deadline.
fn read_ack(
    mut pipe: impl crate::process::CapturePipe,
    mut exited: impl FnMut() -> std::io::Result<bool>,
    timeout: std::time::Duration,
) -> std::io::Result<Vec<u8>> {
    use std::{io::ErrorKind, time::Instant};
    crate::process::prepare_pipe(&pipe)?;
    let deadline = Instant::now() + timeout;
    let mut bytes = [0; 8192];
    let mut used = 0;
    loop {
        // Drain the final frame even for a warm activation that already exited.
        let done = exited()?;
        match crate::process::read_available(&mut pipe, &mut bytes[used..]) {
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                used += n;
                if bytes[..used].contains(&b'\n') {
                    return Ok(bytes[..used].to_vec());
                }
                if used == bytes.len() {
                    return Err(ErrorKind::InvalidData.into());
                }
            }
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                if done {
                    return Err(ErrorKind::UnexpectedEof.into());
                }
                if Instant::now() >= deadline {
                    return Err(ErrorKind::TimedOut.into());
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            Err(err) => return Err(err),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum State {
    #[default]
    Closed,
    Visible,
    Working(u64),
    Pending,
    Failed,
    Draft,
}

impl State {
    fn label(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Visible => "visible",
            Self::Working(_) => "working",
            Self::Pending => "pending",
            Self::Failed => "failed",
            Self::Draft => "draft",
        }
    }

    // An action is tied to what the user saw, and must still be valid when
    // the desktop thread consumes it. A stale Hide must never start a task.
    fn action(self, request: &str) -> Option<Action> {
        match (self, request) {
            (Self::Closed | Self::Failed, "open") => Some(Action::Open),
            // A paste can reach WinUI before the next button heartbeat.
            // A stale Hide may refocus that draft, never hide it.
            (Self::Draft, "open" | "hide") | (Self::Visible, "open") => Some(Action::Resume),
            // Between WinUI controls the app can look closed for one
            // heartbeat. Hide rechecks the live panel and never launches.
            (Self::Visible | Self::Closed, "hide") => Some(Action::Hide),
            (Self::Working(task), "stop") => Some(Action::Stop(task)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Action {
    Open,
    Resume,
    Hide,
    Stop(u64),
}

// Only Open may create a process. Other clicks must still refer to the
// instance shown at click time, even if a PID was subsequently reused.
#[derive(Clone, Copy, Default, Eq, PartialEq)]
struct Snapshot {
    state: State,
    instance: Option<u64>,
}

#[derive(Clone, Copy)]
struct Request {
    action: Action,
    instance: Option<u64>,
}

impl Snapshot {
    fn request(self, shown: Self, name: &str) -> Option<Request> {
        let action = self.state.action(name)?;
        // The page encodes both "open" and "return to draft" as open.
        // Losing the draft between heartbeats must not start another app.
        if action == Action::Open && shown.state.action(name) != Some(Action::Open) {
            return None;
        }
        if matches!(action, Action::Stop(_)) && self != shown {
            return None;
        }
        let request = Request {
            action,
            instance: shown.instance,
        };
        request.for_instance(self.instance)?;
        Some(request)
    }
}

impl Request {
    fn for_instance(self, instance: Option<u64>) -> Option<Action> {
        (self.action == Action::Open || (self.instance.is_some() && self.instance == instance))
            .then_some(self.action)
    }
}

fn next_generation() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

// WinUI can briefly omit SavedDraft while moving focus. Missing controls
// or a failed observation break the sequence.
#[derive(Default)]
struct EmptyFold(bool);

impl EmptyFold {
    fn confirmed(&mut self, empty: bool) -> bool {
        let previous = std::mem::replace(&mut self.0, empty);
        previous && empty
    }
}

// WinUI folds its editor into "Control computer" as soon as Codex
// takes focus. Losing the edit control doesn't mean the draft was cleared.
#[derive(Default)]
struct Editor {
    // An already running Skydive can outlive the helper. Until we see
    // its editor, a folded panel is not proof that it is empty.
    draft: Option<bool>,
    empty_fold: EmptyFold,
    // Each observed run belongs to one verified process. A new process
    // or a later task cannot consume an earlier Stop request.
    task: Option<u64>,
}

impl Editor {
    fn observe(&mut self, working: bool, edit: Option<bool>, collapsed: bool) -> State {
        let empty_fold = !working && edit.is_none() && collapsed;
        if self.empty_fold.confirmed(empty_fold) && self.draft == Some(true) {
            self.draft = Some(false);
        }
        if working {
            self.draft = Some(false);
            let task = self.task.get_or_insert_with(next_generation);
            return State::Working(*task);
        }
        self.task = None;
        if let Some(has_text) = edit {
            self.draft = Some(has_text);
        } else if !collapsed {
            return State::Closed;
        }
        match self.draft {
            Some(true) => State::Draft,
            Some(false) => State::Visible,
            None => State::Closed,
        }
    }
}

fn app_page(url: &str) -> bool {
    let page = url.split('#').next().unwrap_or_default();
    let (path, query) = page.split_once('?').unwrap_or((page, ""));
    matches!(path, "app://-/" | "app://-/index.html")
        && !query.split('&').any(|pair| {
            let Some((key, value)) = pair.split_once('=') else {
                return false;
            };
            match key {
                "window" => value != "main",
                "initialRoute" => {
                    let route = value.to_ascii_lowercase().replace("%2f", "/");
                    ["/avatar-overlay", "/quick-chat", "/settings"]
                        .iter()
                        .any(|aux| route.starts_with(aux))
                }
                _ => false,
            }
        })
}

fn supported_payload(arch: Option<&str>, arguments: &str) -> bool {
    arch.is_some_and(|arch| arch.eq_ignore_ascii_case("x64") || arch.eq_ignore_ascii_case("arm64"))
        && compatible_arguments(arguments)
}

// Some adopted installs have only app.asar version metadata. Check the
// COFF machine type when no package architecture is available.
fn image_architecture(mut exe: impl std::io::Read + std::io::Seek) -> Option<&'static str> {
    let mut dos = [0u8; 64];
    exe.read_exact(&mut dos).ok()?;
    let offset = u32::from_le_bytes(dos[60..64].try_into().unwrap());
    if &dos[..2] != b"MZ" || !(64..=1024 * 1024).contains(&offset) {
        return None;
    }
    exe.seek(std::io::SeekFrom::Start(offset.into())).ok()?;
    let mut header = [0u8; 6];
    exe.read_exact(&mut header).ok()?;
    if &header[..4] != b"PE\0\0" {
        return None;
    }
    match u16::from_le_bytes([header[4], header[5]]) {
        0x8664 => Some("x64"),
        0xaa64 => Some("arm64"),
        _ => None,
    }
}

fn compatible_arguments(arguments: &str) -> bool {
    !arguments
        .replace('"', "")
        .to_ascii_lowercase()
        .contains("remote-debugging")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fold_needs_two_consecutive_empty_observations() {
        let mut fold = EmptyFold::default();
        assert!(!fold.confirmed(true));
        assert!(!fold.confirmed(false));
        assert!(!fold.confirmed(true));
        assert!(fold.confirmed(true));
        assert!(!fold.confirmed(false));
    }

    #[test]
    fn launcher_reply_is_bounded_even_with_an_open_writer() {
        use std::{
            io::{self, ErrorKind, Write},
            time::Duration,
        };
        let (rx, mut tx) = io::pipe().unwrap();
        tx.write_all(b"{").unwrap();
        assert_eq!(
            read_ack(rx, || Ok(false), Duration::ZERO)
                .unwrap_err()
                .kind(),
            ErrorKind::TimedOut
        );
        let (rx, _held) = io::pipe().unwrap();
        assert_eq!(
            read_ack(rx, || Ok(true), Duration::from_secs(10))
                .unwrap_err()
                .kind(),
            ErrorKind::UnexpectedEof
        );
        let (rx, mut tx) = io::pipe().unwrap();
        tx.write_all(b"{}\n").unwrap();
        assert_eq!(read_ack(rx, || Ok(true), Duration::ZERO).unwrap(), b"{}\n");
    }

    #[test]
    fn queued_clicks_cannot_transfer_to_a_replacement_panel() {
        for (state, name) in [
            (State::Visible, "hide"),
            (State::Draft, "open"),
            (State::Working(9), "stop"),
        ] {
            let previous = Snapshot {
                state,
                instance: Some(1),
            };
            let next = Snapshot {
                state,
                instance: Some(2),
            };
            assert!(next.request(previous, name).is_none());
            for state in [State::Closed, State::Failed] {
                let gone = Snapshot {
                    state,
                    instance: None,
                };
                assert!(gone.request(previous, name).is_none());
            }
            let queued = previous.request(previous, name).unwrap();
            assert!(queued.for_instance(next.instance).is_none());
            assert!(queued.for_instance(None).is_none());
            assert_eq!(queued.for_instance(previous.instance), state.action(name));
        }
        let idle = Snapshot::default();
        assert_eq!(
            idle.request(idle, "open").unwrap().for_instance(None),
            Some(Action::Open)
        );
        assert!(idle.request(idle, "hide").is_none());
    }

    #[test]
    fn a_collapsed_draft_returns_to_the_same_editor() {
        let mut editor = Editor::default();
        assert_eq!(editor.observe(false, Some(true), false), State::Draft);
        assert_eq!(editor.observe(false, None, false), State::Closed);
        let folded = editor.observe(false, None, true);
        assert_eq!(folded.action("open"), Some(Action::Resume));
        assert_eq!(folded.action("hide"), Some(Action::Resume));
        assert_eq!(editor.observe(false, Some(false), false), State::Visible);
        assert_eq!(editor.observe(false, None, true), State::Visible);
        assert_eq!(editor.observe(false, Some(true), false), State::Draft);
        assert!(matches!(
            editor.observe(true, None, false),
            State::Working(_)
        ));
        assert_eq!(editor.observe(false, None, true), State::Visible);
    }

    #[test]
    fn rapid_clear_and_blur_forget_the_draft_after_the_fold_settles() {
        let mut editor = Editor::default();
        assert_eq!(editor.observe(false, Some(true), false), State::Draft);
        assert_eq!(editor.observe(false, None, true), State::Draft);
        assert_eq!(editor.observe(false, Some(true), true), State::Draft);
        assert_eq!(editor.observe(false, None, true), State::Draft);
        assert_eq!(editor.observe(false, None, true), State::Visible);
        assert_eq!(
            editor.observe(false, None, true).action("hide"),
            Some(Action::Hide)
        );
    }

    #[test]
    fn reattached_editor_offers_open_until_its_state_is_known() {
        for has_text in [true, false] {
            let mut editor = Editor::default();
            let folded = editor.observe(false, None, true);
            assert_ne!(folded, State::Visible);
            assert_eq!(folded.action("open"), Some(Action::Open));
            editor.observe(false, Some(has_text), false);
            let confirmed = editor.observe(false, None, true);
            assert_eq!(confirmed.action("hide") == Some(Action::Hide), !has_text);
            assert_eq!(confirmed == State::Draft, has_text);
            assert_eq!(confirmed.action("open"), Some(Action::Resume));
        }
    }

    #[test]
    fn stop_expires_with_the_observed_task_and_process() {
        let mut first = Editor::default();
        let mut other = Editor::default();
        let shown = first.observe(true, None, false);
        let request = shown.action("stop").unwrap();
        assert_eq!(
            first.observe(true, None, false).action("stop"),
            Some(request)
        );
        assert_ne!(
            other.observe(true, None, false).action("stop"),
            Some(request)
        );
        first.observe(false, None, false);
        assert_ne!(
            first.observe(true, None, false).action("stop"),
            Some(request)
        );
    }

    #[test]
    fn no_cross_state_actions() {
        use State::*;
        for state in [Closed, Visible, Working(1), Pending, Failed, Draft] {
            assert!(!state.label().is_empty());
            assert_eq!(state.action("stop").is_some(), matches!(state, Working(_)));
            assert_eq!(
                state.action("hide") == Some(Action::Hide),
                matches!(state, Visible | Closed)
            );
            if !matches!(state, Visible | Closed | Draft) {
                assert_eq!(state.action("hide"), None);
            }
            assert_eq!(
                state.action("open").is_some(),
                matches!(state, Closed | Failed | Draft | Visible)
            );
            for request in ["", "stop now", "OPEN", "open\0", "run", "close"] {
                assert_eq!(state.action(request), None);
            }
        }
    }

    #[test]
    fn eligibility_depends_on_platform_and_transport_not_release_number() {
        for arch in ["x64", "X64", "arm64", "ARM64", "Arm64"] {
            assert!(supported_payload(Some(arch), ""));
            assert!(supported_payload(
                Some(arch),
                "--proxy-server=127.0.0.1:8888"
            ));
            assert!(!supported_payload(
                Some(arch),
                "--remote-debugging-port=9222"
            ));
        }
        assert!(!supported_payload(None, ""));
        assert!(!supported_payload(Some("x86"), ""));
        assert!(!supported_payload(Some("arm64ec"), ""));
    }

    #[test]
    fn manifestless_installs_need_a_supported_executable() {
        use std::io::Cursor;
        let mut image = [0u8; 70];
        image[..2].copy_from_slice(b"MZ");
        image[60] = 64;
        image[64..].copy_from_slice(b"PE\0\0\x64\x86");
        assert_eq!(image_architecture(Cursor::new(image)), Some("x64"));
        image[68..].copy_from_slice(&0xaa64u16.to_le_bytes());
        assert_eq!(image_architecture(Cursor::new(image)), Some("arm64"));
        image[68..].copy_from_slice(&0x014cu16.to_le_bytes());
        assert_eq!(image_architecture(Cursor::new(image)), None);
        assert_eq!(image_architecture(Cursor::new(&image[..67])), None);
        image[60..64].fill(255);
        assert_eq!(image_architecture(Cursor::new(image)), None);
    }

    #[test]
    fn allow_only_the_desktop_entry_and_private_transport() {
        assert!(app_page("app://-/index.html?window=main#home"));
        assert!(app_page("app://-/"));
        for url in [
            "app://-/browser",
            "app://-/index.html/x",
            "app://-/index.html?initialRoute=%2Favatar-overlay",
            "app://-/index.html?flag=1&initialRoute=%2fquick-chat",
            "app://-/index.html?initialRoute=/settings/general",
            "app://-/index.html?window=mini",
            "file:///index.html",
            "app://-@elsewhere/index.html",
            "https://example.org/?app://-/index.html",
        ] {
            assert!(!app_page(url));
        }
        assert!(compatible_arguments("--proxy-server=127.0.0.1:1234"));
        for arg in [
            "--remote-debugging-port=1234",
            "--REMOTE-debugging-PIPE",
            "--remote-\"debugging\"-io-pipes=12,13",
        ] {
            assert!(!compatible_arguments(arg));
        }
    }
}
