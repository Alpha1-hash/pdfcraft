//! Create ▸ Scanner: pick a scanner and its settings, scan on a worker thread with progress and Cancel, then make one
//! new document from the pages (one page each, sized by the scan resolution). The scanning itself is `pdfcraft-scan`
//! (WIA 2.0 on Windows; elsewhere the command only says it is unsupported).
//!
//! The flow is one value, [`ScanFlow`], on the app: looking for scanners → the dialog → scanning → "Scan more pages?"
//! → (scanning again …) → the new document. The dialog offers only what the chosen scanner supports (read in the
//! background) and starts from the settings of the last scan, which the preferences keep.

use craft::ui::dialog::{DialogResult, dialog_id};
use craft::ui::patterns::form_dialogs::{DialogFields, FieldValue, HostedParamDialog, Param, ParamDialog, ParamKind};
use craft::ui::runtime::env::Label;
use pdfcraft_scan::{
    CapabilityCache, ColorMode, DeviceCapabilities, DeviceSearch, PageSize, PaperSource, ScanDevice, ScanError, ScanEvent, ScanJob, ScanOptions,
    ScannedPage,
};
use serde::{Deserialize, Serialize};

use crate::PdfCraftApp;
use crate::notices::{self, ProgressKey, ProgressNotice};

/// Resolutions a remembered setting may hold.
const DPI_SPAN: std::ops::RangeInclusive<u32> = 25..=4800;

/// The dialog key of the scanner dialog: the id its result is taken by.
const SCANNER_DIALOG: &str = "create.scanner";
/// The dialog key of "Scan more pages?".
const MORE_DIALOG: &str = "create.scanner.more";

/// Where Create ▸ Scanner is. Only one scan runs at a time.
pub enum ScanFlow {
    /// Asking the system for scanners.
    Searching(DeviceSearch),
    /// The dialog is open over these scanners; their capabilities arrive in `caps`.
    Choosing { devices: Vec<ScanDevice>, caps: CapabilityCache },
    /// Pages are arriving.
    Scanning(ScanRun),
    /// "Scan more pages?" is open over the pages scanned so far.
    Asking(Pages),
}

/// The pages of the scan so far, and how to scan more of them.
pub struct Pages {
    pages: Vec<ScannedPage>,
    /// Where the last round's pages start in `pages`: the fronts "Scan Reverse Sides" pairs backs with.
    last_round: usize,
    device: String,
    options: ScanOptions,
    /// Ask "Scan more pages?" after each round (the dialog's checkbox); otherwise the PDF is made at once.
    prompt: bool,
}

impl Pages {
    fn new(device: String, options: ScanOptions, prompt: bool) -> Self {
        Self { pages: Vec::new(), last_round: 0, device, options, prompt }
    }

    /// Fronts of the last round that backs can still be paired with (none after a two-sided or reverse-sides round).
    fn fronts(&self) -> usize {
        self.pages.len() - self.last_round
    }
}

/// Fronts and the backs of the same sheets, scanned by turning the stack over: the backs come last page first, so
/// the document is f1, bN, f2, bN-1, … (each front followed by its back). Uneven counts keep the extra pages at the end.
pub(crate) fn interleave_reverse_sides<T>(fronts: Vec<T>, backs: Vec<T>) -> Vec<T> {
    let mut fronts = fronts.into_iter();
    let mut backs = backs.into_iter().rev();
    let mut out = Vec::new();
    loop {
        match (fronts.next(), backs.next()) {
            (None, None) => return out,
            (f, b) => out.extend(f.into_iter().chain(b)),
        }
    }
}

/// A round of scanning in progress.
pub struct ScanRun {
    job: ScanJob,
    /// Pages of earlier rounds.
    kept: Pages,
    /// This round scans the backs of the last round's pages.
    reverse: bool,
    round: Vec<ScannedPage>,
    /// Page the scanner is on (1-based), and how far it is.
    page: u32,
    percent: u8,
    cancelling: bool,
}

/// The answer to "Scan more pages?".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MoreAnswer {
    More,
    ReverseSides,
    Done,
    Discard,
}

/// The last scan's scanner and settings, kept in the preferences (`behavior.scanner`, JSON text) by option id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScannerPrefs {
    pub device: Option<String>,
    pub source: String,
    pub color: String,
    pub dpi: u32,
    pub size: String,
    /// "Prompt for scanning more pages".
    pub prompt: bool,
}

impl Default for ScannerPrefs {
    fn default() -> Self {
        Self::of(None, &ScanOptions::default())
    }
}

impl ScannerPrefs {
    /// The preferences that remember `options` on `device`.
    pub fn of(device: Option<String>, options: &ScanOptions) -> Self {
        Self {
            device,
            source: source_id(options.source).into(),
            color: color_id(options.color).into(),
            dpi: options.dpi,
            size: size_id(options.page_size).into(),
            prompt: true,
        }
    }

    /// The options these preferences ask for; unknown values fall back to the defaults.
    pub fn options(&self) -> ScanOptions {
        ScanOptions {
            source: source_from(Some(&self.source)),
            color: color_from(Some(&self.color)),
            // Any plausible resolution: scanners offer more than the standard list (75, 1200, 2400 …). The dialog clamps
            // it to what the chosen scanner has once that is known.
            dpi: Some(self.dpi).filter(|d| DPI_SPAN.contains(d)).unwrap_or(300),
            page_size: size_from(Some(&self.size)),
            max_pages: 0,
        }
    }
}

