use super::{clipboard::ClipboardPaste, overlay::clipboard_owner, Target};
use anyhow::{ensure, Result};
use std::mem::size_of;
use windows::Win32::{
    Foundation::*,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

pub fn insert(target: &Target, text: &str) -> Result<()> {
    if text.is_empty() {
        return Ok(());
    }
    ensure!(
        !text.contains('\0'),
        "recognized text contains a NUL character"
    );
    target.check_available()?;
    if let Some(hwnd) = target.native_edit() {
        let owner = clipboard_owner();
        if let Some(clipboard) = ClipboardPaste::install(owner, text)? {
            let result = target.check_available().and_then(|()| unsafe {
                ensure!(
                    target.native_edit() == Some(hwnd),
                    "original text field changed"
                );
                ensure!(clipboard.current(), "clipboard changed before paste");
                let result = SendMessageTimeoutW(
                    hwnd,
                    WM_PASTE,
                    WPARAM(0),
                    LPARAM(0),
                    SMTO_ABORTIFHUNG | SMTO_BLOCK,
                    1000,
                    None,
                );
                ensure!(result.0 != 0, "target did not acknowledge paste");
                Ok(())
            });
            clipboard.restore()?;
            return result;
        }
        // EM_REPLACESEL is addressed to this exact Edit/RichEdit HWND and is
        // marshalled by Windows across processes; it does not need keyboard focus.
        let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
        target.check_available()?;
        unsafe {
            let result = SendMessageTimeoutW(
                hwnd,
                0x00C2,
                WPARAM(1),
                LPARAM(text.as_ptr() as isize),
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                1000,
                None,
            );
            ensure!(
                result.0 != 0,
                "original text field did not acknowledge insertion"
            );
        }
        return Ok(());
    }
    if target.check().is_err() {
        return target.insert_background_value(text);
    }
    // Virtual controls and rich clipboards: Unicode input leaves all clipboard
    // formats intact; SendInput serializes the batch with ordinary keyboard input.
    let inputs = unicode_inputs(text);
    target.check()?;
    unsafe {
        for key in [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN] {
            ensure!(
                GetAsyncKeyState(i32::from(key.0)) >= 0,
                "modifier key is held"
            );
        }
        let count = SendInput(&inputs, size_of::<INPUT>() as i32);
        ensure!(
            count as usize == inputs.len(),
            "Windows blocked text input ({count}/{} events)",
            inputs.len()
        );
    }
    Ok(())
}

fn unicode_inputs(text: &str) -> Vec<INPUT> {
    let mut inputs = Vec::new();
    for code in text
        .replace("\r\n", "\n")
        .replace('\n', "\r")
        .encode_utf16()
    {
        for flags in [KEYEVENTF_UNICODE, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP] {
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wScan: code,
                        dwFlags: flags,
                        ..Default::default()
                    },
                },
            });
        }
    }
    inputs
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_keyboard_pairs_preserve_surrogates_and_line_breaks() {
        let events = unicode_inputs("声👋\r\n好");
        let expected: Vec<_> = "声👋\r好".encode_utf16().collect();
        assert_eq!(events.len(), 2 * expected.len());
        for (pair, unit) in events.as_chunks::<2>().0.iter().zip(expected) {
            unsafe {
                assert_eq!(pair[0].Anonymous.ki.wScan, unit);
                assert_eq!(pair[1].Anonymous.ki.wScan, unit);
                assert_eq!(pair[0].Anonymous.ki.dwFlags, KEYEVENTF_UNICODE);
                assert_eq!(
                    pair[1].Anonymous.ki.dwFlags,
                    KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
                );
            }
        }
    }
}
