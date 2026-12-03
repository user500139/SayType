//! AppKit and Accessibility adapter. All handles stay on the main event-loop thread.
use crate::session::OverlayState;
use anyhow::{anyhow, Result};
use std::ffi::{c_char, c_void, CStr};
use std::ptr::{self, NonNull};

unsafe extern "C" {
    fn st_mac_init() -> *const c_char;
    fn st_mac_pump();
    fn st_mac_microphone_ready() -> *const c_char;
    fn st_mac_capture(target: *mut *mut c_void, chrome_script: *const c_char) -> *const c_char;
    fn st_mac_insert(target: *mut c_void, text: *const u8, length: usize) -> *const c_char;
    fn st_mac_target_diagnostics(target: *mut c_void) -> *const c_char;
    fn st_mac_release(object: *mut c_void);
    fn st_mac_overlay_new() -> *mut c_void;
    fn st_mac_overlay_show(overlay: *mut c_void, target: *mut c_void, state: u32);
    fn st_mac_overlay_level(overlay: *mut c_void, level: f32);
    fn st_mac_overlay_hide(overlay: *mut c_void);
}

fn check(error: *const c_char) -> Result<()> {
    if error.is_null() {
        return Ok(());
    }
    // The bridge only returns null or a pointer to a static C string.
    Err(anyhow!(
        "{}",
        unsafe { CStr::from_ptr(error) }.to_string_lossy()
    ))
}

pub fn init() -> Result<()> {
    check(unsafe { st_mac_init() })
}

pub fn pump() {
    unsafe { st_mac_pump() }
}

pub fn microphone_ready() -> Result<()> {
    check(unsafe { st_mac_microphone_ready() })
}

struct NativeObject(NonNull<c_void>);

impl NativeObject {
    fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }
}

impl Drop for NativeObject {
    fn drop(&mut self) {
        // Every handle returned by the bridge owns one retain.
        unsafe { st_mac_release(self.0.as_ptr()) };
    }
}

pub struct Target(NativeObject);

pub fn capture() -> Result<Target> {
    let mut raw = ptr::null_mut();
    let chrome_editor = concat!(include_str!("../../native/macos/chrome_editor.js"), "\0");
    check(unsafe { st_mac_capture(&mut raw, chrome_editor.as_ptr().cast()) })?;
    Ok(Target(NativeObject(NonNull::new(raw).ok_or_else(
        || anyhow!("Cannot identify the focused control"),
    )?)))
}

pub fn insert(target: &Target, text: &str) -> Result<()> {
    check(unsafe { st_mac_insert(target.0.as_ptr(), text.as_ptr(), text.len()) })
}

pub fn target_diagnostics(target: &Target) -> String {
    unsafe { CStr::from_ptr(st_mac_target_diagnostics(target.0.as_ptr())) }
        .to_string_lossy()
        .into_owned()
}

pub struct Overlay(NativeObject);

impl Overlay {
    pub fn new() -> Result<Self> {
        let raw = NonNull::new(unsafe { st_mac_overlay_new() })
            .ok_or_else(|| anyhow!("Cannot create recording overlay"))?;
        Ok(Self(NativeObject(raw)))
    }

    pub fn show(&mut self, target: Option<&Target>, state: OverlayState) {
        let target = target.map_or(ptr::null_mut(), |t| t.0.as_ptr());
        let state = match state {
            OverlayState::Recording => 0,
            OverlayState::Transcribing => 1,
            OverlayState::Translating => 2,
        };
        unsafe { st_mac_overlay_show(self.0.as_ptr(), target, state) };
    }

    pub fn level(&mut self, level: f32) {
        unsafe { st_mac_overlay_level(self.0.as_ptr(), level) };
    }

    pub fn hide(&mut self) {
        unsafe { st_mac_overlay_hide(self.0.as_ptr()) };
    }
}
