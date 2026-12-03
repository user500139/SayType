use super::{capture, init, insert, pump};
use anyhow::{ensure, Context, Result};
use std::{thread, time::Duration};
use windows::{
    core::w,
    Win32::{
        Foundation::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{Input::KeyboardAndMouse::SetFocus, WindowsAndMessaging::*},
    },
};

pub(super) struct FixtureWindow(pub(super) HWND);

impl FixtureWindow {
    pub(super) fn new(edit: bool, parent: Option<HWND>) -> Result<Self> {
        unsafe {
            let class = if edit { w!("EDIT") } else { w!("STATIC") };
            let style = if parent.is_some() {
                WS_VISIBLE | WS_CHILD | WS_BORDER
            } else {
                WS_OVERLAPPEDWINDOW
            };
            Ok(Self(CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class,
                w!("AoldZ"),
                style,
                16,
                16,
                240,
                100,
                parent,
                None,
                Some(HINSTANCE(GetModuleHandleW(None)?.0)),
                None,
            )?))
        }
    }
}

impl Drop for FixtureWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

#[test]
#[ignore = "requires an interactive isolated Windows desktop with UI Automation"]
fn isolated_focus_switch_writes_original_edit_in_same_window() -> Result<()> {
    use std::sync::mpsc::{channel, sync_channel, SyncSender, TryRecvError};

    init()?;
    let (started, ready) = channel();
    let (commands, incoming) = channel::<SyncSender<()>>();
    let worker = thread::spawn(move || -> Result<()> {
        let parent = FixtureWindow::new(false, None)?;
        let first = FixtureWindow::new(true, Some(parent.0))?;
        let second = FixtureWindow::new(true, Some(parent.0))?;
        unsafe {
            let _ = ShowWindow(parent.0, SW_SHOW);
            let _ = SetForegroundWindow(parent.0);
            let _ = SetFocus(Some(first.0));
            SendMessageW(first.0, 0x00B1, Some(WPARAM(1)), Some(LPARAM(4)));
        }
        started.send(parent.0 .0 as usize)?;
        loop {
            pump();
            match incoming.try_recv() {
                Ok(ack) => {
                    unsafe {
                        let _ = SetFocus(Some(second.0));
                    }
                    let _ = ack.send(());
                }
                Err(TryRecvError::Disconnected) => return Ok(()),
                Err(TryRecvError::Empty) => thread::sleep(Duration::from_millis(2)),
            }
        }
    });
    let result = (|| -> Result<()> {
        let parent = ready.recv_timeout(Duration::from_secs(3))?;
        ensure!(
            unsafe { GetForegroundWindow().0 as usize } == parent,
            "fixture needs the foreground"
        );
        let target = capture()?;
        target.check()?;
        let (ack, switched) = sync_channel(1);
        commands.send(ack)?;
        switched.recv_timeout(Duration::from_secs(3))?;
        ensure!(
            unsafe { GetForegroundWindow().0 as usize } == parent,
            "fixture lost foreground"
        );
        ensure!(target.check().is_err(), "stale target was accepted");
        target.check_available()?;
        let second = capture()?;
        insert(&target, "声写")?;
        second.check()?;
        unsafe {
            let original = target.native_edit().context("original native edit")?;
            let other = second.native_edit().context("second native edit")?;
            let mut text = [0; 64];
            let len = GetWindowTextW(original, &mut text);
            assert_eq!(String::from_utf16(&text[..len as usize])?, "A声写Z");
            let len = GetWindowTextW(other, &mut text);
            assert_eq!(String::from_utf16(&text[..len as usize])?, "AoldZ");
        }
        Ok(())
    })();
    drop(commands);
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("fixture window thread panicked"))??;
    result
}
