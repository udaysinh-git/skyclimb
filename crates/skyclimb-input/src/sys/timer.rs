//! Waits that end close to a deadline: a high-resolution waitable timer (Windows 10 1803 and later)
//! for the bulk of the wait, then a short spin for the last fraction of a millisecond. `Sleep` rounds
//! up to the system timer tick (often 15.6 ms unless some process raised the timer resolution), which
//! is far too coarse for a pointer path sampled at 240 Hz.

use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE, SetWaitableTimer, TIMER_ALL_ACCESS, WaitForSingleObject,
};
use windows::core::PCWSTR;

/// The part of a wait left to spinning (the timer may wake a little late).
const SPIN: Duration = Duration::from_micros(400);

/// A high-resolution waitable timer owned by one thread at a time.
pub struct HiResTimer {
    handle: Option<HANDLE>,
}

// SAFETY: a waitable timer handle may be used from any thread; the struct is used by one at a time.
unsafe impl Send for HiResTimer {}

impl HiResTimer {
    /// A high-resolution timer, or a plain fallback (thread sleep) when the system has none.
    pub fn new() -> Self {
        let h = unsafe { CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0) };
        HiResTimer { handle: h.ok() }
    }

    /// True when the high-resolution timer exists (false: waits fall back to thread sleep).
    pub fn is_high_resolution(&self) -> bool {
        self.handle.is_some()
    }

    /// Waits until `deadline` (returns at once when it has passed).
    pub fn wait_until(&mut self, deadline: Instant) {
        let now = Instant::now();
        if deadline <= now {
            return;
        }
        let left = deadline - now;
        if left > SPIN {
            let bulk = left - SPIN;
            match self.handle {
                Some(h) => {
                    // Relative due time, negative, in 100 ns units.
                    let due = -((bulk.as_nanos() / 100).max(1) as i64);
                    let ok = unsafe { SetWaitableTimer(h, &due, 0, None, None, false) }.is_ok();
                    if ok {
                        unsafe { WaitForSingleObject(h, INFINITE) };
                    } else {
                        std::thread::sleep(bulk);
                    }
                }
                None => std::thread::sleep(bulk),
            }
        }
        while Instant::now() < deadline {
            std::hint::spin_loop();
            std::thread::yield_now();
        }
    }
}

impl Default for HiResTimer {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for HiResTimer {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
    }
}
