//! Where the user's own pointer was: a few seconds of positions, so "this" and "that" can be resolved
//! for the moment the word was spoken.
//!
//! One thread polls GetCursorPos about 30 times a second for as long as `serve` runs. Only changes are
//! kept, each with a monotonic and a wall-clock time, in memory only (never logged or written). No
//! hooks, and keys are never looked at. While the session is locked GetCursorPos fails and nothing is
//! recorded.
//!
//! With `serve --test-control`, mcp-check can switch the ring to test points (control message
//! `testpoint X Y PID`): the poller then stops recording the real pointer, and a point is resolved only
//! when the window under it belongs to that process.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::paths::wall_ms;
use crate::sys::win32;

/// How far back a word time may point.
pub const KEEP: Duration = Duration::from_secs(5);
const TICK: Duration = Duration::from_millis(33);
/// A spoken word's time may be a little ahead of this clock.
const AHEAD_MS: u64 = 1000;
const MAX_SAMPLES: usize = 400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sample {
    at: Instant,
    wall: u64,
    x: i32,
    y: i32,
}

#[derive(Default)]
struct State {
    buf: VecDeque<Sample>,
    /// Test points only, resolved only over windows of this process.
    test_pid: Option<u32>,
}

#[derive(Default)]
pub struct Ring {
    s: Mutex<State>,
}

impl Ring {
    fn push_at(&self, at: Instant, wall: u64, x: i32, y: i32) {
        let Ok(mut s) = self.s.lock() else { return };
        if s.buf.back().is_some_and(|l| (l.x, l.y) == (x, y)) {
            return;
        }
        s.buf.push_back(Sample { at, wall, x, y });
        // Keep everything inside KEEP, plus the newest sample before it (the position at the horizon).
        while s.buf.len() > 1 && (s.buf.len() > MAX_SAMPLES || s.buf[1].at.elapsed() > KEEP) {
            s.buf.pop_front();
        }
    }

    /// Records a real pointer position (ignored in test mode).
    pub fn record(&self, x: i32, y: i32) {
        if self.test_pid().is_some() {
            return;
        }
        self.push_at(Instant::now(), wall_ms(), x, y);
    }

    /// Switches to test points for good and records one.
    #[cfg(any(test, feature = "test-control"))]
    pub fn test_point(&self, x: i32, y: i32, pid: u32) {
        if let Ok(mut s) = self.s.lock() {
            if s.test_pid != Some(pid) {
                s.buf.clear();
            }
            s.test_pid = Some(pid);
        }
        self.push_at(Instant::now(), wall_ms(), x, y);
    }

    pub fn test_pid(&self) -> Option<u32> {
        self.s.lock().ok().and_then(|s| s.test_pid)
    }

    /// The pointer position at wall-clock `at_ms` (milliseconds since the Unix epoch), or now.
    pub fn at(&self, at_ms: Option<u64>) -> Result<(i32, i32), String> {
        let now = Instant::now();
        let when = match at_ms {
            None => now,
            Some(ms) => {
                let wall = wall_ms();
                if ms > wall + AHEAD_MS {
                    return Err(format!("at_ms is {} ms in the future", ms - wall));
                }
                let back = Duration::from_millis(wall.saturating_sub(ms));
                if back > KEEP {
                    return Err(format!(
                        "at_ms is {} ms ago; the pointer history keeps {} s",
                        back.as_millis(),
                        KEEP.as_secs()
                    ));
                }
                now.checked_sub(back).unwrap_or(now)
            }
        };
        let s = self.s.lock().map_err(|_| "pointer history unavailable")?;
        match s.buf.iter().rev().find(|p| p.at <= when) {
            Some(p) => Ok((p.x, p.y)),
            None if s.buf.is_empty() => Err("no pointer position recorded yet (the session may be locked)".into()),
            None => Err("no pointer position recorded that early".into()),
        }
    }
}

/// Starts the poller. It runs for the life of the process.
pub fn start(ring: Arc<Ring>) {
    let _ = thread::Builder::new().name("skyclimb-cursor".into()).spawn(move || {
        loop {
            thread::sleep(TICK);
            if ring.test_pid().is_some() {
                continue;
            }
            if let Some((x, y)) = win32::cursor_pos() {
                ring.record(x, y);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_up_by_wall_time() {
        let r = Ring::default();
        assert!(r.at(None).is_err());
        let now = Instant::now();
        let wall = wall_ms();
        r.push_at(now - Duration::from_millis(2000), wall - 2000, 10, 10);
        r.push_at(now - Duration::from_millis(1000), wall - 1000, 20, 20);
        r.push_at(now - Duration::from_millis(1000), wall - 1000, 20, 20); // unchanged: not stored
        r.push_at(now - Duration::from_millis(100), wall - 100, 30, 30);
        assert_eq!(r.at(None), Ok((30, 30)));
        assert_eq!(r.at(Some(wall - 1500)), Ok((10, 10)));
        assert_eq!(r.at(Some(wall - 900)), Ok((20, 20)));
        assert!(r.at(Some(wall - 3000)).unwrap_err().contains("that early"));
        assert!(r.at(Some(wall - 9000)).unwrap_err().contains("keeps 5 s"));
        assert!(r.at(Some(wall + 5000)).unwrap_err().contains("future"));
        assert_eq!(r.s.lock().unwrap().buf.len(), 3);
    }

    #[test]
    fn old_samples_go_but_the_horizon_stays() {
        let r = Ring::default();
        let now = Instant::now();
        let wall = wall_ms();
        r.push_at(now - Duration::from_secs(9), wall - 9000, 1, 1);
        r.push_at(now - Duration::from_secs(8), wall - 8000, 2, 2);
        r.push_at(now - Duration::from_secs(1), wall - 1000, 3, 3);
        // (2,2) is the position at the 5 s horizon; (1,1) is gone.
        assert_eq!(r.s.lock().unwrap().buf.len(), 2);
        assert_eq!(r.at(Some(wall - 4000)), Ok((2, 2)));
    }

    #[test]
    fn test_mode_ignores_the_real_pointer() {
        let r = Ring::default();
        r.record(5, 5);
        r.test_point(100, 200, 42);
        r.record(7, 7);
        assert_eq!(r.at(None), Ok((100, 200)));
        assert_eq!(r.test_pid(), Some(42));
    }
}
