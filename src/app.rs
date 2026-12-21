//! macOS app shell: tao window/event loop, wry WKWebView, cache-only custom protocol,
//! typed IPC bridge, and the single ReaderWorker thread.

use crate::content::normalize_section;
use crate::core::*;
use crate::formats::{open_publication, OPENABLE_EXTENSIONS};
use crate::library::Library;
use crate::media::{classify_image, display_derivative};
use muda::accelerator::{Accelerator, Code, Modifiers};
use muda::{AboutMetadata, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tao::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize};
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::window::{Window, WindowBuilder};
use wry::http::Request;
use wry::http::{header::CONTENT_TYPE, Response};
use wry::{NewWindowResponse, WebView, WebViewBuilder};

const INDEX_HTML: &str = include_str!("../frontend/index.html");
const READER_CSS: &str = include_str!("../frontend/css/reader.css");
const MAIN_JS: &str = include_str!("../frontend/js/main.js");
const PAGE_GEOMETRY_JS: &str = include_str!("../frontend/js/page-geometry.js");
const CODE_HIGHLIGHT_JS: &str = include_str!("../frontend/js/code-highlight.js");
// Bundled OFL fonts, WOFF2-compressed to keep the binary small
// (see frontend/fonts/LICENSE-*.txt).
const FONT_WENKAI: &[u8] = include_bytes!("../frontend/fonts/LXGWWenKaiScreen.woff2");
const FONT_SOURCE_SERIF: &[u8] = include_bytes!("../frontend/fonts/SourceHanSerifCN-Regular.woff2");
const FONT_LATIN_SERIF_REGULAR: &[u8] = include_bytes!("../frontend/fonts/SourceSerif4-Regular.woff2");
const FONT_LATIN_SERIF_ITALIC: &[u8] = include_bytes!("../frontend/fonts/SourceSerif4-It.woff2");
const FONT_LATIN_SERIF_BOLD: &[u8] = include_bytes!("../frontend/fonts/SourceSerif4-Bold.woff2");
const FONT_LATIN_SERIF_BOLD_ITALIC: &[u8] = include_bytes!("../frontend/fonts/SourceSerif4-BoldIt.woff2");

const CSP: &str = "default-src 'none'; script-src 'self' reader:; style-src 'self' reader: 'unsafe-inline'; img-src 'self' reader:; font-src 'self' reader:; media-src 'self' reader:; connect-src 'none'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; worker-src 'none'; manifest-src 'none'";

fn hex_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let hex = hex.trim().strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    Some((
        u8::from_str_radix(&hex[0..2], 16).ok()?,
        u8::from_str_radix(&hex[2..4], 16).ok()?,
        u8::from_str_radix(&hex[4..6], 16).ok()?,
    ))
}


#[derive(Debug, Clone, Deserialize)]
struct CapturePlan {
    output_dir: String,
    #[serde(default = "capture_default_settle_ms")]
    settle_ms: u64,
    jobs: Vec<CaptureJob>,
}

fn capture_default_settle_ms() -> u64 {
    260
}

#[derive(Debug, Clone, Deserialize)]
struct CaptureJob {
    id: String,
    width: u32,
    height: u32,
    section: u32,
    #[serde(default)]
    settings: Option<Value>,
    #[serde(default)]
    pages: Option<Vec<u32>>,
}

struct CaptureCurrent {
    token: String,
    metrics_rel: String,
    pages: Vec<u32>,
    page_cursor: usize,
    screenshots: Vec<String>,
}

enum CapturePhase {
    WaitBook { started: Instant },
    Resize { started: Instant },
    Preparing { started: Instant, deadline: Instant },
    WaitSettle { until: Instant },
    WaitMetrics { started: Instant },
    GotoWait { until: Instant, page: u32, started: Instant },
    SnapshotArm { until: Instant, page: u32 },
    SnapshotWait { page: u32, path: PathBuf },
    NextPage,
}

#[derive(Clone, Copy)]
enum CaptureStep {
    WaitBook(Instant),
    Resize(Instant),
    Preparing(Instant, Instant),
    WaitSettle(Instant),
    WaitMetrics(Instant),
    GotoWait(Instant, u32, Instant),
    SnapshotArm(Instant, u32),
    SnapshotWait,
    NextPage,
}

struct CaptureHarness {
    plan: CapturePlan,
    output_dir: PathBuf,
    job_idx: usize,
    token_seq: u64,
    phase: CapturePhase,
    current: Option<CaptureCurrent>,
    completed: Vec<Value>,
    eval_slot: Arc<Mutex<Option<String>>>,
    eval_inflight: bool,
    snap_slot: Arc<Mutex<Option<Result<Vec<u8>, String>>>>,
    snap_inflight: bool,
    last_poll: Option<Instant>,
    frontend_ready: bool,
}

