//! Where events go: the real desktop (`Live`) or a recorder (`DryRun`).

use crate::chord::{Layout, UsLayout};
use crate::event::{Held, InputEvent};
use crate::guard::{Snapshot, Target};
use crate::mouse::{MouseEnv, Point};
use crate::stop::StopSignal;
use crate::{sys, takeover};
use serde::Serialize;
use std::cell::RefCell;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

thread_local! {
    /// The live backend's gesture timer, one per sending thread.
    static TIMER: RefCell<Option<sys::timer::HiResTimer>> = const { RefCell::new(None) };
}

/// Clipboard contents captured before a paste. Only formats backed by plain memory are kept;
/// GDI handle formats (bitmaps, metafiles, palettes) and owner-drawn formats are listed in
/// `skipped`. Synthesised duplicates (CF_TEXT next to CF_UNICODETEXT) are not stored because
/// Windows recreates them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ClipSaved {
    pub formats: Vec<(u32, Vec<u8>)>,
    pub skipped: Vec<u32>,
    pub bytes: usize,
}

/// Everything the injector needs from the platform.
pub trait Backend: Send {
    fn name(&self) -> &'static str;
    /// Send events; returns how many Windows inserted. Must update `held` with the inserted prefix.
    fn send(&mut self, events: &[InputEvent]) -> Result<usize, String>;
    fn held(&self) -> Held;
    /// Release every key and button held, without any guard. Returns events sent.
    fn release_all(&mut self) -> usize;
    fn snapshot(&mut self, target: &Target, point: Option<Point>) -> Snapshot;
    /// Layout of the thread that will receive the keys.
    fn layout(&mut self) -> Box<dyn Layout>;
    fn mouse_env(&mut self) -> MouseEnv;
    fn cursor(&mut self) -> Option<Point>;
    fn set_cursor(&mut self, p: Point);
    fn sleep(&mut self, d: Duration);
    /// Waits until `start + at`: one step of a gesture's schedule. The live backend uses a
    /// high-resolution waitable timer; `sleep` would round up to the system tick.
    fn pace(&mut self, start: Instant, at: Duration) {
        let now = Instant::now();
        if start + at > now {
            self.sleep(start + at - now);
        }
    }
    fn clip_save(&mut self) -> Result<ClipSaved, String>;
    /// Put text on the clipboard; returns the clipboard sequence number afterwards.
    fn clip_set_text(&mut self, text: &str, exclude_from_history: bool) -> Result<u32, String>;
    fn clip_seq(&mut self) -> u32;
    fn clip_restore(&mut self, saved: &ClipSaved) -> Result<(), String>;
    /// Saves the clipboard and puts `text` there in one clipboard session. Returns what was saved
    /// and the sequence number of our text.
    fn clip_swap(&mut self, text: &str, exclude_from_history: bool) -> Result<(ClipSaved, u32), String>;
    /// Puts `saved` back only while the clipboard still holds our text (sequence `seq`), checked and
    /// done in one clipboard session. Ok(false): someone copied meanwhile, nothing was touched.
    fn clip_restore_if(&mut self, saved: &ClipSaved, seq: u32) -> Result<bool, String>;
}

/// Modifiers that are down but not held by us. Left/right variants count as the generic key.
pub fn foreign_modifiers(down: &[u16], held: &[u16]) -> Vec<u16> {
    let generic = |vk: u16| match vk {
        0xA0 | 0xA1 => 0x10,
        0xA2 | 0xA3 => 0x11,
        0xA4 | 0xA5 => 0x12,
        0x5C => 0x5B,
        v => v,
    };
    let held: Vec<u16> = held.iter().map(|v| generic(*v)).collect();
    let mut out: Vec<u16> = down.iter().map(|v| generic(*v)).filter(|v| !held.contains(v)).collect();
    out.sort();
    out.dedup();
    out
}

// ---------------------------------------------------------------------------------------------
// Live

static LIVE_HELD: Mutex<Held> = Mutex::new(Held::new_const());

