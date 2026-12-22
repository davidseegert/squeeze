//! Squeeze — a native Rust + GPUI image compression studio for macOS.
//!
//! Dark creative-studio layout: a large canvas for the selected image (Original,
//! Split-wipe or Compressed view), a filmstrip of imported images along the bottom,
//! and a properties panel with the compression settings on the right.
//! Codec and geometry logic live in the `squeeze-codec` workspace member.


use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_channel::{Receiver, Sender, unbounded};
use gpui::{
    App, Bounds, ClickEvent, Context, CursorStyle, Div, Entity, ExternalPaths, FocusHandle,
    FontWeight, Image, ImageFormat, KeyDownEvent, KeyUpEvent, MouseButton, MouseDownEvent,
    ObjectFit, ScrollHandle, SharedString, Stateful, Subscription, TitlebarOptions, Window,
    WindowBounds, WindowOptions, canvas, div, img, point, prelude::*, px, relative, rgb, size,
};
use gpui_platform::application;
use squeeze_codec::{
    AvifSubsample, EncodedResult, FitMode, Format, JpegSubsample, Mode, ResizeMode,
    Settings, SourceImage, format_bytes, format_delta, hex_color, output_filename, unique_zip_name,
};

use crate::number_field::{NumberField, NumberFieldEvent};
use crate::theme::*;

const MAX_INPUT_DIM: u32 = 16000;

/* ───────────────────────────── application events ───────────────────────────── */

