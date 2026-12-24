//! EPUB 2/3 reflowable reader with a bounded in-house ZIP/OPF/NCX/nav parser.
//! All archive I/O is capped and stays on the worker thread.

use uly_core::*;
use percent_encoding::percent_decode_str;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use zip::read::ZipFile;
use zip::{CompressionMethod, ZipArchive};

mod audit;
mod math_convert;
mod save;
mod svg;

pub struct ZipContainer {
    archive: ZipArchive<File>,
    names: HashSet<String>,
}

/// Bounded OCF container facts surfaced by the reading checkup. Mirrors the
/// cheap structural rules in EPUBCheck (PKG_006/007/010/025, OPF_060).
#[derive(Debug, Default, Clone)]
pub(crate) struct OcfFacts {
    pub has_mimetype: bool,
    pub mimetype_first: bool,
    pub mimetype_stored: bool,
    pub mimetype_content_ok: bool,
    pub duplicate_entries_folded: usize,
    pub spaces_in_names: usize,
    pub resources_in_meta_inf: usize,
}

impl ZipContainer {
    pub fn open(path: &Path, limits: &Limits) -> Result<Self, FormatError> {
        let file = File::open(path)?;
        let meta = file.metadata()?;
        if meta.len() > limits.archive_bytes_max {
            return Err(FormatError::InvalidArchive("file too large".into()));
        }
        let mut archive = ZipArchive::new(file).map_err(|e| FormatError::InvalidArchive(e.to_string()))?;
        if archive.len() > limits.archive_entries_max {
            return Err(FormatError::InvalidArchive("too many entries".into()));
        }
        let mut names = HashSet::new();
        let mut total: u64 = 0;
        for i in 0..archive.len() {
            let f = archive.by_index(i).map_err(|e| FormatError::InvalidArchive(e.to_string()))?;
            let name = f.name().map_err(|e| FormatError::InvalidArchive(e.to_string()))?.into_owned();
            let is_dir = f.is_dir() || name.ends_with('/');
            let check_name = name.trim_end_matches('/');
            if !valid_entry_name(check_name) {
                return Err(FormatError::InvalidArchive("unsafe entry name".into()));
            }
            if is_dir {
                continue;
            }
            if !f.is_file() {
                return Err(FormatError::InvalidArchive("non-regular entry".into()));
            }
            if f.encrypted() {
                return Err(FormatError::Encrypted);
            }
            if !matches!(f.compression(), CompressionMethod::Stored | CompressionMethod::Deflated) {
                return Err(FormatError::InvalidArchive("unsupported compression".into()));
            }
            let size = f.size();
            let csize = f.compressed_size();
            if size > 0 && csize == 0 {
                return Err(FormatError::InvalidArchive("invalid entry sizes".into()));
            }
            if csize > 0 && size > csize.saturating_mul(2000) {
                return Err(FormatError::InvalidArchive("suspicious compression ratio".into()));
            }
            total = total.saturating_add(size);
            if total > limits.archive_total_uncompressed_max {
                return Err(FormatError::InvalidArchive("archive expands beyond limit".into()));
            }
            if !names.insert(name) {
                return Err(FormatError::InvalidArchive("duplicate entry name".into()));
            }
        }
        Ok(Self { archive, names })
    }

    pub fn has_entry(&self, path: &str) -> bool {
        self.names.contains(path)
    }

    pub fn entry_size(&mut self, path: &str) -> Option<u64> {
        self.archive.by_name(path).ok().map(|f| f.size())
    }

    fn read_with_limit(&mut self, path: &str, cap: usize, limit_reads_to_cap: bool) -> Result<Vec<u8>, FormatError> {
        let file = self.archive.by_name(path).map_err(map_zip_error)?;
        let take = if limit_reads_to_cap { cap as u64 + 1 } else { cap as u64 };
        let mut limited = file.take(take);
        let mut buf = Vec::new();
        limited.read_to_end(&mut buf).map_err(|e| FormatError::InvalidArchive(e.to_string()))?;
        if limit_reads_to_cap && buf.len() > cap {
            return Err(FormatError::ResourceTooLarge);
        }
        Ok(buf)
    }

    pub fn read_capped(&mut self, path: &str, cap: usize) -> Result<Vec<u8>, FormatError> {
        self.read_with_limit(path, cap, true)
    }

    pub fn read_prefix(&mut self, path: &str, cap: usize) -> Result<Vec<u8>, FormatError> {
        self.read_with_limit(path, cap, false)
    }

    pub(crate) fn ocf_facts(&mut self) -> OcfFacts {
        let mut facts = OcfFacts::default();
        let mut seen: HashSet<String> = HashSet::new();
        let mut first = true;
        for i in 0..self.archive.len() {
            let Ok(file) = self.archive.by_index(i) else { continue };
            let Ok(name) = file.name() else { continue };
            let name = name.into_owned();
            if name.ends_with('/') {
                continue;
            }
            if name == "mimetype" {
                facts.has_mimetype = true;
                if first {
                    facts.mimetype_first = true;
                }
                facts.mimetype_stored = matches!(file.compression(), CompressionMethod::Stored);
            }
            first = false;
            if !seen.insert(name.to_lowercase()) {
                facts.duplicate_entries_folded = facts.duplicate_entries_folded.saturating_add(1);
            }
            if name.contains(' ') {
                facts.spaces_in_names = facts.spaces_in_names.saturating_add(1);
            }
            if let Some(leaf) = name.strip_prefix("META-INF/") {
                let leaf = leaf.to_ascii_lowercase();
                if !matches!(
                    leaf.as_str(),
                    "container.xml"
                        | "encryption.xml"
                        | "manifest.xml"
                        | "com.apple.ibooks.display-options.xml"
                ) {
                    facts.resources_in_meta_inf = facts.resources_in_meta_inf.saturating_add(1);
                }
            }
        }
        if facts.has_mimetype {
            if let Ok(bytes) = self.read_prefix("mimetype", 64) {
                facts.mimetype_content_ok = bytes == b"application/epub+zip";
            }
        }
        facts
    }

