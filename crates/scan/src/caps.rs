//! What a scanner can do, so the dialog offers only what it supports.
//!
//! WIA describes a property's valid values through `IWiaPropertyStorage::GetPropertyAttributes`: a range
//! (min, nominal, max, step), a list, or a set of flag bits. [`PropertyValues`] is that description without COM,
//! so turning it into choices is testable everywhere.

use crate::options::{ColorMode, DPI_CHOICES, PaperSource, ScanOptions};

/// A WIA property's valid values (`WIA_PROP_RANGE` / `WIA_PROP_LIST` / `WIA_PROP_FLAG`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PropertyValues {
    /// The driver didn't say (or the attribute couldn't be read).
    Unknown,
    Range {
        min: i32,
        max: i32,
        step: i32,
    },
    List(Vec<i32>),
    Flags {
        valid: i32,
    },
}

/// What a scanner supports. The default allows everything: "unknown" never hides a choice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceCapabilities {
    pub flatbed: bool,
    pub feeder: bool,
    /// The feeder can scan both sides.
    pub duplex: bool,
    /// The resolutions the scanner offers (all its sources together), ascending; empty when not known (then all of
    /// [`DPI_CHOICES`] are offered).
    pub dpis: Vec<u32>,
    /// The colour modes the scanner takes; empty when not known (all are offered).
    pub colors: Vec<ColorMode>,
}

impl Default for DeviceCapabilities {
    fn default() -> Self {
        Self { flatbed: true, feeder: true, duplex: true, dpis: Vec::new(), colors: Vec::new() }
    }
}

impl DeviceCapabilities {
    #[must_use]
    pub fn supports_source(&self, source: PaperSource) -> bool {
        match source {
            PaperSource::Auto => self.flatbed || self.feeder,
            PaperSource::Flatbed => self.flatbed,
            PaperSource::Feeder => self.feeder,
            PaperSource::Duplex => self.feeder && self.duplex,
        }
    }

    /// Whether the driver lists `dpi` (or lists nothing, so anything might work).
    #[must_use]
    pub fn supports_dpi(&self, dpi: u32) -> bool {
        self.dpis.is_empty() || self.dpis.contains(&dpi)
    }

    /// A standard resolution the driver doesn't list. It is still offered and asked for exactly: drivers often list
    /// fewer resolutions than the scanner has (a Brother MFC lists 100/200/300 over WIA). The scanner may use its
    /// nearest one instead; the job falls back to that if the driver refuses, and pages carry what was used.
    #[must_use]
    pub fn unlisted_dpi(&self, dpi: u32) -> bool {
        !self.supports_dpi(dpi) && DPI_CHOICES.contains(&dpi)
    }

    /// Whether the dialog lets `dpi` be asked for: listed by the driver, or a standard resolution.
    #[must_use]
    pub fn offers_dpi(&self, dpi: u32) -> bool {
        self.supports_dpi(dpi) || DPI_CHOICES.contains(&dpi)
    }

    #[must_use]
    pub fn supports_color(&self, color: ColorMode) -> bool {
        self.colors.is_empty() || self.colors.contains(&color)
    }

    /// `options` with every choice the scanner can't do replaced by the closest one it can.
    #[must_use]
    pub fn clamp(&self, options: &ScanOptions) -> ScanOptions {
        let mut out = options.clone();
        if !self.supports_source(out.source) {
            out.source = match out.source {
                // Duplex without duplex: still the feeder, one side.
                PaperSource::Duplex if self.feeder => PaperSource::Feeder,
                _ => PaperSource::Auto,
            };
        }
        if !self.offers_dpi(out.dpi) {
            out.dpi = self.dpis.iter().copied().min_by_key(|d| d.abs_diff(options.dpi)).unwrap_or(options.dpi);
        }
        if !self.supports_color(out.color) {
            out.color = ColorMode::ALL.into_iter().find(|c| self.supports_color(*c)).unwrap_or(out.color);
        }
        out
    }
}

/// Resolutions offered from a range: the usual scanner resolutions that fall inside it.
pub const COMMON_DPIS: [u32; 9] = [75, 100, 150, 200, 240, 300, 400, 600, 1200];

/// Resolutions taken from a list are kept within this span (some drivers list 1-dpi steps or 9600 interpolated).
const LIST_SPAN: std::ops::RangeInclusive<u32> = 50..=2400;

