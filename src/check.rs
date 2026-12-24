//! Reading checkup (`ulyreader check`): open the book through the same
//! `PublicationSource` pipeline used by the reader and report what would get
//! in the way of reading it.
//!
//! The checkup is intentionally deterministic: it never reports wall-clock
//! timings and never includes absolute file paths in the report (only the
//! base file name), so its text/JSON output can be compared across runs.

use crate::core::*;
use crate::formats::{open_publication, PublicationFormat};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Number of pages sampled across the whole document in the default (fast)
/// mode. `--deep` checks every page instead.
pub const DEFAULT_SAMPLE_PAGES: usize = 12;

const BLANK_INK_FRACTION: f64 = 0.001;
const INK_THRESHOLD: f64 = 0.002;
const LOW_CONTRAST_THRESHOLD: f64 = 35.0;
const LARGE_FILE_BYTES: u64 = 128 * 1024 * 1024;
const MANY_PAGES: usize = 1000;

const GRADE_UNREADABLE: &str = "unreadable";
const GRADE_LIMITED: &str = "limited";
const GRADE_NOTICE: &str = "notice";
const GRADE_PASS: &str = "pass";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CheckStats {
    /// Pages for PDF, section count for reflowable formats.
    pub pages: usize,
    pub sampled_pages: usize,
    pub deep: bool,
    pub toc_items: usize,
    pub text_chars_sampled: usize,
    pub blank_pages_sampled: usize,
    pub image_only_pages_sampled: usize,
    pub render_failures: usize,
    pub min_render_scale: Option<f64>,
    pub rotated_pages: usize,
    pub file_bytes: u64,
    pub sampled_indices: Vec<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckItem {
    pub id: String,
    pub severity: String,
    pub title: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckReport {
    /// Base file name only (no directory components).
    pub file: String,
    pub format: String,
    /// `pass` | `notice` | `limited` | `unreadable`
    pub grade: String,
    pub summary: String,
    pub stats: CheckStats,
    pub checks: Vec<CheckItem>,
}

impl CheckReport {
    /// Process exit code contract: readable documents (including notices and
    /// limited capabilities) exit 0; unreadable documents exit 1.
    pub fn exit_code(&self) -> i32 {
        if self.grade == GRADE_UNREADABLE {
            1
        } else {
            0
        }
    }
}

pub fn grade_label(grade: &str) -> &'static str {
    match grade {
        GRADE_PASS => "通过",
        GRADE_NOTICE => "提示",
        GRADE_LIMITED => "受限",
        GRADE_UNREADABLE => "不可读",
        _ => "未知",
    }
}

pub fn severity_label(severity: &str) -> &'static str {
    match severity {
        GRADE_PASS => "通过",
        GRADE_NOTICE => "提示",
        GRADE_LIMITED => "受限",
        GRADE_UNREADABLE => "不可读",
        _ => "未知",
    }
}

fn rank(severity: &str) -> u8 {
    match severity {
        GRADE_UNREADABLE => 3,
        GRADE_LIMITED => 2,
        GRADE_NOTICE => 1,
        _ => 0,
    }
}

fn item(id: &str, severity: &str, title: impl Into<String>, message: impl Into<String>) -> CheckItem {
    CheckItem {
        id: id.to_string(),
        severity: severity.to_string(),
        title: title.into(),
        message: message.into(),
        hint: None,
    }
}

fn item_with_hint(
    id: &str,
    severity: &str,
    title: impl Into<String>,
    message: impl Into<String>,
    hint: impl Into<String>,
) -> CheckItem {
    CheckItem {
        id: id.to_string(),
        severity: severity.to_string(),
        title: title.into(),
        message: message.into(),
        hint: Some(hint.into()),
    }
}

fn sample_indices(page_count: usize, deep: bool) -> Vec<usize> {
    if page_count == 0 {
        return Vec::new();
    }
    if deep || page_count <= DEFAULT_SAMPLE_PAGES {
        return (0..page_count).collect();
    }
    if DEFAULT_SAMPLE_PAGES <= 1 {
        return vec![0];
    }
    let mut out = Vec::with_capacity(DEFAULT_SAMPLE_PAGES);
    for i in 0..DEFAULT_SAMPLE_PAGES {
        let idx = i * (page_count - 1) / (DEFAULT_SAMPLE_PAGES - 1);
        if out.last().copied() != Some(idx) {
            out.push(idx);
        }
    }
    out
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} 字节")
    }
}

fn page_list(pages: &[usize]) -> String {
    let mut shown: Vec<String> = pages.iter().take(6).map(|p| p.to_string()).collect();
    if pages.len() > shown.len() {
        shown.push(format!("等 {} 页", pages.len()));
    }
    shown.join("、")
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn base_file_name(path: &Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "未知文件".to_string())
}

struct OpenFailure {
    title: &'static str,
    message: String,
    hint: Option<String>,
}

fn describe_open_failure(err: &FormatError, limits: &Limits) -> OpenFailure {
    match err {
        FormatError::Encrypted => OpenFailure {
            title: "文件受密码或加密保护",
            message: "PDF 受加密保护，当前阅读器无法打开。".into(),
            hint: Some("请先用其他工具解除密码或加密保护后再检查。".into()),
        },
        FormatError::FixedLayout => OpenFailure {
            title: "固定版式 EPUB 暂不支持",
            message: "固定版式 EPUB 无法在当前阅读器中打开。".into(),
            hint: None,
        },
        FormatError::InvalidArchive(_) => OpenFailure {
            title: "压缩包结构无效",
            message: "EPUB 压缩包损坏或结构不受支持，无法解析。".into(),
            hint: Some("请重新导出或从其他来源获取该文件。".into()),
        },
        FormatError::InvalidPackage(_) => OpenFailure {
            title: "书籍信息无效",
            message: "EPUB 包内的书籍信息缺失或格式错误，无法解析。".into(),
            hint: Some("请重新导出或从其他来源获取该文件。".into()),
        },
        FormatError::InvalidDocument(_) => OpenFailure {
            title: "文件无法解析",
            message: "文件内容无效、缺少页面或已损坏，无法解析。".into(),
            hint: Some("请重新导出或从其他来源获取该文件。".into()),
        },
        FormatError::ResourceTooLarge => OpenFailure {
            title: "文件超出大小上限",
            message: format!(
                "当前单文件上限约 {}，该文件无法打开。",
                format_bytes(limits.archive_bytes_max)
            ),
            hint: Some("可以尝试压缩或拆分文件后再试。".into()),
        },
        FormatError::NotFound => OpenFailure {
            title: "文件不存在",
            message: "找不到要检查的文件或文件已被移动。".into(),
            hint: None,
        },
        FormatError::Io(e) => {
            let message = match e.kind() {
                std::io::ErrorKind::NotFound => "找不到要检查的文件或文件已被移动。",
                std::io::ErrorKind::PermissionDenied => "没有读取该文件的权限。",
                _ => "读取文件时发生 I/O 错误。",
            };
            OpenFailure { title: "无法读取文件", message: message.into(), hint: None }
        }
        FormatError::UnsupportedFormat | FormatError::NotImplemented(_) => OpenFailure {
            title: "不支持的文件格式",
            message: "当前阅读器不支持该文件格式。".into(),
            hint: Some("支持 EPUB、Markdown、TXT、PDF、MOBI 与 AZW3。".into()),
        },
    }
}

