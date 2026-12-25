//! Read only the standalone app's controls. Never simulate input, inspect a
//! draft's text, close a process, or use a generic "Stop" button.
use std::{
    ffi::OsString,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    sync::{
        mpsc::{Receiver, RecvTimeoutError},
        Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use windows::{
    core::Result as ComResult,
    Win32::{
        Foundation::HWND as Window,
        System::{
            Com::{
                CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
                COINIT_MULTITHREADED,
            },
            Variant::VARIANT,
        },
        UI::Accessibility::*,
    },
};
use windows_sys::Win32::{
    Foundation::{APPMODEL_ERROR_NO_PACKAGE, HANDLE, HWND, LPARAM, WAIT_TIMEOUT},
    Storage::Packaging::Appx::GetPackageFullName,
    System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    },
    UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetForegroundWindow, GetShellWindow, GetWindowThreadProcessId,
        IsIconic, IsWindowVisible, PostMessageW, SetForegroundWindow, SC_RESTORE, WM_SYSCOMMAND,
    },
};

use super::{Action, Editor, EmptyFold, Request, SkydiveTarget, Snapshot, State};

pub(super) fn unpackaged(handle: HANDLE) -> bool {
    // SAFETY: query only, with a live process handle and no output buffer.
    unsafe { GetPackageFullName(handle, &mut 0, std::ptr::null_mut()) == APPMODEL_ERROR_NO_PACKAGE }
}

pub(super) fn running(handle: &OwnedHandle) -> bool {
    // SAFETY: owned, synchronizable process handle.
    unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) == WAIT_TIMEOUT }
}

fn owner(hwnd: HWND) -> u32 {
    let mut pid = 0;
    // SAFETY: no ownership transfer, an invalid HWND leaves pid at zero.
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    pid
}

pub(super) fn foreground() -> u32 {
    // SAFETY: query the current desktop only.
    owner(unsafe { GetForegroundWindow() })
}

fn class(hwnd: HWND) -> String {
    let mut text = [0; 128];
    // SAFETY: fixed writable class-name buffer, no window title.
    let n = unsafe { GetClassNameW(hwnd, text.as_mut_ptr(), text.len() as i32) };
    String::from_utf16_lossy(&text[..n as usize])
}

fn changing_focus() -> bool {
    // SAFETY: both APIs return borrowed windows.
    let (front, shell) = unsafe { (GetForegroundWindow(), GetShellWindow()) };
    front.is_null()
        || (owner(front) == owner(shell)
            && matches!(
                class(front).as_str(),
                "Shell_TrayWnd" | "WorkerW" | "Progman"
            ))
}

struct Sky {
    pid: u32,
    instance: u64,
    handle: OwnedHandle,
    editor: Editor,
    stop: Option<IUIAutomationElement>,
}