fn source_id(source: PaperSource) -> &'static str {
    match source {
        PaperSource::Auto => "auto",
        PaperSource::Flatbed => "flatbed",
        PaperSource::Feeder => "feeder",
        PaperSource::Duplex => "duplex",
    }
}

fn source_options() -> Vec<(String, Label)> {
    vec![
        ("auto".into(), tl!("Automatic (flatbed, else feeder)").into()),
        ("flatbed".into(), tl!("Flatbed").into()),
        ("feeder".into(), tl!("Document feeder").into()),
    ]
}

fn sides_options() -> Vec<(String, Label)> {
    vec![("front".into(), tl!("Front Sides").into()), ("both".into(), tl!("Both Sides").into())]
}

fn source_from(id: Option<&str>) -> PaperSource {
    match id {
        Some("flatbed") => PaperSource::Flatbed,
        Some("feeder") => PaperSource::Feeder,
        Some("duplex") => PaperSource::Duplex,
        _ => PaperSource::Auto,
    }
}

fn color_id(color: ColorMode) -> &'static str {
    match color {
        ColorMode::Color => "color",
        ColorMode::Gray => "gray",
        ColorMode::BlackWhite => "bw",
    }
}

fn color_options() -> Vec<(String, Label)> {
    vec![("color".into(), tl!("Color").into()), ("gray".into(), tl!("Grayscale").into()), ("bw".into(), tl!("Black and white").into())]
}

fn color_from(id: Option<&str>) -> ColorMode {
    match id {
        Some("gray") => ColorMode::Gray,
        Some("bw") => ColorMode::BlackWhite,
        _ => ColorMode::Color,
    }
}

fn size_id(size: PageSize) -> &'static str {
    match size {
        PageSize::Auto => "auto",
        PageSize::A4 => "a4",
        PageSize::Letter => "letter",
        PageSize::Legal => "legal",
        PageSize::A5 => "a5",
    }
}

fn size_options() -> Vec<(String, Label)> {
    vec![
        ("auto".into(), tl!("Scanner default").into()),
        ("a4".into(), "A4".into()),
        ("letter".into(), tl!("Letter").into()),
        ("legal".into(), tl!("Legal").into()),
        ("a5".into(), "A5".into()),
    ]
}

fn size_from(id: Option<&str>) -> PageSize {
    match id {
        Some("a4") => PageSize::A4,
        Some("letter") => PageSize::Letter,
        Some("legal") => PageSize::Legal,
        Some("a5") => PageSize::A5,
        _ => PageSize::Auto,
    }
}

/// The options the dialog's fields hold.
fn options_of(fields: &DialogFields) -> ScanOptions {
    let source = match (fields.text("source"), fields.text("sides")) {
        (Some("feeder") | Some("auto") | None, Some("both")) => "duplex",
        (source, _) => source.unwrap_or("auto"),
    };
    ScannerPrefs {
        device: None,
        prompt: true,
        source: source.into(),
        color: fields.text("color").unwrap_or("color").into(),
        dpi: fields.text("dpi").and_then(|d| d.parse().ok()).unwrap_or(300),
        size: fields.text("size").unwrap_or("auto").into(),
    }
    .options()
}

/// Put `options` in the dialog's fields.
fn set_fields(fields: &mut DialogFields, options: &ScanOptions) {
    let (source, sides) = match options.source {
        PaperSource::Duplex => ("feeder", "both"),
        other => (source_id(other), "front"),
    };
    fields.set("source", FieldValue::Text(source.into()));
    fields.set("sides", FieldValue::Text(sides.into()));
    fields.set("color", FieldValue::Text(color_id(options.color).into()));
    fields.set("dpi", FieldValue::Text(options.dpi.to_string()));
    fields.set("size", FieldValue::Text(size_id(options.page_size).into()));
}

/// Move a choice the scanner can't do to the closest one it can. Returns whether anything changed.
fn clamp_fields(fields: &mut DialogFields, caps: &DeviceCapabilities) -> bool {
    if fields.text("source") == Some("flatbed") && fields.text("sides") == Some("both") {
        fields.set("sides", FieldValue::Text("front".into()));
        clamp_fields(fields, caps);
        return true;
    }
    let asked = options_of(fields);
    let clamped = caps.clamp(&asked);
    if clamped == asked {
        return false;
    }
    set_fields(fields, &clamped);
    true
}

/// The choices the scanner can't do: (field, option id, why).
fn disabled_choices(caps: &DeviceCapabilities) -> Vec<(&'static str, String, &'static str)> {
    let mut out = Vec::new();
    if !caps.flatbed {
        out.push(("source", "flatbed".into(), "This scanner has no flatbed"));
    }
    if !caps.feeder {
        out.push(("source", "feeder".into(), "This scanner has no document feeder"));
        out.push(("sides", "both".into(), "This scanner has no document feeder"));
    } else if !caps.duplex {
        out.push(("sides", "both".into(), "This scanner's feeder scans one side only; use Scan Reverse Sides after scanning the fronts"));
    }
    for color in ColorMode::ALL.into_iter().filter(|c| !caps.supports_color(*c)) {
        out.push(("color", color_id(color).into(), "This scanner doesn't offer this color mode"));
    }
    // Resolutions are never grayed out: standard ones the driver doesn't list are marked instead (see `dpi_options`).
    out
}

