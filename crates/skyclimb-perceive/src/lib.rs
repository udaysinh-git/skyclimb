//! skyclimb-perceive: the live screen store.
//!
//! An always-fresh, compact text scene of what is on screen, with stable element ids, updated
//! from what changed only:
//!
//! - `capture`: DXGI Desktop Duplication per output (dirty and move rects, nothing done while the
//!   screen is still), GDI with tile hashing as the fallback.
//! - `perceive`: grows dirty rects to their line or field, reads text with Windows.Media.Ocr,
//!   finds boxes, fields and icons with classical detection, tracks sprites in canvases, and runs
//!   the optional icon detector on first looks and large changes.
//! - `store`: the elements, fused with UI Automation (ids `eN` are the engine's refs), pixel
//!   elements as `vN`, sprites as `sN`; a sequence number and snapshots for deltas.
//! - `scene`: the text format (full and delta) with budgets; `tokens`: the estimate.
//! - `query`: `find`, and `watch` handles that a reflex loop polls at frame rate.
//! - `live`: what a frame-rate consumer reads without the store lock: watched regions with
//!   colour, blob, hash and pixel features, text regions read off the capture thread, sprites
//!   with RGB and pixels per second, a UIA snapshot with focus and change events, and wake-ups.
//! - `privacy`: settings, masks and exclusions. Memory only; nothing is written to disk.

pub mod capture;
pub mod classic;
#[cfg(feature = "detector")]
pub mod detector;
pub mod feed;
pub mod frame;
pub mod geom;
pub mod grow;
pub mod live;
pub mod models;
pub mod ocr;
pub mod perceive;
pub mod privacy;
pub mod query;
pub mod scene;
pub mod service;
pub mod sprites;
pub mod store;
pub mod synth;
pub mod sysinfo;
pub mod tokens;

pub use feed::{FeedEvent, UiaElement, UiaWindow};
pub use frame::{Frame, Move, Update};
pub use geom::Rect;
pub use live::{ColourQuery, Features, Live, Place, RegionSpec, RegionWatch, TextOpts, Wake, WakeKind};
pub use perceive::{IconDetector, Perceiver};
pub use privacy::Settings;
pub use query::{Find, Hit, Pred, Region, Watch, WatchSpec, WatchState};
pub use scene::{Id, Rendered};
pub use store::{Store, Target};

/// Loads the icon detector if its model is present and the feature is built in.
pub fn load_detector(threads: i32) -> Result<Box<dyn IconDetector + Send>, String> {
    #[cfg(feature = "detector")]
    {
        let p = models::best().ok_or("no detector model: run `skyclimb-perceive models fetch`")?;
        Ok(Box::new(detector::Detector::load(&p, threads)?))
    }
    #[cfg(not(feature = "detector"))]
    {
        let _ = threads;
        Err("built without the detector feature".into())
    }
}
