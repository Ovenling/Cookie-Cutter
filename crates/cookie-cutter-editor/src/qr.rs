//! QR recognition is editor-only: frozen source pixels in, no scene commands out.
use cookie_cutter_core::{GlobalLogical, Rect};

#[derive(Debug, Clone)]
pub struct Code {
    pub bounds: Rect<GlobalLogical>,
    pub text: Result<String, String>,
}

// quirc's mirrored retry operates on the sampled module grid, preserving the
// detected image corners. All payload parsing and ECC remain in the library.
fn decode_modules(code: &quircs::Code) -> Result<quircs::Data, quircs::DecodeError> {
    match code.decode() {
        Err(quircs::DecodeError::DataEcc) => {
            let mut mirrored = *code;
            mirrored.cell_bitmap.fill(0);
            for y in 0..code.size {
                for x in 0..code.size {
                    let source = (y * code.size + x) as usize;
                    let target = (x * code.size + y) as usize;
                    if code.cell_bitmap[source / 8] & (1 << (source % 8)) != 0 {
                        mirrored.cell_bitmap[target / 8] |= 1 << (target % 8);
                    }
                }
            }
            mirrored.decode()
        }
        result => result,
    }
}

fn add_code(found: &mut Vec<Code>, code: Code) {
    // The same physical code can be sampled in several overlapping crops.
    // Equal payloads at separate locations must remain separate results.
    if let Some(old) = found.iter_mut().find(|old| {
        old.bounds.intersection(code.bounds).is_some_and(|overlap| {
            let intersection = overlap.width() * overlap.height();
            let largest = (old.bounds.width() * old.bounds.height())
                .max(code.bounds.width() * code.bounds.height());
            intersection / largest > 0.7
        })
    }) {
        if old.text.is_err() && code.text.is_ok() {
            *old = code;
        }
    } else {
        found.push(code);
    }
}

fn decode_pass(
    gray: &[u8],
    size: [usize; 2],
    document: Rect<GlobalLogical>,
    found: &mut Vec<Code>,
    cancel: &AtomicBool,
) -> bool {
    if cancel.load(Ordering::Acquire) {
        return false;
    }
    let mut decoder = quircs::Quirc::default();
    let mut validated = 0;
    for code in decoder.identify(size[0], size[1], gray).flatten() {
        if cancel.load(Ordering::Acquire) {
            return false;
        }
        // Finder patterns alone are not proof of a QR: in crowded captures
        // the recognizer can combine patterns from unrelated images.
        let Ok(data) = decode_modules(&code) else {
            continue;
        };
        let xs = code.corners.map(|p| p.x as f64);
        let ys = code.corners.map(|p| p.y as f64);
        let left = xs.iter().copied().fold(f64::INFINITY, f64::min);
        let top = ys.iter().copied().fold(f64::INFINITY, f64::min);
        let right = xs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let bottom = ys.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let Ok(bounds) = Rect::from_xywh(
            document.min.x + left * document.width() / size[0] as f64,
            document.min.y + top * document.height() / size[1] as f64,
            (right - left) * document.width() / size[0] as f64,
            (bottom - top) * document.height() / size[1] as f64,
        ) else {
            continue;
        };
        validated += 1;
        add_code(
            found,
            Code {
                bounds,
                text: decode_text(data),
            },
        );
    }
    // The second library tolerates small/blurred modules and artwork at the
    // boundary which quirc cannot sample reliably. Only decoded results enter
    // the UI; location-based dedup keeps one marker per physical code.
    decode_robust(gray, size, document, found, cancel);
    decoder.num_capstones() > validated * 3
}

fn decode_robust(
    gray: &[u8],
    size: [usize; 2],
    document: Rect<GlobalLogical>,
    found: &mut Vec<Code>,
    cancel: &AtomicBool,
) {
    use rxing::{BinaryBitmap, common::HybridBinarizer};
    if cancel.load(Ordering::Acquire) {
        return;
    }
    let Ok(source) = rxing::Luma8Source::new_with_slice(gray, size[0] as u32, size[1] as u32)
    else {
        return;
    };
    let image = BinaryBitmap::new(HybridBinarizer::new(source));
    let matrix = image.get_black_matrix();
    decode_matrix(matrix, size, document, found, cancel);
}

fn decode_matrix(
    matrix: &rxing::common::BitMatrix,
    size: [usize; 2],
    document: Rect<GlobalLogical>,
    found: &mut Vec<Code>,
    cancel: &AtomicBool,
) {
    use rxing::{
        common::DetectorRXingResult,
        qrcode::cpp_port::detector::{FindFinderPatterns, GenerateFinderPatternSets, SampleQR},
    };
    if cancel.load(Ordering::Acquire) {
        return;
    }
    let mut patterns = FindFinderPatterns(matrix, true, 0);
    if cancel.load(Ordering::Acquire) {
        return;
    }
    let sets = GenerateFinderPatternSets(&mut patterns);
    let mut used = Vec::new();
    for set in sets {
        if cancel.load(Ordering::Acquire) {
            return;
        }
        if used.contains(&set.bl) || used.contains(&set.tl) || used.contains(&set.tr) {
            continue;
        }
        let Ok(result) = SampleQR(matrix, &set) else {
            continue;
        };
        let bits = result.getBits();
        let side = bits.getWidth();
        if side != bits.getHeight() || !(21..=177).contains(&side) || (side - 21) % 4 != 0 {
            continue;
        }
        // rxing handles geometry and module sampling. Keep ECC and strict text
        // decoding in quirc, avoiding lossy conversion of malformed ECI data.
        let mut code = quircs::Code {
            size: side as i32,
            ..Default::default()
        };
        for y in 0..side {
            for x in 0..side {
                if bits.get(x, y) {
                    let index = (y * side + x) as usize;
                    code.cell_bitmap[index / 8] |= 1 << (index % 8);
                }
            }
        }
        if cancel.load(Ordering::Acquire) {
            return;
        }
        let Ok(data) = decode_modules(&code) else {
            continue;
        };
        used.extend([set.bl, set.tl, set.tr]);
        // The C++-ported QR detector returns the four module-grid corners,
        // unlike the Java reader's finder-pattern centers.
        let points = result.getPoints();
        if points.len() != 4 {
            continue;
        }
        let left = points
            .iter()
            .map(|p| f64::from(p.x))
            .fold(f64::INFINITY, f64::min);
        let top = points
            .iter()
            .map(|p| f64::from(p.y))
            .fold(f64::INFINITY, f64::min);
        let right = points
            .iter()
            .map(|p| f64::from(p.x))
            .fold(f64::NEG_INFINITY, f64::max);
        let bottom = points
            .iter()
            .map(|p| f64::from(p.y))
            .fold(f64::NEG_INFINITY, f64::max);
        let Ok(bounds) = Rect::from_xywh(
            document.min.x + left * document.width() / size[0] as f64,
            document.min.y + top * document.height() / size[1] as f64,
            (right - left) * document.width() / size[0] as f64,
            (bottom - top) * document.height() / size[1] as f64,
        ) else {
            continue;
        };
        add_code(
            found,
            Code {
                bounds,
                text: decode_text(data),
            },
        );
    }
}

// Dark decorative borders can merge with QR finder rings under the adaptive
// threshold. Isolate near-black modules in a second, original-resolution pass.
fn retry_dark_modules(
    gray: &[u8],
    size: [usize; 2],
    document: Rect<GlobalLogical>,
    found: &mut Vec<Code>,
    cancel: &AtomicBool,
) {
    if size.contains(&0) || cancel.load(Ordering::Acquire) {
        return;
    }
    let mut matrix =
        rxing::common::BitMatrix::new(size[0] as u32, size[1] as u32).expect("nonempty scan area");
    for (y, row) in gray.chunks_exact(size[0]).enumerate() {
        if cancel.load(Ordering::Acquire) {
            return;
        }
        for (x, &value) in row.iter().enumerate() {
            if value < 32 {
                matrix.set(x as u32, y as u32);
            }
        }
    }
    decode_matrix(&matrix, size, document, found, cancel);
}

fn tile_origins(length: usize, window: usize) -> Vec<usize> {
    if length <= window {
        return vec![0];
    }
    let last = length - window;
    let mut offsets: Vec<_> = (0..last).step_by(window / 2).collect();
    offsets.push(last);
    offsets
}

fn decode_gray_cancel(
    gray: &[u8],
    size: [usize; 2],
    document: Rect<GlobalLogical>,
    cancel: &AtomicBool,
) -> Vec<Code> {
    let mut found = Vec::new();
    let crowded = decode_pass(gray, size, document, &mut found, cancel);
    // Overlapping windows separate unrelated finder patterns. Keep the whole
    // image pass for large codes, then recover smaller codes at each scale.
    let mut window = 192;
    while crowded && window < size[0].max(size[1]) {
        let width = window.min(size[0]);
        let height = window.min(size[1]);
        for y in tile_origins(size[1], height) {
            for x in tile_origins(size[0], width) {
                if cancel.load(Ordering::Acquire) {
                    return found;
                }
                let mut tile = Vec::with_capacity(width * height);
                for row in y..y + height {
                    tile.extend_from_slice(&gray[row * size[0] + x..row * size[0] + x + width]);
                }
                let crop = Rect::from_xywh(
                    document.min.x + x as f64 * document.width() / size[0] as f64,
                    document.min.y + y as f64 * document.height() / size[1] as f64,
                    width as f64 * document.width() / size[0] as f64,
                    height as f64 * document.height() / size[1] as f64,
                )
                .expect("nonempty pixel crop");
                decode_pass(&tile, [width, height], crop, &mut found, cancel);
            }
        }
        window *= 2;
    }
    retry_dark_modules(gray, size, document, &mut found, cancel);
    found
}

