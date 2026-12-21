//! Plain text (.txt) publication source.
//!
//! Reads a decoded text file, detects a chapter/table-of-contents structure
//! (with built-in heuristic rules, optional custom regex, and a fixed-split
//! fallback), and exposes the book as reflowable chapter sections. Large
//! chapters are split into multiple sections so the app can load them on demand
//! instead of rendering one giant HTML document. TXT books can also be saved as
//! standard EPUB 3 archives.
//!
//! Paragraphs are split on blank lines; single newlines within a paragraph are
//! preserved as line breaks. The result is normalized through the same HTML
//! sanitization/content pipeline as other formats.

mod epub;
mod toc;

use uly_core::*;
use std::fs::File;
use std::io::Read;
use std::path::Path;

const TARGET_CHUNK_BYTES: usize = 256 * 1024;
const MIN_CHUNK_BYTES: usize = 16 * 1024;
const MIN_TOC_ITEMS_FOR_TXT: usize = 10_000;
const MAX_TOC_ITEMS_FOR_TXT: usize = 20_000;

pub struct TxtSource {
    info: PublicationInfo,
    text: String,
    chunks: Vec<(usize, usize)>,
    /// Detected/fallback chapter title rendered as `<h2>` at the start of a
    /// chapter's first section (None on continuation sections).
    section_headings: Vec<Option<String>>,
    chapters: Vec<TxtChapter>,
    rules: Vec<TocRuleInfo>,
    file_name: String,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub(crate) struct TxtChapter {
    pub title: String,
    pub depth: u16,
    pub start_section: u32,
    pub body_start: usize,
    pub body_end: usize,
}

struct BuiltLayout {
    chunks: Vec<(usize, usize)>,
    section_headings: Vec<Option<String>>,
    chapters: Vec<TxtChapter>,
    toc: Vec<TocItem>,
    warnings: Vec<String>,
}

fn build_layout(text: &str, plan: &toc::TocPlan, limits: &Limits) -> BuiltLayout {
    let mut chunks: Vec<(usize, usize)> = Vec::new();
    let mut section_headings: Vec<Option<String>> = Vec::new();
    let mut chapters: Vec<TxtChapter> = Vec::new();
    let mut toc: Vec<TocItem> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let toc_cap = limits
        .toc_items_max
        .max(MIN_TOC_ITEMS_FOR_TXT)
        .min(MAX_TOC_ITEMS_FOR_TXT);
    let mut toc_truncated = false;

    for planned in &plan.chapters {
        let start_section = chunks.len() as u32;
        let start = planned.body_start.min(text.len());
        let end = planned.body_end.min(text.len()).max(start);
        let sub = &text[start..end];
        let mut pieces = chunk_text(sub, limits.xhtml_bytes_max);
        if pieces.is_empty() {
            pieces.push((0, 0));
        }
        for (i, (s, e)) in pieces.into_iter().enumerate() {
            chunks.push((start + s, start + e));
            section_headings.push(if i == 0 { Some(planned.title.clone()) } else { None });
        }
        if chapters.len() < toc_cap {
            toc.push(TocItem {
                title: planned.title.clone(),
                section: SectionId(start_section),
                fragment: None,
                depth: planned.depth.min(limits.toc_depth_max as u16),
            });
        } else {
            toc_truncated = true;
        }
        chapters.push(TxtChapter {
            title: planned.title.clone(),
            depth: planned.depth,
            start_section,
            body_start: start,
            body_end: end,
        });
    }

    if toc_truncated {
        warnings.push(format!(
            "目录条目超过上限（{toc_cap}），仅保留前 {toc_cap} 条用于目录显示。"
        ));
    }
    if chunks.is_empty() {
        chunks.push((0, 0));
        section_headings.push(Some("第 1 节".into()));
        chapters.push(TxtChapter {
            title: "第 1 节".into(),
            depth: 0,
            start_section: 0,
            body_start: 0,
            body_end: 0,
        });
        if toc.is_empty() {
            toc.push(TocItem {
                title: "第 1 节".into(),
                section: SectionId(0),
                fragment: None,
                depth: 0,
            });
        }
    }

    BuiltLayout {
        chunks,
        section_headings,
        chapters,
        toc,
        warnings,
    }
}

fn generation_from(text: &str, plan: &toc::TocPlan, layout: &BuiltLayout) -> TocGeneration {
    let _ = text;
    let mut warnings = plan.warnings.clone();
    warnings.extend(layout.warnings.iter().cloned());
    TocGeneration {
        rule_id: plan.rule_id.clone(),
        rule_name: plan.rule_name.clone(),
        chapter_count: layout.chapters.len(),
        section_count: layout.chunks.len(),
        toc: layout.toc.clone(),
        warnings,
        fallback_used: plan.fallback_used,
    }
}

impl TxtSource {
    pub fn open(path: &Path, limits: &Limits) -> Result<Self, FormatError> {
        let bytes = read_file_capped(path, limits.txt_bytes_max, true)?;
        let mut text = decode_text(&bytes);
        if text.starts_with('\u{feff}') {
            text.remove(0);
        }
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");

        let title = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| truncate_chars(s, 512))
            .unwrap_or_else(|| "Untitled".into());

        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "document.txt".into());

