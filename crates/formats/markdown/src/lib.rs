//! Markdown publication source.
//!
//! Markdown is parsed with `pulldown-cmark` into a single HTML section and then
//! handed to the same sanitize/normalize/content pipeline as EPUB sections.
//! Raw HTML events are dropped (never trusted), and only local sidecar images
//! inside the Markdown file's own directory tree are exposed as resources.

use uly_core::*;
use percent_encoding::percent_decode_str;
use pulldown_cmark::{html, CowStr, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
struct ResourceStore {
    rel_path: String,
    fs_path: PathBuf,
    media_type: String,
    kind: ResourceKind,
}

pub struct MarkdownSource {
    info: PublicationInfo,
    html: Vec<u8>,
    language: Option<String>,
    file_name: String,
    root_dir: PathBuf,
    resources: Vec<ResourceStore>,
    path_to_resource: HashMap<String, ResourceId>,
}

#[derive(Debug, Default)]
struct FrontMatter {
    title: Option<String>,
    authors: Vec<String>,
    language: Option<String>,
}

impl MarkdownSource {
    pub fn open(path: &Path, limits: &Limits) -> Result<Self, FormatError> {
        let bytes = read_file_capped(path, limits.markdown_bytes_max, true)?;
        let raw_text = String::from_utf8_lossy(&bytes);
        let text = raw_text.strip_prefix('\u{feff}').unwrap_or(&raw_text);
        let (front, body) = split_front_matter(text);
        let (rendered, toc, first_h1) = render_markdown(body, limits)?;

        let FrontMatter { title: fm_title, authors, language } = front;
        let title = fm_title
            .or(first_h1)
            .or_else(|| {
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .map(collapse_ws)
                    .filter(|s| !s.is_empty())
            })
            .map(|s| truncate_chars(&s, 512))
            .unwrap_or_else(|| "Untitled".into());

        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "document.md".into());
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
        let root_dir = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());

        let info = PublicationInfo { title, authors, language: language.clone(), identifier: None, toc };
        Ok(Self {
            info,
            html: rendered.into_bytes(),
            language,
            file_name,
            root_dir,
            resources: Vec::new(),
            path_to_resource: HashMap::new(),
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

fn split_front_matter(text: &str) -> (FrontMatter, &str) {
    // Only a fenced block on the very first line counts as YAML front matter;
    // otherwise a leading thematic break would be swallowed.
    let Some(first_end) = text.find('\n') else {
        return (FrontMatter::default(), text);
    };
    let first_line = text[..first_end].strip_suffix('\r').unwrap_or(&text[..first_end]);
    if first_line.trim() != "---" {
        return (FrontMatter::default(), text);
    }
    let mut cursor = first_end + 1;
    let mut lines: Vec<&str> = Vec::new();
    while cursor < text.len() {
        let rest = &text[cursor..];
        let (line, consumed) = match rest.find('\n') {
            Some(idx) => (&rest[..idx], idx + 1),
            None => (rest, rest.len()),
        };
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.trim() == "---" || line.trim() == "..." {
            return (parse_front_matter(&lines), &text[cursor + consumed..]);
        }
        lines.push(line);
        cursor += consumed;
    }
    // No closing fence: treat everything as ordinary Markdown.
    (FrontMatter::default(), text)
}

fn parse_front_matter(lines: &[&str]) -> FrontMatter {
    let mut fm = FrontMatter::default();
    for raw in lines {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        match key.as_str() {
            "title" => {
                let title = collapse_ws(unquote(value));
                if !title.is_empty() {
                    fm.title = Some(truncate_chars(&title, 512));
                }
            }
            "author" | "authors" => {
                for name in parse_author_list(value) {
                    if fm.authors.len() >= 32 {
                        break;
                    }
                    if !name.is_empty() && !fm.authors.contains(&name) {
                        fm.authors.push(name);
                    }
                }
            }
            "language" | "lang" => {
                let lang = unquote(value).trim();
                if !lang.is_empty()
                    && lang.len() <= 64
                    && lang.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                {
                    fm.language = Some(lang.to_string());
                }
            }
            _ => {}
        }
    }
    fm
}

fn parse_author_list(value: &str) -> Vec<String> {
    let unquoted = unquote(value);
    let inner = unquoted
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(unquoted);
    inner
        .split(',')
        .map(|part| collapse_ws(unquote(part)))
        .map(|name| truncate_chars(&name, 512))
        .filter(|name| !name.is_empty())
        .collect()
}

fn unquote(value: &str) -> &str {
    let trimmed = value.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 {
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return trimmed[1..trimmed.len() - 1].trim();
        }
    }
    trimmed
}

fn collapse_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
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

#[derive(Default)]
struct Slugger {
    used: HashSet<String>,
}

impl Slugger {
    fn unique(&mut self, base: &str) -> String {
        let base = if base.is_empty() { "section".to_string() } else { base.to_string() };
        if self.used.insert(base.clone()) {
            return base;
        }
        let mut n = 1usize;
        loop {
            let candidate = format!("{base}-{n}");
            if self.used.insert(candidate.clone()) {
                return candidate;
            }
            n += 1;
        }
    }
}

fn slugify(text: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in text.trim().chars() {
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
            last_dash = false;
        } else if ch == '_' {
            out.push('_');
            last_dash = false;
        } else if ch == '-' || ch.is_whitespace() {
            if !out.is_empty() && !last_dash {
                out.push('-');
                last_dash = true;
            }
        }
        // Other punctuation is dropped, matching common GitHub-style anchors.
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

fn heading_level_number(level: HeadingLevel) -> u16 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn render_markdown(body: &str, limits: &Limits) -> Result<(String, Vec<TocItem>, Option<String>), FormatError> {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_FOOTNOTES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    // Deliberately NOT enabling ENABLE_HEADING_ATTRIBUTES: heading ids are
    // generated here and parser-supplied attributes are never trusted.

    let raw_events: Vec<Event<'_>> = Parser::new_ext(body, options).collect();
    let mut events: Vec<Event<'_>> = Vec::with_capacity(raw_events.len());
    let mut toc: Vec<TocItem> = Vec::new();
    let mut first_h1: Option<String> = None;
    let mut slugger = Slugger::default();
    let mut i = 0usize;
    while i < raw_events.len() {
        match &raw_events[i] {
            Event::Html(_) | Event::InlineHtml(_) => {
                // Raw HTML in Markdown is dropped entirely; generated HTML from
                // the Markdown parser still goes through normalize_section.
                i += 1;
            }
            Event::Start(Tag::Heading { level, .. }) => {
                let level = *level;
                let mut j = i + 1;
                let mut plain = String::new();
                let mut inner: Vec<Event<'_>> = Vec::new();
                while j < raw_events.len() {
                    match &raw_events[j] {
                        Event::End(TagEnd::Heading(_)) => break,
                        Event::Html(_) | Event::InlineHtml(_) => {}
                        Event::Text(text) | Event::Code(text) => {
                            plain.push_str(text);
                            inner.push(raw_events[j].clone());
                        }
                        Event::SoftBreak | Event::HardBreak => {
                            plain.push(' ');
                            inner.push(raw_events[j].clone());
                        }
                        Event::TaskListMarker(checked) => {
                            let mark = if *checked { "☑ " } else { "☐ " };
                            plain.push_str(mark);
                            inner.push(Event::Text(CowStr::from(mark.to_string())));
                        }
                        other => inner.push(other.clone()),
                    }
                    j += 1;
                }
                let title = collapse_ws(&plain);
                let id = slugger.unique(&slugify(&title));
                let level_num = heading_level_number(level);
                if !title.is_empty() {
                    if level == HeadingLevel::H1 && first_h1.is_none() {
                        first_h1 = Some(truncate_chars(&title, 512));
                    }
                    let depth = level_num.saturating_sub(1);
                    if toc.len() < limits.toc_items_max && depth as usize <= limits.toc_depth_max {
                        toc.push(TocItem {
                            title: truncate_chars(&title, 200),
                            section: SectionId(0),
                            fragment: Some(id.clone()),
                            depth,
                        });
                    }
                }
                events.push(Event::Start(Tag::Heading {
                    level,
                    id: Some(CowStr::from(id)),
                    classes: Vec::new(),
                    attrs: Vec::new(),
                }));
                events.extend(inner);
                if j < raw_events.len() {
                    events.push(Event::End(TagEnd::Heading(level)));
                    i = j + 1;
                } else {
                    i = j;
                }
            }
            Event::TaskListMarker(checked) => {
                let mark = if *checked { "☑ " } else { "☐ " };
                events.push(Event::Text(CowStr::from(mark.to_string())));
                i += 1;
            }
            other => {
                events.push(other.clone());
                i += 1;
            }
        }
    }

    let mut html_out = String::new();
    html::push_html(&mut html_out, events.into_iter());
    if html_out.len() > limits.xhtml_bytes_max {
        return Err(FormatError::ResourceTooLarge);
    }
    Ok((html_out, toc, first_h1))
}

fn split_href(href: &str) -> (&str, Option<&str>) {
    let (before, frag) = match href.split_once('#') {
        Some((a, b)) => (a, Some(b)),
        None => (href, None),
    };
    let path = before.split('?').next().unwrap_or("");
    (path, frag)
}

fn decode_fragment(frag: Option<&str>) -> Option<String> {
    let frag = frag?;
    let decoded = percent_decode_str(frag).decode_utf8().ok()?;
    let decoded = decoded.trim();
    if decoded.is_empty() || decoded.chars().any(|c| c.is_control()) {
        return None;
    }
    Some(decoded.to_string())
}

fn resolve_asset_path(href_path: &str) -> Option<String> {
    if href_path.is_empty()
        || href_path.starts_with('/')
        || href_path.contains('\\')
        || href_path.contains('\0')
        || href_path.chars().any(|c| c.is_control())
    {
        return None;
    }
    let mut stack: Vec<&str> = Vec::new();
    for segment in href_path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                // Sidecar resources may not escape the Markdown file's directory.
                stack.pop()?;
            }
            other => stack.push(other),
        }
    }
    if stack.is_empty() {
        None
    } else {
        Some(stack.join("/"))
    }
}

