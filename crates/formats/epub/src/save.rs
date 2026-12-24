//! EPUB 3 save-as / cleanup pipeline.
//!
//! Produces a clean, reflowable EPUB 3 package from the currently opened EPUB:
//! - canonical layout (`mimetype`, `META-INF/container.xml`, `EPUB/package.opf`,
//!   `EPUB/nav.xhtml`, `EPUB/text/...`, `EPUB/styles/...`, `EPUB/images/...`,
//!   `EPUB/fonts/...`);
//! - EPUB 3 package metadata (including `dcterms:modified`) and navigation document
//!   replacing NCX/guide/spine toc;
//! - XHTML5 chapters with scripts, handlers, inline styles and legacy attributes
//!   removed, and local links/images rewritten to the new layout;
//! - sanitized CSS with remote imports/URLs and outdated prefixes removed and local
//!   images/fonts copied into the package.

use super::*;
use ammonia::{Builder as AmmoniaBuilder, UrlRelative};
use cssparser::{BasicParseErrorKind, Parser as CssParser, Token as CssToken};
use encoding_rs::{Encoding, UTF_8};
use percent_encoding::percent_decode_str;
use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Seek, Write};
use std::time::{SystemTime, UNIX_EPOCH};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

pub(super) fn build_epub3(source: &mut EpubSource, limits: &Limits) -> Result<Vec<u8>, FormatError> {
    build_epub3_with_options(source, limits, &EpubCleanOptions::default())
}

pub(super) fn build_epub3_with_options(
    source: &mut EpubSource,
    limits: &Limits,
    options: &EpubCleanOptions,
) -> Result<Vec<u8>, FormatError> {
    let cursor = write_epub3_archive(source, limits, options, Cursor::new(Vec::new()))?;
    let bytes = cursor.into_inner();
    if bytes.len() as u64 > limits.archive_bytes_max {
        return Err(FormatError::ResourceTooLarge);
    }
    Ok(bytes)
}

pub(super) fn build_epub3_to_file(
    source: &mut EpubSource,
    path: &std::path::Path,
    limits: &Limits,
) -> Result<(), FormatError> {
    build_epub3_to_file_with_options(source, path, limits, &EpubCleanOptions::default())
}

pub(super) fn build_epub3_to_file_with_options(
    source: &mut EpubSource,
    path: &std::path::Path,
    limits: &Limits,
    options: &EpubCleanOptions,
) -> Result<(), FormatError> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => std::path::Path::new("."),
    };
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("output.epub");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = parent.join(format!(".{name}.tmp-{}-{stamp}", std::process::id()));
    match write_epub3_file_attempt(source, limits, options, &tmp) {
        Ok(()) => {
            if std::fs::rename(&tmp, path).is_ok() {
                return Ok(());
            }
            let _ = std::fs::remove_file(&tmp);
        }
        Err(FormatError::Io(_)) => {
            let _ = std::fs::remove_file(&tmp);
        }
        Err(err) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
    }
    match write_epub3_file_attempt(source, limits, options, path) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(path);
            Err(err)
        }
    }
}

fn write_epub3_file_attempt(
    source: &mut EpubSource,
    limits: &Limits,
    options: &EpubCleanOptions,
    path: &std::path::Path,
) -> Result<(), FormatError> {
    let file = std::fs::File::create(path).map_err(FormatError::Io)?;
    let file = write_epub3_archive(source, limits, options, file)?;
    let len = file.metadata().map_err(FormatError::Io)?.len();
    if len > limits.archive_bytes_max as u64 {
        drop(file);
        return Err(FormatError::ResourceTooLarge);
    }
    file.sync_all().map_err(FormatError::Io)?;
    drop(file);
    Ok(())
}

fn write_epub3_archive<W: Write + Seek>(
    source: &mut EpubSource,
    limits: &Limits,
    options: &EpubCleanOptions,
    sink: W,
) -> Result<W, FormatError> {
    let info = source.info.clone();
    let allowed = allowed_tags();

    let mut extras = OpfExtras::default();
    let mut out = OutputState::default();

    // Cover image declared via EPUB3 manifest properties, with EPUB2 meta-name
    // fallback, is carried over explicitly even when no chapter references it.
    let cover_path = collect_opf_extras(source, limits, &mut extras)?;
    let cover_output = match cover_path {
        Some(path) => register_binary_resource(source, limits, &mut out, &path, ResourceKind::Image)?,
        None => None,
    };

    let mut sections_map: HashMap<String, String> = HashMap::new();
    for (idx, section) in source.sections.iter().enumerate() {
        sections_map.insert(section.archive_path.clone(), format!("chapter-{:03}.xhtml", idx + 1));
    }
    let target_ids = collect_target_ids(source, limits, &sections_map);

    let container = r#"<?xml version="1.0" encoding="utf-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="EPUB/package.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>
"#;

    let mut writer = ZipWriter::new(sink);
    let mut written: u64 = 0;
    // mimetype MUST be the first entry and stored uncompressed with no extra fields.
    write_output_entry(&mut writer, "mimetype", b"application/epub+zip", CompressionMethod::Stored, &mut written, limits)?;
    write_output_entry(&mut writer, "META-INF/container.xml", container.as_bytes(), CompressionMethod::Deflated, &mut written, limits)?;

    // Stream chapters directly into the archive; only metadata needed for the
    // nav/OPF is retained in memory.
    let mut chapters: Vec<(String, String)> = Vec::new(); // (output path, title)
    for idx in 0..source.sections.len() {
        let section_path = source.sections[idx].archive_path.clone();
        let output_path = format!("text/chapter-{:03}.xhtml", idx + 1);
        let (xhtml, title) = clean_chapter(source, limits, &mut out, &allowed, options, idx, &section_path, &sections_map, &target_ids)?;
        if xhtml.len() > limits.xhtml_bytes_max {
            return Err(FormatError::ResourceTooLarge);
        }
        write_output_entry(&mut writer, &format!("EPUB/{output_path}"), xhtml.as_bytes(), CompressionMethod::Deflated, &mut written, limits)?;
        chapters.push((output_path, title));
    }

    let nav = build_nav(&info, &chapters, &sections_map, &target_ids, source.body_start);
    let opf = build_opf(
        &info,
        &extras,
        &chapters,
        &out.resources,
        cover_output.as_deref(),
        options.include_ncx,
    );
    write_output_entry(&mut writer, "EPUB/package.opf", opf.as_bytes(), CompressionMethod::Deflated, &mut written, limits)?;
    write_output_entry(&mut writer, "EPUB/nav.xhtml", nav.as_bytes(), CompressionMethod::Deflated, &mut written, limits)?;
    if options.include_ncx {
        let ncx = build_ncx(&info, &chapters, source.body_start);
        write_output_entry(&mut writer, "EPUB/toc.ncx", ncx.as_bytes(), CompressionMethod::Deflated, &mut written, limits)?;
    }

    for res in &out.resources {
        let owned: Vec<u8>;
        let data: &[u8] = match &res.payload {
            ResourcePayload::Inline(bytes) => bytes,
            ResourcePayload::Archive { path, kind } => {
                let cap = match kind {
                    ResourceKind::Image => limits.image_bytes_max,
                    ResourceKind::Font => limits.font_bytes_max,
                    _ => return Err(FormatError::InvalidPackage("unsupported saved resource".into())),
                };
                owned = source.archive.read_capped(path, cap)?;
                &owned
            }
        };
        let method = if is_precompressed_resource(&res.path, &res.media_type) {
            CompressionMethod::Stored
        } else {
            CompressionMethod::Deflated
        };
        write_output_entry(&mut writer, &format!("EPUB/{}", res.path), data, method, &mut written, limits)?;
    }
    let finished = writer.finish().map_err(map_zip_error)?;
    Ok(finished)
}

fn write_output_entry<W: Write + Seek>(
    writer: &mut ZipWriter<W>,
    name: &str,
    data: &[u8],
    method: CompressionMethod,
    written: &mut u64,
    limits: &Limits,
) -> Result<(), FormatError> {
    *written = written.saturating_add(data.len() as u64);
    if *written > limits.archive_total_uncompressed_max {
        return Err(FormatError::ResourceTooLarge);
    }
    let opts = SimpleFileOptions::default().compression_method(method);
    writer.start_file(name, opts).map_err(map_zip_error)?;
    writer.write_all(data)?;
    Ok(())
}

fn is_precompressed_resource(path: &str, media_type: &str) -> bool {
    matches!(
        media_type,
        "image/png"
            | "image/jpeg"
            | "image/jpg"
            | "image/gif"
            | "image/webp"
            | "font/woff"
            | "font/woff2"
            | "application/font-woff"
            | "application/font-woff2"
    ) || path.ends_with(".png")
        || path.ends_with(".jpg")
        || path.ends_with(".jpeg")
        || path.ends_with(".gif")
        || path.ends_with(".webp")
        || path.ends_with(".woff")
        || path.ends_with(".woff2")
}

// ---------------------------------------------------------------------------
// Output bookkeeping
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum ResourcePayload {
    Inline(Vec<u8>),
    Archive { path: String, kind: ResourceKind },
}

#[derive(Debug, Clone)]
struct SavedResource {
    /// Path relative to the OPF directory, e.g. `images/pic.png`.
    path: String,
    media_type: String,
    payload: ResourcePayload,
}

#[derive(Default)]
struct OutputState {
    resources: Vec<SavedResource>,
    resource_index: HashMap<String, String>,
    css_names: HashMap<String, Option<String>>,
    used_names: HashMap<String, HashSet<String>>,
    css_total_bytes: usize,
}

impl OutputState {
    fn alloc_name(&mut self, dir: &str, archive_path: &str, media_type: &str) -> String {
        let base = archive_path.rsplit('/').next().unwrap_or("file");
        let mut safe = sanitize_basename(base, media_type);
        if safe.is_empty() {
            safe = format!("file{}", extension_for_media(media_type));
        }
        let set = self.used_names.entry(dir.to_string()).or_default();
        let mut candidate = safe.clone();
        let mut key = candidate.to_ascii_lowercase();
        if set.contains(&key) {
            let (stem, ext) = match safe.rsplit_once('.') {
                Some((s, e)) if !s.is_empty() && !e.is_empty() => (s.to_string(), format!(".{e}")),
                _ => (safe.clone(), String::new()),
            };
            let mut n = 2usize;
            loop {
                candidate = format!("{stem}-{n}{ext}");
                key = candidate.to_ascii_lowercase();
                if !set.contains(&key) {
                    break;
                }
                n += 1;
            }
        }
        set.insert(key);
        format!("{dir}/{candidate}")
    }
}

fn extension_for_media(media_type: &str) -> &'static str {
    match media_type {
        "image/png" => ".png",
        "image/jpeg" | "image/jpg" => ".jpg",
        "image/gif" => ".gif",
        "image/webp" => ".webp",
        "image/svg+xml" => ".svg",
        "text/css" => ".css",
        "font/woff2" | "application/font-woff2" => ".woff2",
        "font/woff" | "application/font-woff" => ".woff",
        "font/ttf" | "application/x-font-ttf" => ".ttf",
        "font/otf" | "application/x-font-otf" | "application/vnd.ms-opentype" => ".otf",
        _ => "",
    }
}

fn sanitize_basename(base: &str, media_type: &str) -> String {
    let mut name = String::new();
    for ch in base.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            name.push(ch);
        } else {
            name.push('_');
        }
    }
    while name.starts_with('.') {
        name.remove(0);
    }
    while name.ends_with('.') {
        name.pop();
    }
    if name.len() > 120 {
        name.truncate(120);
    }
    // Trim again in case the truncation left a trailing dot.
    while name.ends_with('.') {
        name.pop();
    }
    let expected = extension_for_media(media_type);
    if !expected.is_empty() {
        let matches_expected = name
            .rsplit_once('.')
            .map(|(s, e)| !s.is_empty() && !e.is_empty() && e.eq_ignore_ascii_case(&expected[1..]))
            .unwrap_or(false);
        if !matches_expected {
            if let Some((stem, ext)) = name.rsplit_once('.') {
                if !stem.is_empty() && !ext.is_empty() {
                    name = stem.to_string();
                }
            }
            if name.is_empty() {
                name.push_str("file");
            }
            name.push_str(expected);
        }
    }
    name
}

fn image_magic_ok(bytes: &[u8], media_type: &str) -> bool {
    match media_type {
        "image/png" => bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
        "image/jpeg" | "image/jpg" => bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
        "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "image/webp" => bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
        _ => false,
    }
}

fn resource_key(kind: ResourceKind, archive_path: &str) -> String {
    let label = match kind {
        ResourceKind::Image => "image",
        ResourceKind::Font => "font",
        ResourceKind::Stylesheet => "style",
        ResourceKind::Other => "other",
    };
    format!("{label}:{archive_path}")
}

fn register_binary_resource(
    source: &mut EpubSource,
    limits: &Limits,
    out: &mut OutputState,
    archive_path: &str,
    kind: ResourceKind,
) -> Result<Option<String>, FormatError> {
    let key = resource_key(kind, archive_path);
    if let Some(existing) = out.resource_index.get(&key) {
        return Ok(Some(existing.clone()));
    }
    let media_type = match source.manifest.get(archive_path) {
        Some(item) => item.media_type.clone(),
        None => return Ok(None),
    };
    let allowed = match kind {
        ResourceKind::Image => matches!(
            media_type.as_str(),
            "image/png" | "image/jpeg" | "image/jpg" | "image/gif" | "image/webp" | "image/svg+xml"
        ),
        ResourceKind::Font => font_mime_allowed(&media_type),
        _ => false,
    };
    if !allowed || !source.archive.has_entry(archive_path) {
        return Ok(None);
    }
    let cap = match kind {
        ResourceKind::Image => limits.image_bytes_max,
        ResourceKind::Font => limits.font_bytes_max,
        _ => return Ok(None),
    };
    let mut bytes = match source.archive.read_capped(archive_path, cap) {
        Ok(bytes) => bytes,
        Err(FormatError::ResourceTooLarge) | Err(FormatError::NotFound) => return Ok(None),
        Err(err) => return Err(err),
    };
    if kind == ResourceKind::Image {
        if media_type == "image/svg+xml" {
            if !svg::is_safe_svg(&bytes) {
                return Ok(None);
            }
        } else if !image_magic_ok(&bytes, &media_type) {
            return Ok(None);
        }
    }
    let obfuscation = if kind == ResourceKind::Font {
        source.obfuscated_fonts.get(archive_path).copied()
    } else {
        None
    };
    let payload = if let Some(algorithm) = obfuscation {
        if !deobfuscate_font(&mut bytes, algorithm, source.info.identifier.as_deref()) {
            return Ok(None);
        }
        ResourcePayload::Inline(bytes)
    } else {
        ResourcePayload::Archive { path: archive_path.to_string(), kind }
    };
    let dir = match kind {
        ResourceKind::Image => "images",
        ResourceKind::Font => "fonts",
        _ => return Ok(None),
    };
    let output_path = out.alloc_name(dir, archive_path, &media_type);
    out.resources.push(SavedResource {
        path: output_path.clone(),
        media_type,
        payload,
    });
    out.resource_index.insert(key, output_path.clone());
    Ok(Some(output_path))
}