fn unreadable_report(path: &Path, format: &str, file_bytes: u64, deep: bool, failure: OpenFailure) -> CheckReport {
    CheckReport {
        file: base_file_name(path),
        format: format.to_string(),
        grade: GRADE_UNREADABLE.to_string(),
        summary: "无法正常阅读".to_string(),
        stats: CheckStats { deep, file_bytes, ..CheckStats::default() },
        checks: vec![CheckItem {
            id: "open".into(),
            severity: GRADE_UNREADABLE.into(),
            title: failure.title.into(),
            message: failure.message,
            hint: failure.hint,
        }],
    }
}

fn check_epub_sections(
    src: &mut dyn PublicationSource,
    limits: &Limits,
    deep: bool,
    checks: &mut Vec<CheckItem>,
    stats: &mut CheckStats,
) {
    use crate::content::normalize_section;
    use std::collections::HashSet;

    let total = src.section_count();
    let indices = sample_indices(total, deep);
    stats.sampled_pages = indices.len();
    stats.sampled_indices = indices.clone();

    let mut section_failures: Vec<usize> = Vec::new();
    let mut empty_text_sections: Vec<usize> = Vec::new();
    let mut text_chars_total: usize = 0;
    let mut sampled_with_text = 0usize;

    let mut image_ids: HashSet<u32> = HashSet::new();
    let mut image_failures: Vec<String> = Vec::new();
    let mut image_ok: usize = 0;
    let mut image_missing: usize = 0;
    let mut font_ids: HashSet<u32> = HashSet::new();
    let font_failures: usize = 0;
    let font_ok: usize;
    let mut css_links_seen = false;

    for &idx in &indices {
        let sid = SectionId(idx as u32);
        let raw = match src.load_section_raw(sid, limits) {
            Ok(r) => r,
            Err(e) => {
                section_failures.push(idx + 1);
                // still count as sampled but no text
                let _ = e;
                continue;
            }
        };
        let normalized = match normalize_section(raw, src, limits, "check") {
            Ok(n) => n,
            Err(_) => {
                section_failures.push(idx + 1);
                continue;
            }
        };
        if !normalized.document.css.trim().is_empty() {
            css_links_seen = true;
        }
        let text = crate::cli::html_to_text(&normalized.document.html);
        let chars = text.chars().filter(|c| !c.is_whitespace()).count();
        text_chars_total += chars;
        if chars == 0 {
            empty_text_sections.push(idx + 1);
        } else {
            sampled_with_text += 1;
        }

        for font_id in &normalized.document.fonts_ready {
            font_ids.insert(font_id.0);
        }
        // fonts_ready only contains fonts that were successfully read during normalization.
        // Also inspect declared font resources referenced by CSS? not directly exposed; use fonts_ready as success signal.

        for res in &normalized.document.resources {
            if res.kind != ResourceKind::Image {
                continue;
            }
            if !image_ids.insert(res.id.0) {
                continue;
            }
            let Some(rref) = src.resource_ref(res.id) else {
                image_missing += 1;
                image_failures.push(format!("#{}(缺失)", res.id.0));
                continue;
            };
            match src.read_resource(&rref, limits) {
                Ok(bytes) => {
                    // Basic sanity: non-empty and decodable for raster/svg when possible.
                    let media = rref.media_type.to_ascii_lowercase();
                    let ok = if media.contains("svg") {
                        std::str::from_utf8(&bytes).is_ok()
                    } else {
                        image::load_from_memory(&bytes).is_ok()
                    };
                    if ok {
                        image_ok += 1;
                    } else {
                        image_failures.push(format!("#{}(解码失败)", res.id.0));
                    }
                }
                Err(_) => {
                    image_missing += 1;
                    image_failures.push(format!("#{}(读取失败)", res.id.0));
                }
            }
        }
    }

    // Font readability check: try reading all font resources discovered by probing common ids? 
    // We only know fonts that normalized successfully (fonts_ready). Count them.
    font_ok = font_ids.len();
    // No direct way to know failed fonts except absence; report what we saw.
    let _ = font_failures;

    stats.text_chars_sampled = text_chars_total;

    // ---- Text/content category (most important) ----
    if section_failures.is_empty() {
        checks.push(item(
            "epub_sections",
            GRADE_PASS,
            "章节解析正常",
            format!("抽样 {}/{} 个章节均可解析。", indices.len(), total),
        ));
    } else {
        let severity = if section_failures.len() == indices.len() { GRADE_UNREADABLE } else { GRADE_LIMITED };
        checks.push(item_with_hint(
            "epub_sections",
            severity,
            "部分章节解析失败",
            format!(
                "抽样 {} 个章节中有 {} 个解析失败（第 {} 章）。",
                indices.len(),
                section_failures.len(),
                page_list(&section_failures)
            ),
            "这些章节可能无法正常显示；可尝试用“另存为 EPUB3”重新清理后再检查。",
        ));
    }

    if indices.is_empty() {
        checks.push(item_with_hint(
            "epub_text",
            GRADE_LIMITED,
            "没有可检查的章节",
            "书中没有可读取的正文章节。",
            "请确认 EPUB spine 是否包含可阅读内容。",
        ));
    } else if sampled_with_text == 0 && section_failures.len() < indices.len() {
        checks.push(item_with_hint(
            "epub_text",
            GRADE_NOTICE,
            "未提取到正文文字",
            format!("抽样 {} 个章节均未提取到可见文字（可能为图片页/空白页）。", indices.len()),
            "如果原书应有文字，请检查内容是否为图片扫描版。",
        ));
    } else {
        let mut msg = format!(
            "抽样 {} 个章节，共提取 {} 个字符，{} 个章节包含正文文字。",
            indices.len(),
            text_chars_total,
            sampled_with_text
        );
        if !empty_text_sections.is_empty() {
            msg.push_str(&format!(" 另有 {} 个抽样章节无正文文字（第 {} 章）。", empty_text_sections.len(), page_list(&empty_text_sections)));
        }
        let severity = if !empty_text_sections.is_empty() && sampled_with_text > 0 { GRADE_NOTICE } else { GRADE_PASS };
        let title = if severity == GRADE_PASS { "正文文字解析正常" } else { "正文文字基本正常" };
        checks.push(item("epub_text", severity, title, msg));
    }

    // ---- Images category (most important) ----
    if image_ids.is_empty() {
        checks.push(item(
            "epub_images",
            GRADE_PASS,
            "图片资源",
            "抽样章节中未发现图片资源引用。",
        ));
    } else {
        let total_images = image_ids.len();
        let bad = image_failures.len();
        if bad == 0 {
            checks.push(item(
                "epub_images",
                GRADE_PASS,
                "图片资源解析正常",
                format!("抽样章节共发现 {} 个图片资源，均可读取并解码。", total_images),
            ));
        } else {
            let severity = if image_ok == 0 { GRADE_LIMITED } else { GRADE_NOTICE };
            checks.push(item_with_hint(
                "epub_images",
                severity,
                "部分图片资源异常",
                format!(
                    "抽样章节共发现 {} 个图片资源，{} 个正常，{} 个异常（{}）。",
                    total_images,
                    image_ok,
                    bad,
                    image_failures.iter().take(6).cloned().collect::<Vec<_>>().join("、")
                ),
                "异常图片可能显示为空白或缺图；可检查 EPUB 内对应资源是否损坏。",
            ));
        }
        let _ = image_missing;
    }

    // ---- Other category ----
    let mut other_parts: Vec<String> = Vec::new();
    other_parts.push(format!("字体资源：抽样解析时成功加载 {} 个。", font_ok));
    if css_links_seen {
        other_parts.push("样式表：已发现并参与解析。".into());
    } else {
        other_parts.push("样式表：抽样章节未发现有效样式内容。".into());
    }
    // TOC / metadata already reported by caller; add a small EPUB-specific note.
    checks.push(item(
        "epub_other",
        GRADE_PASS,
        "其他资源",
        other_parts.join(" "),
    ));
}