impl CaptureHarness {
    fn load(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let text = std::fs::read_to_string(path)?;
        let plan: CapturePlan = serde_json::from_str(&text)?;
        if plan.jobs.is_empty() {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "capture plan has no jobs").into());
        }
        let output_dir = PathBuf::from(&plan.output_dir);
        std::fs::create_dir_all(&output_dir)?;
        Ok(Self {
            plan,
            output_dir,
            job_idx: 0,
            token_seq: 0,
            phase: CapturePhase::WaitBook { started: Instant::now() },
            current: None,
            completed: Vec::new(),
            eval_slot: Arc::new(Mutex::new(None)),
            eval_inflight: false,
            snap_slot: Arc::new(Mutex::new(None)),
            snap_inflight: false,
            last_poll: None,
            frontend_ready: false,
        })
    }

    fn first_size(&self) -> (f64, f64) {
        self.plan
            .jobs
            .first()
            .map(|j| (j.width as f64, j.height as f64))
            .unwrap_or((800.0, 800.0))
    }

    fn fail(&self, message: impl AsRef<str>) -> ! {
        let msg = message.as_ref().to_string();
        eprintln!("[math-capture] ERROR: {msg}");
        let error = json!({
            "ok": false,
            "error": msg,
            "output_dir": self.plan.output_dir,
            "completed": self.completed,
        });
        let _ = std::fs::write(
            self.output_dir.join("capture-error.json"),
            serde_json::to_string_pretty(&error).unwrap_or_default(),
        );
        std::process::exit(2);
    }

    fn safe_component(raw: &str) -> String {
        let cleaned: String = raw
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
            .collect();
        if cleaned.is_empty() { "job".into() } else { cleaned }
    }

    fn step(&self) -> CaptureStep {
        match self.phase {
            CapturePhase::WaitBook { started } => CaptureStep::WaitBook(started),
            CapturePhase::Resize { started } => CaptureStep::Resize(started),
            CapturePhase::Preparing { started, deadline } => CaptureStep::Preparing(started, deadline),
            CapturePhase::WaitSettle { until } => CaptureStep::WaitSettle(until),
            CapturePhase::WaitMetrics { started } => CaptureStep::WaitMetrics(started),
            CapturePhase::GotoWait { until, page, started } => CaptureStep::GotoWait(until, page, started),
            CapturePhase::SnapshotArm { until, page } => CaptureStep::SnapshotArm(until, page),
            CapturePhase::SnapshotWait { .. } => CaptureStep::SnapshotWait,
            CapturePhase::NextPage => CaptureStep::NextPage,
        }
    }

    fn eval_async(&mut self, webview: &WebView, proxy: &EventLoopProxy<UserEvent>, js: &str) {
        if self.eval_inflight {
            return;
        }
        let slot = self.eval_slot.clone();
        let wake = proxy.clone();
        match webview.evaluate_script_with_callback(js, move |result| {
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(result);
            }
            let _ = wake.send_event(UserEvent::CaptureWake);
        }) {
            Ok(()) => {
                self.eval_inflight = true;
            }
            Err(err) => self.fail(format!("evaluate_script_with_callback failed: {err}")),
        }
    }

    fn poll_status(&mut self, webview: &WebView, proxy: &EventLoopProxy<UserEvent>, now: Instant) {
        if self.eval_inflight {
            return;
        }
        if let Some(last) = self.last_poll {
            if now.duration_since(last) < Duration::from_millis(110) {
                return;
            }
        }
        self.last_poll = Some(now);
        let js = "(function(){try{return (window.__ulyDev && window.__ulyDev.captureState) ? window.__ulyDev.captureState() : null;}catch(e){return {error:String(e)};}})()";
        self.eval_async(webview, proxy, js);
    }

    fn send_prepare(&mut self, webview: &WebView, job: &CaptureJob) -> String {
        self.token_seq += 1;
        let token = format!("{}-{}", self.job_idx, self.token_seq);
        let cfg = json!({
            "token": token,
            "section": job.section,
            "settings": job.settings,
        });
        let js = format!(
            "window.__ulyDev && window.__ulyDev.capturePrepare && window.__ulyDev.capturePrepare({});",
            serde_json::to_string(&cfg).unwrap_or_else(|_| "{}".into())
        );
        if let Err(err) = webview.evaluate_script(&js) {
            self.fail(format!("sending capturePrepare failed: {err}"));
        }
        token
    }

    fn start_snapshot(&mut self, webview: &WebView, _proxy: &EventLoopProxy<UserEvent>, page: u32) {
        bring_capture_window_front(webview);
        self.phase = CapturePhase::SnapshotArm {
            until: Instant::now() + Duration::from_millis(300),
            page,
        };
    }

    fn begin_snapshot_now(&mut self, webview: &WebView, proxy: &EventLoopProxy<UserEvent>, page: u32) {
        let job = self.plan.jobs[self.job_idx].clone();
        let path = self.output_dir.join(format!("{}-p{page}.png", Self::safe_component(&job.id)));
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(mut g) = self.snap_slot.lock() {
            *g = None;
        }
        let slot = self.snap_slot.clone();
        let wake = proxy.clone();
        match begin_webview_snapshot(webview, job.width, job.height, move |result| {
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(result);
            }
            let _ = wake.send_event(UserEvent::CaptureWake);
        }) {
            Ok(()) => {
                self.snap_inflight = true;
                self.phase = CapturePhase::SnapshotWait { page, path };
            }
            Err(err) => self.fail(format!("starting WKWebView snapshot failed: {err}")),
        }
    }

    fn finish(&self) -> ! {
        let summary = json!({
            "ok": true,
            "output_dir": self.plan.output_dir,
            "settle_ms": self.plan.settle_ms,
            "jobs": self.completed,
        });
        let _ = std::fs::write(
            self.output_dir.join("capture-summary.json"),
            serde_json::to_string_pretty(&summary).unwrap_or_default(),
        );
        eprintln!("[math-capture] completed {} jobs", self.completed.len());
        std::process::exit(0);
    }

    fn tick(&mut self, webview: &WebView, window: &Window, proxy: &EventLoopProxy<UserEvent>) {
        if !self.frontend_ready {
            return;
        }
        let now = Instant::now();

        if self.eval_inflight {
            let result = self.eval_slot.lock().ok().and_then(|mut g| g.take());
            if let Some(raw) = result {
                self.eval_inflight = false;
                let value: Value = if raw.trim().is_empty() {
                    Value::Null
                } else {
                    serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "error": format!("invalid JS result: {raw}") }))
                };
                self.handle_eval(value, webview, window, proxy, now);
            }
        }

        if self.snap_inflight {
            let result = self.snap_slot.lock().ok().and_then(|mut g| g.take());
            if let Some(result) = result {
                self.snap_inflight = false;
                let (page, path) = match &self.phase {
                    CapturePhase::SnapshotWait { page, path } => (*page, path.clone()),
                    _ => self.fail("internal capture error: snapshot completed outside SnapshotWait"),
                };
                match result {
                    Ok(bytes) if !bytes.is_empty() => {
                        if let Err(err) = std::fs::write(&path, &bytes) {
                            self.fail(format!("writing snapshot {} failed: {err}", path.display()));
                        }
                        if let Some(cur) = self.current.as_mut() {
                            let rel = path
                                .strip_prefix(&self.output_dir)
                                .unwrap_or(&path)
                                .to_string_lossy()
                                .replace('\\', "/");
                            cur.screenshots.push(rel);
                            cur.page_cursor += 1;
                        }
                        eprintln!("[math-capture] wrote {} ({} bytes, page {page})", path.display(), bytes.len());
                        self.phase = CapturePhase::NextPage;
                    }
                    Ok(_) => self.fail(format!("snapshot for page {page} was empty")),
                    Err(err) => self.fail(format!("snapshot for page {page} failed: {err}")),
                }
            }
        }

        match self.step() {
            CaptureStep::WaitBook(started) => {
                if now.duration_since(started) > Duration::from_secs(25) {
                    self.fail("timed out waiting for a book to open in capture mode");
                }
                self.poll_status(webview, proxy, now);
            }
            CaptureStep::Resize(started) => {
                if now.duration_since(started) > Duration::from_secs(10) {
                    self.fail("timed out resizing window for capture job");
                }
                self.poll_status(webview, proxy, now);
            }
            CaptureStep::Preparing(_started, deadline) => {
                if now > deadline {
                    self.fail(format!("timed out preparing capture job {}", self.plan.jobs[self.job_idx].id));
                }
                self.poll_status(webview, proxy, now);
            }
            CaptureStep::WaitSettle(until) => {
                if now >= until && !self.eval_inflight {
                    let js = "(function(){try{return window.__ulyDev.captureCollectMetrics();}catch(e){return {error:String(e)};}})()";
                    self.eval_async(webview, proxy, js);
                    self.phase = CapturePhase::WaitMetrics { started: now };
                }
            }
            CaptureStep::WaitMetrics(started) => {
                if now.duration_since(started) > Duration::from_secs(15) {
                    self.fail("timed out collecting layout metrics");
                }
            }
            CaptureStep::GotoWait(until, page, started) => {
                if now.duration_since(started) > Duration::from_secs(12) {
                    self.fail(format!("timed out waiting for page {page} to settle"));
                }
                let _ = until;
                self.poll_status(webview, proxy, now);
            }
            CaptureStep::SnapshotArm(until, page) => {
                if now >= until {
                    self.begin_snapshot_now(webview, proxy, page);
                }
            }
            CaptureStep::SnapshotWait => {}
            CaptureStep::NextPage => {
                self.advance_page(webview, window, proxy);
            }
        }
    }

    fn handle_eval(
        &mut self,
        value: Value,
        webview: &WebView,
        window: &Window,
        proxy: &EventLoopProxy<UserEvent>,
        now: Instant,
    ) {
        if let Some(err) = value.get("error").and_then(|v| v.as_str()) {
            if !err.is_empty() {
                self.fail(format!("JS capture error: {err}"));
            }
        }
        match self.step() {
            CaptureStep::WaitBook(_) => {
                if value.get("bookId").map(|v| !v.is_null()).unwrap_or(false) {
                    let job = self.plan.jobs[self.job_idx].clone();
                    window.set_inner_size(LogicalSize::new(job.width as f64, job.height as f64));
                    self.last_poll = None;
                    self.phase = CapturePhase::Resize { started: now };
                }
            }
            CaptureStep::Resize(_) => {
                let job = self.plan.jobs[self.job_idx].clone();
                let w = value.get("innerWidth").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let h = value.get("innerHeight").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let resize_pending = value.get("resizePending").and_then(|v| v.as_bool()).unwrap_or(true);
                if (w - job.width as f64).abs() <= 0.5
                    && (h - job.height as f64).abs() <= 0.5
                    && !resize_pending
                    && value.get("bookId").map(|v| !v.is_null()).unwrap_or(false)
                {
                    let token = self.send_prepare(webview, &job);
                    self.current = Some(CaptureCurrent {
                        token,
                        metrics_rel: String::new(),
                        pages: Vec::new(),
                        page_cursor: 0,
                        screenshots: Vec::new(),
                    });
                    self.phase = CapturePhase::Preparing {
                        started: now,
                        deadline: now + Duration::from_secs(25),
                    };
                }
            }
            CaptureStep::Preparing(_, _) => {
                let job = self.plan.jobs[self.job_idx].clone();
                let cur_token = self.current.as_ref().map(|c| c.token.clone()).unwrap_or_default();
                let token = value.get("token").and_then(|v| v.as_str()).unwrap_or("");
                let phase = value.get("phase").and_then(|v| v.as_str()).unwrap_or("");
                if token == cur_token && phase == "error" {
                    let err = value.get("error").and_then(|v| v.as_str()).unwrap_or("unknown prepare error");
                    self.fail(format!("capturePrepare failed for job {}: {err}", job.id));
                }
                if token == cur_token && phase == "ready" {
                    let section_ok = value.get("section").and_then(|v| v.as_u64()) == Some(job.section as u64);
                    let ready = value.get("currentSectionReady").and_then(|v| v.as_bool()).unwrap_or(false);
                    let loading = value.get("loadingSection").and_then(|v| v.as_bool()).unwrap_or(true);
                    let resize_pending = value.get("resizePending").and_then(|v| v.as_bool()).unwrap_or(true);
                    let layout_pending = value.get("layoutChangePending").and_then(|v| v.as_bool()).unwrap_or(true);
                    let page_zero = value.get("page").and_then(|v| v.as_u64()) == Some(0);
                    let w = value.get("innerWidth").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    let h = value.get("innerHeight").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    let size_ok = (w - job.width as f64).abs() <= 0.5 && (h - job.height as f64).abs() <= 0.5;
                    if section_ok && ready && !loading && !resize_pending && !layout_pending && page_zero && size_ok {
                        self.phase = CapturePhase::WaitSettle {
                            until: now + Duration::from_millis(self.plan.settle_ms),
                        };
                    }
                }
            }
            CaptureStep::GotoWait(until, page, _) => {
                let current_page = value.get("page").and_then(|v| v.as_u64()).unwrap_or(u64::MAX);
                let inflight = value.get("inflightImages").and_then(|v| v.as_u64()).unwrap_or(1);
                let resize_pending = value.get("resizePending").and_then(|v| v.as_bool()).unwrap_or(true);
                if current_page == page as u64 && inflight == 0 && !resize_pending && now >= until {
                    self.start_snapshot(webview, proxy, page);
                }
            }
            CaptureStep::WaitMetrics(_) => {
                if value.get("math").is_none() && value.get("error").is_none() {
                    self.fail(format!("metrics payload missing math array"));
                }
                let job = self.plan.jobs[self.job_idx].clone();
                let metrics_rel = format!("{}.metrics.json", Self::safe_component(&job.id));
                let metrics_path = self.output_dir.join(&metrics_rel);
                if let Err(err) = std::fs::write(&metrics_path, serde_json::to_string_pretty(&value).unwrap_or_default()) {
                    self.fail(format!("writing metrics {} failed: {err}", metrics_path.display()));
                }
                let mut pages: Vec<u32> = Vec::new();
                if let Some(override_pages) = &job.pages {
                    pages.extend(override_pages.iter().copied());
                } else {
                    pages.push(0);
                    for key in ["pagesWithMath", "pagesWithImages"] {
                        if let Some(arr) = value.get(key).and_then(|v| v.as_array()) {
                            for v in arr {
                                if let Some(p) = v.as_u64() {
                                    pages.push(p as u32);
                                }
                            }
                        }
                    }
                }
                pages.sort_unstable();
                pages.dedup();
                let page_count = value
                    .get("state")
                    .and_then(|s| s.get("pages"))
                    .and_then(|p| p.as_u64())
                    .unwrap_or(1)
                    .max(1) as u32;
                pages.retain(|p| *p < page_count);
                if pages.is_empty() {
                    pages.push(0);
                }
                if let Some(cur) = self.current.as_mut() {
                    cur.metrics_rel = metrics_rel;
                    cur.pages = pages;
                    cur.page_cursor = 0;
                }
                self.phase = CapturePhase::NextPage;
            }
            _ => {}
        }
    }

    fn advance_page(&mut self, webview: &WebView, window: &Window, proxy: &EventLoopProxy<UserEvent>) {
        let job = self.plan.jobs[self.job_idx].clone();
        let next_page = match self.current.as_ref() {
            Some(cur) if cur.page_cursor < cur.pages.len() => Some(cur.pages[cur.page_cursor]),
            Some(_) => None,
            None => self.fail("internal capture state missing current job"),
        };
        let Some(page) = next_page else {
            if let Some(cur) = self.current.take() {
                self.completed.push(json!({
                    "id": job.id,
                    "section": job.section,
                    "metrics": cur.metrics_rel,
                    "pages": cur.pages,
                    "screenshots": cur.screenshots,
                }));
            }
            self.job_idx += 1;
            if self.job_idx >= self.plan.jobs.len() {
                self.finish();
            }
            let next = self.plan.jobs[self.job_idx].clone();
            window.set_inner_size(LogicalSize::new(next.width as f64, next.height as f64));
            self.last_poll = None;
            self.phase = CapturePhase::Resize { started: Instant::now() };
            return;
        };
        if page != 0 {
            let js = format!(
                "window.__ulyDev && window.__ulyDev.captureGoToPage && window.__ulyDev.captureGoToPage({page});"
            );
            if let Err(err) = webview.evaluate_script(&js) {
                self.fail(format!("captureGoToPage({page}) failed: {err}"));
            }
            let now = Instant::now();
            self.phase = CapturePhase::GotoWait {
                until: now + Duration::from_millis(140),
                page,
                started: now,
            };
            self.last_poll = None;
        } else {
            self.start_snapshot(webview, proxy, page);
        }
    }
}

fn begin_webview_snapshot(
    webview: &WebView,
    width: u32,
    height: u32,
    callback: impl FnOnce(Result<Vec<u8>, String>) + Send + 'static,
) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        use block2::RcBlock;
        use objc2::runtime::AnyObject;
        use objc2::{AnyThread, MainThreadMarker};
        use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSImage};
        use objc2_core_foundation::{CGPoint, CGRect, CGSize};
        use objc2_foundation::{NSDictionary, NSNumber};
        use objc2_web_kit::WKSnapshotConfiguration;
        use wry::WebViewExtMacOS;
        use std::ptr::NonNull;

        let mtm = MainThreadMarker::new().ok_or_else(|| "WKWebView snapshot requires the main thread".to_string())?;
        bring_capture_window_front(webview);
        let view = webview.webview();
        let config = unsafe { WKSnapshotConfiguration::new(mtm) };
        unsafe {
            config.setRect(CGRect::new(
                CGPoint::ZERO,
                CGSize::new(width as f64, height as f64),
            ));
            let width_number = NSNumber::new_f64(width as f64);
            config.setSnapshotWidth(Some(&width_number));
            config.setAfterScreenUpdates(true);
        }
        let callback = Mutex::new(Some(callback));
        let handler = RcBlock::new(move |image: *mut NSImage, error: *mut objc2_foundation::NSError| {
            let result: Result<Vec<u8>, String> = (|| {
                if !error.is_null() {
                    let desc = unsafe { (*error).localizedDescription() };
                    return Err(format!("WKWebView snapshot error: {desc}"));
                }
                if image.is_null() {
                    return Err("WKWebView snapshot returned nil image".into());
                }
                let image_ref: &NSImage = unsafe { &*image };
                let tiff = image_ref
                    .TIFFRepresentation()
                    .ok_or_else(|| "snapshot image had no TIFF representation".to_string())?;

                let rep = NSBitmapImageRep::initWithData(NSBitmapImageRep::alloc(), &tiff)
                    .ok_or_else(|| "snapshot TIFF could not be decoded".to_string())?;
                let props = NSDictionary::<objc2_foundation::NSString, AnyObject>::new();
                let png = unsafe {
                    rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &props)
                }
                .ok_or_else(|| "snapshot PNG encoding failed".to_string())?;
                let len = png.length();
                let mut bytes = vec![0u8; len];
                if len > 0 {
                    let ptr = NonNull::new(bytes.as_mut_ptr() as *mut std::ffi::c_void)
                        .ok_or_else(|| "snapshot buffer pointer was null".to_string())?;
                    unsafe { png.getBytes_length(ptr, len) };
                }
                Ok(bytes)
            })();
            if let Ok(mut guard) = callback.lock() {
                if let Some(cb) = guard.take() {
                    cb(result);
                }
            }
        });
        unsafe {
            view.takeSnapshotWithConfiguration_completionHandler(Some(&config), &handler);
        }
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (webview, width, height, callback);
        Err("WKWebView snapshot capture is only available on macOS".into())
    }
}