pub(super) fn deobfuscate_font(
    bytes: &mut [u8],
    algorithm: FontObfuscation,
    identifier: Option<&str>,
) -> bool {
    let Some(identifier) = identifier.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    match algorithm {
        FontObfuscation::Idpf => {
            let compact: String = identifier
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
            let key = sha1(compact.as_bytes());
            let count = bytes.len().min(1040);
            for i in 0..count {
                bytes[i] ^= key[i % key.len()];
            }
            true
        }
        FontObfuscation::Adobe => {
            let raw = identifier
                .strip_prefix("urn:uuid:")
                .or_else(|| identifier.strip_prefix("URN:UUID:"))
                .unwrap_or(identifier);
            let compact: String = raw
                .chars()
                .filter(|c| !c.is_whitespace() && *c != '-')
                .collect();
            if compact.len() != 32 || !compact.bytes().all(|b| b.is_ascii_hexdigit()) {
                return false;
            }
            let mut key = [0u8; 16];
            for (idx, slot) in key.iter_mut().enumerate() {
                let pair = &compact[idx * 2..idx * 2 + 2];
                let Ok(byte) = u8::from_str_radix(pair, 16) else {
                    return false;
                };
                *slot = byte;
            }
            let count = bytes.len().min(1024);
            for i in 0..count {
                bytes[i] ^= key[i % key.len()];
            }
            true
        }
    }
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x67452301;
    let mut h1: u32 = 0xEFCDAB89;
    let mut h2: u32 = 0x98BADCFE;
    let mut h3: u32 = 0x10325476;
    let mut h4: u32 = 0xC3D2E1F0;
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            *word = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for i in 0..80 {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(w[i]);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, word) in [h0, h1, h2, h3, h4].iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn process_stylesheet(
    source: &mut EpubSource,
    limits: &Limits,
    out: &mut OutputState,
    archive_path: &str,
    strict_css: bool,
) -> Result<Option<String>, FormatError> {
    if let Some(cached) = out.css_names.get(archive_path) {
        return Ok(cached.clone());
    }
    let media_type = match source.manifest.get(archive_path) {
        Some(item) => item.media_type.clone(),
        None => return Ok(None),
    };
    if media_type != "text/css" || !source.archive.has_entry(archive_path) {
        return Ok(None);
    }
    let bytes = match source.archive.read_capped(archive_path, limits.css_sheet_bytes_max) {
        Ok(bytes) => bytes,
        Err(FormatError::ResourceTooLarge) | Err(FormatError::NotFound) => return Ok(None),
        Err(err) => return Err(err),
    };
    let text = String::from_utf8_lossy(&bytes);
    let cleaned = sanitize_css(&text, archive_path, source, limits, out, strict_css)?;
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || !trimmed.contains('{') {
        out.css_names.insert(archive_path.to_string(), None);
        return Ok(None);
    }
    if out.css_total_bytes.saturating_add(trimmed.len()) > limits.css_total_bytes_max {
        out.css_names.insert(archive_path.to_string(), None);
        return Ok(None);
    }
    let output_path = out.alloc_name("styles", archive_path, "text/css");
    out.resources.push(SavedResource {
        path: output_path.clone(),
        media_type: "text/css".to_string(),
        payload: ResourcePayload::Inline(trimmed.as_bytes().to_vec()),
    });
    out.css_total_bytes += trimmed.len();
    out.css_names.insert(archive_path.to_string(), Some(output_path.clone()));
    Ok(Some(output_path))
}

// ---------------------------------------------------------------------------
// OPF metadata extraction
// ---------------------------------------------------------------------------

#[derive(Default)]
struct OpfExtras {
    metadata: Vec<MetaEntry>,
    creators: Vec<EntityMeta>,
    refinements: Vec<GenericRefinement>,
    page_progression_direction: Option<String>,
    collections: Vec<CollectionMeta>,
}

#[derive(Default, Clone)]
struct MetaEntry {
    tag: String,
    value: String,
    original_id: Option<String>,
}

#[derive(Default, Clone)]
struct EntityMeta {
    value: String,
    original_id: Option<String>,
}

#[derive(Clone)]
struct GenericRefinement {
    target_id: String,
    property: String,
    scheme: Option<String>,
    value: String,
}

#[derive(Default, Clone)]
struct CollectionMeta {
    name: String,
    collection_type: Option<String>,
    group_position: Option<String>,
    source_id: Option<String>,
}

fn read_opf_path(source: &mut EpubSource, limits: &Limits) -> Result<String, FormatError> {
    let bytes = source
        .archive
        .read_capped("META-INF/container.xml", limits.xml_bytes_max)
        .map_err(|_| FormatError::InvalidPackage("missing META-INF/container.xml".into()))?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let doc = parse_xml_doc(&text)
        .map_err(|e| FormatError::InvalidPackage(format!("container.xml: {e}")))?;
    let href = doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "rootfile" && n.attribute("full-path").is_some())
        .and_then(|n| n.attribute("full-path"))
        .ok_or_else(|| FormatError::InvalidPackage("no rootfile".into()))?;
    let decoded = percent_decode_str(href)
        .decode_utf8()
        .map_err(|_| FormatError::InvalidPackage("bad OPF path encoding".into()))?;
    resolve_relative("", &decoded).ok_or_else(|| FormatError::InvalidPackage("unsafe OPF path".into()))
}

fn collect_opf_extras(
    source: &mut EpubSource,
    limits: &Limits,
    extras: &mut OpfExtras,
) -> Result<Option<String>, FormatError> {
    let opf_path = read_opf_path(source, limits)?;
    let bytes = source.archive.read_capped(&opf_path, limits.xml_bytes_max)?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let doc = parse_xml_doc(&text)
        .map_err(|e| FormatError::InvalidPackage(format!("OPF: {e}")))?;

    // Cover image: EPUB3 manifest property first, EPUB2 `<meta name="cover">` fallback.
    let mut cover_path: Option<String> = source
        .manifest_order
        .iter()
        .find(|path| {
            source
                .manifest
                .get(*path)
                .map(|item| item.properties.split_whitespace().any(|p| p == "cover-image"))
                .unwrap_or(false)
        })
        .cloned();
    if cover_path.is_none() {
        let cover_id = doc
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == "meta")
            .find(|n| n.attribute("name").map(|v| v.eq_ignore_ascii_case("cover")).unwrap_or(false))
            .and_then(|n| n.attribute("content"))
            .map(|s| s.to_string());
        if let Some(id) = cover_id {
            cover_path = source
                .manifest_order
                .iter()
                .find(|path| source.manifest.get(*path).map(|item| item.id == id).unwrap_or(false))
                .cloned();
        }
    }

    if let Some(spine) = doc.descendants().find(|n| n.is_element() && n.tag_name().name() == "spine") {
        if let Some(dir) = spine.attribute("page-progression-direction") {
            let dir_lower = dir.trim().to_ascii_lowercase();
            if dir_lower == "ltr" || dir_lower == "rtl" {
                extras.page_progression_direction = Some(dir_lower);
            }
        }
    }

    const EXTRA_TAGS: &[&str] = &[
        "publisher", "description", "subject", "rights", "date", "contributor", "type",
        "format", "source", "relation", "coverage",
    ];
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut pending_refines: Vec<(Option<String>, String, String)> = Vec::new();
    let mut calibre_series: Option<String> = None;
    let mut calibre_series_index: Option<String> = None;
    if let Some(metadata) = doc.descendants().find(|n| n.is_element() && n.tag_name().name() == "metadata") {
        for node in metadata.children().filter(|n| n.is_element()) {
            let tag = node.tag_name().name().to_ascii_lowercase();
            if tag == "meta" {
                if let Some(name) = node.attribute("name") {
                    let raw = node.attribute("content").unwrap_or(node.text().unwrap_or(""));
                    let value = collapse_ws(&clean_xml_chars(raw));
                    if value.is_empty() {
                        continue;
                    }
                    if name.eq_ignore_ascii_case("calibre:series") {
                        if calibre_series.is_none() {
                            calibre_series = Some(truncate_chars(&value, 1024));
                        }
                    } else if name.eq_ignore_ascii_case("calibre:series_index") {
                        if calibre_series_index.is_none() {
                            if let Some(pos) = clean_position(&value) {
                                calibre_series_index = Some(pos);
                            }
                        }
                    }
                    continue;
                }
                let prop = node
                    .attribute("property")
                    .map(str::trim)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let value = collapse_ws(&clean_xml_chars(node.text().unwrap_or("")));
                if value.is_empty() || prop.is_empty() {
                    continue;
                }
                match prop.as_str() {
                    "belongs-to-collection" => {
                        if extras.collections.len() < 8 {
                            extras.collections.push(CollectionMeta {
                                name: truncate_chars(&value, 1024),
                                collection_type: None,
                                group_position: None,
                                source_id: node.attribute("id").and_then(clean_opf_id),
                            });
                        }
                    }
                    "collection-type" | "group-position" => {
                        let target = node
                            .attribute("refines")
                            .and_then(clean_opf_id);
                        let cleaned = if prop == "collection-type" {
                            clean_collection_type(&value)
                        } else {
                            clean_position(&value)
                        };
                        if let Some(cleaned) = cleaned {
                            pending_refines.push((target, prop.clone(), cleaned));
                        }
                    }
                    _ => {
                        if extras.refinements.len() < 128 {
                            if let (Some(target), Some(cleaned_prop)) = (
                                node.attribute("refines").and_then(clean_opf_id),
                                clean_refinement_property(&prop),
                            ) {
                                let scheme = node.attribute("scheme").and_then(clean_refinement_scheme);
                                let value = truncate_chars(&value, 1024);
                                if !value.is_empty() {
                                    extras.refinements.push(GenericRefinement {
                                        target_id: target,
                                        property: cleaned_prop,
                                        scheme,
                                        value,
                                    });
                                }
                            }
                        }
                    }
                }
                continue;
            }
            if tag == "creator" {
                let raw = node.text().unwrap_or("").trim();
                if !raw.is_empty() && extras.creators.len() < 32 {
                    extras.creators.push(EntityMeta {
                        value: truncate_chars(raw, 512),
                        original_id: node.attribute("id").and_then(clean_opf_id),
                    });
                }
                continue;
            }
            if !EXTRA_TAGS.contains(&tag.as_str()) {
                continue;
            }
            let value = collapse_ws(&clean_xml_chars(node.text().unwrap_or("")));
            if value.is_empty() {
                continue;
            }
            let value = truncate_chars(&value, 1024);
            if extras.metadata.len() >= 64 {
                continue;
            }
            let key = (tag.clone(), value.clone());
            if seen.insert(key) {
                extras.metadata.push(MetaEntry {
                    tag,
                    value,
                    original_id: node.attribute("id").and_then(clean_opf_id),
                });
            }
        }
    }
    for (target, prop, value) in pending_refines {
        let matched = match &target {
            Some(target_id) => extras
                .collections
                .iter_mut()
                .find(|c| c.source_id.as_deref() == Some(target_id.as_str())),
            None if extras.collections.len() == 1 => extras.collections.first_mut(),
            None => None,
        };
        if let Some(collection) = matched {
            if prop == "collection-type" {
                if collection.collection_type.is_none() {
                    collection.collection_type = Some(value);
                }
            } else if collection.group_position.is_none() {
                collection.group_position = Some(value);
            }
        }
    }
    if extras.collections.is_empty() {
        if let Some(name) = calibre_series {
            if !name.is_empty() {
                extras.collections.push(CollectionMeta {
                    name,
                    collection_type: Some("series".to_string()),
                    group_position: calibre_series_index,
                    source_id: None,
                });
            }
        }
    }
    Ok(cover_path)
}

fn clean_opf_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    let cleaned = clean_xml_chars(trimmed);
    let cleaned = cleaned.trim();
    if cleaned.is_empty()
        || cleaned.len() > 128
        || cleaned.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        None
    } else {
        Some(cleaned.to_string())
    }
}

fn clean_refinement_property(raw: &str) -> Option<String> {
    let cleaned = collapse_ws(&clean_xml_chars(raw)).to_ascii_lowercase();
    if cleaned.is_empty()
        || cleaned.len() > 64
        || !cleaned
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
    {
        None
    } else {
        Some(cleaned)
    }
}

fn clean_refinement_scheme(raw: &str) -> Option<String> {
    let cleaned = collapse_ws(&clean_xml_chars(raw));
    if cleaned.is_empty()
        || cleaned.len() > 64
        || !cleaned
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.' | '/'))
    {
        None
    } else {
        Some(cleaned)
    }
}

fn clean_collection_type(raw: &str) -> Option<String> {
    let collapsed = collapse_ws(&clean_xml_chars(raw));
    let lower = collapsed.to_ascii_lowercase();
    if lower.is_empty()
        || lower.len() > 32
        || !lower
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        None
    } else {
        Some(lower)
    }
}