    /// Parse `META-INF/encryption.xml` and distinguish DRM from font obfuscation.
    pub(crate) fn read_encryption_info(&mut self, limits: &Limits) -> EncryptionInfo {
        let mut info = EncryptionInfo::default();
        let Ok(bytes) = self.read_capped("META-INF/encryption.xml", limits.xml_bytes_max) else {
            return info;
        };
        let text = String::from_utf8_lossy(&bytes);
        let lower = text.to_ascii_lowercase();
        if !lower.contains("encryptionmethod") && !lower.contains("cipherdata") && !lower.contains("encrypteddata") {
            return info;
        }
        let Ok(doc) = parse_xml_doc(&text) else {
            // Conservative fallback: malformed encryption metadata is treated as DRM.
            info.content_encrypted = true;
            return info;
        };
        let mut found_encrypted_data = false;
        for enc in doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == "EncryptedData") {
            found_encrypted_data = true;
            let alg = enc
                .descendants()
                .find(|n| n.is_element() && n.tag_name().name() == "EncryptionMethod")
                .and_then(|n| n.attribute("Algorithm"))
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let uri = enc
                .descendants()
                .find(|n| n.is_element() && n.tag_name().name() == "CipherReference")
                .and_then(|n| n.attribute("URI"));
            let font_kind = if alg == "http://www.idpf.org/2008/embedding" {
                Some(FontObfuscation::Idpf)
            } else if alg == "http://ns.adobe.com/pdf/enc#rc" {
                Some(FontObfuscation::Adobe)
            } else {
                None
            };
            let Some(font_kind) = font_kind else {
                info.content_encrypted = true;
                continue;
            };
            if let Some(uri) = uri {
                let trimmed = uri.trim();
                if let Ok(decoded) = percent_decode_str(trimmed).decode_utf8() {
                    let decoded = decoded.trim_start_matches('/');
                    if let Some(path) = resolve_relative("", decoded) {
                        if self.has_entry(&path) {
                            info.obfuscated_fonts.insert(path, font_kind);
                        }
                    }
                }
            }
        }
        if !found_encrypted_data && (lower.contains("encryptionmethod") || lower.contains("cipherdata")) {
            info.content_encrypted = true;
        }
        info
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FontObfuscation {
    Idpf,
    Adobe,
}

#[derive(Default)]
pub(crate) struct EncryptionInfo {
    pub(crate) content_encrypted: bool,
    pub(crate) obfuscated_fonts: HashMap<String, FontObfuscation>,
}

pub(crate) fn parse_xml_doc(text: &str) -> Result<roxmltree::Document<'_>, roxmltree::Error> {
    roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() },
    )
}

fn map_zip_error(e: zip::result::ZipError) -> FormatError {
    match e {
        zip::result::ZipError::InvalidPassword => FormatError::Encrypted,
        zip::result::ZipError::FileNotFound => FormatError::NotFound,
        zip::result::ZipError::UnsupportedArchive(msg) => {
            if msg == zip::result::ZipError::PASSWORD_REQUIRED {
                FormatError::Encrypted
            } else {
                FormatError::InvalidArchive(msg.into())
            }
        }
        other => FormatError::InvalidArchive(other.to_string()),
    }
}

fn valid_entry_name(name: &str) -> bool {
    if name.is_empty() || name.starts_with('/') || name.contains('\\') || name.contains('\0') {
        return false;
    }
    if name.chars().any(|c| c.is_control()) {
        return false;
    }
    name.split('/').all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

fn dir_of(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some((d, _)) => d,
        None => "",
    }
}