/// Run the reading checkup on `path`.
pub fn check_path(path: &Path, deep: bool) -> CheckReport {
    let limits = Limits::default();
    let format = PublicationFormat::from_path(path)
        .map(|f| f.display_name().to_string())
        .unwrap_or_else(|| "未知".to_string());
    let file_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if !path.exists() {
        return unreadable_report(
            path,
            &format,
            file_bytes,
            deep,
            OpenFailure {
                title: "文件不存在",
                message: "找不到要检查的文件或文件已被移动。".into(),
                hint: None,
            },
        );
    }

    let mut src = match open_publication(path, &limits) {
        Ok(src) => src,
        Err(err) => {
            let failure = describe_open_failure(&err, &limits);
            return unreadable_report(path, &format, file_bytes, deep, failure);
        }
    };

    check_opened_source(&mut *src, path, &format, file_bytes, &limits, deep)
}

/// Run the reading checkup against an already-open publication source.
/// Used by the GUI "检查 EPUB" action so the currently open book is checked
/// in place without reopening the file.
pub fn check_epub_source(
    src: &mut dyn PublicationSource,
    path: &Path,
    limits: &Limits,
    deep: bool,
) -> CheckReport {
    let file_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    check_opened_source(src, path, "EPUB", file_bytes, limits, deep)
}

fn check_opened_source(
    src: &mut dyn PublicationSource,
    path: &Path,
    format: &str,
    file_bytes: u64,
    limits: &Limits,
    deep: bool,
) -> CheckReport {
    let info = src.info().clone();
    let section_count = src.section_count();
    let is_pdf = format == "PDF";

    let mut checks: Vec<CheckItem> = Vec::new();
    let mut stats = CheckStats {
        pages: section_count,
        toc_items: info.toc.len(),
        deep,
        file_bytes,
        ..CheckStats::default()
    };

    let unit = if is_pdf { "页" } else { "节" };
    checks.push(item(
        "open",
        GRADE_PASS,
        "文件可打开",
        format!("{format}，共 {section_count} {unit}，{}。", format_bytes(file_bytes)),
    ));

    let diagnostics = match src.diagnostics(&limits) {
        Ok(d) => d,
        Err(err) => {
            checks.push(item_with_hint(
                "diagnostics",
                GRADE_NOTICE,
                "格式诊断不可用",
                format!("无法读取页面级诊断信息：{}", describe_diagnostics_error(&err)),
                "仍会完成基础检查；升级格式插件后重试可能获得完整结果。",
            ));
            None
        }
    };

    // ---- Metadata -------------------------------------------------------
    let mut metadata_issue = false;
    let mut metadata_messages: Vec<String> = Vec::new();
    if let Some(diag) = &diagnostics {
        if !diag.title_from_metadata {
            metadata_issue = true;
            metadata_messages.push("文件未写入标题元数据，标题会回退为文件名。".into());
        }
        if !diag.author_from_metadata {
            metadata_issue = true;
            metadata_messages.push("文件未写入作者元数据，作者显示为未知。".into());
        }
        if metadata_issue {
            checks.push(item_with_hint(
                "metadata",
                GRADE_NOTICE,
                "元数据不完整",
                metadata_messages.join(" "),
                "这不影响阅读；可以在书库中手动整理标题与作者。",
            ));
        } else {
            checks.push(item(
                "metadata",
                GRADE_PASS,
                "元数据完整",
                format!("标题：{}；作者：{}。", info.title, info.authors.join("、")),
            ));
        }
    } else if info.title.trim().is_empty() {
        checks.push(item(
            "metadata",
            GRADE_NOTICE,
            "元数据不完整",
            "文件未提供标题，标题会回退为文件名。",
        ));
    } else if info.authors.is_empty() {
        checks.push(item(
            "metadata",
            GRADE_NOTICE,
            "元数据不完整",
            "文件未提供作者，作者显示为未知。",
        ));
    } else {
        checks.push(item(
            "metadata",
            GRADE_PASS,
            "元数据完整",
            format!("标题：{}；作者：{}。", info.title, info.authors.join("、")),
        ));
    }

    // ---- Outline --------------------------------------------------------
    if info.toc.is_empty() {
        checks.push(item_with_hint(
            "outline",
            GRADE_NOTICE,
            "未提供目录大纲",
            "书签/大纲为空，阅读器会按页或章节列表导航。",
            "不影响逐页阅读；如需章节跳转，可在源文件中补充书签。",
        ));
    } else {
        checks.push(item(
            "outline",
            GRADE_PASS,
            "目录大纲可用",
            format!("共 {} 个大纲条目。", info.toc.len()),
        ));
    }
    if let Some(diag) = &diagnostics {
        if diag.outline_dropped_invalid > 0 {
            checks.push(item_with_hint(
                "outline_invalid",
                GRADE_NOTICE,
                "大纲中有无效条目",
                format!(
                    "{} 个大纲条目缺少标题或指向无效页码，已从目录中忽略。",
                    diag.outline_dropped_invalid
                ),
                "可检查源文件书签，或直接使用其余目录条目。",
            ));
        }
        if diag.outline_truncated {
            checks.push(item_with_hint(
                "outline_truncated",
                GRADE_NOTICE,
                "大纲条目超出上限",
                format!(
                    "大纲超出最多 {} 条或 {} 层的读取上限，较深或靠后的条目已被截断。",
                    limits.toc_items_max, limits.toc_depth_max
                ),
                "不影响正文阅读；如需完整目录可使用其他工具拆分或精简书签。",
            ));
        }
    }

    // ---- Format-specific content checks ---------------------------------
    if is_pdf {
        if let Some(diag) = &diagnostics {
            check_page_geometry(diag, &mut checks, &mut stats);
            check_page_layout(diag, &mut checks);
            check_rendered_pages(src, limits, diag, deep, &mut checks, &mut stats);
        } else {
            checks.push(item(
                "page_geometry",
                GRADE_PASS,
                "页面级检查已跳过",
                "当前未能获取 PDF 页面诊断信息，只完成了基础检查。",
            ));
        }
    } else if format == "EPUB" {
        if let Some(diag) = &diagnostics {
            if let Some(audit) = &diag.epub {
                check_epub_audit(audit, &mut checks);
            }
        }
        check_epub_sections(src, limits, deep, &mut checks, &mut stats);
    } else {
        checks.push(item(
            "page_checks",
            GRADE_PASS,
            "无需页面级检查",
            "当前格式不是固定页面 PDF，已跳过页面渲染与文字层抽样。",
        ));
    }

    // ---- Performance / size --------------------------------------------
    let mut perf_messages: Vec<String> = Vec::new();
    if file_bytes > LARGE_FILE_BYTES {
        perf_messages.push(format!(
            "文件较大（约 {}），首次打开与首次翻页渲染可能需要等待。",
            format_bytes(file_bytes)
        ));
    }
    if is_pdf && section_count > MANY_PAGES {
        perf_messages.push(format!(
            "页数较多（共 {section_count} 页），翻页首次渲染与 --deep 全页体检耗时可能较长。"
        ));
    }
    if perf_messages.is_empty() {
        checks.push(item(
            "performance",
            GRADE_PASS,
            "性能与体积正常",
            format!("共 {section_count} {unit}，文件大小 {}。", format_bytes(file_bytes)),
        ));
    } else {
        checks.push(item_with_hint(
            "performance",
            GRADE_NOTICE,
            "文件偏大或页数较多",
            perf_messages.join(" "),
            "首轮渲染后可缓存已看过的页面；如只是检查问题，可不加 --deep 以保持快速抽样。",
        ));
    }

    // ---- Grade ----------------------------------------------------------
    let worst = checks.iter().map(|c| rank(&c.severity)).max().unwrap_or(0);
    let (grade, summary) = match worst {
        3 => (GRADE_UNREADABLE, "无法正常阅读"),
        2 => (GRADE_LIMITED, "可阅读，但部分能力受限"),
        1 => (GRADE_NOTICE, "可正常阅读，有少量提示"),
        _ => (GRADE_PASS, "可正常阅读"),
    };

    CheckReport {
        file: base_file_name(path),
        format: format.to_string(),
        grade: grade.to_string(),
        summary: summary.to_string(),
        stats,
        checks,
    }
}

