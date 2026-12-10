use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InspectionDestination {
    Codex,
    Traecode,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CheckState {
    Match,
    Mismatch,
    Missing,
    Invalid,
    Unreadable,
    Locked,
    #[default]
    Unverified,
    Present,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum InspectionSource {
    #[default]
    CodexFiles,
    TraeProcess,
    LastImport,
}

#[derive(Debug, Serialize)]
pub struct InspectedFile {
    pub path: String,
    pub state: CheckState,
}

#[derive(Debug, Serialize)]
pub struct InspectedProcess {
    pub name: String,
    pub pid: u32,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectionReport {
    pub files: Vec<InspectedFile>,
    pub models: Vec<String>,
    pub model_state: CheckState,
    pub service_url: Option<String>,
    pub service_state: CheckState,
    pub key_suffix: Option<String>,
    pub key_state: CheckState,
    pub processes: Vec<InspectedProcess>,
    pub source: InspectionSource,
    pub recorded_at_unix: Option<u64>,
}

#[cfg(windows)]
pub(crate) mod locker {
    use std::{ffi::OsStr, os::windows::ffi::OsStrExt, ptr};
    use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
    use windows_sys::Win32::System::RestartManager::{
        RmEndSession, RmGetList, RmRegisterResources, RmStartSession, CCH_RM_SESSION_KEY,
        RM_PROCESS_INFO,
    };

    use super::{CheckState, InspectedProcess, InspectionReport};

    struct Session(u32);
    impl Drop for Session {
        fn drop(&mut self) {
            unsafe { RmEndSession(self.0) };
        }
    }

    pub(crate) fn identify(report: &mut InspectionReport) {
        let paths: Vec<Vec<u16>> = report
            .files
            .iter()
            .filter(|f| f.state == CheckState::Locked)
            .map(|f| OsStr::new(&f.path).encode_wide().chain(Some(0)).collect())
            .collect();
        if paths.is_empty() {
            return;
        }
        let pointers: Vec<_> = paths.iter().map(|p| p.as_ptr()).collect();
        let mut handle = 0;
        let mut key = [0; CCH_RM_SESSION_KEY as usize + 1];
        // Register only paths whose reads actually failed with a sharing violation.
        // The backing strings and buffers remain live throughout the calls.
        if unsafe { RmStartSession(&mut handle, 0, key.as_mut_ptr()) } != ERROR_SUCCESS {
            return;
        }
        let session = Session(handle);
        if unsafe {
            RmRegisterResources(
                session.0,
                pointers.len() as u32,
                pointers.as_ptr(),
                0,
                ptr::null(),
                0,
                ptr::null(),
            )
        } != ERROR_SUCCESS
        {
            return;
        }
        let mut processes: Vec<RM_PROCESS_INFO> = Vec::new();
        let mut needed = 0;
        let mut reason = 0;
        for _ in 0..3 {
            let mut count = processes.len() as u32;
            let buffer = if processes.is_empty() {
                ptr::null_mut()
            } else {
                processes.as_mut_ptr()
            };
            match unsafe { RmGetList(session.0, &mut needed, &mut count, buffer, &mut reason) } {
                ERROR_MORE_DATA if needed <= 4096 => {
                    processes.resize(needed as usize, RM_PROCESS_INFO::default())
                }
                ERROR_SUCCESS => {
                    report.processes = processes
                        .iter()
                        .take(count as usize)
                        .map(|p| {
                            let len = p
                                .strAppName
                                .iter()
                                .position(|c| *c == 0)
                                .unwrap_or(p.strAppName.len());
                            InspectedProcess {
                                name: String::from_utf16_lossy(&p.strAppName[..len]),
                                pid: p.Process.dwProcessId,
                            }
                        })
                        .collect();
                    return;
                }
                _ => return,
            }
        }
    }
}