enum AppEvent {
    SourceLoaded {
        id: u64,
        result: Result<SourceImage, String>,
    },
    BatchItem {
        generation: u64,
        id: u64,
        result: Result<EncodedResult, String>,
        done: usize,
    },
    BatchDone {
        generation: u64,
    },
    Compare {
        token: u64,
        finished: bool,
        formats: Vec<Format>,
        totals: Vec<(Format, u64)>,
        errors: Vec<(Format, String)>,
        done: usize,
        total: usize,
        item_count: usize,
        before: u64,
        mode: Mode,
        snapshot: Settings,
    },
    PreviewLoaded {
        key: PreviewKey,
        result: Result<(Vec<u8>, u32, u32), String>,
    },
    ZipDone {
        result: Result<(String, usize), String>,
    },
    SaveDone {
        result: Result<(usize, usize), String>,
    },
    CopyReady {
        /// Decoded pixels of the compressed result as RGBA, plus dimensions.
        result: Result<(Vec<u8>, u32, u32), String>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PreviewKey {
    item_id: u64,
    original: bool,
    /// 0 for the source image; the item's result version for compressed output.
    version: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToastTone {
    Info,
    Warn,
    Error,
}

#[derive(Clone, Debug)]
enum LoadState {
    Loading,
    Ready,
    Failed(String),
}

struct QueueItem {
    id: u64,
    name: String,
    origin: Option<PathBuf>,
    load: LoadState,
    source: Option<SourceImage>,
    thumb: Option<Arc<Image>>,
    pending: bool,
    stale: bool,
    result: Option<EncodedResult>,
    result_error: Option<String>,
    /// Bumped whenever a new result is stored; keys the decoded preview cache.
    result_version: u64,
}

#[derive(Clone, Debug, Default)]
struct Validation {
    valid: bool,
    message: Option<String>,
    percent_invalid: bool,
    width_invalid: bool,
    height_invalid: bool,
}

#[derive(Clone, Debug, Default)]
struct BatchState {
    active: bool,
    total: usize,
    done: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompareStatus {
    Idle,
    Running,
    Done,
}

#[derive(Clone)]
struct CompareState {
    status: CompareStatus,
    token: u64,
    mode: Mode,
    formats: Vec<Format>,
    totals: HashMap<Format, u64>,
    errors: HashMap<Format, String>,
    done: usize,
    total: usize,
    item_count: usize,
    before: u64,
    snapshot: Option<Settings>,
}

impl Default for CompareState {
    fn default() -> Self {
        Self {
            status: CompareStatus::Idle,
            token: 0,
            mode: Mode::Lossy,
            formats: Vec::new(),
            totals: HashMap::new(),
            errors: HashMap::new(),
            done: 0,
            total: 0,
            item_count: 0,
            before: 0,
            snapshot: None,
        }
    }
}

/// Which image(s) the canvas shows: original only, compressed only, or a movable split.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CanvasView {
    Original,
    Split,
    Compressed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ZoomMode {
    Fit,
    Actual,
}

struct PreviewImage {
    image: Arc<Image>,
}

/// Persistent workspace canvas: the selected filmstrip item, its view mode, zoom/pan,
/// split divider position and decoded preview cache.
struct CanvasState {
    active_id: u64,
    view: CanvasView,
    zoom_mode: ZoomMode,
    zoom: f32,
    hold_original: bool,
    /// Divider position across the image box (0 = all compressed, 1 = all original... left of divider is original).
    split_ratio: f32,
    split_dragging: bool,
    errors: HashMap<PreviewKey, String>,
    cache: HashMap<PreviewKey, PreviewImage>,
    loading: HashSet<PreviewKey>,
    scroll: ScrollHandle,
    dragging: Option<(gpui::Point<gpui::Pixels>, gpui::Point<gpui::Pixels>)>,
    /// Recentre the scroll position once the current image is on screen.
    pending_center: bool,
}

impl CanvasState {
    fn new() -> Self {
        Self {
            active_id: 0,
            view: CanvasView::Compressed,
            zoom_mode: ZoomMode::Actual,
            zoom: 1.0,
            hold_original: false,
            split_ratio: 0.5,
            split_dragging: false,
            errors: HashMap::new(),
            cache: HashMap::new(),
            loading: HashSet::new(),
            scroll: ScrollHandle::new(),
            dragging: None,
            pending_center: false,
        }
    }
}

/// The quality sliders (each has a real slider track and a linked numeric field).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QualityKind {
    WebP,
    WebpAlpha,
    Jpeg,
    Avif,
    Jxl,
}

impl QualityKind {
    const ALL: [QualityKind; 5] = [
        QualityKind::WebP,
        QualityKind::WebpAlpha,
        QualityKind::Jpeg,
        QualityKind::Avif,
        QualityKind::Jxl,
    ];

    fn index(self) -> usize {
        match self {
            QualityKind::WebP => 0,
            QualityKind::WebpAlpha => 1,
            QualityKind::Jpeg => 2,
            QualityKind::Avif => 3,
            QualityKind::Jxl => 4,
        }
    }

    fn range(self) -> (i32, i32) {
        match self {
            QualityKind::WebpAlpha => (0, 100),
            _ => (1, 100),
        }
    }

    fn value(self, settings: &Settings) -> i32 {
        match self {
            QualityKind::WebP => settings.webp_quality as i32,
            QualityKind::WebpAlpha => settings.webp_alpha_quality as i32,
            QualityKind::Jpeg => settings.jpeg_quality as i32,
            QualityKind::Avif => settings.avif_quality as i32,
            QualityKind::Jxl => settings.jxl_quality as i32,
        }
    }

    fn set(self, settings: &mut Settings, value: i32) {
        let (min, max) = self.range();
        let value = value.clamp(min, max) as u8;
        match self {
            QualityKind::WebP => settings.webp_quality = value,
            QualityKind::WebpAlpha => settings.webp_alpha_quality = value,
            QualityKind::Jpeg => settings.jpeg_quality = value,
            QualityKind::Avif => settings.avif_quality = value,
            QualityKind::Jxl => settings.jxl_quality = value,
        }
    }

}

struct FileWrite {
    target: PathBuf,
    bytes: Arc<Vec<u8>>,
}

struct SavePlan {
    writes: Vec<FileWrite>,
    collisions: Vec<PathBuf>,
    skipped: usize,
}

struct OverwritePrompt {
    plan: SavePlan,
}

struct Toast {
    message: String,
    tone: ToastTone,
    id: u64,
}

/* ───────────────────────────── app ───────────────────────────── */

pub struct SqueezeApp {
    settings: Settings,
    items: Vec<QueueItem>,
    next_id: u64,
    generation: u64,
    cancel: Arc<AtomicU64>,
    dirty: bool,
    validation: Validation,
    batch: BatchState,
    compare: CompareState,
    compare_cancel: Arc<AtomicU64>,
    canvas: CanvasState,
    /// Last laid-out bounds of the canvas stage (for Fit and centred scroll).
    stage_bounds: Rc<Cell<Option<Bounds<gpui::Pixels>>>>,
    /// Last laid-out bounds of the on-screen image box (for dragging the split divider).
    image_bounds: Rc<Cell<Option<Bounds<gpui::Pixels>>>>,
    overwrite_prompt: Option<OverwritePrompt>,
    guide_open: bool,
    zip_busy: bool,
    saving: bool,
    copy_busy: bool,
    toast: Option<Toast>,
    next_toast_id: u64,
    root_focus: FocusHandle,
    percent_field: Entity<NumberField>,
    width_field: Entity<NumberField>,
    height_field: Entity<NumberField>,
    /// Linked numeric fields for the quality sliders, indexed by `QualityKind::index()`.
    quality_fields: [Entity<NumberField>; 5],
    /// Last laid-out bounds of each slider's inner track, for pointer→value mapping.
    quality_bounds: [Rc<Cell<Option<Bounds<gpui::Pixels>>>>; 5],
    quality_drag: Option<QualityKind>,
    show_webp_alpha: bool,
    events_tx: Sender<AppEvent>,
    _subscriptions: Vec<Subscription>,
    rail_scroll: ScrollHandle,
    guide_scroll: ScrollHandle,
}

impl SqueezeApp {
    pub fn new(window: &mut Window, open_paths: Receiver<Vec<PathBuf>>, cx: &mut Context<Self>) -> Self {
        let root_focus = cx.focus_handle();
        window.focus(&root_focus, cx);

        let percent_field = cx.new(|cx| NumberField::new("50", true, 6, root_focus.clone(), window, cx));
        let width_field = cx.new(|cx| NumberField::new("Auto", false, 5, root_focus.clone(), window, cx));
        let height_field = cx.new(|cx| NumberField::new("Auto", false, 5, root_focus.clone(), window, cx));
        percent_field.update(cx, |f, cx| f.set_value("50", cx));

        let defaults = Settings::default();
        let new_quality_field = |window: &mut Window, cx: &mut Context<SqueezeApp>, value: i32| {
            let field = cx.new(|cx| NumberField::new("0", false, 3, root_focus.clone(), window, cx));
            field.update(cx, |f, cx| {
                f.set_compact(true, cx);
                f.set_value(value.to_string(), cx);
            });
            field
        };
        let webp_quality_field = new_quality_field(window, cx, QualityKind::WebP.value(&defaults));
        let webp_alpha_quality_field = new_quality_field(window, cx, QualityKind::WebpAlpha.value(&defaults));
        let jpeg_quality_field = new_quality_field(window, cx, QualityKind::Jpeg.value(&defaults));
        let avif_quality_field = new_quality_field(window, cx, QualityKind::Avif.value(&defaults));
        let jxl_quality_field = new_quality_field(window, cx, QualityKind::Jxl.value(&defaults));
        let quality_fields = [
            webp_quality_field,
            webp_alpha_quality_field,
            jpeg_quality_field,
            avif_quality_field,
            jxl_quality_field,
        ];
        let quality_bounds: [Rc<Cell<Option<Bounds<gpui::Pixels>>>>; 5] = std::array::from_fn(|_| Rc::new(Cell::new(None)));

        let (tx, rx) = unbounded::<AppEvent>();
        cx.spawn(async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                if this.update(cx, |app, cx| app.handle_event(event, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        // Files opened via macOS "Open With" (or dropped on the dock icon) arrive
        // as Apple Events, not argv. Queue them until the app is ready, then add.
        cx.spawn(async move |this, cx| {
            while let Ok(paths) = open_paths.recv().await {
                if this.update(cx, |app, cx| app.add_paths(paths, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe(&percent_field, |this, field, event: &NumberFieldEvent, cx| {
            if matches!(event, NumberFieldEvent::Changed) {
                let value = field.read(cx).value().to_string();
                this.on_resize_field_changed(FieldKind::Percent, value, cx);
            }
        }));
        subscriptions.push(cx.subscribe(&width_field, |this, field, event: &NumberFieldEvent, cx| {
            if matches!(event, NumberFieldEvent::Changed) {
                let value = field.read(cx).value().to_string();
                this.on_resize_field_changed(FieldKind::Width, value, cx);
            }
        }));
        subscriptions.push(cx.subscribe(&height_field, |this, field, event: &NumberFieldEvent, cx| {
            if matches!(event, NumberFieldEvent::Changed) {
                let value = field.read(cx).value().to_string();
                this.on_resize_field_changed(FieldKind::Height, value, cx);
            }
        }));
        for (idx, kind) in QualityKind::ALL.iter().enumerate() {
            let kind = *kind;
            subscriptions.push(cx.subscribe(&quality_fields[idx], move |this, field, event: &NumberFieldEvent, cx| {
                this.on_quality_field_event(kind, &field, event, cx);
            }));
        }

        Self {
            settings: Settings::default(),
            items: Vec::new(),
            next_id: 1,
            generation: 1,
            cancel: Arc::new(AtomicU64::new(1)),
            dirty: false,
            validation: Validation { valid: true, ..Default::default() },
            batch: BatchState::default(),
            compare: CompareState::default(),
            compare_cancel: Arc::new(AtomicU64::new(0)),
            canvas: CanvasState::new(),
            stage_bounds: Rc::new(Cell::new(None)),
            image_bounds: Rc::new(Cell::new(None)),
            overwrite_prompt: None,
            guide_open: false,
            zip_busy: false,
            saving: false,
            copy_busy: false,
            toast: None,
            next_toast_id: 1,
            root_focus,
            percent_field,
            width_field,
            height_field,
            quality_fields,
            quality_bounds,
            quality_drag: None,
            show_webp_alpha: false,
            events_tx: tx,
            _subscriptions: subscriptions,
            rail_scroll: ScrollHandle::new(),
            guide_scroll: ScrollHandle::new(),
        }
    }

    /* ───────────────────────────── toasts & small helpers ───────────────────────────── */

    fn toast(&mut self, message: impl Into<String>, tone: ToastTone, cx: &mut Context<Self>) {
        let id = self.next_toast_id;
        self.next_toast_id += 1;
        self.toast = Some(Toast { message: message.into(), tone, id });
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(4200)).await;
            let _ = this.update(cx, |app, cx| {
                if app.toast.as_ref().is_some_and(|t| t.id == id) {
                    app.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn focus_root(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_focused_quality(window, cx);
        window.focus(&self.root_focus, cx);
    }

    fn item_idx(&self, id: u64) -> Option<usize> {
        self.items.iter().position(|i| i.id == id)
    }

    fn has_loading(&self) -> bool {
        self.items.iter().any(|i| matches!(i.load, LoadState::Loading))
    }

    fn ready_count(&self) -> usize {
        self.items.iter().filter(|i| matches!(i.load, LoadState::Ready)).count()
    }

    fn alpha_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| matches!(i.load, LoadState::Ready) && i.source.as_ref().is_some_and(|s| s.has_alpha))
            .count()
    }

    fn can_download_all(&self) -> bool {
        self.validation.valid
            && !self.dirty
            && !self.batch.active
            && !self.has_loading()
            && self.items.iter().filter(|i| i.result.is_some() && i.result_error.is_none()).count() > 0
    }

    fn can_compare(&self) -> bool {
        self.validation.valid
            && !self.dirty
            && !self.batch.active
            && !self.has_loading()
            && self.compare.status != CompareStatus::Running
            && self.items.iter().filter(|i| i.result.is_some() && i.result_error.is_none()).count() > 0
    }

    fn can_use_save_all(&self) -> bool {
        self.can_download_all() && !self.saving
    }

    /* ───────────────────────────── event pump ───────────────────────────── */

    fn handle_event(&mut self, event: AppEvent, cx: &mut Context<Self>) {
        match event {
            AppEvent::SourceLoaded { id, result } => self.on_source_loaded(id, result, cx),
            AppEvent::BatchItem { generation, id, result, done } => {
                if generation != self.generation {
                    return;
                }
                self.batch.done = done;
                if let Some(idx) = self.item_idx(id) {
                    let item = &mut self.items[idx];
                    item.pending = false;
                    item.stale = false;
                    match result {
                        Ok(res) => {
                            item.result = Some(res);
                            item.result_error = None;
                            item.result_version += 1;
                        }
                        Err(err) => {
                            item.result = None;
                            item.result_error = Some(err);
                        }
                    }
                }
                // New results invalidate decoded previews for this item; reload what the canvas needs.
                self.canvas.cache.retain(|k, _| k.item_id != id || k.original);
                self.canvas.errors.retain(|k, _| k.item_id != id || k.original);
                if self.canvas.active_id == id {
                    self.ensure_canvas_loads(cx);
                }
                cx.notify();
            }
            AppEvent::BatchDone { generation } => {
                if generation != self.generation {
                    return;
                }
                self.batch.active = false;
                for item in &mut self.items {
                    item.pending = false;
                }
                self.dirty = false;
                cx.notify();
            }
            AppEvent::Compare {
                token,
                finished,
                formats,
                totals,
                errors,
                done,
                total,
                item_count,
                before,
                mode,
                snapshot,
            } => {
                if token != self.compare.token || self.compare.status == CompareStatus::Idle {
                    return;
                }
                self.compare.formats = formats;
                self.compare.totals = totals.into_iter().collect();
                self.compare.errors = errors.into_iter().collect();
                self.compare.done = done;
                self.compare.total = total;
                self.compare.item_count = item_count;
                self.compare.before = before;
                self.compare.mode = mode;
                self.compare.snapshot = Some(snapshot);
                self.compare.status = if finished { CompareStatus::Done } else { CompareStatus::Running };
                cx.notify();
            }
            AppEvent::PreviewLoaded { key, result } => {
                self.canvas.loading.remove(&key);
                match result {
                    Ok((png, _width, _height)) => {
                        let image = Arc::new(Image::from_bytes(ImageFormat::Png, png));
                        self.canvas.cache.insert(key, PreviewImage { image });
                        self.canvas.errors.remove(&key);
                        if key.item_id == self.canvas.active_id && self.canvas.zoom_mode == ZoomMode::Actual {
                            self.canvas.pending_center = true;
                        }
                        // Drop decoded frames for older versions of this item.
                        let items = &self.items;
                        self.canvas.cache.retain(|k, _| {
                            if k.item_id != key.item_id || k.original != key.original {
                                return true;
                            }
                            match items.iter().find(|i| i.id == k.item_id) {
                                Some(_) if k.original => k.version == 0,
                                Some(item) => k.version == item.result_version,
                                None => false,
                            }
                        });
                    }
                    Err(err) => {
                        let relevant = key.item_id == self.canvas.active_id;
                        self.canvas.errors.insert(key, err.clone());
                        if relevant {
                            self.toast(format!("Couldn’t prepare the preview: {err}"), ToastTone::Error, cx);
                        }
                    }
                }
                self.ensure_canvas_loads(cx);
                cx.notify();
            }
            AppEvent::ZipDone { result } => {
                self.zip_busy = false;
                match result {
                    Ok((path, count)) => self.toast(format!("Saved {count} image{} to {path}", if count == 1 { "" } else { "s" }), ToastTone::Info, cx),
                    Err(err) => self.toast(format!("Couldn’t build the ZIP: {err}"), ToastTone::Error, cx),
                }
                cx.notify();
            }
            AppEvent::SaveDone { result } => {
                self.saving = false;
                match result {
                    Ok((written, overwritten)) => {
                        let msg = if overwritten > 0 {
                            format!("Saved {written} image{} next to the originals — {overwritten} existing file{} overwritten.", if written == 1 { "" } else { "s" }, if overwritten == 1 { "" } else { "s" })
                        } else {
                            format!("Saved {written} image{} next to the originals.", if written == 1 { "" } else { "s" })
                        };
                        self.toast(msg, ToastTone::Info, cx);
                    }
                    Err(err) => self.toast(format!("Saving failed: {err}"), ToastTone::Error, cx),
                }
                cx.notify();
            }
            AppEvent::CopyReady { result } => {
                self.copy_busy = false;
                match result {
                    Ok((rgba, width, height)) => {
                        let set = arboard::Clipboard::new().and_then(|mut clipboard| {
                            clipboard.set_image(arboard::ImageData {
                                width: width as usize,
                                height: height as usize,
                                bytes: std::borrow::Cow::Owned(rgba),
                            })
                        });
                        match set {
                            Ok(()) => self.toast("Copied compressed image to clipboard.", ToastTone::Info, cx),
                            Err(err) => self.toast(format!("Couldn’t copy image to clipboard: {err}"), ToastTone::Error, cx),
                        }
                    }
                    Err(err) => self.toast(format!("Couldn’t prepare image for clipboard: {err}"), ToastTone::Error, cx),
                }
                cx.notify();
            }
        }
    }

    /* ───────────────────────────── validation & fields ───────────────────────────── */

    fn apply_field_invalids(&mut self, cx: &mut Context<Self>) {
        let v = self.validation.clone();
        self.percent_field.update(cx, |f, cx| f.set_invalid(v.percent_invalid, cx));
        self.width_field.update(cx, |f, cx| f.set_invalid(v.width_invalid, cx));
        self.height_field.update(cx, |f, cx| f.set_invalid(v.height_invalid, cx));
    }

    fn schedule_apply_invalids(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1)).await;
            let _ = this.update(cx, |app, cx| {
                app.apply_field_invalids(cx);
            });
        })
        .detach();
    }

    fn revalidate_active_fields(&mut self, cx: &mut Context<Self>) -> bool {
        // Hidden fields keep their text; validation only applies to the active resize mode.
        match self.settings.resize_mode {
            ResizeMode::Original => {
                self.validation = Validation { valid: true, ..Default::default() };
            }
            ResizeMode::Percent => {
                let raw = self.percent_field.read(cx).value().to_string();
                let trimmed = raw.trim();
                let parsed = trimmed.parse::<f64>().ok();
                let ok = parsed.filter(|v| v.is_finite() && *v > 0.0 && *v <= 1000.0);
                match ok {
                    Some(v) => {
                        self.settings.percent = v;
                        self.validation = Validation { valid: true, ..Default::default() };
                    }
                    None => {
                        self.validation = Validation {
                            valid: false,
                            message: Some("Enter a percentage greater than 0 and up to 1,000. 50 halves both sides of every image.".into()),
                            percent_invalid: true,
                            ..Default::default()
                        };
                    }
                }
            }
            ResizeMode::Dimensions => {
                let parse_side = |raw: &str| -> (bool, Option<u32>) {
                    let raw = raw.trim();
                    if raw.is_empty() {
                        return (true, None);
                    }
                    match raw.parse::<u32>() {
                        Ok(v) if (1..=MAX_INPUT_DIM).contains(&v) => (true, Some(v)),
                        _ => (false, None),
                    }
                };
                let w_raw = self.width_field.read(cx).value().to_string();
                let h_raw = self.height_field.read(cx).value().to_string();
                let (w_ok, w_val) = parse_side(&w_raw);
                let (h_ok, h_val) = parse_side(&h_raw);
                let valid = w_ok && h_ok;
                if valid {
                    self.settings.width = w_val;
                    self.settings.height = h_val;
                    self.validation = Validation { valid: true, ..Default::default() };
                } else {
                    self.validation = Validation {
                        valid: false,
                        message: Some(format!(
                            "Width and height must be whole numbers from 1 to {} px. Leave a side blank to size it automatically.",
                            MAX_INPUT_DIM
                        )),
                        width_invalid: !w_ok,
                        height_invalid: !h_ok,
                        ..Default::default()
                    };
                }
            }
        }
        let valid = self.validation.valid;
        if valid {
            self.apply_field_invalids(cx);
        }
        valid
    }

    fn on_resize_field_changed(&mut self, _field: FieldKind, _value: String, cx: &mut Context<Self>) {
        let valid = self.revalidate_active_fields(cx);
        self.schedule_apply_invalids(cx);
        if valid {
            self.invalidate_and_schedule(320, cx);
        } else {
            self.pause_for_validation(cx);
        }
    }

    fn sync_fields_from_settings(&mut self, cx: &mut Context<Self>) {
        let pct = if self.settings.percent.fract() == 0.0 {
            format!("{}", self.settings.percent as i64)
        } else {
            format!("{}", self.settings.percent)
        };
        self.percent_field.update(cx, |f, cx| f.set_value(pct, cx));
        self.width_field.update(cx, |f, cx| f.set_value(self.settings.width.map(|v| v.to_string()).unwrap_or_default(), cx));
        self.height_field.update(cx, |f, cx| f.set_value(self.settings.height.map(|v| v.to_string()).unwrap_or_default(), cx));
        self.sync_quality_fields(cx);
    }

    /// Push the current settings values into the linked quality text fields.
    fn sync_quality_fields(&mut self, cx: &mut Context<Self>) {
        for kind in QualityKind::ALL {
            let text = kind.value(&self.settings).to_string();
            let field = self.quality_fields[kind.index()].clone();
            field.update(cx, |f, cx| {
                f.set_value(text, cx);
                f.set_invalid(false, cx);
            });
        }
    }

    fn on_quality_field_event(&mut self, kind: QualityKind, field: &Entity<NumberField>, event: &NumberFieldEvent, cx: &mut Context<Self>) {
        let (min, max) = kind.range();
        match event {
            NumberFieldEvent::Changed => {
                let raw = field.read(cx).value().trim().to_string();
                match raw.parse::<i32>() {
                    Ok(v) if (min..=max).contains(&v) => {
                        field.update(cx, |f, cx| f.set_invalid(false, cx));
                        self.apply_quality_value(kind, v, cx);
                    }
                    _ => {
                        // Empty while retyping is allowed; anything else out of range stays flagged until commit.
                        let invalid = !raw.is_empty();
                        field.update(cx, |f, cx| f.set_invalid(invalid, cx));
                    }
                }
            }
            NumberFieldEvent::Finished => self.finish_quality_field(kind, field, cx),
        }
    }

    /// Normalise a linked quality field on commit: clamp to range, restore the applied value when empty.
    fn finish_quality_field(&mut self, kind: QualityKind, field: &Entity<NumberField>, cx: &mut Context<Self>) {
        let (min, max) = kind.range();
        let raw = field.read(cx).value().trim().to_string();
        let normalized = raw
            .parse::<i32>()
            .ok()
            .map(|v| v.clamp(min, max))
            .unwrap_or_else(|| kind.value(&self.settings));
        let text = normalized.to_string();
        field.update(cx, |f, cx| {
            f.set_invalid(false, cx);
            f.set_value(text, cx);
        });
        self.apply_quality_value(kind, normalized, cx);
    }

    /// If a linked quality field currently has focus, commit/normalise its text before focus moves elsewhere.
    fn commit_focused_quality(&mut self, window: &Window, cx: &mut Context<Self>) {
        for kind in QualityKind::ALL {
            let field = self.quality_fields[kind.index()].clone();
            if field.read(cx).is_focused(window) {
                self.finish_quality_field(kind, &field, cx);
            }
        }
    }

    /// Apply a quality value coming from a slider drag, the linked field, or the linked field's commit.
    fn apply_quality_value(&mut self, kind: QualityKind, value: i32, cx: &mut Context<Self>) {
        let (min, max) = kind.range();
        let value = value.clamp(min, max);
        if kind.value(&self.settings) == value {
            return;
        }
        kind.set(&mut self.settings, value);
        let text = value.to_string();
        let field = self.quality_fields[kind.index()].clone();
        if field.read(cx).value() != text {
            field.update(cx, |f, cx| {
                f.set_invalid(false, cx);
                f.set_value(text, cx);
            });
        }
        self.settings_changed(320, cx);
    }

    fn quality_drag_to(&mut self, kind: QualityKind, position: gpui::Point<gpui::Pixels>, cx: &mut Context<Self>) {
        let Some(bounds) = self.quality_bounds[kind.index()].get() else { return };
        let width = bounds.size.width.as_f32().max(1.0);
        let x = position.x.as_f32() - bounds.origin.x.as_f32();
        let ratio = (x / width).clamp(0.0, 1.0);
        let (min, max) = kind.range();
        let value = (min as f32 + ratio * (max - min) as f32).round() as i32;
        self.apply_quality_value(kind, value, cx);
    }

    /* ───────────────────────────── scheduling & workers ───────────────────────────── */

    fn cancel_compare(&mut self) {
        // Bump the compare token so in-flight compare events are ignored.
        let next = self.compare_cancel.fetch_add(1, Ordering::SeqCst) + 1;
        self.compare = CompareState { token: next, ..Default::default() };
    }

    fn invalidate_and_schedule(&mut self, delay_ms: u64, cx: &mut Context<Self>) {
        self.generation += 1;
        self.cancel.store(self.generation, Ordering::SeqCst);
        self.cancel_compare();
        self.batch.active = false;
        for item in &mut self.items {
            item.pending = false;
            item.stale = item.result.is_some() && matches!(item.load, LoadState::Ready) && item.result_error.is_none();
        }

        if self.items.is_empty() {
            self.dirty = false;
            cx.notify();
            return;
        }

        self.dirty = true;
        let reading = self.has_loading();
        let ready = self.ready_count() > 0;

        if !self.validation.valid {
            for item in &mut self.items {
                item.stale = false;
            }
            cx.notify();
            return;
        }
        if !ready && !reading {
            self.dirty = false;
            for item in &mut self.items {
                item.stale = false;
            }
            cx.notify();
            return;
        }
        if reading {
            cx.notify();
            return;
        }

        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(delay_ms)).await;
            let _ = this.update(cx, |app, cx| {
                if app.generation == generation {
                    app.start_batch(cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn pause_for_validation(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        self.cancel.store(self.generation, Ordering::SeqCst);
        self.cancel_compare();
        self.batch.active = false;
        for item in &mut self.items {
            item.pending = false;
            item.stale = false;
        }
        self.dirty = !self.items.is_empty();
        cx.notify();
    }

    fn start_batch(&mut self, cx: &mut Context<Self>) {
        if self.batch.active || !self.validation.valid || self.has_loading() {
            return;
        }
        let runnable: Vec<(u64, SourceImage)> = self
            .items
            .iter()
            .filter_map(|item| match (&item.load, &item.source) {
                (LoadState::Ready, Some(src)) => Some((item.id, src.clone())),
                _ => None,
            })
            .collect();
        if runnable.is_empty() {
            self.dirty = false;
            cx.notify();
            return;
        }

        let generation = self.generation;
        let snapshot = self.settings.clone();
        self.batch = BatchState { active: true, total: runnable.len(), done: 0 };
        self.dirty = true;
        for item in &mut self.items {
            if matches!(item.load, LoadState::Ready) {
                item.pending = true;
                item.stale = false;
                item.result_error = None;
            }
        }
        cx.notify();

        let tx = self.events_tx.clone();
        let cancel = self.cancel.clone();
        std::thread::spawn(move || {
            for (index, (id, mut source)) in runnable.into_iter().enumerate() {
                if cancel.load(Ordering::SeqCst) != generation {
                    return;
                }
                source.thumb_png.clear();
                let result = squeeze_codec::encode_source(&source, &snapshot);
                if cancel.load(Ordering::SeqCst) != generation {
                    return;
                }
                let _ = tx.send_blocking(AppEvent::BatchItem { generation, id, result, done: index + 1 });
            }
            if cancel.load(Ordering::SeqCst) == generation {
                let _ = tx.send_blocking(AppEvent::BatchDone { generation });
            }
        });
    }

    fn settings_changed(&mut self, delay_ms: u64, cx: &mut Context<Self>) {
        if !self.revalidate_active_fields(cx) {
            self.schedule_apply_invalids(cx);
            self.pause_for_validation(cx);
            return;
        }
        self.invalidate_and_schedule(delay_ms, cx);
    }

    /* ───────────────────────────── adding & loading images ───────────────────────────── */

    fn spawn_loader(&mut self, entries: Vec<(u64, String, PathBuf)>, cx: &mut Context<Self>) {
        if entries.is_empty() {
            return;
        }
        self.invalidate_and_schedule(120, cx);
        let tx = self.events_tx.clone();
        std::thread::spawn(move || {
            for (id, name, path) in entries {
                let result = std::fs::read(&path)
                    .map_err(|e| format!("Couldn’t read the file: {e}"))
                    .and_then(|bytes| squeeze_codec::load_source(name, bytes));
                let _ = tx.send_blocking(AppEvent::SourceLoaded { id, result });
            }
        });
    }

    fn add_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let mut entries = Vec::new();
        let mut skipped = 0usize;
        for path in paths {
            if path.is_dir() {
                skipped += 1;
                continue;
            }
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("image")
                .to_string();
            if !is_probably_image_name(&name) {
                skipped += 1;
                continue;
            }
            let id = self.next_id;
            self.next_id += 1;
            self.items.push(QueueItem {
                id,
                name: name.clone(),
                origin: Some(path.clone()),
                load: LoadState::Loading,
                source: None,
                thumb: None,
                pending: false,
                stale: false,
                result: None,
                result_error: None,
                result_version: 0,
            });
            entries.push((id, name, path));
        }
        if skipped > 0 {
            self.toast(format!("Skipped {skipped} non-image file{}.", if skipped == 1 { "" } else { "s" }), ToastTone::Warn, cx);
        }
        self.reconcile_selection(cx);
        self.spawn_loader(entries, cx);
    }

    fn pick_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = rfd::FileDialog::new()
            .add_filter(
                "Images",
                &["jpg", "jpeg", "png", "webp", "avif", "jxl", "gif", "bmp", "tif", "tiff", "ico", "qoi", "heic", "heif", "svg"],
            )
            .pick_files();
        self.focus_root(window, cx);
        if let Some(paths) = picked {
            self.add_paths(paths, cx);
        }
    }

    fn paste_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_root(window, cx);
        let pasted = arboard::Clipboard::new().and_then(|mut cb| cb.get_image());
        match pasted {
            Ok(image) => {
                let id = self.next_id;
                self.next_id += 1;
                let name = format!("pasted-{id}.png");
                self.items.push(QueueItem {
                    id,
                    name: name.clone(),
                    origin: None,
                    load: LoadState::Loading,
                    source: None,
                    thumb: None,
                    pending: false,
                    stale: false,
                    result: None,
                    result_error: None,
                    result_version: 0,
                });
                let tx = self.events_tx.clone();
                std::thread::spawn(move || {
                    let rgba = image.bytes.into_owned();
                    let result = squeeze_codec::source_from_rgba(name, image.width as u32, image.height as u32, rgba);
                    let _ = tx.send_blocking(AppEvent::SourceLoaded { id, result });
                });
                self.reconcile_selection(cx);
                self.invalidate_and_schedule(100, cx);
                self.toast("Pasted 1 image.", ToastTone::Info, cx);
            }
            Err(_) => {
                self.toast("No image on the clipboard. Copy an image or screenshot, then press ⌘V.", ToastTone::Warn, cx);
            }
        }
    }

    fn on_source_loaded(&mut self, id: u64, result: Result<SourceImage, String>, cx: &mut Context<Self>) {
        if let Some(idx) = self.item_idx(id) {
            match result {
                Ok(mut src) => {
                    let thumb = Arc::new(Image::from_bytes(ImageFormat::Png, src.thumb_png.clone()));
                    src.thumb_png.clear();
                    let item = &mut self.items[idx];
                    item.thumb = Some(thumb);
                    item.source = Some(src);
                    item.load = LoadState::Ready;
                }
                Err(err) => {
                    let item = &mut self.items[idx];
                    item.load = LoadState::Failed(err);
                    item.source = None;
                    item.thumb = None;
                }
            }
        }
        self.reconcile_selection(cx);
        self.ensure_canvas_loads(cx);
        if self.has_loading() {
            cx.notify();
        } else if self.ready_count() > 0 {
            self.invalidate_and_schedule(70, cx);
        } else {
            self.dirty = false;
            cx.notify();
        }
    }

    /* ───────────────────────────── settings actions ───────────────────────────── */

    fn set_mode(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_root(window, cx);
        if self.settings.mode == mode {
            return;
        }
        self.settings.mode = mode;
        self.settings.sanitize();
        self.settings_changed(180, cx);
    }

    fn set_format(&mut self, format: Format, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_root(window, cx);
        if !format.supports_mode(self.settings.mode) || self.settings.format == format {
            return;
        }
        self.settings.format = format;
        self.settings_changed(160, cx);
        self.toast(format!("Format: {}. Recalculating sizes…", format.label()), ToastTone::Info, cx);
    }

    fn set_resize_mode(&mut self, mode: ResizeMode, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_root(window, cx);
        if self.settings.resize_mode == mode {
            return;
        }
        self.settings.resize_mode = mode;
        self.show_webp_alpha = false;
        if self.revalidate_active_fields(cx) {
            self.apply_field_invalids(cx);
            self.invalidate_and_schedule(200, cx);
        } else {
            self.schedule_apply_invalids(cx);
            self.pause_for_validation(cx);
        }
    }

    fn set_fit(&mut self, fit: FitMode, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_root(window, cx);
        if self.settings.fit != fit {
            self.settings.fit = fit;
            self.settings_changed(160, cx);
        }
    }

    fn set_percent_preset(&mut self, value: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_root(window, cx);
        self.percent_field.update(cx, |f, cx| f.set_value(value, cx));
        if self.settings.resize_mode == ResizeMode::Percent {
            let valid = self.revalidate_active_fields(cx);
            self.apply_field_invalids(cx);
            if valid {
                self.invalidate_and_schedule(160, cx);
            } else {
                self.pause_for_validation(cx);
            }
        }
    }

    fn reset_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_root(window, cx);
        self.settings = Settings::default();
        self.show_webp_alpha = false;
        self.validation = Validation { valid: true, ..Default::default() };
        self.sync_fields_from_settings(cx);
        self.apply_field_invalids(cx);
        self.invalidate_and_schedule(120, cx);
        self.toast("Settings reset to defaults.", ToastTone::Info, cx);
    }

    /* ───────────────────────────── format comparison ───────────────────────────── */

    fn start_compare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_root(window, cx);
        if !self.can_compare() {
            return;
        }
        let mode = self.settings.mode;
        let formats: Vec<Format> = Format::mode_formats(mode).to_vec();
        let jobs: Vec<(u64, SourceImage)> = self
            .items
            .iter()
            .filter_map(|item| match (&item.load, &item.source, &item.result_error) {
                (LoadState::Ready, Some(src), None) if item.result.is_some() => Some((item.id, src.clone())),
                _ => None,
            })
            .collect();
        if jobs.is_empty() {
            return;
        }

        let token = self.compare_cancel.fetch_add(1, Ordering::SeqCst) + 1;
        let snapshot = self.settings.clone();
        let total = jobs.len() * formats.len();
        let before: u64 = jobs.iter().map(|(_, s)| s.size()).sum();
        self.compare = CompareState {
            status: CompareStatus::Running,
            token,
            mode,
            formats: formats.clone(),
            totals: HashMap::new(),
            errors: HashMap::new(),
            done: 0,
            total,
            item_count: jobs.len(),
            before,
            snapshot: Some(snapshot.clone()),
        };
        cx.notify();

        let tx = self.events_tx.clone();
        let cancel = self.compare_cancel.clone();
        std::thread::spawn(move || {
            let mut totals: HashMap<Format, u64> = HashMap::new();
            let mut errors: HashMap<Format, String> = HashMap::new();
            let mut done = 0usize;
            let send = |finished: bool, totals: &HashMap<Format, u64>, errors: &HashMap<Format, String>, done: usize, tx: &Sender<AppEvent>| {
                let _ = tx.send_blocking(AppEvent::Compare {
                    token,
                    finished,
                    formats: formats.clone(),
                    totals: formats.iter().map(|f| (*f, *totals.get(f).unwrap_or(&0))).collect(),
                    errors: errors.iter().map(|(f, e)| (*f, e.clone())).collect(),
                    done,
                    total,
                    item_count: jobs.len(),
                    before,
                    mode,
                    snapshot: snapshot.clone(),
                });
            };
            for format in &formats {
                for (_, mut source) in jobs.clone() {
                    if cancel.load(Ordering::SeqCst) != token {
                        return;
                    }
                    source.thumb_png.clear();
                    let mode_for_format = snapshot.target_mode(*format);
                    match squeeze_codec::encode_source_as(&source, &snapshot, *format, mode_for_format) {
                        Ok(res) => {
                            *totals.entry(*format).or_insert(0) += res.size();
                        }
                        Err(err) => {
                            errors.entry(*format).or_insert(err);
                        }
                    }
                    done += 1;
                    send(false, &totals, &errors, done, &tx);
                }
            }
            if cancel.load(Ordering::SeqCst) == token {
                send(true, &totals, &errors, done, &tx);
            }
        });
    }

    fn close_compare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_root(window, cx);
        self.cancel_compare();
        cx.notify();
    }

    fn use_compare_format(&mut self, format: Format, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_root(window, cx);
        if !format.supports_mode(self.settings.mode) {
            return;
        }
        self.cancel_compare();
        self.settings.format = format;
        self.settings_changed(120, cx);
        self.toast(format!("Switched to {}. Recalculating sizes…", format.label()), ToastTone::Info, cx);
    }

    /* ───────────────────────────── canvas (active image workspace) ───────────────────────────── */

    fn active_item(&self) -> Option<&QueueItem> {
        if self.canvas.active_id == 0 {
            None
        } else {
            self.items.iter().find(|i| i.id == self.canvas.active_id)
        }
    }

    fn result_key(item: &QueueItem) -> PreviewKey {
        PreviewKey { item_id: item.id, original: false, version: item.result_version }
    }

    fn original_key(item: &QueueItem) -> PreviewKey {
        PreviewKey { item_id: item.id, original: true, version: 0 }
    }

    /// View mode after applying the kept-original fallback and the Space-hold peek.
    fn effective_view(&self) -> CanvasView {
        if self.canvas.hold_original {
            return CanvasView::Original;
        }
        let item = self.active_item();
        let fallback = item.and_then(|i| i.result.as_ref()).is_some_and(|r| r.fallback);
        match self.canvas.view {
            CanvasView::Split if fallback || item.and_then(|i| i.result.as_ref()).is_none() => CanvasView::Original,
            view => view,
        }
    }

    fn split_available(&self) -> bool {
        self.active_item().and_then(|i| i.result.as_ref()).is_some_and(|r| !r.fallback)
    }

    /// Natural pixel size of the primary layer, used for Fit and 100% display math.
    fn canvas_base_dims(&self) -> Option<(u32, u32)> {
        let item = self.active_item()?;
        let res_dims = item.result.as_ref().map(|r| (r.width, r.height));
        let src_dims = item.source.as_ref().map(|s| (s.width, s.height));
        match self.effective_view() {
            CanvasView::Original => src_dims,
            CanvasView::Compressed | CanvasView::Split => res_dims.or(src_dims),
        }
    }

    /// Which decoded preview keys the current canvas view needs (source and/or result).
    fn canvas_needed_keys(&self) -> Vec<PreviewKey> {
        let Some(item) = self.active_item() else { return Vec::new() };
        let mut keys = Vec::new();
        match self.effective_view() {
            CanvasView::Original => keys.push(Self::original_key(item)),
            CanvasView::Compressed => {
                if item.result.is_some() && item.result_error.is_none() {
                    keys.push(Self::result_key(item));
                } else if item.source.is_some() {
                    keys.push(Self::original_key(item));
                }
            }
            CanvasView::Split => {
                if item.result.is_some() && item.result_error.is_none() {
                    keys.push(Self::original_key(item));
                    keys.push(Self::result_key(item));
                } else if item.source.is_some() {
                    keys.push(Self::original_key(item));
                }
            }
        }
        keys
    }

    fn activate_item(&mut self, id: u64) {
        self.canvas.active_id = id;
        self.canvas.hold_original = false;
        self.canvas.dragging = None;
        self.canvas.split_dragging = false;
        self.canvas.zoom_mode = ZoomMode::Actual;
        self.canvas.zoom = 1.0;
        self.canvas.pending_center = true;
        self.canvas.scroll.set_offset(point(px(0.), px(0.)));
    }

    fn select_item(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.item_idx(id).is_none() {
            return;
        }
        self.focus_root(window, cx);
        if self.canvas.active_id == id {
            return;
        }
        self.activate_item(id);
        self.ensure_canvas_loads(cx);
        cx.notify();
    }

    /// Keep a valid selection: prefer the current item, otherwise the first ready item (or first item).
    fn reconcile_selection(&mut self, cx: &mut Context<Self>) {
        if self.items.is_empty() {
            self.canvas.active_id = 0;
            self.canvas.loading.clear();
            self.canvas.errors.clear();
            self.canvas.cache.clear();
            return;
        }
        if self.canvas.active_id != 0 && self.items.iter().any(|i| i.id == self.canvas.active_id) {
            return;
        }
        let first_ready = self.items.iter().find(|i| matches!(i.load, LoadState::Ready)).map(|i| i.id);
        let id = first_ready.unwrap_or(self.items[0].id);
        self.activate_item(id);
        self.ensure_canvas_loads(cx);
    }

    /// Move selection to the previous/next item in the filmstrip (wraps around).
    fn navigate_items(&mut self, step: i32, window: &mut Window, cx: &mut Context<Self>) {
        if self.items.len() < 2 {
            return;
        }
        let Some(pos) = self.items.iter().position(|i| i.id == self.canvas.active_id) else { return };
        let n = self.items.len() as i32;
        let next = (((pos as i32 + step) % n + n) % n) as usize;
        if next == pos {
            return;
        }
        let id = self.items[next].id;
        self.activate_item(id);
        self.focus_root(window, cx);
        self.ensure_canvas_loads(cx);
        cx.notify();
    }

    fn set_canvas_view(&mut self, view: CanvasView, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_root(window, cx);
        if view == CanvasView::Split && !self.split_available() {
            return;
        }
        if self.canvas.view == view {
            return;
        }
        self.canvas.hold_original = false;
        self.canvas.view = view;
        self.canvas.dragging = None;
        self.canvas.split_dragging = false;
        if self.canvas.zoom_mode == ZoomMode::Actual {
            self.canvas.pending_center = true;
        }
        self.ensure_canvas_loads(cx);
        cx.notify();
    }

    fn set_hold_original(&mut self, hold: bool, cx: &mut Context<Self>) {
        if self.canvas.hold_original == hold {
            return;
        }
        if hold && self.active_item().and_then(|i| i.result.as_ref()).is_none() {
            return;
        }
        self.canvas.hold_original = hold;
        if self.canvas.zoom_mode == ZoomMode::Actual {
            self.canvas.pending_center = true;
        }
        self.ensure_canvas_loads(cx);
        cx.notify();
    }

    fn ensure_canvas_loads(&mut self, cx: &mut Context<Self>) {
        let mut jobs: Vec<(PreviewKey, Arc<Vec<u8>>)> = Vec::new();
        {
            let Some(item) = self.active_item() else { return };
            let needed = self.canvas_needed_keys();
            for key in needed {
                if self.canvas.cache.contains_key(&key) || self.canvas.loading.contains(&key) || self.canvas.errors.contains_key(&key) {
                    continue;
                }
                let bytes = if key.original {
                    item.source.as_ref().map(|s| s.bytes.clone())
                } else {
                    item.result.as_ref().map(|r| r.bytes.clone())
                };
                if let Some(bytes) = bytes {
                    jobs.push((key, bytes));
                }
            }
        }
        if jobs.is_empty() {
            return;
        }
        for (key, _) in &jobs {
            self.canvas.loading.insert(*key);
        }
        let tx = self.events_tx.clone();
        std::thread::spawn(move || {
            for (key, bytes) in jobs {
                let result = squeeze_codec::preview_png_from_encoded(&bytes);
                let _ = tx.send_blocking(AppEvent::PreviewLoaded { key, result });
            }
        });
        cx.notify();
    }

    fn remove_item(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_root(window, cx);
        let Some(pos) = self.item_idx(id) else { return };
        self.items.remove(pos);
        self.canvas.cache.retain(|k, _| k.item_id != id);
        self.canvas.loading.retain(|k| k.item_id != id);
        self.canvas.errors.retain(|k, _| k.item_id != id);
        if self.canvas.active_id == id {
            let next_id = if self.items.is_empty() {
                self.canvas.active_id = 0;
                self.canvas.hold_original = false;
                0
            } else {
                let next = pos.min(self.items.len() - 1);
                let next_id = self.items[next].id;
                self.activate_item(next_id);
                next_id
            };
            let _ = next_id;
        }
        self.ensure_canvas_loads(cx);
        self.invalidate_and_schedule(80, cx);
        cx.notify();
    }

    fn clear_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_root(window, cx);
        self.items.clear();
        self.canvas.active_id = 0;
        self.canvas.cache.clear();
        self.canvas.loading.clear();
        self.canvas.errors.clear();
        self.canvas.hold_original = false;
        self.canvas.dragging = None;
        self.canvas.split_dragging = false;
        self.dirty = false;
        self.batch.active = false;
        self.cancel_compare();
        self.generation += 1;
        self.cancel.store(self.generation, Ordering::SeqCst);
        self.toast("Queue cleared.", ToastTone::Info, cx);
        cx.notify();
    }

    fn canvas_stage_size(&self, window: &Window) -> (f32, f32) {
        if let Some(bounds) = self.stage_bounds.get() {
            let w = bounds.size.width.as_f32();
            let h = bounds.size.height.as_f32();
            if w > 32.0 && h > 32.0 {
                return (w, h);
            }
        }
        let vp = window.viewport_size();
        ((vp.width.as_f32() - 356.0 - 24.0).max(160.0), (vp.height.as_f32() - 50.0 - 52.0 - 138.0 - 24.0).max(160.0))
    }

    fn canvas_fit_zoom(&self, window: &Window) -> f32 {
        let Some((w, h)) = self.canvas_base_dims() else { return 1.0 };
        if w == 0 || h == 0 {
            return 1.0;
        }
        let (stage_w, stage_h) = self.canvas_stage_size(window);
        let avail_w = (stage_w - 64.0).max(40.0);
        let avail_h = (stage_h - 64.0).max(40.0);
        (avail_w / w as f32).min(avail_h / h as f32).min(1.0).max(0.02)
    }

    fn canvas_center_scroll(&self, window: &Window) {
        let Some((w, h)) = self.canvas_base_dims() else { return };
        let zoom = if self.canvas.zoom_mode == ZoomMode::Fit { self.canvas_fit_zoom(window) } else { self.canvas.zoom };
        let (stage_w, stage_h) = self.canvas_stage_size(window);
        let disp_w = w as f32 * zoom + 64.0;
        let disp_h = h as f32 * zoom + 64.0;
        let ox = -((disp_w - stage_w) / 2.0).max(0.0);
        let oy = -((disp_h - stage_h) / 2.0).max(0.0);
        self.canvas.scroll.set_offset(point(px(ox), px(oy)));
    }

    fn canvas_set_fit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_root(window, cx);
        self.canvas.zoom_mode = ZoomMode::Fit;
        self.canvas.zoom = 1.0;
        self.canvas.pending_center = false;
        self.canvas.scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn canvas_set_actual(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_root(window, cx);
        self.canvas.zoom_mode = ZoomMode::Actual;
        self.canvas.zoom = 1.0;
        self.canvas.pending_center = true;
        self.canvas_center_scroll(window);
        cx.notify();
    }

    fn canvas_zoom_by(&mut self, factor: f32, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_root(window, cx);
        let base = match self.canvas.zoom_mode {
            ZoomMode::Fit => self.canvas_fit_zoom(window),
            ZoomMode::Actual => self.canvas.zoom,
        };
        self.canvas.zoom_mode = ZoomMode::Actual;
        self.canvas.zoom = (base * factor).clamp(0.05, 8.0);
        self.canvas.pending_center = true;
        self.canvas_center_scroll(window);
        cx.notify();
    }

    fn canvas_drag_split_to(&mut self, position: gpui::Point<gpui::Pixels>, cx: &mut Context<Self>) {
        let Some(bounds) = self.image_bounds.get() else { return };
        let width = bounds.size.width.as_f32().max(1.0);
        let x = position.x.as_f32() - bounds.origin.x.as_f32();
        let ratio = (x / width).clamp(0.02, 0.98);
        if (self.canvas.split_ratio - ratio).abs() > 0.0005 {
            self.canvas.split_ratio = ratio;
            cx.notify();
        }
    }

    /* ───────────────────────────── direct save & zip ───────────────────────────── */

    fn plan_save_all(&self) -> SavePlan {
        let mut writes = Vec::new();
        let mut collisions = Vec::new();
        let mut skipped = 0usize;
        let mut taken: HashSet<PathBuf> = HashSet::new();

        for item in &self.items {
            let Some(res) = &item.result else { continue };
            if item.pending || item.stale || item.result_error.is_some() || self.dirty {
                continue;
            }
            // A kept-original file item is already at its target path — nothing to write.
            if res.fallback && item.origin.is_some() {
                skipped += 1;
                continue;
            }
            let (dir, stem) = match &item.origin {
                Some(path) => {
                    let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
                    let stem = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("image")
                        .to_string();
                    (dir, stem)
                }
                None => (downloads_dir(), stem_of(&item.name)),
            };

            let ext = res.ext.trim_start_matches('.');
            // Same format as the source → replace the source file itself (after the warning).
            let same_format = match &item.origin {
                Some(path) => same_format_extension(&extension_of_path(path), ext),
                None => false,
            };
            let target = if same_format {
                let origin = item.origin.clone().unwrap_or_else(|| dir.join(format!("{stem}.{ext}")));
                if !taken.insert(origin.clone()) {
                    // Two items resolving to the exact same source path is practically impossible,
                    // but keep the plan safe if it happens.
                    let mut n = 2u32;
                    loop {
                        let candidate = dir.join(format!("{stem}-{n}.{ext}"));
                        if taken.insert(candidate.clone()) {
                            break candidate;
                        }
                        n += 1;
                    }
                } else {
                    origin
                }
            } else {
                let mut n = 1u32;
                loop {
                    let candidate = if n == 1 {
                        dir.join(format!("{stem}.{ext}"))
                    } else {
                        dir.join(format!("{stem}-{n}.{ext}"))
                    };
                    if taken.insert(candidate.clone()) {
                        break candidate;
                    }
                    n += 1;
                    if n > 9999 {
                        break dir.join(format!("{stem}-{}.{ext}", self.next_id));
                    }
                }
            };

            if target.exists() {
                collisions.push(target.clone());
            }
            writes.push(FileWrite { target, bytes: res.bytes.clone() });
        }
        SavePlan { writes, collisions, skipped }
    }

    fn request_save_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_root(window, cx);
        if !self.can_use_save_all() || self.overwrite_prompt.is_some() {
            return;
        }
        let plan = self.plan_save_all();
        if plan.writes.is_empty() {
            let msg = if plan.skipped > 0 {
                "Nothing to write — every result is already the original file."
            } else {
                "Nothing to save yet — wait for compression to finish."
            };
            self.toast(msg, ToastTone::Info, cx);
            return;
        }
        if plan.collisions.is_empty() {
            self.execute_save_plan(plan, cx);
        } else {
            self.overwrite_prompt = Some(OverwritePrompt { plan });
            cx.notify();
        }
    }

    fn confirm_overwrite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_root(window, cx);
        if let Some(prompt) = self.overwrite_prompt.take() {
            self.execute_save_plan(prompt.plan, cx);
        }
        cx.notify();
    }

    fn cancel_overwrite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_root(window, cx);
        self.overwrite_prompt = None;
        cx.notify();
    }

    fn execute_save_plan(&mut self, plan: SavePlan, cx: &mut Context<Self>) {
        if plan.writes.is_empty() {
            return;
        }
        self.saving = true;
        cx.notify();
        let tx = self.events_tx.clone();
        std::thread::spawn(move || {
            let mut written = 0usize;
            let mut overwritten = 0usize;
            for write in &plan.writes {
                if let Some(parent) = write.target.parent() {
                    if !parent.as_os_str().is_empty() {
                        if let Err(err) = std::fs::create_dir_all(parent) {
                            let _ = tx.send_blocking(AppEvent::SaveDone { result: Err(format!("{}: {err}", write.target.display())) });
                            return;
                        }
                    }
                }
                let existed = write.target.exists();
                if let Err(err) = std::fs::write(&write.target, write.bytes.as_slice()) {
                    let _ = tx.send_blocking(AppEvent::SaveDone { result: Err(format!("{}: {err}", write.target.display())) });
                    return;
                }
                written += 1;
                if existed {
                    overwritten += 1;
                }
            }
            let _ = tx.send_blocking(AppEvent::SaveDone { result: Ok((written, overwritten)) });
        });
    }

    fn download_item(&mut self, item_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_root(window, cx);
        let Some(item) = self.items.iter().find(|i| i.id == item_id) else { return };
        if item.pending || item.stale || self.dirty || item.result_error.is_some() {
            return;
        }
        let Some(res) = &item.result else { return };
        let suggested = output_filename(&item.name, &res.ext, res.fallback);
        let bytes = res.bytes.clone();
        let selected = rfd::FileDialog::new().set_file_name(&suggested).save_file();
        self.focus_root(window, cx);
        if let Some(path) = selected {
            match std::fs::write(&path, bytes.as_slice()) {
                Ok(_) => self.toast(format!("Saved {}", path.display()), ToastTone::Info, cx),
                Err(err) => self.toast(format!("Couldn’t save file: {err}"), ToastTone::Error, cx),
            }
        }
    }

    /// Decode the compressed result off the UI thread and copy its pixels to the clipboard.
    fn copy_item_image(&mut self, item_id: u64, cx: &mut Context<Self>) {
        if self.copy_busy {
            return;
        }
        let Some(item) = self.items.iter().find(|i| i.id == item_id) else { return };
        if item.pending || item.stale || self.dirty || item.result_error.is_some() {
            return;
        }
        let Some(res) = &item.result else { return };
        let bytes = res.bytes.clone();
        self.copy_busy = true;
        cx.notify();
        let tx = self.events_tx.clone();
        std::thread::spawn(move || {
            let result = (|| -> Result<(Vec<u8>, u32, u32), String> {
                let rgba = squeeze_codec::decode_any(&bytes)?;
                let (width, height) = rgba.dimensions();
                Ok((rgba.into_raw(), width, height))
            })();
            let _ = tx.send_blocking(AppEvent::CopyReady { result });
        });
    }

    fn download_zip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_root(window, cx);
        if !self.can_download_all() || self.zip_busy {
            return;
        }
        let selected = rfd::FileDialog::new().set_file_name("squeeze-images.zip").save_file();
        self.focus_root(window, cx);
        let Some(path) = selected else { return };

        let mut taken = HashSet::new();
        let mut files = Vec::new();
        for item in &self.items {
            if item.pending || item.stale || item.result_error.is_some() || self.dirty {
                continue;
            }
            let Some(res) = &item.result else { continue };
            let name = unique_zip_name(&output_filename(&item.name, &res.ext, res.fallback), &mut taken);
            files.push((name, res.bytes.clone()));
        }
        if files.is_empty() {
            return;
        }
        self.zip_busy = true;
        cx.notify();
        let tx = self.events_tx.clone();
        std::thread::spawn(move || {
            let result = write_zip(&path, &files);
            let _ = tx.send_blocking(AppEvent::ZipDone {
                result: result.map(|count| (path.display().to_string(), count)),
            });
        });
    }