fn image_media_type(rel_path: &str) -> Option<&'static str> {
    let ext = Path::new(rel_path).extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "svg" => Some("image/svg+xml"),
        _ => None,
    }
}

impl PublicationSource for MarkdownSource {
    fn info(&self) -> &PublicationInfo {
        &self.info
    }

    fn section_count(&self) -> usize {
        1
    }

    fn reading_start(&self) -> SectionId {
        SectionId(0)
    }

    fn resolve_reference(&mut self, _base: &ResourceBase, href: &str) -> ResolveOutcome {
        let href = href.trim();
        if href.is_empty() {
            return ResolveOutcome::Missing;
        }
        let (path_raw, _) = split_href(href);
        if path_raw.is_empty() {
            return ResolveOutcome::Missing;
        }
        if is_forbidden_scheme(path_raw) {
            return ResolveOutcome::External;
        }
        let Ok(decoded) = percent_decode_str(path_raw).decode_utf8() else {
            return ResolveOutcome::Rejected;
        };
        let Some(rel_path) = resolve_asset_path(&decoded) else {
            return ResolveOutcome::Rejected;
        };
        let Some(mime) = image_media_type(&rel_path) else {
            return ResolveOutcome::Rejected;
        };
        if !image_mime_allowed(mime) {
            return ResolveOutcome::Rejected;
        }
        if let Some(existing) = self.path_to_resource.get(&rel_path) {
            let id = *existing;
            let media_type = self
                .resources
                .get(id.0 as usize)
                .map(|r| r.media_type.clone())
                .unwrap_or_else(|| mime.to_string());
            return ResolveOutcome::Resource(ResourceRef {
                id,
                kind: ResourceKind::Image,
                media_type,
                base: ResourceBase(rel_path),
            });
        }
        let candidate = self.root_dir.join(&rel_path);
        let Ok(canonical) = std::fs::canonicalize(&candidate) else {
            return ResolveOutcome::Missing;
        };
        if !canonical.starts_with(&self.root_dir) {
            return ResolveOutcome::Rejected;
        }
        let Ok(meta) = std::fs::metadata(&canonical) else {
            return ResolveOutcome::Missing;
        };
        if !meta.is_file() {
            return ResolveOutcome::Rejected;
        }
        if self.resources.len() >= 100_000 {
            return ResolveOutcome::Rejected;
        }
        let id = ResourceId(self.resources.len() as u32);
        let media_type = mime.to_string();
        self.resources.push(ResourceStore {
            rel_path: rel_path.clone(),
            fs_path: canonical,
            media_type: media_type.clone(),
            kind: ResourceKind::Image,
        });
        self.path_to_resource.insert(rel_path.clone(), id);
        ResolveOutcome::Resource(ResourceRef {
            id,
            kind: ResourceKind::Image,
            media_type,
            base: ResourceBase(rel_path),
        })
    }