/// The resolutions to offer for `values` (the `WIA_IPS_XRES` attribute of one source), ascending; empty when
/// unknown.
///
/// A range offers [`COMMON_DPIS`] inside `[min, max]`. The step is not checked: drivers round to a resolution they
/// have, and a range whose minimum isn't a multiple of its step (min 50 / step 100) would otherwise hide 600. A list
/// offers its own values (within 50..=2400).
#[must_use]
pub fn dpis_from(values: &PropertyValues) -> Vec<u32> {
    let mut out: Vec<u32> = match values {
        PropertyValues::Range { min, max, .. } => {
            let inside: Vec<u32> = COMMON_DPIS.into_iter().filter(|d| i64::from(*d) >= i64::from(*min) && i64::from(*d) <= i64::from(*max)).collect();
            if inside.is_empty() {
                // An odd range (say 25..=60): offer its ends.
                [*min, *max].into_iter().filter_map(|d| u32::try_from(d).ok()).filter(|d| *d > 0).collect()
            } else {
                inside
            }
        }
        PropertyValues::List(list) => {
            let positive: Vec<u32> = list.iter().filter_map(|d| u32::try_from(*d).ok()).filter(|d| *d > 0).collect();
            let sensible: Vec<u32> = positive.iter().copied().filter(|d| LIST_SPAN.contains(d)).collect();
            if sensible.is_empty() { positive } else { sensible }
        }
        PropertyValues::Unknown | PropertyValues::Flags { .. } => Vec::new(),
    };
    out.sort_unstable();
    out.dedup();
    out
}

