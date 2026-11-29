//! WIA 2.0 enumeration and scanning. Runs on the STA thread made by `super::on_sta`.
//!
//! The flow follows Microsoft's WIA 2.0 scanner tree and NAPS2's `WiaScanDriver` (MIT):
//! `IWiaDevMgr2::CreateDevice` -> root `IWiaItem2` -> child item `Flatbed` / `Feeder` -> set properties through
//! `IWiaPropertyStorage` -> `IWiaTransfer::Download` with a callback that supplies one stream per page.

use windows::Win32::Devices::ImageAcquisition::{
    IWiaDevMgr2, IWiaItem2, IWiaPropertyStorage, IWiaTransfer, IWiaTransferCallback, WIA_DIP_DEV_ID, WIA_DIP_DEV_NAME,
    WIA_DPS_DOCUMENT_HANDLING_CAPABILITIES, WIA_ERROR_PAPER_EMPTY, WIA_IPA_DATATYPE, WIA_IPA_FORMAT, WIA_IPA_ITEM_NAME, WIA_IPA_TYMED, WIA_IPS_XRES,
    WIA_IPS_YRES, WiaDevMgr2, WiaImgFmt_BMP, WiaImgFmt_PNG, WiaImgFmt_TIFF,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPSPEC, PROPSPEC_0, PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0, PRSPEC_PROPID,
};
use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::{VT_CLSID, VT_I4, VT_UI4, VT_VECTOR};
use windows::core::{BSTR, ComObject, GUID, Interface};

use super::Emit;
use super::callback::TransferSink;
use crate::caps::{PropertyValues, colors_from, dpis_from, parse_attribute, snap_dpi, union_dpis};
use crate::plan::{item_properties, preferred_item_name};
use crate::{CancelToken, DeviceCapabilities, PaperSource, ScanDevice, ScanError, ScanEvent, ScanOptions};

/// `TYMED_CALLBACK`: WIA 2.0 transfers deliver data through `IWiaTransferCallback` streams.
const TYMED_CALLBACK: i32 = 128;
/// `WIA_DPS_DOCUMENT_HANDLING_CAPABILITIES` flag: the feeder can scan both sides.
const CAP_DUPLEX: i32 = 0x04;

fn com(context: &'static str) -> impl Fn(windows::core::Error) -> ScanError {
    move |e| ScanError::from_hresult(context, e.code().0 as u32, e.message())
}

fn device_manager() -> Result<IWiaDevMgr2, ScanError> {
    // SAFETY: COM is initialised on this thread (`super::Apartment`). WIA's device manager lives in the WIA
    // service, so the context is always LOCAL_SERVER.
    unsafe { CoCreateInstance(&WiaDevMgr2, None, CLSCTX_LOCAL_SERVER) }.map_err(com("creating the WIA device manager"))
}

// ── properties ──────────────────────────────────────────────────────────────────────────────────────────────

fn spec(propid: u32) -> PROPSPEC {
    PROPSPEC { ulKind: PRSPEC_PROPID, Anonymous: PROPSPEC_0 { propid } }
}

fn read(props: &IWiaPropertyStorage, propid: u32) -> windows::core::Result<PROPVARIANT> {
    let spec = spec(propid);
    let mut value = PROPVARIANT::default();
    // SAFETY: one spec in, one variant out, both live for the call; the variant clears itself on drop.
    unsafe { props.ReadMultiple(1, &spec, &mut value) }?;
    Ok(value)
}

fn read_string(props: &IWiaPropertyStorage, propid: u32) -> Option<String> {
    let value = read(props, propid).ok()?;
    BSTR::try_from(&value).ok().map(|s| s.to_string())
}

fn read_i32(props: &IWiaPropertyStorage, propid: u32) -> Option<i32> {
    let value = read(props, propid).ok()?;
    i32::try_from(&value).ok()
}

fn write(props: &IWiaPropertyStorage, propid: u32, value: &PROPVARIANT) -> windows::core::Result<()> {
    let spec = spec(propid);
    // SAFETY: one spec and one variant, valid for the call. `propidnamefirst` is only used for named properties.
    unsafe { props.WriteMultiple(1, &spec, value, 2) }
}

fn write_i32(props: &IWiaPropertyStorage, propid: u32, value: i32) -> windows::core::Result<()> {
    write(props, propid, &PROPVARIANT::from(value))
}

/// Write a CLSID property (`WIA_IPA_FORMAT`).
fn write_guid(props: &IWiaPropertyStorage, propid: u32, mut guid: GUID) -> windows::core::Result<()> {
    let variant = PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_CLSID,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 { puuid: &mut guid },
            }),
        },
    };
    let result = write(props, propid, &variant);
    // The pointer is to this stack frame: `PropVariantClear` on drop would free it as COM memory.
    std::mem::forget(variant);
    result
}

