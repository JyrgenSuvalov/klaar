//! Bounded single-producer / single-consumer sample FIFO.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

/// Lock-free SPSC FIFO of `f32` samples with an exact capacity.
///
/// The one buffer type shared between the audio threads and the rest of the
/// app: the mic → output hop, the recording take, the playback clip and the
/// headphone monitoring hop all use it.
///
/// # Safety discipline
///
/// Samples live in `AtomicU32` cells (the `f32` bit pattern) accessed with
/// `Relaxed` ordering, so the type contains no `unsafe` and is `Send + Sync`
/// by construction. Relaxed atomic loads and stores compile to plain moves
/// on the targets Klaar ships for, so this costs nothing over raw `f32`
/// storage, and breaking the SPSC contract can garble audio but can never
/// cause undefined behaviour.
///
/// Ordering: the producer writes samples, then publishes them with a
/// `Release` store of `write`; the consumer's `Acquire` load of `write`
/// makes them visible. Symmetrically, the consumer hands slots back with a
/// `Release` store of `read`, which the producer loads with `Acquire` before
/// overwriting them.
///
/// # Contract
///
/// At any moment at most one thread acts as producer (`push`) and one as
/// consumer (`pop`). The roles may move between threads as long as the
/// hand-over itself synchronises (e.g. a clip filled on a command thread and
/// then published to the audio thread). `len` / `is_empty` may be called
/// from any thread; from a third thread they are a snapshot.
///
/// Real-time safe: `push`, `pop` and the queries never allocate, lock or
/// block.
pub struct AudioRing {
    buf: Box<[AtomicU32]>,
    /// Running count of samples consumed. Never reduced modulo the capacity:
    /// `write - read` is the fill level. A 64-bit count lasts ~3 million
    /// years at 192 kHz.
    read: AtomicUsize,
    /// Running count of samples produced.
    write: AtomicUsize,
}

impl AudioRing {
    /// A ring holding at most `capacity` samples. Allocates; call off the
    /// audio thread.
    pub fn new(capacity: usize) -> Self {
        Self {
            buf: (0..capacity).map(|_| AtomicU32::new(0)).collect(),
            read: AtomicUsize::new(0),
            write: AtomicUsize::new(0),
        }
    }

    /// A full ring holding exactly `samples`, ready to be consumed.
    pub fn filled_with(samples: &[f32]) -> Self {
        let ring = Self::new(samples.len());
        ring.push(samples);
        ring
    }

    /// Maximum number of samples the ring can hold.
    #[inline]
    pub fn capacity(&self) -> usize {
        self.buf.len()
    }

