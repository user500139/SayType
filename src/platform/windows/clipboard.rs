use anyhow::{ensure, Context, Result};
use std::{
    slice, thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::*,
    System::{
        DataExchange::*,
        Memory::*,
        Ole::{CF_LOCALE, CF_OEMTEXT, CF_TEXT, CF_UNICODETEXT},
    },
};

// Scope the clipboard lock to the snapshot/swap or compare/restore operation.
// Never hold it while asking the destination process to read the clipboard.
struct ClipboardLock;

impl ClipboardLock {
    fn open(hwnd: HWND) -> windows::core::Result<Self> {
        unsafe { OpenClipboard(Some(hwnd))? };
        Ok(Self)
    }
}

impl Drop for ClipboardLock {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

struct GlobalBlock(HGLOBAL);

impl GlobalBlock {
    fn copy(bytes: &[u8]) -> Result<Self> {
        unsafe {
            let block = Self(GlobalAlloc(GMEM_MOVEABLE, bytes.len())?);
            let dest = GlobalLock(block.0).cast::<u8>();
            ensure!(!dest.is_null(), "could not lock clipboard buffer");
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dest, bytes.len());
            let _ = GlobalUnlock(block.0);
            Ok(block)
        }
    }

    // SetClipboardData transfers ownership only on success.
    fn transfer(self, format: u32) -> Result<()> {
        unsafe {
            SetClipboardData(format, Some(HANDLE(self.0 .0)))?;
        }
        std::mem::forget(self);
        Ok(())
    }
}

impl Drop for GlobalBlock {
    fn drop(&mut self) {
        unsafe {
            let _ = GlobalFree(Some(self.0));
        }
    }
}

pub(super) struct ClipboardPaste {
    owner: HWND,
    sequence: u32,
    previous: Vec<(u32, GlobalBlock)>,
}

impl ClipboardPaste {
    pub(super) fn install(owner: HWND, text: &str) -> Result<Option<Self>> {
        if owner.is_invalid() {
            return Ok(None);
        }
        let Ok(_lock) = ClipboardLock::open(owner) else {
            return Ok(None);
        };
        // Unknown formats can contain GDI handles, file references or private
        // data. Use Unicode insertion instead of degrading that clipboard.
        let Ok(Some(previous)) = Self::snapshot() else {
            return Ok(None);
        };
        let crlf = text.replace("\r\n", "\n").replace('\n', "\r\n");
        let wide: Vec<u8> = crlf
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        let replacement = GlobalBlock::copy(&wide)?;
        unsafe { EmptyClipboard()? };
        if let Err(error) = replacement.transfer(u32::from(CF_UNICODETEXT.0)) {
            Self::restore_formats(previous)?;
            return Err(error);
        }
        // Closing commits the change and may synthesize text formats. Sample
        // the generation after that commit; also compare ownership on restore.
        drop(_lock);
        Ok(Some(Self {
            owner,
            sequence: unsafe { GetClipboardSequenceNumber() },
            previous,
        }))
    }

    fn snapshot() -> Result<Option<Vec<(u32, GlobalBlock)>>> {
        let mut previous = Vec::new();
        let mut total = 0usize;
        let mut format = 0;
        unsafe {
            loop {
                SetLastError(ERROR_SUCCESS);
                format = EnumClipboardFormats(format);
                if format == 0 {
                    ensure!(
                        GetLastError() == ERROR_SUCCESS,
                        "clipboard format enumeration failed"
                    );
                    return Ok(Some(previous));
                }
                if ![CF_UNICODETEXT, CF_TEXT, CF_OEMTEXT, CF_LOCALE]
                    .iter()
                    .any(|f| u32::from(f.0) == format)
                {
                    return Ok(None);
                }
                let handle = HGLOBAL(GetClipboardData(format)?.0);
                let len = GlobalSize(handle);
                total = total.saturating_add(len);
                if len == 0 || total > 8 * 1024 * 1024 {
                    return Ok(None);
                }
                let source = GlobalLock(handle).cast::<u8>();
                if source.is_null() {
                    return Ok(None);
                }
                let block = GlobalBlock::copy(slice::from_raw_parts(source, len));
                let _ = GlobalUnlock(handle);
                previous.push((format, block?));
            }
        }
    }

    fn restore_formats(previous: Vec<(u32, GlobalBlock)>) -> Result<()> {
        for (format, block) in previous {
            block.transfer(format)?;
        }
        Ok(())
    }