/// The valid values of a property (`GetPropertyAttributes`). `item` names the item in the log, which records the raw
/// attribute so a log shows exactly what the driver reports.
fn attribute(props: &IWiaPropertyStorage, item: &str, propid: u32) -> PropertyValues {
    let spec = spec(propid);
    let mut flags = 0u32;
    let mut value = PROPVARIANT::default();
    // SAFETY: one spec, one flag word and one variant, all live for the call; the variant clears itself on drop.
    if let Err(e) = unsafe { props.GetPropertyAttributes(1, &spec, &mut flags, &mut value) } {
        log::debug!("scan: {item:?} property {propid} attributes unreadable: 0x{:08X} {}", e.code().0 as u32, e.message());
        return PropertyValues::Unknown;
    }
    // SAFETY: reading the tag of an initialised PROPVARIANT.
    let vt = unsafe { value.Anonymous.Anonymous.vt };
    if vt != VT_VECTOR | VT_I4 && vt != VT_VECTOR | VT_UI4 {
        log::debug!("scan: {item:?} property {propid} attributes flags 0x{flags:x}, type {} (not a vector of integers)", vt.0);
        return PropertyValues::Unknown;
    }
    // SAFETY: for VT_VECTOR | VT_I4 (and VT_UI4, same layout) the union holds a counted array the variant owns;
    // it outlives the slice, which is copied before `value` drops.
    let elements: Vec<i32> = unsafe {
        let cal = &value.Anonymous.Anonymous.Anonymous.cal;
        if cal.pElems.is_null() { Vec::new() } else { std::slice::from_raw_parts(cal.pElems, cal.cElems as usize).to_vec() }
    };
    let parsed = parse_attribute(flags, &elements);
    log::debug!("scan: {item:?} property {propid} attributes flags 0x{flags:x} elements {elements:?} -> {parsed:?}");
    parsed
}

fn storage(item: &IWiaItem2) -> Result<IWiaPropertyStorage, ScanError> {
    item.cast().map_err(com("reading scanner properties"))
}

// ── devices ─────────────────────────────────────────────────────────────────────────────────────────────────

pub fn list_devices() -> Result<Vec<ScanDevice>, ScanError> {
    let manager = device_manager()?;
    // SAFETY: plain COM call on the apartment's thread; 0 lists every installed WIA device.
    let devices = unsafe { manager.EnumDeviceInfo(0) }.map_err(com("listing scanners"))?;
    let mut found = Vec::new();
    loop {
        let mut slot: [Option<IWiaPropertyStorage>; 1] = [None];
        let mut fetched = 0u32;
        // SAFETY: `slot` has room for the one item asked for and `fetched` outlives the call.
        unsafe { devices.Next(1, slot.as_mut_ptr(), &mut fetched) }.map_err(com("listing scanners"))?;
        let Some(props) = slot[0].take().filter(|_| fetched > 0) else { break };
        let Some(id) = read_string(&props, WIA_DIP_DEV_ID) else { continue };
        let name =
            read_string(&props, WIA_DIP_DEV_NAME).filter(|n| !n.is_empty() && n != "No friendly name").unwrap_or_else(|| "Unknown scanner".into());
        found.push(ScanDevice { id, name });
    }
    Ok(found)
}

/// The child items of the scanner (`Flatbed`, `Feeder`) with their names.
fn child_items(root: &IWiaItem2) -> Result<Vec<(String, IWiaItem2)>, ScanError> {
    // SAFETY: plain COM call; no category filter.
    let children = unsafe { root.EnumChildItems(None) }.map_err(com("listing the scanner's sources"))?;
    let mut items = Vec::new();
    loop {
        let mut slot: [Option<IWiaItem2>; 1] = [None];
        let mut fetched = 0u32;
        // SAFETY: as in `list_devices`.
        unsafe { children.Next(1, slot.as_mut_ptr(), &mut fetched) }.map_err(com("listing the scanner's sources"))?;
        let Some(item) = slot[0].take().filter(|_| fetched > 0) else { break };
        let name = storage(&item).ok().and_then(|p| read_string(&p, WIA_IPA_ITEM_NAME)).unwrap_or_default();
        items.push((name, item));
    }
    Ok(items)
}

// ── capabilities ────────────────────────────────────────────────────────────────────────────────────────────