fn resolve_relative(base_file: &str, href_path: &str) -> Option<String> {
    if href_path.starts_with('/') || href_path.contains('\\') || href_path.contains('\0') {
        return None;
    }
    if href_path.chars().any(|c| c.is_control()) {
        return None;
    }
    let base_dir = dir_of(base_file);
    let mut stack: Vec<&str> = Vec::new();
    if !base_dir.is_empty() {
        for seg in base_dir.split('/') {
            if !seg.is_empty() {
                stack.push(seg);
            }
        }
    }
    for seg in href_path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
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

fn split_href(href: &str) -> (&str, Option<&str>) {
    let (before, frag) = match href.split_once('#') {
        Some((a, b)) => (a, Some(b)),
        None => (href, None),
    };
    let path = before.split('?').next().unwrap_or("");
    (path, frag)
}

fn decode_fragment(frag: Option<&str>) -> Option<String> {
    let f = frag?;
    let decoded = percent_decode_str(f).decode_utf8().ok()?;
    let decoded = decoded.trim();
    if decoded.is_empty() || decoded.chars().any(|c| c.is_control()) {
        return None;
    }
    Some(decoded.to_string())
}

#[derive(Debug, Clone)]
struct ManifestItem {
    id: String,
    media_type: String,
    properties: String,
}

#[derive(Debug, Clone)]
struct SectionEntry {
    archive_path: String,
    media_type: String,
}

#[derive(Debug, Clone)]
struct ResourceStore {
    archive_path: String,
    media_type: String,
    kind: ResourceKind,
}

#[derive(Debug, Clone, Copy, Default)]
struct OutlineStats {
    raw: usize,
    dropped_invalid: usize,
    truncated: bool,
}

impl OutlineStats {
    fn note_dropped_invalid(&mut self) {
        self.dropped_invalid = self.dropped_invalid.saturating_add(1);
    }
}

pub struct EpubSource {
    archive: ZipContainer,
    info: PublicationInfo,
    sections: Vec<SectionEntry>,
    path_to_section: HashMap<String, SectionId>,
    manifest: HashMap<String, ManifestItem>,
    /// Unique lowercase manifest path fallback for books with case-mismatched
    /// relative references (e.g. `images/cover.jpg` vs `Images/cover.jpg`).
    manifest_casefold: HashMap<String, String>,
    manifest_order: Vec<String>,
    obfuscated_fonts: HashMap<String, FontObfuscation>,
    resources: Vec<ResourceStore>,
    path_to_resource: HashMap<String, ResourceId>,
    opf_dir: String,
    reading_start: SectionId,
    /// First body-matter section (guide `text`/landmarks `bodymatter`), kept
    /// separately from the opening section so saved EPUB3 landmarks still
    /// point at body content rather than a cover page.
    body_start: SectionId,
    title_from_metadata: bool,
    author_from_metadata: bool,
    outline_raw: usize,
    outline_dropped_invalid: usize,
    outline_truncated: bool,
    // EPUB 3 conformance / cleanup audit facts collected while parsing the OPF.
    package_version: String,
    has_nav: bool,
    has_ncx: bool,
    has_guide: bool,
    has_dcterms_modified: bool,
    dcterms_modified_invalid: bool,
    missing_title: bool,
    missing_language: bool,
    duplicate_manifest_ids: usize,
    has_legacy_cover_meta: bool,
    spine_legacy_docs: usize,
    remote_manifest_items: usize,
    // OPF structure facts used by the EPUBCheck-inspired audit.
    missing_unique_identifier: bool,
    unresolved_spine_idrefs: usize,
    missing_manifest_files: usize,
    audit_cache: Option<EpubAudit>,
}

impl EpubSource {
    pub fn open(path: &Path, limits: &Limits) -> Result<Self, FormatError> {
        let mut archive = ZipContainer::open(path, limits)?;
        let encryption = archive.read_encryption_info(limits);
        if encryption.content_encrypted {
            return Err(FormatError::Encrypted);
        }

        // --- container.xml ---
        let container_bytes = archive
            .read_capped("META-INF/container.xml", limits.xml_bytes_max)
            .map_err(|_| FormatError::InvalidPackage("missing META-INF/container.xml".into()))?;
        let container_text = String::from_utf8_lossy(&container_bytes);
        let container_doc = parse_xml_doc(&container_text)
            .map_err(|e| FormatError::InvalidPackage(format!("container.xml: {e}")))?;
        let opf_href = container_doc
            .descendants()
            .find(|n| n.is_element() && n.tag_name().name() == "rootfile" && n.attribute("full-path").is_some())
            .and_then(|n| n.attribute("full-path"))
            .ok_or_else(|| FormatError::InvalidPackage("no rootfile".into()))?;
        let decoded_opf = percent_decode_str(opf_href)
            .decode_utf8()
            .map_err(|_| FormatError::InvalidPackage("bad OPF path encoding".into()))?;
        let opf_path = resolve_relative("", &decoded_opf)
            .ok_or_else(|| FormatError::InvalidPackage("unsafe OPF path".into()))?;
        if !archive.has_entry(&opf_path) {
            return Err(FormatError::InvalidPackage("OPF missing from archive".into()));
        }
        let opf_dir = dir_of(&opf_path).to_string();

        // --- OPF ---
        // Fixed-layout ("pre-paginated") books, including mixed books that only
        // mark individual spine items such as the cover, are accepted. The
        // content pipeline detects page viewports per section and exposes them
        // as fixed pages; books whose spine items have no viewport remain
        // readable through the normal reflow pipeline.
        let opf_bytes = archive.read_capped(&opf_path, limits.xml_bytes_max)?;
        let opf_text = String::from_utf8_lossy(&opf_bytes);
        let opf_doc = parse_xml_doc(&opf_text)
            .map_err(|e| FormatError::InvalidPackage(format!("OPF: {e}")))?;

        let mut title = String::new();
        let mut authors: Vec<String> = Vec::new();
        let mut language: Option<String> = None;
        let mut identifier: Option<String> = None;
        let mut has_dcterms_modified = false;
        let mut dcterms_modified_count = 0usize;
        let mut dcterms_modified_valid = true;
        let mut has_legacy_cover_meta = false;
        if let Some(metadata) = opf_doc.descendants().find(|n| n.is_element() && n.tag_name().name() == "metadata") {
            for node in metadata.children().filter(|n| n.is_element()) {
                let text = node.text().unwrap_or("").trim();
                if node.tag_name().name() == "meta" {
                    let property = node.attribute("property").unwrap_or("").trim();
                    if property.eq_ignore_ascii_case("dcterms:modified") && !text.is_empty() {
                        has_dcterms_modified = true;
                        dcterms_modified_count = dcterms_modified_count.saturating_add(1);
                        if !is_utc_timestamp(text) {
                            dcterms_modified_valid = false;
                        }
                    }
                    if node
                        .attribute("name")
                        .map(|name| name.trim().eq_ignore_ascii_case("cover"))
                        .unwrap_or(false)
                    {
                        has_legacy_cover_meta = true;
                    }
                }
                if text.is_empty() {
                    continue;
                }
                let text = truncate_chars(text, 512);
                match node.tag_name().name() {
                    "title" if title.is_empty() => title = text,
                    "creator" => {
                        if authors.len() < 32 && !authors.contains(&text) {
                            authors.push(text);
                        }
                    }
                    "language" if language.is_none() => language = Some(text),
                    "identifier" if identifier.is_none() => identifier = Some(text),
                    _ => {}
                }
            }
        }
        let title_from_metadata = !title.is_empty();
        let missing_title = title.trim().is_empty();
        let missing_language = language.as_deref().map(str::trim).unwrap_or("").is_empty();
        let dcterms_modified_invalid =
            dcterms_modified_count > 1 || (dcterms_modified_count > 0 && !dcterms_modified_valid);
        let author_from_metadata = !authors.is_empty();
        let unique_id = opf_doc
            .root_element()
            .attribute("unique-identifier")
            .map(|v| v.trim())
            .filter(|v| !v.is_empty());
        let missing_unique_identifier = match unique_id {
            Some(uid) => !opf_doc
                .descendants()
                .any(|n| n.is_element() && n.attribute("id") == Some(uid)),
            None => true,
        };
        if title.is_empty() {
            title = "Untitled".into();
        }

        // --- manifest ---
        let mut manifest: HashMap<String, ManifestItem> = HashMap::new();
        let mut manifest_order: Vec<String> = Vec::new();
        let mut by_id: HashMap<String, String> = HashMap::new();
        let mut remote_manifest_items = 0usize;
        let mut missing_manifest_files = 0usize;
        let mut has_ncx_declared = false;
        let mut seen_manifest_ids: HashSet<String> = HashSet::new();
        let mut duplicate_manifest_ids = 0usize;
        for item in opf_doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == "item") {
            let (Some(id), Some(href)) = (item.attribute("id"), item.attribute("href")) else {
                continue;
            };
            if !seen_manifest_ids.insert(id.to_string()) {
                duplicate_manifest_ids = duplicate_manifest_ids.saturating_add(1);
            }
            let media_type = item
                .attribute("media-type")
                .unwrap_or("")
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let properties = item.attribute("properties").unwrap_or("").to_string();
            if media_type == "application/x-dtbncx+xml" {
                has_ncx_declared = true;
            }
            let href_lower = href.trim().to_ascii_lowercase();
            if href_lower.starts_with("http://")
                || href_lower.starts_with("https://")
                || href_lower.starts_with("//")
            {
                remote_manifest_items = remote_manifest_items.saturating_add(1);
                continue;
            }
            let (path_raw, _) = split_href(href.trim());
            let Ok(decoded) = percent_decode_str(path_raw).decode_utf8() else {
                continue;
            };
            let Some(resolved) = resolve_relative(&opf_path, &decoded) else {
                continue;
            };
            if !archive.has_entry(&resolved) {
                missing_manifest_files = missing_manifest_files.saturating_add(1);
                continue;
            }
            by_id.insert(id.to_string(), resolved.clone());
            if !manifest.contains_key(&resolved) {
                manifest_order.push(resolved.clone());
            }
            manifest.insert(
                resolved,
                ManifestItem {
                    id: id.to_string(),
                    media_type,
                    properties,
                },
            );
        }

        let mut manifest_casefold: HashMap<String, String> = HashMap::new();
        let mut ambiguous_casefold: HashSet<String> = HashSet::new();
        for path in manifest.keys() {
            let lower = path.to_lowercase();
            if manifest_casefold.insert(lower.clone(), path.clone()).is_some() {
                ambiguous_casefold.insert(lower);
            }
        }
        for key in ambiguous_casefold {
            manifest_casefold.remove(&key);
        }

        // Cover documents are part of the reading order and are the default
        // opening page when present. Identify them from guide/landmark cover
        // references, manifest cover-image entries, and conventional names so
        // a cover marked linear="no" is still shown.
        let mut cover_paths: HashSet<String> = HashSet::new();
        for (path, item) in &manifest {
            if item.properties.split_whitespace().any(|p| p == "cover-image") {
                cover_paths.insert(path.clone());
            }
        }
        if let Some(guide) = opf_doc.descendants().find(|n| n.is_element() && n.tag_name().name() == "guide") {
            for reference in guide.children().filter(|n| n.is_element() && n.tag_name().name() == "reference") {
                if reference.attribute("type").unwrap_or("").eq_ignore_ascii_case("cover") {
                    if let Some(href) = reference.attribute("href") {
                        if let Some(resolved) = resolve_href_path(&opf_path, href) {
                            cover_paths.insert(resolved);
                        }
                    }
                }
            }
        }
        let nav_path = manifest_order
            .iter()
            .find(|p| {
                manifest
                    .get(*p)
                    .map(|m| m.properties.split_whitespace().any(|prop| prop == "nav"))
                    .unwrap_or(false)
            })
            .cloned();
        if let Some(nav_path) = nav_path.as_ref() {
            if let Ok(bytes) = archive.read_capped(nav_path, limits.xml_bytes_max) {
                let text = String::from_utf8_lossy(&bytes);
                if let Ok(doc) = parse_xml_doc(&text) {
                    for path in find_epub3_landmark_paths(&doc, nav_path, &["cover"]) {
                        cover_paths.insert(path);
                    }
                }
            }
        }

        // --- spine ---
        let mut candidates: Vec<(String, String)> = Vec::new(); // (archive_path, media_type)
        let mut spine_legacy_docs = 0usize;
        let mut unresolved_spine_idrefs = 0usize;
        if let Some(spine) = opf_doc.descendants().find(|n| n.is_element() && n.tag_name().name() == "spine") {
            for itemref in spine.children().filter(|n| n.is_element() && n.tag_name().name() == "itemref") {
                let Some(idref) = itemref.attribute("idref") else {
                    unresolved_spine_idrefs = unresolved_spine_idrefs.saturating_add(1);
                    continue;
                };
                if !by_id.contains_key(idref) {
                    unresolved_spine_idrefs = unresolved_spine_idrefs.saturating_add(1);
                }
                let Some(path) = by_id.get(idref) else {
                    continue;
                };
                let Some(item) = manifest.get(path) else {
                    continue;
                };
                let is_cover = spine_item_is_cover(path, &manifest, &cover_paths);
                if itemref.attribute("linear").map(|v| v.eq_ignore_ascii_case("no")).unwrap_or(false) && !is_cover {
                    continue;
                }
                let mt = item.media_type.as_str();
                if mt != "application/xhtml+xml" && mt != "image/svg+xml" {
                    spine_legacy_docs = spine_legacy_docs.saturating_add(1);
                }
                if !(mt == "application/xhtml+xml"
                    || mt == "text/html"
                    || mt == "application/x-dtbook+xml"
                    || mt == "image/svg+xml")
                {
                    continue;
                }
                // EPUB 3 `properties="nav"` documents in the spine are real
                // reading-order pages (typically the visible Contents page in
                // print-equivalent books). Keep them; the TOC is still exposed
                // through the reader's TOC panel as well.
                candidates.push((path.clone(), item.media_type.clone()));
            }
        }
        if candidates.is_empty() {
            return Err(FormatError::InvalidPackage("empty spine".into()));
        }
        let mut sections = Vec::new();
        let mut path_to_section = HashMap::new();
        for (idx, (path, media_type)) in candidates.into_iter().enumerate() {
            let id = SectionId(idx as u32);
            path_to_section.insert(path.clone(), id);
            sections.push(SectionEntry { archive_path: path, media_type });
        }

        // Opening starts at the cover page when the book has one, otherwise at
        // the first spine page. Body-matter landmarks/guide targets are kept
        // separately for saved EPUB3 navigation.
        let reading_start = sections
            .iter()
            .position(|s| spine_item_is_cover(&s.archive_path, &manifest, &cover_paths))
            .map(|idx| SectionId(idx as u32))
            .unwrap_or(SectionId(0));

        let default_body_start = sections
            .iter()
            .position(|s| !spine_item_is_cover(&s.archive_path, &manifest, &cover_paths))
            .map(|idx| SectionId(idx as u32))
            .unwrap_or(SectionId(0));
        let mut body_start = default_body_start;
        let mut body_from_guide = false;
        if let Some(guide) = opf_doc.descendants().find(|n| n.is_element() && n.tag_name().name() == "guide") {
            for reference in guide.children().filter(|n| n.is_element() && n.tag_name().name() == "reference") {
                let ty = reference.attribute("type").unwrap_or("").to_ascii_lowercase();
                if ty == "text" || ty == "bodymatter" {
                    if let Some(href) = reference.attribute("href") {
                        if let Some(resolved) = resolve_href_path(&opf_path, href) {
                            if let Some(id) = path_to_section.get(&resolved) {
                                body_start = *id;
                                body_from_guide = true;
                                break;
                            }
                        }
                    }
                }
            }
        }

        // --- TOC: EPUB3 nav document preferred; NCX fallback (best effort) ---
        let mut toc: Vec<TocItem> = Vec::new();
        let mut outline_stats = OutlineStats::default();
        let mut ncx_path: Option<String> = None;
        if let Some(spine) = opf_doc.descendants().find(|n| n.is_element() && n.tag_name().name() == "spine") {
            if let Some(toc_id) = spine.attribute("toc") {
                ncx_path = by_id.get(toc_id).cloned();
            }
        }
        if ncx_path.is_none() {
            ncx_path = manifest_order
                .iter()
                .find(|p| manifest.get(*p).map(|m| m.media_type == "application/x-dtbncx+xml").unwrap_or(false))
                .cloned();
        }
        if let Some(nav_path) = nav_path {
            if let Ok(bytes) = archive.read_capped(&nav_path, limits.xml_bytes_max) {
                let text = String::from_utf8_lossy(&bytes);
                if let Ok(doc) = parse_xml_doc(&text) {
                    let mut nav_toc = Vec::new();
                    let mut nav_stats = OutlineStats::default();
                    collect_epub3_nav_toc(
                        &doc,
                        &nav_path,
                        &path_to_section,
                        limits,
                        &mut nav_toc,
                        &mut nav_stats,
                    );
                    if !nav_toc.is_empty() {
                        toc = nav_toc;
                        outline_stats = nav_stats;
                    } else if nav_stats.raw > 0 || nav_stats.truncated {
                        outline_stats = nav_stats;
                    }
                    // Landmarks are parsed regardless of whether the TOC came from nav.
                    if !body_from_guide {
                        if let Some(start) = find_epub3_landmark_start(&doc, &nav_path, &path_to_section) {
                            body_start = start;
                        }
                    }
                }
            }
        }
        if toc.is_empty() {
            if let Some(ncx) = ncx_path.as_ref() {
                if let Ok(bytes) = archive.read_capped(ncx, limits.xml_bytes_max) {
                    let text = String::from_utf8_lossy(&bytes);
                    if let Ok(doc) = parse_xml_doc(&text) {
                        let dir = dir_of(&ncx).to_string();
                        let mut ncx_toc = Vec::new();
                        let mut ncx_stats = OutlineStats::default();
                        collect_ncx(&doc, &dir, &path_to_section, limits, &mut ncx_toc, &mut ncx_stats);
                        if !ncx_toc.is_empty() {
                            toc = ncx_toc;
                            outline_stats = ncx_stats;
                        } else if ncx_stats.raw > 0 || ncx_stats.truncated {
                            if outline_stats.raw == 0 && !outline_stats.truncated {
                                outline_stats = ncx_stats;
                            } else {
                                outline_stats.raw = outline_stats.raw.saturating_add(ncx_stats.raw);
                                outline_stats.dropped_invalid = outline_stats
                                    .dropped_invalid
                                    .saturating_add(ncx_stats.dropped_invalid);
                                outline_stats.truncated |= ncx_stats.truncated;
                            }
                        }
                    }
                }
            }
        }

        let package_version = opf_doc
            .root_element()
            .attribute("version")
            .unwrap_or("")
            .trim()
            .to_string();
        let has_nav = manifest_order.iter().any(|path| {
            manifest
                .get(path)
                .map(|item| item.properties.split_whitespace().any(|p| p == "nav"))
                .unwrap_or(false)
        });
        let has_ncx = has_ncx_declared
            || ncx_path.is_some()
            || manifest
                .values()
                .any(|item| item.media_type == "application/x-dtbncx+xml");
        let has_guide = opf_doc
            .descendants()
            .any(|n| n.is_element() && n.tag_name().name() == "guide");

        let info = PublicationInfo { title, authors, language, identifier, toc };
        Ok(Self {
            archive,
            info,
            sections,
            path_to_section,
            manifest,
            manifest_casefold,
            manifest_order,
            obfuscated_fonts: encryption.obfuscated_fonts,
            resources: Vec::new(),
            path_to_resource: HashMap::new(),
            opf_dir,
            reading_start,
            body_start,
            title_from_metadata,
            author_from_metadata,
            outline_raw: outline_stats.raw,
            outline_dropped_invalid: outline_stats.dropped_invalid,
            outline_truncated: outline_stats.truncated,
            package_version,
            has_nav,
            has_ncx,
            has_guide,
            has_dcterms_modified,
            dcterms_modified_invalid,
            missing_title,
            missing_language,
            duplicate_manifest_ids,
            has_legacy_cover_meta,
            spine_legacy_docs,
            remote_manifest_items,
            missing_unique_identifier,
            unresolved_spine_idrefs,
            missing_manifest_files,
            audit_cache: None,
        })
    }
}

