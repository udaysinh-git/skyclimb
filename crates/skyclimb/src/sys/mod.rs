//! The only place in the crate that calls into Win32 / COM. Everything outside
//! this module is safe Rust working on plain data (`uia::Node`, hwnds as `isize`).

pub mod uia;
pub mod win32;
