#![cfg(windows)]

use std::ffi::c_void;
use veto::lifecycle::{self, State};

unsafe extern "C" {
    fn veto_plugin_instance() -> *mut c_void;
}

#[unsafe(no_mangle)]
pub extern "C" fn TMPluginGetInstance() -> *mut c_void {
    unsafe { veto_plugin_instance() }
}

#[unsafe(no_mangle)]
pub extern "C" fn veto_shield_art(length: &mut u32) -> *const u8 {
    static ART: &[u8] = include_bytes!("../shields.png");
    *length = ART.len() as u32;
    ART.as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn veto_badge_time(has_seconds: &mut bool) -> i32 {
    *has_seconds = true;
    match lifecycle::state_with_lock_seconds() {
        Ok((State::Stopped, _)) => -1,
        Ok((State::Running, _)) => 0,
        Ok((State::Locked(minutes), seconds)) => {
            *has_seconds = seconds.is_some();
            i32::try_from(seconds.unwrap_or(minutes)).unwrap_or(i32::MAX)
        }
        Ok((State::Incomplete, _)) | Err(_) => -2,
    }
}