    /* ───────────────────────────── keyboard ───────────────────────────── */

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let cmd = ks.modifiers.platform || ks.modifiers.control;

        if self.overwrite_prompt.is_some() {
            if ks.key == "escape" {
                self.cancel_overwrite(window, cx);
                cx.stop_propagation();
            }
            return;
        }
        if self.guide_open {
            if ks.key == "escape" {
                self.close_guide(window, cx);
                cx.stop_propagation();
            }
            return;
        }
        if cmd && ks.key.eq_ignore_ascii_case("v") {
            self.paste_image(window, cx);
            cx.stop_propagation();
            return;
        }
        // Canvas shortcuts only fire when no text field has focus.
        if !self.root_focus.is_focused(window) {
            return;
        }
        if cmd && ks.key.eq_ignore_ascii_case("c") {
            if self.canvas.active_id != 0 {
                self.copy_item_image(self.canvas.active_id, cx);
            }
            cx.stop_propagation();
            return;
        }
        if ks.key == "left" || ks.key == "arrowleft" {
            self.navigate_items(-1, window, cx);
            cx.stop_propagation();
            return;
        }
        if ks.key == "right" || ks.key == "arrowright" {
            self.navigate_items(1, window, cx);
            cx.stop_propagation();
            return;
        }
        if ks.key == "space" || ks.key == " " {
            if !event.is_held {
                self.set_hold_original(true, cx);
            }
            cx.stop_propagation();
        }
    }

    fn on_key_up(&mut self, event: &KeyUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if (event.keystroke.key == "space" || event.keystroke.key == " ") && self.canvas.hold_original {
            self.set_hold_original(false, cx);
            cx.stop_propagation();
        }
    }

    /* ───────────────────────────── guide ───────────────────────────── */

    fn open_guide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_root(window, cx);
        self.guide_open = true;
        self.guide_scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn close_guide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_root(window, cx);
        self.guide_open = false;
        cx.notify();
    }
}

#[derive(Clone, Copy, Debug)]
enum FieldKind {
    Percent,
    Width,
    Height,
}

/* ───────────────────────────── free helpers ───────────────────────────── */

fn is_probably_image_name(name: &str) -> bool {
    match name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()) {
        Some(ext) => matches!(
            ext.as_str(),
            "jpg" | "jpeg" | "jpe" | "jfif" | "png" | "apng" | "webp" | "avif" | "jxl" | "gif" | "bmp" | "dib" | "tif"
                | "tiff" | "ico" | "cur" | "qoi" | "heic" | "heif" | "svg"
        ),
        None => false,
    }
}

fn stem_of(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((s, _)) if !s.is_empty() => s.to_string(),
        _ => name.to_string(),
    }
}

fn extension_of_path(path: &Path) -> String {
    path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

/// True when two extension strings name the same container (including jpg/jpeg aliases).
fn same_format_extension(a: &str, b: &str) -> bool {
    fn norm(ext: &str) -> &str {
        match ext.to_ascii_lowercase().as_str() {
            "jpg" | "jpeg" | "jpe" | "jfif" => "jpg",
            other => {
                // Return a static for known values, otherwise compare case-insensitively below.
                match other {
                    "png" | "apng" => "png",
                    "webp" => "webp",
                    "avif" => "avif",
                    "jxl" => "jxl",
                    "gif" => "gif",
                    "bmp" | "dib" => "bmp",
                    "tif" | "tiff" => "tiff",
                    "ico" | "cur" => "ico",
                    "qoi" => "qoi",
                    _ => "",
                }
            }
        }
    }
    let (na, nb) = (norm(a), norm(b));
    if !na.is_empty() && !nb.is_empty() {
        na == nb
    } else {
        a.eq_ignore_ascii_case(b)
    }
}

fn downloads_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME") {
        let downloads = PathBuf::from(home).join("Downloads");
        if downloads.is_dir() {
            return downloads;
        }
        return PathBuf::from(std::env::var_os("HOME").unwrap()).join("Squeeze");
    }
    PathBuf::from(".")
}