/// Validate the EPUB 3 `dcterms:modified` syntax: `CCYY-MM-DDThh:mm:ssZ` in UTC.
fn is_utc_timestamp(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 20 {
        return false;
    }
    let digits_at = |idx: &[usize]| idx.iter().all(|&i| bytes[i].is_ascii_digit());
    if !(digits_at(&[0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18])
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'T'
        && bytes[13] == b':'
        && bytes[16] == b':'
        && bytes[19] == b'Z')
    {
        return false;
    }
    let num = |s: &str| s.parse::<u32>().ok();
    let Some(year) = num(&text[0..4]) else { return false; };
    let Some(month) = num(&text[5..7]) else { return false; };
    let Some(day) = num(&text[8..10]) else { return false; };
    let Some(hour) = num(&text[11..13]) else { return false; };
    let Some(minute) = num(&text[14..16]) else { return false; };
    let Some(second) = num(&text[17..19]) else { return false; };
    if year == 0 || !(1..=12).contains(&month) || hour > 23 || minute > 59 || second > 59 {
        return false;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=max_day).contains(&day)
}

fn resolve_toc_target(
    href: &str,
    base_path: &str,
    path_to_section: &HashMap<String, SectionId>,
) -> Option<(SectionId, Option<String>)> {
    let (path_raw, frag) = split_href(href.trim());
    let decoded = percent_decode_str(path_raw).decode_utf8().ok()?;
    let resolved = resolve_relative(base_path, &decoded)?;
    let section = *path_to_section.get(&resolved)?;
    Some((section, decode_fragment(frag)))
}