fn clean_position(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 32
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+'))
    {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn build_opf(
    info: &PublicationInfo,
    extras: &OpfExtras,
    chapters: &[(String, String)],
    resources: &[SavedResource],
    cover_output: Option<&str>,
    include_ncx: bool,
) -> String {
    let mut xml = String::new();
    let lang = info
        .language
        .as_deref()
        .and_then(valid_lang)
        .unwrap_or_else(|| "und".to_string());
    xml.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    xml.push_str(&format!(
        "<package xmlns=\"http://www.idpf.org/2007/opf\" version=\"3.0\" unique-identifier=\"pub-id\" xml:lang=\"{}\">\n",
        escape_attr(&lang)
    ));
    xml.push_str("  <metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\n");
    let identifier = info
        .identifier
        .as_deref()
        .map(|s| collapse_ws(&clean_xml_chars(s)))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| generated_identifier(info));
    xml.push_str(&format!("    <dc:identifier id=\"pub-id\">{}</dc:identifier>\n", escape_text(&identifier)));
    xml.push_str(&format!("    <dc:title>{}</dc:title>\n", escape_text(&clean_xml_chars(&info.title))));
    xml.push_str(&format!("    <dc:language>{}</dc:language>\n", escape_text(&lang)));

    let emitted_authors: Vec<String> = info
        .authors
        .iter()
        .map(|a| clean_xml_chars(a).trim().to_string())
        .filter(|a| !a.is_empty())
        .collect();
    let mut id_map: HashMap<String, String> = HashMap::new();
    for (idx, collection) in extras.collections.iter().enumerate() {
        if let Some(orig) = &collection.source_id {
            id_map
                .entry(orig.clone())
                .or_insert_with(|| format!("collection-{}", idx + 1));
        }
    }
    let mut meta_ids: Vec<Option<String>> = vec![None; extras.metadata.len()];
    for (idx, entry) in extras.metadata.iter().enumerate() {
        if let Some(orig) = &entry.original_id {
            let out_id = format!("meta-{}", idx + 1);
            id_map.entry(orig.clone()).or_insert_with(|| out_id.clone());
            meta_ids[idx] = Some(out_id);
        }
    }
    let mut creator_ids: Vec<Option<String>> = vec![None; emitted_authors.len()];
    let mut used_creators = vec![false; extras.creators.len()];
    for (aidx, author) in emitted_authors.iter().enumerate() {
        if let Some(pos) = extras.creators.iter().enumerate().position(|(i, meta)| {
            !used_creators[i] && clean_xml_chars(&meta.value).trim() == author.as_str()
        }) {
            used_creators[pos] = true;
            if let Some(orig) = &extras.creators[pos].original_id {
                let out_id = format!("creator-{}", aidx + 1);
                id_map.entry(orig.clone()).or_insert_with(|| out_id.clone());
                creator_ids[aidx] = Some(out_id);
            }
        }
    }

    for (aidx, author) in emitted_authors.iter().enumerate() {
        if let Some(id) = &creator_ids[aidx] {
            xml.push_str(&format!(
                "    <dc:creator id=\"{}\">{}</dc:creator>\n",
                escape_attr(id),
                escape_text(author)
            ));
        } else {
            xml.push_str(&format!("    <dc:creator>{}</dc:creator>\n", escape_text(author)));
        }
    }
    for (idx, entry) in extras.metadata.iter().enumerate() {
        let tag = &entry.tag;
        let value = &entry.value;
        if let Some(id) = &meta_ids[idx] {
            xml.push_str(&format!(
                "    <dc:{tag} id=\"{}\">{}</dc:{tag}>\n",
                escape_attr(id),
                escape_text(value)
            ));
        } else {
            xml.push_str(&format!("    <dc:{tag}>{}</dc:{tag}>\n", escape_text(value)));
        }
    }
    for (idx, collection) in extras.collections.iter().enumerate() {
        let id = format!("collection-{}", idx + 1);
        xml.push_str(&format!(
            "    <meta property=\"belongs-to-collection\" id=\"{}\">{}</meta>\n",
            id,
            escape_text(&collection.name)
        ));
        if let Some(kind) = &collection.collection_type {
            xml.push_str(&format!(
                "    <meta refines=\"#{}\" property=\"collection-type\">{}</meta>\n",
                id,
                escape_text(kind)
            ));
        }
        if let Some(pos) = &collection.group_position {
            xml.push_str(&format!(
                "    <meta refines=\"#{}\" property=\"group-position\">{}</meta>\n",
                id,
                escape_text(pos)
            ));
        }
    }
    let mut emitted_refinements: HashSet<(String, String, Option<String>, String)> = HashSet::new();
    for refinement in &extras.refinements {
        let Some(mapped) = id_map.get(&refinement.target_id) else {
            continue;
        };
        let key = (
            mapped.clone(),
            refinement.property.clone(),
            refinement.scheme.clone(),
            refinement.value.clone(),
        );
        if !emitted_refinements.insert(key) {
            continue;
        }
        let scheme_attr = refinement
            .scheme
            .as_deref()
            .map(|s| format!(" scheme=\"{}\"", escape_attr(s)))
            .unwrap_or_default();
        xml.push_str(&format!(
            "    <meta refines=\"#{}\" property=\"{}\"{}>{}</meta>\n",
            escape_attr(mapped),
            escape_attr(&refinement.property),
            scheme_attr,
            escape_text(&refinement.value)
        ));
    }
    xml.push_str(&format!(
        "    <meta property=\"dcterms:modified\">{}</meta>\n",
        utc_timestamp_now()
    ));
    xml.push_str("  </metadata>\n");
    xml.push_str("  <manifest>\n");
    xml.push_str("    <item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/>\n");
    if include_ncx {
        xml.push_str("    <item id=\"ncx\" href=\"toc.ncx\" media-type=\"application/x-dtbncx+xml\"/>\n");
    }
    for (idx, (path, _)) in chapters.iter().enumerate() {
        xml.push_str(&format!(
            "    <item id=\"chapter-{}\" href=\"{}\" media-type=\"application/xhtml+xml\"/>\n",
            idx + 1,
            escape_attr(path)
        ));
    }
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for res in resources {
        let prefix = if res.path.starts_with("styles/") {
            "style"
        } else if res.path.starts_with("images/") {
            "img"
        } else if res.path.starts_with("fonts/") {
            "font"
        } else {
            "res"
        };
        let n = counts.entry(prefix).or_insert(0);
        *n += 1;
        let is_cover = cover_output.map(|c| c == res.path).unwrap_or(false);
        if is_cover {
            xml.push_str(&format!(
                "    <item id=\"{}-{}\" href=\"{}\" media-type=\"{}\" properties=\"cover-image\"/>\n",
                prefix,
                *n,
                escape_attr(&res.path),
                escape_attr(&res.media_type)
            ));
        } else {
            xml.push_str(&format!(
                "    <item id=\"{}-{}\" href=\"{}\" media-type=\"{}\"/>\n",
                prefix,
                *n,
                escape_attr(&res.path),
                escape_attr(&res.media_type)
            ));
        }
    }
    xml.push_str("  </manifest>\n");
    let toc_attr = if include_ncx { " toc=\"ncx\"" } else { "" };
    if let Some(dir) = &extras.page_progression_direction {
        xml.push_str(&format!("  <spine page-progression-direction=\"{}\"{}>\n", escape_attr(dir), toc_attr));
    } else {
        xml.push_str(&format!("  <spine{}>\n", toc_attr));
    }
    for idx in 0..chapters.len() {
        xml.push_str(&format!("    <itemref idref=\"chapter-{}\"/>\n", idx + 1));
    }
    xml.push_str("  </spine>\n");
    xml.push_str("</package>\n");
    xml
}

fn generated_identifier(info: &PublicationInfo) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in info
        .title
        .bytes()
        .chain(info.authors.join("|").bytes())
        .chain(info.language.as_deref().unwrap_or("").bytes())
    {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    // Format a deterministic, syntactically valid RFC 4122 UUID (version 5 style).
    let hex = format!("{hash:016x}");
    let variant = ((hash >> 48) as u16 & 0x3fff) | 0x8000;
    let node = (hash ^ 0x9e37_79b9_7f4a_7c15) & 0xffff_ffff_ffff;
    format!(
        "urn:uuid:{}-{}-5{:03x}-{:04x}-{:012x}",
        &hex[0..8],
        &hex[8..12],
        (hash >> 12) & 0x0fff,
        variant,
        node
    )
}

fn utc_timestamp_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn valid_lang(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }
    if !trimmed.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return None;
    }
    Some(trimmed.to_string())
}

// ---------------------------------------------------------------------------
// Navigation document
// ---------------------------------------------------------------------------

fn nav_labels(language: &str) -> (&'static str, &'static str, &'static str, &'static str) {
    let lower = language.to_ascii_lowercase();
    if lower.starts_with("zh") {
        ("目录", "导航", "正文", "章节")
    } else if lower.starts_with("ja") {
        ("目次", "ナビゲーション", "本文", "章")
    } else if lower.starts_with("ko") {
        ("목차", "안내", "본문", "장")
    } else {
        ("Contents", "Navigation", "Body", "Chapter")
    }
}

fn build_nav(
    info: &PublicationInfo,
    chapters: &[(String, String)],
    sections_map: &HashMap<String, String>,
    target_ids: &HashMap<String, HashSet<String>>,
    reading_start: SectionId,
) -> String {
    let _ = sections_map;
    let lang = info.language.as_deref().and_then(valid_lang).unwrap_or_else(|| "und".to_string());
    let (contents_label, nav_label, body_label, chapter_label) = nav_labels(&lang);
    let mut xml = String::new();
    xml.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    xml.push_str("<!DOCTYPE html>\n");
    xml.push_str(&format!(
        "<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" xml:lang=\"{}\" lang=\"{}\">\n",
        escape_attr(&lang),
        escape_attr(&lang)
    ));
    xml.push_str(&format!(
        "  <head>\n    <meta charset=\"utf-8\"/>\n    <title>{}</title>\n  </head>\n  <body>\n",
        escape_text(contents_label)
    ));
    xml.push_str(&format!(
        "    <nav epub:type=\"toc\" id=\"toc\">\n      <h1>{}</h1>\n      <ol>\n",
        escape_text(contents_label)
    ));

    // Build a list of (level, title, href) from the TOC, or synthesize one entry
    // per chapter when the source had no usable TOC.
    let mut entries: Vec<(usize, String, String)> = Vec::new();
    for item in &info.toc {
        let idx = item.section.0 as usize;
        if idx >= chapters.len() {
            continue;
        }
        let filename = &chapters[idx].0;
        let mut href = filename.clone();
        if let Some(raw_frag) = item.fragment.as_deref() {
            let lookup = raw_frag.trim();
            let exists = target_ids
                .get(filename)
                .map(|ids| ids.contains(lookup))
                .unwrap_or(false);
            if exists {
                if let Some(frag) = sanitize_fragment(Some(raw_frag)) {
                    href.push('#');
                    href.push_str(&frag);
                }
            }
        }
        let title = if item.title.trim().is_empty() {
            format!("{} {}", chapter_label, idx + 1)
        } else {
            item.title.trim().to_string()
        };
        entries.push((item.depth as usize, title, href));
    }
    if entries.is_empty() {
        for (idx, (path, title)) in chapters.iter().enumerate() {
            let title = if title.trim().is_empty() {
                format!("{} {}", chapter_label, idx + 1)
            } else {
                title.trim().to_string()
            };
            entries.push((0, title, path.clone()));
        }
    }

    // Normalize levels so they increase by at most one per item.
    let mut normalized: Vec<(usize, &str, &str)> = Vec::new();
    let mut prev_level: usize = 0;
    for (i, (level, title, href)) in entries.iter().enumerate() {
        let mut level = *level;
        if i == 0 {
            level = 0;
        } else if level > prev_level + 1 {
            level = prev_level + 1;
        }
        normalized.push((level, title.as_str(), href.as_str()));
        prev_level = level;
    }

    let mut cur_level: Option<usize> = None;
    for (idx, (level, title, href)) in normalized.iter().enumerate() {
        let level = *level;
        let title_esc = escape_text(title);
        let href_esc = escape_attr(href);
        match cur_level {
            None => {
                xml.push_str(&format!("        <li><a href=\"{href_esc}\">{title_esc}</a>"));
                cur_level = Some(level);
            }
            Some(cur) if level > cur => {
                // Normalization guarantees level == cur + 1.
                xml.push_str(&format!("\n        <ol>\n        <li><a href=\"{href_esc}\">{title_esc}</a>"));
                cur_level = Some(level);
            }
            Some(cur) if level == cur => {
                xml.push_str(&format!("</li>\n        <li><a href=\"{href_esc}\">{title_esc}</a>"));
            }
            Some(cur) => {
                for _ in level..cur {
                    xml.push_str("</li>\n        </ol>");
                }
                xml.push_str(&format!("</li>\n        <li><a href=\"{href_esc}\">{title_esc}</a>"));
                cur_level = Some(level);
            }
        }
        let _ = idx;
    }
    if let Some(cur) = cur_level {
        for _ in 0..=cur {
            xml.push_str("</li>\n      </ol>");
        }
    } else {
        xml.push_str("      </ol>");
    }
    xml.push_str("\n    </nav>\n");

    // Landmarks replace the deprecated EPUB2 guide.
    let start_idx = {
        let idx = reading_start.0 as usize;
        if idx < chapters.len() { idx } else { 0 }
    };
    let start_href = chapters.get(start_idx).map(|(p, _)| p.clone()).unwrap_or_else(|| "text/chapter-001.xhtml".to_string());
    xml.push_str(&format!(
        "    <nav epub:type=\"landmarks\" id=\"landmarks\">\n      <h2>{}</h2>\n      <ol>\n",
        escape_text(nav_label)
    ));
    xml.push_str(&format!(
        "        <li><a epub:type=\"toc\" href=\"nav.xhtml#toc\">{}</a></li>\n",
        escape_text(contents_label)
    ));
    xml.push_str(&format!(
        "        <li><a epub:type=\"bodymatter\" href=\"{}\">{}</a></li>\n",
        escape_attr(&start_href),
        escape_text(body_label)
    ));
    xml.push_str("      </ol>\n    </nav>\n  </body>\n</html>\n");
    xml
}

fn build_ncx(
    info: &PublicationInfo,
    chapters: &[(String, String)],
    _reading_start: SectionId,
) -> String {
    let lang = info.language.as_deref().and_then(valid_lang).unwrap_or_else(|| "und".to_string());
    let uid = info
        .identifier
        .as_deref()
        .map(|s| collapse_ws(&clean_xml_chars(s)))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| generated_identifier(info));
    let (contents_label, _, _, chapter_label) = nav_labels(&lang);
    let mut xml = String::new();
    xml.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    xml.push_str("<ncx xmlns=\"http://www.daisy.org/z3986/2005/ncx/\" version=\"2005-1\" xml:lang=\"");
    xml.push_str(&escape_attr(&lang));
    xml.push_str("\">\n");
    xml.push_str("  <head>\n");
    xml.push_str(&format!("    <meta name=\"dtb:uid\" content=\"{}\"/>\n", escape_attr(&uid)));
    xml.push_str("    <meta name=\"dtb:depth\" content=\"1\"/>\n");
    xml.push_str("    <meta name=\"dtb:totalPageCount\" content=\"0\"/>\n");
    xml.push_str("    <meta name=\"dtb:maxPageNumber\" content=\"0\"/>\n");
    xml.push_str("  </head>\n");
    xml.push_str(&format!("  <docTitle><text>{}</text></docTitle>\n", escape_text(contents_label)));
    xml.push_str("  <navMap>\n");
    for (idx, (path, title)) in chapters.iter().enumerate() {
        let label = if title.trim().is_empty() {
            format!("{} {}", chapter_label, idx + 1)
        } else {
            title.trim().to_string()
        };
        xml.push_str(&format!(
            "    <navPoint id=\"navpoint-{}\" playOrder=\"{}\">\n      <navLabel><text>{}</text></navLabel>\n      <content src=\"{}\"/>\n    </navPoint>\n",
            idx + 1,
            idx + 1,
            escape_text(&label),
            escape_attr(path)
        ));
    }
    xml.push_str("  </navMap>\n</ncx>\n");
    xml
}

fn sanitize_fragment(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() || raw.len() > 256 {
        return None;
    }
    if raw.chars().any(|c| c.is_control()) {
        return None;
    }
    let mut out = String::new();
    for b in raw.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_' | b'.' | b'~') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// XHTML chapter cleaning
// ---------------------------------------------------------------------------

struct ChapterCtx<'a> {
    source: &'a mut EpubSource,
    limits: &'a Limits,
    out: &'a mut OutputState,
    section_path: &'a str,
    sections_map: &'a HashMap<String, String>,
    target_ids: &'a HashMap<String, HashSet<String>>,
    allowed: &'a HashSet<&'static str>,
    options: &'a EpubCleanOptions,
    seen_ids: HashSet<String>,
}