fn write_zip(path: &Path, files: &[(String, Arc<Vec<u8>>)]) -> Result<usize, String> {
    use std::io::Write;
    let file = std::fs::File::create(path).map_err(|e| format!("Couldn’t create ZIP: {e}"))?;
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, bytes) in files {
        zip.start_file(name.as_str(), options).map_err(|e| format!("Couldn’t add {name} to ZIP: {e}"))?;
        zip.write_all(bytes.as_slice()).map_err(|e| format!("Couldn’t write {name} into ZIP: {e}"))?;
    }
    zip.finish().map_err(|e| format!("Couldn’t finish ZIP: {e}"))?;
    Ok(files.len())
}

/* ───────────────────────────── small view helpers ───────────────────────────── */

fn eyebrow(text: impl Into<SharedString>) -> Div {
    div()
        .font_family(MONO)
        .text_size(px(9.5))
        .font_weight(FontWeight::BOLD)
        .text_color(c(MUTED))
        .child(text.into())
}

fn chip(text: impl Into<SharedString>, bg: u32, fg: u32) -> Div {
    div()
        .flex()
        .items_center()
        .px(px(6.))
        .py(px(2.5))
        .rounded(px(5.))
        .bg(c(bg))
        .text_color(c(fg))
        .font_family(MONO)
        .text_size(px(9.))
        .font_weight(FontWeight::BOLD)
        .line_height(px(11.))
        .child(text.into())
}

fn delta_style(pct: i64) -> (u32, u32) {
    if pct < 0 {
        (GOOD_BG, GOOD)
    } else if pct > 0 {
        (BAD_BG, BAD)
    } else {
        (PAPER_DEEP, INK_SOFT)
    }
}

fn btn_base(id: impl Into<gpui::ElementId>) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(38.))
        .px(px(15.))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .rounded(px(8.))
        .border_1()
        .cursor_pointer()
        .font_family(SANS)
        .text_size(px(12.5))
        .font_weight(FontWeight::BOLD)
}

fn accent_btn(id: impl Into<gpui::ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    btn_base(id)
        .bg(c(ACCENT))
        .border_color(c(ACCENT))
        .text_color(c(ACCENT_INK))
        .hover(|s| s.bg(c(0x4a9dff)).border_color(c(0x4a9dff)))
        .child(label.into())
}

fn ghost_btn(id: impl Into<gpui::ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    btn_base(id)
        .bg(c(SURFACE))
        .border_color(c(LINE_STRONG))
        .text_color(c(INK))
        .hover(|s| s.bg(c(0x2b323c)).border_color(c(INK_SOFT)))
        .child(label.into())
}

fn software_divider() -> Div {
    div().h(px(1.)).w_full().bg(c(LINE))
}

/* ───────────────────────────── Render: studio shell ───────────────────────────── */

fn seg_button(id: &'static str, label: &'static str, active: bool, enabled: bool) -> Stateful<Div> {
    let mut b = div()
        .id(id)
        .h(px(28.))
        .px(px(10.))
        .rounded(px(6.))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(11.))
        .font_weight(FontWeight::BOLD);
    if !enabled {
        b = b.opacity(0.32).text_color(c(INK_SOFT)).child(label);
    } else if active {
        b = b.bg(c(ACCENT)).text_color(c(ACCENT_INK)).cursor_pointer().hover(|s| s.bg(c(0x4a9dff))).child(label);
    } else {
        b = b.text_color(c(INK_SOFT)).cursor_pointer().hover(|s| s.bg(c(0x2b313a)).text_color(c(INK))).child(label);
    }
    b
}

fn overlay_pill(text: impl Into<SharedString>, dot: u32) -> Div {
    div()
        .px(px(8.))
        .py(px(4.))
        .rounded(px(6.))
        .bg(alpha(0x0b0d10, 0.84))
        .border_1()
        .border_color(alpha(0xffffff, 0.12))
        .flex()
        .items_center()
        .gap(px(6.))
        .font_family(MONO)
        .text_size(px(9.))
        .font_weight(FontWeight::BOLD)
        .text_color(c(PAPER_LIGHT))
        .child(div().w(px(6.)).h(px(6.)).rounded(px(999.)).bg(c(dot)))
        .child(text.into())
}

impl Render for SqueezeApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let external_drag = cx.has_active_drag();

        let mut root = div()
            .id("squeeze-root")
            .track_focus(&self.root_focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(c(PAPER))
            .font_family(SANS)
            .text_color(c(INK))
            .capture_any_mouse_down(cx.listener(|this, _: &MouseDownEvent, window, cx| {
                this.commit_focused_quality(window, cx);
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, window, cx| {
                if !this.root_focus.is_focused(window) {
                    let focus = this.root_focus.clone();
                    window.focus(&focus, cx);
                }
            }))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_key_up(cx.listener(Self::on_key_up))
            .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _window, cx| {
                if let Some(kind) = this.quality_drag {
                    if e.pressed_button == Some(MouseButton::Left) {
                        this.quality_drag_to(kind, e.position, cx);
                    } else {
                        this.quality_drag = None;
                        cx.notify();
                    }
                }
                if this.canvas.split_dragging {
                    if e.pressed_button == Some(MouseButton::Left) {
                        this.canvas_drag_split_to(e.position, cx);
                    } else {
                        this.canvas.split_dragging = false;
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _: &gpui::MouseUpEvent, _window, cx| {
                let mut changed = false;
                if this.quality_drag.take().is_some() {
                    changed = true;
                }
                if this.canvas.split_dragging {
                    this.canvas.split_dragging = false;
                    changed = true;
                }
                if changed {
                    cx.notify();
                }
            }))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _window, cx| {
                this.add_paths(paths.paths().to_vec(), cx);
            }))
            .on_drop(cx.listener(|this, path: &PathBuf, _window, cx| {
                this.add_paths(vec![path.clone()], cx);
            }));

        root = root
            .child(self.render_topbar(cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .child(self.render_main_column(window, cx))
                    .child(self.render_properties_panel(window, cx)),
            );

        if self.guide_open {
            root = root.child(self.render_guide_overlay(window, cx));
        }
        if self.overwrite_prompt.is_some() {
            root = root.child(self.render_overwrite_overlay(window, cx));
        }
        if external_drag && !self.guide_open && self.overwrite_prompt.is_none() {
            root = root.child(self.render_drag_cue(cx));
        }
        if let Some(toast) = &self.toast {
            let bg = match toast.tone {
                ToastTone::Info => 0x2a2f37,
                ToastTone::Warn => 0x4a3718,
                ToastTone::Error => 0x4a221c,
            };
            root = root.child(
                div()
                    .absolute()
                    .left(px(0.))
                    .right(px(0.))
                    .bottom(px(150.))
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .px(px(16.))
                            .py(px(9.))
                            .rounded(px(999.))
                            .bg(c(bg))
                            .border_1()
                            .border_color(c(LINE_STRONG))
                            .text_color(c(INK))
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .shadow_lg()
                            .child(toast.message.clone()),
                    ),
            );
        }
        root
    }
}

/* ───────────────────────────── Rendering: top bar ───────────────────────────── */

impl SqueezeApp {
    fn render_topbar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let target = self.settings.resolved_format();
        let mode_label = if self.settings.mode == Mode::Lossy { "Lossy" } else { "Lossless" };
        let recipe = format!("{} → {}  ·  {}", self.settings.format.label(), target.label(), mode_label);
        let count = self.items.len();
        let status_text = if self.saving {
            "Saving…".to_string()
        } else if self.batch.active {
            format!("Encoding {} / {}…", self.batch.done.min(self.batch.total), self.batch.total)
        } else if self.dirty {
            "Updating…".to_string()
        } else if count == 0 {
            "Ready".to_string()
        } else {
            format!("{count} image{} · Up to date", if count == 1 { "" } else { "s" })
        };

        let compare_label = if self.compare.status == CompareStatus::Running { "Comparing…" } else { "⇄  Compare formats" };
        let zip_label = if self.zip_busy { "Building ZIP…" } else { "↓  Download .zip" };
        let save_label = if self.saving { "Saving…" } else { "Save all to folders" };
        let can_compare = self.can_compare();
        let can_dl = self.can_download_all() && !self.zip_busy;
        let can_save = self.can_use_save_all() && !self.saving;

        let mut add_btn = ghost_btn("top-add", "＋  Add images")
            .h(px(32.))
            .px(px(12.))
            .text_size(px(11.5))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.pick_files(window, cx)));
        add_btn = add_btn.bg(c(SURFACE)).border_color(c(LINE_STRONG));

        let paste_btn = ghost_btn("top-paste", "Paste")
            .h(px(32.))
            .px(px(11.))
            .text_size(px(11.5))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.paste_image(window, cx)));

        let mut compare_btn = ghost_btn("compare-btn", compare_label).h(px(32.)).px(px(12.)).text_size(px(11.5));
        if can_compare {
            compare_btn = compare_btn.on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.start_compare(window, cx)));
        } else {
            compare_btn = compare_btn.opacity(0.4);
        }

        let guide_btn = ghost_btn("open-guide-top", "?  Guide")
            .h(px(32.))
            .px(px(11.))
            .text_size(px(11.5))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_guide(window, cx)));

        let mut zip_btn = ghost_btn("zip-btn", zip_label).h(px(32.)).px(px(12.)).text_size(px(11.5));
        if can_dl {
            zip_btn = zip_btn.on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.download_zip(window, cx)));
        } else {
            zip_btn = zip_btn.opacity(0.4);
        }

        let mut save_btn = accent_btn("save-all-btn", save_label).h(px(32.)).px(px(14.)).text_size(px(11.5));
        if can_save {
            save_btn = save_btn.on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.request_save_all(window, cx)));
        } else {
            save_btn = save_btn.opacity(0.4);
        }

        div()
            .flex_none()
            .h(px(50.))
            .w_full()
            .px(px(14.))
            .flex()
            .items_center()
            .gap(px(9.))
            .bg(c(DARK_HEAD))
            .border_b_1()
            .border_color(c(LINE))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .flex_none()
                    .child(
                        div()
                            .w(px(27.))
                            .h(px(27.))
                            .rounded(px(7.))
                            .bg(c(ACCENT))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(15.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(c(ACCENT_INK))
                            .child("S"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(0.))
                            .child(div().text_size(px(15.)).font_weight(FontWeight::BOLD).line_height(px(17.)).child("Squeeze"))
                            .child(div().font_family(MONO).text_size(px(7.5)).font_weight(FontWeight::BOLD).text_color(c(MUTED)).child("IMAGE STUDIO")),
                    ),
            )
            .child(
                div()
                    .ml(px(8.))
                    .h(px(30.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .rounded(px(8.))
                    .bg(c(PAPER_DEEP))
                    .border_1()
                    .border_color(c(LINE))
                    .child(div().w(px(6.)).h(px(6.)).rounded(px(999.)).bg(c(ACCENT)))
                    .child(div().font_family(MONO).text_size(px(10.)).font_weight(FontWeight::SEMIBOLD).text_color(c(INK_SOFT)).whitespace_nowrap().child(recipe)),
            )
            .child(
                div()
                    .ml(px(2.))
                    .text_size(px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c(MUTED))
                    .whitespace_nowrap()
                    .child(status_text),
            )
            .child(div().flex_1().min_w(px(4.)))
            .child(add_btn)
            .child(paste_btn)
            .child(compare_btn)
            .child(guide_btn)
            .child(zip_btn)
            .child(save_btn)
    }
}

/* ───────────────────────────── Rendering: properties panel (right) ───────────────────────────── */

impl SqueezeApp {
    fn render_properties_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scroll = self.rail_scroll.clone();
        let content = div()
            .flex()
            .flex_col()
            .px(px(16.))
            .pt(px(14.))
            .pb(px(26.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .mb(px(11.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .child(eyebrow("PROPERTIES"))
                            .child(div().text_size(px(17.)).font_weight(FontWeight::BOLD).line_height(px(21.)).child("Compression")),
                    )
                    .child(
                        div()
                            .id("reset-settings")
                            .px(px(7.))
                            .py(px(4.))
                            .rounded(px(6.))
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c(MUTED))
                            .cursor_pointer()
                            .hover(|s| s.bg(c(PAPER_DEEP)).text_color(c(INK)))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.reset_all(window, cx)))
                            .child("Reset"),
                    ),
            )
            .child(self.render_mode_switch(cx))
            .child(div().mt(px(14.)).child(eyebrow("OUTPUT FORMAT")))
            .child(self.render_format_grid(cx))
            .child(self.render_format_note())
            .when_some(self.render_alpha_warning(cx), |this, el| this.child(el))
            .child(self.render_format_panel(window, cx))
            .child(div().my(px(15.)).child(software_divider()))
            .child(self.render_resize_section(cx))
            .child(div().my(px(15.)).child(software_divider()))
            .child(self.render_output_section(window, cx));

        div()
            .w(px(356.))
            .flex_none()
            .h_full()
            .bg(c(SURFACE))
            .border_l_1()
            .border_color(c(LINE))
            .flex()
            .flex_col()
            .child(
                div()
                    .id("rail-scroll")
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .child(content),
            )
    }
}

/* ───────────────────────────── Rendering: canvas workspace ───────────────────────────── */

impl SqueezeApp {
    fn render_main_column(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .flex()
            .flex_col()
            .child(self.render_canvas_toolbar(window, cx))
            .child(self.render_canvas_stage(window, cx))
            .child(self.render_filmstrip(cx))
    }

    fn render_canvas_toolbar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_active = self.active_item().is_some();
        let active_id = self.canvas.active_id;

        /* Left: file name + dimensions / compression summary */
        let info = if let Some(item) = self.active_item() {
            let name = item.name.clone();
            let pending = item.pending || item.stale || self.dirty;
            let source = item.source.as_ref().map(|s| (s.width, s.height, s.size()));
            let result = item.result.clone();
            let res_error = item.result_error.clone();
            let load_failed = matches!(item.load, LoadState::Failed(_));
            let loading = matches!(item.load, LoadState::Loading);
            let holding = self.canvas.hold_original;

            let mut title_row = div().flex().items_center().gap(px(7.)).min_w(px(0.));
            title_row = title_row.child(
                div()
                    .min_w(px(0.))
                    .text_size(px(13.5))
                    .font_weight(FontWeight::BOLD)
                    .text_color(c(INK))
                    .truncate()
                    .child(name),
            );
            if let Some(res) = &result {
                if res.fallback {
                    title_row = title_row.child(chip("ORIGINAL KEPT", GOOD_BG, GOOD));
                } else {
                    title_row = title_row.child(chip(format!("{} · {}", res.target_format.label(), res.mode.label()), ACCENT_SOFT, 0x8fc4ff));
                }
            }
            if pending {
                title_row = title_row.child(chip("UPDATING…", 0x3a2c14, WARN));
            }
            if holding {
                title_row = title_row.child(chip("ORIGINAL PEEK", 0x3a2c14, WARN));
            }

            let mut sub_row = div().flex().items_center().gap(px(6.)).min_w(px(0.)).font_family(MONO).text_size(px(10.)).line_height(px(13.));
            if load_failed {
                sub_row = sub_row.child(div().text_color(c(BAD)).child("Could not read this image"));
            } else if let Some(err) = &res_error {
                sub_row = sub_row.child(div().text_color(c(BAD)).child(format!("Encode failed: {err}")));
            } else if let Some(res) = &result {
                if let Some((sw, sh, _)) = source {
                    let dims_changed = res.width != sw || res.height != sh;
                    if dims_changed {
                        sub_row = sub_row
                            .child(div().text_color(c(MUTED)).child(format!("{sw}×{sh}")))
                            .child(div().text_color(c(MUTED)).child("→"))
                            .child(div().text_color(c(LIME)).font_weight(FontWeight::BOLD).child(format!("{}×{} px", res.width, res.height)));
                    } else {
                        sub_row = sub_row.child(div().text_color(c(INK_SOFT)).font_weight(FontWeight::BOLD).child(format!("{}×{} px", res.width, res.height)));
                    }
                    sub_row = sub_row.child(div().text_color(c(MUTED)).child("·"));
                } else {
                    sub_row = sub_row.child(div().text_color(c(INK_SOFT)).child(format!("{}×{} px", res.width, res.height))).child(div().text_color(c(MUTED)).child("·"));
                }
                let delta = squeeze_codec::delta_percent(res.size(), res.original_size.max(1));
                let delta_color = if delta < 0 { GOOD } else if delta > 0 { BAD } else { INK_SOFT };
                sub_row = sub_row
                    .child(div().text_color(c(INK)).font_weight(FontWeight::BOLD).child(format_bytes(res.size())))
                    .child(div().text_color(c(delta_color)).font_weight(FontWeight::BOLD).child(format_delta(res.size(), res.original_size.max(1))))
                    .child(div().text_color(c(MUTED)).child(format!("was {}", format_bytes(res.original_size))));
                if res.flattened {
                    sub_row = sub_row.child(chip("ALPHA FLATTENED", WARN_BG, WARN));
                }
                if res.fallback {
                    sub_row = sub_row.child(div().text_color(c(MUTED)).child("kept original (smaller than target)"));
                }
            } else if let Some((sw, sh, size)) = source {
                sub_row = sub_row
                    .child(div().text_color(c(INK_SOFT)).font_weight(FontWeight::BOLD).child(format!("{sw}×{sh} px")))
                    .child(div().text_color(c(MUTED)).child("·"))
                    .child(div().text_color(c(MUTED)).child(format!("{} original", format_bytes(size))))
                    .child(div().text_color(c(MUTED)).child("·"))
                    .child(div().text_color(c(if pending { WARN } else { MUTED })).child(if pending { "compressing…" } else { "waiting" }));
            } else if loading {
                sub_row = sub_row.child(div().text_color(c(MUTED)).child("Reading image…"));
            } else {
                sub_row = sub_row.child(div().text_color(c(MUTED)).child("No preview yet"));
            }

            div().flex().flex_col().gap(px(3.)).min_w(px(0.)).flex_1().child(title_row).child(sub_row)
        } else {
            div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .flex_1()
                .child(div().text_size(px(13.5)).font_weight(FontWeight::BOLD).child("Canvas"))
                .child(div().font_family(MONO).text_size(px(10.)).text_color(c(MUTED)).child("No image selected"))
        };

        /* Right: view switch + zoom + download */
        let view = self.effective_view();
        let split_ok = self.split_available();
        let zoom_mode = self.canvas.zoom_mode;
        let fit_zoom = self.canvas_fit_zoom(window);
        let effective_zoom = if zoom_mode == ZoomMode::Fit { fit_zoom } else { self.canvas.zoom };