fn live_held() -> MutexGuard<'static, Held> {
    LIVE_HELD.lock().unwrap_or_else(|p| p.into_inner())
}

fn live_send(events: &[InputEvent]) -> Result<usize, String> {
    if events.is_empty() {
        return Ok(0);
    }
    let (inserted, err) = sys::send_input(events);
    live_held().apply(&events[..inserted.min(events.len())]);
    takeover::note_sent(&events[..inserted.min(events.len())]);
    match err {
        Some(e) if inserted == 0 => Err(e),
        _ => Ok(inserted),
    }
}

pub(crate) fn live_release_all() -> usize {
    let rel = live_held().release_events();
    if rel.is_empty() {
        return 0;
    }
    let n = live_send(&rel).unwrap_or(0);
    // Keys that could not be released (secure desktop, UIPI) stay recorded as held, so the next
    // release (the next operation, a stop, or the exit path) tries them again.
    n
}

/// The real desktop. All `Live` values share one process-wide held-key set, so a stop from any
/// thread can release what any injector pressed.
#[derive(Default)]
pub struct Live;

/// The keyboard layout of the current foreground thread, as the live backend uses it.
pub fn live_layout() -> Box<dyn Layout> {
    Box::new(LiveLayout(sys::foreground_layout()))
}

struct LiveLayout(isize);

impl Layout for LiveLayout {
    fn vk_for_char(&self, c: char) -> Option<(u16, u8)> {
        let mut buf = [0u16; 2];
        if c.encode_utf16(&mut buf).len() != 1 {
            return None;
        }
        sys::vk_key_scan(buf[0], self.0)
    }
    fn scan_for_vk(&self, vk: u16) -> u16 {
        sys::scan_for_vk(vk, self.0)
    }
}

impl Backend for Live {
    fn name(&self) -> &'static str {
        "live"
    }
    fn send(&mut self, events: &[InputEvent]) -> Result<usize, String> {
        live_send(events)
    }
    fn held(&self) -> Held {
        live_held().clone()
    }
    fn release_all(&mut self) -> usize {
        live_release_all()
    }
    fn snapshot(&mut self, target: &Target, point: Option<Point>) -> Snapshot {
        let mut s = sys::snapshot(target, point);
        let held = live_held().vks();
        s.foreign_modifiers = foreign_modifiers(&s.foreign_modifiers, &held);
        s
    }
    fn layout(&mut self) -> Box<dyn Layout> {
        Box::new(LiveLayout(sys::foreground_layout()))
    }
    fn mouse_env(&mut self) -> MouseEnv {
        sys::mouse_env()
    }
    fn cursor(&mut self) -> Option<Point> {
        sys::cursor_pos()
    }
    fn set_cursor(&mut self, p: Point) {
        sys::set_cursor_pos(p);
    }
    fn sleep(&mut self, d: Duration) {
        std::thread::sleep(d);
    }
    fn pace(&mut self, start: Instant, at: Duration) {
        TIMER.with(|t| {
            t.borrow_mut()
                .get_or_insert_with(sys::timer::HiResTimer::new)
                .wait_until(start + at)
        });
    }
    fn clip_save(&mut self) -> Result<ClipSaved, String> {
        sys::clip::save()
    }
    fn clip_set_text(&mut self, text: &str, exclude: bool) -> Result<u32, String> {
        sys::clip::set_text(text, exclude)
    }
    fn clip_seq(&mut self) -> u32 {
        sys::clip::seq()
    }
    fn clip_restore(&mut self, saved: &ClipSaved) -> Result<(), String> {
        sys::clip::restore(saved, true)
    }
    fn clip_swap(&mut self, text: &str, exclude: bool) -> Result<(ClipSaved, u32), String> {
        sys::clip::swap(text, exclude)
    }
    fn clip_restore_if(&mut self, saved: &ClipSaved, seq: u32) -> Result<bool, String> {
        sys::clip::restore_if(saved, seq, true)
    }
}

// ---------------------------------------------------------------------------------------------
// Dry run