pub fn capabilities(device_id: &str) -> Result<DeviceCapabilities, ScanError> {
    let manager = device_manager()?;
    // SAFETY: plain COM call; `device_id` came from `list_devices`.
    let root = unsafe { manager.CreateDevice(0, &BSTR::from(device_id)) }.map_err(com("opening the scanner"))?;
    let items = child_items(&root)?;
    let find = |name: &str| items.iter().find(|(n, _)| n == name).map(|(_, item)| item);
    let (flatbed, feeder) = (find("Flatbed"), find("Feeder"));
    let mut caps = DeviceCapabilities::default();
    if flatbed.is_some() || feeder.is_some() {
        caps.flatbed = flatbed.is_some();
        caps.feeder = feeder.is_some();
    }
    if let Some(feeder) = feeder {
        let handling = storage(feeder)
            .ok()
            .and_then(|p| read_i32(&p, WIA_DPS_DOCUMENT_HANDLING_CAPABILITIES))
            .or_else(|| storage(&root).ok().and_then(|p| read_i32(&p, WIA_DPS_DOCUMENT_HANDLING_CAPABILITIES)));
        // Unreadable: leave duplex offered; the scan says if the driver refuses.
        if let Some(handling) = handling {
            caps.duplex = handling & CAP_DUPLEX != 0;
        }
    } else {
        caps.duplex = false;
    }
    // Resolutions of every source together (the scan snaps to its own source's); colour modes of the item a default
    // scan uses (the flatbed when there is one).
    let sources: Vec<(&str, &IWiaItem2)> = match (flatbed, feeder) {
        (None, None) => items.first().map(|(n, i)| (n.as_str(), i)).into_iter().collect(),
        _ => [("Flatbed", flatbed), ("Feeder", feeder)].into_iter().filter_map(|(n, i)| Some((n, i?))).collect(),
    };
    let mut per_source = Vec::new();
    for (name, item) in &sources {
        let Ok(props) = storage(item) else {
            per_source.push(Vec::new());
            continue;
        };
        let dpis = dpis_from(&attribute(&props, name, WIA_IPS_XRES));
        log::debug!("scan: {name:?} resolutions {dpis:?}");
        per_source.push(dpis);
    }
    caps.dpis = union_dpis(&per_source);
    if let Some((name, item)) = sources.first() {
        let props = storage(item)?;
        caps.colors = colors_from(&attribute(&props, name, WIA_IPA_DATATYPE));
    }
    log::debug!("scan: capabilities of {device_id}: {caps:?}");
    Ok(caps)
}

// ── scanning ────────────────────────────────────────────────────────────────────────────────────────────────

/// Ask the item for exactly `asked` dpi, even a resolution the driver doesn't list (drivers often list fewer than the
/// scanner has, and the dialog offers the standard ones). If the driver refuses it, returns the nearest resolution it
/// lists, to use instead.
fn set_resolution(props: &IWiaPropertyStorage, name: &str, asked: u32) -> Option<u32> {
    let nearest = snap_dpi(&attribute(props, name, WIA_IPS_XRES), asked);
    if nearest != asked {
        log::debug!("scan: {name:?} doesn't list {asked} dpi (nearest listed {nearest}); asking for {asked} anyway");
    }
    let value = i32::try_from(asked).unwrap_or(300);
    let (id, e) = [WIA_IPS_XRES, WIA_IPS_YRES].into_iter().find_map(|id| write_i32(props, id, value).err().map(|e| (id, e)))?;
    log::warn!("scan: {name:?} refused {asked} dpi (property {id}: 0x{:08X} {}); falling back to {nearest} dpi", e.code().0 as u32, e.message());
    Some(nearest)
}