        let mut view_original = seg_button("view-original", "Original", view == CanvasView::Original, has_active);
        if has_active {
            view_original = view_original.on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.set_canvas_view(CanvasView::Original, window, cx)));
        }
        let mut view_split = seg_button("view-split", "Split", view == CanvasView::Split, has_active && split_ok);
        if has_active && split_ok {
            view_split = view_split.on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.set_canvas_view(CanvasView::Split, window, cx)));
        }
        let mut view_compressed = seg_button("view-compressed", "Compressed", view == CanvasView::Compressed, has_active);
        if has_active {
            view_compressed = view_compressed.on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.set_canvas_view(CanvasView::Compressed, window, cx)));
        }

        let view_group = div()
            .flex()
            .items_center()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(8.))
            .bg(c(PAPER_DEEP))
            .border_1()
            .border_color(c(LINE))
            .child(view_original)
            .child(view_split)
            .child(view_compressed);

        let zoom_enabled = has_active;
        let mut z_out = seg_button("zoom-out", "−", false, zoom_enabled);
        if zoom_enabled {
            z_out = z_out.on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.canvas_zoom_by(0.8, window, cx)));
        }
        let mut z_in = seg_button("zoom-in", "+", false, zoom_enabled);
        if zoom_enabled {
            z_in = z_in.on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.canvas_zoom_by(1.25, window, cx)));
        }
        let mut z_fit = seg_button("zoom-fit", "Fit", zoom_mode == ZoomMode::Fit, zoom_enabled);
        if zoom_enabled {
            z_fit = z_fit.on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.canvas_set_fit(window, cx)));
        }
        let actual_active = zoom_mode == ZoomMode::Actual && (self.canvas.zoom - 1.0).abs() < 0.005;
        let mut z_actual = seg_button("zoom-actual", "100%", actual_active, zoom_enabled);
        if zoom_enabled {
            z_actual = z_actual.on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.canvas_set_actual(window, cx)));
        }
        let zoom_group = div()
            .flex()
            .items_center()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(8.))
            .bg(c(PAPER_DEEP))
            .border_1()
            .border_color(c(LINE))
            .child(z_out)
            .child(
                div()
                    .min_w(px(50.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .font_family(MONO)
                    .text_size(px(10.5))
                    .font_weight(FontWeight::BOLD)
                    .text_color(c(if zoom_mode == ZoomMode::Fit { INK_SOFT } else { INK }))
                    .child(format!("{}%", (effective_zoom * 100.0).round().max(1.0) as i32)),
            )
            .child(z_in)
            .child(z_fit)
            .child(z_actual);

        let can_download_current = has_active
            && !self.saving
            && !self.dirty
            && self
                .active_item()
                .is_some_and(|i| i.result.is_some() && i.result_error.is_none() && !i.pending && !i.stale);
        let can_copy_current = can_download_current && !self.copy_busy;
        let mut copy_btn = div()
            .id("canvas-copy")
            .h(px(32.))
            .px(px(11.))
            .rounded(px(7.))
            .border_1()
            .border_color(c(LINE_STRONG))
            .bg(c(SURFACE))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(5.))
            .text_size(px(11.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(c(INK))
            .child(if self.copy_busy { "Copying…" } else { "Copy" });
        if can_copy_current {
            copy_btn = copy_btn.cursor_pointer().hover(|s| s.bg(c(0x2b323c)).border_color(c(INK_SOFT))).on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| this.copy_item_image(active_id, cx)));
        } else {
            copy_btn = copy_btn.opacity(0.35);
        }
        let mut dl_btn = div()
            .id("canvas-download")
            .h(px(32.))
            .px(px(11.))
            .rounded(px(7.))
            .border_1()
            .border_color(c(LINE_STRONG))
            .bg(c(SURFACE))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(5.))
            .text_size(px(11.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(c(INK))
            .child("↓")
            .child("Download");
        if can_download_current {
            dl_btn = dl_btn.cursor_pointer().hover(|s| s.bg(c(0x2b323c)).border_color(c(INK_SOFT))).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.download_item(active_id, window, cx)));
        } else {
            dl_btn = dl_btn.opacity(0.35);
        }

        div()
            .flex_none()
            .h(px(52.))
            .w_full()
            .px(px(14.))
            .flex()
            .items_center()
            .gap(px(10.))
            .bg(c(SURFACE2))
            .border_b_1()
            .border_color(c(LINE))
            .child(info)
            .child(div().flex().items_center().gap(px(7.)).flex_none().child(view_group).child(zoom_group).child(copy_btn).child(dl_btn))
    }

    fn render_canvas_empty(&mut self, cx: &mut Context<Self>) -> Div {
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(7.))
            .bg(c(DARK_STAGE))
            .child(
                div()
                    .w(px(64.))
                    .h(px(64.))
                    .mb(px(6.))
                    .rounded(px(16.))
                    .bg(c(SURFACE))
                    .border_1()
                    .border_color(c(LINE_STRONG))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(30.))
                    .text_color(c(ACCENT))
                    .child("＋"),
            )
            .child(div().text_size(px(22.)).font_weight(FontWeight::BOLD).text_color(c(INK)).child("Drop images to start"))
            .child(div().text_size(px(12.)).text_color(c(MUTED)).child("or choose files, paste from the clipboard — everything stays on this Mac."))
            .child(
                div()
                    .mt(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        accent_btn("hero-choose", "＋  Choose images")
                            .h(px(38.))
                            .px(px(18.))
                            .text_size(px(12.5))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.pick_files(window, cx))),
                    )
                    .child(
                        ghost_btn("hero-paste", "Paste image")
                            .h(px(38.))
                            .px(px(16.))
                            .text_size(px(12.5))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.paste_image(window, cx))),
                    ),
            )
            .child(
                div()
                    .mt(px(10.))
                    .font_family(MONO)
                    .text_size(px(9.5))
                    .text_color(c(MUTED))
                    .child("JPG · PNG · WEBP · AVIF · JXL · GIF · TIFF · BMP · SVG   —   ⌘V to paste"),
            )
    }

    fn render_canvas_stage(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let stage_bounds = self.stage_bounds.clone();
        let mut shell = div()
            .relative()
            .flex_1()
            .min_h(px(0.))
            .w_full()
            .overflow_hidden()
            .bg(c(DARK_STAGE))
            .child(
                canvas(
                    move |bounds, _window, _cx| {
                        stage_bounds.set(Some(bounds));
                    },
                    |_bounds, _state, _window, _cx| {},
                )
                .absolute()
                .top(px(0.))
                .left(px(0.))
                .right(px(0.))
                .bottom(px(0.)),
            );

        if self.active_item().is_none() {
            return shell.child(self.render_canvas_empty(cx)).into_any_element();
        }

        // Snapshot what we need so the active item borrow ends before closures use `cx`.
        let Some((item_id, pending, stale, result, result_error, result_version, load_loading, load_failed, load_error, source_dims, _source_size)) = self.active_item().map(|item| {
            let load_loading = matches!(item.load, LoadState::Loading);
            let (load_failed, load_error) = match &item.load {
                LoadState::Failed(err) => (true, Some(err.clone())),
                _ => (false, None),
            };
            (
                item.id,
                item.pending,
                item.stale,
                item.result.clone(),
                item.result_error.clone(),
                item.result_version,
                load_loading,
                load_failed,
                load_error,
                item.source.as_ref().map(|s| (s.width, s.height)),
                item.source.as_ref().map(|s| s.size()),
            )
        }) else {
            return shell.into_any_element();
        };

        let view = self.effective_view();
        let has_result = result.is_some() && result_error.is_none();
        let fallback = result.as_ref().is_some_and(|r| r.fallback);
        let busy = pending || stale || self.dirty;
        let holding_peek = self.canvas.hold_original && self.canvas.view != CanvasView::Original;

        let base_dims = self.canvas_base_dims().or(source_dims).unwrap_or((1, 1));
        let zoom_mode = self.canvas.zoom_mode;
        let fit_zoom = self.canvas_fit_zoom(window);
        let zoom = if zoom_mode == ZoomMode::Fit { fit_zoom } else { self.canvas.zoom };
        let disp_w = (base_dims.0.max(1) as f32 * zoom).max(1.0);
        let disp_h = (base_dims.1.max(1) as f32 * zoom).max(1.0);

        let orig_key = PreviewKey { item_id, original: true, version: 0 };
        let res_key = PreviewKey { item_id, original: false, version: result_version };
        let orig_img = self.canvas.cache.get(&orig_key).map(|p| p.image.clone());
        let res_img = self.canvas.cache.get(&res_key).map(|p| p.image.clone());
        let orig_err = self.canvas.errors.get(&orig_key).cloned();
        let res_err = self.canvas.errors.get(&res_key).cloned();

        // Recentre once the frame that needs to be centred has decoded.
        let view_ready_for_center = match view {
            CanvasView::Original => orig_img.is_some(),
            CanvasView::Compressed => {
                if has_result {
                    res_img.is_some()
                } else {
                    orig_img.is_some()
                }
            }
            CanvasView::Split => orig_img.is_some() && res_img.is_some(),
        };
        if self.canvas.pending_center && view_ready_for_center {
            if self.canvas.zoom_mode == ZoomMode::Actual {
                self.canvas_center_scroll(window);
            }
            self.canvas.pending_center = false;
        }

        let missing_primary = match view {
            CanvasView::Original => orig_img.is_none(),
            CanvasView::Compressed => {
                if has_result {
                    res_img.is_none()
                } else {
                    orig_img.is_none()
                }
            }
            CanvasView::Split => orig_img.is_none() || res_img.is_none(),
        };

        let needs_orig = matches!(view, CanvasView::Original | CanvasView::Split) || (view == CanvasView::Compressed && !has_result);
        let needs_res = matches!(view, CanvasView::Split) || (view == CanvasView::Compressed && has_result);
        let primary_error = if needs_res && res_err.is_some() {
            res_err.clone()
        } else if needs_orig && orig_err.is_some() {
            orig_err.clone()
        } else {
            None
        };

        let mut image_box = div()
            .relative()
            .flex_none()
            .w(px(disp_w))
            .h(px(disp_h))
            .bg(c(0x0a0c0f))
            .shadow_lg();

        match view {
            CanvasView::Original => {
                if let Some(arc) = orig_img.clone() {
                    image_box = image_box.child(img(arc).w(px(disp_w)).h(px(disp_h)).object_fit(ObjectFit::Fill));
                }
            }
            CanvasView::Compressed => {
                if has_result {
                    if let Some(arc) = res_img.clone() {
                        image_box = image_box.child(img(arc).w(px(disp_w)).h(px(disp_h)).object_fit(ObjectFit::Fill));
                    }
                } else if let Some(arc) = orig_img.clone() {
                    image_box = image_box.child(img(arc).w(px(disp_w)).h(px(disp_h)).object_fit(ObjectFit::Fill));
                }
            }
            CanvasView::Split => {
                if let (Some(orig_arc), Some(res_arc)) = (orig_img.clone(), res_img.clone()) {
                    let split_x = (disp_w * self.canvas.split_ratio).clamp(0.0, disp_w);
                    let right_w = (disp_w - split_x).max(0.0);
                    image_box = image_box
                        .child(
                            div()
                                .absolute()
                                .top(px(0.))
                                .left(px(0.))
                                .child(img(orig_arc).w(px(disp_w)).h(px(disp_h)).object_fit(ObjectFit::Fill)),
                        )
                        .child(
                            div()
                                .absolute()
                                .top(px(0.))
                                .left(px(split_x))
                                .w(px(right_w))
                                .h(px(disp_h))
                                .overflow_hidden()
                                .child(
                                    div()
                                        .absolute()
                                        .top(px(0.))
                                        .left(px(-split_x))
                                        .child(img(res_arc).w(px(disp_w)).h(px(disp_h)).object_fit(ObjectFit::Fill)),
                                ),
                        )
                        .child(
                            div()
                                .id("split-divider")
                                .absolute()
                                .top(px(0.))
                                .bottom(px(0.))
                                .left(px(split_x - 11.))
                                .w(px(22.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor(CursorStyle::ResizeLeftRight)
                                .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, window, cx| {
                                    this.focus_root(window, cx);
                                    this.canvas.split_dragging = true;
                                    this.canvas.dragging = None;
                                    cx.stop_propagation();
                                    cx.notify();
                                }))
                                .child(div().absolute().top(px(0.)).bottom(px(0.)).left(px(10.)).w(px(2.)).bg(c(PAPER_LIGHT)))
                                .child(
                                    div()
                                        .w(px(20.))
                                        .h(px(38.))
                                        .rounded(px(999.))
                                        .bg(c(PAPER_LIGHT))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .gap(px(2.))
                                        .shadow_lg()
                                        .child(div().w(px(1.5)).h(px(14.)).rounded(px(2.)).bg(c(0x1b1e23)))
                                        .child(div().w(px(1.5)).h(px(14.)).rounded(px(2.)).bg(c(0x1b1e23))),
                                ),
                        );
                }
            }
        }

        // Record the rendered image box for split-divider drag math.
        let image_bounds_cell = self.image_bounds.clone();
        image_box = image_box.child(
            canvas(
                move |bounds, _window, _cx| {
                    image_bounds_cell.set(Some(bounds));
                },
                |_bounds, _state, _window, _cx| {},
            )
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .right(px(0.))
            .bottom(px(0.)),
        );

        // View labels sit on the stage (not the image box) so they stay visible at 100% when the
        // picture is larger than the viewport and gets panned.
        let (stage_left_label, stage_right_label): (Option<Div>, Option<Div>) = match view {
            CanvasView::Split => (Some(overlay_pill("ORIGINAL", 0xffa94d)), Some(overlay_pill("COMPRESSED", LIME))),
            CanvasView::Original => {
                let label = if holding_peek { "ORIGINAL · PEEKING".to_string() } else { format!("ORIGINAL · {}×{} px", base_dims.0, base_dims.1) };
                (Some(overlay_pill(label, 0xffa94d)), None)
            }
            CanvasView::Compressed => {
                let label = if has_result {
                    if fallback {
                        "ORIGINAL KEPT · NOTHING SMALLER".to_string()
                    } else if let Some(res) = &result {
                        format!("COMPRESSED · {} · {}×{} px", res.target_format.label().to_uppercase(), res.width, res.height)
                    } else {
                        "COMPRESSED".to_string()
                    }
                } else {
                    "ORIGINAL · COMPRESSING…".to_string()
                };
                let dot = if has_result && !fallback { LIME } else { 0xffa94d };
                (Some(overlay_pill(label, dot)), None)
            }
        };

        // Loading / decode-error / compression placeholder over the image box.
        if missing_primary {
            let mut overlay = div()
                .absolute()
                .top(px(0.))
                .left(px(0.))
                .right(px(0.))
                .bottom(px(0.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .bg(alpha(0x0a0c0f, 0.82))
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c(INK_SOFT));
            if let Some(err) = primary_error {
                overlay = overlay
                    .child(div().text_color(c(INK)).child("Couldn’t decode this preview"))
                    .child(div().max_w(px(360.)).font_family(MONO).text_size(px(10.)).font_weight(FontWeight::NORMAL).text_color(c(MUTED)).child(err))
                    .child(
                        div()
                            .id("preview-retry")
                            .mt(px(4.))
                            .px(px(10.))
                            .py(px(5.))
                            .rounded(px(7.))
                            .bg(c(SURFACE))
                            .border_1()
                            .border_color(c(LINE_STRONG))
                            .text_color(c(INK))
                            .text_size(px(11.))
                            .cursor_pointer()
                            .hover(|s| s.bg(c(0x2b323c)))
                            .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                let item_id = this.canvas.active_id;
                                this.canvas.errors.retain(|k, _| k.item_id != item_id);
                                this.ensure_canvas_loads(cx);
                                cx.notify();
                            }))
                            .child("Retry"),
                    );
            } else if load_failed {
                overlay = overlay
                    .child(div().text_color(c(INK)).child("Couldn’t read this image"))
                    .child(div().max_w(px(380.)).font_family(MONO).text_size(px(10.)).font_weight(FontWeight::NORMAL).text_color(c(MUTED)).child(load_error.unwrap_or_default()));
            } else if load_loading {
                overlay = overlay.child("Reading image…");
            } else {
                overlay = overlay.child("Preparing preview…");
            }
            image_box = image_box.child(overlay);
        }

        if let Some(err) = &result_error {
            if missing_primary {
                // The encode error is already summarized in the toolbar; keep the in-canvas hint compact.
                image_box = image_box.child(
                    div()
                        .absolute()
                        .left(px(10.))
                        .right(px(10.))
                        .bottom(px(10.))
                        .px(px(9.))
                        .py(px(6.))
                        .rounded(px(7.))
                        .bg(c(BAD_BG))
                        .border_1()
                        .border_color(c(BAD))
                        .font_family(MONO)
                        .text_size(px(10.))
                        .text_color(c(BAD))
                        .child(format!("Encode failed: {err}")),
                );
            }
        }

        // Explicit content size (image + 32px breathing room, never smaller than the stage) so the
        // scroll area knows the real scrollable extent in both axes and can centre/pan at 100%.
        let (stage_w, stage_h) = self.canvas_stage_size(window);
        let content_w = (disp_w + 64.0).max(stage_w).max(1.0);
        let content_h = (disp_h + 64.0).max(stage_h).max(1.0);
        let content = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .w(px(content_w))
            .h(px(content_h))
            .when(zoom_mode == ZoomMode::Actual, |this| this.cursor(CursorStyle::OpenHand))
            .child(image_box);

        let scroll = self.canvas.scroll.clone();
        let scroll_stage = div()
            .id("canvas-stage")
            .relative()
            .size_full()
            .overflow_scroll()
            .track_scroll(&scroll)
            .bg(c(DARK_STAGE))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, e: &MouseDownEvent, _window, cx| {
                if this.canvas.zoom_mode == ZoomMode::Actual && !this.canvas.split_dragging {
                    this.canvas.dragging = Some((e.position, this.canvas.scroll.offset()));
                    cx.notify();
                }
            }))
            .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _window, cx| {
                if let Some((start, base)) = this.canvas.dragging {
                    if e.pressed_button.is_some() {
                        let dx = e.position.x.as_f32() - start.x.as_f32();
                        let dy = e.position.y.as_f32() - start.y.as_f32();
                        this.canvas.scroll.set_offset(point(px(base.x.as_f32() + dx), px(base.y.as_f32() + dy)));
                        cx.notify();
                    } else {
                        this.canvas.dragging = None;
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _: &gpui::MouseUpEvent, _window, cx| {
                if this.canvas.dragging.take().is_some() {
                    cx.notify();
                }
            }))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _: &gpui::MouseUpEvent, _window, cx| {
                if this.canvas.dragging.take().is_some() {
                    cx.notify();
                }
            }))
            .child(content);

        shell = shell.child(scroll_stage);

        // Fixed labels above the canvas (never clipped by panning).
        if let Some(label) = stage_left_label {
            shell = shell.child(div().absolute().top(px(10.)).left(px(10.)).child(label));
        }
        if let Some(label) = stage_right_label {
            shell = shell.child(div().absolute().top(px(10.)).right(px(10.)).child(label));
        }

        // Transient status badge while the active result catches up with the settings.
        if busy {
            let text = if has_result { "UPDATING PREVIEW…" } else { "COMPRESSING…" };
            shell = shell.child(
                div()
                    .absolute()
                    .top(px(10.))
                    .left(px(0.))
                    .right(px(0.))
                    .flex()
                    .justify_center()
                    .child(chip(text, 0x1c2d44, 0x9cc8ff)),
            );
        }

        if self.compare.status != CompareStatus::Idle {
            shell = shell.child(self.render_compare_panel(cx));
        }

        shell.into_any_element()
    }

    fn render_filmstrip(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.items.len();
        let mut row = div().flex().items_center().gap(px(8.)).px(px(14.)).py(px(12.)).min_w(relative(1.0));

        // Tiny label + Clear control at the start of the strip.
        let mut clear_btn = div()
            .id("clear-btn")
            .px(px(5.))
            .py(px(2.))
            .rounded(px(5.))
            .text_size(px(9.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(c(MUTED))
            .child("Clear");
        if count > 0 {
            clear_btn = clear_btn
                .cursor_pointer()
                .hover(|s| s.bg(c(BAD_BG)).text_color(c(BAD)))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.clear_all(window, cx)));
        } else {
            clear_btn = clear_btn.opacity(0.35);
        }
        row = row.child(
            div()
                .flex_none()
                .w(px(46.))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(2.))
                .child(eyebrow("IMAGES"))
                .child(div().font_family(MONO).text_size(px(15.)).font_weight(FontWeight::BOLD).line_height(px(17.)).text_color(c(INK_SOFT)).child(format!("{count}")))
                .child(clear_btn),
        );

        for idx in 0..count {
            row = row.child(self.render_film_item(idx, cx));
        }

        row = row.child(
            div()
                .id("film-add")
                .w(px(104.))
                .h(px(96.))
                .flex_none()
                .rounded(px(10.))
                .border_1()
                .border_color(c(LINE_STRONG))
                .bg(c(PAPER_DEEP))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(4.))
                .cursor_pointer()
                .text_color(c(INK_SOFT))
                .hover(|s| s.border_color(c(ACCENT)).text_color(c(INK)).bg(c(0x222831)))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.pick_files(window, cx)))
                .child(div().text_size(px(20.)).line_height(px(20.)).child("＋"))
                .child(div().text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).child("Add images")),
        );

        div()
            .flex_none()
            .h(px(132.))
            .w_full()
            .bg(c(SURFACE2))
            .border_t_1()
            .border_color(c(LINE))
            .child(div().id("filmstrip-scroll").size_full().overflow_x_scroll().child(row))
    }

    fn render_film_item(&mut self, idx: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let (id, name, selected, thumb, load_state, pending, stale, result, result_error, source_dims, source_size, planned_dims) = {
            let item = &self.items[idx];
            let planned = if self.validation.valid {
                item.source
                    .as_ref()
                    .and_then(|s| squeeze_codec::preview_plan(s, &self.settings).ok())
                    .map(|p| (p.out_w, p.out_h))
            } else {
                None
            };
            (
                item.id,
                item.name.clone(),
                item.id == self.canvas.active_id,
                item.thumb.clone(),
                item.load.clone(),
                item.pending,
                item.stale,
                item.result.clone(),
                item.result_error.clone(),
                item.source.as_ref().map(|s| (s.width, s.height)),
                item.source.as_ref().map(|s| s.size()),
                planned,
            )
        };
        let loading = matches!(load_state, LoadState::Loading);
        let failed = matches!(load_state, LoadState::Failed(_));
        let dirty = self.dirty && !pending;

        let res_ok = result.is_some() && result_error.is_none();
        let res_dims = result.as_ref().filter(|_| result_error.is_none()).map(|r| (r.width, r.height));
        let show_dims = if pending || stale || dirty {
            planned_dims.or(res_dims)
        } else {
            res_dims.or(planned_dims)
        };
        let changed_dims = source_dims.zip(show_dims).filter(|(a, b)| a != b).map(|(_, b)| b);

        // Status dot over the thumbnail
        let dot_color = if failed || result_error.is_some() {
            BAD
        } else if loading {
            MUTED
        } else if pending || stale || dirty {
            WARN
        } else if res_ok {
            GOOD
        } else {
            MUTED
        };

        let thumb_el: gpui::AnyElement = if let Some(arc) = thumb {
            img(arc).w(px(74.)).h(px(74.)).object_fit(ObjectFit::Cover).into_any_element()
        } else {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(18.))
                .font_weight(FontWeight::BOLD)
                .text_color(c(if failed { BAD } else { MUTED }))
                .child(if failed { "!" } else { "…" })
                .into_any_element()
        };

        let size_row = if failed || result_error.is_some() {
            div().flex().items_center().gap(px(4.)).text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(c(BAD)).child(if failed { "Could not read" } else { "Encode failed" })
        } else if let (Some(res), true) = (result.as_ref(), res_ok) {
            let orig = res.original_size.max(1);
            let pct = squeeze_codec::delta_percent(res.size(), orig);
            div()
                .flex()
                .items_center()
                .gap(px(5.))
                .child(div().font_family(MONO).text_size(px(11.5)).font_weight(FontWeight::BOLD).text_color(c(INK)).child(format_bytes(res.size())))
                .child(div().font_family(MONO).text_size(px(9.5)).font_weight(FontWeight::BOLD).text_color(c(if pct < 0 { GOOD } else if pct > 0 { BAD } else { MUTED })).child(format_delta(res.size(), orig)))
                .when(pending || stale, |this| this.child(div().text_size(px(9.5)).text_color(c(WARN)).child("…")))
        } else if loading {
            div().font_family(MONO).text_size(px(10.)).text_color(c(MUTED)).child("Reading…")
        } else if pending || stale || dirty {
            div().font_family(MONO).text_size(px(10.)).text_color(c(WARN)).child("Compressing…")
        } else {
            div().font_family(MONO).text_size(px(10.)).text_color(c(MUTED)).child(source_size.map(|s| format!("{} original", format_bytes(s))).unwrap_or_else(|| "Queued".into()))
        };

        // Third line: resolution, always showing the new size prominently when it changed.
        let dims_row = if let (Some((ow, oh)), Some((nw, nh))) = (source_dims, changed_dims) {
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .font_family(MONO)
                .text_size(px(9.))
                .line_height(px(12.))
                .whitespace_nowrap()
                .child(div().text_color(c(MUTED)).child(format!("{ow}×{oh}")))
                .child(div().text_color(c(MUTED)).child("→"))
                .child(div().text_color(c(LIME)).font_weight(FontWeight::BOLD).child(format!("{nw}×{nh} px")))
        } else if let Some((sw, sh)) = source_dims {
            div()
                .font_family(MONO)
                .text_size(px(9.))
                .line_height(px(12.))
                .text_color(c(MUTED))
                .whitespace_nowrap()
                .child(format!("{sw}×{sh} px"))
        } else {
            div()
                .font_family(MONO)
                .text_size(px(9.))
                .line_height(px(12.))
                .text_color(c(MUTED))
                .child("—")
        };

        let mut card = div()
            .id(("film-item", id))
            .relative()
            .flex_none()
            .w(px(242.))
            .h(px(96.))
            .rounded(px(10.))
            .border_1()
            .flex()
            .items_center()
            .gap(px(9.))
            .p(px(8.))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.select_item(id, window, cx)));
        card = if selected {
            card.bg(c(SURFACE)).border_color(c(ACCENT)).shadow_sm()
        } else {
            card.bg(c(PAPER_DEEP)).border_color(c(LINE)).hover(|s| s.bg(c(0x20252c)).border_color(c(LINE_STRONG)))
        };

        card.child(
            div()
                .relative()
                .flex_none()
                .w(px(76.))
                .h(px(76.))
                .rounded(px(7.))
                .overflow_hidden()
                .bg(c(DARK_STAGE))
                .border_1()
                .border_color(alpha(0xffffff, 0.08))
                .child(thumb_el)
                .child(
                    div()
                        .absolute()
                        .left(px(5.))
                        .bottom(px(5.))
                        .w(px(8.))
                        .h(px(8.))
                        .rounded(px(999.))
                        .bg(c(dot_color))
                        .border_1()
                        .border_color(c(0x0d0f12)),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(4.))
                .pr(px(4.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .min_w(px(0.))
                        .pr(px(12.))
                        .child(
                            div()
                                .min_w(px(0.))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::BOLD)
                                .line_height(px(14.))
                                .text_color(c(INK))
                                .truncate()
                                .child(name),
                        )
                        .when(res_ok && result.as_ref().is_some_and(|r| r.fallback), |this| this.child(div().flex_none().text_size(px(9.)).font_weight(FontWeight::BOLD).text_color(c(GOOD)).child("kept"))),
                )
                .child(size_row)
                .child(dims_row),
        )
        .child(
            div()
                .id(("film-remove", id))
                .absolute()
                .top(px(4.))
                .right(px(4.))
                .w(px(18.))
                .h(px(18.))
                .rounded(px(999.))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.))
                .line_height(px(12.))
                .text_color(c(MUTED))
                .cursor_pointer()
                .hover(|s| s.bg(c(BAD_BG)).text_color(c(BAD)))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.remove_item(id, window, cx);
                }))
                .child("×"),
        )
    }

    fn render_compare_panel(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = self.compare.mode;
        let current = self.settings.resolved_format();
        let running = self.compare.status == CompareStatus::Running;
        let before = self.compare.before;
        let formats = self.compare.formats.clone();
        let mut sorted = formats.clone();
        sorted.sort_by_key(|f| (if self.compare.errors.contains_key(f) { 1 } else { 0 }, *self.compare.totals.get(f).unwrap_or(&0)));
        let best = formats
            .iter()
            .filter(|f| !self.compare.errors.contains_key(f))
            .filter_map(|f| self.compare.totals.get(f).copied())
            .filter(|t| *t > 0)
            .min();
        let max_total = formats
            .iter()
            .filter_map(|f| self.compare.totals.get(f).copied())
            .max()
            .unwrap_or(before)
            .max(1);

        let mut rows = div().flex().flex_col().gap(px(3.));
        for format in sorted {
            let total = *self.compare.totals.get(&format).unwrap_or(&0);
            let failed = self.compare.errors.get(&format).cloned();
            let is_best = failed.is_none() && total > 0 && Some(total) == best;
            let is_current = format == current;
            let pct = if max_total > 0 { (total as f32 / max_total as f32).clamp(0.02, 1.0) } else { 0.02 };
            let cfg = self.compare.snapshot.as_ref().map(|s| s.config_summary(format, mode)).unwrap_or_default();
            let pct_delta = if before > 0 { squeeze_codec::delta_percent(total, before) } else { 0 };
            let (dbg, dfg) = delta_style(pct_delta);
            let tag: Option<Div> = if failed.is_some() {
                None
            } else if is_best {
                Some(chip("BEST", ACCENT, ACCENT_INK))
            } else if is_current {
                Some(chip("CURRENT", PAPER_DEEP, INK_SOFT))
            } else {
                None
            };
            let idx = Format::ALL.iter().position(|f| *f == format).unwrap_or(0);
            let use_btn = if failed.is_some() {
                ghost_btn(("compare-use", idx), "Failed").h(px(26.)).px(px(10.)).text_size(px(10.5)).opacity(0.4)
            } else if is_current {
                ghost_btn(("compare-use", idx), "Using").h(px(26.)).px(px(10.)).text_size(px(10.5)).opacity(0.55)
            } else {
                accent_btn(("compare-use", idx), "Use")
                    .h(px(26.))
                    .px(px(11.))
                    .text_size(px(10.5))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.use_compare_format(format, window, cx)))
            };

            let row = div()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(7.))
                .py(px(5.))
                .rounded(px(8.))
                .when(is_best, |this| this.bg(c(0x172b45)))
                .child(
                    div()
                        .w(px(154.))
                        .flex_none()
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(c(if failed.is_some() { BAD } else { INK }))
                                .child(if failed.is_some() { format!("{} · failed", format.label()) } else { format.label().to_string() }),
                        )
                        .child(div().font_family(MONO).text_size(px(8.)).line_height(px(10.)).text_color(c(MUTED)).truncate().child(cfg)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(30.))
                        .h(px(6.))
                        .rounded(px(99.))
                        .bg(c(PAPER_DEEP))
                        .overflow_hidden()
                        .child(div().h(px(6.)).w(relative(pct)).rounded(px(99.)).bg(c(if is_best { ACCENT } else { INK_SOFT }))),
                )
                .child(
                    div()
                        .w(px(70.))
                        .flex_none()
                        .text_right()
                        .font_family(MONO)
                        .text_size(px(11.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(c(INK))
                        .child(if failed.is_some() { "—".to_string() } else if total == 0 { "…".to_string() } else { format_bytes(total) }),
                )
                .child(
                    div()
                        .w(px(52.))
                        .flex_none()
                        .flex()
                        .justify_end()
                        .when(failed.is_none() && total > 0, |this| this.child(chip(format_delta(total, before), dbg, dfg))),
                )
                .child(div().w(px(54.)).flex_none().flex().justify_end().when_some(tag, |this, t| this.child(t)))
                .child(use_btn);
            rows = rows.child(row);
        }

        div()
            .absolute()
            .top(px(10.))
            .right(px(10.))
            .w(px(540.))
            .max_h(relative(0.78))
            .rounded(px(12.))
            .bg(c(SURFACE))
            .border_1()
            .border_color(c(LINE_STRONG))
            .shadow_lg()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(12.))
                    .py(px(9.))
                    .bg(c(DARK_HEAD))
                    .border_b_1()
                    .border_color(c(LINE))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .child(eyebrow("COMPARE FORMATS"))
                            .child(div().text_size(px(11.)).text_color(c(MUTED)).child(if running {
                                format!("Encoding {} image{} · {} / {}", self.compare.item_count, if self.compare.item_count == 1 { "" } else { "s" }, self.compare.done, self.compare.total)
                            } else {
                                format!("Real totals for {} image{} at the current crop / resize", self.compare.item_count, if self.compare.item_count == 1 { "" } else { "s" })
                            })),
                    )
                    .child(
                        div()
                            .id("compare-close")
                            .w(px(24.))
                            .h(px(24.))
                            .rounded(px(6.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(15.))
                            .text_color(c(INK_SOFT))
                            .cursor_pointer()
                            .hover(|s| s.bg(c(BAD_BG)).text_color(c(BAD)))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close_compare(window, cx)))
                            .child("×"),
                    ),
            )
            .child(
                div()
                    .id("compare-scroll")
                    .overflow_y_scroll()
                    .px(px(9.))
                    .py(px(8.))
                    .child(rows),
            )
    }

    fn render_drag_cue(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        // This overlay is the topmost occluding element while a drag is in progress, so it must
        // accept the drop itself — otherwise the drop MouseUp is swallowed by the overlay and the
        // root's on_drop handler never sees it.
        div()
            .id("drag-cue")
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .right(px(0.))
            .bottom(px(0.))
            .occlude()
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _window, cx| {
                this.add_paths(paths.paths().to_vec(), cx);
            }))
            .flex()
            .items_center()
            .justify_center()
            .bg(alpha(0x000000, 0.66))
            .child(
                div()
                    .px(px(34.))
                    .py(px(26.))
                    .rounded(px(16.))
                    .bg(c(SURFACE))
                    .border_1()
                    .border_color(c(ACCENT))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(5.))
                    .child(
                        div()
                            .w(px(46.))
                            .h(px(46.))
                            .mb(px(4.))
                            .rounded(px(12.))
                            .bg(c(ACCENT_SOFT))
                            .border_1()
                            .border_color(c(ACCENT))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(22.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(c(ACCENT))
                            .child("↓"),
                    )
                    .child(div().text_size(px(17.)).font_weight(FontWeight::BOLD).text_color(c(INK)).child("Drop images anywhere"))
                    .child(div().text_size(px(11.5)).text_color(c(MUTED)).child("They stay on this Mac — nothing is uploaded.")),
            )
    }
}


