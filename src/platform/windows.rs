//! Win32 desktop integration. The event pump, UI Automation objects and window
//! live on the caller's main thread. The overlay never takes keyboard focus.
mod clipboard;
mod insertion;
mod overlay;
mod target;
#[cfg(test)]
mod tests;

pub use insertion::insert;
pub use overlay::Overlay;
pub use target::{capture, Target};

use anyhow::{Context, Result};
use windows::Win32::{
    System::Com::{CoInitializeEx, COINIT_MULTITHREADED},
    UI::{HiDpi::*, WindowsAndMessaging::*},
};

pub fn init() -> Result<()> {
    unsafe {
        // Windows may have set DPI awareness earlier through the executable manifest.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .context("initialize COM")?;
    }
    Ok(())
}

pub fn pump() {
    unsafe {
        let mut message = MSG::default();
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            if message.message == WM_HOTKEY {
                crate::shortcut::observe_windows_hotkey(message.wParam.0, message.lParam.0);
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}