fn push_toc_item(
    title: &str,
    href: Option<&str>,
    base_path: &str,
    path_to_section: &HashMap<String, SectionId>,
    depth: usize,
    out: &mut Vec<TocItem>,
    stats: &mut OutlineStats,
) {
    stats.raw = stats.raw.saturating_add(1);
    if title.trim().is_empty() {
        stats.note_dropped_invalid();
        return;
    }
    let Some(href) = href else {
        stats.note_dropped_invalid();
        return;
    };
    let Some((section, fragment)) = resolve_toc_target(href, base_path, path_to_section) else {
        stats.note_dropped_invalid();
        return;
    };
    out.push(TocItem {
        title: truncate_chars(title, 200),
        section,
        fragment,
        depth: depth.min(u16::MAX as usize) as u16,
    });
}

fn collect_ncx(
    doc: &roxmltree::Document<'_>,
    base_dir: &str,
    path_to_section: &HashMap<String, SectionId>,
    limits: &Limits,
    out: &mut Vec<TocItem>,
    stats: &mut OutlineStats,
) {
    let base = format!("{base_dir}/__ncx__"); // dir_of(base) == base_dir

    fn process_point(
        node: roxmltree::Node<'_, '_>,
        base: &str,
        path_to_section: &HashMap<String, SectionId>,
        depth: usize,
        out: &mut Vec<TocItem>,
        stats: &mut OutlineStats,
    ) {
        let title = node
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == "navLabel")
            .map(nav_text)
            .unwrap_or_default();
        let href = node
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == "content")
            .and_then(|n| n.attribute("src"));
        push_toc_item(&title, href, base, path_to_section, depth, out, stats);
    }

    fn walk_children(
        node: roxmltree::Node<'_, '_>,
        base: &str,
        path_to_section: &HashMap<String, SectionId>,
        limits: &Limits,
        depth: usize,
        out: &mut Vec<TocItem>,
        stats: &mut OutlineStats,
    ) {
        let has_children = node
            .children()
            .any(|n| n.is_element() && n.tag_name().name() == "navPoint");
        if depth > limits.toc_depth_max {
            if has_children {
                stats.truncated = true;
            }
            return;
        }
        for child in node.children().filter(|n| n.is_element() && n.tag_name().name() == "navPoint") {
            if out.len() >= limits.toc_items_max {
                stats.truncated = true;
                return;
            }
            process_point(child, base, path_to_section, depth, out, stats);
            walk_children(child, base, path_to_section, limits, depth + 1, out, stats);
        }
    }

    fn find_roots<'a, 'input>(
        node: roxmltree::Node<'a, 'input>,
        roots: &mut Vec<roxmltree::Node<'a, 'input>>,
    ) {
        if node.is_element() && node.tag_name().name() == "navPoint" {
            roots.push(node);
            return;
        }
        for child in node.children() {
            find_roots(child, roots);
        }
    }

    let mut roots = Vec::new();
    find_roots(doc.root(), &mut roots);
    for root in roots {
        if out.len() >= limits.toc_items_max {
            stats.truncated = true;
            break;
        }
        process_point(root, &base, path_to_section, 0, out, stats);
        walk_children(root, &base, path_to_section, limits, 1, out, stats);
    }
}