    pub(super) fn current(&self) -> bool {
        unsafe {
            GetClipboardOwner().ok() == Some(self.owner)
                && GetClipboardSequenceNumber() == self.sequence
        }
    }

    pub(super) fn restore(self) -> Result<()> {
        let deadline = Instant::now() + Duration::from_millis(300);
        let _lock = loop {
            match ClipboardLock::open(self.owner) {
                Ok(lock) => break lock,
                Err(e) if Instant::now() >= deadline => {
                    return Err(e).context("restore original clipboard")
                }
                Err(_) => thread::sleep(Duration::from_millis(4)),
            }
        };
        unsafe {
            if self.current() {
                EmptyClipboard()?;
                Self::restore_formats(self.previous)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{overlay::clipboard_owner, tests::FixtureWindow, Overlay};
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::*;
    fn write_fixture_clipboard(
        owner: HWND,
        previous_owner: Option<HWND>,
        text: &str,
    ) -> Result<()> {
        let _lock = ClipboardLock::open(owner)?;
        unsafe {
            match previous_owner {
                None => ensure!(
                    EnumClipboardFormats(0) == 0,
                    "use a fresh desktop with an empty clipboard"
                ),
                Some(expected) => ensure!(
                    GetClipboardOwner()? == expected,
                    "external clipboard mutation"
                ),
            }
            let raw: Vec<u8> = text
                .encode_utf16()
                .chain([0])
                .flat_map(u16::to_le_bytes)
                .collect();
            let block = GlobalBlock::copy(&raw)?;
            EmptyClipboard()?;
            block.transfer(u32::from(CF_UNICODETEXT.0))
        }
    }

    fn fixture_clipboard_has(owner: HWND, expected: &str) -> Result<()> {
        let _lock = ClipboardLock::open(owner)?;
        unsafe {
            let handle = HGLOBAL(GetClipboardData(u32::from(CF_UNICODETEXT.0))?.0);
            let data = GlobalLock(handle).cast::<u16>();
            ensure!(!data.is_null(), "clipboard data missing");
            let words = slice::from_raw_parts(data, GlobalSize(handle) / 2);
            let matches = words
                .iter()
                .copied()
                .take_while(|word| *word != 0)
                .eq(expected.encode_utf16());
            let _ = GlobalUnlock(handle);
            ensure!(matches, "clipboard text differs");
            Ok(())
        }
    }

    // This opt-in test requires an EMPTY clipboard. Its guard only clears test-
    // owned contents; it refuses to replace contents subsequently copied elsewhere.
    #[test]
    #[ignore = "requires a dedicated Windows desktop with an empty clipboard"]
    fn isolated_native_paste_replaces_selection_and_preserves_new_copy() -> Result<()> {
        let _overlay = Overlay::new()?;
        let owner = clipboard_owner();
        let edit = FixtureWindow::new(true, None)?;
        struct Clean(HWND, HWND);
        impl Drop for Clean {
            fn drop(&mut self) {
                if let Ok(_lock) = ClipboardLock::open(self.0) {
                    unsafe {
                        if GetClipboardOwner().is_ok_and(|hwnd| hwnd == self.0 || hwnd == self.1) {
                            let _ = EmptyClipboard();
                        }
                    }
                }
            }
        }
        write_fixture_clipboard(edit.0, None, "before")?;
        let _clean = Clean(owner, edit.0);
        let installed = ClipboardPaste::install(owner, "声写")?.context("paste required")?;
        unsafe {
            // EM_SETSEL selects "old" in the private native control.
            const EM_SETSEL: u32 = 0x00B1;
            SendMessageW(edit.0, EM_SETSEL, Some(WPARAM(1)), Some(LPARAM(4)));
            SendMessageW(edit.0, WM_PASTE, None, None);
            let mut text = [0; 64];
            let len = GetWindowTextW(edit.0, &mut text);
            assert_eq!(String::from_utf16(&text[..len as usize])?, "A声写Z");
        }
        installed.restore()?;
        fixture_clipboard_has(owner, "before").context("restoring the original clipboard")?;

        let installed = ClipboardPaste::install(owner, "next")?.context("paste required")?;
        write_fixture_clipboard(edit.0, Some(owner), "new copy")?;
        installed.restore()?;
        fixture_clipboard_has(owner, "new copy")
    }
}