fn clean_chapter(
    source: &mut EpubSource,
    limits: &Limits,
    out: &mut OutputState,
    allowed: &HashSet<&'static str>,
    options: &EpubCleanOptions,
    _idx: usize,
    section_path: &str,
    sections_map: &HashMap<String, String>,
    target_ids: &HashMap<String, HashSet<String>>,
) -> Result<(String, String), FormatError> {
    let bytes = source.archive.read_capped(section_path, limits.xhtml_bytes_max)?;
    let raw = decode_html_bytes(&bytes);
    let mut cleaned = preprocess_xhtml(&raw);
    let mut strict_err = None;
    if let Err(err) = parse_xml_doc(&cleaned) {
        strict_err = Some(err);
        // EPUB3 content documents are HTML5, not necessarily well-formed XML.
        // Fall back to a tolerant HTML5 parse+allowlist pass, then reuse the
        // same structural/semantic serializer below.
        let fallback = tolerant_html5_to_xhtml(&raw, allowed);
        cleaned = preprocess_xhtml(&fallback);
    }
    let doc = parse_xml_doc(&cleaned).map_err(|err| {
        FormatError::InvalidDocument(format!(
            "{section_path}: {}",
            strict_err.unwrap_or(err).to_string()
        ))
    })?;

    let root = doc.root_element();
    if !root.tag_name().name().eq_ignore_ascii_case("html") {
        return Err(FormatError::InvalidDocument(format!("{section_path}: root is not html")));
    }

    let lang = attr_ci(root, "lang")
        .and_then(|v| valid_lang(&v))
        .or_else(|| source.info.language.as_deref().and_then(valid_lang));
    let dir = attr_ci(root, "dir").and_then(|v| valid_dir(&v));

    let head = root
        .children()
        .find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("head"));
    let body = root
        .children()
        .find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("body"));

    // --- title ---
    let mut title = head
        .and_then(|h| {
            h.descendants()
                .find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("title"))
        })
        .map(|n| collapse_ws(&clean_xml_chars(&descendant_text(n))))
        .unwrap_or_default();
    if title.is_empty() {
        if let Some(b) = body {
            title = b
                .descendants()
                .find(|n| {
                    n.is_element()
                        && matches!(
                            n.tag_name().name().to_ascii_lowercase().as_str(),
                            "h1" | "h2" | "h3" | "h4"
                        )
                })
                .map(|n| truncate_chars(&collapse_ws(&clean_xml_chars(&descendant_text(n))), 200))
                .unwrap_or_default();
        }
    }
    if title.is_empty() {
        title = truncate_chars(&clean_xml_chars(&source.info.title), 200);
    }
    title = truncate_chars(&title, 200);

    // --- head stylesheets and styles ---
    let mut style_links: Vec<String> = Vec::new();
    let mut seen_links: HashSet<String> = HashSet::new();
    let mut inline_styles: Vec<String> = Vec::new();
    if let Some(h) = head {
        for link in h.descendants().filter(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("link")) {
            let rel = attr_ci(link, "rel").unwrap_or_default().to_ascii_lowercase();
            if !rel.split_whitespace().any(|r| r == "stylesheet") || rel.split_whitespace().any(|r| r == "alternate") {
                continue;
            }
            let Some(href) = attr_ci(link, "href") else { continue; };
            let Some(resolved) = resolve_local_path(section_path, &href) else { continue; };
            if let Some(css_path) = process_stylesheet(source, limits, out, &resolved, options.sanitize_css)? {
                if seen_links.insert(css_path.clone()) {
                    style_links.push(css_path);
                }
            }
        }
        if !options.strip_inline_styles {
            for style_node in h.descendants().filter(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("style")) {
                let css_text = descendant_text(style_node);
                let cleaned_css = sanitize_css(&css_text, section_path, source, limits, out, options.sanitize_css)?;
                let trimmed = cleaned_css.trim();
                if !trimmed.is_empty() && trimmed.contains('{') {
                    if out.css_total_bytes.saturating_add(trimmed.len()) <= limits.css_total_bytes_max {
                        out.css_total_bytes += trimmed.len();
                        inline_styles.push(trimmed.to_string());
                    }
                }
            }
        }
    }

    // --- body ---
    let mut body_html = String::new();
    {
        let mut ctx = ChapterCtx {
            source,
            limits,
            out,
            section_path,
            sections_map,
            target_ids,
            allowed,
            options,
            seen_ids: HashSet::new(),
        };
        if let Some(b) = body {
            ctx.serialize_children(b, &mut body_html, 0)?;
        } else {
            for child in root.children() {
                if child.is_element() && child.tag_name().name().eq_ignore_ascii_case("head") {
                    continue;
                }
                ctx.serialize_node(child, &mut body_html, 0)?;
            }
        }
    }
    let body_html = uly_core::mathml::normalize_mathml_tables(&body_html);

    let mut xml = String::new();
    xml.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    xml.push_str("<!DOCTYPE html>\n");
    xml.push_str("<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\"");
    if let Some(lang) = &lang {
        xml.push_str(&format!(" xml:lang=\"{}\" lang=\"{}\"", escape_attr(lang), escape_attr(lang)));
    }
    if let Some(dir) = &dir {
        xml.push_str(&format!(" dir=\"{}\"", escape_attr(dir)));
    }
    xml.push_str(">\n<head>\n<meta charset=\"utf-8\"/>\n");
    xml.push_str(&format!("<title>{}</title>\n", escape_text(&title)));
    for css_path in &style_links {
        xml.push_str(&format!(
            "<link rel=\"stylesheet\" type=\"text/css\" href=\"../{}\"/>\n",
            escape_attr(css_path)
        ));
    }
    for css in &inline_styles {
        xml.push_str("<style type=\"text/css\">");
        xml.push_str(&escape_text(css));
        xml.push_str("</style>\n");
    }
    xml.push_str("</head>\n<body>\n");
    xml.push_str(body_html.trim());
    xml.push_str("\n</body>\n</html>\n");
    Ok((xml, title))
}

fn valid_id_value(raw: &str) -> Option<&str> {
    let v = raw.trim();
    if !v.is_empty()
        && v.len() <= 256
        && !v.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        Some(v)
    } else {
        None
    }
}

fn collect_target_ids(
    source: &mut EpubSource,
    limits: &Limits,
    sections_map: &HashMap<String, String>,
) -> HashMap<String, HashSet<String>> {
    let mut map: HashMap<String, HashSet<String>> = HashMap::new();
    let allowed = allowed_tags();
    let paths: Vec<String> = source
        .sections
        .iter()
        .map(|section| section.archive_path.clone())
        .collect();
    for path in paths {
        let out_name = sections_map.get(&path).cloned().unwrap_or_default();
        let ids = match source.archive.read_capped(&path, limits.xhtml_bytes_max) {
            Ok(bytes) => scan_html_ids(&decode_html_bytes(&bytes), &allowed),
            Err(_) => HashSet::new(),
        };
        map.insert(format!("text/{out_name}"), ids);
    }
    map
}

fn scan_html_ids(html: &str, allowed: &HashSet<&'static str>) -> HashSet<String> {
    let mut ids = HashSet::new();
    let bytes = html.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_alphabetic() {
            let name_start = i + 1;
            let mut j = name_start;
            while j < bytes.len()
                && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'-' | b'_' | b':'))
            {
                j += 1;
            }
            let tag = html[name_start..j].to_ascii_lowercase();
            if let Some(gt) = find_html_tag_end(html, j) {
                if allowed.contains(tag.as_str()) && !is_dropped_element(&tag) {
                    let attrs = parse_html_attrs(&html[j..gt]);
                    if let Some(id) = attrs.get("id").and_then(|v| valid_id_value(v)) {
                        ids.insert(id.to_string());
                    }
                    if tag == "a" {
                        if let Some(name) = attrs.get("name").and_then(|v| valid_id_value(v)) {
                            ids.insert(name.to_string());
                        }
                    }
                }
                i = gt + 1;
                continue;
            }
        }
        let ch = html[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    ids
}

fn descendant_text(node: roxmltree::Node<'_, '_>) -> String {
    let mut out = String::new();
    for t in node.descendants().filter(|n| n.is_text()) {
        if let Some(text) = t.text() {
            out.push_str(text);
        }
    }
    out
}

fn attr_ci(node: roxmltree::Node<'_, '_>, name: &str) -> Option<String> {
    for attr in node.attributes() {
        let attr_name = attr.name();
        if attr_name.eq_ignore_ascii_case(name) {
            return Some(attr.value().to_string());
        }
        // Handle prefixed attributes loosely (`xml:lang`, `epub:type`).
        if let Some((_, local)) = attr_name.rsplit_once(':') {
            if local.eq_ignore_ascii_case(name) {
                return Some(attr.value().to_string());
            }
        }
    }
    None
}

fn valid_dir(raw: &str) -> Option<String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ltr" => Some("ltr".to_string()),
        "rtl" => Some("rtl".to_string()),
        "auto" => Some("auto".to_string()),
        _ => None,
    }
}

/// True when an image is the only meaningful content of its block container
/// (e.g. `<p><img .../></p>`), so a converted formula should be `display="block"`.
fn is_standalone_math_image(node: roxmltree::Node<'_, '_>) -> bool {
    let Some(parent) = node.parent() else { return false; };
    if !parent.is_element() {
        return false;
    }
    let tag = parent.tag_name().name().to_ascii_lowercase();
    if !matches!(tag.as_str(), "p" | "div" | "td" | "th" | "li" | "blockquote" | "span") {
        return false;
    }
    let mut other_elements = 0usize;
    for child in parent.children() {
        if child.is_element() {
            if child.id() == node.id() {
                continue;
            }
            let sibling = child.tag_name().name().to_ascii_lowercase();
            if matches!(sibling.as_str(), "br" | "wbr") {
                continue;
            }
            other_elements += 1;
            if other_elements > 0 {
                return false;
            }
        } else if child.is_text() && child.text().is_some_and(|t| !t.trim().is_empty()) {
            return false;
        }
    }
    true
}

impl<'a> ChapterCtx<'a> {
    fn serialize_children(&mut self, node: roxmltree::Node<'_, '_>, buf: &mut String, depth: usize) -> Result<(), FormatError> {
        if depth > 256 {
            return Ok(());
        }
        for child in node.children() {
            self.serialize_node(child, buf, depth)?;
        }
        Ok(())
    }

    fn serialize_node(&mut self, node: roxmltree::Node<'_, '_>, buf: &mut String, depth: usize) -> Result<(), FormatError> {
        if depth > 256 {
            return Ok(());
        }
        if node.is_text() {
            if let Some(text) = node.text() {
                buf.push_str(&escape_text(text));
            }
            return Ok(());
        }
        if !node.is_element() {
            return Ok(());
        }
        let tag = node.tag_name().name().to_ascii_lowercase();
        if tag == "svg" {
            return self.serialize_pure_svg_image(node, buf);
        }
        if is_dropped_element(&tag) {
            if !self.options.strip_embedded_media && is_unwrappable_embedded(&tag) {
                // Minimal-repair mode: keep the element's fallback children
                // instead of discarding the whole subtree.
                return self.serialize_children(node, buf, depth + 1);
            }
            return Ok(());
        }
        if tag == "img" {
            return self.serialize_img(node, buf, depth);
        }
        if matches!(tag.as_str(), "br" | "hr" | "wbr") {
            buf.push_str(&format!("<{tag}/>"));
            return Ok(());
        }
        if tag == "a" {
            return self.serialize_anchor(node, buf, depth);
        }
        if tag == "mfenced" {
            return self.serialize_mfenced(node, buf, depth);
        }
        if tag == "maction" {
            if let Some(child) = node.children().find(|c| c.is_element()) {
                return self.serialize_node(child, buf, depth + 1);
            }
            return Ok(());
        }
        if !self.allowed.contains(tag.as_str()) && tag != "wbr" {
            // Unknown/unsupported wrapper: drop the wrapper, keep its children.
            return self.serialize_children(node, buf, depth + 1);
        }
        buf.push('<');
        buf.push_str(&tag);
        if tag == "math" {
            buf.push_str(" xmlns=\"http://www.w3.org/1998/Math/MathML\"");
        }
        self.write_general_attrs(node, &tag, buf);
        buf.push('>');
        if is_mathml_token_tag(&tag) {
            // MathML token elements may only contain text; flatten malformed
            // nested markup while preserving its text content.
            let text = descendant_text(node);
            buf.push_str(&escape_text(&text));
            buf.push_str(&format!("</{tag}>"));
            return Ok(());
        }
        self.serialize_children(node, buf, depth + 1)?;
        buf.push_str(&format!("</{tag}>"));
        Ok(())
    }

    fn serialize_mfenced(
        &mut self,
        node: roxmltree::Node<'_, '_>,
        buf: &mut String,
        depth: usize,
    ) -> Result<(), FormatError> {
        if depth > 256 {
            return Ok(());
        }
        let open = attr_ci(node, "open").unwrap_or_else(|| "(".to_string());
        let close = attr_ci(node, "close").unwrap_or_else(|| ")".to_string());
        let separators: Vec<char> = attr_ci(node, "separators")
            .unwrap_or_else(|| ",".to_string())
            .chars()
            .collect();
        buf.push_str("<mrow>");
        if !open.is_empty() {
            buf.push_str("<mo fence=\"true\" stretchy=\"true\">");
            buf.push_str(&escape_text(&open));
            buf.push_str("</mo>");
        }
        let mut child_count = 0usize;
        for child in node.children() {
            if child.is_element() {
                if child_count > 0 && !separators.is_empty() {
                    let idx = (child_count - 1).min(separators.len() - 1);
                    let sep = separators[idx];
                    if sep == ' ' {
                        buf.push_str("<mspace width=\"0.25em\"/>");
                    } else {
                        buf.push_str("<mo>");
                        buf.push_str(&escape_text(&sep.to_string()));
                        buf.push_str("</mo>");
                    }
                }
                child_count += 1;
            }
            self.serialize_node(child, buf, depth + 1)?;
        }
        if !close.is_empty() {
            buf.push_str("<mo fence=\"true\" stretchy=\"true\">");
            buf.push_str(&escape_text(&close));
            buf.push_str("</mo>");
        }
        buf.push_str("</mrow>");
        Ok(())
    }