fn epub_skipped_total(audit: &EpubAudit) -> usize {
    [
        audit.skipped_due_to_document_limit,
        audit.skipped_due_to_stylesheet_limit,
        audit.skipped_due_to_byte_limit,
        audit.skipped_due_to_file_size_limit,
        audit.skipped_due_to_read_error,
    ]
    .into_iter()
    .fold(0usize, |acc, n| acc.saturating_add(n))
}

fn epub_scan_scope(audit: &EpubAudit) -> String {
    let mut scope = format!(
        "{}/{} 个内容文档、{}/{} 个样式表",
        audit.scanned_documents,
        audit.total_documents,
        audit.scanned_stylesheets,
        audit.total_stylesheets
    );
    if audit.scanned_bytes > 0 {
        scope.push_str(&format!("（已读取约 {}）", format_bytes(audit.scanned_bytes as u64)));
    }
    scope
}

fn epub_scan_truncation_reasons(audit: &EpubAudit) -> Vec<String> {
    let mut reasons: Vec<String> = Vec::new();
    if audit.skipped_due_to_document_limit > 0 {
        reasons.push(format!(
            "内容文档数量超过单次检查上限（最多 {} 个），{} 个文档未扫描",
            audit.document_limit, audit.skipped_due_to_document_limit
        ));
    }
    if audit.skipped_due_to_stylesheet_limit > 0 {
        reasons.push(format!(
            "样式表数量超过单次检查上限（最多 {} 个），{} 个样式表未扫描",
            audit.stylesheet_limit, audit.skipped_due_to_stylesheet_limit
        ));
    }
    if audit.skipped_due_to_byte_limit > 0 {
        let mut reason = format!(
            "扫描总量达到单次检查上限 {}，{} 个文件未扫描",
            format_bytes(audit.scan_bytes_limit as u64),
            audit.skipped_due_to_byte_limit
        );
        if audit.total_target_bytes > 0 {
            reason.push_str(&format!(
                "（全部检查目标约 {}）",
                format_bytes(audit.total_target_bytes as u64)
            ));
        }
        reasons.push(reason);
    }
    if audit.skipped_due_to_file_size_limit > 0 {
        reasons.push(format!(
            "{} 个文件超过单文件读取上限（内容文档 {}，样式表 {}），无法扫描",
            audit.skipped_due_to_file_size_limit,
            format_bytes(audit.document_bytes_limit as u64),
            format_bytes(audit.stylesheet_bytes_limit as u64)
        ));
    }
    if audit.skipped_due_to_read_error > 0 {
        reasons.push(format!(
            "{} 个文件读取失败或不存在，无法扫描",
            audit.skipped_due_to_read_error
        ));
    }
    if reasons.is_empty() {
        reasons.push("部分文件超出扫描上限或无法读取".into());
    }
    reasons
}

fn epub_scan_truncated_note(audit: &EpubAudit) -> String {
    format!(
        "清洗项扫描不完整：已扫描 {}；原因：{}。",
        epub_scan_scope(audit),
        epub_scan_truncation_reasons(audit).join("；")
    )
}

fn epub_scan_truncated_detail(audit: &EpubAudit) -> String {
    let mut detail = epub_scan_truncated_note(audit);
    if !audit.skipped_paths.is_empty() {
        let more = epub_skipped_total(audit) > audit.skipped_paths.len();
        detail.push_str(&format!(
            "未扫描文件示例：{}{}。",
            audit.skipped_paths.join("、"),
            if more { " 等" } else { "" }
        ));
    }
    detail
}