#[cfg(target_os = "macos")]
fn bring_capture_window_front(webview: &WebView) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSApplication;
    use wry::WebViewExtMacOS;
    if let Some(mtm) = MainThreadMarker::new() {
        let ns_window = webview.ns_window();
        ns_window.orderFrontRegardless();
        ns_window.makeKeyAndOrderFront(None);
        let app = NSApplication::sharedApplication(mtm);
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
    }
}

#[cfg(not(target_os = "macos"))]
fn bring_capture_window_front(_webview: &WebView) {}

pub fn run_with_book(initial_book: Option<PathBuf>) -> Result<(), Box<dyn std::error::Error>> {
    // Optional env-driven math rendering capture harness (used only by the
    // math validation suite; production launches do not set ULY_MATH_CAPTURE).
    let mut capture = match std::env::var_os("ULY_MATH_CAPTURE") {
        Some(path) => Some(CaptureHarness::load(Path::new(&path))?),
        None => None,
    };
    let capture_mode = capture.is_some();
    let (initial_w, initial_h) = capture.as_ref().map(|c| c.first_size()).unwrap_or((800.0, 800.0));
    let min_size = if capture_mode {
        LogicalSize::new(240.0, 240.0)
    } else {
        LogicalSize::new(520.0, 600.0)
    };
    // Load settings before creating the WebView so the native window background
    // matches the active ReadingTheme from the first frame (no old eye-care flash).
    let mut settings = load_settings();
    let initial_paper = hex_rgb(&ReadingTheme::from_settings(&settings).colors.background)
        .unwrap_or((247, 244, 236));
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let window = WindowBuilder::new()
        .with_title("UlyReader")
        .with_inner_size(LogicalSize::new(initial_w, initial_h))
        .with_min_inner_size(min_size)
        .build(&event_loop)?;
    if !capture_mode {
        configure_default_window(&window);
    }

    let gateway: Arc<Mutex<Gateway>> = Arc::new(Mutex::new(Gateway::default()));
    let (worker_tx, worker_rx) = mpsc::channel::<WorkerCmd>();
    let worker_proxy = event_loop.create_proxy();
    let worker_gateway = gateway.clone();
    let limits = Limits::default();
    thread::Builder::new()
        .name("uly-reader-worker".into())
        .spawn(move || worker_loop(worker_rx, worker_proxy, worker_gateway, limits))?;

    let menu_proxy = event_loop.create_proxy();
    let menu_keep = build_app_menu(menu_proxy);

    let ipc_proxy = event_loop.create_proxy();
    let capture_proxy = event_loop.create_proxy();
    let proto_gateway = gateway.clone();
    // Optional initial book (CLI argument or ULY_OPEN resolved by cli::run). The path never
    // comes from JS; the native panel remains the user path.
    let auto_open: Option<PathBuf> = initial_book;
    let webview = WebViewBuilder::new()
        .with_custom_protocol("reader".into(), move |_id, request| handle_protocol(request, &proto_gateway))
        .with_ipc_handler(move |request: Request<String>| {
            let body = request.body().clone();
            let _ = ipc_proxy.send_event(UserEvent::Ipc(body));
        })
        .with_url("reader://localhost/app/index.html")
        .with_navigation_handler(|url| url.starts_with("reader://localhost/app/"))
        .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
        .with_incognito(true)
        .with_background_color((initial_paper.0, initial_paper.1, initial_paper.2, 255))
        .build(&window)?;

    let mut generation: u64 = 0;
    let mut library = Library::load();
    let mut pending_auto_open = auto_open;
    let mut debug_drive = std::env::var_os("ULY_DEBUG_DRIVE").is_some();
    let mut menu_request_seq: u64 = 5000;
    let mut current_book: Option<CurrentBook> = None;
    let mut focus_mode = false;
    let mut focus_snapshot = WindowFrameSnapshot::default();
    let mut startup_activated = false;

    event_loop.run(move |event, _event_loop, control_flow| {
        if capture_mode {
            *control_flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(50));
        } else {
            *control_flow = ControlFlow::Wait;
        }
        let _ = &menu_keep; // keep the NSMenu alive for the app lifetime
        match event {
            Event::NewEvents(StartCause::Init) => {
                if !startup_activated {
                    startup_activated = true;
                    // Launching the bare executable from a terminal can leave the
                    // app behind the terminal window with its menu bar inactive.
                    // Re-assert the main menu and make the window key once the
                    // event loop has started so top-level menus and shortcuts work.
                    if let Some(menu) = &menu_keep {
                        menu.init_for_nsapp();
                    }
                    window.set_focus();
                    activate_app_for_dialog();
                    if capture_mode {
                        bring_capture_window_front(&webview);
                    }
                }
            }
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                let _ = worker_tx.send(WorkerCmd::Shutdown);
                *control_flow = ControlFlow::Exit;
            }
            Event::UserEvent(UserEvent::Ipc(body)) => {
                let worked = handle_ipc(
                    &body,
                    &worker_tx,
                    &webview,
                    &window,
                    &mut settings,
                    &mut library,
                    &mut generation,
                    &mut current_book,
                    &mut focus_mode,
                    &mut focus_snapshot,
                );
                if worked.quit {
                    let _ = worker_tx.send(WorkerCmd::Shutdown);
                    *control_flow = ControlFlow::Exit;
                    return;
                }
                if debug_drive && body.contains("\"location_changed\"") {
                    debug_drive = false;
                    let _ = webview.evaluate_script("window.__ulyDev && window.__ulyDev.runSelfTest();");
                }
                if worked.ready {
                    if debug_enabled() {
                        eprintln!("[app] frontend ready");
                    }
                    if let Some(cap) = capture.as_mut() {
                        cap.frontend_ready = true;
                    }
                    if capture_mode {
                        bring_capture_window_front(&webview);
                    }
                    send_settings_snapshot(&webview, &settings, current_book.as_ref());
                    send_library_snapshot(&webview, &library);
                    send_json(&webview, &json!({ "type": "focus_mode_changed", "enabled": focus_mode }));
                    if let Some(path) = pending_auto_open.take() {
                        let _ = worker_tx.send(WorkerCmd::Open { request_id: 9001, path });
                    }
                    if std::env::var_os("ULY_DEBUG_ESC").is_some() {
                        let _ = webview.evaluate_script(
                            "setTimeout(() => window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })), 900);",
                        );
                    }
                }
            }
            Event::UserEvent(UserEvent::Menu(id)) => match id.as_str() {
                "settings" => {
                    send_json(&webview, &json!({ "type": "open_settings" }));
                }
                "open" => {
                    menu_request_seq += 1;
                    if let Some(path) = pick_book_file() {
                        let _ = worker_tx.send(WorkerCmd::Open { request_id: menu_request_seq, path });
                    }
                }
                "print" => {
                    send_json(&webview, &json!({ "type": "print_request" }));
                }
                "focus_mode" => {
                    if focus_mode || current_book.is_some() {
                        let enabled = !focus_mode;
                        if set_focus_mode(&window, &webview, enabled, &mut focus_mode, &mut focus_snapshot) {
                            send_json(&webview, &json!({ "type": "focus_mode_changed", "enabled": focus_mode }));
                        }
                    }
                }
                "save_epub3" => {
                    menu_request_seq += 1;
                    let request_id = menu_request_seq;
                    let active = current_book
                        .as_ref()
                        .filter(|b| supports_epub3_save(&b.format) && b.generation == generation && b.book_id != 0)
                        .cloned();
                    match active {
                        Some(book) => {
                            let suggested = suggested_epub3_name(&book.path);
                            if let Some(path) = pick_save_epub_file(&suggested) {
                                let _ = worker_tx.send(WorkerCmd::SaveEpub3As {
                                    request_id,
                                    generation: book.generation,
                                    book_id: book.book_id,
                                    path,
                                });
                            } else {
                                send_json(&webview, &json!({
                                    "type": "save_epub3_cancelled",
                                    "request_id": request_id,
                                    "generation": book.generation,
                                    "book_id": book.book_id,
                                }));
                            }
                        }
                        None => {
                            send_json(&webview, &json!({
                                "type": "save_epub3_failed",
                                "request_id": request_id,
                                "generation": generation,
                                "book_id": 0,
                                "error": UserError::new("no_book", "请先打开一本 EPUB 或 TXT 图书。", Some("仅支持将 EPUB 或 TXT 文件另存为 EPUB3。")),
                            }));
                        }
                    }
                }
                "check_epub" => {
                    menu_request_seq += 1;
                    let request_id = menu_request_seq;
                    let active = current_book
                        .as_ref()
                        .filter(|b| b.format.eq_ignore_ascii_case("EPUB") && b.generation == generation && b.book_id != 0)
                        .cloned();
                    match active {
                        Some(book) => {
                            // Run check on worker thread to avoid blocking UI event loop.
                            let _ = worker_tx.send(WorkerCmd::CheckEpub {
                                request_id,
                                generation: book.generation,
                                book_id: book.book_id,
                            });
                            send_json(&webview, &json!({
                                "type": "epub_check_started",
                                "request_id": request_id,
                                "generation": book.generation,
                                "book_id": book.book_id,
                            }));
                        }
                        None => {
                            send_json(&webview, &json!({
                                "type": "epub_check_failed",
                                "request_id": request_id,
                                "generation": generation,
                                "book_id": 0,
                                "error": UserError::new("no_epub_book", "请先打开一本 EPUB 图书。", Some("“检查 EPUB…”仅支持当前打开的 EPUB 文件。")),
                            }));
                        }
                    }
                }
                _ => {}
            },
            Event::UserEvent(UserEvent::Worker(msg)) => {
                match &msg {
                    WorkerMsg::BookOpened { generation: g, book_id, format, info, path, .. } => {
                        current_book = Some(CurrentBook {
                            path: path.clone(),
                            title: info.title.clone(),
                            format: format.clone(),
                            generation: *g,
                            book_id: *book_id,
                            language: info.language.clone(),
                            section_lang: None,
                        });
                    }
                    WorkerMsg::OpenFailed { .. } => {
                        current_book = None;
                        if focus_mode && set_focus_mode(&window, &webview, false, &mut focus_mode, &mut focus_snapshot) {
                            send_json(&webview, &json!({ "type": "focus_mode_changed", "enabled": false }));
                        }
                    }
                    WorkerMsg::SectionReady { generation: g, book_id, document, .. } => {
                        if let Some(book) = current_book.as_mut() {
                            if book.generation == *g && book.book_id == *book_id {
                                book.section_lang = document.lang.clone();
                            }
                        }
                    }
                    _ => {}
                }
                handle_worker_msg(
                    msg,
                    &webview,
                    &window,
                    &mut generation,
                    &settings,
                    current_book.as_ref(),
                    &mut library,
                );
            }
            _ => {}
        }
        if let Some(cap) = capture.as_mut() {
            cap.tick(&webview, &window, &capture_proxy);
        }
    });
    #[allow(unreachable_code)]
    Ok(())
}