    fn write_general_attrs(&mut self, node: roxmltree::Node<'_, '_>, tag: &str, buf: &mut String) {
        let mut wrote_lang = false;
        let mut wrote_dir = false;
        let mut wrote_id = false;
        let mut wrote_class = false;
        let mut wrote_title = false;
        let mut wrote_epub_type = false;
        let mut wrote_role = false;

        // epub:type can be namespaced or prefixed.
        if let Some(v) = epub_type_of(node).and_then(|v| sanitize_epub_type(&v)) {
            buf.push_str(&format!(" epub:type=\"{}\"", escape_attr(&v)));
            wrote_epub_type = true;
        }

        for attr in node.attributes() {
            let name = attr.name();
            let local = name.rsplit_once(':').map(|(_, l)| l).unwrap_or(name);
            let local_lower = local.to_ascii_lowercase();
            let value = attr.value();
            if local.eq_ignore_ascii_case("xmlns") || name.eq_ignore_ascii_case("xmlns") {
                continue;
            }
            // Skip attributes with a namespace other than xml/xlink-ish handling below.
            if let Some(ns) = attr.namespace() {
                if ns == "http://www.idpf.org/2007/ops" && local_lower == "type" {
                    continue;
                }
                if ns != "http://www.w3.org/XML/1998/namespace"
                    && ns != "http://www.w3.org/1999/xlink"
                    && !local_lower.eq_ignore_ascii_case("type")
                {
                    continue;
                }
            }
            match local_lower.as_str() {
                "id" if !wrote_id => {
                    if let Some(v) = valid_id_value(value) {
                        wrote_id = true;
                        if self.seen_ids.insert(v.to_string()) {
                            buf.push_str(&format!(" id=\"{}\"", escape_attr(v)));
                        }
                    }
                }
                "class" if !wrote_class => {
                    let v = collapse_ws(&clean_xml_chars(value));
                    if !v.is_empty() && v.len() <= 512 {
                        buf.push_str(&format!(" class=\"{}\"", escape_attr(&v)));
                        wrote_class = true;
                    }
                }
                "lang" if !wrote_lang => {
                    if let Some(v) = valid_lang(value) {
                        buf.push_str(&format!(" lang=\"{}\"", escape_attr(&v)));
                        wrote_lang = true;
                    }
                }
                "dir" if !wrote_dir => {
                    if let Some(v) = valid_dir(value) {
                        buf.push_str(&format!(" dir=\"{}\"", escape_attr(&v)));
                        wrote_dir = true;
                    }
                }
                "title" if !wrote_title => {
                    let v = collapse_ws(&clean_xml_chars(value));
                    if !v.is_empty() && v.len() <= 512 {
                        buf.push_str(&format!(" title=\"{}\"", escape_attr(&v)));
                        wrote_title = true;
                    }
                }
                "epub:type" if !wrote_epub_type => {
                    if let Some(v) = sanitize_epub_type(value) {
                        buf.push_str(&format!(" epub:type=\"{}\"", escape_attr(&v)));
                        wrote_epub_type = true;
                    }
                }
                "role" if !wrote_role => {
                    let v = collapse_ws(&clean_xml_chars(value));
                    if !v.is_empty()
                        && v.len() <= 128
                        && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == ' ')
                    {
                        buf.push_str(&format!(" role=\"{}\"", escape_attr(&v)));
                        wrote_role = true;
                    }
                }
                "style" if !self.options.strip_inline_styles => {
                    let raw = clean_xml_chars(value);
                    if self.options.sanitize_css {
                        if let Ok(cleaned) = sanitize_declarations(
                            &raw,
                            self.section_path,
                            self.source,
                            self.limits,
                            self.out,
                            true,
                        ) {
                            let cleaned = cleaned.trim().trim_end_matches(';').trim();
                            if !cleaned.is_empty() && cleaned.len() <= 2048 {
                                buf.push_str(&format!(" style=\"{}\"", escape_attr(&cleaned)));
                            }
                        }
                    } else if raw.len() <= 2048
                        && css_tokens_safe(&raw, true)
                        && !raw.to_ascii_lowercase().contains("expression(")
                        && !raw.to_ascii_lowercase().contains("javascript:")
                        && !raw.to_ascii_lowercase().contains("@import")
                    {
                        let cleaned = collapse_ws(&raw);
                        if !cleaned.is_empty() {
                            buf.push_str(&format!(" style=\"{}\"", escape_attr(&cleaned)));
                        }
                    }
                }
                _ if !self.options.strip_legacy_markup && is_legacy_presentational_attr(tag, &local_lower) => {
                    let v = collapse_ws(&clean_xml_chars(value));
                    if !v.is_empty()
                        && v.len() <= 64
                        && v.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '#' | '%' | '.' | ',' | '-' | ' '))
                    {
                        buf.push_str(&format!(" {}=\"{}\"", local_lower, escape_attr(&v)));
                    }
                }
                "alt" if tag == "img" => {
                    let v = truncate_chars(&clean_xml_chars(value), 1024);
                    buf.push_str(&format!(" alt=\"{}\"", escape_attr(&v)));
                }
                "width" | "height" if tag == "img" => {
                    if let Some(v) = valid_img_dimension_attr(value) {
                        buf.push_str(&format!(" {}=\"{}\"", local_lower, escape_attr(&v)));
                    }
                }
                "start" | "value" | "span" | "colspan" | "rowspan" if tag_matches_numeric_attr(tag, &local_lower) => {
                    let v = value.trim();
                    if !v.is_empty() && v.len() <= 6 && v.chars().all(|c| c.is_ascii_digit()) {
                        buf.push_str(&format!(" {}=\"{}\"", local_lower, escape_attr(v)));
                    }
                }
                "reversed" if tag == "ol" => {
                    buf.push_str(" reversed=\"reversed\"");
                }
                "open" if tag == "details" => {
                    buf.push_str(" open=\"open\"");
                }
                "scope" if tag == "td" || tag == "th" => {
                    let v = value.trim().to_ascii_lowercase();
                    if matches!(v.as_str(), "row" | "col" | "rowgroup" | "colgroup") {
                        buf.push_str(&format!(" scope=\"{}\"", v));
                    }
                }
                "headers" if tag == "td" || tag == "th" => {
                    let v = collapse_ws(&clean_xml_chars(value));
                    if !v.is_empty() && v.len() <= 512 && !v.chars().any(|c| c.is_control()) {
                        buf.push_str(&format!(" headers=\"{}\"", escape_attr(&v)));
                    }
                }
                "datetime" if tag == "time" => {
                    let v = value.trim();
                    if !v.is_empty()
                        && v.len() <= 64
                        && v.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | ':' | '+' | '.' | 'T' | 't' | 'Z' | 'z' | ' '))
                    {
                        buf.push_str(&format!(" datetime=\"{}\"", escape_attr(v)));
                    }
                }
                "cite" if matches!(tag, "blockquote" | "q" | "del" | "ins") => {
                    if let Some(v) = sanitize_external_cite(value) {
                        buf.push_str(&format!(" cite=\"{}\"", escape_attr(&v)));
                    }
                }
                _ if is_mathml_tag(tag) && is_mathml_attr(&local_lower) => {
                    let v = value.trim();
                    if !v.is_empty() && v.len() <= 256 && !v.chars().any(|c| c.is_control()) {
                        buf.push_str(&format!(" {}=\"{}\"", local_lower, escape_attr(v)));
                    }
                }
                _ => {}
            }
        }
        // Legacy `<a name="...">` anchors become XML ids so fragment links keep working.
        if tag == "a" && !wrote_id {
            if let Some(v) = attr_ci(node, "name").and_then(|name| valid_id_value(&name).map(str::to_string)) {
                if self.seen_ids.insert(v.clone()) {
                    buf.push_str(&format!(" id=\"{}\"", escape_attr(&v)));
                }
            }
        }
    }

    /// Older fixed-layout covers commonly wrap one raster image in an
    /// `<svg><image .../></svg>` shell. The reader already converts those to
    /// plain `<img>` placeholders, so preserve that intent when saving instead
    /// of dropping the whole SVG subtree (which left cover pages blank).
    fn serialize_pure_svg_image(
        &mut self,
        node: roxmltree::Node<'_, '_>,
        buf: &mut String,
    ) -> Result<(), FormatError> {
        let mut images = Vec::new();
        for child in node.descendants().skip(1) {
            if child.is_element() {
                if child.tag_name().name().eq_ignore_ascii_case("image") {
                    images.push(child);
                } else {
                    return Ok(());
                }
            } else if child.is_comment() {
                continue;
            } else if child.is_text() && child.text().is_some_and(|t| !t.trim().is_empty()) {
                return Ok(());
            }
        }
        if images.is_empty() {
            return Ok(());
        }
        for image in images {
            let Some(href) = attr_ci(image, "href") else { continue; };
            let Some(output_path) = self.resolve_local_resource(&href, ResourceKind::Image)? else {
                continue;
            };
            buf.push_str("<img src=\"");
            buf.push_str(&escape_attr(&format!("../{output_path}")));
            buf.push('"');
            if attr_ci(image, "alt").is_none() && self.options.fill_missing_alt {
                buf.push_str(" alt=\"\"");
            }
            self.write_general_attrs(image, "img", buf);
            buf.push_str("/>");
        }
        Ok(())
    }

    fn serialize_img(&mut self, node: roxmltree::Node<'_, '_>, buf: &mut String, _depth: usize) -> Result<(), FormatError> {
        let Some(src) = attr_ci(node, "src") else { return Ok(()); };
        if self.options.convert_legacy_math {
            if let Some(alt) = attr_ci(node, "alt") {
                if crate::math_convert::is_legacy_math_raster_src(&src) {
                    let display = if is_standalone_math_image(node) {
                        latex2mathml::DisplayStyle::Block
                    } else {
                        latex2mathml::DisplayStyle::Inline
                    };
                    if let Some(mathml) = crate::math_convert::latex_alt_to_mathml(&alt, display) {
                        // Replacing the `<img>` also avoids registering the
                        // legacy bitmap in the output archive.
                        buf.push_str(&mathml);
                        return Ok(());
                    }
                }
            }
        }
        let Some(output_path) = self.resolve_local_resource(&src, ResourceKind::Image)? else {
            return Ok(());
        };
        buf.push_str("<img src=\"");
        buf.push_str(&escape_attr(&format!("../{output_path}")));
        buf.push('"');
        // Accessibility: EPUBCheck flags images without an alt attribute. An
        // empty alt marks a decorative image and is stable across roundtrips.
        if attr_ci(node, "alt").is_none() && self.options.fill_missing_alt {
            buf.push_str(" alt=\"\"");
        }
        self.write_general_attrs(node, "img", buf);
        buf.push_str("/>");
        Ok(())
    }

    fn serialize_anchor(&mut self, node: roxmltree::Node<'_, '_>, buf: &mut String, depth: usize) -> Result<(), FormatError> {
        let (href, external) = self.rewrite_anchor_href(node);
        buf.push_str("<a");
        if let Some(href) = &href {
            buf.push_str(&format!(" href=\"{}\"", escape_attr(href)));
            if external {
                buf.push_str(" rel=\"noopener noreferrer\"");
            }
        }
        self.write_general_attrs(node, "a", buf);
        buf.push('>');
        self.serialize_children(node, buf, depth + 1)?;
        buf.push_str("</a>");
        Ok(())
    }

    fn rewrite_anchor_href(&mut self, node: roxmltree::Node<'_, '_>) -> (Option<String>, bool) {
        let Some(raw) = attr_ci(node, "href") else { return (None, false); };
        let raw = raw.trim();
        if raw.is_empty() || raw.len() > 2048 || raw.chars().any(|c| c.is_control()) {
            return (None, false);
        }
        let lower = raw.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:") {
            if raw.chars().any(|c| matches!(c, '<' | '>' | '"' | '\'')) || self.options.strip_remote_links {
                return (None, false);
            }
            return (Some(raw.to_string()), true);
        }
        if raw.starts_with("//") || is_forbidden_scheme(raw) {
            return (None, false);
        }
        let (path_raw, frag) = split_href(raw);
        let decoded_frag = frag
            .and_then(|f| percent_decode_str(f).decode_utf8().ok())
            .map(|f| f.trim().to_string())
            .filter(|f| !f.is_empty());
        if path_raw.is_empty() {
            let Some(raw_frag) = decoded_frag.as_deref() else { return (None, false); };
            let Some(current_out) = self.sections_map.get(self.section_path) else {
                return (None, false);
            };
            let current_key = format!("text/{current_out}");
            if !self
                .target_ids
                .get(&current_key)
                .map(|ids| ids.contains(raw_frag))
                .unwrap_or(false)
            {
                return (None, false);
            }
            return match sanitize_fragment(Some(raw_frag)) {
                Some(f) => (Some(format!("#{f}")), false),
                None => (None, false),
            };
        }
        let Ok(decoded) = percent_decode_str(path_raw).decode_utf8() else {
            return (None, false);
        };
        let Some(resolved) = resolve_relative(self.section_path, &decoded) else {
            return (None, false);
        };
        let Some(target) = self.sections_map.get(&resolved) else {
            return (None, false);
        };
        let mut href = target.clone();
        if let Some(raw_frag) = decoded_frag.as_deref() {
            let target_key = format!("text/{target}");
            let exists = self
                .target_ids
                .get(&target_key)
                .map(|ids| ids.contains(raw_frag))
                .unwrap_or(false);
            if exists {
                if let Some(frag_clean) = sanitize_fragment(Some(raw_frag)) {
                    href.push('#');
                    href.push_str(&frag_clean);
                }
            }
        }
        (Some(href), false)
    }

    fn resolve_local_resource(&mut self, href: &str, kind: ResourceKind) -> Result<Option<String>, FormatError> {
        let raw = href.trim();
        if raw.is_empty() || raw.len() > 2048 || raw.chars().any(|c| c.is_control()) {
            return Ok(None);
        }
        if raw.starts_with("//") || is_forbidden_scheme(raw) {
            return Ok(None);
        }
        let (path_raw, _) = split_href(raw);
        if path_raw.is_empty() {
            return Ok(None);
        }
        let Ok(decoded) = percent_decode_str(path_raw).decode_utf8() else {
            return Ok(None);
        };
        if resolve_relative(self.section_path, &decoded).is_none() {
            return Ok(None);
        }
        let Some((resolved, _)) = self.source.resolve_manifest_reference(self.section_path, &decoded) else {
            return Ok(None);
        };
        register_binary_resource(self.source, self.limits, self.out, &resolved, kind)
    }
}

/// Validate an image width/height attribute while preserving publisher intent.
/// Percentages (for example `width="4%"` on inline guide glyphs) and CSS pixel
/// lengths are meaningful hints for the reader; unsafe or nonsensical values
/// are dropped.
fn valid_img_dimension_attr(raw: &str) -> Option<String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    if let Some(pct) = s.strip_suffix('%') {
        let n: f64 = pct.trim().parse().ok()?;
        if n.is_finite() && n > 0.0 && n <= 100.0 {
            return Some(format!("{}%", format_dimension_number(n)));
        }
        return None;
    }
    let number = s.strip_suffix("px").unwrap_or(&s).trim();
    let n: f64 = number.parse().ok()?;
    if n.is_finite() && n >= 1.0 && n <= 10_000.0 {
        return Some(format_dimension_number(n));
    }
    None
}

fn format_dimension_number(n: f64) -> String {
    if (n - n.round()).abs() < 1e-6 {
        format!("{}", n.round() as i64)
    } else {
        let s = format!("{n:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn tag_matches_numeric_attr(tag: &str, attr: &str) -> bool {
    match attr {
        "start" => tag == "ol",
        "value" => tag == "li",
        "span" => tag == "col" || tag == "colgroup",
        "colspan" | "rowspan" => tag == "td" || tag == "th",
        _ => false,
    }
}

fn sanitize_external_cite(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > 2048 || raw.chars().any(|c| c.is_control()) {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    if (lower.starts_with("http://") || lower.starts_with("https://"))
        && !raw.chars().any(|c| matches!(c, '<' | '>' | '"' | '\''))
    {
        return Some(raw.to_string());
    }
    None
}

fn sanitize_epub_type(raw: &str) -> Option<String> {
    let tokens: Vec<&str> = raw
        .split_whitespace()
        .filter(|t| {
            !t.is_empty()
                && t.len() <= 64
                && t.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
        })
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" "))
    }
}

fn epub_type_of(node: roxmltree::Node<'_, '_>) -> Option<String> {
    if let Some(v) = node.attribute(("http://www.idpf.org/2007/ops", "type")) {
        return Some(v.to_string());
    }
    for attr in node.attributes() {
        if attr.name().eq_ignore_ascii_case("epub:type") {
            return Some(attr.value().to_string());
        }
        if attr.namespace() == Some("http://www.idpf.org/2007/ops") && attr.name().eq_ignore_ascii_case("type") {
            return Some(attr.value().to_string());
        }
    }
    None
}

fn is_mathml_tag(tag: &str) -> bool {
    matches!(
        tag,
        "math" | "mrow" | "mi" | "mn" | "mo" | "mtext" | "mspace" | "ms" | "mfrac"
            | "msqrt" | "mroot" | "mstyle" | "merror" | "mpadded" | "mphantom"
            | "menclose" | "msub" | "msup" | "msubsup" | "munder" | "mover"
            | "munderover" | "mmultiscripts" | "mprescripts" | "none" | "mtable"
            | "mtr" | "mtd" | "mlabeledtr" | "mfenced" | "semantics" | "mglyph"
            | "maction"
    )
}

fn is_mathml_token_tag(tag: &str) -> bool {
    matches!(tag, "mi" | "mn" | "mo" | "ms" | "mtext")
}

fn is_mathml_attr(name: &str) -> bool {
    matches!(
        name,
        "display" | "dir" | "mathbackground" | "mathcolor" | "mathsize" | "mathvariant"
            | "scriptlevel" | "displaystyle" | "scriptsizemultiplier" | "scriptminsize"
            | "columnalign" | "columnspacing" | "columnlines" | "columnwidth" | "equalcolumns"
            | "equalrows" | "framespacing" | "rowalign" | "rowlines" | "rowspacing" | "frame"
            | "width" | "height" | "depth" | "voffset" | "lspace" | "rspace" | "minsize"
            | "maxsize" | "stretchy" | "symmetric" | "fence" | "separator" | "separators"
            | "accent" | "accentunder" | "movablelimits" | "largeop" | "linethickness"
            | "numalign" | "denomalign" | "bevelled" | "notation" | "open" | "close"
            | "form" | "side" | "minlabelspacing" | "columnspan" | "rowspan" | "border"
            | "alttext" | "encoding"
            | "linebreak" | "linebreakstyle" | "linebreakmultchar" | "indentalign"
            | "indentalignfirst" | "indentalignlast" | "indentshift" | "indentshiftfirst"
            | "indentshiftlast" | "indenttarget" | "prefix" | "postfix" | "infix"
            | "integer" | "alignmentscope" | "charalign" | "charspacing" | "groupalign"
            | "shift" | "stackalign" | "scriptalign" | "lquote" | "rquote"
            | "actiontype" | "selection"
    )
}