/// EPUB 3 conformance and cleanup recommendation derived from the plugin audit.
fn check_epub_audit(audit: &EpubAudit, checks: &mut Vec<CheckItem>) {
    let version_raw = audit.package_version.trim();
    let version = if version_raw.is_empty() { "未声明" } else { version_raw };

    let mut issues: Vec<String> = Vec::new();
    if !audit.is_epub3 {
        issues.push(format!("包版本为 {version}，不是 EPUB 3.x"));
    }
    if !audit.has_nav {
        issues.push("缺少 EPUB3 导航文档（manifest 中没有 properties=\"nav\" 的条目）".into());
    }
    if !audit.has_dcterms_modified {
        issues.push("缺少 dcterms:modified 修改时间元数据".into());
    } else if audit.dcterms_modified_invalid {
        issues.push("dcterms:modified 不是单个 UTC 时间（应为 CCYY-MM-DDThh:mm:ssZ）".into());
    }
    if audit.missing_title {
        issues.push("缺少必需的 dc:title 标题元数据".into());
    }
    if audit.missing_language {
        issues.push("缺少必需的 dc:language 语言元数据".into());
    }
    if audit.missing_unique_identifier {
        issues.push("缺少 unique-identifier，或其指向的标识符元素不存在".into());
    }
    if audit.duplicate_manifest_ids > 0 {
        issues.push(format!(
            "manifest 中有 {} 个重复的条目 id",
            audit.duplicate_manifest_ids
        ));
    }
    if audit.has_nav && audit.nav_without_toc {
        issues.push("导航文档中没有 epub:type=\"toc\" 目录".into());
    }
    if audit.malformed_documents > 0 {
        issues.push(format!(
            "{} 个内容文档不是良构的 XHTML/XML",
            audit.malformed_documents
        ));
    }
    if audit.spine_legacy_docs > 0 {
        issues.push(format!(
            "阅读顺序中有 {} 个非 XHTML/SVG 内容文档（如 text/html 或 DTBook）",
            audit.spine_legacy_docs
        ));
    }
    let truncated_note = if audit.scan_truncated {
        epub_scan_truncated_note(audit)
    } else {
        String::new()
    };
    if issues.is_empty() {
        let message = if truncated_note.is_empty() {
            format!("包版本 {version}，包含 EPUB3 导航文档与 dcterms:modified 元数据。")
        } else {
            format!(
                "包版本 {version}，包含 EPUB3 导航文档与 dcterms:modified 元数据。规范项检查已完成；{truncated_note}"
            )
        };
        checks.push(item(
            "epub3_compliance",
            GRADE_PASS,
            "符合 EPUB3 规范",
            message,
        ));
    } else {
        let title = if audit.is_epub3 {
            "未完全符合 EPUB3 规范"
        } else {
            "不符合 EPUB3 规范"
        };
        let mut message = format!("{}。", issues.join("；"));
        if !truncated_note.is_empty() {
            message.push_str(&truncated_note);
        }
        checks.push(item_with_hint(
            "epub3_compliance",
            GRADE_NOTICE,
            title,
            message,
            "可使用“另存为 EPUB3”转换为 EPUB3，并补齐导航文档与 dcterms:modified 元数据。",
        ));
    }

    let mut reasons: Vec<String> = Vec::new();
    if !audit.is_epub3 {
        reasons.push(format!("非 EPUB3 包（版本 {version}），转换时会重建包结构"));
    }
    if audit.has_guide {
        reasons.push("包含旧版 guide 导航".into());
    }
    if audit.has_ncx {
        reasons.push("包含旧版 NCX 目录".into());
    }
    if audit.has_legacy_cover_meta {
        reasons.push("使用旧版 <meta name=\"cover\"> 封面声明".into());
    }
    if audit.scripts > 0 {
        reasons.push(format!("{} 处脚本", audit.scripts));
    }
    if audit.inline_events > 0 {
        reasons.push(format!("{} 个内联事件处理器", audit.inline_events));
    }
    if audit.inline_styles > 0 {
        reasons.push(format!("{} 处内联样式（style 属性或 <style> 块）", audit.inline_styles));
    }
    if audit.removed_elements > 0 {
        reasons.push(format!(
            "{} 个嵌入/交互或元信息元素（如 iframe、表单、音视频等）",
            audit.removed_elements
        ));
    }
    if audit.remote_manifest_items > 0 || audit.remote_resource_refs > 0 || audit.css_remote_refs > 0 {
        let total = audit
            .remote_manifest_items
            .saturating_add(audit.remote_resource_refs)
            .saturating_add(audit.css_remote_refs);
        reasons.push(format!("{total} 处远程资源引用"));
    }
    if audit.css_imports > 0 {
        reasons.push(format!("{} 处 CSS @import", audit.css_imports));
    }
    if audit.css_legacy_prefixes > 0 {
        reasons.push(format!("{} 处过时 CSS 厂商前缀", audit.css_legacy_prefixes));
    }
    if audit.css_local_fonts > 0 {
        reasons.push(format!("{} 处 CSS local() 字体引用", audit.css_local_fonts));
    }
    if audit.unsafe_css > 0 {
        reasons.push(format!("{} 处不安全 CSS 表达式", audit.unsafe_css));
    }
    if audit.legacy_attrs > 0 {
        reasons.push(format!("{} 个遗留属性", audit.legacy_attrs));
    }
    if audit.css_forbidden_props > 0 {
        reasons.push(format!("{} 处 EPUB 不允许的 CSS 文字方向声明", audit.css_forbidden_props));
    }
    if audit.css_empty_urls > 0 {
        reasons.push(format!("{} 处空的 CSS url() 引用", audit.css_empty_urls));
    }
    if audit.empty_hrefs > 0 {
        reasons.push(format!("{} 个空链接地址", audit.empty_hrefs));
    }
    if audit.query_hrefs > 0 {
        reasons.push(format!("{} 个带查询参数的相对链接", audit.query_hrefs));
    }
    if audit.non_https_remotes > 0 {
        reasons.push(format!("{} 处非 HTTPS 远程引用", audit.non_https_remotes));
    }
    if audit.imgs_missing_alt > 0 {
        reasons.push(format!("{} 个缺少 alt 文本的图片", audit.imgs_missing_alt));
    }
    if audit.duplicate_document_ids > 0 {
        reasons.push(format!("{} 个文档内重复的 id/name", audit.duplicate_document_ids));
    }
    if audit.broken_resource_links > 0 {
        reasons.push(format!(
            "{} 个内部链接指向包内不存在的文件",
            audit.broken_resource_links
        ));
    }
    if audit.broken_fragments > 0 {
        reasons.push(format!(
            "{} 个片段链接找不到目标 id",
            audit.broken_fragments
        ));
    }

    if reasons.is_empty() && !audit.scan_truncated {
        checks.push(item(
            "epub_cleanup",
            GRADE_PASS,
            "无需清洗",
            format!(
                "已完整扫描 {}，未发现脚本、内联样式、远程资源或旧版导航等需要清理的内容。",
                epub_scan_scope(audit)
            ),
        ));
    } else if reasons.is_empty() {
        checks.push(item_with_hint(
            "epub_cleanup",
            GRADE_NOTICE,
            "未能完整扫描清洗项",
            format!(
                "{}已扫描的部分未发现明显可清洗内容；未扫描部分仍可能包含脚本、内联样式、远程资源等，不能据此认定无需清洗。",
                epub_scan_truncated_detail(audit)
            ),
            "该上限用于控制检查时的内存与耗时，不代表文件损坏，也不影响阅读。仅当文件超出扫描上限（如超大分卷）时，可拆分为较小的分卷后分别检查；另存为 EPUB3 会生成清理后的副本，但若副本仍超出上限，清洗项检查同样可能不完整。原文件不会被修改。",
        ));
    } else {
        let mut message = format!("发现 {} 项可清理内容：{}。", reasons.len(), reasons.join("；"));
        if audit.scan_truncated {
            message.push_str(&format!(
                "此外，{}未扫描部分可能还有更多可清理项。",
                epub_scan_truncated_detail(audit)
            ));
        } else {
            message.push_str(&format!(
                "已完整扫描 {}，以上结果覆盖全部内容文档与样式表。",
                epub_scan_scope(audit)
            ));
        }
        checks.push(item_with_hint(
            "epub_cleanup",
            GRADE_NOTICE,
            "建议清洗后再分发",
            message,
            "可使用“另存为 EPUB3”生成清理后的 XHTML5、CSS 与导航文档；原文件不会被修改。",
        ));
    }
    check_epub_package(audit, checks);
    if audit.legacy_raster_math_images > 0 {
        checks.push(item_with_hint(
            "epub_legacy_math",
            GRADE_NOTICE,
            "发现旧版位图数学公式",
            format!(
                "检测到 {} 处用位图（GIF/PNG 等）嵌入、alt 含 LaTeX 的数学公式；在高分辨率屏幕上位图公式无法随正文字号缩放，视觉大小容易与正文不协调。",
                audit.legacy_raster_math_images
            ),
            "可使用“另存为 EPUB3”并勾选“将旧版位图公式转为 MathML”（标准/严格清洗默认开启）清洗为 MathML 数学标记，让公式字号与正文排版一致；无法安全解析的公式会保留原图片。原文件不会被修改。",
        ));
    }
}

