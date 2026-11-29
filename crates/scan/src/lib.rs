//! Create PDF from Scanner: finds scanners and acquires pages, as encoded image files that
//! `pdfcraft_create::from_images` takes unchanged.
//!
//! * Windows: native WIA 2.0 (`windows/`), on a dedicated COM STA thread per operation.
//! * Elsewhere: a backend that reports [`ScanError::Unsupported`]; [`SUPPORTED`] lets the UI hide the entry.
//!
//! Everything but `src/windows/` is safe code and compiles and tests on every platform.

mod caps;
mod device;
mod error;
mod job;
mod options;
pub mod plan;

#[cfg(not(windows))]
mod stub;
#[cfg(windows)]
mod windows;

pub use caps::{COMMON_DPIS, DeviceCapabilities, PropertyValues, colors_from, dpi_choices, dpis_from, parse_attribute, snap_dpi, union_dpis};
pub use device::{PageFormat, ScanDevice, ScannedPage, into_image_inputs};
pub use error::ScanError;
pub use job::{CancelToken, CapabilityCache, DeviceSearch, ScanEvent, ScanJob, spawn_capabilities, spawn_list_devices};
pub use options::{ColorMode, DPI_CHOICES, PageSize, PaperSource, ScanOptions};

/// True where a scanner backend exists (Windows).
pub const SUPPORTED: bool = cfg!(windows);

/// A way to talk to scanners. Both calls block; call them from a worker thread ([`ScanJob`], [`spawn_list_devices`]).
pub trait ScannerBackend: Send + Sync {
    /// The scanners that are connected now.
    fn list_devices(&self) -> Result<Vec<ScanDevice>, ScanError>;

    /// What the scanner `device_id` supports. Unknown parts stay at the permissive default.
    fn capabilities(&self, device_id: &str) -> Result<DeviceCapabilities, ScanError>;

    /// Scan with `device_id` (from [`list_devices`](Self::list_devices)). Events arrive on `on_event` as they happen;
    /// pages are sent as `ScanEvent::Page` and are not collected here. Returns `Err(Cancelled)` when `cancel` was set.
    /// An empty feeder after at least one page ends the scan with `Ok`.
    fn scan(&self, device_id: &str, options: &ScanOptions, cancel: &CancelToken, on_event: &mut dyn FnMut(ScanEvent)) -> Result<(), ScanError>;
}

/// The backend for this platform.
#[must_use]
pub fn backend() -> &'static dyn ScannerBackend {
    #[cfg(windows)]
    {
        &windows::WiaBackend
    }
    #[cfg(not(windows))]
    {
        &stub::StubBackend
    }
}

/// Scan synchronously and collect every page (tests and the CLI; the UI uses [`ScanJob`]).
pub fn scan_blocking(device_id: &str, options: &ScanOptions, cancel: &CancelToken) -> Result<Vec<ScannedPage>, ScanError> {
    let mut pages = Vec::new();
    let result = backend().scan(device_id, options, cancel, &mut |event| {
        if let ScanEvent::Page(page) = event {
            pages.push(page);
        }
    });
    match result {
        Ok(()) | Err(ScanError::Cancelled) if !pages.is_empty() => Ok(pages),
        Ok(()) => Err(ScanError::NoPages),
        Err(e) => Err(e),
    }
}