    fn resolve_link(&mut self, _base: &ResourceBase, href: &str) -> LinkOutcome {
        let href = href.trim();
        if href.is_empty() {
            return LinkOutcome::Missing;
        }
        if is_forbidden_scheme(href) {
            return LinkOutcome::External;
        }
        let (path_raw, frag) = split_href(href);
        let fragment = decode_fragment(frag);
        if path_raw.is_empty() {
            return LinkOutcome::Section { section: SectionId(0), fragment };
        }
        let Ok(decoded) = percent_decode_str(path_raw).decode_utf8() else {
            return LinkOutcome::Missing;
        };
        let mut normalized = decoded.trim();
        while let Some(rest) = normalized.strip_prefix("./") {
            normalized = rest;
        }
        if normalized.eq_ignore_ascii_case(&self.file_name) {
            LinkOutcome::Section { section: SectionId(0), fragment }
        } else {
            LinkOutcome::Missing
        }
    }

    fn load_section_raw(&mut self, id: SectionId, _limits: &Limits) -> Result<RawSection, FormatError> {
        if id != SectionId(0) {
            return Err(FormatError::NotFound);
        }
        Ok(RawSection {
            section: SectionId(0),
            base: ResourceBase(self.file_name.clone()),
            media_type: "text/html".into(),
            bytes: self.html.clone(),
            language: self.language.clone(),
        })
    }