/// The scanner and settings the dialog's answer asks for, made to fit the scanner when its capabilities are known.
fn settings(fields: &DialogFields, devices: &[ScanDevice], caps: &CapabilityCache) -> Option<(String, ScanOptions)> {
    let device = fields.text("device").and_then(|id| devices.iter().find(|d| d.id == id)).or(devices.first())?;
    let options = options_of(fields);
    let options = caps.get(&device.id).map_or(options.clone(), |c| c.clamp(&options));
    Some((device.id.clone(), options))
}

/// The scanner dialog over `devices`, starting from `prefs`.
fn scanner_dialog(ctx: &egui::Context, devices: &[ScanDevice], prefs: &ScannerPrefs, caps: CapabilityCache) -> HostedParamDialog {
    let mut fields = DialogFields::new();
    let device = prefs.device.as_ref().filter(|id| devices.iter().any(|d| &d.id == *id)).or(devices.first().map(|d| &d.id));
    fields.set("device", FieldValue::Text(device.cloned().unwrap_or_default()));
    set_fields(&mut fields, &prefs.options());
    fields.set("prompt", FieldValue::Bool(prefs.prompt));
    let names: Vec<(String, String)> = devices.iter().map(|d| (d.id.clone(), d.name.clone())).collect();
    HostedParamDialog::new(ctx, SCANNER_DIALOG, fields, move |fields| {
        let known = fields.text("device").and_then(|id| caps.get(id));
        if let Some(c) = &known {
            clamp_fields(fields, c);
        }
        let scanners = names.iter().map(|(id, name)| (id.clone(), name.clone().into())).collect();
        let current = fields.text("dpi").and_then(|d| d.parse::<u32>().ok());
        let (dpis, unlisted) = dpi_options(known.as_ref(), current);
        let flatbed = fields.text("source") == Some("flatbed");
        let mut params = vec![
            Param::new("device", tl!("Scanner"), ParamKind::choice(scanners, None)),
            Param::new("source", tl!("Paper source"), ParamKind::choice(source_options(), Some("auto".into()))),
            Param::new("sides", tl!("Sides"), ParamKind::radio(sides_options(), Some("front".into()))),
            Param::new("color", tl!("Color mode"), ParamKind::choice(color_options(), Some("color".into()))),
            unlisted.iter().fold(Param::new("dpi", tl!("Resolution"), ParamKind::choice(dpis, Some("300".into()))), |param, d| {
                param.option_description(d.to_string(), tl!(UNLISTED_DPI_NOTE))
            }),
            Param::new("size", tl!("Page size"), ParamKind::choice(size_options(), Some("auto".into()))),
            Param::new("prompt", tl!("Prompt for scanning more pages"), ParamKind::bool(true)),
        ];
        if flatbed
            && !known.as_ref().is_some_and(|c| !c.feeder)
            && let Some(i) = params.iter().position(|p| p.key == "sides")
        {
            let param = params.remove(i).disabled_option("both", tl!("The flatbed scans one side; choose Document feeder for Both Sides"));
            params.insert(i, param);
        }
        for (key, id, why) in known.as_ref().map(disabled_choices).unwrap_or_default() {
            if let Some(i) = params.iter().position(|p| p.key == key) {
                let param = params.remove(i).disabled_option(id, tl!(why));
                params.insert(i, param);
            }
        }
        let note = if known.is_some() { tl!("A feeder scans until it is empty.") } else { tl!("Checking what this scanner supports…") };
        ParamDialog::new(SCANNER_DIALOG, tl!("Create PDF from Scanner"), params)
            .values(craft::ui::contract::Bind::bound(fields))
            .ok_label(tl!("Scan").into())
            .footer_note(note)
    })
}

/// The hover note on a resolution the driver doesn't list.
const UNLISTED_DPI_NOTE: &str = "The scanner's driver doesn't list this resolution. PdfCraft asks for it exactly; the scanner may use its nearest resolution instead (the PDF is sized by the resolution actually used). If the driver refuses it, the nearest listed resolution is used and you are told.";

/// The Resolution choices: the standard ones plus the scanner's own (and `current`, a remembered one outside both,
/// until it is clamped), with the standard ones the driver doesn't list marked "(not listed by driver)". Also returns
/// those unlisted ones.
fn dpi_options(caps: Option<&DeviceCapabilities>, current: Option<u32>) -> (Vec<(String, Label)>, Vec<u32>) {
    let mut choices = pdfcraft_scan::dpi_choices(caps);
    if let Some(d) = current.filter(|d| !choices.contains(d)) {
        choices.push(d);
        choices.sort_unstable();
    }
    let unlisted: Vec<u32> = choices.iter().copied().filter(|d| caps.is_some_and(|c| c.unlisted_dpi(*d))).collect();
    let options = choices
        .iter()
        .map(|d| {
            let text = if unlisted.contains(d) { tl!("{dpi} DPI (not listed by driver)") } else { tl!("{dpi} DPI") };
            (d.to_string(), crate::i18n::fmt(text, &[("dpi", &d.to_string())]).into())
        })
        .collect();
    (options, unlisted)
}

