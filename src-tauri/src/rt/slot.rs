//! Hand an `Arc<T>` to a real-time thread and take it back safely.

use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// A slot through which a command thread publishes an optional `Arc<T>` to
/// a real-time callback, and later withdraws it without the callback ever
/// touching freed memory.
///
/// The callback borrows the value with [`HandoffSlot::with`]: two atomic
/// increments and a load, no allocation, no lock, no reference-count
/// traffic (so the value is never dropped on the audio thread). The command
/// thread swaps values with [`HandoffSlot::replace`], which only drops the
/// previous `Arc` after waiting out any `with` call that might still be
/// using it.
///
/// Why this is sound: `with` registers itself in `readers` *before* loading
/// the pointer, and `replace` swaps the pointer *before* checking
/// `readers`; all four operations are `SeqCst`, so they fall in one total
/// order. Either the reader's load comes after the swap (it sees the new
/// value) or its registration comes before the writer's check (the writer
/// waits for it). The wait is at most one callback's critical section.
pub struct HandoffSlot<T> {
    ptr: AtomicPtr<T>,
    readers: AtomicUsize,
    /// Keeps the published value alive. Locked only by `replace`, so the
    /// audio thread never contends on it.
    owner: Mutex<Option<Arc<T>>>,
}

impl<T> HandoffSlot<T> {
    pub fn new() -> Self {
        Self {
            ptr: AtomicPtr::new(std::ptr::null_mut()),
            readers: AtomicUsize::new(0),
            owner: Mutex::new(None),
        }
    }

    /// Publish `next` (or clear the slot with `None`). Returns once no
    /// callback can still observe the previous value, which is then
    /// dropped here. Not real-time safe: may briefly wait for the callback.
    pub fn replace(&self, next: Option<Arc<T>>) {
        let mut owner = self.owner.lock().unwrap_or_else(PoisonError::into_inner);
        let ptr = next
            .as_ref()
            .map_or(std::ptr::null_mut(), |arc| Arc::as_ptr(arc).cast_mut());
        self.ptr.store(ptr, Ordering::SeqCst);
        while self.readers.load(Ordering::SeqCst) != 0 {
            std::thread::yield_now();
        }
        let previous = std::mem::replace(&mut *owner, next);
        drop(owner);
        drop(previous);
    }

    /// Whether a value is currently published.
    pub fn is_set(&self) -> bool {
        !self.ptr.load(Ordering::SeqCst).is_null()
    }

    /// Run `f` on the published value, if any. Real-time safe.
    #[inline]
    pub fn with<R>(&self, f: impl FnOnce(&T) -> R) -> Option<R> {
        let _reader = ReaderGuard::enter(&self.readers);
        let ptr = self.ptr.load(Ordering::SeqCst);
        // SAFETY: a non-null `ptr` came from an `Arc` that `owner` keeps
        // alive until `replace` has swapped it out *and* seen `readers`
        // drop to zero. We are registered in `readers` until `_reader` is
        // dropped at the end of this function, after the borrow ends, so
        // the pointee outlives it. Only shared access is handed out.
        let value = unsafe { ptr.as_ref() }?;
        Some(f(value))
    }
}

impl<T> Default for HandoffSlot<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// Deregisters the reader even if the closure unwinds, so a panic can't
/// leave `replace` waiting forever.
struct ReaderGuard<'a>(&'a AtomicUsize);

impl<'a> ReaderGuard<'a> {
    #[inline]
    fn enter(readers: &'a AtomicUsize) -> Self {
        readers.fetch_add(1, Ordering::SeqCst);
        Self(readers)
    }
}

impl Drop for ReaderGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;
    use std::time::Duration;

    /// Records when it is dropped.
    struct Tracked(Arc<AtomicBool>);
    impl Drop for Tracked {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn empty_slot_yields_nothing() {
        let slot: HandoffSlot<u32> = HandoffSlot::new();
        assert!(!slot.is_set());
        assert_eq!(slot.with(|v| *v), None);
    }

    #[test]
    fn publish_read_and_clear() {
        let slot = HandoffSlot::new();
        slot.replace(Some(Arc::new(7u32)));
        assert!(slot.is_set());
        assert_eq!(slot.with(|v| *v), Some(7));

        slot.replace(Some(Arc::new(8u32)));
        assert_eq!(slot.with(|v| *v), Some(8));

        slot.replace(None);
        assert!(!slot.is_set());
        assert_eq!(slot.with(|v| *v), None);
    }

    #[test]
    fn replace_drops_the_previous_value_and_only_that() {
        let dropped = Arc::new(AtomicBool::new(false));
        let slot = HandoffSlot::new();
        slot.replace(Some(Arc::new(Tracked(dropped.clone()))));
        assert!(!dropped.load(Ordering::SeqCst));
        slot.replace(None);
        assert!(dropped.load(Ordering::SeqCst), "slot held the last Arc");
    }

    /// The use-after-free scenario: a callback has already loaded the value
    /// when the command thread withdraws it. `replace` must not drop the
    /// value until the callback is done with it.
    #[test]
    fn replace_waits_for_an_in_flight_reader() {
        let dropped = Arc::new(AtomicBool::new(false));
        let slot = Arc::new(HandoffSlot::new());
        slot.replace(Some(Arc::new(Tracked(dropped.clone()))));

        let (entered_tx, entered_rx) = mpsc::channel();
        let reader = {
            let slot = slot.clone();
            std::thread::spawn(move || {
                slot.with(|tracked| {
                    entered_tx.send(()).unwrap();
                    std::thread::sleep(Duration::from_millis(100));
                    // Still alive while borrowed, even though `replace` has
                    // been called on the other thread by now.
                    assert!(!tracked.0.load(Ordering::SeqCst), "freed while in use");
                })
                .expect("value was published");
            })
        };

        entered_rx.recv().unwrap();
        slot.replace(None);
        assert!(dropped.load(Ordering::SeqCst));
        reader.join().expect("reader saw the value freed under it");
    }

    #[test]
    fn panicking_reader_does_not_wedge_replace() {
        let slot = Arc::new(HandoffSlot::new());
        slot.replace(Some(Arc::new(1u32)));
        let s = slot.clone();
        let result = std::thread::spawn(move || s.with(|_| panic!("boom"))).join();
        assert!(result.is_err());
        // Would spin forever if the reader count leaked.
        slot.replace(None);
        assert!(!slot.is_set());
    }
}