fn node_is_hidden(node: roxmltree::Node<'_, '_>) -> bool {
    // EPUB3/HTML hidden attribute: presence means hidden. Also ignore aria-hidden="true"
    // as a conservative hint for nav entries.
    if node.attribute("hidden").is_some() {
        return true;
    }
    matches!(node.attribute("aria-hidden"), Some(v) if v.eq_ignore_ascii_case("true"))
}

fn collect_epub3_nav_toc(
    doc: &roxmltree::Document<'_>,
    nav_path: &str,
    path_to_section: &HashMap<String, SectionId>,
    limits: &Limits,
    out: &mut Vec<TocItem>,
    stats: &mut OutlineStats,
) {
    // Prefer <nav epub:type="toc">; fall back to any nav with "toc" token.
    let nav = doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "nav")
        .find(|n| {
            n.attribute(("http://www.idpf.org/2007/ops", "type"))
                .or_else(|| n.attribute("epub:type"))
                .map(|v| v.split_whitespace().any(|t| t.eq_ignore_ascii_case("toc")))
                .unwrap_or(false)
                || n.attribute("role")
                    .map(|v| v.split_whitespace().any(|t| t.eq_ignore_ascii_case("doc-toc")))
                    .unwrap_or(false)
        })
        .or_else(|| {
            doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == "nav").find(|n| {
                n.attribute("type").map(|v| v.to_ascii_lowercase().contains("toc")).unwrap_or(false)
            })
        });
    let Some(nav) = nav else {
        // Fallback: previous shallow behavior
        for a in doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == "a") {
            if node_is_hidden(a) {
                continue;
            }
            if out.len() >= limits.toc_items_max {
                stats.truncated = true;
                break;
            }
            let title = nav_text(a);
            push_toc_item(&title, a.attribute("href"), nav_path, path_to_section, 0, out, stats);
        }
        return;
    };

    fn walk_list(
        list: roxmltree::Node<'_, '_>,
        nav_path: &str,
        path_to_section: &HashMap<String, SectionId>,
        limits: &Limits,
        depth: usize,
        out: &mut Vec<TocItem>,
        stats: &mut OutlineStats,
    ) {
        if depth > limits.toc_depth_max {
            let has_entries = list.children().any(|n| {
                n.is_element()
                    && n.tag_name().name() == "li"
                    && !node_is_hidden(n)
            });
            if has_entries {
                stats.truncated = true;
            }
            return;
        }
        for li in list.children().filter(|n| n.is_element() && n.tag_name().name() == "li") {
            if node_is_hidden(li) {
                continue;
            }
            if out.len() >= limits.toc_items_max {
                stats.truncated = true;
                return;
            }
            // EPUB3 nav: li > a|span, plus optional nested ol
            if let Some(a) = li.children().find(|n| n.is_element() && n.tag_name().name() == "a") {
                if !node_is_hidden(a) {
                    let title = nav_text(a);
                    push_toc_item(&title, a.attribute("href"), nav_path, path_to_section, depth, out, stats);
                }
            } else if let Some(_span) = li.children().find(|n| n.is_element() && n.tag_name().name() == "span") {
                // heading-only node; ignore for now (no section target)
            }
            if let Some(ol) = li.children().find(|n| n.is_element() && n.tag_name().name() == "ol") {
                walk_list(ol, nav_path, path_to_section, limits, depth + 1, out, stats);
            }
        }
    }

    if let Some(ol) = nav.descendants().find(|n| n.is_element() && n.tag_name().name() == "ol") {
        walk_list(ol, nav_path, path_to_section, limits, 0, out, stats);
    } else {
        // no ol structure; shallow fallback within nav
        for a in nav.descendants().filter(|n| n.is_element() && n.tag_name().name() == "a") {
            if node_is_hidden(a) {
                continue;
            }
            if out.len() >= limits.toc_items_max {
                stats.truncated = true;
                break;
            }
            let title = nav_text(a);
            push_toc_item(&title, a.attribute("href"), nav_path, path_to_section, 0, out, stats);
        }
    }
}