/// What a `DryRun` backend recorded, plus knobs to simulate the desktop.
#[derive(Debug, Default, Serialize)]
pub struct DryRunLog {
    /// Each `SendInput` call as one batch, exactly the INPUT records that would have been sent.
    pub batches: Vec<Vec<InputEvent>>,
    pub slept: Duration,
    pub held: Held,
    /// Snapshot every guard check sees. Defaults to a desktop where `Target::Any`, window 1 and
    /// focus 2 all pass.
    pub snapshot: Snapshot,
    /// Simulate UIPI: the next batch inserts only this many events.
    #[serde(skip)]
    pub insert_limit: Option<usize>,
    /// Trip this stop signal after this many batches (to test the stop path).
    #[serde(skip)]
    pub trip_after: Option<(usize, StopSignal)>,
    /// Change the foreground window after this many batches (to test the per-chunk guard).
    pub steal_focus_after: Option<usize>,
    pub clipboard: Option<String>,
    pub clip_seq: u32,
    /// Simulate the user copying this text during the next paced wait (to test the paste restore).
    pub copy_on_sleep: Option<String>,
    pub cursor: Point,
    /// Simulate the user moving the real pointer to this point after this many batches.
    pub user_moves_after: Option<(usize, Point)>,
    /// The pointer position cannot be read (`cursor` returns None).
    pub no_cursor: bool,
    pub env: Option<MouseEnv>,
    /// Really sleep for paced delays (default: only add them to `slept`).
    pub real_time: bool,
    /// Each gesture step's scheduled time, in order (`Backend::pace`).
    pub paced: Vec<Duration>,
}

pub(crate) const DRY_ENV: MouseEnv = MouseEnv {
    left: 0,
    top: 0,
    width: 1920,
    height: 1080,
    swapped: false,
};

impl DryRunLog {
    pub fn all_events(&self) -> Vec<InputEvent> {
        self.batches.iter().flatten().copied().collect()
    }
}

/// Records INPUT structures instead of sending them. Clone the log handle before handing the
/// backend to an injector.
pub struct DryRun {
    log: Arc<Mutex<DryRunLog>>,
}

impl Default for DryRun {
    fn default() -> Self {
        Self::new()
    }
}

impl DryRun {
    pub fn new() -> Self {
        let snapshot = Snapshot {
            input_desktop: true,
            foreground: Some(1),
            focus: Some(2),
            foreground_integrity: Some(0x2000),
            own_integrity: 0x2000,
            foreign_modifiers: vec![],
            point_owner: Some(1),
        };
        DryRun {
            log: Arc::new(Mutex::new(DryRunLog {
                snapshot,
                cursor: Point::new(10, 10),
                ..Default::default()
            })),
        }
    }

    pub fn log(&self) -> Arc<Mutex<DryRunLog>> {
        self.log.clone()
    }