impl SqueezeApp {
    fn segmented_option(
        &self,
        id: (&'static str, usize),
        title: &'static str,
        subtitle: Option<&'static str>,
        active: bool,
        enabled: bool,
        cx: &mut Context<Self>,
        on_click: fn(&mut Self, &mut Window, &mut Context<Self>),
    ) -> Stateful<Div> {
        let mut el = div()
            .id(id)
            .flex_1()
            .min_h(px(38.))
            .px(px(6.))
            .py(px(6.))
            .rounded(px(10.))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(1.))
            .font_family(SANS)
            .text_size(px(12.5))
            .font_weight(FontWeight::BOLD);
        el = if active {
            el.bg(c(0x2c333d)).text_color(c(INK)).shadow_sm()
        } else {
            el.text_color(c(INK_SOFT)).hover(|s| s.text_color(c(INK)))
        };
        if enabled {
            el = el.cursor_pointer().on_click(cx.listener(move |this, _: &ClickEvent, window, cx| on_click(this, window, cx)));
        }
        el = el.child(title);
        if let Some(sub) = subtitle {
            el = el.child(
                div()
                    .text_size(px(10.))
                    .font_weight(FontWeight::NORMAL)
                    .text_color(if active { c(0x8fc4ff) } else { c(MUTED) })
                    .child(sub),
            );
        }
        el
    }

    fn render_mode_switch(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let lossy = self.settings.mode == Mode::Lossy;
        div()
            .child(eyebrow("MODE"))
            .child(
                div()
                    .mt(px(7.))
                    .p(px(3.))
                    .rounded(px(13.))
                    .bg(c(PAPER_DEEP))
                    .flex()
                    .gap(px(2.))
                    .child(self.segmented_option(("mode", 0), "Lossy", Some("Smallest files"), lossy, true, cx, |this, window, cx| this.set_mode(Mode::Lossy, window, cx)))
                    .child(self.segmented_option(("mode", 1), "Lossless", Some("Exact pixels"), !lossy, true, cx, |this, window, cx| this.set_mode(Mode::Lossless, window, cx))),
            )
    }