/// "Scan more pages?" (Acrobat's wording) over `count` pages so far; `reverse` says why Scan Reverse Sides can't be
/// used, if it can't.
fn more_dialog(ctx: &egui::Context, count: usize, feeder: bool, reverse: Option<&'static str>) -> HostedParamDialog {
    let mut fields = DialogFields::new();
    let default = if feeder { "done" } else { "more" };
    fields.set("next", FieldValue::Text(default.into()));
    HostedParamDialog::new(ctx, MORE_DIALOG, fields, move |fields| {
        let options = vec![
            ("more".to_string(), tl!("Scan More Pages").into()),
            ("reverse".to_string(), tl!("Scan Reverse Sides").into()),
            ("done".to_string(), tl!("Scan Is Complete").into()),
        ];
        let mut next = Param::new("next", tl!("Next"), ParamKind::radio(options, Some(default.to_string())));
        if let Some(why) = reverse {
            next = next.disabled_option("reverse", tl!(why));
        }
        let params = vec![
            Param::read_only_text("count", tl!("Pages"), crate::i18n::fmt(tl!("Pages scanned so far: {count}"), &[("count", &count.to_string())])),
            next,
        ];
        ParamDialog::new(MORE_DIALOG, tl!("Scan more pages?"), params)
            .values(craft::ui::contract::Bind::bound(fields))
            .ok_label(tl!("OK").into())
            .footer_note(tl!("Load the next pages before choosing OK. For Scan Reverse Sides, turn the stack over without reordering it. Cancel discards every scanned page."))
    })
}

/// Takes the scanner dialogs' answers once they have finished.
pub(crate) fn pass(app: &mut PdfCraftApp, ctx: &egui::Context) {
    if let Some(result) = app.dialogs.take_by_id::<HostedParamDialog>(dialog_id(SCANNER_DIALOG))
        && let Some(ScanFlow::Choosing { devices, caps }) = app.scan_flow.take()
        && let DialogResult::Ok(answer) = result
        && let Some((device, options)) = settings(&answer.fields, &devices, &caps)
    {
        let prompt = answer.fields.bool("prompt").unwrap_or(true);
        app.scanner_prefs = ScannerPrefs { prompt, ..ScannerPrefs::of(Some(device.clone()), &options) };
        app.start_scan_round(ctx, Pages::new(device, options, prompt), false);
    }
    if let Some(result) = app.dialogs.take_by_id::<HostedParamDialog>(dialog_id(MORE_DIALOG)) {
        let answer = match result {
            DialogResult::Ok(answer) if answer.fields.text("next") == Some("more") => MoreAnswer::More,
            DialogResult::Ok(answer) if answer.fields.text("next") == Some("reverse") => MoreAnswer::ReverseSides,
            DialogResult::Ok(_) => MoreAnswer::Done,
            _ => MoreAnswer::Discard,
        };
        app.answer_more(ctx, answer);
    }
}

impl PdfCraftApp {
    /// Create ▸ Scanner: look for scanners, then ask which to use and how.
    pub(crate) fn create_from_scanner(&mut self, ctx: &egui::Context) {
        if !pdfcraft_scan::SUPPORTED {
            self.notify_tr("Scanning is only supported on Windows");
            return;
        }
        if self.scan_flow.is_some() {
            self.notify_tr("A scan is already in progress");
            return;
        }
        let ctx = ctx.clone();
        self.scan_flow = Some(ScanFlow::Searching(pdfcraft_scan::spawn_list_devices(move || ctx.request_repaint())));
        self.notify_tr("Looking for scanners…");
    }

    /// Start a round of scanning that adds to `kept`; `reverse` scans the backs of the last round's pages (one side
    /// at a time, from the feeder).
    fn start_scan_round(&mut self, ctx: &egui::Context, kept: Pages, reverse: bool) {
        let ctx = ctx.clone();
        let mut options = kept.options.clone();
        if reverse {
            options.source = PaperSource::Feeder;
        }
        let job = ScanJob::start(kept.device.clone(), options, move || ctx.request_repaint());
        self.scan_flow = Some(ScanFlow::Scanning(ScanRun { job, kept, reverse, round: Vec::new(), page: 1, percent: 0, cancelling: false }));
        self.show_scan_progress();
    }

    /// Stop the running round. Its pages are dropped; earlier rounds' pages stay.
    pub fn cancel_scan(&mut self) {
        if let Some(ScanFlow::Scanning(run)) = &mut self.scan_flow {
            run.job.cancel();
            run.cancelling = true;
        }
        self.show_scan_progress();
    }

    /// Puts the scan's state on its progress card.
    fn show_scan_progress(&mut self) {
        let Some(ScanFlow::Scanning(run)) = &self.scan_flow else { return };
        let label = if run.cancelling {
            tl!("Cancelling…").to_string()
        } else {
            let page = run.kept.pages.len() as u32 + run.page;
            crate::i18n::fmt(tl!("Scanning page {page}… {percent}%"), &[("page", &page.to_string()), ("percent", &run.percent.to_string())])
        };
        let notice = ProgressNotice { label, fraction: f32::from(run.percent) / 100.0, cancellable: !run.cancelling };
        notices::set_progress(self, ProgressKey::Scan, notice);
    }

