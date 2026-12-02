use crate::session::Mode;
use anyhow::{Context, Result};
use global_hotkey::{
    hotkey::{HotKey, Modifiers},
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
};

pub struct Shortcut {
    _registration: GlobalHotKeyManager,
    keys: Vec<Binding>,
}

struct Binding {
    mode: Mode,
    key: HotKey,
    hold: Hold,
}

impl Shortcut {
    pub fn register(keys: &[(Mode, HotKey)]) -> Result<Self> {
        let registration = GlobalHotKeyManager::new().context("创建全局快捷键管理器")?;
        for (_, key) in keys {
            registration
                .register(*key)
                .context("注册全局快捷键失败，请检查组合键是否已被占用")?;
        }
        Ok(Self {
            _registration: registration,
            keys: keys
                .iter()
                .map(|&(mode, key)| Binding {
                    mode,
                    key,
                    hold: Hold::default(),
                })
                .collect(),
        })
    }

    /// Called after each main-thread native event pump. Only the registered
    /// chords are observed, each with independent hold/release tracking.
    pub fn next(&mut self) -> Option<(Mode, HotKeyState)> {
        for binding in &mut self.keys {
            if binding.hold.pending_press {
                binding.hold.pending_press = false;
                if let Some(state) = binding.hold.press(false) {
                    return Some((binding.mode, state));
                }
            }
        }
        while let Ok(event) = GlobalHotKeyEvent::receiver().try_recv() {
            if let Some(transition) = dispatch(&mut self.keys, event) {
                return Some(transition);
            }
        }
        for binding in &mut self.keys {
            if binding.hold.down && physical_hold(binding.key) == Some(false) {
                if let Some(state) = binding.hold.release() {
                    return Some((binding.mode, state));
                }
            }
        }
        None
    }
}

fn dispatch(keys: &mut [Binding], event: GlobalHotKeyEvent) -> Option<(Mode, HotKeyState)> {
    let binding = keys.iter_mut().find(|b| b.key.id() == event.id)?;
    let transition = match event.state {
        HotKeyState::Pressed => binding.hold.press(cfg!(windows)),
        HotKeyState::Released => {
            // The Windows library posts releases from a separate polling
            // thread. A late release may belong to an earlier press.
            #[cfg(windows)]
            if physical_hold(binding.key) == Some(true) {
                return None;
            }
            binding.hold.release()
        }
    };
    transition.map(|state| (binding.mode, state))
}

#[derive(Default)]
struct Hold {
    down: bool,
    pending_press: bool,
}

impl Hold {
    fn press(&mut self, distinct_press: bool) -> Option<HotKeyState> {
        if self.down {
            // Windows uses MOD_NOREPEAT. Two presses indicate two holds, even
            // if the intermediate release fell between physical-state polls.
            if distinct_press {
                self.pending_press = true;
                return self.release();
            }
            return None;
        }
        self.down = true;
        Some(HotKeyState::Pressed)
    }

    fn release(&mut self) -> Option<HotKeyState> {
        if std::mem::take(&mut self.down) {
            Some(HotKeyState::Released)
        } else {
            None
        }
    }
}

// WM_HOTKEY supplies the actual virtual key chosen by Windows; this also
// covers keyboard-layout-specific keys (the Rust Code enum is not a VK).
#[cfg(windows)]
thread_local! {
    static WINDOWS_KEYS: std::cell::RefCell<std::collections::HashMap<u32, i32>> = std::cell::RefCell::new(std::collections::HashMap::new());
}

#[cfg(windows)]
pub fn observe_windows_hotkey(id: usize, lparam: isize) {
    let vk = ((lparam as usize >> 16) & 0xffff) as i32;
    WINDOWS_KEYS.with(|keys| keys.borrow_mut().insert(id as u32, vk));
}

#[cfg(windows)]
fn physical_hold(key: HotKey) -> Option<bool> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
    };
    let held = |vk: i32| unsafe { GetAsyncKeyState(vk) < 0 };
    for (modifier, vk) in [
        (Modifiers::SHIFT, VK_SHIFT),
        (Modifiers::CONTROL, VK_CONTROL),
        (Modifiers::ALT, VK_MENU),
    ] {
        if key.mods.contains(modifier) && !held(i32::from(vk.0)) {
            return Some(false);
        }
    }
    if key.mods.contains(Modifiers::META)
        && !held(i32::from(VK_LWIN.0))
        && !held(i32::from(VK_RWIN.0))
    {
        return Some(false);
    }
    WINDOWS_KEYS
        .with(|keys| keys.borrow().get(&key.id()).copied())
        .map(held)
}

#[cfg(target_os = "macos")]
fn physical_hold(key: HotKey) -> Option<bool> {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventSourceFlagsState(state: i32) -> u64;
    }
    // Carbon reports the primary key's release. Query only modifier flags to
    // finish when e.g. Control is released while Space is still down.
    let flags = unsafe { CGEventSourceFlagsState(0) }; // combined session state
    let required = [
        (Modifiers::SHIFT, 1 << 17),
        (Modifiers::CONTROL, 1 << 18),
        (Modifiers::ALT, 1 << 19),
        (Modifiers::META, 1 << 20),
    ];
    required
        .iter()
        .any(|(m, mask)| key.mods.contains(*m) && flags & mask == 0)
        .then_some(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interleaved_hotkeys_keep_independent_modes_and_releases() {
        let a: HotKey = "F8".parse().unwrap();
        let b: HotKey = "F9".parse().unwrap();
        let mut keys = vec![
            Binding {
                key: a,
                mode: Mode::Transcription,
                hold: Hold::default(),
            },
            Binding {
                key: b,
                mode: Mode::Translation,
                hold: Hold::default(),
            },
        ];
        for (key, mode, state) in [
            (a, Mode::Transcription, HotKeyState::Pressed),
            (b, Mode::Translation, HotKeyState::Pressed),
            (b, Mode::Translation, HotKeyState::Released),
            (a, Mode::Transcription, HotKeyState::Released),
        ] {
            assert_eq!(
                dispatch(
                    &mut keys,
                    GlobalHotKeyEvent {
                        id: key.id(),
                        state
                    }
                ),
                Some((mode, state))
            );
        }
        assert!(!keys[0].hold.down && !keys[1].hold.down);
        assert_eq!(
            dispatch(
                &mut keys,
                GlobalHotKeyEvent {
                    id: a.id(),
                    state: HotKeyState::Released
                }
            ),
            None
        );
    }

    #[test]
    fn releases_once_when_native_release_follows_early_modifier_release() {
        let mut hold = Hold::default();
        assert_eq!(hold.press(false), Some(HotKeyState::Pressed));
        assert_eq!(hold.press(false), None);
        assert_eq!(hold.release(), Some(HotKeyState::Released));
        assert_eq!(hold.release(), None);
        assert_eq!(hold.press(false), Some(HotKeyState::Pressed));
    }

    #[test]
    fn windows_distinct_presses_split_even_before_release_delivery() {
        let mut hold = Hold::default();
        assert_eq!(hold.press(true), Some(HotKeyState::Pressed));
        assert_eq!(hold.press(true), Some(HotKeyState::Released));
        assert!(hold.pending_press);
        assert_eq!(hold.press(false), Some(HotKeyState::Pressed));
    }
}
