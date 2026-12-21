//! PDF publication source backed by macOS PDFKit (metadata, outline, text)
//! and CoreGraphics (page rasterization).
//!
//! Each PDF page is exposed as one fixed-layout section whose HTML references a
//! single lazily-rendered PNG resource. The normal sanitize/normalize pipeline
//! then hydrates and lays out the image through the same path as EPUB images.

use uly_core::*;
use objc2::rc::autoreleasepool;
use objc2::AllocAnyThread;
use objc2_core_foundation::{CFURL, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextGetBytesPerRow, CGBitmapContextGetData, CGColorSpace,
    CGContext, CGImageAlphaInfo, CGPDFBox, CGPDFDocument, CGPDFPage,
};
use objc2_foundation::{NSString, NSURL};
use objc2_pdf_kit::{
    PDFDocument, PDFDocumentAuthorAttribute, PDFDocumentTitleAttribute, PDFOutline,
};
use std::ffi::c_void;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// Default longest edge (in pixels) for a rendered PDF page when the caller
/// does not request a specific display width (e.g. diagnostics, text checks).
const PAGE_LONG_EDGE: f64 = 2400.0;
/// Upper bound on rendered pages kept inside the plugin (the host gateway keeps
/// its own bounded cache of served pages).
const RENDER_CACHE_PAGES: usize = 4;
const RENDER_CACHE_BYTES: usize = 24 * 1024 * 1024;

pub struct PdfSource {
    path: PathBuf,
    info: PublicationInfo,
    page_count: usize,
    limits: Limits,
    title_from_metadata: bool,
    author_from_metadata: bool,
    outline_raw: usize,
    outline_dropped_invalid: usize,
    outline_truncated: bool,
    /// Small LRU of rendered pages keyed by `(page, target_width_px)` where
    /// target 0 is the default render. Probe, full fetch and device-width
    /// renders usually ask for the same page back-to-back.
    cache: Vec<(u32, u32, Vec<u8>)>,
    /// Cached default-render PNG headers (intrinsic dimensions) per page so
    /// prefetch/probe paths don't reopen and parse the PDF repeatedly.
    page_headers: Vec<Option<[u8; 41]>>,
}

#[derive(Default)]
struct OutlineStats {
    raw: usize,
    dropped_invalid: usize,
    truncated: bool,
}

struct RenderMetrics {
    scale: f64,
    display_w: f64,
    display_h: f64,
    px_w: usize,
    px_h: usize,
}

/// Fit a page of `display_w` x `display_h` points into the long-edge,
/// dimension, and pixel caps. Diagnostics and rendering share this plan so the
/// checkup reports exactly what the reader will produce.
fn render_metrics(
    display_w: f64,
    display_h: f64,
    limits: &Limits,
    target_width_px: Option<f64>,
) -> Option<RenderMetrics> {
    if !(display_w.is_finite() && display_h.is_finite()) || display_w <= 0.0 || display_h <= 0.0 {
        return None;
    }
    let max_dim = limits.image_dimension_max.max(1) as f64;
    let max_pixels = limits.image_pixels_max.max(1) as f64;
    let long_edge = display_w.max(display_h);
    let mut scale = match target_width_px {
        Some(target) if target.is_finite() && target > 0.0 => target / display_w,
        Some(_) => return None,
        None => PAGE_LONG_EDGE / long_edge,
    };
    scale = scale.min(max_dim / display_w).min(max_dim / display_h);
    let area = (display_w * scale) * (display_h * scale);
    if area > max_pixels {
        scale *= (max_pixels / area).sqrt();
    }
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let px_w = ((display_w * scale).round() as usize).max(1);
    let px_h = ((display_h * scale).round() as usize).max(1);
    if px_w as u64 * px_h as u64 > limits.image_pixels_max.max(1) {
        return None;
    }
    Some(RenderMetrics { scale, display_w, display_h, px_w, px_h })
}

