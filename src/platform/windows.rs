//! Win32 desktop integration. The event pump, UI Automation objects and window
//! live on the caller's main thread. The overlay never takes keyboard focus.
use crate::session::OverlayState;
use std::{
    cell::Cell,
    mem::size_of,
    slice, thread,
    time::{Duration, Instant},
};

use anyhow::{ensure, Context, Result};
use windows::{
    core::{w, Error as WinError, Interface, BSTR},
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{
            Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED},
            DataExchange::*,
            LibraryLoader::GetModuleHandleW,
            Memory::*,
            Ole::{CF_LOCALE, CF_OEMTEXT, CF_TEXT, CF_UNICODETEXT},
            Variant::{VariantClear, VariantToBoolean, VT_BOOL},
        },
        UI::{Accessibility::*, HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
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

pub struct Target {
    control: Control,
    foreground: HWND,
    rect: Option<RECT>,
    process_id: u32,
    text_snapshot: Option<TextSnapshot>,
}

struct TextSnapshot {
    before: String,
    prefix: String,
    suffix: String,
}

impl TextSnapshot {
    fn capture(element: &IUIAutomationElement) -> Result<Self> {
        unsafe {
            let value =
                element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)?;
            let before = value.CurrentValue()?.to_string();
            ensure!(
                before.len() <= 1024 * 1024,
                "text field exceeds snapshot limit"
            );
            if before.is_empty() {
                return Ok(Self {
                    before,
                    prefix: String::new(),
                    suffix: String::new(),
                });
            }
            let text =
                element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)?;
            let selection = text.GetSelection()?;
            ensure!(
                selection.Length()? == 1,
                "text field has no single insertion range"
            );
            let selected = selection.GetElement(0)?;
            let prefix = text.DocumentRange()?;
            prefix.MoveEndpointByRange(
                TextPatternRangeEndpoint_End,
                &selected,
                TextPatternRangeEndpoint_Start,
            )?;
            let suffix = text.DocumentRange()?;
            suffix.MoveEndpointByRange(
                TextPatternRangeEndpoint_Start,
                &selected,
                TextPatternRangeEndpoint_End,
            )?;
            let prefix = prefix.GetText(1024 * 1024)?.to_string();
            let suffix = suffix.GetText(1024 * 1024)?.to_string();
            let selected = selected.GetText(1024 * 1024)?.to_string();
            ensure!(
                format!("{prefix}{selected}{suffix}") == before,
                "text and value ranges disagree"
            );
            Ok(Self {
                before,
                prefix,
                suffix,
            })
        }
    }
}

enum Control {
    Automation(IUIAutomation, IUIAutomationElement),
    NativeEdit(HWND),
}

fn editable(element: &IUIAutomationElement) -> Result<bool> {
    unsafe {
        if !element.CurrentIsEnabled()?.as_bool() || element.CurrentIsPassword()?.as_bool() {
            return Ok(false);
        }
        let kind = element.CurrentControlType()?;
        if ![
            UIA_EditControlTypeId,
            UIA_DocumentControlTypeId,
            UIA_CustomControlTypeId,
        ]
        .contains(&kind)
        {
            return Ok(false);
        }
        if let Ok(value) =
            element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
        {
            return Ok(!value.CurrentIsReadOnly()?.as_bool());
        }
        // Rich-edit providers can expose only TextPattern. An unreported or
        // mixed read-only attribute is not evidence that editing is supported.
        let Ok(text) = element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
        else {
            return Ok(false);
        };
        let range = text.DocumentRange()?;
        let mut property = range.GetAttributeValue(UIA_IsReadOnlyAttributeId)?;
        let writable = property.Anonymous.Anonymous.vt == VT_BOOL
            && VariantToBoolean(&property).is_ok_and(|readonly| !readonly.as_bool());
        VariantClear(&mut property)?;
        Ok(writable)
    }
}