    fn resource_media_type(&self, id: ResourceId) -> Option<String> {
        self.resources.get(id.0 as usize).map(|r| r.media_type.clone())
    }

    fn resource_ref(&self, id: ResourceId) -> Option<ResourceRef> {
        let r = self.resources.get(id.0 as usize)?;
        Some(ResourceRef {
            id,
            kind: r.kind,
            media_type: r.media_type.clone(),
            base: ResourceBase(r.rel_path.clone()),
        })
    }

    fn read_resource_prefix(&mut self, res: &ResourceRef, cap: usize, complete: bool) -> Result<Vec<u8>, FormatError> {
        let resource = self.resources.get(res.id.0 as usize).ok_or(FormatError::NotFound)?;
        read_file_capped(&resource.fs_path, cap, complete)
    }

    fn read_resource(&mut self, res: &ResourceRef, limits: &Limits) -> Result<Vec<u8>, FormatError> {
        let cap = match res.kind {
            ResourceKind::Image => limits.image_bytes_max,
            ResourceKind::Font => limits.font_bytes_max,
            ResourceKind::Stylesheet => limits.css_sheet_bytes_max,
            ResourceKind::Other => 4 * 1024 * 1024,
        };
        let resource = self.resources.get(res.id.0 as usize).ok_or(FormatError::NotFound)?;
        read_file_capped(&resource.fs_path, cap, true)
    }
}

uly_format_api::export_format!(MarkdownSource);