/// Resolve one PDF page's crop box, rotation, and render plan. Both raster
/// rendering and the lightweight header probe use this so probed dimensions
/// and actual pixels always agree.
fn page_render_metrics(
    page: &CGPDFPage,
    limits: &Limits,
    target_px: Option<u32>,
) -> Result<RenderMetrics, FormatError> {
    let mut crop = CGPDFPage::box_rect(Some(page), CGPDFBox::CropBox);
    if crop.size.width <= 0.0 || crop.size.height <= 0.0 {
        crop = CGPDFPage::box_rect(Some(page), CGPDFBox::MediaBox);
    }
    let box_w = crop.size.width.abs() as f64;
    let box_h = crop.size.height.abs() as f64;
    if !(box_w.is_finite() && box_h.is_finite()) || box_w <= 0.0 || box_h <= 0.0 {
        return Err(FormatError::InvalidDocument("PDF 页面尺寸无效".into()));
    }
    let rotation = CGPDFPage::rotation_angle(Some(page)).rem_euclid(360);
    let (display_w, display_h) = if rotation == 90 || rotation == 270 {
        (box_h, box_w)
    } else {
        (box_w, box_h)
    };
    let metrics = render_metrics(display_w, display_h, limits, target_px.map(|w| w as f64))
        .ok_or_else(|| FormatError::InvalidDocument("PDF 页面尺寸无效".into()))?;
    if metrics.px_w as u64 * metrics.px_h as u64 > limits.image_pixels_max.max(1) {
        return Err(FormatError::ResourceTooLarge);
    }
    Ok(metrics)
}

fn png_crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc ^= byte as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