    fn lock(&self) -> MutexGuard<'_, DryRunLog> {
        self.log.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl Backend for DryRun {
    fn name(&self) -> &'static str {
        "dry_run"
    }
    fn send(&mut self, events: &[InputEvent]) -> Result<usize, String> {
        let mut l = self.lock();
        let n = l.insert_limit.take().unwrap_or(events.len()).min(events.len());
        l.batches.push(events[..n].to_vec());
        l.held.apply(&events[..n]);
        // The pointer follows absolute moves, as on the real desktop.
        let env = l.env.unwrap_or(DRY_ENV);
        for e in &events[..n] {
            if let InputEvent::Mouse { dx, dy, flags, .. } = e
                && flags & crate::event::mf::ABSOLUTE != 0
            {
                l.cursor = crate::mouse::denormalize((*dx, *dy), &env);
            }
        }
        if let Some((after, p)) = l.user_moves_after
            && l.batches.len() >= after
        {
            l.cursor = p;
        }
        let batches = l.batches.len();
        if let Some((after, stop)) = &l.trip_after
            && batches >= *after
        {
            stop.trip(crate::stop::StopSource::Programmatic);
        }
        if l.steal_focus_after.is_some_and(|after| batches >= after) {
            l.snapshot.foreground = Some(999);
        }
        Ok(n)
    }
    fn held(&self) -> Held {
        self.lock().held.clone()
    }
    fn release_all(&mut self) -> usize {
        let rel = self.lock().held.release_events();
        if rel.is_empty() {
            return 0;
        }
        let mut l = self.lock();
        l.held.apply(&rel);
        l.batches.push(rel.clone());
        rel.len()
    }
    fn snapshot(&mut self, _target: &Target, _point: Option<Point>) -> Snapshot {
        let l = self.lock();
        let mut s = l.snapshot.clone();
        s.foreign_modifiers = foreign_modifiers(&s.foreign_modifiers, &l.held.vks());
        s
    }
    fn layout(&mut self) -> Box<dyn Layout> {
        Box::new(UsLayout)
    }
    fn mouse_env(&mut self) -> MouseEnv {
        self.lock().env.unwrap_or(DRY_ENV)
    }
    fn cursor(&mut self) -> Option<Point> {
        let l = self.lock();
        (!l.no_cursor).then_some(l.cursor)
    }
    fn set_cursor(&mut self, p: Point) {
        self.lock().cursor = p;
    }
    fn sleep(&mut self, d: Duration) {
        let real = {
            let mut l = self.lock();
            l.slept += d;
            if let Some(t) = l.copy_on_sleep.take() {
                l.clipboard = Some(t);
                l.clip_seq += 1;
            }
            l.real_time
        };
        if real {
            std::thread::sleep(d);
        }
    }
    fn pace(&mut self, start: Instant, at: Duration) {
        let real = {
            let mut l = self.lock();
            l.paced.push(at);
            l.real_time
        };
        if real {
            sys::timer::HiResTimer::new().wait_until(start + at);
        }
    }
    fn clip_save(&mut self) -> Result<ClipSaved, String> {
        let l = self.lock();
        let formats = l
            .clipboard
            .as_ref()
            .map(|t| vec![(13u32, t.encode_utf16().flat_map(|u| u.to_le_bytes()).chain([0, 0]).collect())])
            .unwrap_or_default();
        Ok(ClipSaved {
            bytes: formats.iter().map(|(_, b): &(u32, Vec<u8>)| b.len()).sum(),
            formats,
            skipped: vec![],
        })
    }
    fn clip_set_text(&mut self, text: &str, _exclude: bool) -> Result<u32, String> {
        let mut l = self.lock();
        l.clipboard = Some(text.to_string());
        l.clip_seq += 1;
        Ok(l.clip_seq)
    }
    fn clip_seq(&mut self) -> u32 {
        self.lock().clip_seq
    }
    fn clip_restore(&mut self, saved: &ClipSaved) -> Result<(), String> {
        let mut l = self.lock();
        l.clip_seq += 1;
        l.clipboard = saved.formats.iter().find(|(f, _)| *f == 13).map(|(_, b)| {
            let units: Vec<u16> = b
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .take_while(|u| *u != 0)
                .collect();
            String::from_utf16_lossy(&units)
        });
        Ok(())
    }
    fn clip_swap(&mut self, text: &str, exclude: bool) -> Result<(ClipSaved, u32), String> {
        let saved = self.clip_save()?;
        let seq = self.clip_set_text(text, exclude)?;
        Ok((saved, seq))
    }
    fn clip_restore_if(&mut self, saved: &ClipSaved, seq: u32) -> Result<bool, String> {
        if self.clip_seq() != seq {
            return Ok(false);
        }
        self.clip_restore(saved).map(|_| true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreign_modifiers_ignore_our_own() {
        assert_eq!(foreign_modifiers(&[0x11, 0xA2, 0x10], &[0x11]), vec![0x10]);
        assert_eq!(foreign_modifiers(&[0xA4], &[]), vec![0x12]);
        assert!(foreign_modifiers(&[], &[0x10]).is_empty());
    }
}