#[cfg(test)]
fn decode_gray(gray: &[u8], size: [usize; 2], document: Rect<GlobalLogical>) -> Vec<Code> {
    decode_gray_cancel(gray, size, document, &AtomicBool::new(false))
}

fn decode_text(data: quircs::Data) -> Result<String, String> {
    use quircs::Eci;
    let encoding = match data.eci {
        Some(Eci::Utf8) => Some(encoding_rs::UTF_8),
        Some(Eci::Iso8859_1) => None,
        Some(Eci::ShiftJis) => Some(encoding_rs::SHIFT_JIS),
        Some(Eci::Iso8859_2) => Some(encoding_rs::ISO_8859_2),
        Some(Eci::Iso8859_3) => Some(encoding_rs::ISO_8859_3),
        Some(Eci::Iso8859_4) => Some(encoding_rs::ISO_8859_4),
        Some(Eci::Iso8859_5) => Some(encoding_rs::ISO_8859_5),
        Some(Eci::Iso8859_6) => Some(encoding_rs::ISO_8859_6),
        Some(Eci::Iso8859_7) => Some(encoding_rs::ISO_8859_7),
        Some(Eci::Iso8859_8) => Some(encoding_rs::ISO_8859_8),
        Some(Eci::Iso8859_9) => Some(encoding_rs::WINDOWS_1254),
        Some(Eci::Iso8859_13) => Some(encoding_rs::ISO_8859_13),
        Some(Eci::Iso8859_15) => Some(encoding_rs::ISO_8859_15),
        Some(Eci::Windows874) => Some(encoding_rs::WINDOWS_874),
        Some(Eci::Ibm437) => {
            return Err("This code uses an unsupported text encoding (IBM 437).".into());
        }
        None if data.data_type == Some(quircs::DataType::Kanji) => Some(encoding_rs::SHIFT_JIS),
        // Many generators omit ECI for UTF-8. Prefer valid UTF-8, otherwise
        // honor the QR default byte encoding (ISO 8859-1).
        None if std::str::from_utf8(&data.payload).is_ok() => Some(encoding_rs::UTF_8),
        None => None,
    };
    let text = if let Some(encoding) = encoding {
        let (text, errors) = encoding.decode_without_bom_handling(&data.payload);
        if errors {
            return Err("This code contains invalid text data.".into());
        }
        text.into_owned()
    } else {
        data.payload.into_iter().map(char::from).collect()
    };
    readable_text(text)
}

fn readable_text(text: String) -> Result<String, String> {
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err("This code contains binary data rather than text.".into());
    }
    Ok(text)
}

pub fn web_link(text: &str) -> Option<String> {
    if text.chars().any(char::is_control) {
        return None;
    }
    let url = url::Url::parse(text.trim()).ok()?;
    (matches!(url.scheme(), "http" | "https") && url.host_str().is_some()).then(|| url.into())
}

#[cfg(windows)]
use crate::{SourceFrame, delivery as cookie_cutter_daemon};
use cookie_cutter_core::{ImageMemoryBudget, ImageMemoryReservation};
#[cfg(not(windows))]
use cookie_cutter_editor_protocol::input::SourceFrame;
use cookie_cutter_shared_memory::SharedPixels;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

pub struct Frame {
    size: [usize; 2],
    document: Rect<GlobalLogical>,
    pixels: SharedPixels,
    _memory: ImageMemoryReservation,
}
impl Frame {
    pub fn snapshot(
        source: &SourceFrame,
        document: Rect<GlobalLogical>,
        memory: &ImageMemoryReservation,
    ) -> std::io::Result<Self> {
        #[cfg(not(windows))]
        let length = source.pixels.as_ref().len();
        Ok(Self {
            size: [source.width as usize, source.height as usize],
            document,
            #[cfg(windows)]
            pixels: source.pixels.clone(),
            #[cfg(not(windows))]
            pixels: SharedPixels::from_fd(rustix::io::dup(&source.pixels)?, length, length)?,
            _memory: memory.clone(),
        })
    }
}

