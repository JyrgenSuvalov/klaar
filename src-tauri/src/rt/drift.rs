//! Clock-domain bridge between the mic's input callback and the virtual
//! device's output callback.
//!
//! The two callbacks run on different hardware clocks: the mic's crystal
//! and the driver's virtual clock. Their nominal rates match but the real
//! ones differ by tens to a few hundred ppm, so a plain FIFO between them
//! either fills up (and then drops samples continuously, at its maximum
//! latency) or runs dry (and plays gaps of silence). [`DriftReader`] holds
//! the FIFO at a small target fill instead:
//!
//! - It measures the *lowest* fill the output callback sees over a window.
//!   With mismatched block sizes the fill is a sawtooth; its minimum is the
//!   real safety margin, whatever the block sizes are.
//! - When that minimum sits above the target band it drops one sample now
//!   and then; below the band it duplicates one. Each correction is spread
//!   over a short span by linear interpolation, and corrections are at
//!   least a few milliseconds apart, so they are inaudible. Real drift
//!   needs one every few hundred milliseconds at most.
//! - At start-up it stays silent while it measures, discards any backlog
//!   above the target in one step (or waits for the fill to reach it), then
//!   fades in. A fill far off target later on (a stalled callback, a
//!   starved input) gets the same one-step treatment behind a short fade.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use super::AudioRing;

/// Capacity of the mic → virtual-mic FIFO. Only start-up and a stalled
/// output callback ever fill it beyond the target; 16 k samples is 340 ms
/// at 48 kHz and covers the largest HAL buffer (4096 frames) several times.
pub const BRIDGE_CAPACITY: usize = 16_384;

/// Cushion for callback wake-up jitter between the two HAL I/O threads, on
/// top of the block-phase margin. Real-time threads usually wake within a
/// fraction of a millisecond; 2 ms leaves room for a loaded machine at a
/// cost the call can't hear.
const JITTER_ALLOWANCE_MS: f32 = 2.0;

/// Half-width of the band around the target in which no correction starts.
/// Large enough to ignore the one-sample wobble of the measurement itself.
const HYSTERESIS_MS: f32 = 0.5;
const MIN_HYSTERESIS: usize = 8;

/// Minimum spacing between corrections: at most 250 per second, which
/// still follows a 5000 ppm drift, far beyond any real pair of clocks.
const CORRECTION_GAP_MS: f32 = 4.0;

/// Samples over which one drop or duplicate is spread (1.3 ms at 48 kHz).
/// Over the span the signal plays 1.6 % fast or slow, rather than jumping a
/// whole sample at once.
const SPLICE_SPAN: usize = 64;

/// Blocks smaller than this are never corrected (no real device uses them).
const MIN_CORRECTABLE_BLOCK: usize = 4;

/// Measurement windows. Start-up is silent while it measures, so it is kept
/// short; later windows are longer so a correction decision always sees
/// many periods of both callbacks.
const START_WINDOW_MS: f32 = 100.0;
const LIVE_WINDOW_MS: f32 = 250.0;
/// A window always spans at least this many of the larger block.
const MIN_WINDOW_BLOCKS: usize = 4;
/// Drops are decided on the lowest of this many recent windows (2 s of
/// live windows). Callback jitter makes a one-block dip show up in some
/// windows and not others; duplicating on the first dip but dropping only
/// once no dip has been seen for a while keeps the reader from hunting.
const DROP_HISTORY: usize = 8;

/// Linear fade around a one-step realignment.
const FADE_MS: f32 = 5.0;

/// The shared half: the mic FIFO, the largest block the input callback has
/// delivered (which sets the target fill), and the reader's running totals
/// for diagnostics.
pub struct ClockBridge {
    ring: AudioRing,
    input_block: AtomicUsize,
    dropped: AtomicU64,
    duplicated: AtomicU64,
    underrun_samples: AtomicU64,
    realigns: AtomicU64,
}

impl ClockBridge {
    /// Allocates; call off the audio thread.
    pub fn new(capacity: usize) -> Self {
        Self {
            ring: AudioRing::new(capacity),
            input_block: AtomicUsize::new(0),
            dropped: AtomicU64::new(0),
            duplicated: AtomicU64::new(0),
            underrun_samples: AtomicU64::new(0),
            realigns: AtomicU64::new(0),
        }
    }

