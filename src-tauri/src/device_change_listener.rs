/// System-wide CoreAudio device change listener.
///
/// Registers a property listener on `kAudioHardwarePropertyDevices` to detect
/// when any audio device is added or removed from the system, so the app can
/// re-enumerate devices and check that the devices the engine uses still
/// exist.
///
/// The CoreAudio callback only signals a [`DebouncedWorker`]; `on_change`
/// runs on that worker once a burst of add/remove notifications has gone
/// quiet. Keeping enumeration, engine locking and Tauri calls off the HAL
/// notification thread means they cannot stall other CoreAudio clients or
/// deadlock against a main thread that is waiting on CoreAudio.
use coreaudio::sys::{
    kAudioHardwarePropertyDevices,
    kAudioObjectPropertyElementMain,
    kAudioObjectPropertyScopeGlobal,
    kAudioObjectSystemObject,
    AudioObjectAddPropertyListener,
    AudioObjectID,
    AudioObjectPropertyAddress,
    AudioObjectRemovePropertyListener,
    OSStatus,
};
use std::ffi::c_void;
use std::sync::Arc;
use std::time::Duration;

use crate::debounced_worker::{DebouncedWorker, Signal};

/// Coalesces the burst of notifications a single plug/unplug (or an
/// aggregate-device rebuild) produces into one `on_change` call.
const DEBOUNCE_MS: u64 = 150;

/// Holds the registered CoreAudio property listener for device changes.
///
/// On drop, the listener is unregistered from CoreAudio and then the worker
/// is stopped and joined.
pub struct DeviceChangeListener {
    /// Dropped after `Drop::drop` has unregistered the CoreAudio listener,
    /// so the `Signal` it owns outlives every callback.
    worker: DebouncedWorker,
}

// SAFETY: the raw client-data pointer handed to CoreAudio points into the
// worker's `Arc<Signal>`, which this struct keeps alive until after the
// listener is unregistered.
unsafe impl Send for DeviceChangeListener {}
unsafe impl Sync for DeviceChangeListener {}

fn devices_property_address() -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: kAudioHardwarePropertyDevices,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    }
}

/// The C-compatible callback that CoreAudio calls when devices change.
/// Real-time safe: only [`Signal::notify`].
extern "C" fn property_listener_callback(
    _in_object_id: AudioObjectID,
    _in_number_addresses: u32,
    _in_addresses: *const AudioObjectPropertyAddress,
    in_client_data: *mut c_void,
) -> OSStatus {
    if !in_client_data.is_null() {
        // SAFETY: `in_client_data` is `Arc::as_ptr` of the worker's signal,
        // which stays alive until the listener has been removed.
        let signal = unsafe { &*(in_client_data as *const Signal) };
        signal.notify();
    }
    0 // noErr
}

impl DeviceChangeListener {
    /// Register a listener on `kAudioHardwarePropertyDevices`.
    ///
    /// `on_change` runs on a dedicated worker thread, once per burst of
    /// device add/remove notifications.
    ///
    /// Returns `Err` if the worker cannot be spawned or CoreAudio refuses
    /// the registration.
    pub fn new<F>(on_change: F) -> Result<Self, String>
    where
        F: Fn() + Send + 'static,
    {
        let worker = DebouncedWorker::spawn(
            "device-change-listener",
            Duration::from_millis(DEBOUNCE_MS),
            on_change,
        )?;
        let client_data = Arc::as_ptr(worker.signal()) as *mut c_void;

        let status = unsafe {
            AudioObjectAddPropertyListener(
                kAudioObjectSystemObject,
                &devices_property_address(),
                Some(property_listener_callback),
                client_data,
            )
        };
        if status != 0 {
            return Err(format!(
                "AudioObjectAddPropertyListener failed: {:#010x}",
                status as u32
            ));
        }

        log::info!("Registered CoreAudio device change listener");
        Ok(Self { worker })
    }
}

impl Drop for DeviceChangeListener {
    fn drop(&mut self) {
        let client_data = Arc::as_ptr(self.worker.signal()) as *mut c_void;
        let status = unsafe {
            AudioObjectRemovePropertyListener(
                kAudioObjectSystemObject,
                &devices_property_address(),
                Some(property_listener_callback),
                client_data,
            )
        };
        if status != 0 {
            log::warn!(
                "AudioObjectRemovePropertyListener failed: {:#010x}",
                status as u32
            );
        } else {
            log::info!("Unregistered CoreAudio device change listener");
        }
    }
}