    fn render_format_grid(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut grid = div().mt(px(7.)).flex().flex_wrap().gap(px(7.));
        for format in Format::ALL {
            let active = self.settings.format == format;
            let available = format == Format::Auto || format.supports_mode(self.settings.mode);
            let mut tile = div()
                .id(("format-tile", Format::ALL.iter().position(|f| *f == format).unwrap_or(0)))
                .w(px(152.))
                .min_h(px(62.))
                .px(px(10.))
                .py(px(8.))
                .rounded(px(12.))
                .border_1()
                .flex()
                .flex_col()
                .justify_center()
                .gap(px(1.));
            tile = if active {
                tile.bg(c(ACCENT_SOFT)).border_color(c(ACCENT)).shadow_sm()
            } else if available {
                tile.bg(c(SURFACE2)).border_color(c(LINE)).hover(|s| s.bg(c(0x2a3039)).border_color(c(LINE_STRONG)))
            } else {
                tile.bg(c(SURFACE2)).border_color(c(LINE)).opacity(0.38)
            };
            if available {
                tile = tile
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.set_format(format, window, cx)));
            }
            let abbr_color = if active && available { c(0x8fc4ff) } else { c(MUTED) };
            tile = tile
                .child(div().font_family(MONO).text_size(px(9.)).font_weight(FontWeight::BOLD).text_color(abbr_color).child(format.tile()))
                .child(div().text_size(px(13.5)).font_weight(FontWeight::BOLD).text_color(if available { c(INK) } else { c(MUTED) }).child(format.label()))
                .child(div().text_size(px(10.)).text_color(c(MUTED)).line_height(px(13.)).child(format.blurb()));
            grid = grid.child(tile);
        }
        grid
    }

    fn render_format_note(&mut self) -> impl IntoElement {
        let mode = self.settings.mode;
        let (label, guide, dot) = if self.settings.format == Format::Auto {
            (
                "Auto → WebP".to_string(),
                format!("Using WebP {}. {}", mode.label(), Format::WebP.guide()),
                GOOD,
            )
        } else {
            let f = self.settings.format;
            (f.label().to_string(), f.guide().to_string(), match f {
                Format::Jxl => WARN,
                Format::Avif => BLUE,
                _ => GOOD,
            })
        };
        div()
            .mt(px(10.))
            .flex()
            .items_start()
            .gap(px(7.))
            .child(div().flex_none().mt(px(5.)).w(px(7.)).h(px(7.)).rounded(px(9.)).bg(c(dot)))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(px(11.5))
                    .line_height(px(17.))
                    .text_color(c(INK_SOFT))
                    .child(format!("{label} — {guide}")),
            )
    }

    fn render_alpha_warning(&mut self, _cx: &mut Context<Self>) -> Option<Div> {
        let alpha = self.alpha_count();
        let ready = self.ready_count();
        let (title, text) = self.settings.alpha_warning(alpha, ready)?;
        Some(
            div()
                .mt(px(10.))
                .p(px(10.))
                .rounded(px(12.))
                .bg(c(WARN_BG))
                .border_1()
                .border_color(c(WARN_LINE))
                .flex()
                .items_start()
                .gap(px(8.))
                .child(div().flex_none().mt(px(1.)).text_size(px(14.)).font_weight(FontWeight::BOLD).text_color(c(WARN)).child("⚠"))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().text_size(px(12.)).font_weight(FontWeight::BOLD).text_color(c(0xffd08a)).child(title))
                        .child(div().text_size(px(11.)).line_height(px(16.)).text_color(c(0xe3bd85)).child(text)),
                ),
        )
    }

    fn quality_hint(format: Format, q: u8) -> &'static str {
        match format {
            Format::Avif => match q {
                0..=35 => "Tiny files; visible softness is likely.",
                36..=50 => "Small files — good for thumbnails and previews.",
                51..=65 => "Balanced for photos — recommended range.",
                66..=80 => "High quality; noticeably larger files.",
                _ => "Near-transparent; big files. 100 is still lossy.",
            },
            Format::Jxl => match q {
                0..=55 => "Small files; visible loss on detailed photos.",
                56..=72 => "Good for quick sharing and web previews.",
                73..=88 => "Balanced for photos — recommended range.",
                _ => "High fidelity; larger files. Quality 100 is still lossy.",
            },
            _ => match q {
                0..=45 => "Tiny files; visible artifacts are likely.",
                46..=65 => "Small files — fine for thumbnails and previews.",
                66..=85 => "Balanced for web photos — recommended range.",
                86..=92 => "High quality; noticeably larger files.",
                _ => "Near-transparent; big files. 100 is still lossy.",
            },
        }
    }

    /// Value label + − / + buttons, a clickable segmented bar, and an optional hint.
    #[allow(clippy::too_many_arguments)]
    fn value_bar(
        &self,
        id: &'static str,
        label: &'static str,
        value: i32,
        ticks: &'static [i32],
        fine_step: i32,
        min: i32,
        max: i32,
        display: String,
        suffix: Option<&'static str>,
        hint: Option<&'static str>,
        cx: &mut Context<Self>,
        on_change: fn(&mut Self, i32, &mut Context<Self>),
    ) -> Div {
        let mut ticks_row = div().flex().items_center().gap(px(3.)).w_full();
        let n = ticks.len();
        for (idx, tick) in ticks.iter().enumerate() {
            let tick = *tick;
            let filled = if ticks[n - 1] == ticks[0] {
                value >= tick
            } else if ticks[0] == 0 && min == 0 {
                value >= tick
            } else {
                value >= tick
            };
            let is_current = (value - tick).abs() < (if n > 1 { ((ticks[n - 1] - ticks[0]) / (n as i32 - 1)).abs().max(1) } else { 1 });
            let h = if is_current && filled { 8. } else { 5. };
            let mut seg = div()
                .id((id, idx))
                .flex_1()
                .h(px(h))
                .rounded(px(99.))
                .cursor_pointer();
            seg = if filled {
                seg.bg(c(ACCENT)).hover(|s| s.bg(c(0x4a9dff)))
            } else {
                seg.bg(c(LINE)).hover(|s| s.bg(c(LINE_STRONG)))
            };
            ticks_row = ticks_row.child(
                seg.on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                    on_change(this, tick.clamp(min, max), cx);
                })),
            );
        }

        let mut header = div()
            .flex()
            .items_center()
            .justify_between()
            .w_full()
            .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(c(INK)).child(label));
        let dec = (value - fine_step).max(min);
        let inc = (value + fine_step).min(max);
        header = header.child(
            div()
                .flex()
                .items_center()
                .gap(px(5.))
                .child(
                    div()
                        .id((id, 9001usize))
                        .w(px(24.))
                        .h(px(24.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(7.))
                        .bg(c(PAPER_DEEP))
                        .text_color(c(INK_SOFT))
                        .font_weight(FontWeight::BOLD)
                        .cursor_pointer()
                        .hover(|s| s.bg(c(LINE)).text_color(c(INK)))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| on_change(this, dec, cx)))
                        .child("−"),
                )
                .child(
                    div()
                        .min_w(px(34.))
                        .h(px(22.))
                        .px(px(6.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(7.))
                        .bg(c(INK))
                        .text_color(c(PAPER))
                        .font_family(MONO)
                        .text_size(px(11.))
                        .font_weight(FontWeight::BOLD)
                        .child(display),
                )
                .child(
                    div()
                        .id((id, 9002usize))
                        .w(px(24.))
                        .h(px(24.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(7.))
                        .bg(c(PAPER_DEEP))
                        .text_color(c(INK_SOFT))
                        .font_weight(FontWeight::BOLD)
                        .cursor_pointer()
                        .hover(|s| s.bg(c(LINE)).text_color(c(INK)))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| on_change(this, inc, cx)))
                        .child("+"),
                ),
        );

        let mut out = div()
            .mt(px(12.))
            .w_full()
            .flex()
            .flex_col()
            .gap(px(5.))
            .child(header)
            .child(ticks_row);
        if let Some(suffix) = suffix {
            out = out.child(div().text_size(px(10.)).text_color(c(MUTED)).child(suffix));
        }
        if let Some(hint) = hint {
            out = out.child(div().text_size(px(11.)).line_height(px(15.)).text_color(c(MUTED)).child(hint));
        }
        out
    }

    /// Horizontal quality slider with a linked numeric text input.
    fn quality_control(
        &mut self,
        kind: QualityKind,
        label: &'static str,
        hint: Option<&'static str>,
        cx: &mut Context<Self>,
    ) -> Div {
        let value = kind.value(&self.settings);
        let (min, max) = kind.range();
        let ratio = ((value - min) as f32 / (max - min).max(1) as f32).clamp(0.0, 1.0);
        let field = self.quality_fields[kind.index()].clone();
        let bounds_cell = self.quality_bounds[kind.index()].clone();
        let dragging = self.quality_drag == Some(kind);

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(c(INK)).child(label))
            .child(div().w(px(58.)).flex_none().child(field));

        let track = div()
            .id(("quality-slider", kind.index()))
            .relative()
            .w_full()
            .h(px(26.))
            .mt(px(3.))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                this.focus_root(window, cx);
                this.quality_drag = Some(kind);
                this.quality_drag_to(kind, e.position, cx);
                cx.notify();
            }))
            .child(
                div()
                    .absolute()
                    .left(px(9.))
                    .right(px(9.))
                    .top(px(0.))
                    .bottom(px(0.))
                    .child(
                        div()
                            .absolute()
                            .left(px(0.))
                            .right(px(0.))
                            .top(px(10.))
                            .h(px(5.))
                            .rounded(px(999.))
                            .bg(c(LINE)),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(0.))
                            .top(px(10.))
                            .h(px(5.))
                            .w(relative(ratio))
                            .rounded(px(999.))
                            .bg(c(ACCENT)),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(relative(ratio))
                            .top(px(3.5))
                            .ml(px(-9.))
                            .w(px(18.))
                            .h(px(18.))
                            .rounded(px(999.))
                            .bg(c(if dragging { ACCENT } else { SURFACE }))
                            .border_2()
                            .border_color(c(if dragging { ACCENT_DEEP } else { INK }))
                            .shadow_sm()
                            .hover(|s| s.bg(c(ACCENT)).border_color(c(ACCENT_DEEP))),
                    )
                    .child(
                        canvas(
                            move |bounds, _window, _cx| {
                                bounds_cell.set(Some(bounds));
                            },
                            |_bounds, _state, _window, _cx| {},
                        )
                        .absolute()
                        .top(px(0.))
                        .left(px(0.))
                        .size_full(),
                    ),
            );

        let mut out = div()
            .mt(px(12.))
            .w_full()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(header)
            .child(track);
        if let Some(hint) = hint {
            out = out.child(div().text_size(px(11.)).line_height(px(15.)).text_color(c(MUTED)).child(hint));
        }
        out
    }

    fn option_pills(
        &self,
        id: &'static str,
        label: &'static str,
        options: &'static [(&'static str, i32)],
        current: i32,
        cx: &mut Context<Self>,
        on_change: fn(&mut Self, i32, &mut Context<Self>),
    ) -> Div {
        let mut row = div().flex().gap(px(5.)).flex_wrap();
        for (idx, (text, value)) in options.iter().enumerate() {
            let active = current == *value;
            let value = *value;
            let mut pill = div()
                .id((id, idx))
                .h(px(30.))
                .px(px(10.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(999.))
                .border_1()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .cursor_pointer();
            pill = if active {
                pill.bg(c(INK)).border_color(c(INK)).text_color(c(PAPER))
            } else {
                pill.bg(c(SURFACE2)).border_color(c(LINE)).text_color(c(INK_SOFT)).hover(|s| s.bg(c(0x2b323c)).border_color(c(LINE_STRONG)).text_color(c(INK)))
            };
            row = row.child(pill.on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| on_change(this, value, cx))).child(*text));
        }
        div()
            .mt(px(12.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).child(label))
            .child(row)
    }

    fn toggle_row(
        &self,
        id: &'static str,
        title: &'static str,
        description: &'static str,
        checked: bool,
        cx: &mut Context<Self>,
        on_toggle: fn(&mut Self, bool, &mut Context<Self>),
    ) -> Stateful<Div> {
        let mut box_el = div()
            .flex_none()
            .mt(px(1.))
            .w(px(16.))
            .h(px(16.))
            .rounded(px(5.))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(11.))
            .font_weight(FontWeight::BOLD);
        box_el = if checked {
            box_el.bg(c(ACCENT)).border_1().border_color(c(ACCENT)).text_color(c(ACCENT_INK)).child("✓")
        } else {
            box_el.bg(c(SURFACE)).border_1().border_color(c(LINE_STRONG))
        };
        div()
            .id((id, 0usize))
            .mt(px(11.))
            .flex()
            .items_start()
            .gap(px(8.))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| on_toggle(this, !checked, cx)))
            .child(box_el)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(c(INK)).line_height(px(16.)).child(title))
                    .child(div().text_size(px(11.)).line_height(px(15.)).text_color(c(MUTED)).child(description)),
            )
    }

    fn note_box(&self, text: impl Into<SharedString>) -> Div {
        div()
            .mt(px(12.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(div().text_size(px(11.5)).line_height(px(17.)).text_color(c(INK_SOFT)).child(text.into()))
    }

    fn render_format_panel(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let target = self.settings.resolved_format();
        let mode = self.settings.mode;
        let auto = self.settings.format == Format::Auto;
        let mut col = div().mt(px(14.)).flex().flex_col().w_full();
        if auto {
            let text = match mode {
                Mode::Lossless => "Auto uses WebP lossless with the settings below. Every decoded pixel is kept, including transparency.",
                Mode::Lossy => "Auto uses WebP (lossy) with the settings below. It is the best default for photos, screenshots and transparency.",
            };
            col = col.child(
                div()
                    .mb(px(12.))
                    .p(px(9.))
                    .rounded(px(10.))
                    .bg(c(SURFACE2))
                    .border_1()
                    .border_color(c(LINE))
                    .text_size(px(11.5))
                    .line_height(px(17.))
                    .text_color(c(INK_SOFT))
                    .child(text),
            );
        }
        match target {
            Format::WebP => col = col.child(self.render_webp_panel(mode, cx)),
            Format::Jpeg => col = col.child(self.render_jpeg_panel(cx)),
            Format::Avif => col = col.child(self.render_avif_panel(mode, cx)),
            Format::Jxl => col = col.child(self.render_jxl_panel(mode, cx)),
            Format::Png => col = col.child(self.render_png_panel(cx)),
            Format::Auto => {}
        }
        col
    }

    fn render_webp_panel(&mut self, mode: Mode, cx: &mut Context<Self>) -> impl IntoElement {
        let mut col = div().flex().flex_col();
        if mode == Mode::Lossy {
            col = col.child(self.quality_control(
                QualityKind::WebP,
                "Quality",
                Some(Self::quality_hint(Format::WebP, self.settings.webp_quality)),
                cx,
            ));
        }
        col = col.child(self.value_bar(
            "webp-method",
            "Effort · method",
            self.settings.webp_method as i32,
            &[0, 1, 2, 3, 4, 5, 6],
            1,
            0,
            6,
            format!("{}", self.settings.webp_method),
            Some("0 · fast  →  6 · smallest"),
            None,
            cx,
            |this, v, cx| {
                this.settings.webp_method = v.clamp(0, 6) as u8;
                this.settings_changed(320, cx);
            },
        ));

        if mode == Mode::Lossy {
            col = col.child(
                div()
                    .id(("webp-alpha-toggle", 0usize))
                    .mt(px(13.))
                    .pt(px(10.))
                    .border_t_1()
                    .border_color(c(LINE))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                        this.show_webp_alpha = !this.show_webp_alpha;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .w(px(15.))
                            .h(px(15.))
                            .rounded(px(5.))
                            .bg(c(PAPER_DEEP))
                            .flex()
                            .items_center()
                            .justify_center()
                            .font_family(MONO)
                            .text_size(px(11.))
                            .font_weight(FontWeight::BOLD)
                            .child(if self.show_webp_alpha { "−" } else { "+" }),
                    )
                    .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(c(INK_SOFT)).child("Transparency details")),
            );
            if self.show_webp_alpha {
                col = col.child(self.quality_control(
                    QualityKind::WebpAlpha,
                    "Alpha quality",
                    Some("100 keeps the alpha channel lossless. Lower values shrink transparency but may soften transparent edges."),
                    cx,
                ));
            }
            col = col.child(self.note_box("Lossy WebP keeps alpha in lossy or lossless form; alpha quality 100 is lossless."));
        } else {
            col = col.child(self.note_box("Lossless WebP stores every pixel exactly and keeps transparency. Effort trades encoding time for a smaller file."));
        }
        col
    }

    fn render_jpeg_panel(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut col = div().flex().flex_col();
        col = col
            .child(self.quality_control(
                QualityKind::Jpeg,
                "Quality",
                Some(Self::quality_hint(Format::Jpeg, self.settings.jpeg_quality)),
                cx,
            ))
            .child(self.option_pills(
                "jpeg-subsample",
                "Chroma subsampling",
                &[("Auto", 0), ("4:4:4 · best colour", 1), ("4:2:0 · smallest", 2)],
                match self.settings.jpeg_subsample {
                    JpegSubsample::Auto => 0,
                    JpegSubsample::Color444 => 1,
                    JpegSubsample::Color420 => 2,
                },
                cx,
                |this, v, cx| {
                    this.settings.jpeg_subsample = match v {
                        1 => JpegSubsample::Color444,
                        2 => JpegSubsample::Color420,
                        _ => JpegSubsample::Auto,
                    };
                    this.settings_changed(200, cx);
                },
            ))
            .child(self.toggle_row(
                "jpeg-progressive",
                "Progressive scan",
                "Loads in passes and is usually a little smaller.",
                self.settings.jpeg_progressive,
                cx,
                |this, v, cx| {
                    this.settings.jpeg_progressive = v;
                    this.settings_changed(160, cx);
                },
            ))
            .child(self.note_box("JPEG has no alpha channel. Images with transparency are flattened onto the matte colour in Output."));
        col
    }

    fn render_avif_panel(&mut self, mode: Mode, cx: &mut Context<Self>) -> impl IntoElement {
        let mut col = div().flex().flex_col();
        if mode == Mode::Lossy {
            col = col.child(self.quality_control(
                QualityKind::Avif,
                "Quality",
                Some(Self::quality_hint(Format::Avif, self.settings.avif_quality)),
                cx,
            ));
        }
        col = col.child(self.value_bar(
            "avif-speed",
            "Speed · encoder",
            self.settings.avif_speed as i32,
            &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
            1,
            0,
            10,
            format!("{}", self.settings.avif_speed),
            Some("0 · slowest, smallest  →  10 · fastest"),
            None,
            cx,
            |this, v, cx| {
                this.settings.avif_speed = v.clamp(0, 10) as u8;
                this.settings_changed(340, cx);
            },
        ));
        if mode == Mode::Lossy {
            col = col
                .child(self.option_pills(
                    "avif-subsample",
                    "Chroma subsampling",
                    &[("4:2:0 · smallest", 0), ("4:2:2 · balanced", 1), ("4:4:4 · best text", 2)],
                    match self.settings.avif_subsample {
                        AvifSubsample::Yuv420 => 0,
                        AvifSubsample::Yuv422 => 1,
                        AvifSubsample::Yuv444 => 2,
                    },
                    cx,
                    |this, v, cx| {
                        this.settings.avif_subsample = match v {
                            1 => AvifSubsample::Yuv422,
                            2 => AvifSubsample::Yuv444,
                            _ => AvifSubsample::Yuv420,
                        };
                        this.settings_changed(200, cx);
                    },
                ))
                .child(self.note_box("AVIF is encoded with native libavif/libaom. Usually the smallest format for photos; speed 6–8 is a good everyday range."));
        } else {
            col = col.child(self.note_box("Lossless AVIF runs at quality 100 with 4:4:4. RGB→YUV rounding can differ by ±1/255 on some pixels, and files are often larger than PNG, WebP or JPEG XL."));
        }
        col
    }

    fn render_jxl_panel(&mut self, mode: Mode, cx: &mut Context<Self>) -> impl IntoElement {
        let mut col = div().flex().flex_col();
        match mode {
            Mode::Lossy => {
                col = col
                    .child(self.quality_control(
                        QualityKind::Jxl,
                        "Quality",
                        Some(Self::quality_hint(Format::Jxl, self.settings.jxl_quality)),
                        cx,
                    ))
                    .child(self.option_pills(
                        "jxl-effort",
                        "Effort",
                        &[("6 · fast", 6), ("7 · balanced", 7), ("8 · smaller", 8), ("9 · slowest", 9)],
                        self.settings.jxl_effort as i32,
                        cx,
                        |this, v, cx| {
                            this.settings.jxl_effort = v.clamp(6, 9) as u8;
                            this.settings_changed(300, cx);
                        },
                    ))
                    .child(self.toggle_row(
                        "jxl-progressive",
                        "Progressive",
                        "Shows a rough image first while loading. Adds roughly 2–13% to the file.",
                        self.settings.jxl_progressive,
                        cx,
                        |this, v, cx| {
                            this.settings.jxl_progressive = v;
                            this.settings_changed(180, cx);
                        },
                    ))
                    .child(self.note_box("JPEG XL is slow at higher efforts. 6 is responsive for batches; 8–9 chase the last few percent. Chrome 155+, Firefox 158+ and Safari 17+ display it; Edge cannot yet."));
            }
            Mode::Lossless => {
                col = col
                    .child(self.option_pills(
                        "jxl-exact-effort",
                        "Exact lossless effort",
                        &[
                            ("2 · fastest", 2),
                            ("3 · fast", 3),
                            ("4 · quick", 4),
                            ("5 · moderate", 5),
                            ("6 · balanced", 6),
                            ("7 · small", 7),
                            ("8 · smaller", 8),
                            ("9 · slowest", 9),
                        ],
                        self.settings.jxl_exact_effort as i32,
                        cx,
                        |this, v, cx| {
                            this.settings.jxl_exact_effort = v.clamp(2, 9) as u8;
                            this.settings_changed(300, cx);
                        },
                    ))
                    .child(self.note_box("Exact lossless JPEG XL is usually the smallest lossless choice for photos. Effort 2–4 is quick; 7–9 is slower and smaller."));
            }
        }
        col
    }

    fn render_png_panel(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .child(self.option_pills(
                "png-level",
                "Optimisation level",
                &[("1 · fast", 1), ("2 · balanced", 2), ("3 · small", 3), ("4 · slowest", 4)],
                self.settings.png_level as i32,
                cx,
                |this, v, cx| {
                    this.settings.png_level = v.clamp(1, 4) as u8;
                    this.settings_changed(280, cx);
                },
            ))
            .child(self.toggle_row(
                "png-interlace",
                "Interlace",
                "Progressive display (Adam7). Usually produces a larger file.",
                self.settings.png_interlace,
                cx,
                |this, v, cx| {
                    this.settings.png_interlace = v;
                    this.settings_changed(180, cx);
                },
            ))
            .child(self.toggle_row(
                "png-optimise-alpha",
                "Optimise hidden RGB",
                "Allows RGB values under fully transparent pixels to change for better compression. Alpha and all visible pixels stay exact.",
                self.settings.png_optimise_alpha,
                cx,
                |this, v, cx| {
                    this.settings.png_optimise_alpha = v;
                    this.settings_changed(180, cx);
                },
            ))
            .child(self.note_box("PNG is always lossless. OxiPNG levels 3–4 can shave a few percent from screenshots and graphics at the cost of time."))
    }

    /* ───────────────────────────── resize section ───────────────────────────── */

    fn render_resize_section(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = self.settings.resize_mode;
        let mut col = div()
            .flex()
            .flex_col()
            .child(eyebrow("RESIZE"))
            .child(
                div()
                    .mt(px(7.))
                    .p(px(3.))
                    .rounded(px(13.))
                    .bg(c(PAPER_DEEP))
                    .flex()
                    .gap(px(2.))
                    .child(self.segmented_option(("resize-mode", 0), "Original", None, mode == ResizeMode::Original, true, cx, |this, window, cx| this.set_resize_mode(ResizeMode::Original, window, cx)))
                    .child(self.segmented_option(("resize-mode", 1), "Percent", None, mode == ResizeMode::Percent, true, cx, |this, window, cx| this.set_resize_mode(ResizeMode::Percent, window, cx)))
                    .child(self.segmented_option(("resize-mode", 2), "Dimensions", None, mode == ResizeMode::Dimensions, true, cx, |this, window, cx| this.set_resize_mode(ResizeMode::Dimensions, window, cx))),
            );

        if mode == ResizeMode::Percent {
            let mut chips = div().flex().items_center().gap(px(5.)).flex_wrap();
            for (idx, (label, value)) in [("25%", "25"), ("50%", "50"), ("75%", "75"), ("100%", "100")].iter().enumerate() {
                let active = self.percent_field.read(cx).value() == *value;
                let mut chip = div()
                    .id(("pct-preset", idx))
                    .h(px(30.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(999.))
                    .border_1()
                    .font_family(MONO)
                    .text_size(px(10.5))
                    .font_weight(FontWeight::BOLD)
                    .cursor_pointer();
                chip = if active {
                    chip.bg(c(INK)).border_color(c(INK)).text_color(c(PAPER))
                } else {
                    chip.bg(c(SURFACE)).border_color(c(LINE_STRONG)).text_color(c(INK_SOFT)).hover(|s| s.border_color(c(INK)).text_color(c(INK)))
                };
                chips = chips.child(chip.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.set_percent_preset(value, window, cx))).child(*label));
            }
            col = col
                .child(
                    div()
                        .mt(px(11.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(div().w(px(108.)).child(self.percent_field.clone()))
                        .child(div().font_family(MONO).text_size(px(12.)).font_weight(FontWeight::BOLD).text_color(c(MUTED)).child("%"))
                        .child(chips),
                )
                .child(div().mt(px(6.)).text_size(px(11.)).line_height(px(16.)).text_color(c(MUTED)).child("Scales every image by the same percentage, relative to its own size. 50% halves width and height in every image."));
        }

        if mode == ResizeMode::Dimensions {
            col = col
                .child(
                    div()
                        .mt(px(11.))
                        .flex()
                        .items_end()
                        .gap(px(7.))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).child("Width"))
                                .child(div().flex().items_center().gap(px(5.)).child(self.width_field.clone()).child(div().font_family(MONO).text_size(px(10.)).text_color(c(MUTED)).child("px"))),
                        )
                        .child(div().pb(px(10.)).font_family(MONO).text_size(px(13.)).text_color(c(MUTED)).child("×"))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).child("Height"))
                                .child(div().flex().items_center().gap(px(5.)).child(self.height_field.clone()).child(div().font_family(MONO).text_size(px(10.)).text_color(c(MUTED)).child("px"))),
                        ),
                )
                .child(div().mt(px(13.)).child(eyebrow("WHEN BOTH SIDES ARE SET")))
                .child(
                    div()
                        .mt(px(6.))
                        .flex()
                        .gap(px(6.))
                        .child(self.fit_tile(0, FitMode::Crop, "▣", cx))
                        .child(self.fit_tile(1, FitMode::Contain, "▢", cx))
                        .child(self.fit_tile(2, FitMode::Skew, "↔", cx)),
                )
                .child(div().mt(px(7.)).text_size(px(11.)).line_height(px(16.)).text_color(c(MUTED)).child(self.fit_hint(cx)));
        }

        if !self.validation.valid && mode != ResizeMode::Original {
            if let Some(msg) = &self.validation.message {
                col = col.child(
                    div()
                        .mt(px(9.))
                        .p(px(8.))
                        .rounded(px(10.))
                        .bg(c(BAD_BG))
                        .text_color(c(BAD))
                        .text_size(px(11.))
                        .line_height(px(15.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(msg.clone()),
                );
            }
        }

        if mode != ResizeMode::Original {
            col = col.child(self.toggle_row(
                "no-enlarge",
                "Don’t enlarge",
                "Never scale an image above its original pixel size.",
                self.settings.no_enlarge,
                cx,
                |this, v, cx| {
                    this.settings.no_enlarge = v;
                    this.settings_changed(180, cx);
                },
            ));
        }
        col
    }

    fn fit_tile(&mut self, idx: usize, fit: FitMode, glyph: &'static str, cx: &mut Context<Self>) -> Stateful<Div> {
        let active = self.settings.fit == fit;
        let mut tile = div()
            .id(("fit-tile", idx))
            .flex_1()
            .min_h(px(92.))
            .px(px(4.))
            .py(px(8.))
            .rounded(px(12.))
            .border_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(2.))
            .cursor_pointer()
            .text_align(gpui::TextAlign::Center);
        tile = if active {
            tile.bg(c(ACCENT_SOFT)).border_color(c(ACCENT)).shadow_sm()
        } else {
            tile.bg(c(SURFACE2)).border_color(c(LINE)).hover(|s| s.bg(c(0x2a3039)).border_color(c(LINE_STRONG)))
        };
        tile.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.set_fit(fit, window, cx)))
            .child(div().text_size(px(19.)).text_color(if active { c(0x8fc4ff) } else { c(MUTED) }).child(glyph))
            .child(div().text_size(px(12.)).font_weight(FontWeight::BOLD).text_color(c(INK)).child(fit.label()))
            .child(div().text_size(px(9.5)).line_height(px(12.5)).text_color(c(MUTED)).text_align(gpui::TextAlign::Center).child(fit.blurb()))
    }

    fn fit_hint(&self, cx: &App) -> String {
        let w_set = !self.width_field.read(cx).value().trim().is_empty();
        let h_set = !self.height_field.read(cx).value().trim().is_empty();
        if !w_set && !h_set {
            return "Enter a width and/or height. Leave one side blank and every image scales proportionally.".into();
        }
        if w_set != h_set {
            return format!(
                "Only {} is set, so images scale proportionally. Crop, Contain and Skew apply when both sides are set.",
                if w_set { "width" } else { "height" }
            );
        }
        self.settings.fit.hint().to_string()
    }

    /* ───────────────────────────── output section ───────────────────────────── */

    fn matte_swatch(&mut self, idx: usize, color: [u8; 3], cx: &mut Context<Self>) -> Stateful<Div> {
        let active = self.settings.matte == color;
        let mut sw = div()
            .id(("matte", idx))
            .w(px(22.))
            .h(px(22.))
            .rounded(px(999.))
            .bg(rgb(((color[0] as u32) << 16) | ((color[1] as u32) << 8) | color[2] as u32))
            .border_1()
            .cursor_pointer();
        sw = if active {
            sw.border_color(c(INK)).border_2()
        } else {
            sw.border_color(c(LINE_STRONG)).hover(|s| s.border_color(c(INK)))
        };
        sw.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            this.focus_root(window, cx);
            if this.settings.matte != color {
                this.settings.matte = color;
                this.settings_changed(220, cx);
            }
        }))
    }

    fn render_output_section(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut col = div()
            .flex()
            .flex_col()
            .child(eyebrow("OUTPUT"));

        if self.settings.resolved_format() == Format::Jpeg {
            let mut swatches = div().flex().items_center().gap(px(6.));
            for (idx, color) in [
                [255u8, 255, 255],
                [0, 0, 0],
                [246, 240, 228],
                [229, 231, 235],
                [207, 228, 245],
                [255, 217, 207],
            ]
            .into_iter()
            .enumerate()
            {
                swatches = swatches.child(self.matte_swatch(idx, color, cx));
            }
            col = col.child(
                div()
                    .mt(px(8.))
                    .p(px(10.))
                    .rounded(px(12.))
                    .bg(c(SURFACE2))
                    .border_1()
                    .border_color(c(LINE))
                    .flex()
                    .flex_col()
                    .gap(px(7.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).child("JPEG matte"))
                            .child(div().font_family(MONO).text_size(px(10.5)).text_color(c(INK_SOFT)).child(format!("#{}", hex_color(self.settings.matte)))),
                    )
                    .child(div().text_size(px(10.5)).text_color(c(MUTED)).child("Replaces transparency; also pads Contain output."))
                    .child(swatches),
            );
        }

        col = col.child(self.toggle_row(
            "keep-original",
            "Keep original if output is larger",
            "Off by default so your chosen format is always honoured. When on, keeps the source file if encoding would not make it smaller — only when no resize, crop, padding or alpha flattening happened.",
            self.settings.keep_original,
            cx,
            |this, v, cx| {
                this.settings.keep_original = v;
                this.settings_changed(160, cx);
            },
        ));

        col = col.child(
            div()
                .id("open-guide-output")
                .mt(px(13.))
                .flex()
                .items_center()
                .gap(px(6.))
                .cursor_pointer()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c(INK_SOFT))
                .hover(|s| s.text_color(c(INK)))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_guide(window, cx)))
                .child("ⓘ  Lossless, metadata & browser support →"),
        );
        col
    }
}

