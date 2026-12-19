//! Reflex programs for skyclimb.
//!
//! The model decides what should happen; local code decides when, at frame rate. The model arms
//! a short program in one tool call (a `watch` step of `batch`, see INTEGRATION.md); the program
//! then runs here at 30 to 60 Hz (and at once when a sensor reports a change) until it is done,
//! cancelled or out of time, and its outcome goes to the model's next tool result.
//!
//! - [`lang`]: the rule language and its parser.
//! - [`sense`]: the [`sense::Sensors`] trait and a snapshot source ([`sense::Scene`]).
//! - [`act`]: actions and the [`act::Actuator`] over skyclimb's guarded injector.
//! - [`program`]: one program's evaluation, limits and report.
//! - [`runtime`]: many programs, the scheduler thread, STOP, wait and the `watch` command.
//! - [`perceive`]: the sensor source over the live screen store (skyclimb-perceive), and a
//!   simulator that runs programs against the real store fed with synthetic frames.
//! - [`sim`]: a deterministic simulator with scripted worlds for the worked examples.
//! - [`voice`]: spoken cancel phrases.
//!
//! Nothing here opens a window, captures the screen or sends input on its own: the engine hands
//! in a sensor source and an injector.

pub mod act;
pub mod bench;
pub mod examples;
pub mod lang;
pub mod perceive;
pub mod program;
pub mod runtime;
pub mod sense;
pub mod sim;
pub mod value;
pub mod voice;

pub use act::{Act, ActError, Actuator, FieldHooks, FieldTarget, Focus, InjectorActuator, NoHooks};
pub use program::{End, Limits, Native, NativeOut, Summary, UserPolicy};
pub use runtime::{Armed, Core, Hooks, Poke, Runtime, Select};
pub use sense::{
    Caps, Element, FeedSensors, Pixels, RegionFrame, Scene, SceneFeed, SceneSensors, Scope, ScopeState, Sensors, Sprite, WinKey, Window,
};
pub use value::{Frame, Rect, Thing, Value};

#[cfg(test)]
mod tests;