        let rules = toc::rule_infos(&normalized);
        let options = TocOptions::default();
        let plan = toc::detect_plan(&normalized, &options)?;
        let layout = build_layout(&normalized, &plan, limits);
        let info = PublicationInfo {
            title,
            authors: Vec::new(),
            language: None,
            identifier: None,
            toc: layout.toc,
        };
        Ok(Self {
            info,
            text: normalized,
            chunks: layout.chunks,
            section_headings: layout.section_headings,
            chapters: layout.chapters,
            rules,
            file_name,
        })
    }

    fn apply_options(&mut self, options: &TocOptions, limits: &Limits, anchor: Option<SectionId>) -> Result<TocApplyResult, FormatError> {
        let anchor_byte = anchor.and_then(|s| {
            self.chunks
                .get(s.0 as usize)
                .map(|&(start, _)| start)
        });
        let plan = toc::detect_plan(&self.text, options)?;
        let layout = build_layout(&self.text, &plan, limits);
        let anchor_section = anchor_byte.map(|byte| {
            let idx = layout
                .chunks
                .iter()
                .position(|&(_, end)| byte < end)
                .or_else(|| layout.chunks.iter().rposition(|&(start, _)| start <= byte))
                .unwrap_or(0);
            SectionId(idx as u32)
        });
        let generation = generation_from(&self.text, &plan, &layout);
        self.chunks = layout.chunks;
        self.section_headings = layout.section_headings;
        self.chapters = layout.chapters;
        self.info.toc = layout.toc;
        Ok(TocApplyResult {
            generation,
            rules: self.rules.clone(),
            anchor_section,
        })
    }
}

fn read_file_capped(path: &Path, cap: usize, enforce_cap: bool) -> Result<Vec<u8>, FormatError> {
    let file = File::open(path)?;
    let take = if enforce_cap { cap.saturating_add(1) as u64 } else { cap as u64 };
    let mut limited = file.take(take);
    let mut buf = Vec::new();
    limited.read_to_end(&mut buf)?;
    if enforce_cap && buf.len() > cap {
        return Err(FormatError::ResourceTooLarge);
    }
    Ok(buf)
}

/// Decode plain text bytes into a Unicode string.
///
/// Handles UTF-8 BOM, UTF-16 BOM, then tries UTF-8; if UTF-8 is invalid (common
/// for legacy Chinese txt files), falls back to GB18030/GBK (via encoding_rs)
/// which also covers GBK/GB2312. This keeps existing UTF-8 files unchanged.
fn decode_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let (cow, _, _) = encoding_rs::UTF_16LE.decode(&bytes[2..]);
        return cow.into_owned();
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let (cow, _, _) = encoding_rs::UTF_16BE.decode(&bytes[2..]);
        return cow.into_owned();
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_owned();
    }
    // GB18030 is a superset of GBK/GB2312 and is the most common encoding for
    // Chinese .txt books; encoding_rs decodes it losslessly.
    let (cow, _, _) = encoding_rs::GB18030.decode(bytes);
    cow.into_owned()
}