/// Several sources' resolutions together: the dialog offers what any source has, and the scan snaps to its own
/// source ([`snap_dpi`]). One unknown source makes the whole unknown, so nothing that might work is hidden.
#[must_use]
pub fn union_dpis(sources: &[Vec<u32>]) -> Vec<u32> {
    if sources.is_empty() || sources.iter().any(Vec::is_empty) {
        return Vec::new();
    }
    let mut out: Vec<u32> = sources.iter().flatten().copied().collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// The resolution to ask a source for: `dpi` if `values` allows it, else the closest it has. A range only clamps
/// (the driver rounds within it).
#[must_use]
pub fn snap_dpi(values: &PropertyValues, dpi: u32) -> u32 {
    match values {
        PropertyValues::Range { min, max, .. } if min <= max => {
            let lo = u32::try_from(*min).unwrap_or(1).max(1);
            let hi = u32::try_from(*max).unwrap_or(u32::MAX).max(lo);
            dpi.clamp(lo, hi)
        }
        PropertyValues::List(_) => dpis_from(values).into_iter().min_by_key(|d| (d.abs_diff(dpi), *d)).unwrap_or(dpi),
        _ => dpi,
    }
}

/// The resolutions the dialog lists for a scanner: the standard ones plus whatever it offers, ascending. Standard ones
/// the driver doesn't list stay selectable, marked (see [`DeviceCapabilities::unlisted_dpi`]).
#[must_use]
pub fn dpi_choices(caps: Option<&DeviceCapabilities>) -> Vec<u32> {
    let mut out: Vec<u32> = DPI_CHOICES.into_iter().chain(caps.map(|c| c.dpis.clone()).unwrap_or_default()).collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// The colour modes `values` (the `WIA_IPA_DATATYPE` attribute) allows; empty when unknown.
#[must_use]
pub fn colors_from(values: &PropertyValues) -> Vec<ColorMode> {
    let allows = |code: i32| match values {
        PropertyValues::List(list) => list.contains(&code),
        PropertyValues::Range { min, max, .. } => (*min..=*max).contains(&code),
        PropertyValues::Flags { valid } => (0..31).contains(&code) && valid & (1 << code) != 0,
        PropertyValues::Unknown => true,
    };
    if values == &PropertyValues::Unknown {
        return Vec::new();
    }
    ColorMode::ALL.into_iter().filter(|c| allows(crate::plan::data_type(*c))).collect()
}

/// `WIA_PROP_*` attribute flags.
pub const PROP_RANGE: u32 = 0x10;
pub const PROP_LIST: u32 = 0x20;
pub const PROP_FLAG: u32 = 0x40;

/// Read an attribute: `flags` and the `VT_VECTOR | VT_I4` elements WIA returns with it.
#[must_use]
pub fn parse_attribute(flags: u32, elements: &[i32]) -> PropertyValues {
    if flags & PROP_RANGE != 0 && elements.len() >= 4 {
        // WIA_RANGE_MIN, _NOM, _MAX, _STEP.
        PropertyValues::Range { min: elements[0], max: elements[2], step: elements[3] }
    } else if flags & PROP_LIST != 0 && elements.len() >= 2 {
        // WIA_LIST_COUNT, WIA_LIST_NOM, then the values.
        let count = usize::try_from(elements[0]).unwrap_or(0);
        let values = &elements[2..];
        PropertyValues::List(values[..count.min(values.len())].to_vec())
    } else if flags & PROP_FLAG != 0 && elements.len() >= 2 {
        // WIA_FLAG_NOM, WIA_FLAG_VALUES.
        PropertyValues::Flags { valid: elements[1] }
    } else {
        PropertyValues::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options::PageSize;

    #[test]
    fn parses_wia_attributes() {
        assert_eq!(parse_attribute(PROP_RANGE, &[75, 300, 1200, 1]), PropertyValues::Range { min: 75, max: 1200, step: 1 });
        assert_eq!(parse_attribute(PROP_LIST, &[3, 300, 150, 300, 600]), PropertyValues::List(vec![150, 300, 600]));
        assert_eq!(parse_attribute(PROP_FLAG, &[0, 0x0D]), PropertyValues::Flags { valid: 0x0D });
        assert_eq!(parse_attribute(PROP_LIST, &[]), PropertyValues::Unknown);
        assert_eq!(parse_attribute(0, &[1, 2, 3, 4]), PropertyValues::Unknown);
    }

    #[test]
    fn dpis_follow_the_range_or_list() {
        assert_eq!(dpis_from(&PropertyValues::Range { min: 75, max: 300, step: 1 }), [75, 100, 150, 200, 240, 300]);
        assert_eq!(dpis_from(&PropertyValues::Range { min: 100, max: 600, step: 100 }), [100, 150, 200, 240, 300, 400, 600]);
        // The reported bug: a minimum that isn't a multiple of the step must not hide 600.
        assert!(dpis_from(&PropertyValues::Range { min: 50, max: 1200, step: 100 }).contains(&600));
        assert!(dpis_from(&PropertyValues::Range { min: 75, max: 4800, step: 50 }).ends_with(&[600, 1200]));
        assert_eq!(dpis_from(&PropertyValues::Range { min: 25, max: 60, step: 1 }), [25, 60]);
        // A list offers its own values, sorted, within 50..=2400.
        assert_eq!(dpis_from(&PropertyValues::List(vec![1200, 75, 150, 300, 600, 9600, 2400])), [75, 150, 300, 600, 1200, 2400]);
        assert_eq!(dpis_from(&PropertyValues::List(vec![150, 300, 1200])), [150, 300, 1200]);
        assert!(dpis_from(&PropertyValues::Unknown).is_empty());
        assert!(dpis_from(&PropertyValues::Flags { valid: 3 }).is_empty());
    }

    #[test]
    fn sources_are_combined_and_the_scan_snaps_to_its_source() {
        assert_eq!(union_dpis(&[vec![75, 300, 600, 1200], vec![150, 300, 600]]), [75, 150, 300, 600, 1200]);
        assert!(union_dpis(&[vec![300], Vec::new()]).is_empty(), "one unknown source hides nothing");
        assert!(union_dpis(&[]).is_empty());

        let feeder = PropertyValues::List(vec![150, 300, 600]);
        assert_eq!(snap_dpi(&feeder, 1200), 600);
        assert_eq!(snap_dpi(&feeder, 75), 150);
        assert_eq!(snap_dpi(&feeder, 300), 300);
        let range = PropertyValues::Range { min: 50, max: 1200, step: 100 };
        assert_eq!(snap_dpi(&range, 600), 600);
        assert_eq!(snap_dpi(&range, 2400), 1200);
        assert_eq!(snap_dpi(&PropertyValues::Unknown, 2400), 2400);
    }

    #[test]
    fn the_dialog_lists_standard_and_scanner_resolutions() {
        assert_eq!(dpi_choices(None), DPI_CHOICES);
        assert_eq!(dpi_choices(Some(&DeviceCapabilities::default())), DPI_CHOICES);
        let caps = DeviceCapabilities { dpis: vec![75, 300, 600, 1200, 2400], ..DeviceCapabilities::default() };
        assert_eq!(dpi_choices(Some(&caps)), [75, 100, 150, 200, 300, 400, 600, 1200, 2400]);
        assert!(caps.supports_dpi(600) && caps.supports_dpi(2400) && !caps.supports_dpi(100));
    }

    #[test]
    fn colors_follow_the_datatype_list() {
        assert_eq!(colors_from(&PropertyValues::List(vec![0, 2])), [ColorMode::Gray, ColorMode::BlackWhite]);
        assert_eq!(colors_from(&PropertyValues::List(vec![3])), [ColorMode::Color]);
        assert!(colors_from(&PropertyValues::Unknown).is_empty());
    }

    #[test]
    fn clamps_to_what_the_scanner_does() {
        let caps = DeviceCapabilities { flatbed: true, feeder: true, duplex: false, dpis: vec![150, 300], colors: vec![ColorMode::Gray] };
        let asked = ScanOptions { source: PaperSource::Duplex, color: ColorMode::Color, dpi: 600, page_size: PageSize::A4, max_pages: 0 };
        let got = caps.clamp(&asked);
        assert_eq!(got.source, PaperSource::Feeder);
        // 600 isn't listed, but it is a standard resolution: asked for as is (the job falls back if refused).
        assert_eq!(got.dpi, 600);
        assert!(caps.unlisted_dpi(600) && caps.offers_dpi(600) && !caps.supports_dpi(600));
        assert!(!caps.unlisted_dpi(300) && !caps.unlisted_dpi(2400) && !caps.offers_dpi(2400));
        // Another scanner's 2400 goes to the closest listed one.
        assert_eq!(caps.clamp(&ScanOptions { dpi: 2400, ..asked.clone() }).dpi, 300);
        assert_eq!(got.color, ColorMode::Gray);
        assert_eq!(got.page_size, PageSize::A4);

        let flatbed_only = DeviceCapabilities { feeder: false, ..DeviceCapabilities::default() };
        assert_eq!(flatbed_only.clamp(&ScanOptions { source: PaperSource::Feeder, ..ScanOptions::default() }).source, PaperSource::Auto);
        // Unknown capabilities change nothing.
        assert_eq!(DeviceCapabilities::default().clamp(&asked), asked);
    }
}
