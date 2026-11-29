//! `IWiaTransferCallback`: where WIA delivers the pages of a transfer.
//!
//! WIA 2.0 calls `GetNextStream` once per page for somewhere to write the image, reports progress through
//! `TransferCallback`, and marks the end of each page with `WIA_TRANSFER_MSG_END_OF_STREAM`. Each page gets
//! its own in-memory `IStream` (`CreateStreamOnHGlobal`); when the page ends the bytes are read out and sent
//! as a `ScanEvent::Page`. Returning `S_FALSE` from either method asks WIA to cancel the transfer.

use std::cell::RefCell;

use windows::Win32::Devices::ImageAcquisition::{
    IWiaTransferCallback, IWiaTransferCallback_Impl, WIA_TRANSFER_MSG_END_OF_STREAM, WIA_TRANSFER_MSG_STATUS, WiaTransferParams,
};
use windows::Win32::Foundation::{HGLOBAL, S_FALSE};
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::{IStream, STREAM_SEEK_END, STREAM_SEEK_SET};
use windows::core::{BSTR, Error, Result, implement};

use super::Emit;
use crate::{CancelToken, PageFormat, ScanError, ScanEvent, ScannedPage};

#[derive(Default)]
struct State {
    /// The stream WIA is writing the current page into.
    current: Option<IStream>,
    /// Pages WIA has asked a stream for.
    started: u32,
    /// Pages sent on.
    delivered: u32,
    /// The first problem the callback met (bad image, WIA reporting an error on a message).
    failure: Option<ScanError>,
}

#[implement(IWiaTransferCallback)]
pub struct TransferSink {
    emit: Emit,
    cancel: CancelToken,
    /// The resolution the scanner is set to; stamped on each page.
    dpi: u32,
    /// Most pages to keep (0 = no limit).
    max_pages: u32,
    state: RefCell<State>,
}

impl TransferSink {
    pub fn new(emit: Emit, cancel: CancelToken, dpi: u32, max_pages: u32) -> Self {
        Self { emit, cancel, dpi, max_pages, state: RefCell::new(State::default()) }
    }

    /// Pages sent on so far.
    pub fn delivered(&self) -> u32 {
        self.state.borrow().delivered
    }

    /// The first problem the callback met, if any.
    pub fn take_failure(&self) -> Option<ScanError> {
        self.state.borrow_mut().failure.take()
    }

    /// Read the finished page out of its stream and send it. Safe to call when nothing is pending
    /// (also called after `Download` returns, for drivers that don't send END_OF_STREAM).
    pub fn finish_current(&self) {
        let stream = self.state.borrow_mut().current.take();
        let Some(stream) = stream else { return };
        let bytes = match read_stream(&stream) {
            Ok(bytes) => bytes,
            Err(e) => {
                self.fail(ScanError::from_hresult("reading the scanned page", e.code().0 as u32, e.message()));
                return;
            }
        };
        log::debug!("scan: page stream finished, {} bytes", bytes.len());
        // An empty stream is a driver glitch NAPS2 also skips (the next stream carries the page).
        if bytes.is_empty() {
            return;
        }
        let Some(format) = PageFormat::sniff(&bytes) else {
            self.fail(ScanError::Other("the scanner returned an image in a format PdfCraft can't read".into()));
            return;
        };
        if self.max_pages > 0 && self.state.borrow().delivered >= self.max_pages {
            log::debug!("scan: page over the limit of {} dropped", self.max_pages);
            return;
        }
        let number = {
            let mut state = self.state.borrow_mut();
            state.delivered += 1;
            state.delivered
        };
        log::debug!("scan: page {number} done ({format:?}, {} bytes)", bytes.len());
        let _ = self.emit.send(ScanEvent::Page(ScannedPage { number, format, bytes, dpi: self.dpi }));
    }

    fn fail(&self, error: ScanError) {
        let mut state = self.state.borrow_mut();
        if state.failure.is_none() {
            state.failure = Some(error);
        }
    }

