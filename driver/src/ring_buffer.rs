//! Lock-free positional ring buffer for audio sample transfer.
//!
//! Shared-memory positional buffer indexed by absolute frame number (the
//! CoreAudio `AudioTimeStamp::mSampleTime` semantic). The writer places samples
//! at `(sample_time as usize) & frame_mask`; the reader retrieves samples from
//! the same frame address. Writer and reader agree on the absolute frame
//! position via CoreAudio's timestamps, so there are no FIFO read/write
//! cursors: latency between WriteMix and ReadInput is determined entirely by
//! `outputTime - inputTime` as computed by CoreAudio (safety offsets are 0).
//!
//! # Freshness
//!
//! A positional slot keeps whatever was last stored in it, so without extra
//! bookkeeping a reader that outruns the writer (the app stopped writing while
//! a call app keeps reading) would replay audio from one lap ago, forever.
//! The buffer therefore tracks `write_end`, the frame just past the most
//! recent write, and maintains this invariant:
//!
//! > Every frame `t` in `[write_end - capacity, write_end)` holds the samples
//! > written for exactly time `t`, or silence.
//!
//! The writer upholds it by zero-filling any gap it skips over (or the whole
//! storage when time jumps backwards) before publishing a new `write_end`.
//! The reader returns stored samples only for frames inside that window and
//! silence for everything else — frames the writer has not reached yet, and
//! frames so old they have been lapped.
//!
//! # Memory model
//!
//! Samples are stored as `f32` bit patterns in `AtomicU32`s and accessed with
//! `Relaxed` ordering, so concurrent access to the same slot is never a data
//! race (a lapping writer can at worst hand the reader a mix of old and new
//! samples, which is an audible glitch, not undefined behaviour). On arm64 and
//! x86-64 a relaxed 32-bit load/store is an ordinary `ldr`/`str`/`mov`.
//! `write_end` is published with `Release` after the sample stores and read
//! with `Acquire` before the sample loads, so a reader that sees a given
//! `write_end` also sees every sample (and every zero-fill) written before it.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::constants::CHANNEL_COUNT;

const CH: usize = CHANNEL_COUNT as usize;

/// `write_end` value meaning "nothing written since the last reset". Real
/// writes always publish `start + frames >= 1`.
const NOTHING_WRITTEN: u64 = 0;

/// Lock-free positional ring buffer for interleaved `f32` audio samples.
///
/// Intended for one writer thread (WriteMix) and any number of reader threads
/// (ReadInput). All methods take `&self` and are memory-safe under any
/// interleaving; the single-writer assumption only affects whether the
/// freshness bookkeeping stays exact.
///
/// Capacity is expressed in **frames** and is always a power of two so that
/// position masking uses bitwise AND instead of modulo. Each frame holds
/// `CHANNEL_COUNT` interleaved `f32` samples.
pub struct RingBuffer {
    /// `capacity_frames * CHANNEL_COUNT` interleaved samples as `f32` bits.
    samples: Box<[AtomicU32]>,
    /// Bitmask for wrapping frame positions: `capacity_frames - 1`.
    frame_mask: usize,
    /// Capacity in frames (power of two).
    capacity_frames: usize,
    /// Absolute frame just past the most recent write, or `NOTHING_WRITTEN`.
    write_end: AtomicU64,
}

impl RingBuffer {
    /// Create a new positional ring buffer with the given capacity in frames.
    ///
    /// `capacity_frames` is rounded up to the next power of two if not already
    /// one. Storage starts zeroed.
    ///
    /// Panics if `capacity_frames` is 0.
    pub fn new(capacity_frames: usize) -> Self {
        assert!(capacity_frames > 0, "Ring buffer capacity must be > 0");
        let capacity_frames = capacity_frames.next_power_of_two();
        let samples = (0..capacity_frames * CH)
            .map(|_| AtomicU32::new(0))
            .collect();
        Self {
            samples,
            frame_mask: capacity_frames - 1,
            capacity_frames,
            write_end: AtomicU64::new(NOTHING_WRITTEN),
        }
    }