    /// Advance the flow: open the dialog when the search is done, take the pages the scanner delivered, and ask about
    /// more pages when a round ends.
    pub(crate) fn poll_scan(&mut self, ctx: &egui::Context) {
        match self.scan_flow.take() {
            None => {}
            Some(ScanFlow::Searching(search)) => match search.poll() {
                None => self.scan_flow = Some(ScanFlow::Searching(search)),
                Some(Err(e)) => self.notify_scan_error(&e),
                Some(Ok(devices)) if devices.is_empty() => self.notify_tr("No scanners were found"),
                Some(Ok(devices)) => {
                    let wake = ctx.clone();
                    let caps = pdfcraft_scan::spawn_capabilities(devices.iter().map(|d| d.id.clone()).collect(), move || wake.request_repaint());
                    let dialog = scanner_dialog(ctx, &devices, &self.scanner_prefs, caps.clone());
                    crate::dialogs::host::open(self, dialog);
                    self.scan_flow = Some(ScanFlow::Choosing { devices, caps });
                }
            },
            Some(ScanFlow::Scanning(run)) => self.poll_scanning(ctx, run),
            Some(flow) => self.scan_flow = Some(flow),
        }
    }

    fn poll_scanning(&mut self, ctx: &egui::Context, mut run: ScanRun) {
        let mut changed = false;
        while let Some(event) = run.job.poll() {
            match event {
                ScanEvent::PageStarted(page) => {
                    run.page = page;
                    run.percent = 0;
                    changed = true;
                }
                ScanEvent::Progress { page, percent } => {
                    (run.page, run.percent) = (page.max(1), percent);
                    changed = true;
                }
                ScanEvent::Page(page) => run.round.push(page),
                ScanEvent::Resolution { asked, used, refused } => self.resolution_changed(asked, used, refused),
                ScanEvent::Finished(result) => {
                    notices::end_progress(self, ProgressKey::Scan);
                    self.finish_scan_round(ctx, run.kept, run.round, run.reverse, result);
                    return;
                }
            }
        }
        self.scan_flow = Some(ScanFlow::Scanning(run));
        if changed {
            self.show_scan_progress();
        }
    }

    /// The scanner is set to another resolution than the one chosen (logged by the scan; the pages carry `used`).
    fn resolution_changed(&mut self, asked: u32, used: u32, refused: bool) {
        log::debug!("scan: resolution {used} dpi instead of {asked} (refused: {refused})");
        let (a, u) = (asked.to_string(), used.to_string());
        if refused {
            self.notify_fmt("The scanner refused {asked} DPI; scanning at {used} DPI, the nearest it lists", &[("asked", &a), ("used", &u)]);
        } else {
            self.notify_fmt("The scanner chose {used} DPI instead of {asked} DPI", &[("asked", &a), ("used", &u)]);
        }
    }

    /// A round ended. A cancelled round's pages are dropped; a failed one keeps what it had and says why it stopped.
    /// Backs of a reverse-sides round are paired with the last round's fronts. With any pages so far, "Scan more
    /// pages?" follows (or, with the prompt off, the PDF is made); with none, the flow ends.
    pub(crate) fn finish_scan_round(
        &mut self,
        ctx: &egui::Context,
        mut kept: Pages,
        round: Vec<ScannedPage>,
        reverse: bool,
        result: Result<(), ScanError>,
    ) {
        match &result {
            Err(ScanError::Cancelled) => self.notify_tr("Scan cancelled"),
            Err(e) => self.notify_scan_error(e),
            Ok(()) if round.is_empty() => self.notify_scan_error(&ScanError::NoPages),
            Ok(()) => {}
        }
        if !matches!(result, Err(ScanError::Cancelled)) && !round.is_empty() {
            if reverse {
                let fronts = kept.pages.split_off(kept.last_round);
                if fronts.len() != round.len() {
                    self.notify_fmt(
                        "Front and back page counts differ ({fronts} fronts, {backs} backs); check the page order",
                        &[("fronts", &fronts.len().to_string()), ("backs", &round.len().to_string())],
                    );
                }
                kept.pages.extend(interleave_reverse_sides(fronts, round));
                kept.last_round = kept.pages.len();
            } else {
                kept.last_round = kept.pages.len();
                kept.pages.extend(round);
                if kept.options.source == PaperSource::Duplex {
                    kept.last_round = kept.pages.len();
                }
            }
        }
        if kept.pages.is_empty() {
            return;
        }
        if !kept.prompt {
            self.create_from_scanned(kept.pages);
            return;
        }
        let why = if kept.options.source == PaperSource::Flatbed {
            Some("Scan Reverse Sides uses the document feeder")
        } else if kept.fronts() == 0 {
            Some("There are no front sides from the last scan to pair backs with")
        } else {
            None
        };
        let dialog = more_dialog(ctx, kept.pages.len(), kept.options.source.uses_feeder(), why);
        crate::dialogs::host::open(self, dialog);
        self.scan_flow = Some(ScanFlow::Asking(kept));
    }