/* ───────────────────────────── Rendering: overlays ───────────────────────────── */

fn guide_h(text: &'static str) -> Div {
    div()
        .mt(px(6.))
        .font_family(DISPLAY)
        .text_size(px(20.))
        .font_weight(FontWeight::BOLD)
        .line_height(px(24.))
        .text_color(c(INK))
        .child(text)
}

fn guide_p(text: &'static str) -> Div {
    div()
        .text_size(px(12.5))
        .line_height(px(20.))
        .text_color(c(INK_SOFT))
        .child(text)
}

fn guide_bullet(text: &'static str) -> Div {
    div()
        .flex()
        .items_start()
        .gap(px(8.))
        .child(div().flex_none().mt(px(7.)).w(px(5.)).h(px(5.)).rounded(px(9.)).bg(c(ACCENT)))
        .child(div().flex_1().min_w(px(0.)).text_size(px(12.5)).line_height(px(20.)).text_color(c(INK_SOFT)).child(text))
}

fn guide_callout(text: &'static str) -> Div {
    div()
        .p(px(11.))
        .pl(px(13.))
        .rounded(px(11.))
        .bg(c(SURFACE2))
        .border_l_3()
        .border_color(c(ACCENT))
        .text_size(px(12.5))
        .line_height(px(20.))
        .text_color(c(INK_SOFT))
        .child(text)
}

impl SqueezeApp {
    fn render_guide_overlay(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let scroll = self.guide_scroll.clone();
        let header = div()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .px(px(24.))
            .py(px(16.))
            .border_b_1()
            .border_color(c(LINE))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(eyebrow("FIELD GUIDE"))
                    .child(div().font_family(DISPLAY).text_size(px(28.)).font_weight(FontWeight::BOLD).line_height(px(32.)).child("Formats, browsers & settings")),
            )
            .child(
                div()
                    .id("guide-close")
                    .w(px(32.))
                    .h(px(32.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(10.))
                    .text_size(px(19.))
                    .text_color(c(INK_SOFT))
                    .cursor_pointer()
                    .hover(|s| s.bg(c(PAPER_DEEP)).text_color(c(INK)))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close_guide(window, cx)))
                    .child("×"),
            );

        let mut body = div()
            .id("guide-scroll")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .track_scroll(&scroll)
            .px(px(26.))
            .py(px(16.))
            .flex()
            .flex_col()
            .gap(px(10.));

        body = body
            .child(guide_h("How Squeeze encodes — native desktop build"))
            .child(guide_p("Squeeze is a native Rust + GPUI desktop studio for batch image compression. It uses dedicated encoders: JPEG via jpeg-encoder (true chroma subsampling, progressive/baseline scans), WebP via bundled libwebp (lossy and true lossless, method and alpha quality), PNG via OxiPNG (lossless optimisation, interlace, hidden-RGB option), AVIF via native libavif/libaom (lossy and lossless, chroma subsampling, speed), and JPEG XL via native libjxl (lossy distance, exact lossless, effort, progressive). Every encoded buffer is checked for the right file signature before it becomes a result, and encoding/decoding happens in background threads so the UI stays responsive."))
            .child(guide_h("Format matrix"))
            .child(guide_format_row("JPG", "JPEG", "Lossy only · no alpha — flattened onto the matte", "Every browser and image viewer. Universal fallback; older compression than WebP/AVIF/JXL."))
            .child(guide_format_row("WEBP", "WebP", "Lossy + lossless · alpha preserved (alpha quality 100 = lossless alpha)", "Chrome 32+, Edge 18+, Firefox 65+, Safari 14+. Effectively every current browser. The Auto default."))
            .child(guide_format_row("AVIF", "AVIF", "Lossy + lossless · alpha preserved", "Chrome 85+, Edge 121+, Firefox 93+, Safari 16.4+. Smallest lossy photos. Lossless AVIF is large and RGB→YUV rounding can differ by ±1/255 on some pixels."))
            .child(guide_format_row("JXL", "JPEG XL", "Lossy + exact lossless · alpha preserved · progressive option", "Chrome 155+, Firefox 158+, Safari 17+ (still images only); Edge does not display it yet. Excellent lossless and high-fidelity compression. Use a fallback on public sites."))
            .child(guide_format_row("PNG", "PNG", "Lossless only · alpha preserved", "Universal. Usually best for screenshots, diagrams, flat colours and sharp text; usually much larger than WebP/JXL for photographic lossless."))
            .child(guide_callout("WebP, not WebM. WebM (.webm) is a video container (VP8/VP9/AV1 video + audio); it isn’t a still-image target. The still-image format with the similar name is WebP (.webp). JPG and JPEG are the same format; JPEG XL (.jxl) is a completely different, much newer codec. JP2/JPEG 2000 is not built in here."))
            .child(guide_h("Settings that matter"))
            .child(guide_p("Quality (lossy): 75–85 is the sweet spot for JPEG, WebP and JPEG XL; AVIF uses a different scale where 50–65 is comparable. Above ~90 file size climbs steeply for little visible gain. Quality 100 is never lossless for JPEG, AVIF or lossy WebP — use Lossless mode instead. Chroma subsampling: 4:2:0 is smallest and fine for photos; 4:4:4 keeps coloured text, logos and sharp red/blue edges clean. Effort/speed: WebP method (0–6), OxiPNG level (1–4) and AVIF speed (0–10) trade time for a few percent. JPEG XL effort 6 is responsive for batches; 8–9 and lossless 7–9 are for when small size matters more than waiting. Progressive JPEG loads in passes and is usually slightly smaller; progressive JPEG XL adds about 2–13%. PNG interlace usually makes files larger. Resizing usually saves far more than nudging quality: halving both dimensions cuts pixel count to 25%."))
            .child(guide_h("What “lossless” does — and doesn’t — mean"))
            .child(guide_bullet("Lossless means no compression loss after decoding the source image into an 8-bit sRGB bitmap. It is not a byte-for-byte copy of the original file."))
            .child(guide_bullet("Metadata is stripped: EXIF (including GPS), XMP, ICC colour profiles, thumbnails. Orientation is applied so images stay upright."))
            .child(guide_bullet("Colour is normalised: 16-bit PNG, Display P3 / wide-gamut and HDR inputs become 8-bit sRGB. The difference is usually invisible, but technically a change."))
            .child(guide_bullet("Animated GIF, APNG, WebP and AVIF inputs become a still image from the first frame."))
            .child(guide_bullet("PNG, WebP lossless and JPEG XL exact are pixel-exact in this Rust build (verified by tests, including alpha). Lossless AVIF is YUV 4:4:4 at quality 100; fixed-point RGB→YUV→RGB can differ by ±1/255 on some pixels."))
            .child(guide_bullet("PNG “Optimise hidden RGB” only changes RGB values under fully transparent pixels; alpha and every visible pixel stay exact. Re-encoding a JPEG to lossless PNG keeps the decoder’s pixels but usually makes the file 5–10× larger."))
            .child(guide_p("Keep original if output is larger is off by default so an explicit format choice is always honoured. Turn it on and, when no resize/crop/padding/flattening happened, Squeeze keeps the original file if encoding would not make it smaller."))
            .child(guide_h("Transparency and alpha loss"))
            .child(guide_p("JPEG cannot store transparency — there is no alpha channel in the format. If you choose JPEG for an image with transparency, every semi-transparent pixel is blended onto the selected matte colour and fully transparent areas become solid matte. Soft shadows and anti-aliased edges survive only as blends against that colour. The properties panel warns before this happens and the matte is also used for Contain padding. WebP, AVIF, JPEG XL and PNG preserve alpha, including in Contain padding, which stays transparent for those formats. In lossy WebP, alpha quality 100 (the default) keeps the alpha channel lossless; lowering it compresses transparency lossily and can soften edges. Lossy AVIF keeps alpha at lossless quality."))
            .child(guide_h("Real sizes, comparison and full-size review"))
            .child(guide_p("Every size shown is the actual byte length of the encoded file for the current recipe — not a model or a guess. Sizes refresh shortly after you change a setting. Quality controls pair a slider with a linked number field: drag for quick exploration or type an exact value. Each file in the bottom filmstrip shows its size and, whenever resizing changes it, its new resolution (old → new px); the canvas toolbar repeats the new dimensions. Click any filmstrip thumbnail (or use ← / →) to show it on the canvas. The canvas toolbar flips between Original, Split and Compressed: Split draws the original on the left and the compressed result on the right with a draggable centre divider so you can wipe between them. It opens at 100% (one image pixel per screen pixel, centred); switch to Fit to see the whole image, use + / − to zoom, drag to pan when zoomed, or hold Space to peek at the original. Copy (or ⌘C) puts the compressed image on the clipboard for pasting into other apps, and Download saves it to a file. Compare formats encodes the whole batch with every compatible format using the current geometry and each format’s saved settings, then shows real totals so you can pick the winner with one click."))
            .child(guide_h("Saving: next to originals, overwrite warnings, ZIP"))
            .child(guide_p("Save all to folders writes every result directly beside its source image, with no per-file dialog. Same-format results go back to the original path and therefore replace the original file; when that (or any other existing target, such as a pre-existing .webp) would be overwritten, a warning dialog lists how many files will be replaced and requires confirmation. Different-extension results are stored in the same folder under the new extension (photo.jpg → photo.webp) and need no dialog unless that file already exists. Kept-original files are left untouched. Two inputs that map to the same target are de-duplicated with -2, -3. Images pasted from the clipboard have no folder, so they are saved to ~/Downloads (or ~/Squeeze if there is no Downloads folder). Download .zip or the Download button above the canvas still lets you choose any destination with a standard save dialog; ZIP entries use the -min suffix so they never clash with originals."))
            .child(guide_h("Credits"))
            .child(guide_p("Rust + GPUI (Zed’s GPU-accelerated UI framework). Codecs: jpeg-encoder (IJG/MIT/Apache), libwebp (BSD-3 via webp crate), OxiPNG (MIT), libavif/libaom (BSD), libjxl (BSD-3) from Homebrew. Build needs pkg-config plus Homebrew libavif and jpeg-xl: brew install libavif jpeg-xl. Package as a macOS app with scripts/package-macos.sh."));

        div()
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .right(px(0.))
            .bottom(px(0.))
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(alpha(0x000000, 0.62))
            .child(
                div()
                    .w(relative(0.72))
                    .h(relative(0.92))
                    .flex()
                    .flex_col()
                    .rounded(px(22.))
                    .bg(c(SURFACE))
                    .border_1()
                    .border_color(c(LINE))
                    .shadow_lg()
                    .overflow_hidden()
                    .child(header)
                    .child(body),
            )
            .into_any_element()
    }

    fn render_overwrite_overlay(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(prompt) = &self.overwrite_prompt else {
            return div().into_any_element();
        };
        let count = prompt.plan.collisions.len();
        let write_count = prompt.plan.writes.len();
        let skipped = prompt.plan.skipped;
        let shown: Vec<String> = prompt.plan.collisions.iter().take(5).map(|p| p.display().to_string()).collect();
        let more = count.saturating_sub(shown.len());

        let mut list = div()
            .mt(px(10.))
            .p(px(10.))
            .rounded(px(11.))
            .bg(c(SURFACE2))
            .border_1()
            .border_color(c(LINE))
            .flex()
            .flex_col()
            .gap(px(4.));
        for path in &shown {
            list = list.child(div().font_family(MONO).text_size(px(10.5)).line_height(px(15.)).text_color(c(INK_SOFT)).child(path.clone()));
        }
        if more > 0 {
            list = list.child(div().text_size(px(11.)).text_color(c(MUTED)).child(format!("…and {more} more file{}.", if more == 1 { "" } else { "s" })));
        }

        div()
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .right(px(0.))
            .bottom(px(0.))
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(alpha(0x000000, 0.64))
            .child(
                div()
                    .w(px(570.))
                    .rounded(px(20.))
                    .bg(c(SURFACE))
                    .border_1()
                    .border_color(c(WARN_LINE))
                    .shadow_lg()
                    .p(px(22.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                div()
                                    .w(px(34.))
                                    .h(px(34.))
                                    .flex_none()
                                    .rounded(px(999.))
                                    .bg(c(WARN_BG))
                                    .border_1()
                                    .border_color(c(WARN_LINE))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(18.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(c(WARN))
                                    .child("!"),
                            )
                            .child(div().font_family(DISPLAY).text_size(px(25.)).font_weight(FontWeight::BOLD).line_height(px(28.)).child(format!("Overwrite {count} existing file{}?", if count == 1 { "" } else { "s" }))),
                    )
                    .child(
                        div()
                            .mt(px(10.))
                            .text_size(px(12.5))
                            .line_height(px(20.))
                            .text_color(c(INK_SOFT))
                            .child(format!(
                                "Save all to folders writes {write_count} result{} next to the source images. {} same-format or pre-existing target{} will be replaced in place. This cannot be undone.",
                                if write_count == 1 { "" } else { "s" },
                                if count == 1 { "1 file".to_string() } else { format!("{count} files") },
                                if count == 1 { "" } else { "s" }
                            )),
                    )
                    .child(list)
                    .when(skipped > 0, |this| this.child(div().mt(px(8.)).text_size(px(11.)).text_color(c(MUTED)).child(format!("{skipped} kept-original file{} will be left untouched.", if skipped == 1 { "" } else { "s" }))))
                    .child(
                        div()
                            .mt(px(14.))
                            .text_size(px(11.5))
                            .line_height(px(17.))
                            .text_color(c(MUTED))
                            .child("Different-extension outputs are saved beside the originals rather than replacing them. If you don’t want to replace these files, cancel and change the format or enable “Keep original if output is larger”."),
                    )
                    .child(
                        div()
                            .mt(px(18.))
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                ghost_btn("overwrite-cancel", "Cancel")
                                    .h(px(38.))
                                    .px(px(16.))
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.cancel_overwrite(window, cx))),
                            )
                            .child(
                                div()
                                    .id("overwrite-confirm")
                                    .h(px(38.))
                                    .px(px(16.))
                                    .rounded(px(999.))
                                    .bg(c(0xc23c2f))
                                    .text_color(c(0xffffff))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::BOLD)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(c(0xd94d3f)))
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.confirm_overwrite(window, cx)))
                                    .child(format!("Overwrite {count} file{}", if count == 1 { "" } else { "s" })),
                            ),
                    ),
            )
            .into_any_element()
    }

}

fn guide_format_row(pill: &'static str, name: &'static str, capabilities: &'static str, support: &'static str) -> Div {
    div()
        .flex()
        .items_start()
        .gap(px(10.))
        .px(px(10.))
        .py(px(8.))
        .rounded(px(11.))
        .bg(c(SURFACE2))
        .border_1()
        .border_color(c(LINE))
        .child(chip(pill, INK, PAPER).flex_none().mt(px(1.)))
        .child(
            div()
                .w(px(96.))
                .flex_none()
                .text_size(px(12.5))
                .font_weight(FontWeight::BOLD)
                .text_color(c(INK))
                .child(name),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(11.5))
                .line_height(px(17.))
                .text_color(c(INK_SOFT))
                .child(capabilities),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(11.5))
                .line_height(px(17.))
                .text_color(c(MUTED))
                .child(support),
        )
}

/// Turn the `file://` URLs delivered by macOS Apple Events into local paths.
fn urls_to_paths(urls: Vec<String>) -> Vec<PathBuf> {
    urls.into_iter()
        .filter_map(|raw| {
            match url::Url::parse(&raw) {
                Ok(url) if url.scheme() == "file" => url.to_file_path().ok(),
                // Not a URL (or a non-file URL): ignore rather than treating it as a path.
                Ok(_) => None,
                Err(_) => {
                    let path = PathBuf::from(&raw);
                    (!raw.is_empty() && path.exists()).then_some(path)
                }
            }
        })
        .collect()
}

/// Launch the Squeeze desktop window.
pub fn run() {
    let (open_tx, open_rx) = unbounded::<Vec<PathBuf>>();
    let app = application();
    app.on_open_urls(move |urls| {
        let paths = urls_to_paths(urls);
        if !paths.is_empty() {
            let _ = open_tx.send_blocking(paths);
        }
    });
    app.run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1380.), px(900.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Squeeze — Image Studio".into()),
                    ..Default::default()
                }),
                window_min_size: Some(size(px(1080.), px(700.))),
                ..Default::default()
            },
            move |window, cx| {
                let app = cx.new(|cx| SqueezeApp::new(window, open_rx, cx));
                app
            },
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
