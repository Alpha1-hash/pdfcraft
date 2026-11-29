//! Scanners and the pages they deliver.

/// A scanner the system knows about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanDevice {
    /// Opaque, backend-specific id (a WIA device id); pass it back to `scan`.
    pub id: String,
    /// The name to show.
    pub name: String,
}

/// The file format of a scanned page's bytes. All of them are formats `pdfcraft_create::from_images` reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageFormat {
    Png,
    Bmp,
    Tiff,
    Jpeg,
}

impl PageFormat {
    #[must_use]
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Bmp => "bmp",
            Self::Tiff => "tif",
            Self::Jpeg => "jpg",
        }
    }

    /// The format of an encoded image, from its first bytes.
    #[must_use]
    pub fn sniff(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some(Self::Png)
        } else if bytes.starts_with(b"BM") {
            Some(Self::Bmp)
        } else if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
            Some(Self::Tiff)
        } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
            Some(Self::Jpeg)
        } else {
            None
        }
    }
}

/// One scanned page: an encoded image file held in memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScannedPage {
    /// 1-based position in this scan.
    pub number: u32,
    pub format: PageFormat,
    pub bytes: Vec<u8>,
    /// The resolution the scanner reports it used (the requested one when it can't be read back).
    pub dpi: u32,
}

/// The `(file name, bytes)` list `pdfcraft_create::from_images` takes, from scanned pages.
/// The names make the document title "Scan" (a single page is "Scan 1").
#[must_use]
pub fn into_image_inputs(pages: Vec<ScannedPage>) -> Vec<(String, Vec<u8>)> {
    pages.into_iter().map(|p| (format!("Scan {}.{}", p.number, p.format.extension()), p.bytes)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_formats() {
        assert_eq!(PageFormat::sniff(b"\x89PNG\r\n\x1a\n...."), Some(PageFormat::Png));
        assert_eq!(PageFormat::sniff(b"BM12"), Some(PageFormat::Bmp));
        assert_eq!(PageFormat::sniff(b"II*\0"), Some(PageFormat::Tiff));
        assert_eq!(PageFormat::sniff(&[0xFF, 0xD8, 0xFF, 0xE0]), Some(PageFormat::Jpeg));
        assert_eq!(PageFormat::sniff(b"%PDF"), None);
    }

    #[test]
    fn names_pages_for_from_images() {
        let pages = vec![
            ScannedPage { number: 1, format: PageFormat::Png, bytes: vec![1], dpi: 300 },
            ScannedPage { number: 2, format: PageFormat::Bmp, bytes: vec![2], dpi: 300 },
        ];
        let names: Vec<String> = into_image_inputs(pages).into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, ["Scan 1.png", "Scan 2.bmp"]);
    }
}