    /// Input callback: append a block of mic samples. Returns how many fit.
    /// Real-time safe.
    #[inline]
    pub fn push(&self, src: &[f32]) -> usize {
        // Single producer: a plain load/store is enough to keep the maximum.
        if src.len() > self.input_block.load(Ordering::Relaxed) {
            self.input_block.store(src.len(), Ordering::Relaxed);
        }
        self.ring.push(src)
    }

    /// Samples waiting for the output callback.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.ring.len()
    }

    /// The reader's totals as of its last completed measurement window.
    pub fn stats(&self) -> DriftStats {
        DriftStats {
            dropped: self.dropped.load(Ordering::Relaxed),
            duplicated: self.duplicated.load(Ordering::Relaxed),
            underrun_samples: self.underrun_samples.load(Ordering::Relaxed),
            realigns: self.realigns.load(Ordering::Relaxed),
        }
    }

    #[inline]
    fn publish(&self, stats: &DriftStats) {
        self.dropped.store(stats.dropped, Ordering::Relaxed);
        self.duplicated.store(stats.duplicated, Ordering::Relaxed);
        self.underrun_samples
            .store(stats.underrun_samples, Ordering::Relaxed);
        self.realigns.store(stats.realigns, Ordering::Relaxed);
    }
}

/// Running totals kept by the reader, for diagnostics and tests.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DriftStats {
    /// Samples removed by smooth corrections.
    pub dropped: u64,
    /// Samples added by smooth corrections.
    pub duplicated: u64,
    /// Samples the output played as silence because the FIFO ran dry while
    /// audible.
    pub underrun_samples: u64,
    /// One-step realignments after start-up.
    pub realigns: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Silent, measuring the fill before the first realignment.
    Starting,
    /// Audible, holding the fill at the target with smooth corrections.
    Live,
    /// Fading to silence before a one-step realignment by `adjust` samples
    /// (positive: discard, negative: wait for that many more).
    FadingOut { adjust: i64 },
    /// Silent, letting the fill grow by `remaining` samples.
    Holding { remaining: usize },
}

/// The output callback's half: reads the mic FIFO, keeping its fill at the
/// target. Owned by the output callback; holds no locks and never
/// allocates after construction.
pub struct DriftReader {
    bridge: Arc<ClockBridge>,
    sample_rate: f32,
    mode: Mode,
    /// Largest blocks seen on each side.
    in_block: usize,
    out_block: usize,
    /// Current gain of the realignment fade.
    gain: f32,

    // Measurement. `shift` is the net fill change the reader itself has
    // caused (corrections, held-back and zero-filled samples). Lows are
    // stored less the shift at the time, so adding the current shift back
    // gives each low as if every correction since had been made before it:
    // corrections in flight are never counted twice.
    shift: i64,
    window_elapsed: usize,
    /// Lowest "fill left after this block" in the current window, less
    /// `shift`.
    window_low: i64,
    window_underrun: usize,
    /// Lows of the most recent complete windows, newest at `history_next - 1`.
    history: [i64; DROP_HISTORY],
    history_next: usize,

    /// Samples still to correct: positive drops, negative duplicates.
    pending: i64,
    /// A correction run is in progress (it continues to the target, not
    /// just back into the band).
    correcting: bool,
    /// Samples played since corrections were last spent, capped.
    credit: usize,

    stats: DriftStats,
}

impl DriftReader {
    pub fn new(bridge: Arc<ClockBridge>, sample_rate: f32) -> Self {
        Self {
            bridge,
            sample_rate,
            mode: Mode::Starting,
            in_block: 0,
            out_block: 0,
            gain: 0.0,
            shift: 0,
            window_elapsed: 0,
            window_low: i64::MAX,
            window_underrun: 0,
            history: [i64::MAX; DROP_HISTORY],
            history_next: 0,
            pending: 0,
            correcting: false,
            credit: 0,
            stats: DriftStats::default(),
        }
    }

    #[cfg(test)]
    pub fn stats(&self) -> DriftStats {
        self.stats
    }

    /// Whether the mic is reaching the output at full gain.
    #[cfg(test)]
    pub fn is_live(&self) -> bool {
        self.mode == Mode::Live && self.gain == 1.0
    }

