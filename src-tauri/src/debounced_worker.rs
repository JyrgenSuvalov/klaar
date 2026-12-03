//! Debounced worker thread for CoreAudio property-listener callbacks.
//!
//! CoreAudio runs property listeners on its own notification thread. Work
//! done there (locking, enumeration, Tauri calls that dispatch to the main
//! thread) delays every other HAL notification and can deadlock against a
//! main thread that is itself waiting on CoreAudio. Listeners therefore only
//! call [`Signal::notify`] from the C callback — an atomic store plus
//! `Thread::unpark`, both lock- and allocation-free — and the real work runs
//! on this worker once the burst has gone quiet for the debounce window.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle, Thread};
use std::time::{Duration, Instant};

/// Shared state between the notifying callback and the worker thread.
///
/// Listeners hand `Arc::as_ptr` of this to CoreAudio as client data; the
/// owning listener must unregister every callback before dropping its
/// [`DebouncedWorker`], so the pointee outlives every callback invocation.
pub struct Signal {
    /// Monotonic milliseconds since `epoch` of the most recent notify.
    /// Zero means "nothing pending".
    last_fire_ms: AtomicU64,
    /// Worker thread to unpark, set once right after spawning it.
    worker: OnceLock<Thread>,
    epoch: Instant,
}

impl Signal {
    fn now_ms(&self) -> u64 {
        u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Record a fire and wake the worker. Real-time safe: no allocation,
    /// no lock, no logging.
    pub fn notify(&self) {
        // 0 is reserved for "no pending fire".
        let now = self.now_ms().max(1);
        self.last_fire_ms.store(now, Ordering::Release);
        if let Some(worker) = self.worker.get() {
            worker.unpark();
        }
    }
}

/// Owns the worker thread. Dropping it stops and joins the worker, so
/// `on_fire` never runs after `drop` returns.
pub struct DebouncedWorker {
    signal: Arc<Signal>,
    shutdown: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl DebouncedWorker {
    /// Spawn a worker named `name` that runs `on_fire` once per burst of
    /// [`Signal::notify`] calls, after `debounce` has passed without another.
    pub fn spawn<F>(name: &str, debounce: Duration, on_fire: F) -> Result<Self, String>
    where
        F: Fn() + Send + 'static,
    {
        let signal = Arc::new(Signal {
            last_fire_ms: AtomicU64::new(0),
            worker: OnceLock::new(),
            epoch: Instant::now(),
        });
        let shutdown = Arc::new(AtomicBool::new(false));

        let signal_w = signal.clone();
        let shutdown_w = shutdown.clone();
        let debounce_ms = u64::try_from(debounce.as_millis()).unwrap_or(u64::MAX);
        let join = thread::Builder::new()
            .name(name.to_string())
            .spawn(move || worker_loop(&signal_w, &shutdown_w, debounce_ms, on_fire))
            .map_err(|e| format!("spawn {name} worker: {e}"))?;

        // Published after spawning; a notify that lands before this still
        // stamps `last_fire_ms`, which the worker reads on its first pass.
        let _ = signal.worker.set(join.thread().clone());

        Ok(Self {
            signal,
            shutdown,
            join: Some(join),
        })
    }

    pub fn signal(&self) -> &Arc<Signal> {
        &self.signal
    }
}

impl Drop for DebouncedWorker {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(t) = self.signal.worker.get() {
            t.unpark();
        }
        if let Some(join) = self.join.take() {
            // A worker that drops its own owner (on_fire releasing the last
            // reference) must not join itself.
            if join.thread().id() == thread::current().id() {
                return;
            }
            if let Err(e) = join.join() {
                log::warn!("debounced worker join failed: {e:?}");
            }
        }
    }
}

fn worker_loop<F: Fn()>(signal: &Signal, shutdown: &AtomicBool, debounce_ms: u64, on_fire: F) {
    loop {
        if shutdown.load(Ordering::Acquire) {
            break;
        }

        let stamp = signal.last_fire_ms.load(Ordering::Acquire);
        if stamp == 0 {
            // Nothing pending — sleep until notify() or drop unparks us.
            thread::park();
            continue;
        }

        let elapsed = signal.now_ms().saturating_sub(stamp);
        if elapsed >= debounce_ms {
            // compare_exchange so a notify that raced in after our load is
            // kept and gets its own quiet period instead of being dropped.
            if signal
                .last_fire_ms
                .compare_exchange(stamp, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                on_fire();
            }
        } else {
            thread::park_timeout(Duration::from_millis(debounce_ms - elapsed));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    const DEBOUNCE: Duration = Duration::from_millis(150);

    fn counting_worker() -> (DebouncedWorker, Arc<AtomicUsize>) {
        let count = Arc::new(AtomicUsize::new(0));
        let count_c = count.clone();
        let worker = DebouncedWorker::spawn("test-debounce", DEBOUNCE, move || {
            count_c.fetch_add(1, Ordering::SeqCst);
        })
        .expect("spawn worker");
        (worker, count)
    }

    /// Wait until `count` reaches `expected` (up to a generous deadline),
    /// then hold for another debounce window to prove it goes no further.
    /// A fixed sleep is not enough on a loaded CI runner, where the worker
    /// thread can be scheduled late.
    fn assert_settles_at(count: &AtomicUsize, expected: usize) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while count.load(Ordering::SeqCst) < expected && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(DEBOUNCE + Duration::from_millis(50));
        assert_eq!(count.load(Ordering::SeqCst), expected);
    }

    #[test]
    fn burst_of_notifies_runs_once() {
        let (worker, count) = counting_worker();
        let first = Instant::now();
        for _ in 0..3 {
            worker.signal().notify();
            thread::sleep(Duration::from_millis(15));
        }
        // An oversleeping runner can push the last notify past the window,
        // which legitimately produces a second run; that proves nothing.
        if first.elapsed() >= DEBOUNCE - Duration::from_millis(10) {
            eprintln!("inconclusive: notifies spread past the debounce window");
            return;
        }
        assert_settles_at(&count, 1);
    }

    #[test]
    fn separate_bursts_run_separately() {
        let (worker, count) = counting_worker();
        worker.signal().notify();
        assert_settles_at(&count, 1);
        worker.signal().notify();
        assert_settles_at(&count, 2);
    }

    #[test]
    fn drop_joins_and_suppresses_pending_fire() {
        let (worker, count) = counting_worker();
        let notified = Instant::now();
        worker.signal().notify();
        drop(worker);
        if notified.elapsed() >= DEBOUNCE - Duration::from_millis(10) {
            eprintln!("inconclusive: drop landed after the debounce window");
            return;
        }
        thread::sleep(DEBOUNCE + Duration::from_millis(50));
        assert_eq!(
            count.load(Ordering::SeqCst),
            0,
            "a fire still inside its debounce window must not run after drop"
        );
    }
}