pub(super) fn process_at(pid: u32, path: &Path) -> Option<OwnedHandle> {
    // SAFETY: obtain query/synchronize rights only and transfer the live
    // handle to exactly one owner. Keep it through the entire operation.
    let raw = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if raw.is_null() {
        return None;
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut buf = vec![0u16; 32768];
    let mut length = buf.len() as u32;
    // SAFETY: writable UTF-16 buffer of length 'length'.
    if unsafe { QueryFullProcessImageNameW(raw, 0, buf.as_mut_ptr(), &mut length) } == 0 {
        return None;
    }
    let name = OsString::from_wide(&buf[..length as usize]);
    crate::same_windows_path(Path::new(&name), path).then_some(handle)
}

impl Sky {
    fn check(pid: u32, target: &SkydiveTarget) -> Option<Self> {
        let handle = process_at(pid, &target.path)?;
        (unpackaged(handle.as_raw_handle()) && target.verified()).then_some(Self {
            pid,
            instance: super::next_generation(),
            handle,
            editor: Editor::default(),
            stop: None,
        })
    }

    fn live(&self) -> bool {
        running(&self.handle)
    }

    fn focused(&self, host: u32) -> bool {
        let current = foreground();
        self.live() && (current == host || current == self.pid)
    }
}

#[derive(Default)]
struct Windows {
    pid: Option<u32>,
    candidates: Vec<u32>,
    overlay: bool,
    taskbar: Option<HWND>,
    panels: Vec<HWND>,
}

impl Windows {
    fn for_pid(pid: Option<u32>) -> Self {
        unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> i32 {
            // SAFETY: EnumWindows is synchronous. 'data' is the Windows
            // value below, valid exclusively for this enumeration.
            let windows = unsafe { &mut *(data as *mut Windows) };
            let pid = owner(hwnd);
            if windows.pid.is_some_and(|p| p != pid) || unsafe { IsWindowVisible(hwnd) } == 0 {
                return 1;
            }
            let name = class(hwnd);
            let taskbar = name.starts_with("OpenAI.Skydive.Taskbar.");
            let overlay = name == "OpenAI.Skydive.Overlay";
            if windows.pid.is_none() {
                if (taskbar || overlay || name == "WinUIDesktopWin32WindowClass")
                    && !windows.candidates.contains(&pid)
                {
                    windows.candidates.push(pid);
                }
            } else if taskbar && unsafe { IsIconic(hwnd) } != 0 {
                windows.taskbar = Some(hwnd);
            } else if overlay {
                windows.overlay = true;
            } else if name == "WinUIDesktopWin32WindowClass" && unsafe { IsIconic(hwnd) } == 0 {
                windows.panels.push(hwnd);
            }
            1
        }
        let mut result = Self {
            pid,
            ..Self::default()
        };
        // SAFETY: see collect above. The callback never stores 'data'.
        unsafe { EnumWindows(Some(collect), &mut result as *mut Self as LPARAM) };
        result
    }

    fn toggle(&self, sky: &Sky, host: u32) -> bool {
        let Some(hwnd) = self.taskbar else {
            return false;
        };
        // SAFETY: restore only the verified app's own minimized taskbar
        // entry. Skydive implements its show/hide toggle on this action.
        sky.focused(host)
            && owner(hwnd) == sky.pid
            && unsafe {
                IsIconic(hwnd) != 0
                    && PostMessageW(hwnd, WM_SYSCOMMAND, SC_RESTORE as usize, 0) != 0
            }
    }
}

#[derive(Default)]
struct Panel {
    edit: Option<IUIAutomationElement>,
    open: Option<IUIAutomationElement>,
    stop: Option<IUIAutomationElement>,
    guide: Option<HWND>,
    draft: bool,
}

struct Desktop {
    automation: IUIAutomation,
    condition: IUIAutomationCondition,
}

impl Desktop {
    fn new() -> ComResult<Self> {
        // SAFETY: this dedicated thread owns an initialized MTA. The folded
        // editor exposes a stable AutomationId. Never query its text or name.
        unsafe {
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let kind = |id: UIA_CONTROLTYPE_ID| {
                automation.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(id.0))
            };
            let condition = automation.CreateOrCondition(
                &automation.CreateOrCondition(
                    &kind(UIA_ButtonControlTypeId)?,
                    &kind(UIA_EditControlTypeId)?,
                )?,
                &kind(UIA_TextControlTypeId)?,
            )?;
            Ok(Self {
                automation,
                condition,
            })
        }
    }

    fn same_stop(&self, previous: &IUIAutomationElement, current: &IUIAutomationElement) -> bool {
        // SAFETY: both are live references from the same UIA apartment.
        unsafe { self.automation.CompareElements(previous, current) }
            .is_ok_and(|same| same.as_bool())
    }

    fn inspect(&self, sky: &Sky, windows: &Windows) -> ComResult<Panel> {
        let mut panel = Panel::default();
        // SAFETY: all UIA objects stay on this thread. Validate both the
        // native owner and each provider before acting on any descendant.
        unsafe {
            for &hwnd in &windows.panels {
                if owner(hwnd) != sky.pid || !sky.live() {
                    continue;
                }
                let root = self.automation.ElementFromHandle(Window(hwnd))?;
                if root.CurrentProcessId()? as u32 != sky.pid {
                    continue;
                }
                let bounds = root.CurrentBoundingRectangle()?;
                if !windows.overlay && bounds.bottom - bounds.top >= 490 {
                    panel.guide = Some(hwnd);
                    continue;
                }
                let items = root.FindAll(TreeScope_Descendants, &self.condition)?;
                for index in 0..items.Length()? {
                    let item = items.GetElement(index)?;
                    if item.CurrentProcessId()? as u32 != sky.pid
                        || item.CurrentIsOffscreen()?.as_bool()
                        || !item.CurrentIsEnabled()?.as_bool()
                    {
                        continue;
                    }
                    let kind = item.CurrentControlType()?;
                    if kind == UIA_TextControlTypeId {
                        // SavedDraft is a sibling of Control computer. It
                        // survives folding and a restart of the desktop.
                        panel.draft |= item.CurrentAutomationId()? == "SavedDraft";
                    } else if kind == UIA_EditControlTypeId {
                        let empty = (|| -> ComResult<bool> {
                            let pattern: IUIAutomationTextPattern =
                                item.GetCurrentPatternAs(UIA_TextPatternId)?;
                            let range = pattern.DocumentRange()?;
                            Ok(range.CompareEndpoints(
                                TextPatternRangeEndpoint_Start,
                                &range,
                                TextPatternRangeEndpoint_End,
                            )? == 0)
                        })();
                        panel.draft |= !empty.unwrap_or(false) || panel.edit.is_some();
                        panel.edit = Some(item);
                    } else {
                        match String::from_utf16_lossy(&item.CurrentName()?).as_str() {
                            "Stop Skydive" | "停止 Skydive" => panel.stop = Some(item),
                            "Control computer" | "控制电脑" | "控制计算机" => {
                                panel.open = Some(item)
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        Ok(panel)
    }

    fn reveal(&self, sky: &Sky, host: u32) -> bool {
        let until = Instant::now() + Duration::from_secs(6);
        let (mut restored, mut requested) = (false, None::<Instant>);
        let mut open_attempts = 0;
        while Instant::now() < until && sky.live() {
            // WinUI briefly moves focus to the desktop on its own transition.
            let moving = requested.is_some_and(|when| when.elapsed() < Duration::from_millis(760))
                && changing_focus();
            if !sky.focused(host) && !moving {
                return false;
            }
            let windows = Windows::for_pid(Some(sky.pid));
            if !restored && windows.panels.is_empty() && !windows.overlay {
                restored = windows.toggle(sky, host);
            }
            if let Ok(panel) = self.inspect(sky, &windows) {
                if panel.stop.is_some() {
                    return true;
                }
                if let Some(field) = panel.edit {
                    // SAFETY: field came from this process in inspect(). Never
                    // focus another application if the user has switched away.
                    unsafe {
                        if field.CurrentProcessId().ok() == Some(sky.pid as i32)
                            && (sky.focused(host) || (moving && changing_focus()))
                        {
                            if !field.CurrentHasKeyboardFocus().is_ok_and(|v| v.as_bool()) {
                                let _ = field.SetFocus();
                            }
                            if foreground() == sky.pid
                                && field.CurrentHasKeyboardFocus().is_ok_and(|v| v.as_bool())
                            {
                                return true;
                            }
                        }
                    }
                } else if let Some(guide) = panel.guide {
                    if owner(guide) == sky.pid && sky.focused(host) {
                        // SAFETY: existing first-run window of the verified app.
                        unsafe { SetForegroundWindow(guide) };
                        return true;
                    }
                } else if let Some(button) = panel.open {
                    // WinUI reports Invoke success even when the overlay is
                    // still inactive. Give its own Control computer button
                    // focus first, and verify the resulting edit field.
                    if open_attempts < 3
                        && requested.is_none_or(|when| when.elapsed() >= Duration::from_millis(650))
                        && focus_button(sky, host, &button)
                        && invoke(sky, host, &button)
                    {
                        open_attempts += 1;
                        requested = Some(Instant::now());
                    }
                }
            }
            thread::sleep(Duration::from_millis(90));
        }
        false
    }
}

fn focus_button(sky: &Sky, host: u32, button: &IUIAutomationElement) -> bool {
    // SAFETY: this is the verified, visible Control computer button. No
    // activation is requested if the user moved to a third application.
    unsafe {
        sky.focused(host)
            && button.CurrentProcessId().ok() == Some(sky.pid as i32)
            && button.SetFocus().is_ok()
    }
}

fn invoke(sky: &Sky, host: u32, button: &IUIAutomationElement) -> bool {
    // SAFETY: inspect selected a named, enabled button in the verified app.
    unsafe {
        let pattern: ComResult<IUIAutomationInvokePattern> =
            button.GetCurrentPatternAs(UIA_InvokePatternId);
        button.CurrentProcessId().ok() == Some(sky.pid as i32)
            && sky.focused(host)
            && pattern.is_ok_and(|pattern| pattern.Invoke().is_ok())
    }
}

fn find(target: &SkydiveTarget) -> Option<Sky> {
    Windows::for_pid(None)
        .candidates
        .into_iter()
        .find_map(|pid| Sky::check(pid, target))
}

fn observe(desktop: &Desktop, sky: &mut Sky) -> Option<State> {
    let windows = Windows::for_pid(Some(sky.pid));
    let previous = sky.stop.take();
    let Ok(panel) = desktop.inspect(sky, &windows) else {
        sky.editor.task = None;
        sky.editor.empty_fold = EmptyFold::default();
        return None;
    };
    // Consecutive tasks can start between polls. A different Stop control
    // or a gap in the observations invalidates any outstanding click.
    if let Some(button) = &panel.stop {
        if !previous
            .as_ref()
            .is_some_and(|old| desktop.same_stop(old, button))
        {
            sky.editor.task = None;
        }
    }
    sky.stop = panel.stop;
    Some(sky.editor.observe(
        sky.stop.is_some(),
        (panel.edit.is_some() || panel.draft).then_some(panel.draft),
        windows.overlay && panel.open.is_some(),
    ))
}

fn dispatch(desktop: &Desktop, sky: &Sky, host: u32, action: Action) -> bool {
    // A click back in Codex starts WinUI's asynchronous editor collapse.
    // Wait for that transition before restoring the editor or toggling
    // the panel. Recheck focus and controls after the transition.
    if matches!(action, Action::Resume | Action::Hide) {
        thread::sleep(Duration::from_millis(280));
        if !sky.focused(host) {
            return false;
        }
    }
    if matches!(action, Action::Open | Action::Resume) {
        return desktop.reveal(sky, host);
    }
    if let Action::Stop(task) = action {
        if sky.editor.task != Some(task) {
            return false;
        }
        let windows = Windows::for_pid(Some(sky.pid));
        let Ok(panel) = desktop.inspect(sky, &windows) else {
            return false;
        };
        return sky
            .stop
            .as_ref()
            .zip(panel.stop.as_ref())
            .is_some_and(|(old, current)| {
                desktop.same_stop(old, current) && invoke(sky, host, old)
            });
    }
    // During folding, WinUI can briefly expose neither control. Wait for
    // the live editor or its replacement, never toggle a missing window.
    let until = Instant::now() + Duration::from_millis(750);
    let mut empty_fold = EmptyFold::default();
    while sky.focused(host) && Instant::now() < until {
        let windows = Windows::for_pid(Some(sky.pid));
        let folded = if let Ok(panel) = desktop.inspect(sky, &windows) {
            if panel.stop.is_some() {
                return false;
            }
            if panel.draft {
                return desktop.reveal(sky, host);
            }
            if windows.overlay && panel.edit.is_some() {
                return windows.toggle(sky, host);
            }
            windows.overlay && panel.open.is_some()
        } else {
            false
        };
        if empty_fold.confirmed(folded) {
            return windows.toggle(sky, host);
        }
        thread::sleep(Duration::from_millis(55));
    }
    false
}

pub(super) fn run(
    host: u32,
    target: &SkydiveTarget,
    status: &Mutex<Snapshot>,
    rx: Receiver<Request>,
    start: impl Fn(&dyn Fn() -> bool) -> bool,
) {
    // SAFETY: dedicated helper main thread, no earlier COM initialization.
    if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
        return;
    }
    if let Ok(desktop) = Desktop::new() {
        let mut sky = find(target);
        let mut next_probe = Instant::now() + Duration::from_secs(2);
        let mut failed = None;
        let mut last_observed = Instant::now();
        loop {
            let request = rx.recv_timeout(Duration::from_millis(280));
            if matches!(request, Err(RecvTimeoutError::Disconnected)) {
                break;
            }
            if sky.as_ref().is_some_and(|s| !s.live()) {
                sky = None;
            }
            if sky.is_none() && (request.is_ok() || Instant::now() >= next_probe) {
                sky = find(target);
                next_probe = Instant::now() + Duration::from_secs(2);
            }
            if let Some(action) = request
                .ok()
                .and_then(|r| r.for_instance(sky.as_ref().map(|s| s.instance)))
            {
                if sky.is_none()
                    && action == Action::Open
                    && foreground() == host
                    && start(&|| foreground() == host)
                {
                    let until = Instant::now() + Duration::from_secs(5);
                    while Instant::now() < until && sky.is_none() {
                        sky = find(target);
                        if sky.is_none() {
                            thread::sleep(Duration::from_millis(120));
                        }
                    }
                }
                let ok = sky
                    .as_ref()
                    .is_some_and(|s| dispatch(&desktop, s, host, action));
                failed = (!ok && action == Action::Open)
                    .then(|| Instant::now() + Duration::from_secs(5));
                if ok {
                    thread::sleep(Duration::from_millis(160));
                }
            }
            let observed = sky
                .as_mut()
                .map_or(Some(State::Closed), |s| observe(&desktop, s));
            let mut current = status.lock().unwrap();
            if current.state == State::Pending && request.is_err() {
                continue;
            }
            if let Some(state) = observed {
                last_observed = Instant::now();
                current.instance = sky.as_ref().map(|s| s.instance);
                current.state =
                    if state == State::Closed && failed.is_some_and(|t| Instant::now() < t) {
                        State::Failed
                    } else {
                        state
                    };
            } else if request.is_ok()
                || current.instance != sky.as_ref().map(|s| s.instance)
                || last_observed.elapsed() >= Duration::from_secs(1)
            {
                // A popup can briefly interrupt UIA. Don't display an old
                // task's Stop button indefinitely if the panel stays unreadable.
                current.instance = None;
                current.state = State::Failed;
            }
        }
    }
    // SAFETY: balanced MTA initialization, UIA references already dropped.
    unsafe { CoUninitialize() };
}
