//! Lock-free primitives shared between the CoreAudio callbacks and the
//! command threads.
//!
//! Everything the audio threads touch goes through these two types:
//! [`AudioRing`] for sample streams and [`HandoffSlot`] for handing a buffer
//! to a callback and taking it back. Neither locks, allocates or blocks on
//! the real-time side.
pub mod ring;
pub mod slot;

pub use ring::AudioRing;
pub use slot::HandoffSlot;