    fn cancelled() -> Error {
        // S_FALSE ("stop, but not an error") is how a callback cancels a WIA transfer.
        Error::from_hresult(S_FALSE)
    }
}

impl IWiaTransferCallback_Impl for TransferSink_Impl {
    fn TransferCallback(&self, _lflags: i32, params: *const WiaTransferParams) -> Result<()> {
        if self.cancel.is_cancelled() {
            log::debug!("scan: cancel requested; asking WIA to stop (S_FALSE)");
            return Err(TransferSink::cancelled());
        }
        // SAFETY: WIA passes a pointer to a `WiaTransferParams` valid for the duration of the call; null is handled.
        let Some(params) = (unsafe { params.as_ref() }) else { return Ok(()) };
        match u32::try_from(params.lMessage) {
            Ok(WIA_TRANSFER_MSG_STATUS) => log::trace!("scan: status {}%", params.lPercentComplete),
            _ => log::debug!(
                "scan: callback message {} ({}%, {} bytes, hr 0x{:08X})",
                params.lMessage,
                params.lPercentComplete,
                params.ulTransferredBytes,
                params.hrErrorStatus.0 as u32
            ),
        }
        match u32::try_from(params.lMessage) {
            Ok(WIA_TRANSFER_MSG_STATUS) => {
                let page = self.state.borrow().started;
                let percent = u8::try_from(params.lPercentComplete.clamp(0, 100)).unwrap_or(0);
                let _ = self.emit.send(ScanEvent::Progress { page, percent });
            }
            Ok(WIA_TRANSFER_MSG_END_OF_STREAM) => self.finish_current(),
            // NEW_PAGE, END_OF_TRANSFER and DEVICE_STATUS need nothing: the next `GetNextStream` starts the page.
            _ => {}
        }
        if params.hrErrorStatus.is_err() {
            let code = params.hrErrorStatus;
            self.fail(ScanError::from_hresult("the transfer", code.0 as u32, Error::from_hresult(code).message()));
        }
        Ok(())
    }

    fn GetNextStream(&self, _lflags: i32, item_name: &BSTR, _full_item_name: &BSTR) -> Result<IStream> {
        log::debug!("scan: next stream requested for item {item_name}");
        if self.cancel.is_cancelled() {
            log::debug!("scan: cancel requested before the next page");
            return Err(TransferSink::cancelled());
        }
        // A page that never got END_OF_STREAM is complete once the next one starts.
        self.finish_current();
        // SAFETY: a null HGLOBAL asks COM to allocate the global memory; `true` frees it with the last release.
        let stream = unsafe { CreateStreamOnHGlobal(HGLOBAL::default(), true) }?;
        let page = {
            let mut state = self.state.borrow_mut();
            state.started += 1;
            state.current = Some(stream.clone());
            state.started
        };
        let _ = self.emit.send(ScanEvent::PageStarted(page));
        Ok(stream)
    }
}

/// All the bytes written to an in-memory stream.
fn read_stream(stream: &IStream) -> Result<Vec<u8>> {
    let mut size = 0u64;
    // SAFETY: `size` outlives the call; the stream is a live COM object owned by this thread.
    unsafe { stream.Seek(0, STREAM_SEEK_END, Some(&mut size)) }?;
    // SAFETY: as above.
    unsafe { stream.Seek(0, STREAM_SEEK_SET, None) }?;
    let total = usize::try_from(size).map_err(|_| Error::from_hresult(windows::Win32::Foundation::E_OUTOFMEMORY))?;
    let mut bytes = vec![0u8; total];
    let mut filled = 0usize;
    while filled < total {
        let want = u32::try_from(total - filled).unwrap_or(u32::MAX);
        let mut read = 0u32;
        // SAFETY: the destination is `want` bytes inside `bytes` (filled + want <= total); `read` outlives the call.
        unsafe { stream.Read(bytes.as_mut_ptr().add(filled).cast(), want, Some(&mut read)) }.ok()?;
        if read == 0 {
            break;
        }
        filled += read as usize;
    }
    bytes.truncate(filled);
    Ok(bytes)
}