fn resolve_href_path(base_file: &str, href: &str) -> Option<String> {
    let (path_raw, _) = split_href(href.trim());
    let decoded = percent_decode_str(path_raw).decode_utf8().ok()?;
    resolve_relative(base_file, &decoded)
}

fn has_cover_name(value: &str) -> bool {
    let lower = value.to_lowercase();
    lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|token| token == "cover" || token.contains("封面"))
}

fn spine_item_is_cover(
    path: &str,
    manifest: &HashMap<String, ManifestItem>,
    cover_paths: &HashSet<String>,
) -> bool {
    if cover_paths.contains(path) {
        return true;
    }
    if has_cover_name(path) {
        return true;
    }
    manifest
        .get(path)
        .map(|item| has_cover_name(&item.id))
        .unwrap_or(false)
}

fn find_epub3_landmark_paths(
    doc: &roxmltree::Document<'_>,
    nav_path: &str,
    wanted_types: &[&str],
) -> Vec<String> {
    let Some(nav) = doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "nav")
        .find(|n| {
            n.attribute(("http://www.idpf.org/2007/ops", "type"))
                .or_else(|| n.attribute("epub:type"))
                .map(|v| v.split_whitespace().any(|t| t.eq_ignore_ascii_case("landmarks")))
                .unwrap_or(false)
                || n.attribute("role").map(|v| v.eq_ignore_ascii_case("doc-landmarks")).unwrap_or(false)
        })
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for a in nav.descendants().filter(|n| n.is_element() && n.tag_name().name() == "a") {
        let epub_type = a
            .attribute(("http://www.idpf.org/2007/ops", "type"))
            .or_else(|| a.attribute("epub:type"))
            .unwrap_or("");
        let matches = epub_type
            .split_whitespace()
            .any(|t| wanted_types.iter().any(|w| t.eq_ignore_ascii_case(w)));
        if !matches {
            continue;
        }
        let Some(href) = a.attribute("href") else { continue; };
        if let Some(resolved) = resolve_href_path(nav_path, href) {
            out.push(resolved);
        }
    }
    out
}

fn find_epub3_landmark_start(
    doc: &roxmltree::Document<'_>,
    nav_path: &str,
    path_to_section: &HashMap<String, SectionId>,
) -> Option<SectionId> {
    for resolved in find_epub3_landmark_paths(doc, nav_path, &["bodymatter", "text", "start"]) {
        if let Some(id) = path_to_section.get(&resolved) {
            return Some(*id);
        }
    }
    None
}

