//! Whole screens: their names for the picker, and how bright "white" is when HDR is on.
//!
//! With HDR, screens and windows are captured with their full brightness range. Normal (SDR)
//! white sits well above 1.0 there, by the "SDR content brightness" slider in Windows,
//! so it has to be scaled back or viewers see a washed-out picture. See gpu.rs.

use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows_capture::monitor::Monitor;

/// The screens as (monitor, title), main screen first.
pub fn list() -> Vec<(Monitor, String)> {
    let main = Monitor::primary().ok().map(|m| m.as_raw_hmonitor());
    let mut all = Monitor::enumerate().unwrap_or_default();
    all.sort_by_key(|m| Some(m.as_raw_hmonitor()) != main); // stable: keeps Windows' order
    all.into_iter()
        .enumerate()
        .map(|(i, m)| {
            let size = match (m.width(), m.height()) {
                (Ok(w), Ok(h)) => format!(" ({w} x {h})"),
                _ => String::new(),
            };
            let name = if Some(m.as_raw_hmonitor()) == main { "Main screen".into() } else { format!("Screen {}", i + 1) };
            (m, name + &size)
        })
        .collect()
}

/// The level of normal white when HDR is on for this screen (1.0 = 80 nits), else None.
pub fn hdr_white(monitor: &Monitor) -> Option<f32> {
    let name = monitor.device_name().ok()?;
    unsafe {
        let (mut paths, mut modes) = (0, 0);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut paths, &mut modes) != ERROR_SUCCESS {
            return None;
        }
        let mut path = vec![DISPLAYCONFIG_PATH_INFO::default(); paths as usize];
        let mut mode = vec![DISPLAYCONFIG_MODE_INFO::default(); modes as usize];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut paths, path.as_mut_ptr(), &mut modes, mode.as_mut_ptr(), None)
            != ERROR_SUCCESS
        {
            return None;
        }
        path.truncate(paths as usize);
        for p in path {
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            source.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: std::mem::size_of_val(&source) as u32,
                adapterId: p.sourceInfo.adapterId,
                id: p.sourceInfo.id,
            };
            if DisplayConfigGetDeviceInfo(&mut source.header) != 0 {
                continue;
            }
            let len = source.viewGdiDeviceName.iter().position(|&c| c == 0).unwrap_or(0);
            if String::from_utf16_lossy(&source.viewGdiDeviceName[..len]) != name {
                continue;
            }
            let target = |kind, size: usize| DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: kind,
                size: size as u32,
                adapterId: p.targetInfo.adapterId,
                id: p.targetInfo.id,
            };
            let mut color = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO::default();
            color.header = target(DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO, std::mem::size_of_val(&color));
            const ENABLED: u32 = 2;
            if DisplayConfigGetDeviceInfo(&mut color.header) != 0 || color.Anonymous.value & ENABLED == 0 {
                return None;
            }
            let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL::default();
            white.header = target(DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, std::mem::size_of_val(&white));
            let known = DisplayConfigGetDeviceInfo(&mut white.header) == 0 && white.SDRWhiteLevel > 0;
            return Some(if known { white.SDRWhiteLevel as f32 / 1000.0 } else { 1.0 });
        }
    }
    None
}