/// Default window: vertically fills the usable screen height and takes half the screen width,
/// centered horizontally (visibleFrame excludes the menu bar and Dock).
fn configure_default_window(window: &Window) {
    #[cfg(target_os = "macos")]
    {
        if let Some(mtm) = objc2::MainThreadMarker::new() {
            if let Some(screen) = objc2_app_kit::NSScreen::mainScreen(mtm) {
                let frame = screen.frame();
                let visible = screen.visibleFrame();
                let scale = window.scale_factor();
                let outer = window.outer_size();
                let inner = window.inner_size();
                let titlebar_pts = (outer.height.saturating_sub(inner.height)) as f64 / scale;
                let width = (visible.size.width * 0.5).round().max(520.0);
                let height = (visible.size.height - titlebar_pts).max(600.0);
                let x = visible.origin.x + (visible.size.width - width) / 2.0;
                // NSScreen origin is bottom-left; tao/winit window positions are top-left.
                let y = frame.size.height - (visible.origin.y + visible.size.height);
                window.set_inner_size(LogicalSize::new(width, height));
                window.set_outer_position(LogicalPosition::new(x, y));
                if debug_enabled() {
                    eprintln!(
                        "[window] screen={}x{} visible={}x{}@({}, {}) target={:.0}x{:.0} at ({:.0}, {:.0}) titlebar={:.0}",
                        frame.size.width, frame.size.height,
                        visible.size.width, visible.size.height, visible.origin.x, visible.origin.y,
                        width, height, x, y, titlebar_pts
                    );
                }
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = window;
}

/// Native macOS confirm/cancel alert to prevent accidental exit on Esc.
fn confirm_quit_dialog() -> bool {
    #[cfg(target_os = "macos")]
    {
        use objc2::MainThreadMarker;
        use objc2_app_kit::{NSAlert, NSAlertFirstButtonReturn};
        use objc2_foundation::NSString;
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str("确定要退出 UlyReader 吗？"));
        alert.setInformativeText(&NSString::from_str("按“确定”退出阅读，按“取消”继续阅读。"));
        alert.addButtonWithTitle(&NSString::from_str("确定"));
        alert.addButtonWithTitle(&NSString::from_str("取消"));
        if debug_enabled() {
            eprintln!("[quit] showing 确定/取消 confirmation dialog");
        }
        let response = alert.runModal();
        let confirmed = response == NSAlertFirstButtonReturn;
        if debug_enabled() {
            eprintln!("[quit] Esc confirmation -> {}", if confirmed { "confirm" } else { "cancel" });
        }
        confirmed
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

fn activate_app_for_dialog() {
    #[cfg(target_os = "macos")]
    {
        use objc2::MainThreadMarker;
        use objc2_app_kit::NSApplication;
        if let Some(mtm) = MainThreadMarker::new() {
            let app = NSApplication::sharedApplication(mtm);
            // Ensure the app is active before showing the modal open panel. Without this,
            // switching to another app and back can leave the NSOpenPanel unable to accept
            // selection clicks (the panel looks visible but is effectively defocused).
            #[allow(deprecated)]
            app.activateIgnoringOtherApps(true);
        }
    }
}

fn pick_book_file() -> Option<PathBuf> {
    activate_app_for_dialog();
    rfd::FileDialog::new()
        .add_filter("支持的文件 (EPUB, Markdown, TXT, PDF, MOBI, AZW3)", OPENABLE_EXTENSIONS)
        .add_filter("EPUB", &["epub"])
        .add_filter("Markdown", &["md", "markdown", "mdown", "mkd", "mkdn"])
        .add_filter("Text", &["txt", "text"])
        .add_filter("PDF", &["pdf"])
        .add_filter("MOBI", &["mobi", "prc", "azw"])
        .add_filter("AZW3", &["azw3"])
        .set_title("打开文件")
        .pick_file()
}

fn pick_save_epub_file(suggested: &str) -> Option<PathBuf> {
    activate_app_for_dialog();
    rfd::FileDialog::new()
        .add_filter("EPUB", &["epub"])
        .set_file_name(suggested)
        .set_title("另存为 EPUB3")
        .save_file()
}

fn supports_epub3_save(format: &str) -> bool {
    matches!(format.to_ascii_uppercase().as_str(), "EPUB" | "TXT" | "TEXT")
}

fn suggested_epub3_name(path: &Path) -> String {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("book");
    format!("{stem}-epub3.epub")
}

#[derive(Debug, Clone)]
struct CurrentBook {
    path: PathBuf,
    #[allow(dead_code)]
    title: String,
    format: String,
    generation: u64,
    book_id: u64,
    /// Publication-level language metadata (OPF/EXTH/front matter).
    language: Option<String>,
    /// Language of the currently rendered section, when the section overrides
    /// the publication language (e.g. an `<html lang>` attribute).
    section_lang: Option<String>,
}

impl CurrentBook {
    /// Language used to pick typography for the visible section.
    fn effective_lang(&self) -> Option<&str> {
        self.section_lang.as_deref().or(self.language.as_deref())
    }
}

#[derive(Default, Clone, Copy)]
struct WindowFrameSnapshot {
    outer_position: Option<PhysicalPosition<i32>>,
    inner_size: Option<PhysicalSize<u32>>,
}

/// Toggle the distraction-free focus frame: on macOS this uses simple fullscreen
/// (full display frame, hidden titlebar/borders/traffic lights, no new Space)
/// and restores the previous window frame and shadow when leaving.
fn set_focus_mode(
    window: &Window,
    webview: &WebView,
    enabled: bool,
    focus_mode: &mut bool,
    snapshot: &mut WindowFrameSnapshot,
) -> bool {
    if enabled == *focus_mode {
        return true;
    }
    if enabled {
        let outer_position = window.outer_position().ok();
        let inner_size = window.inner_size();
        #[cfg(target_os = "macos")]
        {
            use tao::platform::macos::WindowExtMacOS;
            if !window.set_simple_fullscreen(true) {
                return false;
            }
            window.set_has_shadow(false);
        }
        #[cfg(not(target_os = "macos"))]
        {
            window.set_fullscreen(Some(tao::window::Fullscreen::Borderless(None)));
        }
        snapshot.outer_position = outer_position;
        snapshot.inner_size = Some(inner_size);
        *focus_mode = true;
        restore_webview_focus(window, webview);
        true
    } else {
        #[cfg(target_os = "macos")]
        {
            use tao::platform::macos::WindowExtMacOS;
            window.set_simple_fullscreen(false);
            window.set_has_shadow(true);
        }
        #[cfg(not(target_os = "macos"))]
        {
            window.set_fullscreen(None);
        }
        if let Some(size) = snapshot.inner_size.take() {
            window.set_inner_size(size);
        }
        if let Some(position) = snapshot.outer_position.take() {
            window.set_outer_position(position);
        }
        *focus_mode = false;
        restore_webview_focus(window, webview);
        true
    }
}

/// `tao::set_simple_fullscreen` toggles the window style mask and, as a side
/// effect, makes tao's container NSView the window's first responder. The
/// WKWebView then stops receiving keyDown events, so Esc/page keys appear dead
/// until the reader clicks the page. Put the webview back as first responder
/// after every focus-frame transition.
fn restore_webview_focus(window: &Window, webview: &WebView) {
    if !window.is_focused() {
        window.set_focus();
    }
    let _ = webview.focus();
}

fn about_metadata() -> AboutMetadata {
    let supported = format!(
        "支持格式：EPUB (.{})；Markdown (.{})；纯文本 (.{})；PDF (.{})；MOBI (.{})；AZW3 (.{})；Word (.{})；WPS (.{})。",
        "epub",
        "md/.markdown/.mdown/.mkd/.mkdn",
        "txt/.text",
        "pdf",
        "mobi/.prc/.azw",
        "azw3",
        "docx/.doc",
        "wps/.wpsx/.wpt/.wptx",
    );
    let description = "UlyReader 是一款简洁的本地电子书阅读器。";
    let notes = "说明：PDF 按页渲染；MOBI/AZW3 仅支持无 DRM 文件；DOC 仅提供格式识别与转换提示；WPS 会按实际容器读取，旧版/私有格式建议另存为 DOCX 或 PDF。";
    let details = format!("{description}\n\n{supported}\n\n{notes}");

    AboutMetadata {
        name: Some("UlyReader".into()),
        version: Some(env!("CARGO_PKG_VERSION").into()),
        copyright: Some("Copyright © 2026 UlyReader".into()),
        comments: Some(details.clone()),
        credits: Some(details),
        ..Default::default()
    }
}

fn build_app_menu(proxy: EventLoopProxy<UserEvent>) -> Option<Menu> {
    let menu = Menu::new();
    let app_menu = Submenu::new("UlyReader", true);
    app_menu
        .append_items(&[
            &PredefinedMenuItem::about(Some("关于 UlyReader"), Some(about_metadata())),
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id("settings", "设置…", true, Some(Accelerator::new(Modifiers::META, Code::Comma))),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::hide(Some("隐藏 UlyReader")),
            &PredefinedMenuItem::hide_others(Some("隐藏其他")),
            &PredefinedMenuItem::show_all(Some("全部显示")),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::quit(Some("退出 UlyReader")),
        ])
        .ok();
    let file_menu = Submenu::new("文件", true);
    file_menu
        .append_items(&[
            &MenuItem::with_id("open", "打开文件…", true, Some(Accelerator::new(Modifiers::META, Code::KeyO))),
            &MenuItem::with_id(
                "save_epub3",
                "另存为 EPUB3…",
                true,
                Some(Accelerator::new(Modifiers::META | Modifiers::SHIFT, Code::KeyS)),
            ),
            &MenuItem::with_id(
                "check_epub",
                "检查 EPUB…",
                true,
                None::<Accelerator>,
            ),
            &MenuItem::with_id(
                "print",
                "打印…",
                true,
                Some(Accelerator::new(Modifiers::META, Code::KeyP)),
            ),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::close_window(Some("关闭窗口")),
        ])
        .ok();
    let edit_menu = Submenu::new("编辑", true);
    edit_menu
        .append_items(&[
            &PredefinedMenuItem::copy(Some("复制")),
            &PredefinedMenuItem::select_all(Some("全选")),
        ])
        .ok();
    let view_menu = Submenu::new("视图", true);
    view_menu
        .append_items(&[&MenuItem::with_id(
            "focus_mode",
            "聚焦模式",
            true,
            Some(Accelerator::new(Modifiers::ALT | Modifiers::META, Code::KeyF)),
        )])
        .ok();
    menu.append_items(&[&app_menu, &file_menu, &edit_menu, &view_menu]).ok();
    menu.init_for_nsapp();
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        let _ = proxy.send_event(UserEvent::Menu(event.id().0.clone()));
    })));
    Some(menu)
}

fn settings_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Application Support/UlyReader/settings.json"))
}

pub fn load_settings() -> ReaderSettings {
    let Some(path) = settings_path() else {
        return ReaderSettings::default();
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return ReaderSettings::default();
    };
    match serde_json::from_str::<ReaderSettings>(&text) {
        Ok(s) => s.normalized(),
        Err(_) => ReaderSettings::default(),
    }
}

pub fn persist_settings(settings: &ReaderSettings) {
    if std::env::var_os("ULY_DEBUG_DRIVE").is_some() || std::env::var_os("ULY_NO_PERSIST").is_some() {
        return;
    }
    let Some(path) = settings_path() else { return };
    let Some(dir) = path.parent() else { return };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let Ok(json) = serde_json::to_string_pretty(settings) else { return };
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, json).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

fn send_settings_payload(
    webview: &WebView,
    settings: &ReaderSettings,
    current_book: Option<&CurrentBook>,
    kind: &str,
) {
    let theme = ReadingTheme::from_settings(settings);
    let typography_plan = TypographyPlan::resolve(
        current_book.and_then(CurrentBook::effective_lang),
        settings,
    );
    let payload = json!({
        "type": kind,
        "theme": theme,
        "settings": settings,
        "typography_plan": typography_plan,
        "fonts": font_options(),
        "backgrounds": background_options(),
    });
    send_json(webview, &payload);
}

fn send_settings_snapshot(
    webview: &WebView,
    settings: &ReaderSettings,
    current_book: Option<&CurrentBook>,
) {
    send_settings_payload(webview, settings, current_book, "settings_snapshot");
}

// ---------------------------------------------------------------------------
// Gateway + protocol
// ---------------------------------------------------------------------------

