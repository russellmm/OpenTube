//! OS display/system wake lock while a video is actively playing.

pub fn set_prevent_sleep(active: bool) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Power::{
            SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
        };
        let flags = if active {
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED
        } else {
            ES_CONTINUOUS
        };
        // SAFETY: Standard Win32 power-state API taking a bitmask.
        unsafe {
            SetThreadExecutionState(flags);
        }
    }

    #[cfg(not(windows))]
    {
        let _ = active;
    }
}