    /// "Scan more pages?" was answered.
    pub(crate) fn answer_more(&mut self, ctx: &egui::Context, answer: MoreAnswer) {
        let Some(ScanFlow::Asking(kept)) = self.scan_flow.take() else { return };
        match answer {
            MoreAnswer::More => self.start_scan_round(ctx, kept, false),
            MoreAnswer::ReverseSides => self.start_scan_round(ctx, kept, true),
            MoreAnswer::Done => self.create_from_scanned(kept.pages),
            MoreAnswer::Discard => self.notify_tr("Scanned pages discarded"),
        }
    }

    /// One new document from every page scanned, in order, sized by the scanner's resolution.
    fn create_from_scanned(&mut self, pages: Vec<ScannedPage>) {
        let dpi = pages.first().map_or(300, |p| p.dpi).clamp(1, 4800);
        let pages = pages.into_iter().zip(1..).map(|(page, number)| ScannedPage { number, ..page }).collect();
        self.create_images_named("Scan.pdf", pdfcraft_scan::into_image_inputs(pages), pdfcraft_engine::ImageResolution::Dpi(f64::from(dpi)));
    }

    fn notify_scan_error(&mut self, error: &ScanError) {
        self.notify_fmt("Couldn't scan: {e}", &[("e", &error.to_string())]);
    }
}

