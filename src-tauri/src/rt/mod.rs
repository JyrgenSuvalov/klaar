//! Lock-free primitives shared between the CoreAudio callbacks and the
//! command threads.
//!
//! Everything the audio threads touch goes through these types:
//! [`AudioRing`] for sample streams, [`HandoffSlot`] for handing a buffer
//! to a callback and taking it back, and [`ClockBridge`] / [`DriftReader`]
//! for carrying the mic across to the output's clock at a steady latency.
//! None of them locks, allocates or blocks on the real-time side.
pub mod drift;
pub mod ring;
pub mod slot;

pub use drift::{ClockBridge, DriftReader, BRIDGE_CAPACITY};
pub use ring::AudioRing;
pub use slot::HandoffSlot;