pub fn scan(device_id: &str, options: &ScanOptions, cancel: &CancelToken, emit: &Emit) -> Result<(), ScanError> {
    if cancel.is_cancelled() {
        return Err(ScanError::Cancelled);
    }
    let manager = device_manager()?;
    // SAFETY: plain COM call; `device_id` came from `list_devices`.
    let root = unsafe { manager.CreateDevice(0, &BSTR::from(device_id)) }.map_err(com("opening the scanner"))?;
    log::debug!("scan: opened {device_id} with {options:?}");
    let items = child_items(&root)?;
    log::debug!("scan: items {:?}", items.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>());
    let has = |name: &str| items.iter().any(|(n, _)| n == name);
    let wanted = preferred_item_name(options.source, has("Flatbed"), has("Feeder"));
    let wanted = match (wanted, options.source) {
        (Some(name), _) => name,
        (None, PaperSource::Flatbed) => return Err(ScanError::Other("the scanner has no flatbed".into())),
        (None, PaperSource::Feeder | PaperSource::Duplex) => return Err(ScanError::NoFeeder),
        // No Flatbed/Feeder children: a scanner that exposes a single item. Use the first one.
        (None, PaperSource::Auto) => items.first().map_or("", |(n, _)| n.as_str()),
    };
    let (name, item) = items.iter().find(|(n, _)| n == wanted).or_else(|| items.first()).ok_or(ScanError::NoDevice)?;
    let feeder = name == "Feeder" || options.source.uses_feeder();
    log::debug!("scan: using item {name:?} (feeder: {feeder})");
    let props = storage(item)?;

    if options.source == PaperSource::Duplex {
        log::debug!("scan: checking duplex support");
        // Unreadable capabilities are not a reason to refuse; the driver will say if it can't.
        let caps = read_i32(&props, WIA_DPS_DOCUMENT_HANDLING_CAPABILITIES)
            .or_else(|| storage(&root).ok().and_then(|p| read_i32(&p, WIA_DPS_DOCUMENT_HANDLING_CAPABILITIES)));
        if caps.is_some_and(|c| c & CAP_DUPLEX == 0) {
            return Err(ScanError::NoDuplex);
        }
    }

    let asked = options.dpi;
    let refused = set_resolution(&props, name, asked);
    let options = &ScanOptions { dpi: refused.unwrap_or(asked), ..options.clone() };
    // Drivers refuse properties they don't have (a flatbed has no PAGES); that is not an error.
    for (id, value) in item_properties(options, feeder).into_iter().chain([(WIA_IPA_TYMED, TYMED_CALLBACK)]) {
        match write_i32(&props, id, value) {
            Ok(()) => log::debug!("scan: property {id} = {value}"),
            Err(e) => log::debug!("scan: property {id} = {value} refused: 0x{:08X} {}", e.code().0 as u32, e.message()),
        }
    }
    // PNG is smallest; BMP is the format every driver has. `from_images` reads both.
    let mut chosen = None;
    for (format, label) in [(WiaImgFmt_PNG, "PNG"), (WiaImgFmt_BMP, "BMP"), (WiaImgFmt_TIFF, "TIFF")] {
        match write_guid(&props, WIA_IPA_FORMAT, format) {
            Ok(()) => {
                chosen = Some(label);
                break;
            }
            Err(e) => log::debug!("scan: format {label} refused: 0x{:08X}", e.code().0 as u32),
        }
    }
    log::debug!("scan: transfer format {}", chosen.unwrap_or("driver default"));
    // The driver rounds to a resolution it has; stamp the pages with the real one.
    let dpi = read_i32(&props, WIA_IPS_XRES).and_then(|d| u32::try_from(d).ok()).filter(|d| *d > 0).unwrap_or(options.dpi);
    let ydpi = read_i32(&props, WIA_IPS_YRES);
    log::debug!(
        "scan: resolution requested {asked} dpi, driver set XRES {dpi} (YRES {ydpi:?}){}",
        if refused.is_some() { " after refusing the request" } else { "" }
    );
    if dpi != asked {
        let _ = emit.send(ScanEvent::Resolution { asked, used: dpi, refused: refused.is_some() });
    }

    let transfer: IWiaTransfer = item.cast().map_err(com("preparing the transfer"))?;
    let sink = ComObject::new(TransferSink::new(emit.clone(), cancel.clone(), dpi, options.max_pages));
    let callback: IWiaTransferCallback = sink.to_interface();
    // SAFETY: `callback` is a live COM object on this STA thread. `Download` blocks until the transfer ends;
    // WIA calls the callback back on this thread while it waits.
    log::debug!("scan: starting transfer");
    let result = unsafe { transfer.Download(0, &callback) };
    match &result {
        Ok(()) => log::debug!("scan: transfer returned S_OK"),
        Err(e) => log::debug!("scan: transfer returned 0x{:08X} {}", e.code().0 as u32, e.message()),
    }
    // A driver that never sent END_OF_STREAM for the last page.
    sink.finish_current();

    let delivered = sink.delivered();
    let failure = sink.take_failure();
    log::debug!("scan: {delivered} page(s) delivered; callback problem: {failure:?}");
    if cancel.is_cancelled() {
        log::info!("scan: cancelled");
        return Err(ScanError::Cancelled);
    }
    match result {
        Ok(()) => {}
        // The feeder running out of paper is how a feeder scan normally ends.
        Err(e) if e.code() == WIA_ERROR_PAPER_EMPTY && delivered > 0 => log::info!("scan: feeder empty, scan complete"),
        Err(e) => return Err(com("scanning")(e)),
    }
    if delivered == 0 {
        return Err(failure.unwrap_or(if feeder { ScanError::FeederEmpty } else { ScanError::NoPages }));
    }
    match failure {
        // Pages already delivered stay with the caller, which decides whether a partial scan is useful.
        Some(e) if !e.is_feeder_empty() => Err(e),
        _ => {
            let _ = emit.send(ScanEvent::Progress { page: delivered, percent: 100 });
            Ok(())
        }
    }
}
