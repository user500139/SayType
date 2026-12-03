use anyhow::{ensure, Context, Result};
use std::mem::size_of;
use windows::{
    core::{Interface, BSTR},
    Win32::{
        Foundation::*,
        System::{
            Com::{CoCreateInstance, CLSCTX_INPROC_SERVER},
            Variant::{VariantClear, VariantToBoolean, VT_BOOL},
        },
        UI::{Accessibility::*, Input::KeyboardAndMouse::IsWindowEnabled, WindowsAndMessaging::*},
    },
};

pub struct Target {
    control: Control,
    pub(super) foreground: HWND,
    pub(super) rect: Option<RECT>,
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
    pub(super) fn check_available(&self) -> Result<()> {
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

    pub(super) fn check(&self) -> Result<()> {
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
    pub(super) fn native_edit(&self) -> Option<HWND> {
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

    pub(super) fn insert_background_value(&self, text: &str) -> Result<()> {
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