    /// Fill the reader aims to leave in the FIFO at its low point, in
    /// samples.
    ///
    /// One block of the smaller side: a block-phase flip (a push landing
    /// just after a pop instead of just before) moves the low point by that
    /// much, and the band's floor must survive it without running dry. Plus
    /// the jitter allowance, plus the hysteresis so the floor of the band
    /// is exactly block + jitter. At 512/512 frames and 48 kHz that is
    /// 512 + 96 + 24 = 632 samples (13 ms).
    pub fn target_fill(&self) -> usize {
        self.in_block.min(self.out_block) + self.ms(JITTER_ALLOWANCE_MS) + self.hysteresis()
    }

    fn hysteresis(&self) -> usize {
        self.ms(HYSTERESIS_MS).max(MIN_HYSTERESIS)
    }

    #[inline]
    fn ms(&self, ms: f32) -> usize {
        (self.sample_rate * ms / 1000.0) as usize
    }

    /// Output callback: fill all of `out` with the next stretch of the mic
    /// (or silence while starting, realigning or starved). Real-time safe.
    pub fn read(&mut self, out: &mut [f32]) {
        let n = out.len();
        if n == 0 {
            return;
        }
        self.out_block = self.out_block.max(n);
        self.in_block = self.bridge.input_block.load(Ordering::Relaxed);
        if self.in_block == 0 {
            // The mic hasn't delivered anything yet; there is nothing to
            // measure or play.
            out.fill(0.0);
            return;
        }

        let leftover = self.bridge.ring.len() as i64 - n as i64;
        self.window_low = self.window_low.min(leftover - self.shift);
        self.window_elapsed += n;

        match self.mode {
            Mode::Starting => {
                self.pop_plain(out);
                out.fill(0.0);
            }
            Mode::Holding { remaining } => {
                let hold = remaining.min(n);
                self.pop_plain(&mut out[..n - hold]);
                self.shift += hold as i64;
                out.fill(0.0);
                self.mode = if hold == remaining {
                    Mode::Live
                } else {
                    Mode::Holding {
                        remaining: remaining - hold,
                    }
                };
            }
            Mode::FadingOut { adjust } => {
                self.pop_plain(out);
                self.fade(out, 0.0);
                if self.gain == 0.0 {
                    self.realign(adjust);
                }
            }
            Mode::Live => {
                self.pop_live(out);
                self.fade(out, 1.0);
            }
        }

        if self.window_elapsed >= self.window_len() {
            self.end_window();
        }
    }

    fn window_len(&self) -> usize {
        let ms = if self.mode == Mode::Starting {
            START_WINDOW_MS
        } else {
            LIVE_WINDOW_MS
        };
        self.ms(ms)
            .max(MIN_WINDOW_BLOCKS * self.in_block.max(self.out_block))
    }

    fn reset_window(&mut self) {
        self.window_elapsed = 0;
        self.window_low = i64::MAX;
        self.window_underrun = 0;
    }

    fn end_window(&mut self) {
        let target = self.target_fill() as i64;
        // Signed distance of the low point from the target: in the latest
        // window, and over the recent history.
        let latest = self.window_low + self.shift - target;
        self.history[self.history_next % DROP_HISTORY] = self.window_low;
        self.history_next += 1;
        let lowest = self.history.iter().copied().min().unwrap_or(i64::MAX);
        let settled = lowest.saturating_add(self.shift) - target;

        match self.mode {
            Mode::Starting => self.realign(latest),
            Mode::Live => {
                // Far more backlog than a block-phase flip can explain, or
                // the input stopped delivering for longer than a block:
                // smooth corrections would take seconds, so realign in one
                // step behind a fade.
                let starved = self.window_underrun > self.out_block;
                if starved || latest > target {
                    self.stats.realigns += 1;
                    self.pending = 0;
                    self.correcting = false;
                    self.mode = Mode::FadingOut { adjust: latest };
                } else {
                    // A correction run, once started, continues to well
                    // inside the band rather than stopping at its edge.
                    let band = self.hysteresis() as i64;
                    let edge = if self.correcting { band / 4 } else { band };
                    self.pending = if latest < -edge {
                        latest
                    } else if settled > edge {
                        settled
                    } else {
                        0
                    };
                    self.correcting = self.pending != 0;
                }
            }
            Mode::FadingOut { .. } | Mode::Holding { .. } => {}
        }
        self.bridge.publish(&self.stats);
        self.reset_window();
    }