fn capture_automation() -> Result<Option<Control>> {
    unsafe {
        // Bound calls into a hung foreign application when UIA2 is available.
        let automation: IUIAutomation = match CoCreateInstance::<_, IUIAutomation2>(
            &CUIAutomation8,
            None,
            CLSCTX_INPROC_SERVER,
        ) {
            Ok(client) => {
                let _ = client.SetConnectionTimeout(750);
                let _ = client.SetTransactionTimeout(750);
                client.cast()?
            }
            Err(_) => CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?,
        };
        let element = automation
            .GetFocusedElement()
            .context("UI Automation GetFocusedElement")?;
        Ok(
            (element.CurrentHasKeyboardFocus()?.as_bool() && editable(&element)?)
                .then_some(Control::Automation(automation, element)),
        )
    }
}

/// A native edit HWND is also a stable, independently addressable focus target
/// when a legacy provider doesn't implement UI Automation's editable properties.
fn native_focused_edit(foreground: HWND) -> Option<HWND> {
    unsafe {
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        GetGUIThreadInfo(GetWindowThreadProcessId(foreground, None), &mut gui).ok()?;
        let hwnd = gui.hwndFocus;
        native_editable(hwnd, foreground).then_some(hwnd)
    }
}

fn native_editable(hwnd: HWND, parent: HWND) -> bool {
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool()
            || GetAncestor(hwnd, GA_ROOT) != parent
            || !IsWindowEnabled(hwnd).as_bool()
        {
            return false;
        }
        let mut name = [0; 128];
        let len = GetClassNameW(hwnd, &mut name);
        let name = String::from_utf16_lossy(&name[..len as usize]).to_ascii_lowercase();
        let style = GetWindowLongW(hwnd, GWL_STYLE);
        let native = name == "edit" || name.starts_with("richedit");
        native && style & (ES_PASSWORD | ES_READONLY) == 0
    }
}

pub fn capture() -> Result<Target> {
    unsafe {
        let foreground = GetForegroundWindow();
        ensure!(!foreground.is_invalid(), "no foreground window");
        let control = match capture_automation() {
            Ok(Some(control)) => control,
            Ok(None) => anyhow::bail!("focused control is not a writable text field"),
            Err(error) => {
                let hwnd = native_focused_edit(foreground)
                    .with_context(|| format!("could not confirm an editable target: {error:#}"))?;
                Control::NativeEdit(hwnd)
            }
        };
        ensure!(
            GetForegroundWindow() == foreground,
            "foreground window changed"
        );
        let rect = match &control {
            Control::Automation(_, element) => element.CurrentBoundingRectangle().ok(),
            Control::NativeEdit(hwnd) => {
                let mut rect = RECT::default();
                GetWindowRect(*hwnd, &mut rect).ok().map(|_| rect)
            }
        }
        .filter(|r| r.right > r.left && r.bottom > r.top);
        let mut process_id = 0;
        GetWindowThreadProcessId(foreground, Some(&mut process_id));
        let text_snapshot = match &control {
            Control::Automation(_, element) => TextSnapshot::capture(element).ok(),
            Control::NativeEdit(_) => None,
        };
        Ok(Target {
            control,
            foreground,
            rect,
            process_id,
            text_snapshot,
        })
    }
}

impl Target {
    fn check_available(&self) -> Result<()> {
        unsafe {
            let mut process_id = 0;
            GetWindowThreadProcessId(self.foreground, Some(&mut process_id));
            ensure!(
                process_id != 0 && process_id == self.process_id,
                "original window is unavailable"
            );
            let available = match &self.control {
                // A browser can expose a renderer-owned element beneath a
                // window owned by its main process. Keep the retained UIA identity.
                Control::Automation(_, element) => editable(element)?,
                Control::NativeEdit(hwnd) => native_editable(*hwnd, self.foreground),
            };
            ensure!(available, "original text field is no longer editable");
            Ok(())
        }
    }

