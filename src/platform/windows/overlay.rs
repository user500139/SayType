use super::Target;
use crate::session::OverlayState;
use anyhow::{Context, Result};
use std::{
    cell::Cell,
    mem::size_of,
    time::{Duration, Instant},
};
use windows::{
    core::{w, Error as WinError},
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
    },
};

const BAR_COUNT: usize = 11;
const METER_CLASS: windows::core::PCWSTR = w!("SayType.RecordingMeter.v1");
const SPINNER_TIMER: usize = 1;
thread_local! {
    static OVERLAY_HWND: Cell<HWND> = Cell::new(HWND::default());
    static BARS: Cell<[f32; BAR_COUNT]> = const { Cell::new([0.0; BAR_COUNT]) };
    static SPINNER_STEP: Cell<Option<u8>> = const { Cell::new(None) };
    static OVERLAY_STATE: Cell<OverlayState> = const { Cell::new(OverlayState::Recording) };
}

pub(super) fn clipboard_owner() -> HWND {
    OVERLAY_HWND.get()
}

pub struct Overlay {
    window: HWND,
    visible: bool,
    last_frame: Instant,
}

impl Overlay {
    pub fn new() -> Result<Self> {
        unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None)?.0);
            let cls = WNDCLASSW {
                lpfnWndProc: Some(overlay_proc),
                hInstance: instance,
                lpszClassName: METER_CLASS,
                ..Default::default()
            };
            if RegisterClassW(&cls) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(WinError::from_win32()).context("register recording overlay");
            }
            let window = CreateWindowExW(
                WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST
                    | WS_EX_LAYERED
                    | WS_EX_TRANSPARENT,
                METER_CLASS,
                w!("SayType"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )?;
            let overlay = Self {
                window,
                visible: false,
                last_frame: Instant::now(),
            };
            SetLayeredWindowAttributes(window, COLORREF(0), 239, LWA_ALPHA)?;
            OVERLAY_HWND.with(|cell| cell.set(window));
            Ok(overlay)
        }
    }

    pub fn show(&mut self, target: Option<&Target>, state: OverlayState) {
        unsafe {
            let foreground = target
                .map(|t| t.foreground)
                .unwrap_or_else(|| GetForegroundWindow());
            let monitor = match target.and_then(|t| t.rect) {
                Some(rect) => MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST),
                None => MonitorFromWindow(foreground, MONITOR_DEFAULTTOPRIMARY),
            };
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !GetMonitorInfoW(monitor, &mut info).as_bool() {
                return;
            }
            let dpi_window = if self.visible {
                self.window
            } else {
                foreground
            };
            let dpi = GetDpiForWindow(dpi_window).max(96) as i32;
            let transcribing = state != OverlayState::Recording;
            OVERLAY_STATE.set(state);
            let width = if transcribing { 152 } else { 112 } * dpi / 96;
            let height = 40 * dpi / 96;
            let mut previous = RECT::default();
            let (x, y) = if self.visible && GetWindowRect(self.window, &mut previous).is_ok() {
                ((previous.left + previous.right - width) / 2, previous.top)
            } else {
                overlay_position(info.rcWork, width, height, 22 * dpi / 96)
            };
            let shape = CreateRoundRectRgn(0, 0, width + 1, height + 1, height, height);
            if !shape.is_invalid() && SetWindowRgn(self.window, Some(shape), false) == 0 {
                let _ = DeleteObject(shape.into());
            }
            BARS.with(|bars| bars.set([0.0; BAR_COUNT]));
            let _ = KillTimer(Some(self.window), SPINNER_TIMER);
            SPINNER_STEP.with(|step| step.set(transcribing.then_some(0)));
            self.visible = SetWindowPos(
                self.window,
                Some(HWND_TOPMOST),
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
            .is_ok();
            self.last_frame = Instant::now();
            if self.visible && transcribing {
                SetTimer(Some(self.window), SPINNER_TIMER, 80, None);
            }
            let _ = InvalidateRect(Some(self.window), None, false);
        }
    }

    pub fn level(&mut self, level: f32) {
        if !self.visible
            || SPINNER_STEP.with(|step| step.get().is_some())
            || self.last_frame.elapsed() < Duration::from_millis(32)
        {
            return;
        }
        self.last_frame = Instant::now();
        BARS.with(|stored| {
            let mut bars = stored.get();
            bars.rotate_left(1);
            let previous = bars[BAR_COUNT - 2];
            let new = level.clamp(0.0, 1.0);
            let blend = if new >= previous { 0.8 } else { 0.45 };
            bars[BAR_COUNT - 1] = previous + (new - previous) * blend;
            stored.set(bars);
        });
        unsafe {
            let _ = InvalidateRect(Some(self.window), None, false);
        }
    }

    pub fn hide(&mut self) {
        self.visible = false;
        unsafe {
            let _ = KillTimer(Some(self.window), SPINNER_TIMER);
            SPINNER_STEP.with(|step| step.set(None));
            let _ = ShowWindow(self.window, SW_HIDE);
        }
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        self.hide();
        OVERLAY_HWND.with(|cell| cell.set(HWND::default()));
        unsafe {
            let _ = DestroyWindow(self.window);
        }
    }
}