/// Bounded OCF/OPF structure check modeled on EPUBCheck message families
/// PKG_006/007/010/025, OPF_060/049/048/003 and RSC_007.
fn check_epub_package(audit: &EpubAudit, checks: &mut Vec<CheckItem>) {
    let mut issues: Vec<String> = Vec::new();
    if audit.mimetype_missing {
        issues.push("缺少 mimetype 文件（应为 ZIP 中第一个条目）".into());
    } else {
        if audit.mimetype_not_first {
            issues.push("mimetype 不是 ZIP 中的第一个条目".into());
        }
        if audit.mimetype_not_stored {
            issues.push("mimetype 条目被压缩（应为 Stored 无压缩）".into());
        }
        if audit.mimetype_bad_content {
            issues.push("mimetype 内容不是 application/epub+zip".into());
        }
    }
    if audit.duplicate_entries_folded > 0 {
        issues.push(format!(
            "{} 个仅大小写不同的重复 ZIP 条目",
            audit.duplicate_entries_folded
        ));
    }
    if audit.spaces_in_names > 0 {
        issues.push(format!("{} 个文件名含空格的条目", audit.spaces_in_names));
    }
    if audit.resources_in_meta_inf > 0 {
        issues.push(format!(
            "{} 个不应放在 META-INF/ 下的资源",
            audit.resources_in_meta_inf
        ));
    }
    if audit.missing_unique_identifier {
        issues.push("缺少 unique-identifier，或其指向的元素不存在".into());
    }
    if audit.unresolved_spine_idrefs > 0 {
        issues.push(format!(
            "{} 个阅读顺序条目找不到对应的 manifest 项",
            audit.unresolved_spine_idrefs
        ));
    }
    if audit.missing_manifest_files > 0 {
        issues.push(format!(
            "{} 个 manifest 声明的文件在压缩包中不存在",
            audit.missing_manifest_files
        ));
    }
    if audit.undeclared_content_files > 0 {
        issues.push(format!(
            "{} 个内容文件未在 manifest 中声明",
            audit.undeclared_content_files
        ));
    }
    if audit.missing_title {
        issues.push("缺少必需的 dc:title 标题元数据".into());
    }
    if audit.missing_language {
        issues.push("缺少必需的 dc:language 语言元数据".into());
    }
    if audit.has_dcterms_modified && audit.dcterms_modified_invalid {
        issues.push("dcterms:modified 格式无效或出现多次".into());
    }
    if audit.duplicate_manifest_ids > 0 {
        issues.push(format!(
            "manifest 中有 {} 个重复的条目 id",
            audit.duplicate_manifest_ids
        ));
    }
    if audit.has_nav && audit.nav_without_toc {
        issues.push("导航文档缺少 epub:type=\"toc\" 目录".into());
    }
    if audit.malformed_documents > 0 {
        issues.push(format!(
            "{} 个内容文档不是良构的 XHTML/XML",
            audit.malformed_documents
        ));
    }
    if audit.duplicate_document_ids > 0 {
        issues.push(format!(
            "{} 个文档内存在重复 id/name",
            audit.duplicate_document_ids
        ));
    }
    if audit.broken_resource_links > 0 {
        issues.push(format!(
            "{} 个内部链接指向不存在的包内文件",
            audit.broken_resource_links
        ));
    }
    if audit.broken_fragments > 0 {
        issues.push(format!(
            "{} 个片段链接找不到目标 id",
            audit.broken_fragments
        ));
    }

    if issues.is_empty() {
        checks.push(item(
            "epub_package",
            GRADE_PASS,
            "包结构检查通过",
            "mimetype、manifest、spine 与容器目录结构正常。",
        ));
    } else {
        checks.push(item_with_hint(
            "epub_package",
            GRADE_NOTICE,
            "包结构存在问题",
            format!("{}。", issues.join("；")),
            "可使用“另存为 EPUB3”重新生成规范的 mimetype、manifest、spine 与导航结构；原文件不会被修改。",
        ));
    }
}

fn describe_diagnostics_error(err: &FormatError) -> String {
    match err {
        FormatError::Encrypted => "文档受加密保护".into(),
        FormatError::ResourceTooLarge => "诊断数据超出大小限制".into(),
        FormatError::NotFound => "页面资源缺失".into(),
        FormatError::Io(_) => "读取文件时发生 I/O 错误".into(),
        FormatError::InvalidDocument(_) => "文档结构无法解析".into(),
        FormatError::InvalidArchive(_) | FormatError::InvalidPackage(_) => "文档结构无效".into(),
        FormatError::FixedLayout => "固定版式不受支持".into(),
        FormatError::UnsupportedFormat | FormatError::NotImplemented(_) => "格式不支持页面级诊断".into(),
    }
}

fn check_page_geometry(diag: &SourceDiagnostics, checks: &mut Vec<CheckItem>, stats: &mut CheckStats) {
    if diag.pages.is_empty() {
        checks.push(item(
            "page_geometry",
            GRADE_LIMITED,
            "无法读取页面尺寸",
            "没有返回任何页面几何信息，无法评估渲染清晰度。",
        ));
        return;
    }
    let invalid_pages: Vec<usize> =
        diag.pages.iter().enumerate().filter(|(_, p)| !p.valid).map(|(i, _)| i + 1).collect();
    let valid: Vec<&PageDiagnostics> = diag.pages.iter().filter(|p| p.valid).collect();
    stats.rotated_pages = diag.pages.iter().filter(|p| p.rotation != 0).count();

    if valid.is_empty() {
        checks.push(item(
            "page_geometry",
            GRADE_LIMITED,
            "页面尺寸全部无效",
            "所有页面的尺寸或渲染参数都无效，页面可能无法显示。",
        ));
        return;
    }

    let min_scale = valid.iter().map(|p| p.scale).fold(f64::INFINITY, f64::min);
    let max_long_edge = valid.iter().map(|p| p.render_width.max(p.render_height)).max().unwrap_or(0);
    stats.min_render_scale = Some(round2(min_scale));

    if !invalid_pages.is_empty() {
        checks.push(item_with_hint(
            "page_geometry",
            GRADE_LIMITED,
            "部分页面无法读取尺寸",
            format!(
                "第 {} 页的页面框或渲染参数无效，翻到这些页面时可能无法显示。",
                page_list(&invalid_pages)
            ),
            "可尝试用其他工具重新导出 PDF 后再检查。",
        ));
    } else if min_scale < 0.5 {
        checks.push(item_with_hint(
            "page_geometry",
            GRADE_LIMITED,
            "大尺寸页面渲染清晰度偏低",
            format!(
                "最小渲染比例约 {:.2} px/pt（长边上限 {max_long_edge} px），超大页面的密集文字可能偏糊。",
                min_scale
            ),
            "可在更大窗口中查看，或确认原文是否确为超大页面。",
        ));
    } else if min_scale < 1.0 {
        checks.push(item_with_hint(
            "page_geometry",
            GRADE_NOTICE,
            "大尺寸页面渲染比例偏低",
            format!(
                "最小渲染比例约 {:.2} px/pt（长边上限 {max_long_edge} px），密集文字可能略显模糊。",
                min_scale
            ),
            "常规正文阅读通常不受影响；如觉得模糊可放大窗口查看。",
        ));
    } else if invalid_pages.is_empty() {
        let rotation_note = if stats.rotated_pages > 0 {
            format!("，其中 {} 页带旋转标记并已按旋转方向处理", stats.rotated_pages)
        } else {
            String::new()
        };
        checks.push(item(
            "page_geometry",
            GRADE_PASS,
            "页面尺寸与渲染清晰度正常",
            format!(
                "共 {} 页，最小渲染比例约 {:.2} px/pt，长边上限 {max_long_edge} px{rotation_note}。",
                diag.pages.len(),
                min_scale
            ),
        ));
    }
}

