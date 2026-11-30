use serde::Serialize;
use tauri::{PhysicalPosition, WebviewWindow};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StealthStatus {
    pub capture_excluded: bool,
    pub tool_window_applied: bool,
    pub click_through: bool,
    pub top_center_positioned: bool,
    pub platform: String,
    pub detail: String,
}

/// Apply OS-level screen-capture exclusion only (e.g., for auxiliary windows like `gemini_web`).
pub fn apply_capture_exclusion(window: &WebviewWindow) -> bool {
    let _ = window.set_content_protected(true);

    #[cfg(target_os = "windows")]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            SetWindowDisplayAffinity, WINDOW_DISPLAY_AFFINITY,
        };

        const WDA_EXCLUDEFROMCAPTURE: WINDOW_DISPLAY_AFFINITY = WINDOW_DISPLAY_AFFINITY(0x0000_0011);

        if let Ok(handle) = window.window_handle() {
            if let RawWindowHandle::Win32(win32) = handle.as_raw() {
                let hwnd = HWND(win32.hwnd.get() as *mut std::ffi::c_void);
                return unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_ok() };
            }
        }
        return false;
    }

    #[cfg(target_os = "macos")]
    {
        use objc2_app_kit::{NSView, NSWindowSharingType};
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};

        if let Ok(handle) = window.window_handle() {
            if let RawWindowHandle::AppKit(appkit) = handle.as_raw() {
                unsafe {
                    let ns_view_ptr = appkit.ns_view.as_ptr() as *const NSView;
                    if let Some(ns_view) = ns_view_ptr.as_ref() {
                        if let Some(ns_window) = ns_view.window() {
                            ns_window.setSharingType(NSWindowSharingType::None);
                            return true;
                        }
                    }
                }
            }
        }
        return false;
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        false
    }
}

/// Apply OS-level screen-capture exclusion, taskbar/Alt-Tab hiding, and topmost overlay flags.
pub fn apply_stealth_window(window: &WebviewWindow) -> StealthStatus {
    let _ = window.set_always_on_top(true);
    let _ = window.set_skip_taskbar(true);
    let _ = window.set_content_protected(true);

    let top_center_positioned = position_top_center(window).is_ok();

    #[cfg(target_os = "windows")]
    {
        return apply_windows_stealth(window, top_center_positioned);
    }

    #[cfg(target_os = "macos")]
    {
        return apply_macos_stealth(window, top_center_positioned);
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        StealthStatus {
            capture_excluded: false,
            tool_window_applied: false,
            click_through: false,
            top_center_positioned,
            platform: std::env::consts::OS.to_string(),
            detail: "Applied Tauri content protection and always-on-top".to_string(),
        }
    }
}

/// Anchor the HUD strictly at Top-Center of the active monitor, right beneath the webcam bezel.
pub fn position_top_center(window: &WebviewWindow) -> Result<(), String> {
    let monitor = window
        .current_monitor()
        .map_err(|e| e.to_string())?
        .or_else(|| window.primary_monitor().ok().flatten())
        .ok_or_else(|| "No monitor found".to_string())?;

    let mon_size = monitor.size();
    let mon_pos = monitor.position();
    let win_size = window.outer_size().map_err(|e| e.to_string())?;

    let x = mon_pos.x + ((mon_size.width as i32 - win_size.width as i32) / 2);
    let y = mon_pos.y + 8;

    window
        .set_position(PhysicalPosition::new(x, y))
        .map_err(|e| e.to_string())
}

/// Toggle mouse click-through so clicks pass straight through the HUD to underlying apps.
pub fn set_click_through(window: &WebviewWindow, enabled: bool) -> Result<bool, String> {
    window
        .set_ignore_cursor_events(enabled)
        .map_err(|e| format!("Failed to set ignore cursor events: {e}"))?;

    #[cfg(target_os = "windows")]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindowLongPtrW, SetWindowLongPtrW, GWL_EXSTYLE, WS_EX_LAYERED, WS_EX_TRANSPARENT,
        };

        if let Ok(handle) = window.window_handle() {
            if let RawWindowHandle::Win32(win32) = handle.as_raw() {
                let hwnd = HWND(win32.hwnd.get() as *mut std::ffi::c_void);
                unsafe {
                    let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                    let new_style = if enabled {
                        ex_style | (WS_EX_TRANSPARENT.0 as isize) | (WS_EX_LAYERED.0 as isize)
                    } else {
                        ex_style & !(WS_EX_TRANSPARENT.0 as isize)
                    };
                    SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_style);
                }
            }
        }
    }

    Ok(enabled)
}

#[cfg(target_os = "windows")]
fn apply_windows_stealth(window: &WebviewWindow, top_center_positioned: bool) -> StealthStatus {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos,
        GWL_EXSTYLE, HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        WINDOW_DISPLAY_AFFINITY, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    };

    const WDA_EXCLUDEFROMCAPTURE: WINDOW_DISPLAY_AFFINITY = WINDOW_DISPLAY_AFFINITY(0x0000_0011);

    let Ok(handle) = window.window_handle() else {
        return StealthStatus {
            capture_excluded: false,
            tool_window_applied: false,
            click_through: false,
            top_center_positioned,
            platform: "windows".to_string(),
            detail: "Failed to acquire window handle".to_string(),
        };
    };

    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return StealthStatus {
            capture_excluded: false,
            tool_window_applied: false,
            click_through: false,
            top_center_positioned,
            platform: "windows".to_string(),
            detail: "Non-Win32 window handle".to_string(),
        };
    };

    let hwnd = HWND(win32.hwnd.get() as *mut std::ffi::c_void);

    let capture_excluded = unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_ok() };

    let tool_window_applied = unsafe {
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let next_style = (ex_style | (WS_EX_TOOLWINDOW.0 as isize) | (WS_EX_TOPMOST.0 as isize))
            & !(WS_EX_APPWINDOW.0 as isize);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next_style);
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        )
        .is_ok()
    };

    let detail = if capture_excluded && tool_window_applied {
        "WDA_EXCLUDEFROMCAPTURE (0x11) + WS_EX_TOOLWINDOW active".to_string()
    } else if capture_excluded {
        "WDA_EXCLUDEFROMCAPTURE active; WS_EX_TOOLWINDOW partial".to_string()
    } else {
        "SetWindowDisplayAffinity failed (requires Windows 10 2004+)".to_string()
    };

    StealthStatus {
        capture_excluded,
        tool_window_applied,
        click_through: false,
        top_center_positioned,
        platform: "windows".to_string(),
        detail,
    }
}

#[cfg(target_os = "macos")]
fn apply_macos_stealth(window: &WebviewWindow, top_center_positioned: bool) -> StealthStatus {
    use objc2_app_kit::{NSView, NSWindowSharingType};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let mut capture_excluded = false;
    if let Ok(handle) = window.window_handle() {
        if let RawWindowHandle::AppKit(appkit) = handle.as_raw() {
            unsafe {
                let ns_view_ptr = appkit.ns_view.as_ptr() as *const NSView;
                if let Some(ns_view) = ns_view_ptr.as_ref() {
                    if let Some(ns_window) = ns_view.window() {
                        ns_window.setSharingType(NSWindowSharingType::None);
                        capture_excluded = true;
                    }
                }
            }
        }
    }

    StealthStatus {
        capture_excluded,
        tool_window_applied: true,
        click_through: false,
        top_center_positioned,
        platform: "macos".to_string(),
        detail: if capture_excluded {
            "NSWindow.sharingType = .none active".to_string()
        } else {
            "Fallback Tauri content protection".to_string()
        },
    }
}