/// Gateway cache key: a resource id at a requested device-pixel width.
/// `width == 0` is the original (or default-rendered) resource used by
/// lightboxes and by formats without on-demand sizing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ResourceKey {
    id: u32,
    width: u32,
}

#[derive(Default)]
struct Gateway {
    token: String,
    entries: HashMap<ResourceKey, GatewayEntry>,
    order: VecDeque<ResourceKey>,
    total: usize,
}

struct GatewayEntry {
    bytes: Arc<Vec<u8>>,
    media_type: String,
    /// Oversized entries are not part of the bounded cache: they are served
    /// once to the immediate protocol request and then released.
    transient: bool,
}

impl Gateway {
    fn reset(&mut self, token: &str) {
        self.token = token.to_string();
        self.entries.clear();
        self.order.clear();
        self.total = 0;
    }

    fn insert(&mut self, key: ResourceKey, bytes: Vec<u8>, media_type: String, max_bytes: usize) {
        if self.entries.contains_key(&key) {
            return;
        }
        let len = bytes.len();
        if len > max_bytes {
            self.entries.insert(
                key,
                GatewayEntry { bytes: Arc::new(bytes), media_type, transient: true },
            );
            return;
        }
        while self.total + len > max_bytes {
            let Some(old) = self.order.pop_front() else { break };
            if let Some(entry) = self.entries.remove(&old) {
                self.total = self.total.saturating_sub(entry.bytes.len());
            }
        }
        if self.total + len > max_bytes {
            return;
        }
        self.order.push_back(key);
        self.total += len;
        self.entries.insert(key, GatewayEntry { bytes: Arc::new(bytes), media_type, transient: false });
    }

    /// Look up a cached/transient entry, mark cached entries as recently used,
    /// and consume transient entries so they are released right after serving.
    fn take_response(&mut self, key: ResourceKey) -> Option<(Arc<Vec<u8>>, String)> {
        let (bytes, media_type, transient) = {
            let entry = self.entries.get(&key)?;
            (entry.bytes.clone(), entry.media_type.clone(), entry.transient)
        };
        if transient {
            self.entries.remove(&key);
        } else if let Some(pos) = self.order.iter().position(|&existing| existing == key) {
            self.order.remove(pos);
            self.order.push_back(key);
        }
        Some((bytes, media_type))
    }
}

fn parse_requested_width(query: Option<&str>) -> u32 {
    query
        .and_then(|q| {
            q.split('&').find_map(|part| {
                let (name, value) = part.split_once('=')?;
                if name == "w" {
                    value.parse::<u32>().ok()
                } else {
                    None
                }
            })
        })
        .unwrap_or(0)
        .min(10_000)
}

fn handle_protocol(request: Request<Vec<u8>>, gateway: &Arc<Mutex<Gateway>>) -> Response<Cow<'static, [u8]>> {
    if request.method() != "GET" {
        return plain_response(405, "Method Not Allowed", "method not allowed");
    }
    let path = request.uri().path().to_string();
    match path.as_str() {
        "/app/" | "/app/index.html" => app_asset(INDEX_HTML, "text/html; charset=utf-8"),
        "/app/css/reader.css" => app_asset(READER_CSS, "text/css; charset=utf-8"),
        "/app/js/main.js" => app_asset(MAIN_JS, "text/javascript; charset=utf-8"),
        "/app/js/page-geometry.js" => app_asset(PAGE_GEOMETRY_JS, "text/javascript; charset=utf-8"),
        "/app/js/code-highlight.js" => app_asset(CODE_HIGHLIGHT_JS, "text/javascript; charset=utf-8"),
        "/app/fonts/uly-wenkai.woff2" => static_asset(FONT_WENKAI, "font/woff2"),
        "/app/fonts/uly-source-serif.woff2" => static_asset(FONT_SOURCE_SERIF, "font/woff2"),
        "/app/fonts/uly-latin-serif-regular.woff2" => static_asset(FONT_LATIN_SERIF_REGULAR, "font/woff2"),
        "/app/fonts/uly-latin-serif-italic.woff2" => static_asset(FONT_LATIN_SERIF_ITALIC, "font/woff2"),
        "/app/fonts/uly-latin-serif-bold.woff2" => static_asset(FONT_LATIN_SERIF_BOLD, "font/woff2"),
        "/app/fonts/uly-latin-serif-bold-italic.woff2" => static_asset(FONT_LATIN_SERIF_BOLD_ITALIC, "font/woff2"),
        other => {
            if let Some(rest) = other.strip_prefix("/book/") {
                let parts: Vec<&str> = rest.split('/').collect();
                if parts.len() == 3 && parts[1] == "r" {
                    if let Ok(id) = parts[2].parse::<u32>() {
                        let width = parse_requested_width(request.uri().query());
                        let response = {
                            let mut gw = match gateway.lock() {
                                Ok(g) => g,
                                Err(_) => return plain_response(500, "Internal Server Error", "gateway unavailable"),
                            };
                            if gw.token != parts[0] {
                                None
                            } else if let Some((bytes, media_type)) = gw.take_response(ResourceKey { id, width }) {
                                Some((bytes, media_type))
                            } else if width != 0 {
                                // A targeted entry evicted between notification and fetch can still
                                // fall back to the original/default render rather than 404.
                                gw.take_response(ResourceKey { id, width: 0 })
                            } else {
                                None
                            }
                        };
                        if let Some((bytes, media_type)) = response {
                            return resource_response(bytes, &media_type);
                        }
                    }
                }
            }
            plain_response(404, "Not Found", "not found")
        }
    }
}

fn app_asset(body: &'static str, mime: &'static str) -> Response<Cow<'static, [u8]>> {
    static_asset_with_csp(body.as_bytes(), mime, true)
}

fn static_asset(body: &'static [u8], mime: &'static str) -> Response<Cow<'static, [u8]>> {
    static_asset_with_csp(body, mime, true)
}

fn static_asset_with_csp(body: &'static [u8], mime: &'static str, with_csp: bool) -> Response<Cow<'static, [u8]>> {
    let mut builder = Response::builder()
        .status(200)
        .header(CONTENT_TYPE, mime)
        .header("X-Content-Type-Options", "nosniff")
        .header("Cache-Control", "no-store");
    if with_csp {
        builder = builder.header("Content-Security-Policy", CSP).header("Referrer-Policy", "no-referrer");
    }
    builder
        .body(Cow::Borrowed(body))
        .unwrap_or_else(|_| plain_response(500, "text/plain", "response error"))
}

fn resource_response(bytes: Arc<Vec<u8>>, media_type: &str) -> Response<Cow<'static, [u8]>> {
    let mime = if media_type.len() <= 64 && media_type.bytes().all(|b| b.is_ascii_graphic() || b == b' ') && !media_type.is_empty() {
        media_type
    } else {
        "application/octet-stream"
    };
    let mut builder = Response::builder()
        .status(200)
        .header(CONTENT_TYPE, mime)
        .header("X-Content-Type-Options", "nosniff")
        .header("Cache-Control", "no-store");
    if mime == "image/svg+xml" {
        builder = builder.header("Content-Security-Policy", "default-src 'none'; style-src 'unsafe-inline'");
    }
    let body = match Arc::try_unwrap(bytes) {
        Ok(vec) => Cow::Owned(vec),
        Err(shared) => Cow::Owned(shared.as_ref().clone()),
    };
    builder
        .body(body)
        .unwrap_or_else(|_| plain_response(500, "text/plain", "response error"))
}

fn plain_response(status: u16, mime: &'static str, body: &'static str) -> Response<Cow<'static, [u8]>> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, mime)
        .header("X-Content-Type-Options", "nosniff")
        .header("Cache-Control", "no-store")
        .body(Cow::Borrowed(body.as_bytes()))
        .unwrap_or_else(|_| Response::new(Cow::Borrowed(b"error".as_slice())))
}

// ---------------------------------------------------------------------------
// Worker commands / events
// ---------------------------------------------------------------------------

enum WorkerCmd {
    Open { request_id: u64, path: PathBuf },
    LoadSection { generation: u64, book_id: u64, section: SectionId, target: Option<Locator> },
    ProbeSection { generation: u64, book_id: u64, section: SectionId },
    RequestResources { generation: u64, book_id: u64, ids: Vec<ResourceId>, widths: HashMap<u32, u32> },
    SaveEpub3As { request_id: u64, generation: u64, book_id: u64, path: PathBuf },
    CheckEpub { request_id: u64, generation: u64, book_id: u64 },
    PreviewToc { request_id: u64, generation: u64, book_id: u64, options: TocOptions },
    ApplyToc { request_id: u64, generation: u64, book_id: u64, options: TocOptions, anchor_section: Option<SectionId> },
    CloseBook { generation: u64, book_id: u64 },
    Shutdown,
}

enum UserEvent {
    Ipc(String),
    Menu(String),
    Worker(WorkerMsg),
    CaptureWake,
}

enum WorkerMsg {
    BookOpened { request_id: u64, generation: u64, book_id: u64, format: String, info: PublicationInfo, section_count: u32, start: SectionId, path: PathBuf, toc_rules: Vec<TocRuleInfo> },
    OpenFailed { request_id: u64, generation: u64, error: UserError },
    SectionReady { generation: u64, book_id: u64, document: SectionDocument, target: Option<Locator> },
    SectionFailed { generation: u64, book_id: u64, section: SectionId, error: UserError },
    SectionProbed { generation: u64, book_id: u64, section: SectionId, resource_id: ResourceId, width: u32, height: u32 },
    ResourcesReady { generation: u64, book_id: u64, ready: Vec<ResourceId>, failed: Vec<ResourceFailure>, media: Vec<ResourceMedia>, widths: HashMap<u32, u32> },
    SaveEpub3Done { request_id: u64, generation: u64, book_id: u64, path: PathBuf, bytes: u64 },
    SaveEpub3Failed { request_id: u64, generation: u64, book_id: u64, error: UserError },
    EpubCheckDone { request_id: u64, generation: u64, book_id: u64, report: crate::check::CheckReport },
    EpubCheckFailed { request_id: u64, generation: u64, book_id: u64, error: UserError },
    TocPreview { request_id: u64, generation: u64, book_id: u64, result: TocGeneration },
    TocPreviewFailed { request_id: u64, generation: u64, book_id: u64, error: UserError },
    TocApplied { request_id: u64, generation: u64, book_id: u64, result: TocApplyResult },
    TocApplyFailed { request_id: u64, generation: u64, book_id: u64, error: UserError },
}

#[derive(Debug, Clone, Serialize)]
struct ResourceMedia {
    id: ResourceId,
    kind: String,
    ink: Option<String>,
    mono: bool,
}

#[derive(Debug, Clone, Serialize)]
struct ResourceFailure {
    id: ResourceId,
    code: String,
}

fn emit(proxy: &EventLoopProxy<UserEvent>, msg: WorkerMsg) {
    let _ = proxy.send_event(UserEvent::Worker(msg));
}

fn new_token(generation: u64) -> String {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{:x}{:x}", nanos, generation)
}