fn check_page_layout(diag: &SourceDiagnostics, checks: &mut Vec<CheckItem>) {
    let mut portrait = 0usize;
    let mut landscape = 0usize;
    for p in diag.pages.iter().filter(|p| p.valid) {
        if p.height_pt >= p.width_pt {
            portrait += 1;
        } else {
            landscape += 1;
        }
    }

    let mut messages: Vec<String> = Vec::new();
    if portrait > 0 && landscape > 0 {
        let landscape_pages: Vec<usize> = diag
            .pages
            .iter()
            .enumerate()
            .filter(|(_, p)| p.valid && p.width_pt > p.height_pt)
            .map(|(i, _)| i + 1)
            .collect();
        messages.push(format!(
            "纵向 {portrait} 页、横向 {landscape} 页（横向如第 {} 页），横向页面会按原比例显示。",
            page_list(&landscape_pages)
        ));
    }

    let mut baseline: Option<(f64, f64)> = None;
    let mut odd_size_pages: Vec<usize> = Vec::new();
    for (i, p) in diag.pages.iter().enumerate() {
        if !p.valid {
            continue;
        }
        match baseline {
            None => baseline = Some((p.width_pt, p.height_pt)),
            Some((bw, bh)) => {
                let dw = (p.width_pt - bw).abs() / bw.max(1.0);
                let dh = (p.height_pt - bh).abs() / bh.max(1.0);
                if dw > 0.1 || dh > 0.1 {
                    odd_size_pages.push(i + 1);
                }
            }
        }
    }
    if !odd_size_pages.is_empty() {
        messages.push(format!(
            "有 {} 页尺寸与其他页面相差超过 10%（如第 {} 页）。",
            odd_size_pages.len(),
            page_list(&odd_size_pages)
        ));
    }

    if messages.is_empty() {
        checks.push(item(
            "page_layout",
            GRADE_PASS,
            "页面版式统一",
            "所有页面的方向与尺寸一致。",
        ));
    } else {
        checks.push(item_with_hint(
            "page_layout",
            GRADE_NOTICE,
            "页面版式混排",
            messages.join(" "),
            "混排页面会各自按原比例显示，通常不影响阅读。",
        ));
    }
}

struct PageImageStats {
    ink_fraction: f64,
    contrast: f64,
}

fn analyze_rendered_page(png: &[u8]) -> Result<PageImageStats, String> {
    let img = image::load_from_memory(png)
        .map_err(|e| format!("无法解码页面图像：{e}"))?
        .to_rgb8();
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return Err("页面图像尺寸为空".into());
    }
    // Sample a bounded grid so huge pages do not dominate checkup time.
    let total = w as f64 * h as f64;
    let stride = ((total / 150_000.0).sqrt().ceil() as u32).max(1);

    let mut bins = [0usize; 32];
    let mut samples = 0usize;
    let mut y = 0u32;
    while y < h {
        let mut x = 0u32;
        while x < w {
            let px = img.get_pixel(x, y);
            let lum = 0.2126 * px[0] as f64 + 0.7152 * px[1] as f64 + 0.0722 * px[2] as f64;
            let bin = ((lum / 255.0 * 31.0).round() as usize).min(31);
            bins[bin] += 1;
            samples += 1;
            x = x.saturating_add(stride);
        }
        y = y.saturating_add(stride);
    }
    if samples == 0 {
        return Err("页面图像为空".into());
    }
    let modal = bins
        .iter()
        .enumerate()
        .max_by_key(|(_, &count)| count)
        .map(|(i, _)| i)
        .unwrap_or(0);
    let background = modal as f64 / 31.0 * 255.0;

    let mut ink_count = 0usize;
    let mut ink_deviation = 0.0f64;
    let mut y = 0u32;
    while y < h {
        let mut x = 0u32;
        while x < w {
            let px = img.get_pixel(x, y);
            let lum = 0.2126 * px[0] as f64 + 0.7152 * px[1] as f64 + 0.0722 * px[2] as f64;
            let diff = (lum - background).abs();
            if diff > 18.0 {
                ink_count += 1;
                ink_deviation += diff;
            }
            x = x.saturating_add(stride);
        }
        y = y.saturating_add(stride);
    }
    let ink_fraction = ink_count as f64 / samples as f64;
    let contrast = if ink_count > 0 { ink_deviation / ink_count as f64 } else { 0.0 };
    Ok(PageImageStats { ink_fraction, contrast })
}