struct Worker {
    result: mpsc::Receiver<Result<Vec<Code>, String>>,
    cancel: Arc<AtomicBool>,
    area: Rect<GlobalLogical>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

#[derive(Default)]
pub struct State {
    pub pantry_config: cookie_cutter_core::config::PantryConfig,
    pantry_transfer: Option<(Code, cookie_cutter_daemon::pantry::Transfer)>,
    pantry_sent_until: Option<Instant>,
    pub active: bool,
    pub codes: Vec<Code>,
    pub selected: Option<usize>,
    pub area: Option<Rect<GlobalLogical>>,
    pub status: Option<String>,
    pub revision: u64,
    request: bool,
    worker: Option<Worker>,
    drag: Option<cookie_cutter_core::Point<GlobalLogical>>,
    open: Option<crate::qr_open::OpenLink>,
    copied_until: Option<Instant>,
}
impl State {
    /// Wait for the scan's frame leases before retaining a clipboard-only helper.
    pub fn retire_frames(&mut self) -> bool {
        self.deactivate();
        let Some(worker) = self.worker.take() else {
            return true;
        };
        !matches!(
            worker
                .result
                .recv_timeout(std::time::Duration::from_secs(3)),
            Err(mpsc::RecvTimeoutError::Timeout)
        )
    }
    pub fn activate(&mut self) {
        self.deactivate();
        self.active = true;
        self.area = None;
        self.codes.clear();
        self.selected = None;
        self.status = None;
        self.copied_until = None;
        self.pantry_sent_until = None;
        self.revision += 1;
    }
    pub fn navigate(&mut self, forward: bool) {
        if self.codes.is_empty() {
            return;
        }
        let index = self.selected.unwrap_or(0);
        self.selected = Some(if forward {
            (index + 1).min(self.codes.len() - 1)
        } else {
            index.saturating_sub(1)
        });
        self.copied_until = None;
        self.pantry_sent_until = None;
        self.status = None;
        self.revision += 1;
    }
    pub fn deactivate(&mut self) {
        self.active = false;
        self.pantry_transfer = None;
        self.copied_until = None;
        self.pantry_sent_until = None;
        if let Some(worker) = &self.worker {
            worker.cancel.store(true, Ordering::Release);
        }
        self.request = false;
        self.drag = None;
        self.revision += 1;
    }
    fn request_scan(&mut self) {
        if self.area.is_none() {
            return;
        }
        self.codes.clear();
        self.selected = None;
        self.copied_until = None;
        self.pantry_sent_until = None;
        self.status = Some("Scanning…".into());
        self.request = true;
        if let Some(worker) = &self.worker {
            worker.cancel.store(true, Ordering::Release);
        }
        self.revision += 1;
    }
    pub fn pending(&self) -> bool {
        self.worker.is_some()
            || self.request
            || self.open.is_some()
            || self.pantry_transfer.is_some()
    }
    pub fn opening(&self) -> bool {
        self.open.is_some()
    }
    // One worker at a time; repeated drags cancel/coalesce instead of accumulating jobs.
    pub fn service(
        &mut self,
        frames: impl FnOnce() -> Result<Vec<Frame>, String>,
        budget: ImageMemoryBudget,
    ) -> bool {
        let mut opened = false;
        if let Some(result) = self
            .pantry_transfer
            .as_mut()
            .and_then(|(_, transfer)| transfer.poll())
        {
            let (sent, _) = self
                .pantry_transfer
                .take()
                .expect("completed Pantry transfer");
            if self
                .selected
                .and_then(|index| self.codes.get(index))
                .is_some_and(|code| code.bounds == sent.bounds && code.text == sent.text)
            {
                match result {
                    Ok(()) => {
                        self.pantry_sent_until = Some(Instant::now() + Duration::from_secs(3));
                        self.status = None;
                    }
                    Err(error) => self.status = Some(format!("Could not send to Pantry: {error}")),
                }
            }
            self.revision += 1;
        }
        if let Some(open) = &mut self.open
            && let Some(result) = open.poll()
        {
            self.open = None;
            match result {
                Ok(success) => opened = success,
                Err(error) => self.status = Some(format!("Could not open link: {error}")),
            }
            self.revision += 1;
        }
        if let Some(worker) = &self.worker {
            let current = self.active && self.area == Some(worker.area);
            match worker.result.try_recv() {
                Ok(result) => {
                    self.worker = None;
                    if !self.request && current {
                        match result {
                            Ok(mut codes) => {
                                codes.sort_by(|a, b| {
                                    a.bounds
                                        .min
                                        .y
                                        .total_cmp(&b.bounds.min.y)
                                        .then(a.bounds.min.x.total_cmp(&b.bounds.min.x))
                                });
                                self.codes = codes;
                                self.selected = (!self.codes.is_empty()).then_some(0);
                                self.status =
                                    self.codes.is_empty().then(|| "No QR codes found.".into());
                            }
                            Err(error) => self.status = Some(error),
                        }
                        self.revision += 1;
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.worker = None;
                    if current && !self.request {
                        self.status = Some("QR scanner stopped.".into());
                        self.revision += 1;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if self.active
            && self.request
            && self.worker.is_none()
            && let Some(area) = self.area
        {
            self.request = false;
            match frames() {
                Err(error) => {
                    self.status = Some(error);
                    self.revision += 1;
                }
                Ok(frames) => {
                    let regions = vec![area];
                    let cancel = Arc::new(AtomicBool::new(false));
                    let flag = cancel.clone();
                    let (send, result) = mpsc::sync_channel(1);
                    match std::thread::Builder::new().name("cookie-cutter-qr".into()).spawn(move || {
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| scan(frames, &regions, budget, &flag)))
                            .unwrap_or_else(|_| Err("Could not scan this image. Drag around a smaller area to retry.".into()));
                        let _ = send.send(result);
                    }) {
                        Ok(_) => self.worker = Some(Worker { result, cancel, area }),
                        Err(_) => { self.status = Some("Could not start QR scanner.".into()); self.revision += 1; },
                    }
                }
            }
        }
        opened
    }
}

fn scan(
    frames: Vec<Frame>,
    regions: &[Rect<GlobalLogical>],
    budget: ImageMemoryBudget,
    cancel: &AtomicBool,
) -> Result<Vec<Code>, String> {
    let mut found: Vec<Code> = vec![];
    for frame in frames {
        let areas = if regions.is_empty() {
            vec![frame.document]
        } else {
            regions
                .iter()
                .filter_map(|r| r.intersection(frame.document))
                .collect()
        };
        for area in areas {
            if cancel.load(Ordering::Acquire) {
                return Ok(vec![]);
            }
            let sx = frame.size[0] as f64 / frame.document.width();
            let sy = frame.size[1] as f64 / frame.document.height();
            let x = ((area.min.x - frame.document.min.x) * sx).floor().max(0.) as usize;
            let y = ((area.min.y - frame.document.min.y) * sy).floor().max(0.) as usize;
            let right =
                (((area.max.x - frame.document.min.x) * sx).ceil() as usize).min(frame.size[0]);
            let bottom =
                (((area.max.y - frame.document.min.y) * sy).ceil() as usize).min(frame.size[1]);
            let size = [right - x, bottom - y];
            if size.contains(&0) {
                continue;
            }
            let length = size[0]
                .checked_mul(size[1])
                .ok_or("Scan area is too large.")?;
            // Gray + recognizer's u16 image plus conservative scratch accounting.
            let _memory = budget
                .try_reserve(
                    (length as u64)
                        .checked_mul(8)
                        .ok_or("Scan area is too large.")?,
                )
                .map_err(|_| "Not enough image memory. Drag around a smaller area to scan.")?;
            let mut gray = Vec::with_capacity(length);
            for row in y..bottom {
                if cancel.load(Ordering::Acquire) {
                    return Ok(vec![]);
                }
                let pixels = &frame.pixels.as_ref()
                    [(row * frame.size[0] + x) * 4..(row * frame.size[0] + right) * 4];
                for pixel in pixels.chunks_exact(4) {
                    gray.push(
                        ((u32::from(pixel[0]) * 77
                            + u32::from(pixel[1]) * 150
                            + u32::from(pixel[2]) * 29)
                            >> 8) as u8,
                    );
                }
            }
            let document = Rect::from_xywh(
                frame.document.min.x + x as f64 / sx,
                frame.document.min.y + y as f64 / sy,
                size[0] as f64 / sx,
                size[1] as f64 / sy,
            )
            .map_err(|_| "Invalid scan area.")?;
            for code in decode_gray_cancel(&gray, size, document, cancel) {
                add_code(&mut found, code);
            }
        }
    }
    Ok(found)
}

fn type_label(ui: &mut egui::Ui, kind: &str) -> egui::Response {
    ui.label(
        egui::RichText::new(kind)
            .size(egui::TextStyle::Body.resolve(ui.style()).size - 1.)
            .color(ui.visuals().weak_text_color()),
    )
}

fn result_button(ui: &mut egui::Ui, title: &str, width: f32, primary: bool) -> egui::Response {
    let icon_id = egui::Id::new(("qr-action-icon", title));
    let atoms = (
        egui::Atom::grow(),
        egui::Atom::custom(icon_id, egui::Vec2::splat(16.)),
        title,
        egui::Atom::grow(),
    );
    let mut button = egui::Button::new(atoms).min_size(egui::vec2(width, 34.));
    if primary {
        button = button.fill(egui::Color32::from_rgb(28, 158, 184));
    }
    let result = button.atom_ui(ui);
    if let Some(rect) = result.rect(icon_id) {
        crate::icons::paint(
            ui.painter(),
            rect,
            if primary {
                "Copy"
            } else if matches!(title, "Sent to Pantry" | "Sending to Pantry…") {
                "Send to Pantry"
            } else {
                title
            },
            ui.visuals().text_color(),
        );
        crate::test_geometry::record(ui.ctx(), &format!("{title} icon"), rect);
    }
    crate::test_geometry::record(ui.ctx(), title, result.response.rect);
    result.response
}

fn global_point(
    pos: egui::Pos2,
    document: Rect<GlobalLogical>,
    target: egui::Rect,
) -> cookie_cutter_core::Point<GlobalLogical> {
    cookie_cutter_core::Point::new(
        document.min.x + f64::from((pos.x - target.min.x) / target.width()) * document.width(),
        document.min.y + f64::from((pos.y - target.min.y) / target.height()) * document.height(),
    )
}
fn drag_rect(
    start: cookie_cutter_core::Point<GlobalLogical>,
    end: cookie_cutter_core::Point<GlobalLogical>,
) -> Option<Rect<GlobalLogical>> {
    Rect::from_xywh(
        start.x.min(end.x),
        start.y.min(end.y),
        (start.x - end.x).abs(),
        (start.y - end.y).abs(),
    )
    .ok()
}

fn badge_rect(
    bounds: egui::Rect,
    canvas: egui::Rect,
    toolbar: Option<egui::Rect>,
) -> Option<egui::Rect> {
    // A fitted panorama may be thinner than the marker. Constrain to the
    // output, and keep real interactive widgets clear of toolbar controls.
    if canvas.width() < 24. || canvas.height() < 24. {
        return None;
    }
    [
        bounds.left_top() + egui::vec2(4., 4.),
        bounds.right_top() + egui::vec2(-4., 4.),
        bounds.left_bottom() + egui::vec2(4., -4.),
        bounds.right_bottom() - egui::vec2(4., 4.),
    ]
    .into_iter()
    .map(|center| {
        egui::Rect::from_center_size(
            egui::pos2(
                center.x.clamp(canvas.left() + 12., canvas.right() - 12.),
                center.y.clamp(canvas.top() + 12., canvas.bottom() - 12.),
            ),
            egui::Vec2::splat(24.),
        )
    })
    .find(|rect| toolbar.is_none_or(|toolbar| !toolbar.intersects(*rect)))
}

fn popup_position(
    anchor: egui::Rect,
    size: egui::Vec2,
    available: egui::Rect,
    badges: &[egui::Rect],
) -> egui::Pos2 {
    let candidates = [
        egui::pos2(anchor.right() + 16., anchor.top()),
        egui::pos2(anchor.left() - size.x - 16., anchor.top()),
        egui::pos2(anchor.right() + 16., anchor.bottom() - size.y),
        egui::pos2(anchor.left() - size.x - 16., anchor.bottom() - size.y),
        egui::pos2(anchor.left(), anchor.bottom() + 16.),
        egui::pos2(anchor.left(), anchor.top() - size.y - 16.),
        egui::pos2(anchor.right() - size.x, anchor.top() - size.y - 16.),
        egui::pos2(anchor.right() - size.x, anchor.bottom() + 16.),
    ];
    candidates
        .into_iter()
        .map(|pos| {
            let pos = egui::pos2(
                pos.x.clamp(
                    available.left(),
                    (available.right() - size.x).max(available.left()),
                ),
                pos.y.clamp(
                    available.top(),
                    (available.bottom() - size.y).max(available.top()),
                ),
            );
            let rect = egui::Rect::from_min_size(pos, size);
            let overlap = rect.intersect(anchor);
            let covered = badges
                .iter()
                .filter(|badge| rect.intersects(**badge))
                .count();
            let area = overlap.width().max(0.) * overlap.height().max(0.);
            // Keep the selected QR visible first. Neighbor badges remain
            // clickable above the popup when the capture is densely packed.
            let score =
                if area > 0. { 1_000_000_000. + area } else { 0. } + covered as f32 * 1_000_000.;
            (pos, score)
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .expect("popup positions")
        .0
}

impl State {
    pub fn canvas(
        &mut self,
        ctx: &egui::Context,
        document: Rect<GlobalLogical>,
        target: egui::Rect,
        config: &cookie_cutter_core::config::QrToolConfig,
        shortcuts: &cookie_cutter_core::shortcuts::ShortcutBindings,
    ) {
        if !self.active {
            return;
        }
        for deadline in [&mut self.copied_until, &mut self.pantry_sent_until] {
            let Some(until) = *deadline else { continue };
            let now = Instant::now();
            if now >= until {
                *deadline = None;
                self.revision += 1;
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(until - now);
            }
        }
        if ctx.input(|i| i.pointer.primary_pressed())
            && let Some(pos) = ctx.pointer_interact_pos()
            && target.contains(pos)
            && crate::brush_cursor::on_canvas(ctx, pos)
        {
            self.drag = Some(global_point(pos, document, target));
        }
        if ctx.input(|i| i.pointer.primary_released())
            && let Some(start) = self.drag.take()
            && let Some(end) = ctx.pointer_interact_pos()
        {
            let global_end = global_point(end, document, target);
            let dx = (start.x - global_end.x) * f64::from(target.width()) / document.width();
            let dy = (start.y - global_end.y) * f64::from(target.height()) / document.height();
            if dx.hypot(dy) > 6. {
                self.area = drag_rect(start, global_end);
                if self.area.is_some() {
                    self.request_scan();
                }
            } else {
                self.selected = self
                    .codes
                    .iter()
                    .enumerate()
                    .filter(|(_, code)| code.bounds.intersection(document).is_some())
                    .filter(|(_, code)| {
                        crate::content::mapped_rect(code.bounds, document, target)
                            .expand(8.)
                            .contains(end)
                    })
                    .min_by(|(_, a), (_, b)| {
                        (a.bounds.width() * a.bounds.height())
                            .total_cmp(&(b.bounds.width() * b.bounds.height()))
                    })
                    .map(|(index, _)| index);
                self.copied_until = None;
                self.pantry_sent_until = None;
                self.status = None;
                self.revision += 1;
            }
        }
        let painter = ctx.layer_painter(egui::LayerId::background());
        let color = crate::content::outline_color(&config.color);
        for (index, code) in self.codes.iter().enumerate() {
            if code.bounds.intersection(document).is_none() {
                continue;
            }
            let bounds = crate::content::mapped_rect(code.bounds, document, target).expand(6.);
            let width: f32 = if self.selected == Some(index) { 2. } else { 1. };
            let length = 16_f32.min(bounds.width() / 3.);
            for (corner, dx, dy) in [
                (bounds.left_top(), 1., 1.),
                (bounds.right_top(), -1., 1.),
                (bounds.left_bottom(), 1., -1.),
                (bounds.right_bottom(), -1., -1.),
            ] {
                painter.add(egui::Shape::line(
                    vec![
                        corner + egui::vec2(length * dx, 0.),
                        corner,
                        corner + egui::vec2(0., length * dy),
                    ],
                    egui::Stroke::new(width, color),
                ));
            }
            crate::test_geometry::record(ctx, &format!("QR code {}", index + 1), bounds);
            let toolbar = ctx.memory(|m| m.area_rect(egui::Id::new("toolbar")));
            let Some(badge) = badge_rect(bounds, ctx.content_rect(), toolbar) else {
                continue;
            };
            egui::Area::new(egui::Id::new(("qr-marker", index)))
                .order(egui::Order::Foreground)
                .fixed_pos(badge.min)
                .movable(false)
                .fade_in(false)
                .show(ctx, |ui| {
                    let (rect, response) =
                        ui.allocate_exact_size(egui::Vec2::splat(24.), egui::Sense::click());
                    response.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::WidgetType::Button,
                            true,
                            format!("QR code {}", index + 1),
                        )
                    });
                    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
                    if response.clicked() {
                        self.selected = Some(index);
                        self.copied_until = None;
                        self.pantry_sent_until = None;
                        self.status = None;
                        self.revision += 1;
                    }
                    let selected = self.selected == Some(index);
                    ui.painter().circle_filled(
                        rect.center(),
                        12.,
                        if selected {
                            color
                        } else {
                            egui::Color32::from_rgb(35, 37, 38)
                        },
                    );
                    if !selected {
                        ui.painter().circle_stroke(
                            rect.center(),
                            12.,
                            egui::Stroke::new(1_f32, egui::Color32::WHITE),
                        );
                    }
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        (index + 1).to_string(),
                        egui::FontId::proportional(14.),
                        egui::Color32::WHITE,
                    );
                    crate::test_geometry::record(ctx, &format!("QR marker {}", index + 1), rect);
                });
        }
        if let Some(start) = self.drag
            && let Some(end) = ctx.pointer_interact_pos()
            && let Some(rect) = drag_rect(start, global_point(end, document, target))
        {
            painter.rect_stroke(
                crate::content::mapped_rect(rect, document, target).intersect(target),
                0,
                egui::Stroke::new(1.5_f32, color),
                egui::StrokeKind::Inside,
            );
        }
        let anchor = self
            .selected
            .and_then(|index| self.codes.get(index))
            .filter(|code| code.bounds.intersection(document).is_some())
            .map(|code| {
                let bounds = crate::content::mapped_rect(code.bounds, document, target);
                // Leave a quiet zone around the actual QR modules.
                bounds.expand(bounds.width() * 0.2)
            });
        // Status is local on every output; a decoded result stays beside its code.
        if anchor.is_some() || (self.selected.is_none() && self.status.is_some()) {
            let content = ctx.content_rect();
            let toolbar_bottom = ctx
                .memory(|m| m.area_rect(egui::Id::new("toolbar")))
                .map_or(120., |r| r.bottom() + 12.);
            let available = egui::Rect::from_min_max(
                egui::pos2(
                    content.left() + 12.,
                    toolbar_bottom.min(content.bottom() - 12.),
                ),
                content.right_bottom() - egui::vec2(12., 12.),
            );
            let width = 300_f32.min(available.width());
            let measured = ctx
                .memory(|m| m.area_rect(egui::Id::new("qr-result")))
                .map_or(230., |r| r.height());
            let badges: Vec<_> = self
                .codes
                .iter()
                .filter(|code| code.bounds.intersection(document).is_some())
                .filter_map(|code| {
                    badge_rect(
                        crate::content::mapped_rect(code.bounds, document, target).expand(6.),
                        content,
                        ctx.memory(|m| m.area_rect(egui::Id::new("toolbar"))),
                    )
                })
                .collect();
            let position = anchor.map_or(
                egui::pos2(available.center().x - width / 2., available.top()),
                |r| popup_position(r, egui::vec2(width, measured), available, &badges),
            );
            let popup = egui::Area::new("qr-result".into())
                // Markers stay above the result, even if space is too tight
                // to find a position which avoids every neighboring code.
                .order(egui::Order::Middle)
                .fixed_pos(position)
                .constrain_to(available)
                .movable(false)
                .fade_in(false)
                .show(ctx, |ui| {
                    crate::ribbon::style(ui);
                    egui::Frame::popup(ui.style())
                        .fill(egui::Color32::from_rgb(35, 37, 38))
                        .inner_margin(16)
                        .corner_radius(6)
                        .show(ui, |ui| {
                            ui.set_width(width - 32.);
                            let single_result = self.codes.len() == 1 && self.selected.is_some();
                            ui.horizontal(|ui| {
                                let heading = if single_result {
                                    let kind = self.codes[0].text.as_ref().map_or("QR code", |text| if web_link(text).is_some() { "Link" } else { "Text" });
                                    let response = type_label(ui, kind);
                                    crate::test_geometry::record(ctx,"QR type",response.rect);
                                    response
                                } else {
                                    let heading = ui.strong(self.selected.map_or_else(
                                    || "Scan QR".into(),
                                    |i| format!("Code {} of {}", i + 1, self.codes.len()),
                                    ));
                                    crate::test_geometry::record(ctx,"QR heading",heading.rect);
                                    heading
                                };
                                if let Some(index) = self.selected {
                                    crate::test_geometry::record(ctx, &format!("QR selected {}",index+1),heading.rect);
                                }
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let close = crate::icons::control(ui, "Dismiss QR result", true).on_hover_text("Dismiss QR result");
                                        if close.clicked() {
                                            self.selected = None;
                                            self.copied_until = None;
                                            self.pantry_sent_until = None;
                                            self.status = None;
                                            self.revision += 1;
                                        }
                                        if self.codes.len() > 1 {
                                            let index = self.selected.unwrap_or(0);
                                            for (forward, label, enabled) in [
                                                (
                                                    true,
                                                    "Next code",
                                                    index + 1 < self.codes.len(),
                                                ),
                                                (false, "Previous code", index > 0),
                                            ] {
                                                let button = crate::icons::control(ui, label, enabled)
                                                    .on_hover_text(crate::shortcuts::hint(
                                                        shortcuts,
                                                        if forward { cookie_cutter_core::shortcuts::ShortcutAction::QrNext } else { cookie_cutter_core::shortcuts::ShortcutAction::QrPrevious },
                                                        label,
                                                    ));
                                                if button.clicked() {
                                                    self.navigate(forward);
                                                }
                                            }
                                        }
                                    },
                                );
                            });
                            if !single_result { ui.add_space(8.); }
                            if let Some(code) = self.selected.and_then(|i| self.codes.get(i)) {
                                match &code.text {
                                    Ok(text) => {
                                        let link = web_link(text);
                                        if !single_result {
                                            let kind = type_label(ui, if link.is_some() { "Link" } else { "Text" });
                                            crate::test_geometry::record(ctx,"QR type",kind.rect);
                                        }
                                        egui::ScrollArea::vertical().max_height(112.).show(
                                            ui,
                                            |ui| {
                                                if let Some(url) = &link {
                                                    let response = ui.add(egui::Label::new(egui::RichText::new(text).color(ui.visuals().hyperlink_color).underline()).wrap().sense(egui::Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(url);
                                                    crate::test_geometry::record(ctx,"QR link",response.rect);
                                                    if response.clicked() {
                                                        self.open = Some(crate::qr_open::OpenLink::new(url.clone()));
                                                        self.revision += 1;
                                                    }
                                                } else {
                                                    ui.add(egui::Label::new(text).wrap().selectable(true));
                                                }
                                            },
                                        );
                                        ui.add_space(12.);
                                        ui.horizontal_wrapped(|ui| {
                                            let title = if link.is_some() {
                                                "Copy link"
                                            } else {
                                                "Copy text"
                                            };
                                            let button_width = if link.is_some() {
                                                (ui.available_width() - 6.) / 2.
                                            } else {
                                                ui.available_width()
                                            };
                                            let title = if self.copied_until.is_some() { "Copied" } else { title };
                                            let copy = result_button(ui, title, button_width, true);
                                            if copy.clicked() {
                                                ctx.copy_text(text.clone());
                                                self.copied_until = Some(Instant::now() + Duration::from_secs(3));
                                                ctx.request_repaint();
                                                self.revision += 1;
                                            }
                                            if let Some(link) = link {
                                                let open = result_button(
                                                    ui,
                                                    "Open link",
                                                    button_width,
                                                    false,
                                                );
                                                if open.clicked() {
                                                    self.open =
                                                        Some(crate::qr_open::OpenLink::new(link));
                                                    self.revision += 1;
                                                }
                                            }
                                        });
                                        if self.pantry_config.enable {
                                            ui.add_space(6.);
                                            let width = ui.available_width();
                                            let title = if self.pantry_transfer.is_some() {
                                                "Sending to Pantry…"
                                            } else if self.pantry_sent_until.is_some() {
                                                "Sent to Pantry"
                                            } else {
                                                "Send to Pantry"
                                            };
                                            let response = ui.add_enabled_ui(self.pantry_transfer.is_none(), |ui| {
                                                result_button(ui, title, width, false)
                                            }).inner;
                                            if response.clicked() {
                                                match cookie_cutter_daemon::pantry::Transfer::text(&self.pantry_config, text.clone()) {
                                                    Ok(transfer) => {
                                                        self.pantry_transfer = Some((code.clone(), transfer));
                                                        self.pantry_sent_until = None;
                                                        self.status = None;
                                                    }
                                                    Err(error) => self.status = Some(format!("Could not send to Pantry: {error}")),
                                                }
                                                self.revision += 1;
                                                ctx.request_repaint();
                                            }
                                        }
                                    }
                                    Err(error) => {
                                        ui.label(error);
                                    }
                                }
                            }
                            if let Some(status) = &self.status {
                                ui.label(status);
                            }

                        });
                });
            crate::test_geometry::record(ctx, "QR result", popup.response.rect);
            if (popup.response.rect.height() - measured).abs() > 0.5 {
                ctx.request_repaint();
            }
        }
        if self.pending() {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(text: &str, rotated: bool) -> (Vec<u8>, usize) {
        render_fixture(&qrcode::QrCode::new(text).unwrap(), rotated)
    }
    fn render_fixture(code: &qrcode::QrCode, rotated: bool) -> (Vec<u8>, usize) {
        let side = (code.width() + 8) * 6;
        let mut pixels = vec![255; side * side];
        for y in 0..code.width() {
            for x in 0..code.width() {
                if code[(x, y)] == qrcode::Color::Dark {
                    for j in 0..6 {
                        for i in 0..6 {
                            let (u, v) = ((x + 4) * 6 + i, (y + 4) * 6 + j);
                            let (u, v) = if rotated { (side - 1 - v, u) } else { (u, v) };
                            pixels[v * side + u] = 0;
                        }
                    }
                }
            }
        }
        (pixels, side)
    }
    #[test]
    fn activation_waits_for_a_drawn_region_without_reading_frames() {
        let mut state = State::default();
        state.activate();
        assert!(state.active);
        assert!(state.area.is_none());
        assert!(!state.pending());
        assert!(state.status.is_none());
        assert!(!state.service(
            || panic!("activation read source frames"),
            ImageMemoryBudget::new(1024)
        ));
    }

    #[test]
    fn cancelled_scan_results_cannot_appear_after_reactivation_without_selection() {
        let mut state = State::default();
        let area = Rect::from_xywh(0., 0., 100., 100.).unwrap();
        let (send, result) = mpsc::sync_channel(1);
        state.worker = Some(Worker {
            result,
            cancel: Arc::new(AtomicBool::new(false)),
            area,
        });
        state.activate();
        send.send(Ok(vec![Code {
            bounds: area,
            text: Ok("old code".into()),
        }]))
        .unwrap();
        state.service(
            || panic!("reactivation read frames"),
            ImageMemoryBudget::new(1024),
        );
        assert!(state.codes.is_empty());
        assert!(state.status.is_none());
        assert!(state.area.is_none());
    }

    #[test]
    fn real_rotated_qr_codes_map_to_negative_fractional_document_coordinates() {
        for rotated in [false, true] {
            let (pixels, side) = fixture("https://example.com/menu", rotated);
            let document =
                Rect::from_xywh(-640., 120., side as f64 / 1.25, side as f64 / 1.25).unwrap();
            let codes = decode_gray(&pixels, [side, side], document);
            assert_eq!(codes.len(), 1);
            assert_eq!(codes[0].text.as_deref(), Ok("https://example.com/menu"));
            assert!((codes[0].bounds.min.x - (-640. + 24. / 1.25)).abs() < 2.);
            assert!((codes[0].bounds.min.y - (120. + 24. / 1.25)).abs() < 2.);
        }
    }
    #[test]
    fn recognizes_multiple_codes_and_unicode_text_without_opening_it() {
        let (a, side) = fixture("Hello, QR! Привет", false);
        let (b, other) = fixture("https://example.com/menu", true);
        assert_eq!(side, other);
        let width = side * 2;
        let mut gray = vec![255; width * side];
        for y in 0..side {
            gray[y * width..y * width + side].copy_from_slice(&a[y * side..(y + 1) * side]);
            gray[y * width + side..(y + 1) * width].copy_from_slice(&b[y * side..(y + 1) * side]);
        }
        let codes = decode_gray(
            &gray,
            [width, side],
            Rect::from_xywh(0., 0., width as f64, side as f64).unwrap(),
        );
        assert_eq!(codes.len(), 2);
        assert!(
            codes
                .iter()
                .any(|c| c.text.as_deref() == Ok("Hello, QR! Привет"))
        );
        assert!(
            decode_gray(
                &vec![255; width * side],
                [width, side],
                Rect::from_xywh(0., 0., width as f64, side as f64).unwrap()
            )
            .is_empty()
        );
    }
    #[test]
    fn mirrored_qr_retries_the_library_decoder() {
        let (pixels, side) = fixture("https://express.adobe.com", false);
        let mut mirrored = pixels.clone();
        for y in 0..side {
            for x in 0..side {
                mirrored[y * side + x] = pixels[x * side + y];
            }
        }
        let codes = decode_gray(
            &mirrored,
            [side, side],
            Rect::from_xywh(0., 0., side as f64, side as f64).unwrap(),
        );
        assert_eq!(codes.len(), 1);
        assert_eq!(codes[0].text.as_deref(), Ok("https://express.adobe.com"));
    }

    #[test]
    fn finder_patterns_without_valid_data_do_not_become_results() {
        let (mut pixels, side) = fixture("https://example.com/menu", false);
        // Retain the finder/timing/format patterns but destroy the payload.
        let modules = side / 6 - 8;
        for y in 0..modules {
            for x in 0..modules {
                if x >= 9 && y >= 9 {
                    for v in 0..6 {
                        for u in 0..6 {
                            pixels[((y + 4) * 6 + v) * side + (x + 4) * 6 + u] = 255;
                        }
                    }
                }
            }
        }
        assert!(
            decode_gray(
                &pixels,
                [side, side],
                Rect::from_xywh(0., 0., side as f64, side as f64).unwrap()
            )
            .is_empty()
        );
    }

    #[test]
    fn crowded_codes_are_recovered_once_per_location() {
        let (tile, side) = fixture("https://express.adobe.com", false);
        let width = side * 4;
        let height = side * 3;
        let mut pixels = vec![255; width * height];
        for row in 0..3 {
            for col in 0..4 {
                for y in 0..side {
                    for x in 0..side {
                        let value = if (row + col) % 2 == 0 {
                            tile[x * side + y]
                        } else {
                            tile[y * side + x]
                        };
                        pixels[(row * side + y) * width + col * side + x] = value;
                    }
                }
            }
        }
        let codes = decode_gray(
            &pixels,
            [width, height],
            Rect::from_xywh(-500., 50., width as f64 / 1.25, height as f64 / 1.25).unwrap(),
        );
        assert_eq!(codes.len(), 12);
        assert!(
            codes
                .iter()
                .all(|c| c.text.as_deref() == Ok("https://express.adobe.com"))
        );
    }

    fn ui_frame(ctx: &egui::Context, state: &mut State, events: Vec<egui::Event>) {
        let target = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000., 720.));
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(target),
                events,
                ..Default::default()
            },
            |ctx| {
                crate::test_geometry::begin_pass(ctx);
                state.canvas(
                    ctx,
                    Rect::from_xywh(0., 0., 1000., 720.).unwrap(),
                    target,
                    &Default::default(),
                    &Default::default(),
                );
            },
        );
    }

