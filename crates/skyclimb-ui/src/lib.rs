//! skyclimb-ui: the settings window for the skyclimb voice pop-up, and the small hand-painted
//! widget set it is built from.
//!
//! - [`settings`]: the typed settings, load and save, migration.
//! - [`flags`]: settings as `skyclimb-voice` and `skyclimb serve` flags.
//! - [`host`]: what the window asks of the program that opens it, and a fake for demos.
//! - [`window`]: the Win32 window. [`window::open`] creates it on the calling thread.
//! - [`ui`]: layout, hit-testing, keyboard navigation and input rules, without Win32.
//! - [`shots`]: offscreen PNG renders of every section and state.
//!
//! No web view, no UI toolkit, no network. Nothing is allocated until the window opens.

#![deny(unsafe_code)]

#[allow(unsafe_code)]
pub mod canvas;
pub mod confirm;
pub mod flags;
pub mod host;
pub mod hotkey;
pub mod settings;
pub mod shots;
#[allow(unsafe_code)]
pub mod sys;
pub mod theme;
pub mod ui;
#[allow(unsafe_code)]
pub mod window;

pub use host::{EnrolPhase, EnrolView, FakeHost, GalleryRow, GalleryState, Host, HostAction, HotkeyStatus, MicInfo, VoiceInfo};
pub use settings::{Field, Settings};
pub use ui::Section;
pub use window::{OpenOpts, SettingsHandle, Show, open, run};
