//! Running processes: whether Dorion is open, and which WebView2 processes belong to an app.

use windows::Win32::Foundation::{CloseHandle, FILETIME};
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

const WEBVIEW2: &str = "msedgewebview2.exe";

#[derive(Clone)]
pub struct Process {
    pub pid: u32,
    parent: u32,
    /// Exe name, lowercase.
    name: String,
}

/// All running processes, or None if Windows doesn't tell.
pub fn list() -> Option<Vec<Process>> {
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut out = Vec::new();
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            out.push(Process {
                pid: entry.th32ProcessID,
                parent: entry.th32ParentProcessID,
                name: String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase(),
            });
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
        Some(out)
    }
}

/// The process id of Dorion, if it is open.
pub fn dorion(all: &[Process]) -> Option<u32> {
    all.iter().find(|p| p.name == "dorion.exe").map(|p| p.pid)
}

/// The WebView2 main processes that `app`, or a process it started, uses to show web content.
/// Windows' process loopback does not count these as part of the app.
pub fn webviews_of(all: &[Process], app: u32) -> Vec<u32> {
    // Parent ids of closed processes get reused: a real child is never older than the app.
    let app_started = started(app);
    webview_roots(all, app).into_iter().filter(|&pid| app_started.is_some() && started(pid) >= app_started).collect()
}

fn webview_roots(all: &[Process], app: u32) -> Vec<u32> {
    let mut family = vec![app];
    let mut roots = Vec::new();
    let mut next = 0;
    while next < family.len() {
        let parent = family[next];
        for p in all.iter().filter(|p| p.parent == parent && p.pid != 0) {
            if family.contains(&p.pid) || roots.contains(&p.pid) {
                continue;
            }
            // Stop at the main process: loopback does include what that one started.
            if p.name == WEBVIEW2 { roots.push(p.pid) } else { family.push(p.pid) }
        }
        next += 1;
    }
    roots
}

fn started(pid: u32) -> Option<u64> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut start, mut a, mut b, mut c) = Default::default();
        let ok = GetProcessTimes(handle, &mut start, &mut a, &mut b, &mut c).is_ok();
        let _ = CloseHandle(handle);
        let FILETIME { dwLowDateTime: low, dwHighDateTime: high } = start;
        ok.then_some((high as u64) << 32 | low as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_only_the_apps_own_webviews() {
        let p = |pid, parent, name: &str| Process { pid, parent, name: name.into() };
        let all = [
            p(0, 0, "idle"), p(10, 1, "flow.exe"), p(11, 10, WEBVIEW2), p(12, 11, WEBVIEW2),
            p(20, 10, "helper.exe"), p(21, 20, WEBVIEW2), p(30, 1, "dorion.exe"), p(31, 30, WEBVIEW2),
        ];
        assert_eq!(webview_roots(&all, 10), [11, 21]);
        assert_eq!(webview_roots(&all, 30), [31]);
        assert!(webview_roots(&all, 1).contains(&31));
        assert!(webview_roots(&all, 99).is_empty());
        assert_eq!(dorion(&all), Some(30));
    }
}