fn format_error_to_user(e: &FormatError) -> UserError {
    match e {
        FormatError::Encrypted => UserError::new(
            "drm_protected",
            "这本书受 DRM 或加密保护，暂不支持打开。",
            Some("请选择未加密的 EPUB、PDF、MOBI 或 AZW3 文件。"),
        ),
        FormatError::FixedLayout => UserError::new(
            "fixed_layout",
            "固定版式 EPUB 暂不支持。",
            Some("请选择可重排（reflowable）的 EPUB 文件。"),
        ),
        FormatError::UnsupportedFormat => UserError::new(
            "unsupported_format",
            "不支持的文件格式。",
            Some("请选择 EPUB、Markdown、TXT、PDF、MOBI 或 AZW3 文件（.epub / .md / .txt / .pdf / .mobi / .prc / .azw / .azw3）。"),
        ),
        FormatError::NotImplemented(format) => UserError::new(
            "format_not_implemented",
            &format!("{format} 格式暂未支持。"),
            Some("当前支持 EPUB、Markdown、PDF、MOBI 与 AZW3 文件。"),
        ),
        FormatError::InvalidArchive(msg) => UserError::new(
            "invalid_archive",
            "文件可能已损坏，或不是有效的 EPUB 压缩包。",
            if msg.is_empty() { Some("按 ⌘O 选择其他文件。") } else { Some("按 ⌘O 选择其他文件。") },
        ),
        FormatError::InvalidPackage(_msg) => UserError::new(
            "invalid_package",
            "EPUB 的书籍信息损坏或不完整。",
            Some("按 ⌘O 选择其他文件。"),
        ),
        FormatError::InvalidDocument(_msg) => UserError::new(
            "invalid_document",
            "文件可能已损坏，或不是有效的 PDF / MOBI / AZW3 文档。",
            Some("按 ⌘O 选择其他文件。"),
        ),
        FormatError::ResourceTooLarge => UserError::new("too_large", "文件内容超出大小限制。", Some("按 ⌘O 选择其他文件。")),
        FormatError::NotFound => UserError::new("not_found", "文件不存在或无法读取。", Some("按 ⌘O 选择其他文件。")),
        FormatError::Io(err) => UserError::new("io_error", &format!("无法读取文件：{err}"), Some("请检查文件权限后重试。")),
    }
}

fn toc_error_to_user(e: &FormatError) -> UserError {
    match e {
        FormatError::InvalidDocument(msg) => UserError::new(
            "invalid_toc_rule",
            msg,
            Some("请检查规则 ID 或自定义正则表达式后重试。"),
        ),
        FormatError::NotImplemented(_) => UserError::new(
            "unsupported_format",
            "目录规则设置仅支持 TXT 文件。",
            Some("请打开一本 TXT 图书。"),
        ),
        _ => format_error_to_user(e),
    }
}

fn content_error_to_user(e: &ContentError) -> UserError {
    match e {
        ContentError::SectionTooLarge => UserError::new("section_too_large", "这一章节超出大小限制，无法显示。", None),
        _ => UserError::new("section_failed", "这一章节的内容无法显示。", None),
    }
}

fn worker_loop(
    rx: mpsc::Receiver<WorkerCmd>,
    proxy: EventLoopProxy<UserEvent>,
    gateway: Arc<Mutex<Gateway>>,
    limits: Limits,
) {
    let mut generation: u64 = 0;
    let mut book_id: u64 = 0;
    let mut token = String::new();
    let mut source: Option<Box<dyn PublicationSource>> = None;
    let mut current_format = String::new();
    let mut current_path: Option<PathBuf> = None;
    let mut media_cache: HashMap<u32, crate::media::ImageMeta> = HashMap::new();

    while let Ok(cmd) = rx.recv() {
        match cmd {
            WorkerCmd::Shutdown => break,
            WorkerCmd::CloseBook { generation: g, book_id: b } => {
                if g != generation || b != book_id {
                    continue;
                }
                // Drop the book, its cached resources and classification data.
                // The generation counter stays monotonic so late events from the
                // closed book cannot match the next opened book.
                source = None;
                media_cache.clear();
                current_format.clear();
                current_path = None;
                token.clear();
                book_id = 0;
                if let Ok(mut gw) = gateway.lock() {
                    gw.reset("");
                }
            }
            WorkerCmd::Open { request_id, path } => {
                generation = generation.wrapping_add(1);
                book_id = generation;
                token = new_token(generation);
                if let Ok(mut gw) = gateway.lock() {
                    gw.reset(&token);
                }
                media_cache.clear();
                source = None;
                let format = crate::formats::PublicationFormat::from_path(&path)
                    .map(|f| f.display_name().to_string())
                    .unwrap_or_default();
                match open_publication(&path, &limits) {
                    Ok(src) => {
                        let section_count = src.section_count() as u32;
                        let start = src.reading_start();
                        let info = src.info().clone();
                        let toc_rules = src.toc_rules();
                        source = Some(src);
                        current_format = format.clone();
                        current_path = Some(path.clone());
                        emit(&proxy, WorkerMsg::BookOpened { request_id, generation, book_id, format, info, section_count, start, path, toc_rules });
                    }
                    Err(err) => {
                        emit(&proxy, WorkerMsg::OpenFailed { request_id, generation, error: format_error_to_user(&err) });
                    }
                }
            }
            WorkerCmd::LoadSection { generation: g, book_id: b, section, target } => {
                if g != generation || b != book_id {
                    continue;
                }
                let Some(src) = source.as_mut() else {
                    emit(&proxy, WorkerMsg::SectionFailed { generation, book_id, section, error: UserError::new("no_book", "没有打开的书。", None) });
                    continue;
                };
                let result = src
                    .load_section_raw(section, &limits)
                    .map_err(|e| (format_error_to_user(&e), true))
                    .and_then(|raw| normalize_section(raw, src.as_mut(), &limits, &token).map_err(|e| (content_error_to_user(&e), false)));
                match result {
                    Ok(mut normalized) => {
                        // Preload embedded publisher fonts into the gateway so @font-face
                        // URLs referenced by the section CSS resolve before layout.
                        let mut ready_fonts: Vec<ResourceId> = Vec::new();
                        for fid in normalized.document.fonts_ready.iter().copied().take(32) {
                            let already = gateway
                                .lock()
                                .map(|gw| gw.token == token && gw.entries.contains_key(&ResourceKey { id: fid.0, width: 0 }))
                                .unwrap_or(false);
                            if already {
                                ready_fonts.push(fid);
                                continue;
                            }
                            let Some(res) = src.resource_ref(fid) else { continue; };
                            if res.kind != ResourceKind::Font { continue; }
                            match src.read_resource(&res, &limits) {
                                Ok(bytes) => {
                                    if let Ok(mut gw) = gateway.lock() {
                                        gw.insert(ResourceKey { id: fid.0, width: 0 }, bytes, res.media_type.clone(), limits.cache_bytes_max);
                                    }
                                    ready_fonts.push(fid);
                                }
                                Err(_) => {
                                    // Missing/rejected font: keep reading with fallbacks.
                                }
                            }
                        }
                        normalized.document.fonts_ready = ready_fonts;
                        emit(&proxy, WorkerMsg::SectionReady { generation, book_id, document: normalized.document, target });
                    }
                    Err((error, _)) => {
                        emit(&proxy, WorkerMsg::SectionFailed { generation, book_id, section, error });
                    }
                }
            }
            WorkerCmd::ProbeSection { generation: g, book_id: b, section } => {
                if g != generation || b != book_id || current_format != "PDF" {
                    continue;
                }
                let Some(src) = source.as_mut() else { continue; };
                let rid = ResourceId(section.0);
                let Some(res) = src.resource_ref(rid) else { continue; };
                if res.kind != ResourceKind::Image {
                    continue;
                }
                // Prefetch probe is best-effort: read only the PNG header to get
                // intrinsic page dimensions without normalizing HTML or rendering.
                let Ok(prefix) = src.read_resource_prefix(&res, limits.image_probe_prefix_max, false) else {
                    continue;
                };
                let (width, height) = match crate::media::probe_raster(&prefix) {
                    crate::media::ProbeOutcome::Ok(info) => (info.width, info.height),
                    _ => continue,
                };
                emit(
                    &proxy,
                    WorkerMsg::SectionProbed {
                        generation,
                        book_id,
                        section,
                        resource_id: rid,
                        width,
                        height,
                    },
                );
            }
            WorkerCmd::SaveEpub3As { request_id, generation: g, book_id: b, path } => {
                if g != generation || b != book_id {
                    continue;
                }
                let Some(src) = source.as_mut() else {
                    emit(
                        &proxy,
                        WorkerMsg::SaveEpub3Failed {
                            request_id,
                            generation,
                            book_id,
                            error: UserError::new("no_book", "没有打开的书。", None),
                        },
                    );
                    continue;
                };
                match src.save_epub3_to_file(&path, &limits) {
                    Ok(()) => {
                        let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                        if debug_enabled() {
                            eprintln!("[save] wrote {} bytes to {}", bytes, path.display());
                        }
                        emit(
                            &proxy,
                            WorkerMsg::SaveEpub3Done {
                                request_id,
                                generation,
                                book_id,
                                path,
                                bytes,
                            },
                        );
                    }
                    Err(FormatError::NotImplemented(_)) => emit(
                        &proxy,
                        WorkerMsg::SaveEpub3Failed {
                            request_id,
                            generation,
                            book_id,
                            error: UserError::new(
                                "unsupported_format",
                                "仅支持将 EPUB 或 TXT 文件另存为 EPUB3。",
                                Some("请先打开一本 EPUB 或 TXT 图书。"),
                            ),
                        },
                    ),
                    Err(err) => emit(
                        &proxy,
                        WorkerMsg::SaveEpub3Failed {
                            request_id,
                            generation,
                            book_id,
                            error: format_error_to_user(&err),
                        },
                    ),
                }
            }
            WorkerCmd::CheckEpub { request_id, generation: g, book_id: b } => {
                if g != generation || b != book_id {
                    continue;
                }
                let Some(src) = source.as_mut() else {
                    emit(&proxy, WorkerMsg::EpubCheckFailed {
                        request_id, generation, book_id,
                        error: UserError::new("no_book", "没有打开的书。", None),
                    });
                    continue;
                };
                if current_format != "EPUB" {
                    emit(&proxy, WorkerMsg::EpubCheckFailed {
                        request_id, generation, book_id,
                        error: UserError::new("not_epub", "当前文件不是 EPUB。", Some("“检查 EPUB…”仅支持 EPUB 文件。")),
                    });
                    continue;
                }
                let path = current_path.clone().unwrap_or_else(|| PathBuf::from("unknown.epub"));
                let report = crate::check::check_epub_source(src.as_mut(), &path, &limits, false);
                emit(&proxy, WorkerMsg::EpubCheckDone { request_id, generation, book_id, report });
            }
            WorkerCmd::PreviewToc { request_id, generation: g, book_id: b, options } => {
                if g != generation || b != book_id {
                    continue;
                }
                let Some(src) = source.as_mut() else {
                    emit(
                        &proxy,
                        WorkerMsg::TocPreviewFailed {
                            request_id,
                            generation,
                            book_id,
                            error: UserError::new("no_book", "没有打开的书。", None),
                        },
                    );
                    continue;
                };
                match src.preview_toc(&options, &limits) {
                    Ok(result) => emit(
                        &proxy,
                        WorkerMsg::TocPreview {
                            request_id,
                            generation,
                            book_id,
                            result,
                        },
                    ),
                    Err(err) => emit(
                        &proxy,
                        WorkerMsg::TocPreviewFailed {
                            request_id,
                            generation,
                            book_id,
                            error: toc_error_to_user(&err),
                        },
                    ),
                }
            }
            WorkerCmd::ApplyToc { request_id, generation: g, book_id: b, options, anchor_section } => {
                if g != generation || b != book_id {
                    continue;
                }
                let Some(src) = source.as_mut() else {
                    emit(
                        &proxy,
                        WorkerMsg::TocApplyFailed {
                            request_id,
                            generation,
                            book_id,
                            error: UserError::new("no_book", "没有打开的书。", None),
                        },
                    );
                    continue;
                };
                match src.apply_toc(&options, &limits, anchor_section) {
                    Ok(result) => emit(
                        &proxy,
                        WorkerMsg::TocApplied {
                            request_id,
                            generation,
                            book_id,
                            result,
                        },
                    ),
                    Err(err) => emit(
                        &proxy,
                        WorkerMsg::TocApplyFailed {
                            request_id,
                            generation,
                            book_id,
                            error: toc_error_to_user(&err),
                        },
                    ),
                }
            }
            WorkerCmd::RequestResources { generation: g, book_id: b, ids, widths } => {
                if g != generation || b != book_id {
                    continue;
                }
                let mut ready = Vec::new();
                let mut failed = Vec::new();
                let mut ready_widths: HashMap<u32, u32> = HashMap::new();
                let is_pdf = current_format == "PDF";
                for rid in ids.into_iter().take(64) {
                    let width = widths.get(&rid.0).copied().unwrap_or(0).min(10_000);
                    let key = ResourceKey { id: rid.0, width };
                    let already = gateway
                        .lock()
                        .map(|gw| gw.token == token && gw.entries.contains_key(&key))
                        .unwrap_or(false);
                    if already {
                        if debug_enabled() {
                            eprintln!("[resources] hit id={} width={}", rid.0, width);
                        }
                        ready.push(rid);
                        ready_widths.insert(rid.0, width);
                        continue;
                    }
                    let Some(src) = source.as_mut() else {
                        failed.push(ResourceFailure { id: rid, code: "no_book".into() });
                        continue;
                    };
                    let Some(res) = src.resource_ref(rid) else {
                        failed.push(ResourceFailure { id: rid, code: "not_found".into() });
                        continue;
                    };

                    if res.kind == ResourceKind::Image && is_pdf {
                        // PDF pages rasterize on demand at the device width the reader will display.
                        match src.read_resource_at(&res, &limits, Some(ResourceTarget { width_px: width })) {
                            Ok(bytes) => {
                                media_cache.insert(rid.0, classify_image(&bytes, &res.media_type));
                                if let Ok(mut gw) = gateway.lock() {
                                    gw.insert(key, bytes, res.media_type.clone(), limits.cache_bytes_max);
                                }
                                ready.push(rid);
                                ready_widths.insert(rid.0, width);
                            }
                            Err(err) => {
                                failed.push(ResourceFailure { id: rid, code: format_error_code(&err).into() });
                            }
                        }
                        continue;
                    }

                    if res.kind == ResourceKind::Image && !is_pdf {
                        // Reuse the cached original (width 0) when a new display width is requested.
                        let cached_original = gateway.lock().ok().and_then(|gw| {
                            if gw.token != token {
                                return None;
                            }
                            gw.entries
                                .get(&ResourceKey { id: rid.0, width: 0 })
                                .map(|e| e.bytes.as_ref().clone())
                        });
                        let original = match cached_original {
                            Some(bytes) => Some(bytes),
                            None => match src.read_resource(&res, &limits) {
                                Ok(bytes) => {
                                    media_cache.insert(rid.0, classify_image(&bytes, &res.media_type));
                                    if let Ok(mut gw) = gateway.lock() {
                                        gw.insert(
                                            ResourceKey { id: rid.0, width: 0 },
                                            bytes.clone(),
                                            res.media_type.clone(),
                                            limits.cache_bytes_max,
                                        );
                                    }
                                    Some(bytes)
                                }
                                Err(err) => {
                                    failed.push(ResourceFailure { id: rid, code: format_error_code(&err).into() });
                                    None
                                }
                            },
                        };
                        let Some(original) = original else { continue; };
                        let meta = *media_cache.get(&rid.0).unwrap_or(&crate::media::ImageMeta::photo());
                        let derived = if width > 0 && res.media_type != "image/svg+xml" {
                            display_derivative(&original, &res.media_type, width, &meta, &limits)
                        } else {
                            None
                        };
                        let (bytes, media_type) = match derived {
                            Some(pair) => pair,
                            None => (original, res.media_type.clone()),
                        };
                        if let Ok(mut gw) = gateway.lock() {
                            gw.insert(key, bytes, media_type, limits.cache_bytes_max);
                        }
                        ready.push(rid);
                        ready_widths.insert(rid.0, width);
                        continue;
                    }

                    match src.read_resource_at(&res, &limits, if width > 0 { Some(ResourceTarget { width_px: width }) } else { None }) {
                        Ok(bytes) => {
                            if let Ok(mut gw) = gateway.lock() {
                                gw.insert(key, bytes, res.media_type.clone(), limits.cache_bytes_max);
                            }
                            ready.push(rid);
                            ready_widths.insert(rid.0, width);
                        }
                        Err(err) => {
                            failed.push(ResourceFailure { id: rid, code: format_error_code(&err).into() });
                        }
                    }
                }
                let media = ready
                    .iter()
                    .filter_map(|rid| {
                        media_cache.get(&rid.0).map(|m| ResourceMedia {
                            id: *rid,
                            kind: m.kind.to_string(),
                            ink: m.ink.map(str::to_string),
                            mono: m.mono,
                        })
                    })
                    .collect();
                // Keep classification metadata bounded to resources that the
                // gateway still retains (or just delivered in this batch).
                if let Ok(gw) = gateway.lock() {
                    let ready_ids: std::collections::HashSet<u32> = ready.iter().map(|r| r.0).collect();
                    media_cache.retain(|id, _| {
                        ready_ids.contains(id)
                            || gw.entries.contains_key(&ResourceKey { id: *id, width: 0 })
                            || gw.entries.keys().any(|k| k.id == *id)
                    });
                }
                emit(&proxy, WorkerMsg::ResourcesReady { generation, book_id, ready, failed, media, widths: ready_widths });
            }
        }
    }
}