    /// Move the fill by `adjust` in one step while silent: discard now, or
    /// hold back over the next blocks. Fades back in afterwards.
    fn realign(&mut self, adjust: i64) {
        self.pending = 0;
        self.correcting = false;
        self.history = [i64::MAX; DROP_HISTORY];
        self.mode = if adjust > 0 {
            self.bridge.ring.discard(adjust as usize);
            Mode::Live
        } else if adjust < 0 {
            Mode::Holding {
                remaining: adjust.unsigned_abs() as usize,
            }
        } else {
            Mode::Live
        };
        self.reset_window();
    }

    /// Pop exactly `out.len()` samples, zero-filling a shortfall. Returns
    /// the number of zeros played.
    #[inline]
    fn pop_plain(&mut self, out: &mut [f32]) -> usize {
        let got = self.bridge.ring.pop(out);
        out[got..].fill(0.0);
        let missing = out.len() - got;
        self.shift += missing as i64;
        self.window_underrun += missing;
        missing
    }

    /// Pop one block, applying as many pending corrections as the spacing
    /// allows.
    #[inline]
    fn pop_live(&mut self, out: &mut [f32]) {
        let n = out.len();
        let gap = self.ms(CORRECTION_GAP_MS).max(1);
        self.credit = (self.credit + n).min(n + gap);

        let count = if self.pending == 0 || n < MIN_CORRECTABLE_BLOCK {
            0
        } else {
            (self.pending.unsigned_abs() as usize)
                .min(self.credit / gap)
                .min((n / SPLICE_SPAN).max(1))
        };
        if count > 0 {
            let drop = self.pending > 0;
            let needed = if drop { n + count } else { n - count };
            // Only this thread consumes, so the fill can only grow from
            // here: every pop below gets all it asks for.
            if self.bridge.ring.len() >= needed {
                splice(&self.bridge.ring, out, count, drop);
                self.credit -= count * gap;
                let c = count as i64;
                if drop {
                    self.pending -= c;
                    self.shift -= c;
                    self.stats.dropped += count as u64;
                } else {
                    self.pending += c;
                    self.shift += c;
                    self.stats.duplicated += count as u64;
                }
                return;
            }
        }
        let missing = self.pop_plain(out);
        self.stats.underrun_samples += missing as u64;
    }

    /// Linear ramp of the realignment gain toward `target`, in place.
    #[inline]
    fn fade(&mut self, out: &mut [f32], target: f32) {
        if self.gain == target && target == 1.0 {
            return;
        }
        let step = 1.0 / self.ms(FADE_MS).max(1) as f32;
        let mut gain = self.gain;
        for s in out.iter_mut() {
            gain = if gain < target {
                (gain + step).min(target)
            } else {
                (gain - step).max(target)
            };
            *s *= gain;
        }
        self.gain = gain;
    }
}

/// Fill `out` from `ring` while removing (`drop`) or adding one sample per
/// segment, for `count` evenly sized segments. Each segment ends in a
/// resampled span of up to [`SPLICE_SPAN`] samples whose first and last
/// samples are original ones, so the stream stays continuous on both sides.
/// The ring must hold `out.len() ± count` samples.
fn splice(ring: &AudioRing, out: &mut [f32], count: usize, drop: bool) {
    let n = out.len();
    let base = n / count;
    let mut start = 0;
    for k in 0..count {
        let len = if k + 1 == count { n - start } else { base };
        let (head, tail) = out[start..start + len].split_at_mut(len - len.min(SPLICE_SPAN));
        ring.pop(head);
        let mut src = [0.0f32; SPLICE_SPAN + 1];
        let src = &mut src[..if drop { tail.len() + 1 } else { tail.len() - 1 }];
        ring.pop(src);
        stretch(src, tail);
        start += len;
    }
}