/// Elements that may be unwrapped (keeping fallback content) when the user
/// disables `strip_embedded_media`.
fn is_unwrappable_embedded(tag: &str) -> bool {
    matches!(
        tag,
        "iframe"
            | "object"
            | "embed"
            | "form"
            | "input"
            | "button"
            | "select"
            | "textarea"
            | "option"
            | "optgroup"
            | "noscript"
            | "audio"
            | "video"
            | "canvas"
            | "source"
            | "track"
            | "frame"
            | "frameset"
            | "applet"
            | "portal"
            | "param"
            | "area"
            | "map"
    )
}

fn is_legacy_presentational_attr(tag: &str, attr: &str) -> bool {
    match attr {
        "align" | "valign" | "bgcolor" => {
            matches!(tag, "p" | "div" | "table" | "thead" | "tbody" | "tfoot" | "tr" | "td" | "th" | "img" | "hr" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
        }
        "border" | "cellpadding" | "cellspacing" | "frame" | "rules" | "width" => {
            matches!(tag, "table" | "td" | "th")
        }
        "height" => matches!(tag, "table" | "tr" | "td" | "th"),
        "nowrap" => matches!(tag, "td" | "th"),
        "hspace" | "vspace" => tag == "img",
        "color" | "face" | "size" => matches!(tag, "span" | "p" | "div"),
        "type" | "start" | "value" => false,
        _ => false,
    }
}

fn is_dropped_element(tag: &str) -> bool {
    matches!(
        tag,
        "script"
            | "style"
            | "iframe"
            | "object"
            | "embed"
            | "form"
            | "input"
            | "button"
            | "select"
            | "textarea"
            | "option"
            | "optgroup"
            | "template"
            | "noscript"
            | "link"
            | "meta"
            | "base"
            | "audio"
            | "video"
            | "canvas"
            | "source"
            | "track"
            | "frame"
            | "frameset"
            | "applet"
            | "portal"
            | "svg"
            | "annotation"
            | "annotation-xml"
            | "param"
            | "area"
            | "map"
    )
}

// ---------------------------------------------------------------------------
// Encoding / tolerant HTML5 fallback
// ---------------------------------------------------------------------------

fn decode_html_bytes(bytes: &[u8]) -> String {
    if let Some((encoding, bom_len)) = Encoding::for_bom(bytes) {
        let (decoded, _) = encoding.decode_without_bom_handling(&bytes[bom_len..]);
        return decoded.into_owned();
    }
    if let Some(label) = sniff_declared_encoding(bytes) {
        if let Some(encoding) = Encoding::for_label(label.as_bytes()) {
            let (decoded, _) = encoding.decode_without_bom_handling(bytes);
            return decoded.trim_start_matches('\u{feff}').to_string();
        }
    }
    let (decoded, _) = UTF_8.decode_without_bom_handling(bytes);
    decoded.into_owned().trim_start_matches('\u{feff}').to_string()
}

fn sniff_declared_encoding(bytes: &[u8]) -> Option<String> {
    let window = &bytes[..bytes.len().min(1024)];
    let text = String::from_utf8_lossy(window);
    let lower = text.to_ascii_lowercase();
    // XML declaration: <?xml version="1.0" encoding="..."?>
    if let Some(start) = lower.find("<?xml") {
        let end = lower[start..].find("?>").map(|i| start + i).unwrap_or(lower.len().min(start + 256));
        if let Some(enc_pos) = lower[start..end].find("encoding") {
            let after = start + enc_pos + "encoding".len();
            let rest = &text[after..end];
            if let Some(eq) = rest.find('=') {
                let val = rest[eq + 1..].trim_start();
                let quote = val.chars().next()?;
                if quote == '"' || quote == '\'' {
                    let inner = &val[1..];
                    let close = inner.find(quote)?;
                    let label = inner[..close].trim();
                    if !label.is_empty() && label.len() <= 64 {
                        return Some(label.to_string());
                    }
                }
            }
        }
    }
    // HTML meta charset.
    if let Some(pos) = lower.find("charset") {
        let after = &text[pos + "charset".len()..];
        let after = after.trim_start().strip_prefix('=')?.trim_start();
        let quote = after.chars().next()?;
        let label = if quote == '"' || quote == '\'' {
            let inner = &after[1..];
            &inner[..inner.find(quote)?]
        } else {
            let end = after
                .find(|c: char| c.is_ascii_whitespace() || c == ';' || c == '"' || c == '\'' || c == '>')
                .unwrap_or(after.len());
            &after[..end]
        };
        let label = label.trim();
        if !label.is_empty() && label.len() <= 64 {
            return Some(label.to_string());
        }
    }
    None
}

const FALLBACK_VOID_TAGS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

fn is_void_tag(name: &str) -> bool {
    FALLBACK_VOID_TAGS.iter().any(|t| t.eq_ignore_ascii_case(name))
}

fn find_ascii_ci(haystack: &str, needle: &str) -> Option<usize> {
    find_ascii_ci_from(haystack, needle, 0)
}

fn find_ascii_ci_from(haystack: &str, needle: &str, start: usize) -> Option<usize> {
    let hay = haystack.as_bytes();
    let ndl = needle.as_bytes();
    if ndl.is_empty() || hay.len() < ndl.len() || start >= hay.len() {
        return None;
    }
    let mut i = start;
    while i + ndl.len() <= hay.len() {
        if hay[i..i + ndl.len()].eq_ignore_ascii_case(ndl) {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_html_tag_end(html: &str, start: usize) -> Option<usize> {
    let b = html.as_bytes();
    let mut i = start;
    let mut quote = 0u8;
    while i < b.len() {
        let c = b[i];
        if quote != 0 {
            if c == quote {
                quote = 0;
            }
        } else if c == b'"' || c == b'\'' {
            quote = c;
        } else if c == b'>' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn parse_html_attrs(tag: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let b = tag.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        let name_start = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'=' && b[i] != b'>' && b[i] != b'/' {
            i += 1;
        }
        let name = tag[name_start..i].to_ascii_lowercase();
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                i += 1;
                let v_start = i;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
                value = tag[v_start..i].to_string();
                if i < b.len() {
                    i += 1;
                }
            } else {
                let v_start = i;
                while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' {
                    i += 1;
                }
                value = tag[v_start..i].to_string();
            }
        }
        if !name.is_empty() && !map.contains_key(&name) {
            map.insert(name, decode_basic_entities(value.trim()));
        }
    }
    map
}

fn decode_basic_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(semi_rel) = raw[i..].find(';') {
                if semi_rel > 1 && semi_rel <= 16 {
                    let entity = &raw[i + 1..i + semi_rel];
                    let decoded = match entity {
                        "lt" => Some('<'),
                        "gt" => Some('>'),
                        "quot" => Some('"'),
                        "apos" => Some('\''),
                        "nbsp" => Some('\u{a0}'),
                        "amp" => Some('&'),
                        _ => {
                            if let Some(hex) = entity
                                .strip_prefix("#x")
                                .or_else(|| entity.strip_prefix("#X"))
                            {
                                u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                            } else if let Some(dec) = entity.strip_prefix('#') {
                                dec.parse::<u32>().ok().and_then(char::from_u32)
                            } else {
                                None
                            }
                        }
                    };
                    if let Some(ch) = decoded {
                        out.push(ch);
                        i += semi_rel + 1;
                        continue;
                    }
                }
            }
        }
        let ch = raw[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn scan_head_region(raw: &str) -> &str {
    if let Some(head_start) = find_ascii_ci(raw, "<head") {
        let after = head_start + 5;
        let boundary_ok = raw
            .as_bytes()
            .get(after)
            .map(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/')
            .unwrap_or(false);
        if boundary_ok {
            if let Some(gt) = find_html_tag_end(raw, after) {
                let content_start = gt + 1;
                if let Some(close_rel) = find_ascii_ci_from(raw, "</head", content_start) {
                    return &raw[content_start..close_rel];
                }
                if let Some(body_rel) = find_ascii_ci_from(raw, "<body", content_start) {
                    return &raw[content_start..body_rel];
                }
                return &raw[content_start..];
            }
        }
    }
    if let Some(body_rel) = find_ascii_ci(raw, "<body") {
        return &raw[..body_rel];
    }
    ""
}

fn fallback_title(head: &str, raw: &str) -> String {
    let mut region = head;
    if find_ascii_ci(region, "<title").is_none() {
        region = raw;
    }
    let Some(start) = find_ascii_ci(region, "<title") else { return String::new(); };
    let after = start + 6;
    let boundary_ok = region
        .as_bytes()
        .get(after)
        .map(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/')
        .unwrap_or(false);
    if !boundary_ok {
        return String::new();
    }
    let Some(gt) = find_html_tag_end(region, after) else { return String::new(); };
    let content_start = gt + 1;
    let content_end = find_ascii_ci_from(region, "</title", content_start).unwrap_or(region.len());
    let raw_title = strip_simple_tags(&region[content_start..content_end]);
    collapse_ws(&decode_basic_entities(&raw_title))
}

fn strip_simple_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        if ch == '<' {
            in_tag = true;
        } else if ch == '>' && in_tag {
            in_tag = false;
        } else if !in_tag {
            out.push(ch);
        }
    }
    out
}

fn fallback_stylesheet_links(head: &str) -> Vec<String> {
    let mut hrefs = Vec::new();
    let mut idx = 0usize;
    while let Some(rel) = find_ascii_ci_from(head, "<link", idx) {
        let after = rel + 5;
        let boundary_ok = head
            .as_bytes()
            .get(after)
            .map(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/')
            .unwrap_or(false);
        if !boundary_ok {
            idx = after;
            continue;
        }
        let Some(gt) = find_html_tag_end(head, after) else { break; };
        let attrs = parse_html_attrs(&head[after..gt]);
        let rel_val = attrs.get("rel").map(|s| s.to_ascii_lowercase()).unwrap_or_default();
        let mut rels = rel_val.split_whitespace();
        let is_stylesheet = rels.clone().any(|r| r == "stylesheet");
        let is_alternate = rels.any(|r| r == "alternate");
        if is_stylesheet && !is_alternate {
            if let Some(href) = attrs.get("href") {
                if hrefs.len() < 32 && !href.trim().is_empty() {
                    hrefs.push(href.trim().to_string());
                }
            }
        }
        idx = gt + 1;
    }
    hrefs
}

fn fallback_style_blocks(head: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut idx = 0usize;
    while let Some(rel) = find_ascii_ci_from(head, "<style", idx) {
        let after = rel + 6;
        let boundary_ok = head
            .as_bytes()
            .get(after)
            .map(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/')
            .unwrap_or(false);
        if !boundary_ok {
            idx = after;
            continue;
        }
        let Some(gt) = find_html_tag_end(head, after) else { break; };
        let content_start = gt + 1;
        let Some(close) = find_ascii_ci_from(head, "</style", content_start) else { break; };
        blocks.push(head[content_start..close].to_string());
        idx = close + 7;
        if blocks.len() >= 32 {
            break;
        }
    }
    blocks
}

fn self_close_void_tags(html: &str) -> String {
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len() + 16);
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            if next.is_ascii_alphabetic() {
                let name_start = i + 1;
                let mut name_end = name_start;
                while name_end < bytes.len()
                    && (bytes[name_end].is_ascii_alphanumeric() || bytes[name_end] == b':' || bytes[name_end] == b'-')
                {
                    name_end += 1;
                }
                let name = &html[name_start..name_end];
                if is_void_tag(name) {
                    if let Some(gt) = find_html_tag_end(html, name_end) {
                        if gt > i && bytes[gt - 1] == b'/' {
                            out.push_str(&html[i..=gt]);
                        } else {
                            out.push_str(&html[i..gt]);
                            out.push_str("/>");
                        }
                        i = gt + 1;
                        continue;
                    }
                }
            }
        }
        let ch = html[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn tolerant_html5_to_xhtml(raw: &str, allowed: &HashSet<&'static str>) -> String {
    let root_attrs = find_ascii_ci(raw, "<html")
        .and_then(|pos| {
            let after = pos + 5;
            let b = raw.as_bytes();
            if after < b.len()
                && (b[after].is_ascii_whitespace() || b[after] == b'>' || b[after] == b'/')
            {
                let gt = find_html_tag_end(raw, after)?;
                Some(parse_html_attrs(&raw[after..gt]))
            } else {
                None
            }
        })
        .unwrap_or_default();
    let head_region = scan_head_region(raw);
    let title = fallback_title(head_region, raw);
    let links = fallback_stylesheet_links(head_region);
    let styles = fallback_style_blocks(head_region);

    let tags: HashSet<&'static str> = allowed
        .iter()
        .copied()
        .filter(|t| !matches!(*t, "html" | "head" | "body"))
        .collect();
    let generic: HashSet<&'static str> = [
        "id", "class", "lang", "dir", "title", "role", "epub:type", "alt", "width", "height",
        "start", "value", "span", "colspan", "rowspan", "reversed", "scope", "headers", "datetime",
        "cite", "href", "src", "name", "xmlns",
        "display", "mathbackground", "mathcolor", "mathsize", "mathvariant", "scriptlevel",
        "displaystyle", "scriptsizemultiplier", "scriptminsize", "columnalign", "columnspacing",
        "columnlines", "columnwidth", "equalcolumns", "equalrows", "framespacing", "rowalign",
        "rowlines", "rowspacing", "frame", "depth", "voffset", "lspace", "rspace", "minsize",
        "maxsize", "stretchy", "symmetric", "fence", "separator", "separators", "accent",
        "accentunder", "movablelimits", "largeop", "linethickness", "numalign", "denomalign",
        "bevelled", "notation", "open", "close", "form", "side", "minlabelspacing", "columnspan",
        "border", "alttext", "encoding",
        "linebreak", "linebreakstyle", "linebreakmultchar", "indentalign",
        "indentalignfirst", "indentalignlast", "indentshift", "indentshiftfirst",
        "indentshiftlast", "indenttarget", "prefix", "postfix", "infix",
        "integer", "alignmentscope", "charalign", "charspacing", "groupalign",
        "shift", "stackalign", "scriptalign", "lquote", "rquote",
    ]
    .into_iter()
    .collect();
    let mut clean_content: HashSet<&'static str> = [
        "script", "style", "iframe", "object", "embed", "form", "input", "button", "select",
        "textarea", "option", "optgroup", "template", "noscript", "link", "meta", "base", "audio",
        "video", "canvas", "source", "track", "frame", "frameset", "title", "applet", "portal", "svg",
        "math", "param", "area", "map", "noembed", "noframes", "plaintext", "xmp", "marquee",
        "basefont", "bgsound", "keygen", "annotation", "annotation-xml",
    ]
    .into_iter()
    .collect();
    clean_content.retain(|t| !tags.contains(t));

    let mut builder = AmmoniaBuilder::new();
    builder
        .tags(tags)
        .generic_attributes(generic)
        .clean_content_tags(clean_content)
        .url_schemes(["http", "https", "mailto"].into_iter().collect())
        .url_relative(UrlRelative::PassThrough)
        .link_rel(None)
        .strip_comments(true);
    let body_fragment = self_close_void_tags(&builder.clean(raw).to_string());

    let mut synth = String::with_capacity(body_fragment.len() + 512);
    synth.push_str("<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\"");
    if let Some(lang) = root_attrs
        .get("lang")
        .or_else(|| root_attrs.get("xml:lang"))
        .and_then(|v| valid_lang(v))
    {
        synth.push_str(&format!(
            " xml:lang=\"{}\" lang=\"{}\"",
            escape_attr(&lang),
            escape_attr(&lang)
        ));
    }
    if let Some(dir) = root_attrs.get("dir").and_then(|v| valid_dir(v)) {
        synth.push_str(&format!(" dir=\"{}\"", escape_attr(&dir)));
    }
    synth.push_str("><head>");
    if !title.is_empty() {
        synth.push_str("<title>");
        synth.push_str(&escape_text(&title));
        synth.push_str("</title>");
    }
    for href in links {
        synth.push_str(&format!(
            "<link rel=\"stylesheet\" type=\"text/css\" href=\"{}\"/>",
            escape_attr(&href)
        ));
    }
    for css in styles {
        synth.push_str("<style type=\"text/css\">");
        synth.push_str(&escape_text(&css));
        synth.push_str("</style>");
    }
    synth.push_str("</head><body>");
    synth.push_str(&body_fragment);
    synth.push_str("</body></html>");
    synth
}

// ---------------------------------------------------------------------------
// XHTML input preprocessing
// ---------------------------------------------------------------------------

fn preprocess_xhtml(input: &str) -> String {
    let stripped = strip_prolog_and_doctype(input);
    replace_named_entities(&stripped)
}

fn strip_prolog_and_doctype(input: &str) -> String {
    let s = input.trim_start_matches('\u{feff}');
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<' && i + 1 < bytes.len() && bytes[i + 1] == b'?' {
            if let Some(rel) = s[i + 2..].find("?>") {
                i = i + 2 + rel + 2;
                continue;
            }
            break;
        }
        if bytes[i] == b'<' && i + 9 <= bytes.len() && bytes[i..i + 9].eq_ignore_ascii_case(b"<!doctype") {
            let mut j = i + 9;
            let mut bracket = 0i32;
            let mut quote = 0u8;
            while j < bytes.len() {
                let c = bytes[j];
                if quote != 0 {
                    if c == quote {
                        quote = 0;
                    }
                    j += 1;
                    continue;
                }
                if c == b'"' || c == b'\'' {
                    quote = c;
                    j += 1;
                    continue;
                }
                if c == b'[' {
                    bracket += 1;
                    j += 1;
                    continue;
                }
                if c == b']' {
                    bracket -= 1;
                    j += 1;
                    continue;
                }
                if c == b'>' && bracket <= 0 {
                    j += 1;
                    break;
                }
                j += 1;
            }
            i = j;
            continue;
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

const NAMED_ENTITIES: &[(&str, &str)] = &[
    ("&nbsp;", "&#160;"),
    ("&mdash;", "&#8212;"),
    ("&ndash;", "&#8211;"),
    ("&hellip;", "&#8230;"),
    ("&ldquo;", "&#8220;"),
    ("&rdquo;", "&#8221;"),
    ("&lsquo;", "&#8216;"),
    ("&rsquo;", "&#8217;"),
    ("&middot;", "&#183;"),
    ("&bull;", "&#8226;"),
    ("&copy;", "&#169;"),
    ("&reg;", "&#174;"),
    ("&trade;", "&#8482;"),
    ("&times;", "&#215;"),
    ("&divide;", "&#247;"),
    ("&laquo;", "&#171;"),
    ("&raquo;", "&#187;"),
    ("&deg;", "&#176;"),
    ("&ensp;", "&#8194;"),
    ("&emsp;", "&#8195;"),
    ("&thinsp;", "&#8201;"),
    ("&zwnj;", "&#8204;"),
    ("&zwj;", "&#8205;"),
    ("&shy;", "&#173;"),
    ("&larr;", "&#8592;"),
    ("&rarr;", "&#8594;"),
    ("&uarr;", "&#8593;"),
    ("&darr;", "&#8595;"),
    ("&hearts;", "&#9829;"),
    ("&euro;", "&#8364;"),
    ("&pound;", "&#163;"),
    ("&yen;", "&#165;"),
    ("&sect;", "&#167;"),
    ("&para;", "&#182;"),
    ("&plusmn;", "&#177;"),
    ("&frac12;", "&#189;"),
    ("&frac14;", "&#188;"),
    ("&frac34;", "&#190;"),
    ("&sup2;", "&#178;"),
    ("&sup3;", "&#179;"),
];

fn replace_named_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            let mut end = i + 1;
            while end < bytes.len()
                && end - i <= 16
                && bytes[end].is_ascii_alphanumeric()
            {
                end += 1;
            }
            if end < bytes.len() && bytes[end] == b';' {
                let cand = &input[i..=end];
                if let Some((_, to)) = NAMED_ENTITIES.iter().find(|(from, _)| *from == cand) {
                    out.push_str(to);
                    i = end + 1;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

// ---------------------------------------------------------------------------
// Text / XML helpers
// ---------------------------------------------------------------------------

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clean_xml_chars(s: &str) -> String {
    s.chars()
        .filter(|c| {
            let cp = *c as u32;
            cp == 0x9
                || cp == 0xA
                || cp == 0xD
                || (0x20..=0xD7FF).contains(&cp)
                || (0xE000..=0xFFFD).contains(&cp)
                || (0x10000..=0x10FFFF).contains(&cp)
        })
        .collect()
}

fn escape_text(s: &str) -> String {
    let clean = clean_xml_chars(s);
    let mut out = String::with_capacity(clean.len());
    for c in clean.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

fn escape_attr(s: &str) -> String {
    let clean = clean_xml_chars(s);
    let mut out = String::with_capacity(clean.len());
    for c in clean.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\n' | '\r' | '\t' => out.push(' '),
            _ => out.push(c),
        }
    }
    out
}

fn resolve_local_path(base_file: &str, href: &str) -> Option<String> {
    let raw = href.trim();
    if raw.is_empty() || raw.len() > 2048 || raw.chars().any(|c| c.is_control()) {
        return None;
    }
    if raw.starts_with("//") || is_forbidden_scheme(raw) {
        return None;
    }
    let (path_raw, _) = split_href(raw);
    if path_raw.is_empty() {
        return None;
    }
    let decoded = percent_decode_str(path_raw).decode_utf8().ok()?;
    resolve_relative(base_file, &decoded)
}

// ---------------------------------------------------------------------------
// CSS scanner / sanitizer
// ---------------------------------------------------------------------------

fn sanitize_css(
    input: &str,
    base: &str,
    source: &mut EpubSource,
    limits: &Limits,
    out: &mut OutputState,
    strict: bool,
) -> Result<String, FormatError> {
    let no_comments = strip_css_comments(input);
    let mut parser = CssParser::new(&no_comments);
    parser.set_nested_block_limit(32);
    sanitize_css_rule_list(&no_comments, &mut parser, base, source, limits, out, strict, 0)
}

fn strip_css_comments(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    let mut quote = 0u8;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            if b == b'\\' {
                if i < bytes.len() {
                    let c2 = input[i..].chars().next().unwrap();
                    out.push(c2);
                    i += c2.len_utf8();
                }
                continue;
            }
            if b == quote {
                quote = 0;
            }
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = b;
            out.push(b as char);
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    break;
                }
                i += 1;
            }
            out.push(' ');
            continue;
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn consume_css_tokens(parser: &mut CssParser) -> Result<(), cssparser::ParseError<()>> {
    loop {
        match parser.next_including_whitespace_and_comments() {
            Ok(CssToken::Function(_))
            | Ok(CssToken::ParenthesisBlock)
            | Ok(CssToken::SquareBracketBlock)
            | Ok(CssToken::CurlyBracketBlock) => {
                parser.parse_nested_block(|input| consume_css_tokens(input))?;
            }
            Ok(_) => {}
            Err(err) => {
                if matches!(err.kind, BasicParseErrorKind::EndOfInput) {
                    return Ok(());
                }
                return Err(cssparser::ParseError::<()>::unexpected_token());
            }
        }
    }
}

const MAX_CSS_NESTING: usize = 8;
const MAX_CSS_TOKEN_DEPTH: u8 = 16;

/// Parse a CSS rule list with cssparser's tokenizer/parser rather than a
/// hand-rolled brace scanner. The parser handles comments, quote/backslash
/// escapes, and balanced nested blocks according to the CSS syntax rules.
fn sanitize_css_rule_list(
    css: &str,
    parser: &mut CssParser,
    base: &str,
    source: &mut EpubSource,
    limits: &Limits,
    out: &mut OutputState,
    strict: bool,
    depth: usize,
) -> Result<String, FormatError> {
    let mut result = String::new();
    loop {
        let rule_start = parser.position();
        let first = match parser.next_including_whitespace_and_comments() {
            Ok(token) => token,
            Err(err) => {
                if matches!(err.kind, BasicParseErrorKind::EndOfInput) {
                    break;
                }
                break;
            }
        };
        let at_name = match first {
            CssToken::WhiteSpace(_) | CssToken::Comment(_) | CssToken::Semicolon => continue,
            CssToken::CloseCurlyBracket
            | CssToken::CloseParenthesis
            | CssToken::CloseSquareBracket => continue,
            CssToken::AtKeyword(name) => Some(name.to_ascii_lowercase()),
            _ => None,
        };

        if let Some(at_name) = at_name {
            let prelude_start = parser.position();
            let prelude_end;
            let mut has_block = false;
            loop {
                let token_start = parser.position();
                match parser.next_including_whitespace_and_comments() {
                    Ok(CssToken::CurlyBracketBlock) => {
                        prelude_end = token_start;
                        has_block = true;
                        break;
                    }
                    Ok(CssToken::Semicolon) => {
                        prelude_end = token_start;
                        break;
                    }
                    Ok(CssToken::Function(_))
                    | Ok(CssToken::ParenthesisBlock)
                    | Ok(CssToken::SquareBracketBlock) => {
                        if parser
                            .parse_nested_block(|input| consume_css_tokens(input))
                            .is_err()
                        {
                            prelude_end = token_start;
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(_) => {
                        prelude_end = token_start;
                        break;
                    }
                }
            }
            if !has_block {
                continue;
            }
            let prelude = css[prelude_start.byte_index()..prelude_end.byte_index()].trim();
            match at_name.as_str() {
                "media" | "supports" => {
                    if depth >= MAX_CSS_NESTING {
                        let _ = parser.parse_nested_block(|input| consume_css_tokens(input));
                        continue;
                    }
                    let mut inner: Option<Result<String, FormatError>> = None;
                    let parsed = parser.parse_nested_block(|input| -> Result<(), cssparser::ParseError<()>> {
                        match sanitize_css_rule_list(css, input, base, source, limits, out, strict, depth + 1) {
                            Ok(text) => {
                                inner = Some(Ok(text));
                                Ok(())
                            }
                            Err(err) => {
                                inner = Some(Err(err));
                                Err(cssparser::ParseError::<()>::unexpected_token())
                            }
                        }
                    });
                    if let Some(inner) = inner {
                        let inner = inner?;
                        let cleaned_prelude = sanitize_at_prelude(prelude);
                        if !inner.trim().is_empty() && !cleaned_prelude.is_empty() {
                            result.push_str(&format!(
                                "@{} {} {{ {} }}\n",
                                at_name,
                                cleaned_prelude,
                                inner.trim()
                            ));
                        }
                    } else if parsed.is_err() {
                        // Malformed nested block: skip this rule.
                    }
                }
                "font-face" => {
                    let mut content: Option<String> = None;
                    let parsed = parser.parse_nested_block(|input| -> Result<(), cssparser::ParseError<()>> {
                        let start = input.position();
                        consume_css_tokens(input)?;
                        content = Some(input.slice_from(start).to_string());
                        Ok(())
                    });
                    if parsed.is_ok() {
                        if let Some(content) = content {
                            if let Some(body) = sanitize_font_face(&content, base, source, limits, out, strict)? {
                                result.push_str(&format!("@font-face {{ {} }}\n", body));
                            }
                        }
                    }
                }
                name if !strict
                    && matches!(name, "keyframes" | "-webkit-keyframes" | "page" | "counter-style") =>
                {
                    let mut content: Option<String> = None;
                    let parsed = parser.parse_nested_block(|input| -> Result<(), cssparser::ParseError<()>> {
                        let start = input.position();
                        consume_css_tokens(input)?;
                        content = Some(input.slice_from(start).to_string());
                        Ok(())
                    });
                    if parsed.is_ok() {
                        let cleaned_prelude = sanitize_at_prelude(prelude);
                        if let Some(content) = content {
                            let body = clean_xml_chars(&content);
                            let body_trim = body.trim();
                            if !cleaned_prelude.is_empty()
                                && !body_trim.is_empty()
                                && body_trim.len() <= 64 * 1024
                                && !body_trim.contains('\\')
                                && !body_trim.to_ascii_lowercase().contains("expression(")
                                && !body_trim.to_ascii_lowercase().contains("javascript:")
                                && css_tokens_safe(body_trim, false)
                            {
                                result.push_str(&format!(
                                    "@{} {} {{ {} }}\n",
                                    at_name, cleaned_prelude, body_trim
                                ));
                            }
                        }
                    }
                }
                // @import, @namespace, @property, etc. are always dropped.
                _ => {
                    let _ = parser.parse_nested_block(|input| consume_css_tokens(input));
                }
            }
            continue;
        }

        // Qualified rule: collect selector prelude until `{`.
        let selector_end;
        let mut has_block = false;
        loop {
            let token_start = parser.position();
            match parser.next_including_whitespace_and_comments() {
                Ok(CssToken::CurlyBracketBlock) => {
                    selector_end = token_start;
                    has_block = true;
                    break;
                }
                Ok(CssToken::Semicolon) => {
                    selector_end = token_start;
                    break;
                }
                Ok(CssToken::Function(_))
                | Ok(CssToken::ParenthesisBlock)
                | Ok(CssToken::SquareBracketBlock) => {
                    if parser
                        .parse_nested_block(|input| consume_css_tokens(input))
                        .is_err()
                    {
                        selector_end = token_start;
                        break;
                    }
                }
                Ok(_) => {}
                Err(_) => {
                    selector_end = token_start;
                    break;
                }
            }
        }
        if !has_block {
            continue;
        }
        let selector_raw = css[rule_start.byte_index()..selector_end.byte_index()].trim();
        let mut block_text: Option<String> = None;
        let parsed = parser.parse_nested_block(|input| -> Result<(), cssparser::ParseError<()>> {
            let start = input.position();
            consume_css_tokens(input)?;
            block_text = Some(input.slice_from(start).to_string());
            Ok(())
        });
        if parsed.is_err() {
            continue;
        }
        let Some(block_text) = block_text else { continue; };
        let Some(selector) = sanitize_selector(selector_raw, strict) else { continue; };
        let decls = sanitize_declarations(&block_text, base, source, limits, out, strict)?;
        let decls_trim = decls.trim();
        if !decls_trim.is_empty() {
            result.push_str(&format!("{} {{ {} }}\n", selector, decls_trim));
        }
    }
    Ok(result)
}

fn sanitize_at_prelude(prelude: &str) -> String {
    if prelude.contains('\\') {
        return String::new();
    }
    let cleaned = collapse_ws(&clean_xml_chars(prelude));
    if cleaned.is_empty() || cleaned.len() > 1024 || !css_tokens_safe(&cleaned, false) {
        return String::new();
    }
    let lower = cleaned.to_ascii_lowercase();
    if lower.contains("url(")
        || lower.contains("expression(")
        || lower.contains("javascript:")
        || lower.contains('<')
        || lower.contains('{')
        || lower.contains('}')
        || lower.contains('@')
    {
        return String::new();
    }
    cleaned
}

fn css_tokens_safe(input: &str, allow_packaged_urls: bool) -> bool {
    let mut parser = CssParser::new(input);
    parser.set_nested_block_limit(32);
    scan_css_tokens(&mut parser, allow_packaged_urls, 0).is_ok()
}

fn scan_css_tokens(
    parser: &mut CssParser,
    allow_packaged_urls: bool,
    depth: u8,
) -> Result<(), ()> {
    if depth > MAX_CSS_TOKEN_DEPTH {
        return Err(());
    }
    enum Action {
        Continue,
        Function(String),
        Nested,
    }
    loop {
        let action = match parser.next_including_whitespace_and_comments() {
            Ok(token) => match token {
                CssToken::BadUrl(_)
                | CssToken::BadString(_)
                | CssToken::CloseParenthesis
                | CssToken::CloseSquareBracket
                | CssToken::CloseCurlyBracket
                | CssToken::AtKeyword(_) => return Err(()),
                CssToken::UnquotedUrl(value) => {
                    if !allow_packaged_urls || !value.starts_with("../") {
                        return Err(());
                    }
                    Action::Continue
                }
                CssToken::Function(name) => Action::Function(name.to_ascii_lowercase()),
                CssToken::ParenthesisBlock
                | CssToken::SquareBracketBlock
                | CssToken::CurlyBracketBlock => Action::Nested,
                _ => Action::Continue,
            },
            Err(err) => {
                if matches!(err.kind, BasicParseErrorKind::EndOfInput) {
                    return Ok(());
                }
                return Err(());
            }
        };
        match action {
            Action::Continue => {}
            Action::Nested => {
                parser
                    .parse_nested_block(|input| {
                        scan_css_tokens(input, allow_packaged_urls, depth + 1)
                            .map_err(|_| cssparser::ParseError::<()>::unexpected_token())
                    })
                    .map_err(|_| ())?;
            }
            Action::Function(name) => {
                if matches!(
                    name.as_str(),
                    "expression" | "javascript" | "vbscript" | "behavior" | "-moz-binding"
                ) {
                    return Err(());
                }
                if name == "url" {
                    let bad = || cssparser::ParseError::<()>::unexpected_token();
                    let ok = parser.parse_nested_block(|input| -> Result<(), cssparser::ParseError<()>> {
                        let mut saw_string = false;
                        loop {
                            match input.next_including_whitespace_and_comments() {
                                Ok(CssToken::WhiteSpace(_)) | Ok(CssToken::Comment(_)) => {}
                                Ok(CssToken::QuotedString(value)) => {
                                    if saw_string || !value.starts_with("../") {
                                        return Err(bad());
                                    }
                                    saw_string = true;
                                }
                                Ok(_) => return Err(bad()),
                                Err(_) => break,
                            }
                        }
                        if saw_string { Ok(()) } else { Err(bad()) }
                    });
                    if ok.is_err() {
                        return Err(());
                    }
                } else {
                    parser
                        .parse_nested_block(|input| {
                            scan_css_tokens(input, allow_packaged_urls, depth + 1)
                                .map_err(|_| cssparser::ParseError::<()>::unexpected_token())
                        })
                        .map_err(|_| ())?;
                }
            }
        }
    }
}

fn sanitize_selector(raw: &str, strict: bool) -> Option<String> {
    let cleaned = clean_xml_chars(raw).replace(['\n', '\r', '\t'], " ");
    let mut parts: Vec<String> = Vec::new();
    for part in split_css_top_level(&cleaned, b',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let lower = part.to_ascii_lowercase();
        if part.contains('\\') || !css_tokens_safe(part, false) {
            continue;
        }
        if lower.contains(":host")
            || lower.contains("::slotted")
            || lower.contains("::part")
            || (strict
                && (lower.contains("::-webkit-")
                    || lower.contains("::-moz-")
                    || lower.contains(":-moz-")
                    || lower.contains(":-ms-")
                    || lower.contains(":-webkit-")))
            || part.contains('<')
            || part.contains('{')
            || part.contains('}')
            || part.contains('@')
        {
            continue;
        }
        parts.push(part.to_string());
    }
    if parts.is_empty() {
        return None;
    }
    let joined = parts.join(", ");
    if joined.len() > 2048 {
        None
    } else {
        Some(joined)
    }
}

fn split_css_top_level(s: &str, sep: u8) -> Vec<&str> {
    let bytes = s.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut quote = 0u8;
    let mut paren = 0i32;
    let mut bracket = 0i32;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == b'\\' {
                i += 1;
                if i < bytes.len() {
                    let ch = s[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
                continue;
            }
            if b == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = b;
            i += 1;
            continue;
        }
        if b == b'(' {
            paren += 1;
        } else if b == b')' {
            paren -= 1;
        } else if b == b'[' {
            bracket += 1;
        } else if b == b']' {
            bracket -= 1;
        } else if b == sep && paren == 0 && bracket == 0 {
            parts.push(&s[start..i]);
            start = i + 1;
        }
        i += 1;
    }
    parts.push(&s[start..]);
    parts
}

fn split_declarations(block: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    for item in split_css_top_level(block, b';') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        // Find the first colon outside quotes/parens.
        let bytes = item.as_bytes();
        let mut quote = 0u8;
        let mut paren = 0i32;
        let mut colon = None;
        let mut i = 0usize;
        while i < bytes.len() {
            let b = bytes[i];
            if quote != 0 {
                if b == quote {
                    quote = 0;
                }
                i += 1;
                continue;
            }
            if b == b'"' || b == b'\'' {
                quote = b;
                i += 1;
                continue;
            }
            if b == b'(' {
                paren += 1;
            } else if b == b')' {
                paren -= 1;
            } else if b == b':' && paren == 0 {
                colon = Some(i);
                break;
            }
            i += 1;
        }
        let Some(colon) = colon else { continue; };
        let prop = item[..colon].trim();
        let value = item[colon + 1..].trim();
        if prop.is_empty() || value.is_empty() {
            continue;
        }
        out.push((prop, value));
    }
    out
}

fn strip_important(value: &str) -> String {
    let mut s = value.trim().to_string();
    loop {
        let trimmed = s.trim_end();
        let lower = trimmed.to_ascii_lowercase();
        if !lower.ends_with("important") {
            break;
        }
        let cut = trimmed.len() - "important".len();
        let prefix = trimmed[..cut].trim_end();
        if let Some(stripped) = prefix.strip_suffix('!') {
            s = stripped.trim_end().to_string();
        } else {
            break;
        }
    }
    s
}

fn clean_css_value(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

/// True when the whole (lowercased) declaration value is one empty `url()`.
fn css_value_is_empty_url(lower: &str) -> bool {
    let trimmed = lower.trim();
    let Some(rest) = trimmed.strip_prefix("url(") else { return false; };
    let Some(close) = rest.find(')') else { return false; };
    let inner = rest[..close]
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .trim();
    inner.is_empty() && rest[close + 1..].trim().is_empty()
}

fn sanitize_declarations(
    block: &str,
    base: &str,
    source: &mut EpubSource,
    limits: &Limits,
    out: &mut OutputState,
    strict: bool,
) -> Result<String, FormatError> {
    let mut result = String::new();
    let mut count = 0usize;
    for (prop_raw, val_raw) in split_declarations(block) {
        count += 1;
        if count > 1024 {
            break;
        }
        let prop = prop_raw.trim().to_ascii_lowercase();
        if prop.is_empty()
            || prop.len() > 64
            || (strict && prop.starts_with('-'))
            || !prop
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            continue;
        }
        // CSS_001: EPUB stylesheets must not override text direction, which is
        // controlled by the document's `dir` / `xml:lang` metadata.
        if prop == "direction" || prop == "unicode-bidi" {
            continue;
        }
        let val = clean_css_value(&strip_important(val_raw));
        if val.is_empty() || val.len() > 4096 || val.contains('\\') {
            continue;
        }
        let lower = val.to_ascii_lowercase();
        // CSS_002: an empty url() is a null reference EPUBCheck flags.
        if css_value_is_empty_url(&lower) {
            continue;
        }
        if lower.contains("expression(")
            || lower.contains("javascript:")
            || lower.contains("vbscript:")
            || lower.contains("-moz-binding")
            || lower.contains("behavior:")
            || val.contains('{')
            || val.contains('}')
            || val.contains('<')
            || val.contains('@')
        {
            continue;
        }
        let Some(rewritten) = rewrite_css_urls(&val, base, ResourceKind::Image, source, limits, out)? else {
            continue;
        };
        let rewritten = rewritten.trim();
        if rewritten.is_empty() || !css_tokens_safe(rewritten, true) {
            continue;
        }
        result.push_str(&format!("{}: {}; ", prop, rewritten));
    }
    Ok(result)
}

fn sanitize_font_face(
    content: &str,
    base: &str,
    source: &mut EpubSource,
    limits: &Limits,
    out: &mut OutputState,
    strict: bool,
) -> Result<Option<String>, FormatError> {
    let mut family: Option<String> = None;
    let mut src: Option<String> = None;
    let mut extras: Vec<(String, String)> = Vec::new();
    for (prop_raw, val_raw) in split_declarations(content) {
        let prop = prop_raw.trim().to_ascii_lowercase();
        let val = clean_css_value(&strip_important(val_raw));
        if val.is_empty() {
            continue;
        }
        match prop.as_str() {
            "font-family" => {
                if family.is_none() && is_safe_font_family(&val) {
                    family = Some(val);
                }
            }
            "src" => {
                if src.is_none() {
                    src = sanitize_font_src(&val, base, source, limits, out, strict)?;
                }
            }
            "font-weight" | "font-style" | "font-display" | "unicode-range" | "font-stretch"
            | "font-feature-settings" | "font-variation-settings" => {
                let lower = val.to_ascii_lowercase();
                if !val.contains('\\')
                    && !lower.contains("url(")
                    && !lower.contains("expression(")
                    && !lower.contains("javascript:")
                    && !val.contains('{')
                    && !val.contains('}')
                    && !val.contains('<')
                    && val.len() <= 512
                    && css_tokens_safe(&val, false)
                {
                    extras.push((prop, val));
                }
            }
            _ => {}
        }
    }
    let (Some(fam), Some(src_val)) = (family, src) else { return Ok(None); };
    let mut body = format!("font-family: {}; ", fam);
    for (p, v) in extras {
        body.push_str(&format!("{}: {}; ", p, v));
    }
    body.push_str(&format!("src: {};", src_val));
    Ok(Some(body))
}

fn is_safe_font_family(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && !value.contains('\\')
        && !value.chars().any(|c| c.is_control() || matches!(c, ';' | '{' | '}' | '<' | '>' | '@'))
        && !value.to_ascii_lowercase().contains("url(")
        && css_tokens_safe(value, false)
}

fn sanitize_font_src(
    value: &str,
    base: &str,
    source: &mut EpubSource,
    limits: &Limits,
    out: &mut OutputState,
    strict: bool,
) -> Result<Option<String>, FormatError> {
    let mut kept: Vec<String> = Vec::new();
    for segment in split_css_top_level(value, b',') {
        let seg = segment.trim();
        if seg.is_empty() {
            continue;
        }
        if seg.contains('\\') {
            continue;
        }
        let lower = seg.to_ascii_lowercase();
        if !lower.starts_with("url(") && !lower.starts_with("local(") {
            continue;
        }
        // Drop deprecated local() fallbacks in strict mode; lenient mode keeps
        // safe system-font fallbacks alongside packaged font files.
        if lower.starts_with("local(") {
            if strict {
                continue;
            }
            let safe_local = seg.len() <= 256
                && !seg.to_ascii_lowercase().contains("expression(")
                && !seg.contains('<')
                && !seg.contains('\\')
                && css_tokens_safe(seg, false);
            if safe_local {
                kept.push(seg.to_string());
            }
            continue;
        }
        if lower.contains("expression(") || lower.contains("javascript:") || seg.contains('<') {
            continue;
        }
        let Some(rewritten) = rewrite_css_urls(seg, base, ResourceKind::Font, source, limits, out)? else {
            continue;
        };
        let rewritten = rewritten.trim();
        if rewritten.is_empty() || rewritten.len() > 512 {
            continue;
        }
        let lower_after = rewritten.to_ascii_lowercase();
        if lower_after.contains("http:")
            || lower_after.contains("https:")
            || lower_after.contains("data:")
            || !css_tokens_safe(rewritten, true)
        {
            continue;
        }
        kept.push(rewritten.to_string());
    }
    if kept.is_empty() {
        Ok(None)
    } else {
        Ok(Some(kept.join(", ")))
    }
}

fn rewrite_css_urls(
    value: &str,
    base: &str,
    kind: ResourceKind,
    source: &mut EpubSource,
    limits: &Limits,
    out: &mut OutputState,
) -> Result<Option<String>, FormatError> {
    let bytes = value.as_bytes();
    let mut result = String::with_capacity(value.len());
    let mut i = 0usize;
    let mut quote = 0u8;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            let ch = value[i..].chars().next().unwrap();
            result.push(ch);
            i += ch.len_utf8();
            if b == b'\\' {
                if i < bytes.len() {
                    let c2 = value[i..].chars().next().unwrap();
                    result.push(c2);
                    i += c2.len_utf8();
                }
                continue;
            }
            if b == quote {
                quote = 0;
            }
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = b;
            result.push(b as char);
            i += 1;
            continue;
        }
        if i + 4 <= bytes.len() && bytes[i..i + 4].eq_ignore_ascii_case(b"url(") {
            let mut j = i + 4;
            let mut q = 0u8;
            let mut closed = None;
            while j < bytes.len() {
                let c = bytes[j];
                if q != 0 {
                    if c == b'\\' {
                        j += 2;
                        continue;
                    }
                    if c == q {
                        q = 0;
                    }
                    j += 1;
                    continue;
                }
                if c == b'"' || c == b'\'' {
                    q = c;
                    j += 1;
                    continue;
                }
                if c == b')' {
                    closed = Some(j);
                    break;
                }
                j += 1;
            }
            let Some(close_idx) = closed else { return Ok(None); };
            let inner = value[i + 4..close_idx].trim();
            let unquoted = if inner.len() >= 2
                && ((inner.starts_with('"') && inner.ends_with('"'))
                    || (inner.starts_with('\'') && inner.ends_with('\'')))
            {
                &inner[1..inner.len() - 1]
            } else {
                inner
            };
            let Some(output_path) = resolve_css_target(unquoted.trim(), kind, base, source, limits, out)? else {
                return Ok(None);
            };
            result.push_str(&format!("url(\"../{}\")", output_path));
            i = close_idx + 1;
            continue;
        }
        let ch = value[i..].chars().next().unwrap();
        result.push(ch);
        i += ch.len_utf8();
    }
    Ok(Some(result))
}

fn resolve_css_target(
    raw: &str,
    kind: ResourceKind,
    base: &str,
    source: &mut EpubSource,
    limits: &Limits,
    out: &mut OutputState,
) -> Result<Option<String>, FormatError> {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > 1024 || raw.chars().any(|c| c.is_control()) {
        return Ok(None);
    }
    let lower = raw.to_ascii_lowercase();
    if raw.starts_with("//")
        || lower.starts_with("data:")
        || lower.starts_with("http:")
        || lower.starts_with("https:")
        || lower.starts_with("javascript:")
        || lower.starts_with("vbscript:")
        || lower.starts_with("file:")
        || is_forbidden_scheme(raw)
    {
        return Ok(None);
    }
    let (path_raw, _) = split_href(raw);
    if path_raw.is_empty() {
        return Ok(None);
    }
    let Ok(decoded) = percent_decode_str(path_raw).decode_utf8() else {
        return Ok(None);
    };
    if resolve_relative(base, &decoded).is_none() {
        return Ok(None);
    }
    let Some((resolved, _)) = source.resolve_manifest_reference(base, &decoded) else {
        return Ok(None);
    };
    register_binary_resource(source, limits, out, &resolved, kind)
}