    #[test]
    fn pantry_button_is_visible_only_for_enabled_decoded_results() {
        for enable in [false, true] {
            for text in [
                Ok("https://example.com".into()),
                Ok("a note".into()),
                Err("Unreadable code".into()),
            ] {
                let decoded = text.is_ok();
                let ctx = crate::ui_fonts::context();
                let mut state = State {
                    active: true,
                    pantry_config: cookie_cutter_core::config::PantryConfig {
                        enable,
                        ..Default::default()
                    },
                    selected: Some(0),
                    codes: vec![Code {
                        bounds: Rect::from_xywh(300., 300., 100., 100.).unwrap(),
                        text,
                    }],
                    ..Default::default()
                };
                for _ in 0..3 {
                    ui_frame(&ctx, &mut state, vec![]);
                }
                let geometry = ctx.data_mut(|data| {
                    data.get_temp::<std::collections::BTreeMap<String, [f32; 4]>>(egui::Id::new(
                        "test-geometry",
                    ))
                    .unwrap()
                });
                assert_eq!(geometry.contains_key("Send to Pantry"), enable && decoded);
                if let Some(button) = geometry.get("Send to Pantry") {
                    let popup = geometry["QR result"];
                    assert!(button[0] >= popup[0] && button[2] <= popup[2]);
                    assert!(button[1] >= popup[1] && button[3] <= popup[3]);
                }
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn pantry_button_sends_selected_qr_text_and_keeps_scanner_open() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let root =
            std::env::temp_dir().join(format!("cookie-cutter-qr-pantry-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let command = root.join("custom pantry");
        fs::write(&command, "#!/bin/sh\nprintf '%s\\0' \"$@\" > \"$0.args\"\n").unwrap();
        fs::set_permissions(&command, fs::Permissions::from_mode(0o700)).unwrap();
        let ctx = crate::ui_fonts::context();
        let text = "https://example.com/?a=1&b=2";
        let mut state = State {
            active: true,
            pantry_config: cookie_cutter_core::config::PantryConfig {
                enable: true,
                command: command.to_str().unwrap().into(),
                shelf: Some("work".into()),
            },
            selected: Some(1),
            codes: vec![
                Code {
                    bounds: Rect::from_xywh(100., 300., 100., 100.).unwrap(),
                    text: Ok("not selected".into()),
                },
                Code {
                    bounds: Rect::from_xywh(300., 300., 100., 100.).unwrap(),
                    text: Ok(text.into()),
                },
            ],
            ..Default::default()
        };
        for _ in 0..3 {
            ui_frame(&ctx, &mut state, vec![]);
        }
        let geometry = || {
            ctx.data_mut(|data| {
                data.get_temp::<std::collections::BTreeMap<String, [f32; 4]>>(egui::Id::new(
                    "test-geometry",
                ))
                .unwrap()
            })
        };
        let original = geometry();
        let rect = original["Send to Pantry"];
        let pos = egui::pos2((rect[0] + rect[2]) / 2., (rect[1] + rect[3]) / 2.);
        for pressed in [true, false] {
            ui_frame(
                &ctx,
                &mut state,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        assert!(state.pantry_transfer.is_some());
        let deadline = Instant::now() + Duration::from_secs(5);
        while state.pantry_transfer.is_some() {
            assert!(Instant::now() < deadline);
            state.service(|| Ok(vec![]), ImageMemoryBudget::new(1024));
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(state.status.is_none());
        let remaining = state
            .pantry_sent_until
            .unwrap()
            .saturating_duration_since(Instant::now());
        assert!(remaining > Duration::from_millis(2800) && remaining <= Duration::from_secs(3));
        ui_frame(&ctx, &mut state, vec![]);
        let sent = geometry();
        assert!(!sent.contains_key("Send to Pantry"));
        assert_eq!(sent["Sent to Pantry"], original["Send to Pantry"]);
        assert_eq!(sent["QR result"], original["QR result"]);
        state.pantry_sent_until = Some(Instant::now() - Duration::from_millis(1));
        ui_frame(&ctx, &mut state, vec![]);
        assert!(geometry().contains_key("Send to Pantry"));
        assert!(!geometry().contains_key("Sent to Pantry"));
        assert!(state.active && !state.opening());
        assert_eq!(state.selected, Some(1));
        assert_eq!(
            fs::read(root.join("custom pantry.args")).unwrap(),
            format!("--shelf=work\0add\0--background\0text\0--\0{text}\0").as_bytes()
        );
        // An in-flight send must not put success feedback on another QR result.
        state.pantry_transfer = Some((
            state.codes[1].clone(),
            cookie_cutter_daemon::pantry::Transfer::text(&state.pantry_config, text.into())
                .unwrap(),
        ));
        state.navigate(false);
        let deadline = Instant::now() + Duration::from_secs(5);
        while state.pantry_transfer.is_some() {
            assert!(Instant::now() < deadline);
            state.service(|| Ok(vec![]), ImageMemoryBudget::new(1024));
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(state.pantry_sent_until.is_none() && state.status.is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn result_button_centers_the_icon_and_text_together() {
        let ctx = crate::ui_fonts::context();
        for title in ["Send to Pantry", "Sent to Pantry", "Copy link", "Open link"] {
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let button = result_button(ui, title, 300., false);
                    let icon = ctx.data_mut(|data| {
                        data.get_temp::<std::collections::BTreeMap<String, [f32; 4]>>(
                            egui::Id::new("test-geometry"),
                        )
                        .unwrap()
                    })[&format!("{title} icon")];
                    let text_width = ui
                        .fonts_mut(|fonts| {
                            fonts.layout_no_wrap(
                                title.into(),
                                egui::TextStyle::Button.resolve(ui.style()),
                                ui.visuals().text_color(),
                            )
                        })
                        .size()
                        .x;
                    let content_center =
                        icon[0] + (16. + ui.spacing().icon_spacing + text_width) / 2.;
                    assert!(
                        (content_center - button.rect.center().x).abs() < 1.,
                        "{title}: icon {icon:?}, button {:?}",
                        button.rect
                    );
                });
            });
        }
    }

    #[test]
    fn scanner_markers_use_configured_color_and_opacity() {
        let ctx = crate::ui_fonts::context();
        let mut state = State {
            active: true,
            codes: vec![Code {
                bounds: Rect::from_xywh(300., 300., 100., 100.).unwrap(),
                text: Ok("scanner marker".into()),
            }],
            ..Default::default()
        };
        let config = cookie_cutter_core::config::QrToolConfig {
            color: cookie_cutter_core::config::HexColor("#12ab3480".into()),
        };
        let target = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000., 720.));
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(target),
                ..Default::default()
            },
            |ctx| {
                state.canvas(
                    ctx,
                    Rect::from_xywh(0., 0., 1000., 720.).unwrap(),
                    target,
                    &config,
                    &Default::default(),
                );
            },
        );
        let color = egui::Color32::from_rgba_unmultiplied(0x12, 0xab, 0x34, 0x80);
        assert_eq!(
            output
                .shapes
                .iter()
                .filter(|shape| matches!(&shape.shape, egui::Shape::Path(path)
                    if path.stroke.color == egui::epaint::ColorMode::Solid(color)))
                .count(),
            4
        );
    }

    #[test]
    fn qr_scan_requests_require_a_new_nonempty_drag() {
        let ctx = crate::ui_fonts::context();
        let mut state = State::default();
        state.activate();
        for end in [egui::pos2(100., 300.), egui::pos2(200., 400.)] {
            for (pos, pressed) in [(egui::pos2(100., 300.), true), (end, false)] {
                ui_frame(
                    &ctx,
                    &mut state,
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                );
            }
            assert_eq!(state.pending(), end.x > 100.);
        }
        let area = state.area.unwrap();
        assert!((area.min.x - 100.).abs() < 0.001 && (area.min.y - 300.).abs() < 0.001);
        assert!((area.width() - 100.).abs() < 0.001 && (area.height() - 100.).abs() < 0.001);
    }

    #[test]
    fn single_result_puts_type_and_value_at_the_top_without_a_count() {
        let ctx = crate::ui_fonts::context();
        let mut state = State {
            active: true,
            selected: Some(0),
            codes: vec![Code {
                bounds: Rect::from_xywh(300., 300., 100., 100.).unwrap(),
                text: Ok("https://example.com".into()),
            }],
            ..Default::default()
        };
        for _ in 0..3 {
            ui_frame(&ctx, &mut state, vec![]);
        }
        let geometry = ctx.data_mut(|d| {
            d.get_temp::<std::collections::BTreeMap<String, [f32; 4]>>(egui::Id::new(
                "test-geometry",
            ))
            .unwrap()
        });
        assert!(!geometry.contains_key("QR heading"));
        let top = geometry["QR result"][1];
        assert!(geometry["QR type"][1] - top < 32.);
        assert!(geometry["QR link"][1] - top < 64.);
        assert!(geometry.contains_key("Dismiss QR result"));
    }

    #[test]
    fn copy_feedback_replaces_the_button_then_expires_without_growing_the_popup() {
        let ctx = crate::ui_fonts::context();
        let mut state = State {
            active: true,
            selected: Some(0),
            codes: vec![Code {
                bounds: Rect::from_xywh(300., 300., 100., 100.).unwrap(),
                text: Ok("https://example.com".into()),
            }],
            ..Default::default()
        };
        let geometry = || {
            ctx.data_mut(|d| {
                d.get_temp::<std::collections::BTreeMap<String, [f32; 4]>>(egui::Id::new(
                    "test-geometry",
                ))
                .unwrap()
            })
        };
        for _ in 0..3 {
            ui_frame(&ctx, &mut state, vec![]);
        }
        let original = geometry();
        let r = original["Copy link"];
        let pos = egui::pos2((r[0] + r[2]) / 2., (r[1] + r[3]) / 2.);
        for pressed in [true, false] {
            ui_frame(
                &ctx,
                &mut state,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        let remaining = state
            .copied_until
            .unwrap()
            .saturating_duration_since(Instant::now());
        assert!(remaining > Duration::from_millis(2800) && remaining <= Duration::from_secs(3));
        ui_frame(&ctx, &mut state, vec![]);
        let copied = geometry();
        assert!(!copied.contains_key("Copy link"));
        assert_eq!(copied["Copied"], original["Copy link"]);
        assert_eq!(copied["QR result"], original["QR result"]);
        state.copied_until = Some(Instant::now() - Duration::from_millis(1));
        ui_frame(&ctx, &mut state, vec![]);
        let restored = geometry();
        assert!(restored.contains_key("Copy link"));
        assert!(!restored.contains_key("Copied"));
    }

    #[test]
    fn popup_controls_have_large_hit_targets_and_a_link() {
        let ctx = crate::ui_fonts::context();
        let mut state = State {
            active: true,
            selected: Some(0),
            codes: vec![
                Code {
                    bounds: Rect::from_xywh(300., 300., 100., 100.).unwrap(),
                    text: Ok("https://example.com".into()),
                },
                Code {
                    bounds: Rect::from_xywh(700., 300., 100., 100.).unwrap(),
                    text: Ok("plain text".into()),
                },
            ],
            ..Default::default()
        };
        for _ in 0..3 {
            ui_frame(&ctx, &mut state, vec![]);
        }
        let geometry = ctx.data_mut(|d| {
            d.get_temp::<std::collections::BTreeMap<String, [f32; 4]>>(egui::Id::new(
                "test-geometry",
            ))
            .unwrap()
        });
        for title in ["Next code", "Previous code", "Dismiss QR result"] {
            let r = geometry[title];
            assert!(r[2] - r[0] >= 32. && r[3] - r[1] >= 32., "{title}: {r:?}");
        }
        assert!(geometry.contains_key("QR link"));
        let ty = geometry["QR type"];
        assert!(ty[3] - ty[1] < 20.);
    }

    #[test]
    fn markers_on_thin_fitted_images_do_not_panic() {
        let ctx = crate::ui_fonts::context();
        let mut state = State {
            active: true,
            codes: vec![Code {
                bounds: Rect::from_xywh(100., 10., 100., 100.).unwrap(),
                text: Ok("thin image".into()),
            }],
            ..Default::default()
        };
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000., 720.));
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ctx| {
                state.canvas(
                    ctx,
                    Rect::from_xywh(0., 0., 10000., 120.).unwrap(),
                    egui::Rect::from_min_size(egui::pos2(0., 300.), egui::vec2(1000., 12.)),
                    &Default::default(),
                    &Default::default(),
                );
            },
        );
    }

    #[test]
    fn markers_do_not_steal_toolbar_clicks() {
        let ctx = crate::ui_fonts::context();
        let mut state = State {
            active: true,
            codes: vec![Code {
                bounds: Rect::from_xywh(70., 40., 100., 100.).unwrap(),
                text: Ok("behind toolbar".into()),
            }],
            ..Default::default()
        };
        let mut clicked = false;
        let mut frame = |events| {
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000., 720.));
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::Area::new("toolbar".into())
                        .fixed_pos(egui::pos2(50., 20.))
                        .show(ctx, |ui| {
                            let (_, response) = ui
                                .allocate_exact_size(egui::vec2(150., 150.), egui::Sense::click());
                            clicked |= response.clicked();
                        });
                    state.canvas(
                        ctx,
                        Rect::from_xywh(0., 0., 1000., 720.).unwrap(),
                        screen,
                        &Default::default(),
                        &Default::default(),
                    );
                },
            );
        };
        for _ in 0..3 {
            frame(vec![]);
        }
        let pos = egui::pos2(68., 38.);
        for pressed in [true, false] {
            frame(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
        }
        assert!(clicked, "a marker stole the toolbar click");
    }

    #[test]
    fn popup_uses_clear_space_above_a_code_in_a_dense_grid() {
        let anchor = egui::Rect::from_min_size(egui::pos2(500., 420.), egui::vec2(100., 100.));
        let size = egui::vec2(300., 240.);
        let available = egui::Rect::from_min_max(egui::pos2(12., 174.), egui::pos2(1268., 708.));
        let badges = [
            egui::pos2(650., 450.),
            egui::pos2(210., 450.),
            egui::pos2(660., 200.),
            egui::pos2(510., 430.),
        ]
        .map(|center| egui::Rect::from_center_size(center, egui::Vec2::splat(24.)));
        let popup =
            egui::Rect::from_min_size(popup_position(anchor, size, available, &badges), size);
        assert!(!popup.intersects(anchor));
        assert!(
            badges.iter().all(|badge| !popup.intersects(*badge)),
            "popup covers a marker despite clear space above"
        );
    }

    #[test]
    fn popup_keeps_selected_code_visible_when_neighbors_are_crowded() {
        let anchor = egui::Rect::from_min_size(egui::pos2(500., 420.), egui::vec2(100., 100.));
        let size = egui::vec2(300., 240.);
        let available = egui::Rect::from_min_max(egui::pos2(12., 174.), egui::pos2(1268., 708.));
        let badges = [
            egui::pos2(620., 430.),
            egui::pos2(210., 430.),
            egui::pos2(520., 200.),
        ]
        .map(|center| egui::Rect::from_center_size(center, egui::Vec2::splat(24.)));
        let pos = popup_position(anchor, size, available, &badges);
        assert!(
            !egui::Rect::from_min_size(pos, size).intersects(anchor),
            "popup covers its own code"
        );
    }

    #[test]
    fn popup_avoids_neighbor_badges_and_stays_below_the_toolbar() {
        let ctx = crate::ui_fonts::context();
        let mut state = State {
            active: true,
            selected: Some(0),
            codes: vec![
                Code {
                    bounds: Rect::from_xywh(300., 300., 100., 100.).unwrap(),
                    text: Ok("first".into()),
                },
                Code {
                    bounds: Rect::from_xywh(460., 310., 100., 100.).unwrap(),
                    text: Ok("second".into()),
                },
            ],
            ..Default::default()
        };
        for _ in 0..3 {
            ui_frame(&ctx, &mut state, vec![]);
        }
        let popup = ctx
            .memory(|m| m.area_rect(egui::Id::new("qr-result")))
            .unwrap();
        assert!(
            !popup.contains(egui::pos2(458., 308.)),
            "popup covers the next marker: {popup:?}"
        );
        assert!(popup.top() >= 120. && popup.bottom() <= 720., "{popup:?}");
    }

    #[test]
    fn full_visible_badges_are_clickable_even_beside_a_result_popup() {
        for (index, pos) in [(0, egui::pos2(288., 298.)), (1, egui::pos2(450., 308.))] {
            let ctx = crate::ui_fonts::context();
            let mut state = State {
                active: true,
                selected: Some(0),
                codes: vec![
                    Code {
                        bounds: Rect::from_xywh(300., 300., 100., 100.).unwrap(),
                        text: Ok("first".into()),
                    },
                    Code {
                        bounds: Rect::from_xywh(460., 310., 100., 100.).unwrap(),
                        text: Ok("second".into()),
                    },
                ],
                ..Default::default()
            };
            for _ in 0..3 {
                ui_frame(&ctx, &mut state, vec![]);
            }
            for pressed in [true, false] {
                ui_frame(
                    &ctx,
                    &mut state,
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                );
            }
            assert_eq!(state.selected, Some(index), "badge {index} at {pos:?}");
            assert!(state.area.is_none());
        }
    }

    fn captured_fixture(bytes: &[u8]) -> (Vec<u8>, [usize; 2]) {
        let mut lines = bytes.splitn(4, |b| *b == b'\n');
        assert_eq!(lines.next().unwrap(), b"P5");
        let dimensions: Vec<usize> = std::str::from_utf8(lines.next().unwrap())
            .unwrap()
            .split_whitespace()
            .map(|v| v.parse().unwrap())
            .collect();
        assert_eq!(lines.next().unwrap(), b"255");
        let pixels = lines.next().unwrap().to_vec();
        assert_eq!(pixels.len(), dimensions[0] * dimensions[1]);
        (pixels, [dimensions[0], dimensions[1]])
    }

    #[test]
    fn reads_small_annotated_dense_and_boundary_artwork_captures() {
        for (name, bytes, prefix) in [
            (
                "small",
                include_bytes!("../tests/fixtures/qr/small.pgm").as_slice(),
                "https://www.the-qrcode-generator.com/",
            ),
            (
                "annotated",
                include_bytes!("../tests/fixtures/qr/annotated.pgm").as_slice(),
                "https://www.stripe.com",
            ),
            (
                "dense",
                include_bytes!("../tests/fixtures/qr/dense.pgm").as_slice(),
                "Version 25 QR Code, up to 1853 characters at L level.",
            ),
            (
                "border",
                include_bytes!("../tests/fixtures/qr/border.pgm").as_slice(),
                "https://www.facebook.com/qr/831509950292951",
            ),
            (
                "label",
                include_bytes!("../tests/fixtures/qr/label.pgm").as_slice(),
                "Lorem ipsum dolor sit amet\nLorem ipsum dolor sit amet\nLorem ipsum dolor sit amet",
            ),
        ] {
            let (gray, size) = captured_fixture(bytes);
            let codes = decode_gray(
                &gray,
                size,
                Rect::from_xywh(0., 0., size[0] as f64, size[1] as f64).unwrap(),
            );
            assert_eq!(codes.len(), 1, "{name}: {codes:?}");
            assert!(
                codes[0]
                    .text
                    .as_deref()
                    .is_ok_and(|text| text.starts_with(prefix)),
                "{name}: {codes:?}"
            );
        }
    }

    #[test]
    fn reads_edge_to_edge_lightburn_capture_at_original_coordinates() {
        let (gray, size) = captured_fixture(include_bytes!("../tests/fixtures/qr/dark-border.pgm"));
        let document =
            Rect::from_xywh(-800., 20., size[0] as f64 / 1.5, size[1] as f64 / 1.5).unwrap();
        let codes = decode_gray(&gray, size, document);
        assert_eq!(codes.len(), 1, "{codes:?}");
        assert_eq!(
            codes[0].text.as_deref(),
            Ok("https://lightburnsoftware.com/collections/merchandise/products/swag-pack")
        );
        assert!((codes[0].bounds.min.x - (document.min.x + 5. / 1.5)).abs() < 3.);
        assert!((codes[0].bounds.min.y - (document.min.y + 13. / 1.5)).abs() < 3.);
        assert!((codes[0].bounds.max.x - (document.min.x + 244. / 1.5)).abs() < 3.);
        assert!((codes[0].bounds.max.y - (document.min.y + 256. / 1.5)).abs() < 3.);
    }

    #[test]
    fn dark_threshold_recovers_capture_codes_once_without_requiring_original_finders() {
        let (code, size) = captured_fixture(include_bytes!("../tests/fixtures/qr/dark-border.pgm"));
        let mut gray = vec![40; 1024 * 768];
        for y in 0..size[1] {
            gray[(231 + y) * 1024 + 385..(231 + y) * 1024 + 385 + size[0]]
                .copy_from_slice(&code[y * size[0]..(y + 1) * size[0]]);
        }
        let codes = decode_gray(
            &gray,
            [1024, 768],
            Rect::from_xywh(-1024., 0., 1024., 768.).unwrap(),
        );
        assert_eq!(codes.len(), 1, "{codes:?}");
        assert_eq!(
            codes[0].text.as_deref(),
            Ok("https://lightburnsoftware.com/collections/merchandise/products/swag-pack")
        );
        assert!((codes[0].bounds.min.x - (-1024. + 385. + 5.)).abs() < 4.);
        assert!((codes[0].bounds.min.y - (231. + 13.)).abs() < 4.);
    }

    #[test]
    fn successful_text_replaces_an_error_at_the_same_location() {
        let bounds = Rect::from_xywh(0., 0., 50., 50.).unwrap();
        let mut codes = vec![Code {
            bounds,
            text: Err("unsupported encoding".into()),
        }];
        add_code(
            &mut codes,
            Code {
                bounds,
                text: Ok("readable".into()),
            },
        );
        assert_eq!(codes.len(), 1);
        assert_eq!(codes[0].text.as_deref(), Ok("readable"));
    }

    #[test]
    fn cancellation_before_recognition_does_not_start_either_library() {
        let (gray, side) = fixture("https://example.com", false);
        assert!(
            decode_gray_cancel(
                &gray,
                [side, side],
                Rect::from_xywh(0., 0., side as f64, side as f64).unwrap(),
                &AtomicBool::new(true)
            )
            .is_empty()
        );
    }

    #[test]
    fn robust_detection_does_not_silently_drop_invalid_eci_segments() {
        for prefix in [b"".as_slice(), b"https://example.com/path".as_slice()] {
            let mut bits = qrcode::bits::Bits::new(qrcode::Version::Normal(4));
            if !prefix.is_empty() {
                bits.push_eci_designator(3).unwrap();
                bits.push_byte_data(prefix).unwrap();
            }
            bits.push_eci_designator(26).unwrap();
            bits.push_byte_data(&[0xff]).unwrap();
            bits.push_terminator(qrcode::EcLevel::M).unwrap();
            let qr = qrcode::QrCode::with_bits(bits, qrcode::EcLevel::M).unwrap();
            let (gray, side) = render_fixture(&qr, false);
            let mut codes = Vec::new();
            decode_robust(
                &gray,
                [side, side],
                Rect::from_xywh(0., 0., side as f64, side as f64).unwrap(),
                &mut codes,
                &AtomicBool::new(false),
            );
            assert_eq!(codes.len(), 1);
            assert!(
                codes[0].text.is_err(),
                "truncated payload accepted: {:?}",
                codes[0].text
            );
        }
    }

    #[test]
    fn two_decoders_do_not_create_two_markers_for_the_same_code() {
        let mut codes = vec![];
        for (x, text) in [
            (0., "first decoder"),
            (0.5, "different text interpretation"),
            (100., "first decoder"),
        ] {
            add_code(
                &mut codes,
                Code {
                    bounds: Rect::from_xywh(x, 0., 50., 50.).unwrap(),
                    text: Ok(text.into()),
                },
            );
        }
        assert_eq!(codes.len(), 2);
        assert_eq!(codes[0].text.as_deref(), Ok("first decoder"));
    }

    #[test]
    fn decorative_or_unreadable_captures_do_not_create_false_results() {
        for bytes in [
            include_bytes!("../tests/fixtures/qr/illustration.pgm").as_slice(),
            include_bytes!("../tests/fixtures/qr/icon.pgm").as_slice(),
        ] {
            let (gray, size) = captured_fixture(bytes);
            assert!(
                decode_gray(
                    &gray,
                    size,
                    Rect::from_xywh(0., 0., size[0] as f64, size[1] as f64).unwrap()
                )
                .is_empty()
            );
        }
    }

    #[test]
    fn only_valid_web_links_offer_open() {
        assert_eq!(
            web_link("https://example.com/menu"),
            Some("https://example.com/menu".into())
        );
        for text in [
            "hello",
            "javascript:alert(1)",
            "file:///tmp/a",
            "mailto:a@b.com",
            "https://",
            "https://exa mple.com",
            "https://example.com\nfoo",
        ] {
            assert_eq!(web_link(text), None, "{text}");
        }
    }
    #[test]
    fn qr_text_encodings_are_decoded_without_lossy_replacement() {
        for (payload, eci, kind, expected) in [
            (
                vec![0x63, 0x61, 0x66, 0xe9],
                Some(quircs::Eci::Iso8859_1),
                None,
                "café",
            ),
            (
                vec![0x93, 0xfa, 0x96, 0x7b],
                None,
                Some(quircs::DataType::Kanji),
                "日本",
            ),
        ] {
            assert_eq!(
                decode_text(quircs::Data {
                    payload,
                    eci,
                    data_type: kind,
                    ..Default::default()
                })
                .unwrap(),
                expected
            );
        }
        assert!(
            decode_text(quircs::Data {
                payload: vec![0xff],
                eci: Some(quircs::Eci::Utf8),
                ..Default::default()
            })
            .is_err()
        );
        assert!(
            decode_text(quircs::Data {
                payload: vec![0, 1, 2],
                ..Default::default()
            })
            .is_err()
        );
    }
    fn source_frame(text: &str) -> (Frame, ImageMemoryBudget) {
        let (gray, side) = fixture(text, false);
        let pixels: Vec<u8> = gray.iter().flat_map(|v| [*v, *v, *v, 255]).collect();
        let budget = ImageMemoryBudget::new((side * side * 16) as u64);
        let memory = budget.try_reserve(pixels.len() as u64).unwrap();
        #[cfg(windows)]
        let pixels = SharedPixels::from_vec(pixels).unwrap();
        #[cfg(unix)]
        let length = pixels.len();
        #[cfg(unix)]
        let pixels = SharedPixels::from_fd(
            cookie_cutter_shared_memory::seal_pixels(&pixels).unwrap(),
            length,
            length,
        )
        .unwrap();
        (
            Frame {
                size: [side, side],
                document: Rect::from_xywh(-100., 50., side as f64 / 1.25, side as f64 / 1.25)
                    .unwrap(),
                pixels,
                _memory: memory,
            },
            budget,
        )
    }
    #[test]
    fn scope_crops_original_pixels_deduplicates_overlapping_regions_and_releases_memory() {
        let (frame, budget) = source_frame("https://example.com/menu");
        let area = frame.document;
        let before = frame.pixels.as_ref().to_vec();
        let results = scan(
            vec![frame],
            &[area, area],
            budget.clone(),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].text.as_deref(), Ok("https://example.com/menu"));
        assert!(results[0].bounds.min.x < 0.);
        assert_eq!(budget.in_use(), 0);
        let (frame, budget) = source_frame("https://example.com/menu");
        assert_eq!(frame.pixels.as_ref(), before);
        let empty = Rect::from_xywh(-100., 50., 10., 10.).unwrap();
        assert!(
            scan(
                vec![frame],
                &[empty],
                budget.clone(),
                &AtomicBool::new(false)
            )
            .unwrap()
            .is_empty()
        );
        assert_eq!(budget.in_use(), 0);
    }
    #[test]
    fn cancellation_and_memory_limits_do_not_retain_source_leases() {
        let (frame, budget) = source_frame("https://example.com/menu");
        assert!(
            scan(vec![frame], &[], budget.clone(), &AtomicBool::new(true))
                .unwrap()
                .is_empty()
        );
        assert_eq!(budget.in_use(), 0);
        let (frame, budget) = source_frame("https://example.com/menu");
        assert!(
            scan(
                vec![frame],
                &[],
                ImageMemoryBudget::new(1),
                &AtomicBool::new(false)
            )
            .is_err()
        );
        assert_eq!(budget.in_use(), 0);
    }
}