fn nav_text(node: roxmltree::Node<'_, '_>) -> String {
    let mut out = String::new();
    for t in node.descendants().filter(|n| n.is_text()) {
        // MathML `<annotation>`/`<annotation-xml>` hold non-rendered fallback
        // payloads (for example TeX source); they are not visible label text.
        if t.ancestors().any(|a| {
            a.is_element()
                && matches!(a.tag_name().name(), "annotation" | "annotation-xml")
        }) {
            continue;
        }
        if let Some(text) = t.text() {
            // Preserve only the whitespace present in the source. Inventing a
            // space between adjacent text nodes splits inline MathML tokens
            // such as `<mi>k</mi><mi>x</mi>` into "k x".
            out.push_str(text);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(s: &str, max: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max {
            break;
        }
        out.push(ch);
    }
    out
}

impl EpubSource {
    fn manifest_path(&self, resolved: &str) -> Option<(String, String)> {
        if let Some(item) = self.manifest.get(resolved) {
            return Some((resolved.to_string(), item.media_type.clone()));
        }
        let fallback = self.manifest_casefold.get(&resolved.to_lowercase())?;
        let item = self.manifest.get(fallback)?;
        Some((fallback.clone(), item.media_type.clone()))
    }

    fn resolve_manifest_reference(&self, base_file: &str, decoded_href: &str) -> Option<(String, String)> {
        resolve_relative(base_file, decoded_href)
            .and_then(|resolved| self.manifest_path(&resolved))
            .or_else(|| {
                let opf_base = if self.opf_dir.is_empty() {
                    "package.opf".to_string()
                } else {
                    format!("{}/package.opf", self.opf_dir)
                };
                resolve_relative(&opf_base, decoded_href).and_then(|alt| self.manifest_path(&alt))
            })
    }
}

impl PublicationSource for EpubSource {
    fn info(&self) -> &PublicationInfo {
        &self.info
    }

    fn section_count(&self) -> usize {
        self.sections.len()
    }

    fn reading_start(&self) -> SectionId {
        self.reading_start
    }

    fn resolve_reference(&mut self, base: &ResourceBase, href: &str) -> ResolveOutcome {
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
        if resolve_relative(&base.0, &decoded).is_none() {
            return ResolveOutcome::Rejected;
        }
        let Some((resolved, mime)) = self.resolve_manifest_reference(&base.0, &decoded) else {
            return ResolveOutcome::Missing;
        };
        let kind = if image_mime_allowed(&mime) {
            ResourceKind::Image
        } else if mime == "text/css" {
            ResourceKind::Stylesheet
        } else if font_mime_allowed(&mime) {
            ResourceKind::Font
        } else {
            return ResolveOutcome::Rejected;
        };
        let id = if let Some(existing) = self.path_to_resource.get(&resolved) {
            *existing
        } else {
            let id = ResourceId(self.resources.len() as u32);
            if self.resources.len() >= 100_000 {
                return ResolveOutcome::Rejected;
            }
            self.resources.push(ResourceStore { archive_path: resolved.clone(), media_type: mime.clone(), kind });
            self.path_to_resource.insert(resolved.clone(), id);
            id
        };
        ResolveOutcome::Resource(ResourceRef { id, kind, media_type: mime, base: ResourceBase(resolved) })
    }

    fn resolve_link(&mut self, base: &ResourceBase, href: &str) -> LinkOutcome {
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
            if let Some(current) = self.path_to_section.get(&base.0) {
                return LinkOutcome::Section { section: *current, fragment };
            }
            return LinkOutcome::Missing;
        }
        let Ok(decoded) = percent_decode_str(path_raw).decode_utf8() else {
            return LinkOutcome::Missing;
        };
        let Some(resolved) = resolve_relative(&base.0, &decoded) else {
            return LinkOutcome::Missing;
        };
        match self.path_to_section.get(&resolved) {
            Some(id) => LinkOutcome::Section { section: *id, fragment },
            None => LinkOutcome::Missing,
        }
    }

    fn load_section_raw(&mut self, id: SectionId, limits: &Limits) -> Result<RawSection, FormatError> {
        let section = self.sections.get(id.0 as usize).ok_or(FormatError::NotFound)?.clone();
        let bytes = self.archive.read_capped(&section.archive_path, limits.xhtml_bytes_max)?;
        Ok(RawSection {
            section: id,
            base: ResourceBase(section.archive_path),
            media_type: section.media_type,
            bytes,
            language: self.info.language.clone(),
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
            base: ResourceBase(r.archive_path.clone()),
        })
    }

    fn read_resource_prefix(&mut self, res: &ResourceRef, cap: usize, complete: bool) -> Result<Vec<u8>, FormatError> {
        if complete {
            self.archive.read_capped(&res.base.0, cap)
        } else {
            self.archive.read_prefix(&res.base.0, cap)
        }
    }

    fn read_resource(&mut self, res: &ResourceRef, limits: &Limits) -> Result<Vec<u8>, FormatError> {
        let cap = match res.kind {
            ResourceKind::Image => limits.image_bytes_max,
            ResourceKind::Font => limits.font_bytes_max,
            ResourceKind::Stylesheet => limits.css_sheet_bytes_max,
            ResourceKind::Other => 4 * 1024 * 1024,
        };
        let mut bytes = self.archive.read_capped(&res.base.0, cap)?;
        if res.kind == ResourceKind::Font {
            if let Some(algorithm) = self.obfuscated_fonts.get(&res.base.0).copied() {
                // De-obfuscate in memory only; unusable/missing identifiers fall back to system fonts.
                if !save::deobfuscate_font(&mut bytes, algorithm, self.info.identifier.as_deref()) {
                    return Err(FormatError::NotFound);
                }
            }
        }
        Ok(bytes)
    }

    fn diagnostics(&mut self, limits: &Limits) -> Result<Option<SourceDiagnostics>, FormatError> {
        let audit = match &self.audit_cache {
            Some(audit) => audit.clone(),
            None => {
                let audit = audit::compute(self, limits);
                self.audit_cache = Some(audit.clone());
                audit
            }
        };
        Ok(Some(SourceDiagnostics {
            pages: Vec::new(),
            title_from_metadata: self.title_from_metadata,
            author_from_metadata: self.author_from_metadata,
            outline_raw: self.outline_raw,
            outline_dropped_invalid: self.outline_dropped_invalid,
            outline_truncated: self.outline_truncated,
            epub: Some(audit),
        }))
    }

    fn save_epub3(&mut self, limits: &Limits) -> Result<Vec<u8>, FormatError> {
        save::build_epub3(self, limits)
    }

    fn save_epub3_to_file(
        &mut self,
        path: &std::path::Path,
        limits: &Limits,
    ) -> Result<(), FormatError> {
        save::build_epub3_to_file(self, path, limits)
    }

    fn save_epub3_with_options(
        &mut self,
        limits: &Limits,
        options: &EpubCleanOptions,
    ) -> Result<Vec<u8>, FormatError> {
        save::build_epub3_with_options(self, limits, options)
    }

    fn save_epub3_to_file_with_options(
        &mut self,
        path: &std::path::Path,
        limits: &Limits,
        options: &EpubCleanOptions,
    ) -> Result<(), FormatError> {
        save::build_epub3_to_file_with_options(self, path, limits, options)
    }
}

// Keep imports used in all feature combinations.
#[allow(dead_code)]
fn _unused(_: Option<ZipFile<'_, File>>) {}
#[allow(dead_code)]
fn _opf_dir_use(s: &EpubSource) -> &str {
    &s.opf_dir
}

uly_format_api::export_format!(EpubSource);

#[cfg(test)]
mod tests {
    use super::nav_text;

    #[test]
    fn nav_text_ignores_mathml_annotations_and_preserves_inline_adjacency() {
        let xml = concat!(
            r#"<a xmlns="http://www.w3.org/1999/xhtml">"#,
            r#"<math xmlns="http://www.w3.org/1998/Math/MathML"><semantics><mrow><mi>k</mi><mi>x</mi></mrow>"#,
            r#"<annotation encoding="application/x-tex">kx</annotation></semantics></math>"#,
            r#" or <math xmlns="http://www.w3.org/1998/Math/MathML"><semantics><mi>y</mi>"#,
            r#"<annotation encoding="application/x-tex">y</annotation></semantics></math> and <em>text</em></a>"#,
        );
        let doc = roxmltree::Document::parse(xml).unwrap();
        assert_eq!(nav_text(doc.root_element()), "kx or y and text");
    }
}
