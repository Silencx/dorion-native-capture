//! One-time setup and removal, done by the exe itself.
//!
//! The exe is portable: it stays in whatever folder it was put in. Double-clicking it:
//!  - starts serving right away, so a plugin that is already waiting (the shelter version)
//!    continues by itself
//!  - if there is no such plugin, writes the Dorion plugin (built into this exe) to
//!    ~\dorion\plugins and enables it
//!  - registers the dorion-capture: link type for the current user, which the plugin opens to
//!    start this exe when Go Live is used (so nothing runs at sign-in)
//!
//! Double-clicking it again offers to undo all of that. Nothing in Dorion's own install folder
//! is touched, so Dorion updates keep working.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::System::Registry::*;
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_SETFOREGROUND,
    MB_TOPMOST, MB_YESNO,
    MESSAGEBOX_RESULT, MESSAGEBOX_STYLE,
};

use crate::{tray, Error};

const PLUGIN: &str = include_str!("../../plugin/native-capture.js");
const PLUGIN_FILE: &str = "native-capture.js";
const EXE_NAME: &str = "dorion-capture.exe";
const LINK_KEY: &str = r"Software\Classes\dorion-capture";
/// Value under LINK_KEY, set when the plugin comes from shelter instead of Dorion's folder.
const SHELTER_VALUE: &str = "Shelter";
const LINK_COMMAND_KEY: &str = r"Software\Classes\dorion-capture\shell\open\command";
const GPU_KEY: &str = r"Software\Microsoft\DirectX\UserGpuPreferences";
const GPU_FAST: &str = "GpuPreference=2;";
const DORION_PATH: &str = r"C:\Program Files\Dorion\Dorion.exe";
const WEBVIEW2_DIR: &str = r"C:\Program Files (x86)\Microsoft\EdgeWebView\Application";
/// Earlier versions installed themselves and started at sign-in.
const OLD_RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const OLD_RUN_VALUE: &str = "DorionNativeCapture";

fn plugin_dir() -> Result<PathBuf, Error> {
    let home = std::env::var_os("USERPROFILE").ok_or("USERPROFILE is not set")?;
    Ok(PathBuf::from(home).join("dorion").join("plugins"))
}

// ---- registry (current user only) -------------------------------------------------------

fn set_string(key: &str, name: &str, value: &str) -> Result<(), Error> {
    let data: Vec<u16> = value.encode_utf16().chain([0]).collect();
    let (key, name) = (HSTRING::from(key), HSTRING::from(name));
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(name.as_ptr()),
            REG_SZ.0,
            Some(data.as_ptr().cast()),
            (data.len() * 2) as u32,
        )
        .ok()?;
    }
    Ok(())
}

fn get_string(key: &str, name: &str) -> Option<String> {
    let (key, name) = (HSTRING::from(key), HSTRING::from(name));
    let mut buf = [0u16; 2048];
    let mut bytes = std::mem::size_of_val(&buf) as u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(name.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
        .ok()
        .ok()?;
    }
    let len = buf.iter().position(|&c| c == 0)?;
    Some(String::from_utf16_lossy(&buf[..len]))
}

fn delete_value(key: &str, name: &str) {
    let (key, name) = (HSTRING::from(key), HSTRING::from(name));
    unsafe {
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), PCWSTR(name.as_ptr()));
    }
}

fn value_names(key: &str) -> Vec<String> {
    let path = HSTRING::from(key);
    let mut names = Vec::new();
    unsafe {
        let mut h = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr()), None, KEY_READ, &mut h).is_err() {
            return names;
        }
        for i in 0.. {
            let mut buf = [0u16; 2048];
            let mut len = buf.len() as u32;
            if RegEnumValueW(h, i, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None).is_err() {
                break;
            }
            names.push(String::from_utf16_lossy(&buf[..len as usize]));
        }
        let _ = RegCloseKey(h);
    }
    names
}

// ---- GPU preference (earlier versions only) ----------------------------------------------

/// Earlier versions made Windows prefer the fast GPU for Dorion and WebView2. Measured while
/// streaming, they use under 0.1% of it, so it isn't needed: removes only that value (a different
/// choice by the user is kept).
fn undo_fast_gpu() {
    for name in value_names(GPU_KEY) {
        let ours = name == DORION_PATH || name.starts_with(WEBVIEW2_DIR);
        if ours && get_string(GPU_KEY, &name).as_deref() == Some(GPU_FAST) {
            delete_value(GPU_KEY, &name);
        }
    }
}