fn truncate_chars(text: &str, max: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in text.chars().enumerate() {
        if idx >= max {
            break;
        }
        out.push(ch);
    }
    out
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Split normalized text into byte ranges suitable for one rendered section.
/// Prefers paragraph boundaries, then newlines, then UTF-8 char boundaries.
fn chunk_text(text: &str, xhtml_bytes_max: usize) -> Vec<(usize, usize)> {
    // Rendered HTML adds tags/escaping, so keep source chunks comfortably below
    // the section HTML cap (xhtml_bytes_max).
    let target = TARGET_CHUNK_BYTES
        .min(xhtml_bytes_max / 8)
        .max(MIN_CHUNK_BYTES.min(xhtml_bytes_max.max(1)));
    let hard_max = (xhtml_bytes_max / 6).max(target).max(1);

    let mut chunks = Vec::new();
    let mut start = 0usize;
    let len = text.len();
    while start < len {
        let remaining = len - start;
        if remaining <= target {
            let end = trim_chunk_end(text, start, len);
            if end > start {
                chunks.push((start, end));
            } else if start < len {
                chunks.push((start, len));
            }
            break;
        }

        let window_end = floor_char_boundary(text, (start + target).min(len));
        let hard_end = floor_char_boundary(text, (start + hard_max).min(len));
        let mut split = find_break_between(text, start, window_end, hard_end);
        if split <= start {
            split = window_end.max(ceil_char_boundary(text, (start + 1).min(len)));
        }
        let split = trim_chunk_end(text, start, split);
        let split = if split > start { split } else { window_end.max(start + 1) };
        chunks.push((start, split));
        start = ceil_char_boundary(text, split);
        while start < len {
            let ch = text[start..].chars().next().unwrap();
            if ch == '\n' {
                start += ch.len_utf8();
            } else {
                break;
            }
        }
    }

    if chunks.is_empty() && !text.trim().is_empty() {
        chunks.push((0, len));
    }
    chunks
}

fn find_break_between(text: &str, start: usize, preferred_end: usize, hard_end: usize) -> usize {
    // Prefer a blank line boundary near the target size.
    if let Some(pos) = rfind_pattern(text, "\n\n", start + MIN_CHUNK_BYTES.min(preferred_end.saturating_sub(start)), preferred_end) {
        return pos + 2;
    }
    if let Some(pos) = rfind_pattern(text, "\n\n", start, hard_end) {
        if pos >= start + MIN_CHUNK_BYTES / 2 {
            return pos + 2;
        }
    }
    // Then a single newline.
    if let Some(pos) = rfind_byte(text, b'\n', start + MIN_CHUNK_BYTES.min(preferred_end.saturating_sub(start)), preferred_end) {
        return pos + 1;
    }
    if let Some(pos) = rfind_byte(text, b'\n', start, hard_end) {
        if pos >= start + MIN_CHUNK_BYTES / 2 {
            return pos + 1;
        }
    }
    // Then whitespace.
    if let Some(pos) = rfind_whitespace(text, start, preferred_end) {
        return pos + 1;
    }
    if let Some(pos) = rfind_whitespace(text, start, hard_end) {
        return pos + 1;
    }
    preferred_end
}

fn rfind_pattern(text: &str, pat: &str, from: usize, to: usize) -> Option<usize> {
    let from = floor_char_boundary(text, from.min(text.len()));
    let to = floor_char_boundary(text, to.min(text.len()));
    if to < from + pat.len() {
        return None;
    }
    text[from..to].rfind(pat).map(|p| from + p)
}

fn rfind_byte(text: &str, needle: u8, from: usize, to: usize) -> Option<usize> {
    let from = from.min(text.len());
    let to = to.min(text.len());
    if to <= from {
        return None;
    }
    text.as_bytes()[from..to]
        .iter()
        .rposition(|b| *b == needle)
        .map(|p| from + p)
}

fn rfind_whitespace(text: &str, from: usize, to: usize) -> Option<usize> {
    let from = floor_char_boundary(text, from.min(text.len()));
    let to = floor_char_boundary(text, to.min(text.len()));
    if to <= from {
        return None;
    }
    text[from..to]
        .char_indices()
        .filter(|(_, ch)| ch.is_whitespace())
        .last()
        .map(|(i, _)| from + i)
}

fn trim_chunk_end(text: &str, start: usize, end: usize) -> usize {
    let mut end = floor_char_boundary(text, end.min(text.len()));
    while end > start {
        let ch = text[..end].chars().next_back().unwrap();
        if ch == '\n' || ch == ' ' || ch == '\t' {
            end -= ch.len_utf8();
        } else {
            break;
        }
    }
    end
}

fn floor_char_boundary(text: &str, mut i: usize) -> usize {
    i = i.min(text.len());
    while i > 0 && !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil_char_boundary(text: &str, mut i: usize) -> usize {
    i = i.min(text.len());
    while i < text.len() && !text.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// Render plain text as simple HTML paragraphs.
///
/// - Blank lines separate paragraphs.
/// - Single newlines inside a paragraph become `<br>` so intentional line
///   breaks (poetry, logs, addresses) are preserved.
fn render_plain_text_with_heading(text: &str, heading: Option<&str>) -> String {
    let mut out = String::from("<article class=\"txt-document\">");
    if let Some(title) = heading.filter(|t| !t.trim().is_empty()) {
        out.push_str("<h2 class=\"txt-chapter-title\">");
        out.push_str(&escape_html(title.trim()));
        out.push_str("</h2>");
    }

    let lines: Vec<&str> = text.lines().collect();
    let mut start_idx = 0usize;
    // Double-title dedup: some TXT files repeat the chapter heading as the
    // first line of the chapter body. Skip that exact duplicate only.
    if let Some(title) = heading {
        loop {
            while start_idx < lines.len() && lines[start_idx].trim().is_empty() {
                start_idx += 1;
            }
            if start_idx < lines.len() && lines[start_idx].trim() == title.trim() {
                start_idx += 1;
            } else {
                break;
            }
        }
    }

    let mut paragraph: Vec<String> = Vec::new();
    let flush = |out: &mut String, paragraph: &mut Vec<String>| {
        if paragraph.is_empty() {
            return;
        }
        out.push_str("<p>");
        for (i, line) in paragraph.iter().enumerate() {
            if i > 0 {
                out.push_str("<br>");
            }
            out.push_str(&escape_html(line));
        }
        out.push_str("</p>");
        paragraph.clear();
    };

    for line in &lines[start_idx..] {
        let trimmed_end = line.trim_end();
        if trimmed_end.trim().is_empty() {
            flush(&mut out, &mut paragraph);
        } else {
            paragraph.push(trimmed_end.to_string());
        }
    }
    flush(&mut out, &mut paragraph);

    if out == "<article class=\"txt-document\">" || out.ends_with("</h2>") {
        let trimmed = text.trim();
        if !trimmed.is_empty() && heading.is_none() {
            out.push_str("<p>");
            out.push_str(&escape_html(trimmed));
            out.push_str("</p>");
        }
    }

    out.push_str("</article>");
    out
}

#[cfg(test)]
fn render_plain_text(text: &str) -> String {
    render_plain_text_with_heading(text, None)
}

impl PublicationSource for TxtSource {
    fn info(&self) -> &PublicationInfo {
        &self.info
    }

    fn section_count(&self) -> usize {
        self.chunks.len()
    }

    fn reading_start(&self) -> SectionId {
        SectionId(0)
    }

    fn resolve_reference(&mut self, _base: &ResourceBase, _href: &str) -> ResolveOutcome {
        // Plain text has no resources.
        ResolveOutcome::Missing
    }

    fn resolve_link(&mut self, _base: &ResourceBase, href: &str) -> LinkOutcome {
        let href = href.trim();
        if href.is_empty() {
            return LinkOutcome::Missing;
        }
        if is_forbidden_scheme(href) {
            return LinkOutcome::External;
        }
        LinkOutcome::Missing
    }

    fn load_section_raw(&mut self, id: SectionId, limits: &Limits) -> Result<RawSection, FormatError> {
        let idx = id.0 as usize;
        let Some(&(start, end)) = self.chunks.get(idx) else {
            return Err(FormatError::NotFound);
        };
        let slice = self.text.get(start..end).unwrap_or("");
        let heading = self
            .section_headings
            .get(idx)
            .and_then(|h| h.as_deref());
        let html = render_plain_text_with_heading(slice, heading);
        if html.len() > limits.xhtml_bytes_max {
            return Err(FormatError::ResourceTooLarge);
        }
        Ok(RawSection {
            section: id,
            base: ResourceBase(format!("{}#section-{idx}", self.file_name)),
            media_type: "text/html".into(),
            bytes: html.into_bytes(),
            language: None,
        })
    }

    fn resource_media_type(&self, _id: ResourceId) -> Option<String> {
        None
    }

    fn resource_ref(&self, _id: ResourceId) -> Option<ResourceRef> {
        None
    }

    fn read_resource_prefix(
        &mut self,
        _res: &ResourceRef,
        _cap: usize,
        _complete: bool,
    ) -> Result<Vec<u8>, FormatError> {
        Err(FormatError::NotFound)
    }

    fn read_resource(&mut self, _res: &ResourceRef, _limits: &Limits) -> Result<Vec<u8>, FormatError> {
        Err(FormatError::NotFound)
    }

    fn save_epub3(&mut self, limits: &Limits) -> Result<Vec<u8>, FormatError> {
        epub::build_txt_epub3(
            &self.info,
            &self.text,
            &self.file_name,
            &self.chunks,
            &self.section_headings,
            limits,
        )
    }

    fn save_epub3_to_file(
        &mut self,
        path: &std::path::Path,
        limits: &Limits,
    ) -> Result<(), FormatError> {
        epub::build_txt_epub3_to_file(
            &self.info,
            &self.text,
            &self.file_name,
            &self.chunks,
            &self.section_headings,
            limits,
            path,
        )
    }

    fn toc_rules(&self) -> Vec<TocRuleInfo> {
        self.rules.clone()
    }

    fn preview_toc(
        &mut self,
        options: &TocOptions,
        limits: &Limits,
    ) -> Result<TocGeneration, FormatError> {
        let plan = toc::detect_plan(&self.text, options)?;
        let layout = build_layout(&self.text, &plan, limits);
        Ok(generation_from(&self.text, &plan, &layout))
    }

    fn apply_toc(
        &mut self,
        options: &TocOptions,
        limits: &Limits,
        anchor_section: Option<SectionId>,
    ) -> Result<TocApplyResult, FormatError> {
        self.apply_options(options, limits, anchor_section)
    }
}

fn is_forbidden_scheme(href: &str) -> bool {
    // Allow relative refs; treat web/mail/tel as external. Dangerous schemes
    // are also classified as forbidden here and mapped to External by the caller
    // so the content pipeline renders them inert (never navigable).
    let trimmed = href.trim();
    let Some((scheme, _)) = trimmed.split_once(':') else {
        return false;
    };
    // Ignore Windows-drive-like single letters.
    if scheme.len() == 1 {
        return false;
    }
    let scheme = scheme.to_ascii_lowercase();
    matches!(
        scheme.as_str(),
        "http" | "https" | "mailto" | "tel" | "javascript" | "data" | "file" | "vbscript" | "about" | "blob"
    )
}

#[cfg(test)]
mod tests {
    use super::{decode_text, render_plain_text};

    #[test]
    fn renders_paragraphs_and_breaks() {
        let html = render_plain_text("第一行\n第二行\n\n第二段");
        assert!(html.contains("<p>第一行<br>第二行</p>"));
        assert!(html.contains("<p>第二段</p>"));
    }

    #[test]
    fn renders_heading_and_skips_duplicate_title_line() {
        let html = super::render_plain_text_with_heading(
            "第一章 初遇\n第一章 初遇\n正文第一段",
            Some("第一章 初遇"),
        );
        assert!(html.contains("<h2 class=\"txt-chapter-title\">第一章 初遇</h2>"));
        assert_eq!(html.matches("第一章 初遇").count(), 1);
        assert!(html.contains("<p>正文第一段</p>"));
    }

    #[test]
    fn escapes_html() {
        let html = render_plain_text("a < b & c");
        assert!(html.contains("a &lt; b &amp; c"));
    }

    #[test]
    fn decodes_gb18030_text() {
        // "你好" in GB18030/GBK bytes.
        let bytes: &[u8] = &[0xC4, 0xE3, 0xBA, 0xC3];
        let text = decode_text(bytes);
        assert_eq!(text, "你好");
    }

    #[test]
    fn decodes_utf8_bom() {
        let bytes: &[u8] = &[0xEF, 0xBB, 0xBF, b'h', b'i'];
        assert_eq!(decode_text(bytes), "hi");
    }
}

uly_format_api::export_format!(TxtSource);
