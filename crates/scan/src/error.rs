//! Scan errors, with the WIA status codes mapped to something a person can act on.

/// Why a scan or a device listing failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScanError {
    /// Scanning is only implemented on Windows (WIA).
    #[error("scanning is only supported on Windows")]
    Unsupported,
    /// The person stopped the scan. Pages scanned before that are still delivered.
    #[error("the scan was cancelled")]
    Cancelled,
    #[error("no scanner was found")]
    NoDevice,
    #[error("the scanner is offline or turned off")]
    Offline,
    #[error("the scanner is busy; try again in a moment")]
    Busy,
    #[error("the scanner is warming up; try again in a moment")]
    WarmingUp,
    #[error("the document feeder is empty; load pages and try again")]
    FeederEmpty,
    #[error("paper is jammed in the scanner")]
    PaperJam,
    #[error("the scanner cover is open")]
    CoverOpen,
    #[error("the scanner doesn't have a document feeder")]
    NoFeeder,
    #[error("the scanner doesn't scan both sides of a page")]
    NoDuplex,
    #[error("the scanner did not deliver any pages")]
    NoPages,
    /// Any other COM / WIA failure: what was being done, the HRESULT and Windows' text for it.
    #[error("{context} failed (0x{hresult:08X}): {message}")]
    Com { context: &'static str, hresult: u32, message: String },
    /// An internal failure that is not a COM status (a worker thread died, ...).
    #[error("{0}")]
    Other(String),
}

// WIA's own HRESULTs (`wiadef.h`: WIA_ERROR_*). Plain numbers so the mapping is testable on every platform.
const WIA_ERROR_PAPER_JAM: u32 = 0x8021_0002;
const WIA_ERROR_PAPER_EMPTY: u32 = 0x8021_0003;
const WIA_ERROR_OFFLINE: u32 = 0x8021_0005;
const WIA_ERROR_BUSY: u32 = 0x8021_0006;
const WIA_ERROR_WARMING_UP: u32 = 0x8021_0007;
const WIA_ERROR_COVER_OPEN: u32 = 0x8021_0016;
/// `WIA_ERROR_NO_DEVICE_AVAILABLE`: nothing matches the device id (unplugged since the list was made).
const WIA_ERROR_NO_DEVICE: u32 = 0x8021_0015;
/// `WIA_S_NO_DEVICE_AVAILABLE`, which some enumerations return as a failure.
const WIA_S_NO_DEVICE: u32 = 0x8021_0004 | 0x8000_0000;

impl ScanError {
    /// The error for a failed COM call; `message` is Windows' text for the code.
    #[must_use]
    pub fn from_hresult(context: &'static str, hresult: u32, message: String) -> Self {
        match hresult {
            WIA_ERROR_PAPER_JAM => Self::PaperJam,
            WIA_ERROR_PAPER_EMPTY => Self::FeederEmpty,
            WIA_ERROR_OFFLINE => Self::Offline,
            WIA_ERROR_BUSY => Self::Busy,
            WIA_ERROR_WARMING_UP => Self::WarmingUp,
            WIA_ERROR_COVER_OPEN => Self::CoverOpen,
            WIA_ERROR_NO_DEVICE | WIA_S_NO_DEVICE => Self::NoDevice,
            _ => Self::Com { context, hresult, message },
        }
    }

    /// True for "the feeder ran out of paper", which ends a feeder scan rather than failing it
    /// once at least one page has arrived.
    #[must_use]
    pub fn is_feeder_empty(&self) -> bool {
        matches!(self, Self::FeederEmpty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wia_codes_map_to_actionable_errors() {
        assert_eq!(ScanError::from_hresult("x", 0x8021_0003, String::new()), ScanError::FeederEmpty);
        assert_eq!(ScanError::from_hresult("x", 0x8021_0002, String::new()), ScanError::PaperJam);
        assert_eq!(ScanError::from_hresult("x", 0x8021_0016, String::new()), ScanError::CoverOpen);
        assert!(matches!(ScanError::from_hresult("x", 0x8000_4005, "boom".into()), ScanError::Com { hresult: 0x8000_4005, .. }));
    }

    #[test]
    fn com_error_shows_the_code() {
        let e = ScanError::from_hresult("CreateDevice", 0x8000_4005, "Unspecified error".into());
        assert_eq!(e.to_string(), "CreateDevice failed (0x80004005): Unspecified error");
    }
}