#[cfg(test)]
mod tests {
    use pdfcraft_scan::PageFormat;

    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = craft_image_codecs::Image::from_u8(w, h, craft_image_codecs::ChannelLayout::Rgb, vec![200u8; (w * h * 3) as usize]).unwrap();
        craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &craft_image_codecs::EncodeOptions::default()).unwrap()
    }

    fn page(number: u32, dpi: u32) -> ScannedPage {
        ScannedPage { number, format: PageFormat::Png, bytes: png(600, 300), dpi }
    }

    fn devices() -> Vec<ScanDevice> {
        vec![ScanDevice { id: "a".into(), name: "A".into() }, ScanDevice { id: "b".into(), name: "B".into() }]
    }

    fn kept(pages: Vec<ScannedPage>, source: PaperSource) -> Pages {
        let last_round = pages.len();
        Pages { last_round, ..Pages::new("a".into(), ScanOptions { source, ..ScanOptions::default() }, true) }.with(pages)
    }

    impl Pages {
        fn with(mut self, pages: Vec<ScannedPage>) -> Self {
            self.pages = pages;
            self
        }
    }

    fn asking(app: &PdfCraftApp) -> usize {
        match &app.scan_flow {
            Some(ScanFlow::Asking(p)) => p.pages.len(),
            _ => panic!("expected Scan more pages?"),
        }
    }

    fn take_kept(app: &mut PdfCraftApp) -> Pages {
        match app.scan_flow.take() {
            Some(ScanFlow::Asking(p)) => p,
            _ => panic!("expected Scan more pages?"),
        }
    }

    #[test]
    fn the_dialog_answer_becomes_scan_options() {
        let mut fields = DialogFields::new();
        fields.set("device", FieldValue::Text("b".into()));
        fields.set("source", FieldValue::Text("duplex".into()));
        fields.set("color", FieldValue::Text("bw".into()));
        fields.set("dpi", FieldValue::Text("600".into()));
        fields.set("size", FieldValue::Text("letter".into()));
        let caps = CapabilityCache::default();
        let (id, options) = settings(&fields, &devices(), &caps).unwrap();
        assert_eq!(id, "b");
        assert_eq!(
            options,
            ScanOptions { source: PaperSource::Duplex, color: ColorMode::BlackWhite, dpi: 600, page_size: PageSize::Letter, max_pages: 0 }
        );
        // Missing or unknown answers fall back to the defaults and the first scanner.
        let (id, options) = settings(&DialogFields::new(), &devices(), &caps).unwrap();
        assert_eq!((id.as_str(), options), ("a", ScanOptions::default()));
        assert!(settings(&DialogFields::new(), &[], &caps).is_none());
        // Known capabilities clamp the answer; a standard resolution the driver doesn't list is still asked for.
        caps.insert("b", DeviceCapabilities { duplex: false, dpis: vec![300], ..DeviceCapabilities::default() });
        let (_, options) = settings(&fields, &devices(), &caps).unwrap();
        assert_eq!((options.source, options.dpi), (PaperSource::Feeder, 600));
    }

    #[test]
    fn standard_resolutions_the_driver_does_not_list_are_offered_and_marked() {
        // Tested on a Brother MFC-L3750CDW, whose WIA driver lists 100, 200 and 300.
        let brother = DeviceCapabilities { dpis: vec![100, 200, 300], ..DeviceCapabilities::default() };
        let (options, unlisted) = dpi_options(Some(&brother), Some(300));
        let labels: Vec<(String, String)> = options.iter().map(|(id, l)| (id.clone(), l.as_str().to_string())).collect();
        assert_eq!(unlisted, [150, 400, 600]);
        assert!(labels.contains(&("600".into(), "600 DPI (not listed by driver)".into())), "{labels:?}");
        assert!(labels.contains(&("300".into(), "300 DPI".into())));
        let mut fields = DialogFields::new();
        set_fields(&mut fields, &ScanOptions { dpi: 600, ..ScanOptions::default() });
        assert!(!clamp_fields(&mut fields, &brother));
        let caps = CapabilityCache::default();
        caps.insert("a", brother.clone());
        assert_eq!(settings(&fields, &devices(), &caps).unwrap().1.dpi, 600);
        assert!(dpi_options(None, None).1.is_empty());
        assert!(dpi_options(Some(&DeviceCapabilities { dpis: vec![100, 150, 200, 300, 400, 600], ..brother }), None).1.is_empty());
    }

    #[test]
    fn a_resolution_the_scanner_changed_is_announced() {
        let mut app = PdfCraftApp::for_unit_tests();
        app.resolution_changed(600, 300, true);
        app.resolution_changed(400, 300, false);
        use craft::ui::notices::PostedNotice;
        assert_eq!(
            app.posted_notices,
            [
                PostedNotice::new("The scanner refused 600 DPI; scanning at 300 DPI, the nearest it lists"),
                PostedNotice::new("The scanner chose 300 DPI instead of 400 DPI")
            ]
        );
    }

    #[test]
    fn capabilities_disable_choices_with_a_reason_and_clamp_the_fields() {
        let caps =
            DeviceCapabilities { flatbed: true, feeder: false, duplex: false, dpis: vec![150, 300], colors: vec![ColorMode::Color, ColorMode::Gray] };
        let off: Vec<(&str, String)> = disabled_choices(&caps).into_iter().map(|(k, id, _)| (k, id)).collect();
        assert!(off.contains(&("source", "feeder".into())) && off.contains(&("sides", "both".into())));
        let simplex = DeviceCapabilities { duplex: false, ..DeviceCapabilities::default() };
        let simplex_off: Vec<(&str, String)> = disabled_choices(&simplex).into_iter().map(|(k, id, _)| (k, id)).collect();
        assert_eq!(simplex_off, vec![("sides", "both".to_string())]);
        // Both Sides on the flatbed falls back to Front Sides.
        let mut flat = DialogFields::new();
        set_fields(&mut flat, &ScanOptions { source: PaperSource::Flatbed, ..ScanOptions::default() });
        flat.set("sides", FieldValue::Text("both".into()));
        assert!(clamp_fields(&mut flat, &DeviceCapabilities::default()));
        assert_eq!(flat.text("sides"), Some("front"));
        assert!(!off.iter().any(|(k, id)| *k == "source" && (id == "flatbed" || id == "auto")));
        assert!(off.contains(&("color", "bw".into())));
        // Resolutions are never grayed out.
        assert!(!off.iter().any(|(k, _)| *k == "dpi"));
        let fine = DeviceCapabilities { dpis: vec![75, 150, 300, 600, 1200, 2400], ..DeviceCapabilities::default() };
        assert!(!disabled_choices(&fine).iter().any(|(k, ..)| *k == "dpi"));
        let mut hi = DialogFields::new();
        set_fields(&mut hi, &ScanOptions { dpi: 2400, ..ScanOptions::default() });
        assert!(!clamp_fields(&mut hi, &fine), "2400 is this scanner's");
        assert!(clamp_fields(&mut hi, &caps));
        assert_eq!(hi.text("dpi"), Some("300"));
        assert!(disabled_choices(&DeviceCapabilities::default()).is_empty(), "unknown capabilities disable nothing");

        let mut fields = DialogFields::new();
        set_fields(&mut fields, &ScanOptions { source: PaperSource::Duplex, color: ColorMode::BlackWhite, dpi: 600, ..ScanOptions::default() });
        assert_eq!((fields.text("source"), fields.text("sides")), (Some("feeder"), Some("both")));
        assert!(clamp_fields(&mut fields, &caps));
        assert_eq!(
            (fields.text("source"), fields.text("sides"), fields.text("color"), fields.text("dpi")),
            (Some("auto"), Some("front"), Some("color"), Some("600"))
        );
        assert!(!clamp_fields(&mut fields, &caps), "already fits");
    }

    #[test]
    fn the_last_settings_are_remembered_in_the_preferences() {
        let mut app = PdfCraftApp::for_unit_tests();
        let options = ScanOptions { source: PaperSource::Feeder, color: ColorMode::Gray, dpi: 200, page_size: PageSize::A4, max_pages: 0 };
        app.scanner_prefs = ScannerPrefs::of(Some("dev-1".into()), &options);
        let mut restored = PdfCraftApp::for_unit_tests();
        restored.apply_settings(&app.settings_snapshot());
        assert_eq!(restored.scanner_prefs, app.scanner_prefs);
        assert_eq!(restored.scanner_prefs.options(), options);
        app.scanner_prefs.prompt = false;
        restored.apply_settings(&app.settings_snapshot());
        assert!(!restored.scanner_prefs.prompt);
        // Hostile or stale values fall back to the defaults.
        // A scanner-specific resolution is remembered as is.
        app.scanner_prefs.dpi = 1200;
        restored.apply_settings(&app.settings_snapshot());
        assert_eq!(restored.scanner_prefs.options().dpi, 1200);
        let odd = ScannerPrefs { device: None, source: "?".into(), color: "?".into(), dpi: 7, size: "?".into(), prompt: false };
        assert_eq!(odd.options(), ScanOptions::default());
    }

    #[test]
    fn scan_more_pages_accumulates_rounds_into_one_pdf() {
        let ctx = egui::Context::default();
        let mut app = PdfCraftApp::for_unit_tests();
        app.finish_scan_round(&ctx, kept(Vec::new(), PaperSource::Flatbed), vec![page(1, 150)], false, Ok(()));
        assert_eq!(asking(&app), 1);
        // The second round (as "Scan more pages" would start it) adds two pages.
        let earlier = take_kept(&mut app);
        app.finish_scan_round(&ctx, earlier, vec![page(1, 150), page(2, 150)], false, Ok(()));
        assert_eq!(asking(&app), 3);
        // A cancelled third round keeps the earlier pages and asks again.
        let earlier = take_kept(&mut app);
        app.finish_scan_round(&ctx, earlier, vec![page(1, 150)], false, Err(ScanError::Cancelled));
        assert_eq!(asking(&app), 3);
        assert!(app.session.docs().is_empty(), "no document until the scan is complete");
        app.answer_more(&ctx, MoreAnswer::Done);
        assert!(app.scan_flow.is_none());
        let docs = app.session.docs();
        assert_eq!((docs.len(), docs[0].name.as_str(), docs[0].info.pages.len()), (1, "Scan.pdf", 3));
        // 600 x 300 px at 150 dpi is 4 x 2 inches.
        let size = (f64::from(docs[0].info.pages[0].width), f64::from(docs[0].info.pages[0].height));
        assert!((size.0 - 288.0).abs() < 0.01 && (size.1 - 144.0).abs() < 0.01, "page is {size:?}");
    }

    #[test]
    fn cancelling_or_failing_without_pages_makes_nothing_and_discard_drops_everything() {
        let ctx = egui::Context::default();
        let mut app = PdfCraftApp::for_unit_tests();
        app.finish_scan_round(&ctx, kept(Vec::new(), PaperSource::Flatbed), vec![page(1, 300)], false, Err(ScanError::Cancelled));
        assert!(app.scan_flow.is_none());
        app.finish_scan_round(&ctx, kept(Vec::new(), PaperSource::Feeder), Vec::new(), false, Err(ScanError::FeederEmpty));
        assert!(app.scan_flow.is_none());
        // A jam after a page keeps the page and offers to go on.
        app.finish_scan_round(&ctx, kept(Vec::new(), PaperSource::Feeder), vec![page(1, 300)], false, Err(ScanError::PaperJam));
        assert_eq!(asking(&app), 1);
        app.answer_more(&ctx, MoreAnswer::Discard);
        assert!(app.scan_flow.is_none() && app.session.docs().is_empty());
    }

    #[test]
    fn reverse_sides_interleave_fronts_with_reversed_backs() {
        // Fronts 1..3; the turned-over stack gives the backs of sheets 3, 2, 1.
        assert_eq!(interleave_reverse_sides(vec!["f1", "f2", "f3"], vec!["b3", "b2", "b1"]), vec!["f1", "b1", "f2", "b2", "f3", "b3"]);
        assert_eq!(interleave_reverse_sides(vec!["f1", "f2"], vec!["b1"]), vec!["f1", "b1", "f2"]);
        assert_eq!(interleave_reverse_sides(vec!["f1"], vec!["x", "b1"]), vec!["f1", "b1", "x"]);
        assert!(interleave_reverse_sides(Vec::<u8>::new(), Vec::new()).is_empty());
    }

    #[test]
    fn scan_reverse_sides_pairs_backs_with_the_last_rounds_fronts() {
        let ctx = egui::Context::default();
        let mut app = PdfCraftApp::for_unit_tests();
        let numbered = |n: u32, dpi: u32| ScannedPage { dpi: dpi + n, ..page(n, 0) };
        // A first feeder round of one page, then another a feeder round of fronts 1..3.
        app.finish_scan_round(&ctx, kept(Vec::new(), PaperSource::Feeder), vec![numbered(0, 100)], false, Ok(()));
        let earlier = take_kept(&mut app);
        app.finish_scan_round(&ctx, earlier, vec![numbered(1, 100), numbered(2, 100), numbered(3, 100)], false, Ok(()));
        let earlier = take_kept(&mut app);
        assert_eq!(earlier.fronts(), 3);
        // The backs arrive last sheet first.
        app.finish_scan_round(&ctx, earlier, vec![numbered(3, 200), numbered(2, 200), numbered(1, 200)], true, Ok(()));
        let done = take_kept(&mut app);
        let order: Vec<u32> = done.pages.iter().map(|p| p.dpi).collect();
        assert_eq!(order, vec![100, 101, 201, 102, 202, 103, 203]);
        assert_eq!(done.fronts(), 0, "the backs are used up");
    }

    #[test]
    fn with_the_prompt_off_the_pdf_is_made_at_once() {
        let ctx = egui::Context::default();
        let mut app = PdfCraftApp::for_unit_tests();
        let pages = Pages { prompt: false, ..kept(Vec::new(), PaperSource::Feeder) };
        app.finish_scan_round(&ctx, pages, vec![page(1, 150), page(2, 150)], false, Ok(()));
        assert!(app.scan_flow.is_none());
        assert_eq!(app.session.docs()[0].info.pages.len(), 2);
    }

    #[cfg(not(windows))]
    #[test]
    fn without_wia_the_command_says_so_and_starts_nothing() {
        let mut app = PdfCraftApp::for_unit_tests();
        assert!(app.execute(&egui::Context::default(), "create.scanner"));
        assert!(app.scan_flow.is_none());
        assert!(app.session.docs().is_empty());
    }
}