    fn check(&self) -> Result<()> {
        unsafe {
            ensure!(
                GetForegroundWindow() == self.foreground,
                "foreground window changed"
            );
            let same = match &self.control {
                Control::Automation(automation, element) => {
                    let now = automation.GetFocusedElement()?;
                    automation.CompareElements(element, &now)?.as_bool() && editable(&now)?
                }
                Control::NativeEdit(saved) => native_focused_edit(self.foreground) == Some(*saved),
            };
            ensure!(
                same && GetForegroundWindow() == self.foreground,
                "focused text field changed"
            );
            Ok(())
        }
    }

    /// WM_PASTE is synchronous for a native Edit/RichEdit control. Never send
    /// it to an entire browser/host HWND representing many virtual UIA elements.
    fn native_edit(&self) -> Option<HWND> {
        let hwnd = match &self.control {
            Control::NativeEdit(hwnd) => *hwnd,
            Control::Automation(_, element) => unsafe { element.CurrentNativeWindowHandle().ok()? },
        };
        if !native_editable(hwnd, self.foreground) {
            return None;
        }
        match &self.control {
            Control::NativeEdit(saved) => (*saved == hwnd).then_some(hwnd),
            Control::Automation(automation, element) => unsafe {
                let native = automation.ElementFromHandle(hwnd).ok()?;
                automation
                    .CompareElements(element, &native)
                    .ok()?
                    .as_bool()
                    .then_some(hwnd)
            },
        }
    }

    fn insert_background_value(&self, text: &str) -> Result<()> {
        self.check_available()?;
        let Control::Automation(_, element) = &self.control else {
            anyhow::bail!("original text field does not support background insertion");
        };
        let snapshot = self
            .text_snapshot
            .as_ref()
            .context("original text selection is unavailable")?;
        unsafe {
            let value =
                element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)?;
            ensure!(
                !value.CurrentIsReadOnly()?.as_bool(),
                "original text field is read-only"
            );
            ensure!(
                value.CurrentValue()? == snapshot.before,
                "original text changed during transcription"
            );
            let updated =
                BSTR::from(format!("{}{text}{}", snapshot.prefix, snapshot.suffix).as_str());
            value
                .SetValue(&updated)
                .context("write to the original background text field")
        }
    }
}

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
        let owner = OVERLAY_HWND.with(Cell::get);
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

struct ClipboardPaste {
    owner: HWND,
    sequence: u32,
    previous: Vec<(u32, GlobalBlock)>,
}

impl ClipboardPaste {
    fn install(owner: HWND, text: &str) -> Result<Option<Self>> {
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

    fn current(&self) -> bool {
        unsafe {
            GetClipboardOwner().ok() == Some(self.owner)
                && GetClipboardSequenceNumber() == self.sequence
        }
    }

    fn restore(self) -> Result<()> {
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

const BAR_COUNT: usize = 11;
const METER_CLASS: windows::core::PCWSTR = w!("SayType.RecordingMeter.v1");
const SPINNER_TIMER: usize = 1;
thread_local! {
    static OVERLAY_HWND: Cell<HWND> = Cell::new(HWND::default());
    static BARS: Cell<[f32; BAR_COUNT]> = const { Cell::new([0.0; BAR_COUNT]) };
    static SPINNER_STEP: Cell<Option<u8>> = const { Cell::new(None) };
    static OVERLAY_STATE: Cell<OverlayState> = const { Cell::new(OverlayState::Recording) };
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

    struct FixtureWindow(HWND);

    impl FixtureWindow {
        fn new(edit: bool, parent: Option<HWND>) -> Result<Self> {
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
        let overlay = Overlay::new()?;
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
        let _clean = Clean(overlay.window, edit.0);
        let installed =
            ClipboardPaste::install(overlay.window, "声写")?.context("paste required")?;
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
        fixture_clipboard_has(overlay.window, "before")
            .context("restoring the original clipboard")?;

        let installed =
            ClipboardPaste::install(overlay.window, "next")?.context("paste required")?;
        write_fixture_clipboard(edit.0, Some(overlay.window), "new copy")?;
        installed.restore()?;
        fixture_clipboard_has(overlay.window, "new copy")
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
}