    /// Number of samples currently available to the consumer.
    #[inline]
    pub fn len(&self) -> usize {
        let read = self.read.load(Ordering::Acquire);
        let write = self.write.load(Ordering::Acquire);
        write.wrapping_sub(read)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Producer: append as much of `src` as fits. Returns the number of
    /// samples written; the rest of `src` is dropped.
    #[inline]
    pub fn push(&self, src: &[f32]) -> usize {
        let write = self.write.load(Ordering::Relaxed);
        let read = self.read.load(Ordering::Acquire);
        let free = self.capacity() - write.wrapping_sub(read);
        let n = src.len().min(free);
        if n == 0 {
            return 0;
        }
        let (head, tail) = self.segments(write, n);
        for (cell, &s) in head.iter().chain(tail).zip(src) {
            cell.store(s.to_bits(), Ordering::Relaxed);
        }
        self.write.store(write.wrapping_add(n), Ordering::Release);
        n
    }

    /// Consumer: move up to `dst.len()` of the oldest samples into `dst`.
    /// Returns the number of samples written to the front of `dst`; the rest
    /// of `dst` is left untouched.
    #[inline]
    pub fn pop(&self, dst: &mut [f32]) -> usize {
        let read = self.read.load(Ordering::Relaxed);
        let write = self.write.load(Ordering::Acquire);
        let n = dst.len().min(write.wrapping_sub(read));
        if n == 0 {
            return 0;
        }
        let (head, tail) = self.segments(read, n);
        for (slot, cell) in dst.iter_mut().zip(head.iter().chain(tail)) {
            *slot = f32::from_bits(cell.load(Ordering::Relaxed));
        }
        self.read.store(read.wrapping_add(n), Ordering::Release);
        n
    }

    /// Consumer: throw away up to `n` of the oldest samples. Returns how
    /// many were discarded.
    #[inline]
    pub fn discard(&self, n: usize) -> usize {
        let read = self.read.load(Ordering::Relaxed);
        let write = self.write.load(Ordering::Acquire);
        let n = n.min(write.wrapping_sub(read));
        self.read.store(read.wrapping_add(n), Ordering::Release);
        n
    }

    /// The `n` cells starting at running position `pos`, as the contiguous
    /// run up to the end of storage plus the wrapped remainder. `n` must be
    /// non-zero and at most the capacity.
    #[inline]
    fn segments(&self, pos: usize, n: usize) -> (&[AtomicU32], &[AtomicU32]) {
        let start = pos % self.capacity();
        let first = n.min(self.capacity() - start);
        (&self.buf[start..start + first], &self.buf[..n - first])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::collections::VecDeque;
    use std::sync::Arc;

    fn seq(range: std::ops::Range<i32>) -> Vec<f32> {
        range.map(|i| i as f32).collect()
    }

    #[test]
    fn push_pop_roundtrip() {
        let ring = AudioRing::new(16);
        let input = seq(0..8);
        assert_eq!(ring.push(&input), 8);
        assert_eq!(ring.len(), 8);

        let mut out = vec![0.0; 8];
        assert_eq!(ring.pop(&mut out), 8);
        assert_eq!(out, input);
        assert!(ring.is_empty());
    }

    #[test]
    fn capacity_is_exact_not_rounded() {
        let ring = AudioRing::new(10);
        assert_eq!(ring.capacity(), 10);
        assert_eq!(ring.push(&seq(0..12)), 10, "push must stop at capacity");
        assert_eq!(ring.push(&[99.0]), 0, "full ring accepts nothing");

        let mut out = vec![0.0; 12];
        assert_eq!(ring.pop(&mut out), 10);
        assert_eq!(&out[..10], &seq(0..10)[..], "keeps the oldest samples");
    }

    #[test]
    fn pop_from_empty_leaves_dst_untouched() {
        let ring = AudioRing::new(16);
        let mut out = vec![7.0; 4];
        assert_eq!(ring.pop(&mut out), 0);
        assert_eq!(out, vec![7.0; 4]);
    }

    #[test]
    fn partial_pop_leaves_tail_of_dst_untouched() {
        let ring = AudioRing::new(16);
        ring.push(&[1.0, 2.0]);
        let mut out = vec![7.0; 4];
        assert_eq!(ring.pop(&mut out), 2);
        assert_eq!(out, vec![1.0, 2.0, 7.0, 7.0]);
    }

    #[test]
    fn wraps_around_a_non_power_of_two_capacity() {
        let ring = AudioRing::new(5);
        let mut out = vec![0.0; 5];

        // Advance the cursors to position 3, then cross the end of storage.
        ring.push(&seq(0..3));
        assert_eq!(ring.pop(&mut out[..3]), 3);
        assert_eq!(ring.push(&seq(10..15)), 5);
        assert_eq!(ring.pop(&mut out), 5);
        assert_eq!(out, seq(10..15));

        // And again from a different offset.
        ring.push(&seq(20..24));
        assert_eq!(ring.pop(&mut out[..4]), 4);
        assert_eq!(&out[..4], &seq(20..24)[..]);
    }

    #[test]
    fn filled_with_holds_the_clip_in_order() {
        let clip = seq(0..7);
        let ring = AudioRing::filled_with(&clip);
        assert_eq!(ring.len(), 7);
        assert_eq!(ring.push(&[1.0]), 0, "filled ring is full");
        let mut out = vec![0.0; 7];
        ring.pop(&mut out);
        assert_eq!(out, clip);
    }

    #[test]
    fn discard_skips_the_oldest_samples() {
        let ring = AudioRing::new(5);
        ring.push(&seq(0..4));
        assert_eq!(ring.discard(3), 3);
        ring.push(&seq(10..14));
        assert_eq!(ring.discard(10), 5, "stops at what is there");
        assert!(ring.is_empty());
        ring.push(&seq(20..22));
        let mut out = vec![0.0; 2];
        assert_eq!(ring.pop(&mut out), 2);
        assert_eq!(out, seq(20..22), "cursors stay consistent across the wrap");
    }

    #[test]
    fn zero_capacity_ring_is_inert() {
        let ring = AudioRing::new(0);
        assert_eq!(ring.push(&[1.0]), 0);
        assert_eq!(ring.pop(&mut [0.0]), 0);
        assert!(ring.is_empty());
    }

    #[derive(Debug, Clone)]
    enum Op {
        Push(Vec<f32>),
        Pop(usize),
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            prop::collection::vec(-1.0f32..1.0, 0..20).prop_map(Op::Push),
            (0usize..20).prop_map(Op::Pop),
        ]
    }

    proptest! {
        /// Any interleaving of pushes and pops behaves like a bounded deque.
        #[test]
        fn matches_a_bounded_deque(cap in 1usize..17, ops in prop::collection::vec(op(), 0..200)) {
            let ring = AudioRing::new(cap);
            let mut model: VecDeque<f32> = VecDeque::new();
            for op in ops {
                match op {
                    Op::Push(data) => {
                        let fits = data.len().min(cap - model.len());
                        prop_assert_eq!(ring.push(&data), fits);
                        model.extend(&data[..fits]);
                    }
                    Op::Pop(n) => {
                        let mut out = vec![0.0; n];
                        let got = ring.pop(&mut out);
                        let expected: Vec<f32> = model.drain(..n.min(model.len())).collect();
                        prop_assert_eq!(&out[..got], &expected[..]);
                    }
                }
                prop_assert_eq!(ring.len(), model.len());
            }
        }
    }

    /// A producer and a consumer on separate threads, with a small ring so
    /// the cursors wrap thousands of times: every sample arrives, in order.
    #[test]
    fn concurrent_spsc_preserves_order() {
        const TOTAL: u32 = 200_000;
        let ring = Arc::new(AudioRing::new(37));
        let producer = {
            let ring = ring.clone();
            std::thread::spawn(move || {
                let mut next = 0u32;
                while next < TOTAL {
                    let chunk: Vec<f32> = (next..TOTAL.min(next + 13)).map(|i| i as f32).collect();
                    next += ring.push(&chunk) as u32;
                    std::thread::yield_now();
                }
            })
        };

        let mut expected = 0u32;
        let mut buf = [0.0f32; 11];
        while expected < TOTAL {
            let n = ring.pop(&mut buf);
            for &s in &buf[..n] {
                assert_eq!(s, expected as f32, "sample out of order");
                expected += 1;
            }
            if n == 0 {
                std::thread::yield_now();
            }
        }
        producer.join().unwrap();
        assert!(ring.is_empty());
    }
}