/// Linearly resample `src` onto `dst` with both ends aligned. Both need at
/// least two samples.
#[inline]
fn stretch(src: &[f32], dst: &mut [f32]) {
    let last_src = src.len() - 1;
    let last_dst = dst.len() - 1;
    let scale = last_src as f32 / last_dst as f32;
    for (j, d) in dst[..last_dst].iter_mut().enumerate() {
        let pos = j as f32 * scale;
        let i = (pos as usize).min(last_src - 1);
        let frac = pos - i as f32;
        *d = src[i] + (src[i + 1] - src[i]) * frac;
    }
    dst[last_dst] = src[last_src];
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    const SR: f64 = 48_000.0;
    const TONE_HZ: f64 = 440.0;
    const AMP: f64 = 0.5;

    fn tone(i: u64) -> f32 {
        (AMP * (TAU * TONE_HZ * i as f64 / SR).sin()) as f32
    }

    /// The largest step between neighbours of the test tone.
    fn tone_max_step() -> f32 {
        (AMP * TAU * TONE_HZ / SR) as f32
    }

    fn max_step(x: &[f32]) -> f32 {
        x.windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f32::max)
    }

    // ── splice smoothing ────────────────────────────────────────────────────

    /// A tone near its zero crossing, where neighbours differ the most.
    fn steep_tone(len: usize) -> Vec<f32> {
        let quarter = (SR / TONE_HZ / 2.0) as u64; // a zero crossing
        (0..len as u64)
            .map(|i| tone(quarter - len as u64 / 2 + i))
            .collect()
    }

    #[test]
    fn dropping_a_sample_steps_no_more_than_the_span_stretch_allows() {
        let src = steep_tone(SPLICE_SPAN + 1 + 2);
        let ring = AudioRing::new(src.len());
        ring.push(&src);
        let mut out = vec![0.0; src.len() - 1];
        splice(&ring, &mut out, 1, true);

        assert!(ring.is_empty(), "consumes exactly one extra sample");
        assert_eq!(
            out[..out.len() - SPLICE_SPAN],
            src[..out.len() - SPLICE_SPAN]
        );
        assert_eq!(
            *out.last().unwrap(),
            *src.last().unwrap(),
            "span ends on an original sample"
        );
        // The span plays SPAN + 1 samples in SPAN, so local steps grow by
        // at most SPAN / (SPAN - 1), well under a plain drop's doubled step.
        let allowed = max_step(&src) * SPLICE_SPAN as f32 / (SPLICE_SPAN - 1) as f32;
        assert!(
            max_step(&out) <= allowed + 1e-6,
            "{} > {allowed}",
            max_step(&out)
        );
        let plain_drop_step = (src[SPLICE_SPAN / 2 + 1] - src[SPLICE_SPAN / 2 - 1]).abs();
        assert!(max_step(&out) < plain_drop_step);
    }

    #[test]
    fn duplicating_a_sample_never_steps_more_than_the_neighbours() {
        let src = steep_tone(SPLICE_SPAN - 1 + 2);
        let ring = AudioRing::new(src.len());
        ring.push(&src);
        let mut out = vec![0.0; src.len() + 1];
        splice(&ring, &mut out, 1, false);

        assert!(ring.is_empty(), "consumes one sample fewer than it plays");
        assert_eq!(*out.last().unwrap(), *src.last().unwrap());
        assert!(max_step(&out) <= max_step(&src) + 1e-6);
    }

    #[test]
    fn several_splices_in_one_block_stay_continuous() {
        let src: Vec<f32> = (0..1024 + 4).map(tone).collect();
        let ring = AudioRing::new(src.len());
        ring.push(&src);
        let mut out = vec![0.0; 1024];
        splice(&ring, &mut out, 4, true);
        assert!(ring.is_empty());
        let allowed = tone_max_step() * SPLICE_SPAN as f32 / (SPLICE_SPAN - 1) as f32;
        assert!(max_step(&out) <= allowed + 1e-6);
    }

    // ── clock simulation ────────────────────────────────────────────────────

    /// Two callbacks on independent clocks. The input clock runs `ppm`
    /// fast (negative: slow) relative to the output clock; each callback
    /// wakes up to `jitter` seconds late.
    #[derive(Clone, Copy)]
    struct Clocks {
        in_block: usize,
        out_block: usize,
        ppm: f64,
        jitter: f64,
        /// When the input starts, relative to the output (negative: earlier).
        input_start: f64,
    }

    impl Clocks {
        fn new(in_block: usize, out_block: usize, ppm: f64) -> Self {
            Self {
                in_block,
                out_block,
                ppm,
                jitter: 0.001,
                input_start: 0.0,
            }
        }
    }

    /// Everything a test may assert on, measured from `settle` seconds on.
    #[derive(Debug, Default)]
    struct Run {
        /// Output-callback time of the first block at full gain.
        live_at: Option<f64>,
        stats: DriftStats,
        /// Lowest fill left after an output block.
        min_leftover: i64,
        /// Highest fill seen by an output block.
        max_fill: usize,
        /// Largest step between consecutive output samples.
        max_step: f32,
        /// Any audible sample before going live.
        leaked_before_live: bool,
        target: usize,
        hysteresis: usize,
        input_samples: u64,
        output_samples: u64,
    }

    struct Lcg(u64);
    impl Lcg {
        fn unit(&mut self) -> f64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    /// Run `seconds` of output time, feeding the test tone. `pause` silences
    /// the input callback over a stretch of time.
    fn simulate(clocks: Clocks, seconds: f64, settle: f64, pause: Option<(f64, f64)>) -> Run {
        let bridge = Arc::new(ClockBridge::new(BRIDGE_CAPACITY));
        let mut reader = DriftReader::new(bridge.clone(), SR as f32);
        let in_period = clocks.in_block as f64 / (SR * (1.0 + clocks.ppm * 1e-6));
        let out_period = clocks.out_block as f64 / SR;
        let mut rng = Lcg(0x5eed);

        let mut run = Run {
            min_leftover: i64::MAX,
            ..Run::default()
        };
        let mut in_k = 0u64;
        let mut out_k = 0u64;
        let mut next_in = clocks.input_start + rng.unit() * clocks.jitter;
        let mut next_out = rng.unit() * clocks.jitter;
        let mut produced = 0u64;
        let mut in_buf = vec![0.0f32; clocks.in_block];
        let mut out_buf = vec![0.0f32; clocks.out_block];
        let mut prev: Option<f32> = None;
        let mut stats_at_settle = None;

        while next_out < seconds {
            if next_in <= next_out {
                let paused = pause.is_some_and(|(from, to)| next_in >= from && next_in < to);
                if !paused {
                    for s in &mut in_buf {
                        *s = tone(produced);
                        produced += 1;
                    }
                    bridge.push(&in_buf);
                    if next_in >= settle {
                        run.input_samples += in_buf.len() as u64;
                    }
                }
                in_k += 1;
                next_in = clocks.input_start + in_k as f64 * in_period + rng.unit() * clocks.jitter;
            } else {
                let fill = bridge.len();
                reader.read(&mut out_buf);
                let t = next_out;
                if run.live_at.is_none() {
                    if reader.is_live() {
                        run.live_at = Some(t);
                    } else if reader.mode == Mode::Starting && out_buf.iter().any(|&s| s != 0.0) {
                        run.leaked_before_live = true;
                    }
                }
                if t >= settle {
                    stats_at_settle.get_or_insert(reader.stats());
                    run.min_leftover = run.min_leftover.min(fill as i64 - out_buf.len() as i64);
                    run.max_fill = run.max_fill.max(fill);
                    run.output_samples += out_buf.len() as u64;
                    for &s in &out_buf {
                        if let Some(p) = prev {
                            run.max_step = run.max_step.max((s - p).abs());
                        }
                        prev = Some(s);
                    }
                }
                out_k += 1;
                next_out = out_k as f64 * out_period + rng.unit() * clocks.jitter;
            }
        }

        let end = reader.stats();
        let start = stats_at_settle.unwrap_or_default();
        run.stats = DriftStats {
            dropped: end.dropped - start.dropped,
            duplicated: end.duplicated - start.duplicated,
            underrun_samples: end.underrun_samples - start.underrun_samples,
            realigns: end.realigns - start.realigns,
        };
        run.target = reader.target_fill();
        run.hysteresis = reader.hysteresis();
        run
    }

    /// Several minutes of drift: bounded fill, no gaps, no realignments,
    /// a continuous tone, and net corrections matching the drift.
    fn assert_tracks_drift(clocks: Clocks, minutes: f64) {
        let seconds = minutes * 60.0;
        let settle = 2.0;
        let run = simulate(clocks, seconds, settle, None);
        let label = format!(
            "{}→{} at {:+} ppm",
            clocks.in_block, clocks.out_block, clocks.ppm
        );

        assert!(
            run.live_at.is_some_and(|t| t < 0.2),
            "{label}: slow to go live: {:?}",
            run.live_at
        );
        assert_eq!(
            run.stats.underrun_samples, 0,
            "{label}: zero-filled after settling: {run:?}"
        );
        assert_eq!(
            run.stats.realigns, 0,
            "{label}: realigned while tracking: {run:?}"
        );
        assert!(run.min_leftover >= 0, "{label}: FIFO ran dry: {run:?}");

        // Latency stays near the target: the band, one block-phase flip,
        // and the blocks in flight on top.
        let s = clocks.in_block.min(clocks.out_block);
        let bound = run.target + run.hysteresis + s + clocks.in_block + clocks.out_block;
        assert!(
            run.max_fill <= bound,
            "{label}: fill {} exceeds {bound}: {run:?}",
            run.max_fill
        );

        // Corrections remove exactly the surplus the faster clock produced,
        // give or take what the FIFO itself held at either end.
        let net = run.stats.dropped as i64 - run.stats.duplicated as i64;
        let surplus = run.input_samples as i64 - run.output_samples as i64;
        let slack = (bound + clocks.in_block) as i64;
        assert!(
            (net - surplus).abs() <= slack,
            "{label}: net {net} vs surplus {surplus}: {run:?}"
        );
        let expected = clocks.ppm * 1e-6 * SR * (seconds - settle);
        assert!(
            (net as f64 - expected).abs() <= slack as f64,
            "{label}: net {net} vs drift {expected:.0}"
        );
        // And they go one way: no hunting back and forth.
        let wrong_way = if clocks.ppm > 0.0 {
            run.stats.duplicated
        } else {
            run.stats.dropped
        };
        assert!(
            wrong_way as usize <= s + run.hysteresis,
            "{label}: {wrong_way} corrections against the drift"
        );

        // Every correction is smooth: the tone never steps more than its
        // own steepest step, stretched by one span.
        let allowed = tone_max_step() * SPLICE_SPAN as f32 / (SPLICE_SPAN - 1) as f32
            * (1.0 + clocks.ppm.abs() as f32 * 1e-6);
        assert!(
            run.max_step <= allowed + 1e-6,
            "{label}: step {} > {allowed}",
            run.max_step
        );
    }

    #[test]
    fn equal_blocks_mic_300_ppm_fast() {
        assert_tracks_drift(Clocks::new(512, 512, 300.0), 3.0);
    }

    #[test]
    fn equal_blocks_mic_300_ppm_slow() {
        assert_tracks_drift(Clocks::new(512, 512, -300.0), 3.0);
    }

    #[test]
    fn big_mic_blocks_small_output_blocks() {
        assert_tracks_drift(Clocks::new(512, 128, 300.0), 3.0);
        assert_tracks_drift(Clocks::new(512, 128, -300.0), 3.0);
    }

    #[test]
    fn small_mic_blocks_big_output_blocks() {
        assert_tracks_drift(Clocks::new(128, 512, -300.0), 3.0);
    }

    #[test]
    fn incommensurate_blocks_under_1000_ppm_stress() {
        assert_tracks_drift(Clocks::new(441, 480, 1000.0), 2.0);
        assert_tracks_drift(Clocks::new(480, 441, -1000.0), 2.0);
    }

    #[test]
    fn identical_clocks_need_no_corrections() {
        let mut clocks = Clocks::new(256, 256, 0.0);
        clocks.jitter = 0.0005;
        let run = simulate(clocks, 60.0, 1.0, None);
        assert_eq!(run.stats.underrun_samples, 0);
        assert!(run.stats.dropped + run.stats.duplicated <= 256, "{run:?}");
    }

    // ── start-up and recovery ────────────────────────────────────────────────

    #[test]
    fn startup_backlog_is_discarded_before_the_mic_is_heard() {
        let mut clocks = Clocks::new(512, 512, 100.0);
        // The input runs 250 ms before the output starts pulling.
        clocks.input_start = -0.25;
        let run = simulate(clocks, 5.0, 0.2, None);

        assert!(!run.leaked_before_live, "backlog audible before the trim");
        let live = run.live_at.expect("never went live");
        assert!(
            live < START_WINDOW_MS as f64 / 1000.0 + 0.05,
            "went live at {live:.3} s"
        );
        // From then on the FIFO holds the target, not the 250 ms backlog.
        let ceiling = run.target + run.hysteresis + 512 + 512 + 512;
        assert!(
            run.max_fill <= ceiling,
            "fill {} > {ceiling}: {run:?}",
            run.max_fill
        );
        assert_eq!(run.stats.underrun_samples, 0);
        assert_eq!(run.stats.realigns, 0);
    }

    #[test]
    fn startup_trim_lands_inside_the_band_at_once() {
        let mut clocks = Clocks::new(512, 128, 0.0);
        clocks.input_start = -0.1;
        clocks.jitter = 0.0;
        // Measured right after going live, before any smooth correction
        // could have moved the fill.
        let run = simulate(clocks, 0.25, 0.12, None);
        assert!(run.live_at.is_some());
        let low = run.min_leftover;
        let (t, h) = (run.target as i64, run.hysteresis as i64);
        assert!(
            low >= t - h && low <= t + h,
            "low point {low} outside {t}±{h}"
        );
        assert_eq!(run.stats.dropped + run.stats.duplicated, 0);
    }

    #[test]
    fn input_starting_late_builds_the_cushion_before_going_live() {
        let mut clocks = Clocks::new(256, 512, -200.0);
        clocks.input_start = 0.3;
        let run = simulate(clocks, 30.0, 0.5, None);

        let live = run.live_at.expect("never went live");
        assert!(
            live > 0.3 && live < 0.3 + START_WINDOW_MS as f64 / 1000.0 + 0.1,
            "went live at {live:.3} s"
        );
        assert_eq!(run.stats.underrun_samples, 0, "{run:?}");
        assert!(run.min_leftover >= 0);
    }

    #[test]
    fn a_stalled_input_realigns_in_one_step_and_recovers() {
        let clocks = Clocks::new(512, 512, 0.0);
        // Healthy, then 150 ms with no mic callbacks, then healthy again.
        let run = simulate(clocks, 20.0, 3.0, Some((3.0, 3.15)));
        assert!(
            run.stats.realigns >= 1,
            "starvation should realign: {run:?}"
        );

        // Within a second of the input coming back, the FIFO is healthy.
        let after = simulate(clocks, 20.0, 4.2, Some((3.0, 3.15)));
        assert_eq!(after.stats.underrun_samples, 0, "{after:?}");
        assert_eq!(after.stats.realigns, 0);
        assert!(after.min_leftover >= 0);
        let s = 512;
        assert!(after.max_fill <= after.target + after.hysteresis + 3 * s);
    }

    #[test]
    fn a_stalled_output_sheds_its_backlog_in_one_step() {
        // Model the output pausing: the input runs 200 ms ahead mid-stream by
        // pushing an extra burst.
        let bridge = Arc::new(ClockBridge::new(BRIDGE_CAPACITY));
        let mut reader = DriftReader::new(bridge.clone(), SR as f32);
        let block = [0.25f32; 256];
        let mut out = [0.0f32; 256];
        for _ in 0..400 {
            bridge.push(&block);
            reader.read(&mut out);
        }
        assert!(reader.is_live());
        for _ in 0..(0.2 * SR) as usize / 256 {
            bridge.push(&block);
        }
        let backlog = bridge.len();
        for _ in 0..200 {
            bridge.push(&block);
            reader.read(&mut out);
        }
        assert_eq!(reader.stats().realigns, 1);
        assert_eq!(bridge.stats().realigns, 1, "published for diagnostics");
        assert!(
            bridge.len() < backlog / 4,
            "backlog kept: {} of {backlog}",
            bridge.len()
        );
        assert!(reader.is_live());
    }

    #[test]
    fn silent_until_the_mic_delivers() {
        let bridge = Arc::new(ClockBridge::new(64));
        let mut reader = DriftReader::new(bridge, SR as f32);
        let mut out = [f32::NAN; 32];
        reader.read(&mut out);
        assert!(out.iter().all(|&s| s == 0.0));
        assert!(!reader.is_live());
    }
}