fn overlay_position(work: RECT, width: i32, height: i32, margin: i32) -> (i32, i32) {
    (
        work.left + (work.right - work.left - width) / 2,
        work.bottom - margin - height,
    )
}

unsafe extern "system" fn overlay_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_TIMER if wparam.0 == SPINNER_TIMER => {
            SPINNER_STEP.with(|step| {
                if let Some(frame) = step.get() {
                    step.set(Some((frame + 1) % 12));
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_PAINT => {
            unsafe { paint_meter(hwnd) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe fn paint_meter(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        let mut rect = RECT::default();
        if !dc.is_invalid() && GetClientRect(hwnd, &mut rect).is_ok() {
            let brush = GetStockObject(DC_BRUSH);
            let previous_brush = SelectObject(dc, brush);
            let previous_pen = SelectObject(dc, GetStockObject(NULL_PEN));
            SetDCBrushColor(dc, COLORREF(0x00262221));
            FillRect(dc, &rect, HBRUSH(brush.0));
            SetDCBrushColor(dc, COLORREF(0x00F2F9F6));
            let height = rect.bottom - rect.top;
            if let Some(step) = SPINNER_STEP.with(Cell::get) {
                paint_transcribing(dc, rect, step);
            } else {
                let gap = (height / 6).max(3);
                let bar_width = (height / 12).max(2);
                let left = (rect.right - ((BAR_COUNT as i32 - 1) * gap + bar_width)) / 2;
                for (idx, amplitude) in BARS.with(Cell::get).iter().enumerate() {
                    let h = bar_width + (height as f32 * 0.58 * amplitude) as i32;
                    let x = left + idx as i32 * gap;
                    let y = (height - h) / 2;
                    let _ = RoundRect(dc, x, y, x + bar_width, y + h, bar_width, bar_width);
                }
            }
            SelectObject(dc, previous_brush);
            SelectObject(dc, previous_pen);
        }
        let _ = EndPaint(hwnd, &ps);
    }
}

unsafe fn paint_transcribing(dc: HDC, rect: RECT, step: u8) {
    unsafe {
        let height = rect.bottom - rect.top;
        let font = CreateFontW(
            -13 * height / 40,
            0,
            0,
            0,
            FW_MEDIUM.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            DEFAULT_PITCH.0 as u32,
            w!("Microsoft YaHei UI"),
        );
        let previous_font = SelectObject(dc, font.into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0x00FFFFFF));
        let label = if OVERLAY_STATE.get() == OverlayState::Translating {
            "正在翻译…"
        } else {
            "正在转写…"
        };
        let mut text: Vec<u16> = label.encode_utf16().collect();
        let mut text_rect = RECT::default();
        DrawTextW(dc, &mut text, &mut text_rect, DT_CALCRECT | DT_SINGLELINE);
        let spinner_width = 16 * height / 40;
        let gap = 8 * height / 40;
        let left = (rect.right - text_rect.right - spinner_width - gap) / 2;
        let cx = left + spinner_width / 2;
        let cy = height / 2;
        let radius = 6.0 * height as f32 / 40.0;
        let dot = (height / 20).max(2);
        for i in 0..12u8 {
            let angle = i as f32 * std::f32::consts::TAU / 12.0;
            let fade = (step + 12 - i) % 12;
            let shade = 245 - fade as u32 * 14;
            SetDCBrushColor(dc, COLORREF(shade * 0x00010101));
            let x = cx + (angle.sin() * radius).round() as i32 - dot / 2;
            let y = cy - (angle.cos() * radius).round() as i32 - dot / 2;
            let _ = Ellipse(dc, x, y, x + dot, y + dot);
        }
        text_rect.left = left + spinner_width + gap;
        text_rect.right = rect.right;
        text_rect.top = 0;
        text_rect.bottom = height;
        DrawTextW(
            dc,
            &mut text,
            &mut text_rect,
            DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
        );
        SelectObject(dc, previous_font);
        let _ = DeleteObject(font.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overlay_window_is_hidden_and_ignores_mouse_and_activation() -> Result<()> {
        let mut overlay = Overlay::new()?;
        unsafe {
            assert!(!IsWindowVisible(overlay.window).as_bool());
            let style = WINDOW_EX_STYLE(GetWindowLongW(overlay.window, GWL_EXSTYLE) as u32);
            assert!(style.contains(WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW));
            assert_eq!(
                SendMessageW(overlay.window, WM_NCHITTEST, None, None),
                LRESULT(HTTRANSPARENT as isize)
            );
            assert_eq!(
                SendMessageW(overlay.window, WM_MOUSEACTIVATE, None, None),
                LRESULT(MA_NOACTIVATE as isize)
            );
            overlay.show(None, OverlayState::Recording);
            let mut recording = RECT::default();
            GetWindowRect(overlay.window, &mut recording)?;
            overlay.show(None, OverlayState::Transcribing);
            let mut transcribing = RECT::default();
            GetWindowRect(overlay.window, &mut transcribing)?;
            assert!(IsWindowVisible(overlay.window).as_bool());
            assert_ne!(GetForegroundWindow(), overlay.window);
            assert_eq!(recording.top, transcribing.top);
            assert!(
                (recording.left + recording.right - transcribing.left - transcribing.right).abs()
                    <= 1
            );
            assert_eq!(SPINNER_STEP.with(Cell::get), Some(0));
            SendMessageW(overlay.window, WM_TIMER, Some(WPARAM(SPINNER_TIMER)), None);
            assert_eq!(SPINNER_STEP.with(Cell::get), Some(1));
            overlay.show(None, OverlayState::Translating);
            let mut translating = RECT::default();
            GetWindowRect(overlay.window, &mut translating)?;
            assert_eq!(transcribing, translating);
            assert_eq!(OVERLAY_STATE.get(), OverlayState::Translating);
            assert_eq!(SPINNER_STEP.with(Cell::get), Some(0));
            assert_ne!(GetForegroundWindow(), overlay.window);
            overlay.hide();
            assert!(!IsWindowVisible(overlay.window).as_bool());
            assert_eq!(SPINNER_STEP.with(Cell::get), None);
            overlay.show(None, OverlayState::Recording);
            assert_eq!(SPINNER_STEP.with(Cell::get), None);
            overlay.hide();
        }
        Ok(())
    }

    #[test]
    fn placement_uses_work_area_origin_on_secondary_displays() {
        let work = RECT {
            left: -1600,
            top: -100,
            right: 0,
            bottom: 760,
        };
        assert_eq!(overlay_position(work, 120, 40, 24), (-860, 696));
    }
}