// ---- plugin -----------------------------------------------------------------------------

fn read_list(dir: &Path) -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(dir.join("plugins.json")).ok()?;
    serde_json::from_str(&text).ok().filter(|v: &serde_json::Value| v.is_object())
}

fn enable_plugin(dir: &Path) -> Result<(), Error> {
    let mut json = read_list(dir).unwrap_or_else(|| serde_json::json!({}));
    json[PLUGIN_FILE] = serde_json::json!({ "name": "native-capture", "enabled": true, "preload": false });
    std::fs::write(dir.join("plugins.json"), serde_json::to_string(&json)?)?;
    Ok(())
}

fn disable_plugin(dir: &Path) {
    if let Some(mut json) = read_list(dir) {
        if let Some(obj) = json.as_object_mut() {
            obj.remove(PLUGIN_FILE);
        }
        let _ = std::fs::write(dir.join("plugins.json"), json.to_string());
    }
}

/// A program that is part of Windows, by full path: this exe is often opened from Downloads,
/// where a planted file with the same name must not be started instead.
fn windows_program(relative: &str) -> Command {
    let root = std::env::var_os("SystemRoot").map(PathBuf::from).filter(|p| p.is_absolute());
    Command::new(root.unwrap_or_else(|| PathBuf::from(r"C:\Windows")).join(relative))
}

// ---- setup and removal ------------------------------------------------------------------

fn message(text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    let (text, title) = (HSTRING::from(text), HSTRING::from("Dorion native capture"));
    unsafe { MessageBoxW(None, PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()), style) }
}

/// Stops other copies of the helper, whatever they are called. Versions without a tray icon can
/// only be found by name (also "dorion-capture (1).exe").
fn stop_other_copies() {
    tray::close_others();
    if std::env::var_os("DORION_CAPTURE_TEST_PORT").is_some() {
        return; // a test copy leaves the real one alone
    }
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let me = std::process::id().to_string();
    let _ = windows_program(r"System32\taskkill.exe")
        .args(["/F", "/FI", "IMAGENAME eq dorion-capture*", "/FI", &format!("PID ne {me}")])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    std::thread::sleep(Duration::from_millis(500));
}

/// Removes what earlier versions left: the sign-in entry, the installed copy and the GPU choice.
fn remove_old_install(me: &Path) {
    delete_value(OLD_RUN_KEY, OLD_RUN_VALUE);
    undo_fast_gpu();
    if let Some(base) = std::env::var_os("LOCALAPPDATA") {
        let dir = PathBuf::from(base).join("Programs").join("DorionNativeCapture");
        if !me.starts_with(&dir) {
            let _ = std::fs::remove_file(dir.join(EXE_NAME));
            let _ = std::fs::remove_dir(&dir); // only if nothing else is in it
        }
    }
}

/// What the link type runs. Nothing from the link itself is passed on, so a web page that opens
/// the link can only start the idle helper.
fn link_command(me: &Path) -> String {
    format!("\"{}\" --background", me.display())
}

fn is_set_up(me: &Path) -> bool {
    let plugin = plugin_dir().ok().and_then(|d| std::fs::read_to_string(d.join(PLUGIN_FILE)).ok());
    let from_shelter = plugin.is_none() && get_string(LINK_KEY, SHELTER_VALUE).is_some();
    get_string(LINK_COMMAND_KEY, "") == Some(link_command(me)) && (from_shelter || plugin.as_deref() == Some(PLUGIN))
}

