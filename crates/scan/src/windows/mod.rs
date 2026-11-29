//! The Windows backend: WIA 2.0 (`IWiaDevMgr2`, `IWiaItem2`, `IWiaTransfer`).
//!
//! This is the only module of the crate with `unsafe`: COM calls and the COM callback object.
//! Every `unsafe` block has a `SAFETY:` comment.
//!
//! Threading: WIA objects are created on, and only used from, one thread that has called
//! `CoInitializeEx(COINIT_APARTMENTTHREADED)` (a single-threaded apartment). [`on_sta`] gives every
//! backend call such a thread of its own, so callers may be on any thread (the UI thread excluded by
//! convention: both calls block). While `IWiaTransfer::Download` blocks in its out-of-process call,
//! COM delivers WIA's calls back into our callback object on that same thread (no message loop needed).
//! Events from the callback travel to the caller over a channel.
#![allow(unsafe_code)]

mod callback;
mod wia;

use std::sync::mpsc::{self, Sender};

use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

use crate::{CancelToken, DeviceCapabilities, ScanDevice, ScanError, ScanEvent, ScanOptions, ScannerBackend};

/// Where the STA thread sends what it learns.
pub(crate) type Emit = Sender<ScanEvent>;

pub struct WiaBackend;

impl ScannerBackend for WiaBackend {
    fn list_devices(&self) -> Result<Vec<ScanDevice>, ScanError> {
        on_sta(&mut |_| {}, |_| wia::list_devices())
    }

    fn capabilities(&self, device_id: &str) -> Result<DeviceCapabilities, ScanError> {
        on_sta(&mut |_| {}, |_| wia::capabilities(device_id))
    }

    fn scan(&self, device_id: &str, options: &ScanOptions, cancel: &CancelToken, on_event: &mut dyn FnMut(ScanEvent)) -> Result<(), ScanError> {
        let cancel = cancel.clone();
        on_sta(on_event, |emit| wia::scan(device_id, options, &cancel, emit))
    }
}

/// Initialises COM as an STA for its lifetime.
struct Apartment;

impl Apartment {
    fn enter() -> Result<Self, ScanError> {
        // SAFETY: called once on a thread this module just created; paired with `CoUninitialize` in `Drop`.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() { Ok(Self) } else { Err(ScanError::from_hresult("CoInitializeEx", hr.0 as u32, windows::core::Error::from(hr).message())) }
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: balances the successful `CoInitializeEx` in `enter`, on the same thread.
        unsafe { CoUninitialize() };
    }
}

/// Run `work` on a fresh STA thread. Events it sends are handed to `on_event` on the calling thread, as they arrive;
/// the call returns when the work is done and all its events have been delivered.
fn on_sta<T: Send>(on_event: &mut dyn FnMut(ScanEvent), work: impl FnOnce(&Emit) -> Result<T, ScanError> + Send) -> Result<T, ScanError> {
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let worker = std::thread::Builder::new().name("pdfcraft-wia-sta".into()).spawn_scoped(scope, move || {
            // The apartment (and every COM pointer `work` made) ends before the channel closes below.
            let result = Apartment::enter().and_then(|apartment| {
                let out = work(&tx);
                drop(apartment);
                out
            });
            drop(tx);
            result
        });
        let worker = worker.map_err(|e| ScanError::Other(format!("couldn't start the scanner thread: {e}")))?;
        for event in rx {
            on_event(event);
        }
        worker.join().map_err(|_| ScanError::Other("the scanner thread panicked".into()))?
    })
}