fn format_error_code(e: &FormatError) -> &'static str {
    match e {
        FormatError::ResourceTooLarge => "too_large",
        FormatError::NotFound => "not_found",
        FormatError::Encrypted => "encrypted",
        FormatError::NotImplemented(_) => "not_implemented",
        FormatError::UnsupportedFormat => "unsupported_format",
        FormatError::InvalidDocument(_) => "invalid_document",
        _ => "invalid",
    }
}

// ---------------------------------------------------------------------------
// IPC handling (main thread)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum UiToHost {
    OpenBook { request_id: u64 },
    OpenLibraryItem { request_id: u64, id: String },
    FavoriteAdd { id: String },
    FavoriteRemove { id: String },
    LoadSection { generation: u64, book_id: u64, section: SectionId, target: Option<Locator> },
    ProbeSection { generation: u64, book_id: u64, section: SectionId },
    RequestResources {
        generation: u64,
        book_id: u64,
        ids: Vec<ResourceId>,
        #[serde(default)]
        widths: HashMap<String, u32>,
    },
    LocationChanged { generation: u64, book_id: u64, location: ReadingLocation, chapter_page: u32, chapter_pages: u32 },
    UpdateSettings { generation: u64, settings: ReaderSettings },
    CloseBook { generation: u64, book_id: u64 },
    SetFocusMode { enabled: bool },
    SaveEpub3As { request_id: u64, generation: u64, book_id: u64 },
    PrintBook { request_id: u64, generation: u64, book_id: u64 },
    PreviewToc { request_id: u64, generation: u64, book_id: u64, options: TocOptions },
    ApplyToc { request_id: u64, generation: u64, book_id: u64, options: TocOptions, anchor_section: Option<SectionId> },
    DebugLog { message: String },
    RequestQuit,
    Ready,
}

#[derive(Default)]
struct IpcEffect {
    ready: bool,
    quit: bool,
}

fn debug_enabled() -> bool {
    std::env::var_os("ULY_DEBUG").is_some()
}

fn handle_ipc(
    body: &str,
    worker_tx: &mpsc::Sender<WorkerCmd>,
    webview: &WebView,
    window: &Window,
    settings: &mut ReaderSettings,
    library: &mut Library,
    generation: &mut u64,
    current_book: &mut Option<CurrentBook>,
    focus_mode: &mut bool,
    focus_snapshot: &mut WindowFrameSnapshot,
) -> IpcEffect {
    let mut effect = IpcEffect::default();
    if body.len() > 64 * 1024 {
        return effect;
    }
    let msg: UiToHost = match serde_json::from_str(body) {
        Ok(m) => m,
        Err(err) => {
            if debug_enabled() {
                eprintln!("[ipc] parse failed: {err}");
            }
            return effect;
        }
    };
    match msg {
        UiToHost::OpenBook { request_id } => {
            // Native file panel on the main thread; JS never supplies a path.
            if let Some(path) = pick_book_file() {
                let _ = worker_tx.send(WorkerCmd::Open { request_id, path });
            }
        }
        UiToHost::OpenLibraryItem { request_id, id } => {
            // Only ids already in the library are resolvable; JS never sends paths.
            let Some(path) = library.find(&id) else {
                send_library_snapshot(webview, library);
                send_library_notice(webview, "这本书已不在最近阅读或收藏中。");
                return effect;
            };
            // Distinguish a missing file from a transient access denial: do not
            // destroy favorites/recents just because the sandbox denied access.
            match std::fs::metadata(&path) {
                Ok(meta) if meta.is_file() => {}
                Ok(_) => {
                    if library.remove_book(&id) {
                        library.persist();
                    }
                    send_library_snapshot(webview, library);
                    send_library_notice(webview, "这不是可读取的文件，已从列表中移除。");
                    return effect;
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    if library.remove_book(&id) {
                        library.persist();
                    }
                    send_library_snapshot(webview, library);
                    send_library_notice(webview, "找不到文件，已从列表中移除。");
                    return effect;
                }
                Err(_) => {
                    send_library_snapshot(webview, library);
                    send_library_notice(webview, "无法访问这个文件，请重新从“打开文件…”选择。");
                    return effect;
                }
            }
            let _ = worker_tx.send(WorkerCmd::Open { request_id, path });
        }
        UiToHost::FavoriteAdd { id } => {
            if library.add_favorite(&id) {
                library.persist();
            }
            send_library_snapshot(webview, library);
        }
        UiToHost::FavoriteRemove { id } => {
            if library.remove_favorite(&id) {
                library.persist();
            }
            send_library_snapshot(webview, library);
        }
        UiToHost::LoadSection { generation: g, book_id, section, target } => {
            let _ = worker_tx.send(WorkerCmd::LoadSection { generation: g, book_id, section, target });
        }
        UiToHost::ProbeSection { generation: g, book_id, section } => {
            let _ = worker_tx.send(WorkerCmd::ProbeSection { generation: g, book_id, section });
        }
        UiToHost::RequestResources { generation: g, book_id, ids, widths } => {
            // JSON object keys are strings; normalize them to numeric resource ids.
            let widths = widths
                .into_iter()
                .filter_map(|(k, v)| k.parse::<u32>().ok().map(|id| (id, v)))
                .collect();
            let _ = worker_tx.send(WorkerCmd::RequestResources { generation: g, book_id, ids, widths });
        }
        UiToHost::LocationChanged { generation: g, book_id: _b, location: loc, chapter_page: p, chapter_pages: n } => {
            if g == *generation {
                // In-memory session location only; persistence is P2.
                if debug_enabled() {
                    eprintln!(
                        "[location] section={} anchor={:?} page={}/{}",
                        loc.section.0, loc.anchor, p, n
                    );
                }
            }
        }
        UiToHost::UpdateSettings { generation: g, settings: incoming } => {
            if g == *generation || *generation == 0 {
                *settings = incoming.normalized();
                persist_settings(settings);
                if debug_enabled() {
                    eprintln!(
                        "[settings] font={} size={} line={} gap={} tracking={} bg={:?}",
                        settings.font,
                        settings.font_size_px,
                        settings.line_height,
                        settings.paragraph_gap_em,
                        settings.letter_spacing_em,
                        settings.background
                    );
                }
                send_settings_payload(webview, settings, current_book.as_ref(), "theme_changed");
            }
        }
        UiToHost::SaveEpub3As { request_id, generation: g, book_id } => {
            let active = current_book
                .as_ref()
                .filter(|b| {
                    supports_epub3_save(&b.format)
                        && b.generation == g
                        && b.book_id == book_id
                        && *generation == g
                })
                .cloned();
            match active {
                Some(book) => {
                    let suggested = suggested_epub3_name(&book.path);
                    if let Some(path) = pick_save_epub_file(&suggested) {
                        let _ = worker_tx.send(WorkerCmd::SaveEpub3As {
                            request_id,
                            generation: g,
                            book_id,
                            path,
                        });
                    } else {
                        send_json(webview, &json!({
                            "type": "save_epub3_cancelled",
                            "request_id": request_id,
                            "generation": g,
                            "book_id": book_id,
                        }));
                    }
                }
                None => {
                    send_json(webview, &json!({
                        "type": "save_epub3_failed",
                        "request_id": request_id,
                        "generation": g,
                        "book_id": book_id,
                        "error": UserError::new(
                            "no_book",
                            "请先打开一本 EPUB 或 TXT 图书。",
                            Some("仅支持将 EPUB 或 TXT 文件另存为 EPUB3。"),
                        ),
                    }));
                }
            }
        }
        UiToHost::PrintBook { request_id, generation: g, book_id } => {
            let active = current_book.as_ref().filter(|b| {
                b.generation == g && b.book_id == book_id && *generation == g
            });
            if active.is_some() {
                activate_app_for_dialog();
                match print_webview(webview) {
                    Ok(()) => {
                        send_json(webview, &json!({
                            "type": "print_done",
                            "request_id": request_id,
                            "generation": g,
                            "book_id": book_id,
                        }));
                    }
                    Err(err) => {
                        send_json(webview, &json!({
                            "type": "print_failed",
                            "request_id": request_id,
                            "generation": g,
                            "book_id": book_id,
                            "error": UserError::new("print_failed", "无法打开打印面板。", Some(&err.to_string())),
                        }));
                    }
                }
            } else {
                send_json(webview, &json!({
                    "type": "print_failed",
                    "request_id": request_id,
                    "generation": g,
                    "book_id": book_id,
                    "error": UserError::new("no_book", "请先打开一本图书。", None),
                }));
            }
        }
        UiToHost::PreviewToc { request_id, generation: g, book_id, options } => {
            let active = current_book.as_ref().filter(|b| {
                (b.format.eq_ignore_ascii_case("TXT") || b.format.eq_ignore_ascii_case("TEXT"))
                    && b.generation == g
                    && b.book_id == book_id
                    && *generation == g
            });
            if active.is_some() {
                let _ = worker_tx.send(WorkerCmd::PreviewToc { request_id, generation: g, book_id, options });
            } else {
                send_json(webview, &json!({
                    "type": "toc_preview_failed",
                    "request_id": request_id,
                    "generation": g,
                    "book_id": book_id,
                    "error": UserError::new("no_book", "请先打开一本 TXT 图书。", Some("目录规则设置仅支持 TXT 文件。")),
                }));
            }
        }
        UiToHost::ApplyToc { request_id, generation: g, book_id, options, anchor_section } => {
            let active = current_book.as_ref().filter(|b| {
                (b.format.eq_ignore_ascii_case("TXT") || b.format.eq_ignore_ascii_case("TEXT"))
                    && b.generation == g
                    && b.book_id == book_id
                    && *generation == g
            });
            if active.is_some() {
                let _ = worker_tx.send(WorkerCmd::ApplyToc { request_id, generation: g, book_id, options, anchor_section });
            } else {
                send_json(webview, &json!({
                    "type": "toc_apply_failed",
                    "request_id": request_id,
                    "generation": g,
                    "book_id": book_id,
                    "error": UserError::new("no_book", "请先打开一本 TXT 图书。", Some("目录规则设置仅支持 TXT 文件。")),
                }));
            }
        }
        UiToHost::CloseBook { generation: g, book_id: b } => {
            if *focus_mode && set_focus_mode(window, webview, false, focus_mode, focus_snapshot) {
                send_json(webview, &json!({ "type": "focus_mode_changed", "enabled": false }));
            }
            let _ = window.set_title("UlyReader");
            if let Some(book) = current_book.as_ref() {
                if book.generation == g && book.book_id == b {
                    *current_book = None;
                }
            }
            let _ = worker_tx.send(WorkerCmd::CloseBook { generation: g, book_id: b });
        }
        UiToHost::SetFocusMode { enabled } => {
            if (enabled && current_book.is_some()) || (!enabled && *focus_mode) {
                if set_focus_mode(window, webview, enabled, focus_mode, focus_snapshot) {
                    send_json(webview, &json!({ "type": "focus_mode_changed", "enabled": *focus_mode }));
                }
            }
        }
        UiToHost::DebugLog { message } => {
            if debug_enabled() {
                let clipped: String = message.chars().take(500).collect();
                eprintln!("[js] {clipped}");
            }
        }
        UiToHost::RequestQuit => {
            if confirm_quit_dialog() {
                effect.quit = true;
            }
        }
        UiToHost::Ready => {
            effect.ready = true;
        }
    }
    effect
}

