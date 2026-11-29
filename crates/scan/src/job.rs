//! A scan running on its own thread, reported through a channel the UI polls each frame.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use std::collections::HashMap;

use crate::caps::DeviceCapabilities;
use crate::device::{ScanDevice, ScannedPage};
use crate::error::ScanError;
use crate::options::ScanOptions;

/// Shared flag the UI sets to stop a scan; the backend checks it between progress messages.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// What a running scan reports.
#[derive(Debug)]
pub enum ScanEvent {
    /// The scanner started on page `n` (1-based).
    PageStarted(u32),
    /// Progress of the page being scanned, 0..=100.
    Progress { page: u32, percent: u8 },
    /// A page arrived.
    Page(ScannedPage),
    /// The scanner is set to `used` dpi though `asked` was chosen: the driver refused `asked` (then `used` is its
    /// nearest listed resolution) or substituted its own. Pages are stamped with `used`.
    Resolution { asked: u32, used: u32, refused: bool },
    /// The scan ended. After `Err(Cancelled)` or any other error the pages already sent are still good.
    Finished(Result<(), ScanError>),
}

/// A scan on its own thread (on Windows the thread is the COM STA the WIA objects live on).
pub struct ScanJob {
    // A `Mutex` makes the job `Sync`, which the UI's app state needs; only one thread polls.
    events: Mutex<Receiver<ScanEvent>>,
    cancel: CancelToken,
    thread: Option<JoinHandle<()>>,
}

impl ScanJob {
    /// Start scanning. `wake` runs after each event is queued (the UI passes `ctx.request_repaint`).
    pub fn start(device_id: String, options: ScanOptions, wake: impl Fn() + Send + 'static) -> Self {
        let (tx, events) = mpsc::channel();
        let cancel = CancelToken::default();
        let token = cancel.clone();
        let thread = std::thread::Builder::new().name("pdfcraft-scan".into()).spawn(move || {
            let send = |event: ScanEvent| {
                // The receiver is gone when the dialog was closed; nothing is waiting for the pages then.
                let _ = tx.send(event);
                wake();
            };
            let result = crate::backend().scan(&device_id, &options, &token, &mut |event| send(event));
            send(ScanEvent::Finished(result));
        });
        let (thread, events) = match thread {
            Ok(handle) => (Some(handle), events),
            Err(e) => {
                let (tx, rx) = mpsc::channel();
                let _ = tx.send(ScanEvent::Finished(Err(ScanError::Other(format!("couldn't start the scan thread: {e}")))));
                (None, rx)
            }
        };
        Self { events: Mutex::new(events), cancel, thread }
    }

    /// Ask the scanner to stop. The job still ends with a `Finished` event.
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// The next event, if one has arrived.
    pub fn poll(&self) -> Option<ScanEvent> {
        match self.events.lock().unwrap_or_else(PoisonError::into_inner).try_recv() {
            Ok(event) => Some(event),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(ScanEvent::Finished(Err(ScanError::Other("the scan stopped unexpectedly".into())))),
        }
    }
}

impl Drop for ScanJob {
    fn drop(&mut self) {
        // Closing the dialog mid-scan stops the scanner; the thread ends on its own.
        self.cancel.cancel();
        drop(self.thread.take());
    }
}

/// A search for scanners running on a thread of its own.
pub struct DeviceSearch {
    result: Mutex<Receiver<Result<Vec<ScanDevice>, ScanError>>>,
}

impl DeviceSearch {
    /// The outcome, once the search has finished.
    pub fn poll(&self) -> Option<Result<Vec<ScanDevice>, ScanError>> {
        match self.result.lock().unwrap_or_else(PoisonError::into_inner).try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(ScanError::Other("the scanner search stopped unexpectedly".into()))),
        }
    }
}

/// Look for scanners on a thread of its own. `wake` runs when the result is ready.
pub fn spawn_list_devices(wake: impl Fn() + Send + 'static) -> DeviceSearch {
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("pdfcraft-scan-list".into()).spawn({
        let tx = tx.clone();
        move || {
            let _ = tx.send(crate::backend().list_devices());
            wake();
        }
    });
    if let Err(e) = spawned {
        let _ = tx.send(Err(ScanError::Other(format!("couldn't start the scanner search: {e}"))));
    }
    DeviceSearch { result: Mutex::new(rx) }
}

/// Capabilities read in the background, by device id. Clones share the same table.
#[derive(Clone, Debug, Default)]
pub struct CapabilityCache(Arc<Mutex<HashMap<String, DeviceCapabilities>>>);

impl CapabilityCache {
    /// The device's capabilities once read; `None` while the probe is still running.
    #[must_use]
    pub fn get(&self, device_id: &str) -> Option<DeviceCapabilities> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).get(device_id).cloned()
    }

    /// Record capabilities (the probe, and tests).
    pub fn insert(&self, device_id: impl Into<String>, caps: DeviceCapabilities) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).insert(device_id.into(), caps);
    }
}

/// Read each device's capabilities on a thread of its own, one device after another. A device whose
/// capabilities can't be read gets the permissive default. `wake` runs after each one.
pub fn spawn_capabilities(device_ids: Vec<String>, wake: impl Fn() + Send + 'static) -> CapabilityCache {
    let cache = CapabilityCache::default();
    let shared = cache.clone();
    let spawned = std::thread::Builder::new().name("pdfcraft-scan-caps".into()).spawn(move || {
        for id in device_ids {
            let caps = crate::backend().capabilities(&id).unwrap_or_else(|e| {
                log::warn!("scanner capabilities for {id}: {e}");
                DeviceCapabilities::default()
            });
            shared.insert(id, caps);
            wake();
        }
    });
    if let Err(e) = spawned {
        log::warn!("couldn't start the scanner capability probe: {e}");
    }
    cache
}
