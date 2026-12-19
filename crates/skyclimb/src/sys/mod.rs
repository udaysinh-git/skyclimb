//! The only place in the crate that calls into Win32 / COM. Everything outside
//! this module is safe Rust working on plain data (`uia::Node`, hwnds as `isize`).

pub mod capture;
pub mod job;
pub mod pipe;
pub mod testdino;
pub mod testwin;
pub mod uia;
pub mod win32;
pub mod winevent;
