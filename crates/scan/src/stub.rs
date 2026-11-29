//! The backend where there is no scanner support.

use crate::{CancelToken, DeviceCapabilities, ScanDevice, ScanError, ScanEvent, ScanOptions, ScannerBackend};

pub struct StubBackend;

impl ScannerBackend for StubBackend {
    fn list_devices(&self) -> Result<Vec<ScanDevice>, ScanError> {
        Err(ScanError::Unsupported)
    }

    fn capabilities(&self, _: &str) -> Result<DeviceCapabilities, ScanError> {
        Ok(DeviceCapabilities::default())
    }

    fn scan(&self, _: &str, _: &ScanOptions, _: &CancelToken, _: &mut dyn FnMut(ScanEvent)) -> Result<(), ScanError> {
        Err(ScanError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_unsupported() {
        assert_eq!(StubBackend.list_devices(), Err(ScanError::Unsupported));
        assert_eq!(StubBackend.capabilities("x"), Ok(DeviceCapabilities::default()));
        assert_eq!(crate::scan_blocking("x", &ScanOptions::default(), &CancelToken::default()), Err(ScanError::Unsupported));
    }
}