    /// Write interleaved samples for the frames starting at `sample_time`.
    ///
    /// `sample_time` is a frame count (matches `AudioTimeStamp::mSampleTime`).
    /// `data.len()` should be a multiple of `CHANNEL_COUNT`; a trailing
    /// partial frame is ignored. More than one buffer's worth of data is
    /// clamped to the capacity (the excess would alias across the wrap).
    ///
    /// If the write starts after the previous write ended, the skipped frames
    /// are zero-filled first so a later read cannot see lapped data there. If
    /// the write ends before the previous write ended (time went backwards),
    /// the whole storage is zero-filled first.
    ///
    /// # Real-time safety
    /// No allocations, no locks, no syscalls. O(n) in the frames written, plus
    /// at most one full-buffer zero-fill on the first write after the writer
    /// paused or the timeline jumped.
    pub fn write_at(&self, sample_time: u64, data: &[f32]) {
        let frames = (data.len() / CH).min(self.capacity_frames) as u64;
        if frames == 0 {
            return;
        }
        let end = sample_time.saturating_add(frames);
        let prev_end = self.write_end.load(Ordering::Relaxed);

        if prev_end != NOTHING_WRITTEN {
            if sample_time > prev_end {
                // Gap: frames in [prev_end, sample_time) were never written in
                // this lap. Only the last `capacity` of them share slots with
                // anything a reader could still ask for.
                let gap_start =
                    prev_end.max(sample_time.saturating_sub(self.capacity_frames as u64));
                self.zero_frames(gap_start, (sample_time - gap_start) as usize);
            } else if end < prev_end {
                // Timeline moved backwards: slots outside the new write may hold
                // samples for times other than the ones the new window maps
                // them to. Clearing everything is the only safe option.
                self.zero_frames(0, self.capacity_frames);
            }
        }

        self.for_each_slot(sample_time, frames as usize, |slot, i| {
            slot.store(data[i].to_bits(), Ordering::Relaxed);
        });

        self.write_end.store(end, Ordering::Release);
    }

    /// Fill `out` with the interleaved samples for the frames starting at
    /// `sample_time`.
    ///
    /// Frames the writer has not reached yet, and frames more than one
    /// capacity behind the latest write, come back as silence. Reads never
    /// modify the buffer.
    ///
    /// # Real-time safety
    /// No allocations, no locks, no syscalls. O(n) only.
    pub fn read_at(&self, sample_time: u64, out: &mut [f32]) {
        let frames = out.len() / CH;
        let end = self.write_end.load(Ordering::Acquire);
        let valid_start = end.saturating_sub(self.capacity_frames as u64);

        // Intersect [sample_time, sample_time + frames) with the valid window
        // [valid_start, end). Both are contiguous, so the result is a run of
        // leading silence, a run of stored samples, then trailing silence.
        let req_end = sample_time.saturating_add(frames as u64);
        let copy_start = sample_time.max(valid_start);
        let copy_end = req_end.min(end);

        if copy_start >= copy_end {
            out.fill(0.0);
            return;
        }

        let lead = ((copy_start - sample_time) as usize) * CH;
        let copy_len = ((copy_end - copy_start) as usize) * CH;
        out[..lead].fill(0.0);
        let copied = &mut out[lead..lead + copy_len];
        self.for_each_slot(copy_start, copy_len / CH, |slot, i| {
            copied[i] = f32::from_bits(slot.load(Ordering::Relaxed));
        });
        out[lead + copy_len..].fill(0.0);
    }

    /// Zero the storage and forget all writes.
    ///
    /// Called on the first-client `StartIO` and on a sample-rate change, where
    /// the timeline restarts. O(capacity); not intended for the IO thread,
    /// though it is memory-safe to call concurrently with IO.
    pub fn reset(&self) {
        self.write_end.store(NOTHING_WRITTEN, Ordering::Relaxed);
        for slot in self.samples.iter() {
            slot.store(0, Ordering::Relaxed);
        }
    }

    /// Capacity in frames (power of two). Test-only helper.
    #[cfg(test)]
    pub fn capacity_frames(&self) -> usize {
        self.capacity_frames
    }

    /// Zero `frames` frames starting at absolute frame `start`.
    fn zero_frames(&self, start: u64, frames: usize) {
        self.for_each_slot(start, frames, |slot, _| slot.store(0, Ordering::Relaxed));
    }

    /// Visit the sample slots for `frames` frames starting at absolute frame
    /// `start`, wrapping at the end of storage. `f` receives each slot and its
    /// offset in samples from `start`. `frames` must be `<= capacity_frames`.
    #[inline]
    fn for_each_slot(&self, start: u64, frames: usize, mut f: impl FnMut(&AtomicU32, usize)) {
        debug_assert!(frames <= self.capacity_frames);
        let first = (start as usize & self.frame_mask) * CH;
        let len = frames * CH;
        let head = (self.samples.len() - first).min(len);
        for (i, slot) in self.samples[first..first + head].iter().enumerate() {
            f(slot, i);
        }
        for (i, slot) in self.samples[..len - head].iter().enumerate() {
            f(slot, head + i);
        }
    }
}