/// Synthesize the PNG signature, IHDR, and the next IDAT chunk header for a
/// page render. Image normalization only needs the intrinsic dimensions, but
/// the decoder's `read_info` consumes metadata up to the first IDAT chunk.
/// Producing a real full-resolution page just to read its header would double
/// page-flip work.
fn png_header(width: u32, height: u32) -> [u8; 41] {
    let mut out = [0u8; 41];
    out[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    out[8..12].copy_from_slice(&13u32.to_be_bytes());
    out[12..16].copy_from_slice(b"IHDR");
    out[16..20].copy_from_slice(&width.to_be_bytes());
    out[20..24].copy_from_slice(&height.to_be_bytes());
    out[24] = 8; // bit depth
    out[25] = 2; // color type: RGB
    let crc = png_crc32(&out[12..29]);
    out[29..33].copy_from_slice(&crc.to_be_bytes());
    out[33..37].copy_from_slice(&0u32.to_be_bytes());
    out[37..41].copy_from_slice(b"IDAT");
    out
}

impl PdfSource {
    pub fn open(path: &Path, limits: &Limits) -> Result<Self, FormatError> {
        let meta = fs::metadata(path)?;
        if !meta.is_file() {
            return Err(FormatError::InvalidDocument("不是普通文件".into()));
        }
        if meta.len() > limits.archive_bytes_max {
            return Err(FormatError::ResourceTooLarge);
        }

        let path_string = path.to_string_lossy().to_string();
        let (page_count, raw_title, raw_author, toc, outline_stats) = autoreleasepool(|_| -> Result<_, FormatError> {
            let url = NSURL::fileURLWithPath(&NSString::from_str(&path_string));
            let Some(doc) = (unsafe { PDFDocument::initWithURL(PDFDocument::alloc(), &url) }) else {
                return Err(FormatError::InvalidDocument("无法解析 PDF 文档".into()));
            };
            let locked = unsafe { doc.isLocked() };
            if locked {
                return Err(FormatError::Encrypted);
            }
            let count = unsafe { doc.pageCount() };
            if count == 0 {
                return Err(FormatError::InvalidDocument("PDF 没有任何页面".into()));
            }

            let mut title: Option<String> = None;
            let mut author: Option<String> = None;
            if let Some(attrs) = unsafe { doc.documentAttributes() } {
                title = attrs
                    .objectForKey(unsafe { PDFDocumentTitleAttribute })
                    .and_then(|obj| obj.downcast::<NSString>().ok())
                    .map(|s| s.to_string())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                author = attrs
                    .objectForKey(unsafe { PDFDocumentAuthorAttribute })
                    .and_then(|obj| obj.downcast::<NSString>().ok())
                    .map(|s| s.to_string())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
            }

            let mut items = Vec::new();
            let stats = if let Some(root) = unsafe { doc.outlineRoot() } {
                let mut stats = OutlineStats::default();
                collect_outline(&doc, &root, 0, count as usize, limits, &mut items, &mut stats);
                stats
            } else {
                OutlineStats::default()
            };
            Ok((count as usize, title, author, items, stats))
        })?;

        let title_from_metadata = raw_title.is_some();
        let author_from_metadata = raw_author.as_ref().is_some_and(|a| !split_authors(a).is_empty());
        let title = raw_title
            .or_else(|| {
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .map(|s| truncate_chars(&s, 512))
            .unwrap_or_else(|| "Untitled".into());

        let authors = raw_author
            .map(|a| split_authors(&a))
            .unwrap_or_default();

        let info = PublicationInfo {
            title,
            authors,
            language: None,
            identifier: None,
            toc,
        };

        Ok(Self {
            path: path.to_path_buf(),
            info,
            page_count,
            limits: *limits,
            title_from_metadata,
            author_from_metadata,
            outline_raw: outline_stats.raw,
            outline_dropped_invalid: outline_stats.dropped_invalid,
            outline_truncated: outline_stats.truncated,
            cache: Vec::new(),
            page_headers: vec![None; page_count],
        })
    }

    fn valid(&self, id: ResourceId) -> bool {
        (id.0 as usize) < self.page_count
    }

    fn page_ref(&self, id: ResourceId) -> ResourceRef {
        ResourceRef {
            id,
            kind: ResourceKind::Image,
            media_type: "image/png".into(),
            base: ResourceBase(format!("page-{}.png", id.0)),
        }
    }

    fn cache_get(&mut self, page: u32, target_key: u32) -> Option<Vec<u8>> {
        let pos = self
            .cache
            .iter()
            .position(|(p, t, _)| *p == page && *t == target_key)?;
        let entry = self.cache.remove(pos);
        let bytes = entry.2.clone();
        self.cache.push(entry);
        Some(bytes)
    }

    fn cache_put(&mut self, page: u32, target_key: u32, bytes: Vec<u8>) {
        self.cache.retain(|(p, t, _)| !(*p == page && *t == target_key));
        self.cache.push((page, target_key, bytes));
        while self.cache.len() > RENDER_CACHE_PAGES {
            self.cache.remove(0);
        }
        while self.cache.len() > 1 && self.cache.iter().map(|(_, _, b)| b.len()).sum::<usize>() > RENDER_CACHE_BYTES {
            self.cache.remove(0);
        }
    }

    fn render_png(&mut self, id: ResourceId, target_px: Option<u32>) -> Result<Vec<u8>, FormatError> {
        if !self.valid(id) {
            return Err(FormatError::NotFound);
        }
        let target = target_px.filter(|w| *w > 0);
        let target_key = target.unwrap_or(0);
        if let Some(bytes) = self.cache_get(id.0, target_key) {
            return Ok(bytes);
        }
        let bytes = self.render_page_uncached(id.0, target)?;
        if bytes.len() > self.limits.image_bytes_max {
            return Err(FormatError::ResourceTooLarge);
        }
        self.cache_put(id.0, target_key, bytes.clone());
        Ok(bytes)
    }

    fn render_page_uncached(&mut self, page_index: u32, target_px: Option<u32>) -> Result<Vec<u8>, FormatError> {
        let page_index_usize = page_index as usize;
        if page_index_usize >= self.page_count {
            return Err(FormatError::NotFound);
        }
        let path_bytes = self.path.as_os_str().as_bytes();
        let cfurl = unsafe {
            CFURL::from_file_system_representation(None, path_bytes.as_ptr(), path_bytes.len() as isize, false)
        }
        .ok_or_else(|| FormatError::InvalidDocument("无法定位 PDF 文件".into()))?;
        let doc = CGPDFDocument::with_url(Some(&cfurl))
            .ok_or_else(|| FormatError::InvalidDocument("无法解析 PDF 文档".into()))?;
        if CGPDFDocument::is_encrypted(Some(&doc)) && !CGPDFDocument::is_unlocked(Some(&doc)) {
            return Err(FormatError::Encrypted);
        }
        let page = CGPDFDocument::page(Some(&doc), page_index_usize + 1).ok_or(FormatError::NotFound)?;
        let RenderMetrics { scale, display_w, display_h, px_w, px_h } =
            page_render_metrics(&page, &self.limits, target_px)?;

        let color_space = CGColorSpace::new_device_rgb()
            .ok_or_else(|| FormatError::InvalidDocument("无法创建颜色空间".into()))?;
        let cx = unsafe {
            CGBitmapContextCreate(
                std::ptr::null_mut::<c_void>(),
                px_w,
                px_h,
                8,
                0,
                Some(&color_space),
                CGImageAlphaInfo::PremultipliedLast.0,
            )
        }
        .ok_or_else(|| FormatError::InvalidDocument("无法创建位图上下文".into()))?;

        let rect = CGRect::new(CGPoint::ZERO, CGSize::new(px_w as f64, px_h as f64));
        CGContext::set_rgb_fill_color(Some(&cx), 1.0, 1.0, 1.0, 1.0);
        CGContext::fill_rect(Some(&cx), rect);
        // `drawing_transform` only scales down to fit; it centers a page that
        // already fits at its natural point size. Compute it in point-sized
        // page space, then scale the user space by our render factor.
        let point_rect = CGRect::new(CGPoint::ZERO, CGSize::new(display_w, display_h));
        let transform = CGPDFPage::drawing_transform(Some(&page), CGPDFBox::CropBox, point_rect, 0, true);
        CGContext::save_g_state(Some(&cx));
        CGContext::scale_ctm(Some(&cx), scale as f64, scale as f64);
        CGContext::concat_ctm(Some(&cx), transform);
        CGContext::draw_pdf_page(Some(&cx), Some(&page));
        CGContext::restore_g_state(Some(&cx));

        let data = CGBitmapContextGetData(Some(&cx)) as *const u8;
        if data.is_null() {
            return Err(FormatError::InvalidDocument("无法读取渲染结果".into()));
        }
        let bytes_per_row = CGBitmapContextGetBytesPerRow(Some(&cx));
        if bytes_per_row < px_w * 4 {
            return Err(FormatError::InvalidDocument("位图行宽异常".into()));
        }
        let mut rgb = Vec::with_capacity(px_w * px_h * 3);
        for row in 0..px_h {
            let line = unsafe { std::slice::from_raw_parts(data.add(row * bytes_per_row), px_w * 4) };
            for px in line.chunks_exact(4) {
                rgb.push(px[0]);
                rgb.push(px[1]);
                rgb.push(px[2]);
            }
        }
        let image = image::RgbImage::from_raw(px_w as u32, px_h as u32, rgb)
            .ok_or_else(|| FormatError::InvalidDocument("无法组装页面图像".into()))?;
        let mut png = Vec::new();
        // Lossless PNG output tuned for page flips: stored/uncompressed deflate
        // with no PNG filtering encodes in ~2ms and decodes in WebKit almost
        // instantly (vs ~50ms encode + ~25ms decode with adaptive filters).
        // Pages whose raw stream would exceed the resource limit fall back to
        // fast adaptive compression so output size stays bounded.
        use image::codecs::png::{CompressionType, FilterType, PngEncoder};
        use image::ImageEncoder;
        let stored_bytes = (px_w * 3 + 1).saturating_mul(px_h);
        let stored_overhead = 64 + (stored_bytes / 65535 + 1) * 5;
        let (compression, filter) = if stored_bytes.saturating_add(stored_overhead) <= self.limits.image_bytes_max {
            (CompressionType::Uncompressed, FilterType::NoFilter)
        } else {
            (CompressionType::Fast, FilterType::Adaptive)
        };
        PngEncoder::new_with_quality(&mut png, compression, filter)
            .write_image(image.as_raw(), px_w as u32, px_h as u32, image::ExtendedColorType::Rgb8)
            .map_err(|e| FormatError::InvalidDocument(format!("无法编码页面图像：{e}")))?;
        Ok(png)
    }

    /// Intrinsic PNG dimensions for a page at the default render plan. Opens
    /// the document only long enough to read the page box and rotation.
    fn probe_page_header(&mut self, id: ResourceId) -> Result<[u8; 41], FormatError> {
        if !self.valid(id) {
            return Err(FormatError::NotFound);
        }
        if let Some(header) = self.page_headers.get(id.0 as usize).and_then(|v| *v) {
            return Ok(header);
        }
        let path_bytes = self.path.as_os_str().as_bytes();
        let cfurl = unsafe {
            CFURL::from_file_system_representation(None, path_bytes.as_ptr(), path_bytes.len() as isize, false)
        }
        .ok_or_else(|| FormatError::InvalidDocument("无法定位 PDF 文件".into()))?;
        let doc = CGPDFDocument::with_url(Some(&cfurl))
            .ok_or_else(|| FormatError::InvalidDocument("无法解析 PDF 文档".into()))?;
        if CGPDFDocument::is_encrypted(Some(&doc)) && !CGPDFDocument::is_unlocked(Some(&doc)) {
            return Err(FormatError::Encrypted);
        }
        let page = CGPDFDocument::page(Some(&doc), id.0 as usize + 1).ok_or(FormatError::NotFound)?;
        let metrics = page_render_metrics(&page, &self.limits, None)?;
        let header = png_header(metrics.px_w as u32, metrics.px_h as u32);
        if let Some(slot) = self.page_headers.get_mut(id.0 as usize) {
            *slot = Some(header);
        }
        Ok(header)
    }

    fn page_number(id: SectionId) -> usize {
        id.0 as usize
    }
}

fn collect_outline(
    doc: &PDFDocument,
    outline: &PDFOutline,
    depth: usize,
    page_count: usize,
    limits: &Limits,
    items: &mut Vec<TocItem>,
    stats: &mut OutlineStats,
) {
    let count = unsafe { outline.numberOfChildren() };
    if depth > limits.toc_depth_max {
        if count > 0 {
            stats.truncated = true;
        }
        return;
    }
    if items.len() >= limits.toc_items_max {
        if count > 0 {
            stats.truncated = true;
        }
        return;
    }
    for i in 0..count {
        if items.len() >= limits.toc_items_max {
            stats.truncated = true;
            break;
        }
        let Some(child) = (unsafe { outline.childAtIndex(i) }) else {
            continue;
        };
        stats.raw += 1;
        let label = unsafe { child.label() }
            .map(|s| s.to_string())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let dest_page = unsafe { child.destination() }
            .and_then(|dest| unsafe { dest.page() })
            .map(|page| unsafe { doc.indexForPage(&page) } as usize)
            .filter(|&idx| idx < page_count);
        if let (Some(title), Some(section)) = (label, dest_page) {
            items.push(TocItem {
                title: truncate_chars(&title, 512),
                section: SectionId(section as u32),
                fragment: None,
                depth: depth.min(u16::MAX as usize) as u16,
            });
        } else {
            stats.dropped_invalid += 1;
        }
        collect_outline(doc, &child, depth + 1, page_count, limits, items, stats);
    }
}

fn split_authors(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in raw.split(|c| matches!(c, '\n' | '\r' | ';' | '；' | ',' | '，')) {
        let name = part.trim();
        if name.is_empty() || out.len() >= 32 {
            continue;
        }
        if !out.iter().any(|existing| existing == name) {
            out.push(truncate_chars(name, 256));
        }
    }
    out
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect()
    }
}

impl PublicationSource for PdfSource {
    fn info(&self) -> &PublicationInfo {
        &self.info
    }

    fn section_count(&self) -> usize {
        self.page_count
    }

    fn reading_start(&self) -> SectionId {
        SectionId(0)
    }

    fn resolve_reference(&mut self, _base: &ResourceBase, href: &str) -> ResolveOutcome {
        let raw = href.trim();
        if raw.is_empty() {
            return ResolveOutcome::Missing;
        }
        if is_forbidden_scheme(raw) {
            return ResolveOutcome::External;
        }
        let path = raw.split(['#', '?']).next().unwrap_or("");
        let Some(num) = path.strip_prefix("page-").and_then(|s| s.strip_suffix(".png")) else {
            return ResolveOutcome::Missing;
        };
        let Ok(index) = num.parse::<u32>() else {
            return ResolveOutcome::Missing;
        };
        let id = ResourceId(index);
        if !self.valid(id) {
            return ResolveOutcome::Missing;
        }
        ResolveOutcome::Resource(self.page_ref(id))
    }

    fn resolve_link(&mut self, _base: &ResourceBase, href: &str) -> LinkOutcome {
        let raw = href.trim();
        if raw.is_empty() {
            return LinkOutcome::Missing;
        }
        if is_forbidden_scheme(raw) {
            return LinkOutcome::External;
        }
        let target = raw.strip_prefix('#').unwrap_or(raw);
        let page = target
            .strip_prefix("page=")
            .or_else(|| target.strip_prefix("page-").and_then(|s| s.strip_suffix(".png")))
            .or_else(|| target.strip_prefix("page-"));
        if let Some(num) = page {
            if let Ok(index) = num.parse::<u32>() {
                if (index as usize) < self.page_count {
                    return LinkOutcome::Section { section: SectionId(index), fragment: None };
                }
            }
        }
        LinkOutcome::Missing
    }

    fn load_section_raw(&mut self, id: SectionId, _limits: &Limits) -> Result<RawSection, FormatError> {
        let index = Self::page_number(id);
        if index >= self.page_count {
            return Err(FormatError::NotFound);
        }
        let html = format!(
            "<figure class=\"uly-pdf-page\"><img src=\"page-{}.png\" alt=\"第 {} 页\"></figure>",
            id.0,
            index + 1
        );
        Ok(RawSection {
            section: id,
            base: ResourceBase(format!("uly-pdf-page-{}", id.0)),
            media_type: "text/html".into(),
            bytes: html.into_bytes(),
            language: None,
        })
    }

    fn resource_media_type(&self, id: ResourceId) -> Option<String> {
        if self.valid(id) {
            Some("image/png".to_string())
        } else {
            None
        }
    }

    fn resource_ref(&self, id: ResourceId) -> Option<ResourceRef> {
        if self.valid(id) {
            Some(self.page_ref(id))
        } else {
            None
        }
    }

    fn read_resource_prefix(
        &mut self,
        res: &ResourceRef,
        cap: usize,
        complete: bool,
    ) -> Result<Vec<u8>, FormatError> {
        if res.kind != ResourceKind::Image || !self.valid(res.id) {
            return Err(FormatError::NotFound);
        }
        if !complete {
            // The normalize pipeline only inspects the PNG header for intrinsic
            // dimensions; avoid rasterizing and encoding the whole page twice.
            let header = self.probe_page_header(res.id)?;
            let take = header.len().min(cap);
            return Ok(header[..take].to_vec());
        }
        if let Some(bytes) = self.cache_get(res.id.0, 0) {
            if complete && bytes.len() > cap {
                return Err(FormatError::ResourceTooLarge);
            }
            let take = bytes.len().min(cap);
            return Ok(bytes[..take].to_vec());
        }
        let bytes = self.render_page_uncached(res.id.0, None)?;
        if bytes.len() > self.limits.image_bytes_max {
            return Err(FormatError::ResourceTooLarge);
        }
        if complete && bytes.len() > cap {
            return Err(FormatError::ResourceTooLarge);
        }
        let take = bytes.len().min(cap);
        let prefix = bytes[..take].to_vec();
        // Keep the rendered page until the immediately following full resource
        // request; the gateway then owns the serving copy.
        self.cache_put(res.id.0, 0, bytes);
        Ok(prefix)
    }

    fn read_resource(&mut self, res: &ResourceRef, limits: &Limits) -> Result<Vec<u8>, FormatError> {
        if res.kind != ResourceKind::Image || !self.valid(res.id) {
            return Err(FormatError::NotFound);
        }
        let bytes = self.render_png(res.id, None)?;
        if bytes.len() > limits.image_bytes_max {
            return Err(FormatError::ResourceTooLarge);
        }
        Ok(bytes)
    }

    fn read_resource_at(
        &mut self,
        res: &ResourceRef,
        limits: &Limits,
        target: Option<ResourceTarget>,
    ) -> Result<Vec<u8>, FormatError> {
        let Some(target) = target.filter(|t| t.width_px > 0) else {
            return self.read_resource(res, limits);
        };
        if res.kind != ResourceKind::Image || !self.valid(res.id) {
            return Err(FormatError::NotFound);
        }
        let bytes = self.render_png(res.id, Some(target.width_px))?;
        if bytes.len() > limits.image_bytes_max {
            return Err(FormatError::ResourceTooLarge);
        }
        Ok(bytes)
    }

    fn extract_text(&mut self, id: SectionId) -> Result<Option<String>, FormatError> {
        let index = Self::page_number(id);
        if index >= self.page_count {
            return Err(FormatError::NotFound);
        }
        let path_string = self.path.to_string_lossy().to_string();
        let text = autoreleasepool(|_| -> Result<String, FormatError> {
            let url = NSURL::fileURLWithPath(&NSString::from_str(&path_string));
            let Some(doc) = (unsafe { PDFDocument::initWithURL(PDFDocument::alloc(), &url) }) else {
                return Err(FormatError::InvalidDocument("无法解析 PDF 文档".into()));
            };
            if unsafe { doc.isLocked() } {
                return Err(FormatError::Encrypted);
            }
            let Some(page) = (unsafe { doc.pageAtIndex(index) }) else {
                return Err(FormatError::NotFound);
            };
            Ok(unsafe { page.string() }.map(|s| s.to_string()).unwrap_or_default())
        })?;
        Ok(Some(text))
    }

    fn diagnostics(&mut self, limits: &Limits) -> Result<Option<SourceDiagnostics>, FormatError> {
        let path_bytes = self.path.as_os_str().as_bytes();
        let cfurl = unsafe {
            CFURL::from_file_system_representation(None, path_bytes.as_ptr(), path_bytes.len() as isize, false)
        }
        .ok_or_else(|| FormatError::InvalidDocument("无法定位 PDF 文件".into()))?;
        let doc = CGPDFDocument::with_url(Some(&cfurl))
            .ok_or_else(|| FormatError::InvalidDocument("无法解析 PDF 文档".into()))?;
        if CGPDFDocument::is_encrypted(Some(&doc)) && !CGPDFDocument::is_unlocked(Some(&doc)) {
            return Err(FormatError::Encrypted);
        }

        let mut pages = Vec::with_capacity(self.page_count);
        for index in 0..self.page_count {
            let mut entry = PageDiagnostics {
                section: SectionId(index as u32),
                valid: false,
                width_pt: 0.0,
                height_pt: 0.0,
                rotation: 0,
                render_width: 0,
                render_height: 0,
                scale: 0.0,
            };
            if let Some(page) = CGPDFDocument::page(Some(&doc), index + 1) {
                let mut crop = CGPDFPage::box_rect(Some(&page), CGPDFBox::CropBox);
                if crop.size.width <= 0.0 || crop.size.height <= 0.0 {
                    crop = CGPDFPage::box_rect(Some(&page), CGPDFBox::MediaBox);
                }
                let box_w = crop.size.width.abs();
                let box_h = crop.size.height.abs();
                let rotation = CGPDFPage::rotation_angle(Some(&page)).rem_euclid(360) as u16;
                let (display_w, display_h) = if rotation == 90 || rotation == 270 {
                    (box_h, box_w)
                } else {
                    (box_w, box_h)
                };
                if let Some(metrics) = render_metrics(display_w, display_h, limits, None) {
                    entry.valid = true;
                    entry.width_pt = display_w;
                    entry.height_pt = display_h;
                    entry.rotation = rotation;
                    entry.render_width = metrics.px_w as u32;
                    entry.render_height = metrics.px_h as u32;
                    entry.scale = metrics.scale;
                }
            }
            pages.push(entry);
        }

        Ok(Some(SourceDiagnostics {
            pages,
            title_from_metadata: self.title_from_metadata,
            author_from_metadata: self.author_from_metadata,
            outline_raw: self.outline_raw,
            outline_dropped_invalid: self.outline_dropped_invalid,
            outline_truncated: self.outline_truncated,
            epub: None,
        }))
    }
}

uly_format_api::export_format!(PdfSource);
