/// Device disconnection monitoring.
///
/// Uses `coreaudio::audio_unit::macos_helpers::AliveListener` to detect when
/// the engine's input or output device stops being alive. A background thread
/// polls both listeners at 500 ms intervals. On disconnection it calls the
/// provided callback once (which stops the engine run it was started for and
/// notifies the frontend).
///
/// Kept alongside `DeviceChangeListener`, which catches devices leaving the
/// device list: liveness is a separate CoreAudio property, and the two are
/// not guaranteed to change together.
use coreaudio::audio_unit::macos_helpers::AliveListener;
use coreaudio::sys::AudioDeviceID;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

/// Runs in the background and calls `on_disconnect` when either device dies.
///
/// Dropped when the engine is stopped — the background thread exits at the next
/// poll cycle via the `running` atomic flag. A callback can still be in flight
/// when the monitor is dropped, so the callback itself must check that the
/// run it belongs to is still the live one.
pub struct DeviceMonitor {
    running: Arc<AtomicBool>,
}

impl DeviceMonitor {
    /// Start monitoring `input_id` and `output_id`. Calls `on_disconnect` (once)
    /// if either device becomes unavailable.
    pub fn start<F>(input_id: AudioDeviceID, output_id: AudioDeviceID, on_disconnect: F) -> Self
    where
        F: Fn() + Send + 'static,
    {
        let running = Arc::new(AtomicBool::new(true));
        let running_clone = running.clone();

        thread::spawn(move || {
            // AliveListeners are !Send (they hold raw pointers), so we create them inside
            // the thread that uses them.
            let mut input_listener = AliveListener::new(input_id);
            let mut output_listener = AliveListener::new(output_id);

            if input_listener.register().is_err() || output_listener.register().is_err() {
                // If registration fails, we can't monitor — exit silently.
                return;
            }

            loop {
                thread::sleep(Duration::from_millis(500));
                // Re-check after the sleep: the engine may have been stopped
                // (and this monitor dropped) while we slept.
                if !running_clone.load(Ordering::Acquire) {
                    break;
                }
                if !input_listener.is_alive() || !output_listener.is_alive() {
                    on_disconnect();
                    break;
                }
            }

            // Listeners unregister themselves on drop (AliveListener::Drop calls unregister).
        });

        Self { running }
    }
}

impl Drop for DeviceMonitor {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
    }
}