fn handle_worker_msg(
    msg: WorkerMsg,
    webview: &WebView,
    window: &Window,
    generation: &mut u64,
    settings: &ReaderSettings,
    current_book: Option<&CurrentBook>,
    library: &mut Library,
) {
    match msg {
        WorkerMsg::BookOpened { request_id, generation: g, book_id, format, info, section_count, start, path, toc_rules } => {
            *generation = g;
            if debug_enabled() {
                eprintln!("[book] opened gen={g} id={book_id} title={:?} sections={section_count} start={}", info.title, start.0);
            }
            if library.record_opened(&path) {
                library.persist();
            }
            send_library_snapshot(webview, library);
            window.set_title(&info.title);
            let theme = ReadingTheme::from_settings(settings);
            let typography_plan = TypographyPlan::resolve(info.language.as_deref(), settings);
            let toc = info
                .toc
                .iter()
                .map(|item| {
                    json!({
                        "title": item.title,
                        "section": item.section,
                        "fragment": item.fragment,
                        "depth": item.depth,
                    })
                })
                .collect::<Vec<_>>();
            let payload = json!({
                "type": "book_opened",
                "request_id": request_id,
                "generation": g,
                "book_id": book_id,
                "format": format,
                "info": { "title": info.title, "authors": info.authors, "language": info.language, "toc": toc },
                "toc_rules": toc_rules,
                "section_count": section_count,
                "start": start,
                "theme": theme,
                "settings": settings,
                "typography_plan": typography_plan,
            });
            send_json(webview, &payload);
        }
        WorkerMsg::OpenFailed { request_id, generation: g, error } => {
            *generation = g;
            if debug_enabled() {
                eprintln!("[book] open failed code={} message={:?}", error.code, error.message);
            }
            send_json(webview, &json!({ "type": "open_failed", "request_id": request_id, "error": error }));
        }
        WorkerMsg::SectionReady { generation: g, book_id, document, target } => {
            if debug_enabled() {
                eprintln!(
                    "[section] ready gen={g} section={} html={}B css={}B resources={} target={:?}",
                    document.section.0, document.html.len(), document.css.len(), document.resources.len(), target
                );
            }
            let typography_plan = TypographyPlan::resolve(
                document
                    .lang
                    .as_deref()
                    .or_else(|| current_book.and_then(|b| b.language.as_deref())),
                settings,
            );
            send_json(webview, &json!({
                "type": "section_ready",
                "generation": g,
                "book_id": book_id,
                "document": document,
                "target": target,
                "typography_plan": typography_plan,
            }));
        }
        WorkerMsg::SectionFailed { generation: g, book_id, section, error } => {
            if debug_enabled() {
                eprintln!("[section] failed gen={g} section={} code={} message={:?}", section.0, error.code, error.message);
            }
            send_json(webview, &json!({
                "type": "section_failed",
                "generation": g,
                "book_id": book_id,
                "section": section,
                "error": error,
            }));
        }
        WorkerMsg::SectionProbed { generation: g, book_id, section, resource_id, width, height } => {
            if debug_enabled() {
                eprintln!(
                    "[probe] section={} id={} {}x{} gen={g}",
                    section.0, resource_id.0, width, height
                );
            }
            send_json(webview, &json!({
                "type": "section_probed",
                "generation": g,
                "book_id": book_id,
                "section": section,
                "resource_id": resource_id,
                "width": width,
                "height": height,
            }));
        }
        WorkerMsg::ResourcesReady { generation: g, book_id, ready, failed, media, widths } => {
            if debug_enabled() {
                eprintln!("[resources] ready={} failed={} gen={g}", ready.len(), failed.len());
            }
            send_json(webview, &json!({
                "type": "resources_ready",
                "generation": g,
                "book_id": book_id,
                "ready": ready,
                "failed": failed,
                "media": media,
                "widths": widths,
            }));
        }
        WorkerMsg::SaveEpub3Done { request_id, generation: g, book_id, path, bytes } => {
            if debug_enabled() {
                eprintln!("[save] done gen={g} bytes={bytes} path={}", path.display());
            }
            send_json(webview, &json!({
                "type": "save_epub3_done",
                "request_id": request_id,
                "generation": g,
                "book_id": book_id,
                "path": path.to_string_lossy(),
                "bytes": bytes,
            }));
        }
        WorkerMsg::SaveEpub3Failed { request_id, generation: g, book_id, error } => {
            if debug_enabled() {
                eprintln!("[save] failed code={} message={:?}", error.code, error.message);
            }
            send_json(webview, &json!({
                "type": "save_epub3_failed",
                "request_id": request_id,
                "generation": g,
                "book_id": book_id,
                "error": error,
            }));
        }
        WorkerMsg::EpubCheckDone { request_id, generation: g, book_id, report } => {
            send_json(webview, &json!({
                "type": "epub_check_report",
                "request_id": request_id,
                "generation": g,
                "book_id": book_id,
                "report": report,
            }));
        }
        WorkerMsg::EpubCheckFailed { request_id, generation: g, book_id, error } => {
            send_json(webview, &json!({
                "type": "epub_check_failed",
                "request_id": request_id,
                "generation": g,
                "book_id": book_id,
                "error": error,
            }));
        }
        WorkerMsg::TocPreview { request_id, generation: g, book_id, result } => {
            send_json(webview, &json!({
                "type": "toc_preview",
                "request_id": request_id,
                "generation": g,
                "book_id": book_id,
                "result": result,
            }));
        }
        WorkerMsg::TocPreviewFailed { request_id, generation: g, book_id, error } => {
            send_json(webview, &json!({
                "type": "toc_preview_failed",
                "request_id": request_id,
                "generation": g,
                "book_id": book_id,
                "error": error,
            }));
        }
        WorkerMsg::TocApplied { request_id, generation: g, book_id, result } => {
            send_json(webview, &json!({
                "type": "toc_applied",
                "request_id": request_id,
                "generation": g,
                "book_id": book_id,
                "result": result,
            }));
        }
        WorkerMsg::TocApplyFailed { request_id, generation: g, book_id, error } => {
            send_json(webview, &json!({
                "type": "toc_apply_failed",
                "request_id": request_id,
                "generation": g,
                "book_id": book_id,
                "error": error,
            }));
        }
    }
}

fn send_library_snapshot(webview: &WebView, library: &Library) {
    send_json(webview, &library.snapshot());
}

fn send_library_notice(webview: &WebView, message: &str) {
    send_json(webview, &json!({ "type": "library_notice", "message": message }));
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
fn print_webview(webview: &WebView) -> wry::Result<()> {
    use wry::{PrintMargin, PrintOptions, WebViewExtDarwin};
    webview.print_with_options(&PrintOptions {
        margins: PrintMargin { top: 36.0, right: 36.0, bottom: 36.0, left: 36.0 },
    })
}

#[cfg(not(any(target_os = "macos", target_os = "ios")))]
fn print_webview(webview: &WebView) -> wry::Result<()> {
    webview.print()
}

fn send_json(webview: &WebView, value: &Value) {
    const PREFIX: &[u8] = b"window.__uly && window.__uly.dispatch(";
    const SUFFIX: &[u8] = b");";
    let mut buf = Vec::with_capacity(PREFIX.len() + 1024 + SUFFIX.len());
    buf.extend_from_slice(PREFIX);
    if serde_json::to_writer(&mut buf, value).is_err() {
        return;
    }
    buf.extend_from_slice(SUFFIX);
    let Ok(js) = String::from_utf8(buf) else { return };
    if let Err(err) = webview.evaluate_script(&js) {
        eprintln!("UlyReader: evaluate_script failed: {err}");
    }
}