/// Returns whether a plugin loaded by shelter is in use (so no Dorion restart is needed).
fn set_up(me: &Path) -> Result<bool, Error> {
    stop_other_copies();
    remove_old_install(me);

    set_string(LINK_KEY, "", "URL:Dorion native capture")?;
    set_string(LINK_KEY, "URL Protocol", "")?;
    set_string(LINK_COMMAND_KEY, "", &link_command(me))?;

    let listener = crate::listen().ok_or("another program uses the helper's port")?;
    std::thread::spawn(move || crate::accept(listener));

    let plugins = plugin_dir()?;
    let installed = plugins.join(PLUGIN_FILE).exists();
    // Set up with shelter before (a newer or moved exe): the plugin is there, but only connects
    // for Go Live. A second copy in Dorion's folder would keep shelter's from loading.
    if !installed && get_string(LINK_KEY, SHELTER_VALUE).is_some() {
        return Ok(true);
    }

    // A plugin that connects while Dorion's folder has none must come from shelter; it retries
    // every two seconds at most while it waits for this exe.
    for _ in 0..50 {
        if installed || crate::PLUGIN_SEEN.load(Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !installed && crate::PLUGIN_SEEN.load(Ordering::SeqCst) {
        set_string(LINK_KEY, SHELTER_VALUE, "1")?;
        return Ok(true);
    }
    delete_value(LINK_KEY, SHELTER_VALUE);
    std::fs::create_dir_all(&plugins)?;
    std::fs::write(plugins.join(PLUGIN_FILE), PLUGIN)?;
    enable_plugin(&plugins)?;
    Ok(false)
}

fn remove(me: &Path) {
    stop_other_copies();
    remove_old_install(me);
    if let Ok(plugins) = plugin_dir() {
        let _ = std::fs::remove_file(plugins.join(PLUGIN_FILE));
        disable_plugin(&plugins);
    }
    let key = HSTRING::from(LINK_KEY);
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()));
    }
}

/// Shows this exe in Explorer, at most once every two seconds.
pub fn show_in_folder() {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
        return;
    }
    *last = Some(Instant::now());
    if let Ok(me) = std::env::current_exe() {
        let _ = windows_program("explorer.exe").raw_arg(format!("/select,\"{}\"", me.display())).spawn();
    }
}

/// The uninstall button on the plugin's settings page. Asks the user here, so a web page can't
/// remove anything by itself. Returns whether it was removed.
pub fn ask_and_remove() -> bool {
    static ASKING: AtomicBool = AtomicBool::new(false);
    let Ok(me) = std::env::current_exe() else { return false };
    if ASKING.swap(true, Ordering::SeqCst) {
        return false; // already asking
    }
    let answer = message(
        "Do you want to uninstall the native capture helper?\n\nA running stream stops.",
        MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2 | MB_SETFOREGROUND | MB_TOPMOST,
    );
    if answer == IDYES {
        remove(&me);
    }
    ASKING.store(false, Ordering::SeqCst);
    answer == IDYES
}

/// Close in the tray menu: asks first if the plugin is using the helper.
pub fn ask_to_close() -> bool {
    crate::CLIENTS.load(Ordering::SeqCst) == 0
        || message(
            "Dorion is using this right now. Closing it stops a running stream.\n\nClose it anyway?",
            MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2 | MB_SETFOREGROUND | MB_TOPMOST,
        ) == IDYES
}

/// Double-click: set up, or offer removal if this exe is already set up.
pub fn run() {
    let me = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            message(&format!("Setup failed: {e}"), MB_OK | MB_ICONERROR);
            return;
        }
    };
    if is_set_up(&me) {
        // Serve while asking, so a plugin that waits for this exe (added again in shelter)
        // continues. Does nothing if the helper is already running.
        let serving = crate::listen().map(|l| std::thread::spawn(move || crate::accept(l))).is_some();
        let from_shelter = get_string(LINK_KEY, SHELTER_VALUE).is_some();
        let answer = message(
            "This is set up and ready: Go Live in Dorion starts it when needed.\n\nDo you want to remove it?",
            MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
        );
        if answer == IDYES {
            remove(&me);
            let text = if from_shelter {
                "Removed. Also remove the plugin in shelter's settings; then you can delete this exe."
            } else {
                "Removed. Restart Dorion, then you can delete this exe."
            };
            message(text, MB_OK | MB_ICONINFORMATION);
        } else if serving {
            crate::exit_when_unused();
        }
        return;
    }
    match set_up(&me) {
        Ok(from_shelter) => {
            let first = if from_shelter { "Ready. Go back to Dorion." } else { "Ready. Restart Dorion and use Go Live." };
            message(
                &format!(
                    "{first} From now on Go Live starts this exe when needed.\n\n\
                     To move or rename the exe, close it with its icon next to the clock, then open it once more.\n\
                     To remove it, open it again."
                ),
                MB_OK | MB_ICONINFORMATION,
            );
            crate::exit_when_unused(); // keeps serving until Dorion is closed
        }
        Err(e) => {
            message(&format!("Setup failed: {e}"), MB_OK | MB_ICONERROR);
        }
    }
}