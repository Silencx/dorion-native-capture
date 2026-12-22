//! The icon next to the clock while the helper runs: shows where the exe is, or closes it (for
//! example to rename or delete it). Go Live starts it again when needed.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::setup;

/// The exe's own icon, see build.rs.
const ICON: PCWSTR = PCWSTR(1 as *const u16);
const CLICKED: u32 = WM_APP + 1;
const FOLDER: usize = 1;
const CLOSE: usize = 2;

/// Our hidden window (0: no icon).
static WINDOW: AtomicIsize = AtomicIsize::new(0);
/// Sent by Windows to all windows when the taskbar was restarted: icons must be added again.
static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();

/// Also how copies of this exe find each other, whatever the file is called. A test copy (other
/// port) has its own name, so it never touches the real one.
fn class_name() -> HSTRING {
    let test = std::env::var("DORION_CAPTURE_TEST_PORT").unwrap_or_default();
    HSTRING::from(format!("DorionNativeCapture{test}"))
}

/// Shows the icon, on a thread of its own.
pub fn show() {
    std::thread::spawn(|| {
        if let Err(e) = run() {
            crate::log(&format!("tray icon failed: {e}"));
        }
    });
}

/// Takes the icon away. Without this it stays visible until the mouse moves over it.
pub fn remove() {
    let window = WINDOW.swap(0, Ordering::SeqCst);
    if window != 0 {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &data(HWND(window as *mut _)));
        }
    }
}

/// Closes other running copies and waits until they are gone (two seconds at most).
pub fn close_others() {
    let end = Instant::now() + Duration::from_secs(2);
    while close_once() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Asks every other copy to close. Returns whether there was one.
fn close_once() -> bool {
    let class = class_name();
    let mut found = false;
    let mut after = None;
    unsafe {
        while let Ok(window) = FindWindowExW(None, after, PCWSTR(class.as_ptr()), None) {
            let mut pid = 0;
            GetWindowThreadProcessId(window, Some(&mut pid));
            if pid != std::process::id() {
                found = true;
                let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            after = Some(window);
        }
    }
    found
}

fn run() -> windows::core::Result<()> {
    unsafe {
        let class = class_name();
        let instance = GetModuleHandleW(None)?.into();
        TASKBAR_CREATED.get_or_init(|| RegisterWindowMessageW(w!("TaskbarCreated")));
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(on_message),
            hInstance: instance,
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        });
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class.as_ptr()),
            w!("Dorion native capture"),
            WS_POPUP, // never shown
            0, 0, 0, 0,
            None,
            None,
            Some(instance),
            None,
        )?;
        WINDOW.store(window.0 as isize, Ordering::SeqCst);
        let _ = Shell_NotifyIconW(NIM_ADD, &data(window));
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

fn data(window: HWND) -> NOTIFYICONDATAW {
    static HANDLE: OnceLock<isize> = OnceLock::new();
    let icon = *HANDLE.get_or_init(|| unsafe {
        let exe = GetModuleHandleW(None).ok().map(Into::into);
        LoadImageW(exe, ICON, IMAGE_ICON, 32, 32, LR_DEFAULTCOLOR).map_or(0, |i| i.0 as isize)
    });
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: CLICKED,
        hIcon: HICON(icon as *mut _),
        ..Default::default()
    };
    for (to, from) in data.szTip.iter_mut().zip("Dorion native capture".encode_utf16()) {
        *to = from;
    }
    data
}

extern "system" fn on_message(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        CLICKED if matches!(lparam.0 as u32, WM_LBUTTONUP | WM_RBUTTONUP) => menu(window),
        WM_CLOSE => crate::quit(),
        _ if Some(&msg) == TASKBAR_CREATED.get() => unsafe {
            let _ = Shell_NotifyIconW(NIM_ADD, &data(window));
        },
        _ => return unsafe { DefWindowProcW(window, msg, wparam, lparam) },
    }
    LRESULT(0)
}

fn menu(window: HWND) {
    let chosen = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(menu, MF_STRING, FOLDER, w!("Open folder"));
        let _ = AppendMenuW(menu, MF_STRING, CLOSE, w!("Close"));
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        // Needed for the menu to close when the user clicks elsewhere.
        let _ = SetForegroundWindow(window);
        let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, at.x, at.y, None, window, None);
        let _ = DestroyMenu(menu);
        chosen.0 as usize
    };
    match chosen {
        FOLDER => setup::show_in_folder(),
        CLOSE if setup::ask_to_close() => crate::quit(),
        _ => {}
    }
}
