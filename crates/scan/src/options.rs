//! What the person asks of the scanner.

/// Where the paper comes from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PaperSource {
    /// The flatbed when the scanner has one, otherwise the feeder.
    #[default]
    Auto,
    Flatbed,
    /// The automatic document feeder (ADF), one side of each sheet.
    Feeder,
    /// The feeder, both sides of each sheet.
    Duplex,
}

impl PaperSource {
    /// The sources the dialog offers, in order.
    pub const ALL: [PaperSource; 4] = [Self::Auto, Self::Flatbed, Self::Feeder, Self::Duplex];

    /// True when the sheets come through the feeder, so the number of pages is not known up front.
    #[must_use]
    pub fn uses_feeder(self) -> bool {
        matches!(self, Self::Feeder | Self::Duplex)
    }
}

/// Colour depth of the scan.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColorMode {
    #[default]
    Color,
    Gray,
    /// Black and white (1 bit, thresholded by the scanner).
    BlackWhite,
}

impl ColorMode {
    pub const ALL: [ColorMode; 3] = [Self::Color, Self::Gray, Self::BlackWhite];
}

/// Page area. `Auto` keeps the scanner's default (the whole bed or the feeder's sheet size).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PageSize {
    #[default]
    Auto,
    A4,
    Letter,
    Legal,
    A5,
}

impl PageSize {
    pub const ALL: [PageSize; 5] = [Self::Auto, Self::A4, Self::Letter, Self::Legal, Self::A5];

    /// Width and height in thousandths of an inch, or `None` for `Auto`.
    #[must_use]
    pub fn thousandths_of_inch(self) -> Option<(u32, u32)> {
        match self {
            Self::Auto => None,
            Self::A4 => Some((8268, 11693)),
            Self::Letter => Some((8500, 11000)),
            Self::Legal => Some((8500, 14000)),
            Self::A5 => Some((5827, 8268)),
        }
    }
}

/// The resolutions the dialog offers.
pub const DPI_CHOICES: [u32; 6] = [100, 150, 200, 300, 400, 600];

/// Settings for one scan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanOptions {
    pub source: PaperSource,
    pub color: ColorMode,
    /// Requested resolution, both axes. The scanner may pick the nearest one it has; the pages report the real one.
    pub dpi: u32,
    pub page_size: PageSize,
    /// Most pages to accept from a feeder (0 = until the feeder is empty).
    pub max_pages: u32,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self { source: PaperSource::Auto, color: ColorMode::Color, dpi: 300, page_size: PageSize::Auto, max_pages: 0 }
    }
}