fn check_rendered_pages(
    src: &mut dyn PublicationSource,
    limits: &Limits,
    diag: &SourceDiagnostics,
    deep: bool,
    checks: &mut Vec<CheckItem>,
    stats: &mut CheckStats,
) {
    let page_count = diag.pages.len();
    let indices = sample_indices(page_count, deep);
    stats.sampled_indices = indices.clone();
    stats.sampled_pages = indices.len();
    if indices.is_empty() {
        return;
    }

    let mut render_failures: Vec<usize> = Vec::new();
    let mut resource_capped: Vec<usize> = Vec::new();
    let mut rendered = 0usize;
    let mut blank_pages: Vec<usize> = Vec::new();
    let mut image_only_pages: Vec<usize> = Vec::new();
    let mut low_contrast_pages: Vec<usize> = Vec::new();
    let mut textless_pages: Vec<usize> = Vec::new();
    let mut text_chars = 0usize;
    let mut suspicious_chars = 0usize;
    let mut suspicious_pages: Vec<usize> = Vec::new();
    let mut text_extract_failures: Vec<usize> = Vec::new();
    let mut text_checked = 0usize;
    let mut rendered_textless = 0usize;

    for &idx in &indices {
        let page_no = idx + 1;

        let render_res = src
            .resource_ref(ResourceId(idx as u32))
            .ok_or(FormatError::NotFound)
            .and_then(|res| src.read_resource(&res, limits))
            .and_then(|png| analyze_rendered_page(&png).map_err(FormatError::InvalidDocument));
        let image_stats = match render_res {
            Ok(s) => {
                rendered += 1;
                Some(s)
            }
            Err(err) => {
                if matches!(err, FormatError::ResourceTooLarge) {
                    resource_capped.push(page_no);
                }
                render_failures.push(page_no);
                None
            }
        };

        let text = match src.extract_text(SectionId(idx as u32)) {
            Ok(t) => t.unwrap_or_default(),
            Err(_) => {
                text_extract_failures.push(page_no);
                String::new()
            }
        };
        let text_ok = !text_extract_failures.last().is_some_and(|&failed| failed == page_no);
        let chars = text.chars().filter(|c| !c.is_whitespace()).count();
        let suspicious = text
            .chars()
            .filter(|c| *c == '\u{FFFD}' || ('\u{E000}'..='\u{F8FF}').contains(c))
            .count();
        text_chars += chars;
        suspicious_chars += suspicious;
        if suspicious > 0 {
            suspicious_pages.push(page_no);
        }
        if text_ok {
            text_checked += 1;
            if chars == 0 {
                textless_pages.push(page_no);
                if image_stats.is_some() {
                    rendered_textless += 1;
                }
            }
        }
        if let Some(s) = &image_stats {
            if text_ok {
                if s.ink_fraction < BLANK_INK_FRACTION && chars == 0 {
                    blank_pages.push(page_no);
                }
                if chars == 0 && s.ink_fraction >= INK_THRESHOLD {
                    image_only_pages.push(page_no);
                }
            }
            if s.ink_fraction >= INK_THRESHOLD && s.contrast < LOW_CONTRAST_THRESHOLD {
                low_contrast_pages.push(page_no);
            }
        }
    }

    stats.text_chars_sampled = text_chars;
    stats.blank_pages_sampled = blank_pages.len();
    stats.image_only_pages_sampled = image_only_pages.len();
    stats.render_failures = render_failures.len();

    // ---- Render ---------------------------------------------------------
    if render_failures.is_empty() {
        checks.push(item(
            "render",
            GRADE_PASS,
            "页面渲染正常",
            format!("抽样的 {rendered} 页均成功渲染并解码。"),
        ));
    } else {
        let all_failed = rendered == 0;
        let severity = if all_failed { GRADE_UNREADABLE } else { GRADE_LIMITED };
        let mut message = if all_failed {
            format!("抽样的 {} 页均无法渲染（第 {} 页）。", indices.len(), page_list(&render_failures))
        } else {
            format!(
                "抽样的 {} 页中有 {} 页渲染失败（第 {} 页），这些页面可能显示为空白或报错。",
                indices.len(),
                render_failures.len(),
                page_list(&render_failures)
            )
        };
        if !resource_capped.is_empty() {
            message.push_str(&format!(
                "其中第 {} 页的渲染结果超出资源大小/像素上限。",
                page_list(&resource_capped)
            ));
        }
        let hint = "可尝试换一个阅读器确认页面是否正常，或用其他工具重新导出 PDF。";
        let title = if all_failed { "抽样页面全部无法渲染" } else { "部分页面无法渲染" };
        checks.push(item_with_hint("render", severity, title, message, hint));
    }

    // ---- Blank pages ----------------------------------------------------
    if !blank_pages.is_empty() {
        checks.push(item_with_hint(
            "blank_pages",
            GRADE_NOTICE,
            "抽样页面中有空白页",
            format!(
                "第 {} 页既没有可提取文字，也没有检测到绘制内容，可能是源文件中的空白页。",
                page_list(&blank_pages)
            ),
            "空白页通常可跳过；若原文应有内容，请检查源文件。",
        ));
    }

    // ---- Text layer -----------------------------------------------------
    let all_rendered_textless =
        rendered > 0 && rendered_textless == rendered && text_extract_failures.is_empty();
    let has_image_pages = !image_only_pages.is_empty();
    let suspicious_ratio = if text_chars > 0 { suspicious_chars as f64 / text_chars as f64 } else { 0.0 };

    if text_checked == 0 {
        // Every extraction failed; the `text_extract` item below explains why.
    } else if all_rendered_textless && suspicious_chars == 0 {
        if has_image_pages || blank_pages.len() != rendered {
            checks.push(item_with_hint(
                "text_layer",
                GRADE_LIMITED,
                "未检测到文字层（扫描版或图片版）",
                format!(
                    "抽样的 {rendered} 页均没有可提取文字，只能按图像阅读；`ulyreader text` 无法输出正文，也无法搜索或复制文字。"
                ),
                "页面仍可正常查看；如需提取文字，请使用带 OCR 文字层的版本。",
            ));
        } else {
            checks.push(item_with_hint(
                "text_layer",
                GRADE_NOTICE,
                "未检测到文字层",
                format!("抽样的 {rendered} 页均为空白页，没有可提取文字。"),
                "若原书应有文字，请确认文件是否完整。",
            ));
        }
    } else if !textless_pages.is_empty() {
        checks.push(item(
            "text_layer",
            GRADE_NOTICE,
            "部分页面没有文字层",
            format!(
                "抽样的 {} 页中有 {} 页没有可提取文字（第 {} 页），可能为扫描页或插图页。",
                indices.len(),
                textless_pages.len(),
                page_list(&textless_pages)
            ),
        ));
    } else if suspicious_chars > 0 {
        let detail = format!(
            "抽样文字中有 {suspicious_chars} 个缺失字形或私用区字符（约占 {:.1}%，涉及第 {} 页），提取文字可能出现乱码。",
            suspicious_ratio * 100.0,
            page_list(&suspicious_pages)
        );
        if suspicious_ratio >= 0.02 || suspicious_chars >= 2 {
            checks.push(item_with_hint(
                "text_layer",
                GRADE_LIMITED,
                "文字层疑似乱码",
                detail,
                "页面仍可正常查看；如需可靠文本，请寻找嵌入字体更完整的版本。",
            ));
        } else {
            checks.push(item(
                "text_layer",
                GRADE_NOTICE,
                "文字层含少量异常字符",
                detail,
            ));
        }
    } else {
        checks.push(item(
            "text_layer",
            GRADE_PASS,
            "文字层正常",
            format!("抽样的 {text_checked} 页均可提取文字，共 {text_chars} 个字符。"),
        ));
    }

    if !text_extract_failures.is_empty() {
        let all_failed = text_extract_failures.len() == indices.len();
        let severity = if all_failed { GRADE_LIMITED } else { GRADE_NOTICE };
        checks.push(item(
            "text_extract",
            severity,
            if all_failed { "文字提取全部失败" } else { "部分页面文字提取失败" },
            format!(
                "第 {} 页的文字提取失败，这些页面可能无法复制或搜索文字。",
                page_list(&text_extract_failures)
            ),
        ));
    }

    // ---- Contrast -------------------------------------------------------
    if !low_contrast_pages.is_empty() {
        checks.push(item_with_hint(
            "contrast",
            GRADE_NOTICE,
            "部分页面对比度偏低",
            format!(
                "第 {} 页的内容与背景亮度差较小，在屏幕上可能显得偏淡。",
                page_list(&low_contrast_pages)
            ),
            "可尝试提高屏幕亮度或放大页面查看。",
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_indices_cover_first_and_last() {
        let idx = sample_indices(100, false);
        assert_eq!(idx.len(), DEFAULT_SAMPLE_PAGES);
        assert_eq!(idx.first(), Some(&0));
        assert_eq!(idx.last(), Some(&99));
        assert!(idx.windows(2).all(|w| w[0] < w[1]));
        let all = sample_indices(100, true);
        assert_eq!(all.len(), 100);
        assert_eq!(sample_indices(2, false), vec![0, 1]);
        assert!(sample_indices(0, false).is_empty());
    }
}
