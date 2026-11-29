//! Which WIA properties a scan sets, decided without touching COM so it is testable everywhere.
//!
//! Property ids, values and the order follow the WIA documentation (`wiadef.h`) and NAPS2's WIA driver
//! (`WiaScanDriver.ConfigureProps`, MIT).

use crate::options::{ColorMode, PaperSource, ScanOptions};

// Item property ids (WIA_IPS_*, WIA_IPA_*).
pub const IPA_DATATYPE: u32 = 4103;
pub const IPA_FORMAT: u32 = 4106;
pub const IPS_XRES: u32 = 6147;
pub const IPS_YRES: u32 = 6148;
pub const IPS_XPOS: u32 = 6149;
pub const IPS_YPOS: u32 = 6150;
pub const IPS_XEXTENT: u32 = 6151;
pub const IPS_YEXTENT: u32 = 6152;
pub const IPS_DOCUMENT_HANDLING_SELECT: u32 = 3088;
pub const IPS_PAGES: u32 = 3096;

// WIA_IPA_DATATYPE values.
const DATA_THRESHOLD: i32 = 0;
const DATA_GRAYSCALE: i32 = 2;
const DATA_COLOR: i32 = 3;

// WIA_IPS_DOCUMENT_HANDLING_SELECT flags.
const FRONT_ONLY: i32 = 0x20;
const DUPLEX: i32 = 0x04;
const FRONT_FIRST: i32 = 0x08;

/// Name of the WIA 2.0 child item to scan from: `Flatbed` or `Feeder`.
#[must_use]
pub fn preferred_item_name(source: PaperSource, has_flatbed: bool, has_feeder: bool) -> Option<&'static str> {
    match source {
        PaperSource::Flatbed => has_flatbed.then_some("Flatbed"),
        PaperSource::Feeder | PaperSource::Duplex => has_feeder.then_some("Feeder"),
        PaperSource::Auto => {
            if has_flatbed {
                Some("Flatbed")
            } else {
                has_feeder.then_some("Feeder")
            }
        }
    }
}

/// `WIA_IPA_DATATYPE` for a colour mode.
#[must_use]
pub fn data_type(mode: ColorMode) -> i32 {
    match mode {
        ColorMode::Color => DATA_COLOR,
        ColorMode::Gray => DATA_GRAYSCALE,
        ColorMode::BlackWhite => DATA_THRESHOLD,
    }
}

/// Integer properties to write on the scan item, in order. Each one is written on its own and a
/// refusal is ignored (drivers reject properties they don't have), except where noted by the caller.
#[must_use]
pub fn item_properties(opts: &ScanOptions, feeder_item: bool) -> Vec<(u32, i32)> {
    let mut props = Vec::new();
    if feeder_item {
        // 0 = all the pages in the feeder.
        props.push((IPS_PAGES, i32::try_from(opts.max_pages).unwrap_or(0)));
        props.push((IPS_DOCUMENT_HANDLING_SELECT, if opts.source == PaperSource::Duplex { DUPLEX | FRONT_FIRST } else { FRONT_ONLY }));
    }
    props.push((IPA_DATATYPE, data_type(opts.color)));
    let dpi = i32::try_from(opts.dpi).unwrap_or(300);
    props.push((IPS_XRES, dpi));
    props.push((IPS_YRES, dpi));
    if let Some((w, h)) = opts.page_size.thousandths_of_inch() {
        // Extents are in pixels at the chosen resolution; the origin is the top-left corner.
        let px = |thousandths: u32| i32::try_from(u64::from(thousandths) * u64::from(opts.dpi) / 1000).unwrap_or(i32::MAX);
        props.push((IPS_XPOS, 0));
        props.push((IPS_YPOS, 0));
        props.push((IPS_XEXTENT, px(w)));
        props.push((IPS_YEXTENT, px(h)));
    }
    props
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options::PageSize;

    #[test]
    fn picks_item() {
        assert_eq!(preferred_item_name(PaperSource::Auto, true, true), Some("Flatbed"));
        assert_eq!(preferred_item_name(PaperSource::Auto, false, true), Some("Feeder"));
        assert_eq!(preferred_item_name(PaperSource::Duplex, true, false), None);
        assert_eq!(preferred_item_name(PaperSource::Feeder, true, true), Some("Feeder"));
    }

    #[test]
    fn flatbed_props() {
        let p = item_properties(&ScanOptions::default(), false);
        assert_eq!(p, [(IPA_DATATYPE, 3), (IPS_XRES, 300), (IPS_YRES, 300)]);
    }

    #[test]
    fn duplex_feeder_props() {
        let opts = ScanOptions { source: PaperSource::Duplex, color: ColorMode::BlackWhite, dpi: 200, page_size: PageSize::Letter, max_pages: 0 };
        let p = item_properties(&opts, true);
        assert_eq!(p[0], (IPS_PAGES, 0));
        assert_eq!(p[1], (IPS_DOCUMENT_HANDLING_SELECT, 0x0C));
        assert!(p.contains(&(IPA_DATATYPE, 0)));
        assert!(p.contains(&(IPS_XEXTENT, 1700)));
        assert!(p.contains(&(IPS_YEXTENT, 2200)));
    }
}
