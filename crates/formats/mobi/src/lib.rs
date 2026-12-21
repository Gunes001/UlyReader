//! MOBI (Mobipocket) publication source.
//!
//! Supports DRM-free MOBI6 / PalmDOC books stored in a Palm database (`BOOK` +
//! `MOBI` or plain `TEXtREAd`): PalmDOC LZ77 or uncompressed text records,
//! EXTH metadata, `filepos` anchors/links, `recindex` images and
//! `<mbp:pagebreak>` chapter breaks. Text is split into reflowable HTML
//! sections and handed to the same normalize/sanitize pipeline as EPUB and
//! Markdown. KF8/AZW3, HUFF/CDIC compression and DRM-encrypted books are
//! rejected explicitly.

use uly_core::*;
use percent_encoding::percent_decode_str;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;

const PDB_HEADER_LEN: usize = 78;
const UNCOMPRESSED: u16 = 1;
const PALMDOC_LZ77: u16 = 2;
const HUFF_CDIC: u16 = 0x4448;
const NO_INDEX: u32 = 0xFFFF_FFFF;

#[derive(Debug, Clone, Copy)]
struct RecordRange {
    start: u64,
    end: u64,
}

impl RecordRange {
    fn len(self) -> u64 {
        self.end.saturating_sub(self.start)
    }
}

#[derive(Debug, Clone)]
struct ResourceStore {
    record: usize,
    rel: String,
    media_type: String,
    kind: ResourceKind,
}

pub struct MobiSource {
    info: PublicationInfo,
    file: File,
    records: Vec<RecordRange>,
    /// First record index after the text records (images/resources start here).
    records_end: usize,
    /// First image record; `recindex` values are 1-based offsets from here.
    first_image_index: Option<usize>,
    sections: Vec<String>,
    resources: Vec<ResourceStore>,
    record_to_resource: HashMap<usize, ResourceId>,
    /// Original decompressed-text byte offset -> section containing its anchor.
    filepos_sections: HashMap<usize, SectionId>,
}

impl MobiSource {
    pub fn open(path: &Path, limits: &Limits) -> Result<Self, FormatError> {
        let file = File::open(path)?;
        let file_len = file.metadata()?.len();
        if file_len > limits.archive_bytes_max {
            return Err(FormatError::ResourceTooLarge);
        }
        if file_len < PDB_HEADER_LEN as u64 {
            return Err(FormatError::InvalidDocument(
                "file is too small to be a Palm database".into(),
            ));
        }

        let mut pdb_header = [0u8; PDB_HEADER_LEN];
        read_exact_at_into(&file, 0, &mut pdb_header)?;
        let db_type = &pdb_header[60..64];
        let db_creator = &pdb_header[64..68];
        let is_book = db_type == b"BOOK" && db_creator == b"MOBI";
        let is_palmdoc = db_type == b"TEXtREAd";
        if !is_book && !is_palmdoc {
            return Err(FormatError::InvalidDocument(
                "unsupported Palm database type".into(),
            ));
        }

        let record_count = be_u16(&pdb_header, 76).unwrap_or(0) as usize;
        if record_count == 0 {
            return Err(FormatError::InvalidDocument(
                "Palm database contains no records".into(),
            ));
        }
        if record_count > limits.archive_entries_max {
            return Err(FormatError::ResourceTooLarge);
        }
        let table_len = record_count
            .checked_mul(8)
            .ok_or_else(|| FormatError::InvalidDocument("Palm record table is too large".into()))?;
        let table_end = PDB_HEADER_LEN
            .checked_add(table_len)
            .ok_or_else(|| FormatError::InvalidDocument("Palm record table is too large".into()))?;
        if table_end as u64 > file_len {
            return Err(FormatError::InvalidDocument(
                "truncated Palm record table".into(),
            ));
        }
        let table = read_exact_at(&file, PDB_HEADER_LEN as u64, table_len)?;
        let mut offsets: Vec<u64> = Vec::with_capacity(record_count);
        for i in 0..record_count {
            let off = be_u32(&table, i * 8).unwrap_or(0) as u64;
            if off > file_len {
                return Err(FormatError::InvalidDocument(
                    "record offset points past the end of the file".into(),
                ));
            }
            if off < table_end as u64 {
                return Err(FormatError::InvalidDocument(
                    "record offset points inside the Palm header".into(),
                ));
            }
            if let Some(&prev) = offsets.last() {
                if off < prev {
                    return Err(FormatError::InvalidDocument(
                        "record offsets are not in ascending order".into(),
                    ));
                }
            }
            offsets.push(off);
        }
        let mut records: Vec<RecordRange> = Vec::with_capacity(record_count);
        for i in 0..record_count {
            let start = offsets[i];
            let end = if i + 1 < record_count { offsets[i + 1] } else { file_len };
            records.push(RecordRange { start, end });
        }

        let rec0_len = records[0].len();
        if rec0_len > limits.metadata_bytes_max as u64 {
            return Err(FormatError::ResourceTooLarge);
        }
        let rec0 = read_exact_at(&file, records[0].start, rec0_len as usize)?;
        if rec0.len() < 16 {
            return Err(FormatError::InvalidDocument(
                "missing PalmDOC header in record 0".into(),
            ));
        }

        let compression = be_u16(&rec0, 0)
            .ok_or_else(|| FormatError::InvalidDocument("truncated PalmDOC header".into()))?;
        let text_length = be_u32(&rec0, 4).unwrap_or(0) as u64;
        let text_records = be_u16(&rec0, 8).unwrap_or(0) as usize;
        let record_size = be_u16(&rec0, 10).unwrap_or(0) as usize;
        let encryption = be_u16(&rec0, 12).unwrap_or(0);
        if encryption != 0 {
            return Err(FormatError::Encrypted);
        }
        match compression {
            UNCOMPRESSED | PALMDOC_LZ77 => {}
            HUFF_CDIC => {
                return Err(FormatError::NotImplemented(
                    "HUFF/CDIC 压缩的 MOBI".into(),
                ))
            }
            other => {
                return Err(FormatError::InvalidDocument(format!(
                    "unsupported PalmDOC compression type {other}"
                )))
            }
        }
        if text_length > limits.archive_total_uncompressed_max {
            return Err(FormatError::ResourceTooLarge);
        }
        if text_records == 0 {
            return Err(FormatError::InvalidDocument(
                "book contains no text records".into(),
            ));
        }
        if text_records > limits.archive_entries_max {
            return Err(FormatError::ResourceTooLarge);
        }

        let mut encoding: u32 = 1252;
        let mut first_content: usize = 1;
        let mut first_image_raw: u32 = NO_INDEX;
        let mut trailing_flags: u16 = 0;
        let mut full_name = String::new();
        let mut locale_language: Option<String> = None;
        let mut exth_meta = ExthMeta::default();

        if is_book {
            if rec0.len() < 24 || &rec0[16..20] != b"MOBI" {
                return Err(FormatError::InvalidDocument(
                    "missing MOBI header in record 0".into(),
                ));
            }
            let header_len = be_u32(&rec0, 0x14).unwrap_or(0) as usize;
            if header_len < 8 {
                return Err(FormatError::InvalidDocument(
                    "invalid MOBI header length".into(),
                ));
            }
            let header_end = 16usize
                .checked_add(header_len)
                .ok_or_else(|| FormatError::InvalidDocument("MOBI header length overflow".into()))?;
            if header_end > rec0.len() {
                return Err(FormatError::InvalidDocument(
                    "MOBI header extends past record 0".into(),
                ));
            }
            let field_u32 = |off: usize| -> Option<u32> {
                if off.checked_add(4).is_some_and(|end| end <= header_end) {
                    be_u32(&rec0, off)
                } else {
                    None
                }
            };
            let field_u16 = |off: usize| -> Option<u16> {
                if off.checked_add(2).is_some_and(|end| end <= header_end) {
                    be_u16(&rec0, off)
                } else {
                    None
                }
            };

            let version = field_u32(0x24).unwrap_or(6);
            if version == 8 {
                return Err(FormatError::NotImplemented("KF8/AZW3".into()));
            }
            encoding = field_u32(0x1c).unwrap_or(1252);
            if encoding != 1252 && encoding != 65001 {
                return Err(FormatError::InvalidDocument(format!(
                    "unsupported MOBI text encoding {encoding}"
                )));
            }

            // DRM: either the PalmDOC encryption type or a populated DRM table.
            if let (Some(drm_offset), Some(drm_count)) = (field_u32(0xa8), field_u32(0xac)) {
                let has_drm_table = drm_count != 0 && drm_count != NO_INDEX;
                let has_drm_offset = drm_offset != 0 && drm_offset != NO_INDEX;
                if has_drm_table || (has_drm_offset && drm_count == NO_INDEX) {
                    return Err(FormatError::Encrypted);
                }
            }

            if let Some(fc) = field_u16(0xc0) {
                if fc != 0 {
                    first_content = fc as usize;
                }
            }
            first_image_raw = field_u32(0x6c).unwrap_or(NO_INDEX);
            if header_len >= 0xE4 {
                trailing_flags = field_u16(0xf2).unwrap_or(0);
            }
            if let Some(lcid) = field_u32(0x5c) {
                locale_language = language_from_lcid(lcid);
            }

            let title_offset = field_u32(0x54).unwrap_or(0) as usize;
            let title_length = field_u32(0x58).unwrap_or(0) as usize;
            if title_offset != 0 {
                if let Some(end) = title_offset.checked_add(title_length) {
                    if end <= rec0.len() {
                        full_name = decode_simple(&rec0[title_offset..end], encoding);
                    }
                }
            }

            let exth_flags = field_u32(0x80).unwrap_or(0);
            let exth_offset = header_end;
            let magic_present = rec0
                .get(exth_offset..exth_offset.saturating_add(4))
                .map(|m| m == b"EXTH")
                .unwrap_or(false);
            if (exth_flags & 0x40) != 0 || magic_present {
                if let Some(exth_data) = rec0.get(exth_offset..) {
                    exth_meta = parse_exth(exth_data, encoding, limits)?;
                }
            }
        } else {
            // Plain PalmDOC: CP1252 text, no MOBI/EXTH header.
            if text_records.checked_add(1).is_none_or(|end| end > records.len()) {
                return Err(FormatError::InvalidDocument(
                    "text records extend past the end of the file".into(),
                ));
            }
        }

        let text_end = first_content
            .checked_add(text_records)
            .ok_or_else(|| FormatError::InvalidDocument("text record range overflow".into()))?;
        if text_end > records.len() {
            return Err(FormatError::InvalidDocument(
                "text records extend past the end of the file".into(),
            ));
        }

        let first_image_index = if is_book {
            if first_image_raw == NO_INDEX || first_image_raw == 0 {
                None
            } else {
                let idx = first_image_raw as usize;
                if idx >= text_end && idx < records.len() {
                    Some(idx)
                } else {
                    None
                }
            }
        } else if text_end < records.len() {
            Some(text_end)
        } else {
            None
        };
        let records_end = match first_image_index {
            Some(idx) => idx.max(text_end),
            None => records.len(),
        };

        // Decompress text records (bounded by the declared text length and limits).
        let rec_max = if record_size == 0 { 4096 } else { record_size };
        let max_compressed = (rec_max.saturating_mul(4)).max(64 * 1024);
        let mut raw_text: Vec<u8> = Vec::with_capacity((text_length as usize).min(1 << 20));
        let max_text = text_length.min(limits.archive_total_uncompressed_max) as usize;
        for i in 0..text_records {
            let remaining = max_text.saturating_sub(raw_text.len());
            if remaining == 0 {
                break;
            }
            let wanted = remaining.min(rec_max);
            let rec_idx = first_content + i;
            let range = *records
                .get(rec_idx)
                .ok_or_else(|| FormatError::InvalidDocument("missing text record".into()))?;
            let compressed = read_range_capped(&file, range, max_compressed, true)?;
            let trimmed = if trailing_flags != 0 {
                trim_trailing_entries(&compressed, trailing_flags)?
            } else {
                &compressed[..]
            };
            if compression == UNCOMPRESSED {
                let take = wanted.min(trimmed.len());
                raw_text.extend_from_slice(&trimmed[..take]);
            } else {
                let decompressed = decompress_palmdoc(trimmed, wanted)?;
                raw_text.extend_from_slice(&decompressed);
            }
            if raw_text.len() as u64 > limits.archive_total_uncompressed_max {
                return Err(FormatError::ResourceTooLarge);
            }
        }

        let text = decode_text(&raw_text, encoding);
        let preprocessed = preprocess_document(&text, &raw_text, encoding, limits)?;
        drop(raw_text);
        drop(text);

        let mut title = collapse_ws(full_name.trim_matches('\0'));
        if title.is_empty() {
            if let Some(updated) = exth_meta.updated_title {
                title = collapse_ws(updated.trim_matches('\0'));
            }
        }
        if title.is_empty() {
            let pdb_name = decode_simple(&pdb_header[..32], 1252);
            let pdb_name = pdb_name.split('\0').next().unwrap_or("").trim();
            if !pdb_name.is_empty() {
                title = collapse_ws(pdb_name);
            }
        }
        if title.is_empty() {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                title = collapse_ws(stem);
            }
        }
        if title.is_empty() {
            title = "Untitled".into();
        }
        let title = truncate_chars(&title, 512);

        let language = exth_meta.language.clone().or(locale_language);
        let identifier = exth_meta
            .asin
            .clone()
            .or_else(|| exth_meta.cde_content_key.clone());
        let info = PublicationInfo {
            title,
            authors: exth_meta.authors,
            language: language.clone(),
            identifier,
            toc: preprocessed.toc,
        };

        Ok(Self {
            info,
            file,
            records,
            records_end,
            first_image_index,
            sections: preprocessed.sections,
            resources: Vec::new(),
            record_to_resource: HashMap::new(),
            filepos_sections: preprocessed.filepos_sections,
        })
    }
}

impl PublicationSource for MobiSource {
    fn info(&self) -> &PublicationInfo {
        &self.info
    }

    fn section_count(&self) -> usize {
        self.sections.len()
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
        let Some(n) = parse_mobi_image_ref(&decoded) else {
            return ResolveOutcome::Rejected;
        };
        if n == 0 {
            return ResolveOutcome::Rejected;
        }
        let Some(first_image) = self.first_image_index else {
            return ResolveOutcome::Missing;
        };
        let Some(rec_idx) = first_image.checked_add(n - 1) else {
            return ResolveOutcome::Missing;
        };
        if rec_idx >= self.records.len() {
            return ResolveOutcome::Missing;
        }
        if rec_idx < self.records_end {
            return ResolveOutcome::Rejected;
        }

        if let Some(&id) = self.record_to_resource.get(&rec_idx) {
            if let Some(resource) = self.resources.get(id.0 as usize) {
                return ResolveOutcome::Resource(ResourceRef {
                    id,
                    kind: resource.kind,
                    media_type: resource.media_type.clone(),
                    base: ResourceBase(resource.rel.clone()),
                });
            }
        }

        let range = self.records[rec_idx];
        let sniff_len = (range.len().min(512)) as usize;
        let prefix = match read_exact_at(&self.file, range.start, sniff_len) {
            Ok(bytes) => bytes,
            Err(_) => return ResolveOutcome::Missing,
        };
        let Some(mime) = sniff_image_mime(&prefix) else {
            return ResolveOutcome::Rejected;
        };
        if !image_mime_allowed(mime) {
            return ResolveOutcome::Rejected;
        }
        if self.resources.len() >= 100_000 {
            return ResolveOutcome::Rejected;
        }
        let id = ResourceId(self.resources.len() as u32);
        let rel = format!("mobi-image/{n}");
        self.resources.push(ResourceStore {
            record: rec_idx,
            rel: rel.clone(),
            media_type: mime.to_string(),
            kind: ResourceKind::Image,
        });
        self.record_to_resource.insert(rec_idx, id);
        ResolveOutcome::Resource(ResourceRef {
            id,
            kind: ResourceKind::Image,
            media_type: mime.to_string(),
            base: ResourceBase(rel),
        })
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
        if path_raw.is_empty() {
            let Some(fragment) = decode_fragment(frag) else {
                return LinkOutcome::Missing;
            };
            if let Some(target) = parse_filepos_fragment(&fragment) {
                return match self.filepos_sections.get(&target) {
                    Some(&section) => LinkOutcome::Section {
                        section,
                        fragment: Some(format!("filepos-{target}")),
                    },
                    None => LinkOutcome::Missing,
                };
            }
            let section = parse_section_filename(base.0.trim()).unwrap_or(0);
            if section >= self.sections.len() {
                return LinkOutcome::Missing;
            }
            return LinkOutcome::Section {
                section: SectionId(section as u32),
                fragment: Some(fragment),
            };
        }
        let Ok(decoded) = percent_decode_str(path_raw).decode_utf8() else {
            return LinkOutcome::Missing;
        };
        let mut normalized = decoded.trim();
        while let Some(rest) = normalized.strip_prefix("./") {
            normalized = rest;
        }
        let Some(idx) = parse_section_filename(normalized) else {
            return LinkOutcome::Missing;
        };
        if idx >= self.sections.len() {
            return LinkOutcome::Missing;
        }
        LinkOutcome::Section {
            section: SectionId(idx as u32),
            fragment: decode_fragment(frag),
        }
    }

    fn load_section_raw(&mut self, id: SectionId, _limits: &Limits) -> Result<RawSection, FormatError> {
        let section = self
            .sections
            .get(id.0 as usize)
            .ok_or(FormatError::NotFound)?;
        Ok(RawSection {
            section: id,
            base: ResourceBase(format!("mobi-{}.html", id.0)),
            media_type: "text/html".into(),
            bytes: section.as_bytes().to_vec(),
            language: self.info.language.clone(),
        })
    }

    fn resource_media_type(&self, id: ResourceId) -> Option<String> {
        self.resources
            .get(id.0 as usize)
            .map(|r| r.media_type.clone())
    }

    fn resource_ref(&self, id: ResourceId) -> Option<ResourceRef> {
        let r = self.resources.get(id.0 as usize)?;
        Some(ResourceRef {
            id,
            kind: r.kind,
            media_type: r.media_type.clone(),
            base: ResourceBase(r.rel.clone()),
        })
    }

    fn read_resource_prefix(
        &mut self,
        res: &ResourceRef,
        cap: usize,
        complete: bool,
    ) -> Result<Vec<u8>, FormatError> {
        let resource = self
            .resources
            .get(res.id.0 as usize)
            .ok_or(FormatError::NotFound)?;
        let range = *self
            .records
            .get(resource.record)
            .ok_or(FormatError::NotFound)?;
        read_range_capped(&self.file, range, cap, complete)
    }

    fn read_resource(&mut self, res: &ResourceRef, limits: &Limits) -> Result<Vec<u8>, FormatError> {
        let cap = match res.kind {
            ResourceKind::Image => limits.image_bytes_max,
            ResourceKind::Font => limits.font_bytes_max,
            ResourceKind::Stylesheet => limits.css_sheet_bytes_max,
            ResourceKind::Other => 4 * 1024 * 1024,
        };
        let resource = self
            .resources
            .get(res.id.0 as usize)
            .ok_or(FormatError::NotFound)?;
        let range = *self
            .records
            .get(resource.record)
            .ok_or(FormatError::NotFound)?;
        read_range_capped(&self.file, range, cap, true)
    }
}

// ---------------------------------------------------------------------------
// Low-level file / record helpers
// ---------------------------------------------------------------------------

fn read_exact_at(file: &File, offset: u64, len: usize) -> Result<Vec<u8>, FormatError> {
    let mut buf = vec![0u8; len];
    read_exact_at_into(file, offset, &mut buf)?;
    Ok(buf)
}

fn read_exact_at_into(file: &File, offset: u64, buf: &mut [u8]) -> Result<(), FormatError> {
    let mut read = 0usize;
    while read < buf.len() {
        let n = file.read_at(&mut buf[read..], offset + read as u64)?;
        if n == 0 {
            return Err(FormatError::InvalidDocument(
                "unexpected end of file".into(),
            ));
        }
        read += n;
    }
    Ok(())
}

fn read_range_capped(
    file: &File,
    range: RecordRange,
    cap: usize,
    complete: bool,
) -> Result<Vec<u8>, FormatError> {
    let len = range.len();
    let take = if complete {
        if len > cap as u64 {
            return Err(FormatError::ResourceTooLarge);
        }
        len as usize
    } else {
        len.min(cap as u64) as usize
    };
    read_exact_at(file, range.start, take)
}

fn be_u16(data: &[u8], off: usize) -> Option<u16> {
    let bytes = data.get(off..off.checked_add(2)?)?;
    Some(u16::from_be_bytes([bytes[0], bytes[1]]))
}

fn be_u32(data: &[u8], off: usize) -> Option<u32> {
    let bytes = data.get(off..off.checked_add(4)?)?;
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

// ---------------------------------------------------------------------------
// Text decompression / decoding
// ---------------------------------------------------------------------------

/// PalmDOC LZ77 decompression of one text record, stopping at `limit` bytes.
fn decompress_palmdoc(input: &[u8], limit: usize) -> Result<Vec<u8>, FormatError> {
    let mut out: Vec<u8> = Vec::with_capacity(limit.min(input.len().saturating_mul(2)).min(1 << 20));
    let mut i = 0usize;
    while i < input.len() && out.len() < limit {
        let c = input[i];
        i += 1;
        match c {
            0x00 | 0x09..=0x7f => out.push(c),
            0x01..=0x08 => {
                let n = c as usize;
                if i + n > input.len() {
                    return Err(FormatError::InvalidDocument(
                        "truncated literal run in PalmDOC record".into(),
                    ));
                }
                let take = n.min(limit - out.len());
                out.extend_from_slice(&input[i..i + take]);
                i += n;
            }
            0x80..=0xbf => {
                if i >= input.len() {
                    return Err(FormatError::InvalidDocument(
                        "truncated back-reference in PalmDOC record".into(),
                    ));
                }
                let c2 = input[i];
                i += 1;
                let pair = ((c as usize) << 8) | c2 as usize;
                let dist = (pair >> 3) & 0x7ff;
                let count = (pair & 7) + 3;
                if dist == 0 || dist > out.len() {
                    return Err(FormatError::InvalidDocument(
                        "invalid back-reference in PalmDOC record".into(),
                    ));
                }
                let take = count.min(limit - out.len());
                for _ in 0..take {
                    let b = out[out.len() - dist];
                    out.push(b);
                }
            }
            0xc0..=0xff => {
                if out.len() < limit {
                    out.push(b' ');
                }
                if out.len() < limit {
                    out.push(c ^ 0x80);
                }
            }
        }
    }
    Ok(out)
}

/// Remove MOBI trailing data entries and multibyte overlap bytes from a text record.
fn trim_trailing_entries(record: &[u8], flags: u16) -> Result<&[u8], FormatError> {
    let mut data = record;
    let mut trailer_bits = flags >> 1;
    while trailer_bits != 0 {
        if trailer_bits & 1 != 0 {
            if data.len() < 4 {
                return Err(FormatError::InvalidDocument(
                    "invalid trailing data entry in MOBI record".into(),
                ));
            }
            let tail = &data[data.len() - 4..];
            let mut num = 0usize;
            for &v in tail {
                if v & 0x80 != 0 {
                    num = 0;
                }
                num = (num << 7) | (v & 0x7f) as usize;
            }
            if num == 0 || num > data.len() {
                return Err(FormatError::InvalidDocument(
                    "invalid trailing data entry size in MOBI record".into(),
                ));
            }
            data = &data[..data.len() - num];
        }
        trailer_bits >>= 1;
    }
    if flags & 1 != 0 {
        if data.is_empty() {
            return Err(FormatError::InvalidDocument(
                "missing multibyte overlap bytes in MOBI record".into(),
            ));
        }
        let n = (data[data.len() - 1] as usize & 0x03) + 1;
        if n > data.len() {
            return Err(FormatError::InvalidDocument(
                "invalid multibyte overlap size in MOBI record".into(),
            ));
        }
        data = &data[..data.len() - n];
    }
    Ok(data)
}

fn decode_simple(bytes: &[u8], encoding: u32) -> String {
    decode_text(bytes, encoding)
}

/// Decode the concatenated text stream to UTF-8.
fn decode_text(raw: &[u8], encoding: u32) -> String {
    if encoding == 65001 {
        if let Ok(valid) = std::str::from_utf8(raw) {
            return valid.to_owned();
        }
        let mut out = String::with_capacity(raw.len());
        let mut i = 0usize;
        while i < raw.len() {
            match std::str::from_utf8(&raw[i..]) {
                Ok(valid) => {
                    out.push_str(valid);
                    break;
                }
                Err(err) => {
                    let good = err.valid_up_to();
                    if good > 0 {
                        if let Ok(valid) = std::str::from_utf8(&raw[i..i + good]) {
                            out.push_str(valid);
                            i += good;
                        }
                    }
                    if i < raw.len() {
                        out.push('\u{FFFD}');
                        i += 1;
                    }
                }
            }
        }
        out
    } else {
        let mut out = String::with_capacity(raw.len());
        for &b in raw {
            out.push(cp1252_char(b));
        }
        out
    }
}

/// Map sparse `filepos` raw-byte targets to decoded UTF-8 string offsets.
/// Computing only the requested positions avoids an 8-byte-per-input-byte
/// index for the whole book during open.
fn map_byte_targets(raw: &[u8], encoding: u32, targets: &BTreeSet<usize>) -> HashMap<usize, usize> {
    let mut map = HashMap::with_capacity(targets.len());
    if targets.is_empty() {
        return map;
    }
    let mut remaining = targets.iter().copied().peekable();
    let mut out = 0usize;
    let mut i = 0usize;
    if encoding == 65001 {
        while i < raw.len() {
            match std::str::from_utf8(&raw[i..]) {
                Ok(valid) => {
                    for ch in valid.chars() {
                        let next = i + ch.len_utf8();
                        while let Some(&target) = remaining.peek() {
                            if target < next {
                                map.insert(target, out);
                                remaining.next();
                            } else {
                                break;
                            }
                        }
                        out += ch.len_utf8();
                        i = next;
                    }
                    break;
                }
                Err(err) => {
                    let good = err.valid_up_to();
                    if good > 0 {
                        if let Ok(valid) = std::str::from_utf8(&raw[i..i + good]) {
                            for ch in valid.chars() {
                                let next = i + ch.len_utf8();
                                while let Some(&target) = remaining.peek() {
                                    if target < next {
                                        map.insert(target, out);
                                        remaining.next();
                                    } else {
                                        break;
                                    }
                                }
                                out += ch.len_utf8();
                                i = next;
                            }
                        }
                    }
                    if i < raw.len() {
                        while let Some(&target) = remaining.peek() {
                            if target <= i {
                                map.insert(target, out);
                                remaining.next();
                            } else {
                                break;
                            }
                        }
                        out += '\u{FFFD}'.len_utf8();
                        i += 1;
                    }
                }
            }
        }
    } else {
        for &b in raw {
            while let Some(&target) = remaining.peek() {
                if target <= i {
                    map.insert(target, out);
                    remaining.next();
                } else {
                    break;
                }
            }
            out += cp1252_char(b).len_utf8();
            i += 1;
        }
    }
    for target in remaining {
        if target == raw.len() {
            map.insert(target, out);
        }
    }
    map
}

fn cp1252_char(b: u8) -> char {
    match b {
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x83 => '\u{0192}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{02C6}',
        0x89 => '\u{2030}',
        0x8A => '\u{0160}',
        0x8B => '\u{2039}',
        0x8C => '\u{0152}',
        0x8E => '\u{017D}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x98 => '\u{02DC}',
        0x99 => '\u{2122}',
        0x9A => '\u{0161}',
        0x9B => '\u{203A}',
        0x9C => '\u{0153}',
        0x9E => '\u{017E}',
        0x9F => '\u{0178}',
        0x81 | 0x8D | 0x8F | 0x90 | 0x9D => '\u{FFFD}',
        _ => char::from_u32(b as u32).unwrap_or('\u{FFFD}'),
    }
}

// ---------------------------------------------------------------------------
// EXTH metadata
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct ExthMeta {
    authors: Vec<String>,
    asin: Option<String>,
    cde_content_key: Option<String>,
    updated_title: Option<String>,
    language: Option<String>,
}

fn parse_exth(data: &[u8], encoding: u32, limits: &Limits) -> Result<ExthMeta, FormatError> {
    let mut meta = ExthMeta::default();
    if data.len() < 12 || &data[..4] != b"EXTH" {
        return Ok(meta);
    }
    let declared_len = be_u32(data, 4).unwrap_or(0) as usize;
    let count = be_u32(data, 8).unwrap_or(0) as usize;
    if count > limits.archive_entries_max {
        return Err(FormatError::ResourceTooLarge);
    }
    if declared_len < 12 {
        return Ok(meta);
    }
    let end = declared_len.min(data.len());
    let mut pos = 12usize;
    for _ in 0..count {
        if pos.checked_add(8).is_none_or(|p| p > end) {
            break;
        }
        let typ = be_u32(data, pos).unwrap_or(0);
        let size = be_u32(data, pos + 4).unwrap_or(0) as usize;
        if size < 8 || pos.checked_add(size).is_none_or(|p| p > end) {
            break;
        }
        let content = &data[pos + 8..pos + size];
        pos += size;
        match typ {
            100 => {
                let raw = decode_simple(content, encoding);
                let name = collapse_ws(raw.trim_matches('\0'));
                if !name.is_empty() && meta.authors.len() < 32 && !meta.authors.contains(&name) {
                    meta.authors.push(truncate_chars(&name, 512));
                }
            }
            113 => {
                if meta.asin.is_none() {
                    let raw = decode_simple(content, encoding);
                    let value = collapse_ws(raw.trim_matches('\0'));
                    if !value.is_empty() {
                        meta.asin = Some(truncate_chars(&value, 512));
                    }
                }
            }
            504 => {
                if meta.cde_content_key.is_none() {
                    let raw = decode_simple(content, encoding);
                    let value = collapse_ws(raw.trim_matches('\0'));
                    if !value.is_empty() {
                        meta.cde_content_key = Some(truncate_chars(&value, 512));
                    }
                }
            }
            503 => {
                if meta.updated_title.is_none() {
                    let raw = decode_simple(content, encoding);
                    let value = collapse_ws(raw.trim_matches('\0'));
                    if !value.is_empty() {
                        meta.updated_title = Some(truncate_chars(&value, 512));
                    }
                }
            }
            524 if meta.language.is_none() => {
                let raw = decode_simple(content, encoding);
                if let Some(lang) = clean_language(&raw) {
                    meta.language = Some(lang);
                }
            }
            _ => {}
        }
    }
    Ok(meta)
}

fn clean_language(raw: &str) -> Option<String> {
    let lang = raw.trim_matches('\0').trim();
    if lang.is_empty() || lang.len() > 64 {
        return None;
    }
    if lang
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        Some(lang.to_string())
    } else {
        None
    }
}

fn language_from_lcid(lcid: u32) -> Option<String> {
    let id = (lcid & 0xffff) as u16;
    let lang = match id {
        0x0409 => "en",
        0x0809 => "en-GB",
        0x0c09 => "en-AU",
        0x1009 => "en-CA",
        0x0804 => "zh-CN",
        0x0404 => "zh-TW",
        0x0c04 => "zh-HK",
        0x1004 => "zh-SG",
        0x0411 => "ja",
        0x0412 => "ko",
        0x040a => "es",
        0x080a => "es-MX",
        0x040c => "fr",
        0x080c => "fr-BE",
        0x0c0c => "fr-CA",
        0x100c => "fr-CH",
        0x0407 => "de",
        0x0807 => "de-CH",
        0x0c07 => "de-AT",
        0x0410 => "it",
        0x0810 => "it-CH",
        0x0416 => "pt-BR",
        0x0816 => "pt",
        0x0419 => "ru",
        0x041d => "sv",
        0x041f => "tr",
        0x0415 => "pl",
        0x040e => "hu",
        0x0405 => "cs",
        0x040d => "he",
        0x0401 => "ar",
        0x041e => "th",
        0x042a => "vi",
        0x0413 => "nl",
        0x0813 => "nl-BE",
        0x0406 => "da",
        0x040b => "fi",
        0x0408 => "el",
        0x0402 => "bg",
        0x0418 => "ro",
        0x0422 => "uk",
        _ => return None,
    };
    Some(lang.to_string())
}

// ---------------------------------------------------------------------------
// Document preprocessing (page breaks, filepos, recindex, headings)
// ---------------------------------------------------------------------------

struct Preprocessed {
    sections: Vec<String>,
    toc: Vec<TocItem>,
    filepos_sections: HashMap<usize, SectionId>,
}

fn preprocess_document(
    text: &str,
    raw: &[u8],
    encoding: u32,
    limits: &Limits,
) -> Result<Preprocessed, FormatError> {
    let segments = split_pagebreaks(text);
    let mut raw_sections: Vec<(usize, usize)> = Vec::new();
    for (start, end) in segments {
        let slice = text.get(start..end).unwrap_or("");
        if slice.trim().is_empty() {
            continue;
        }
        if raw_sections.len() >= limits.archive_entries_max {
            return Err(FormatError::ResourceTooLarge);
        }
        raw_sections.push((start, end));
    }
    if raw_sections.is_empty() {
        return Err(FormatError::InvalidDocument(
            "book contains no readable content".into(),
        ));
    }

    let mut targets: BTreeSet<usize> = BTreeSet::new();
    for &(start, end) in &raw_sections {
        if let Some(slice) = text.get(start..end) {
            collect_filepos_targets(slice, &mut targets);
        }
    }

    let mut anchors: Vec<Vec<(usize, usize)>> = vec![Vec::new(); raw_sections.len()];
    let mut filepos_sections: HashMap<usize, SectionId> = HashMap::new();
    let target_map = map_byte_targets(raw, encoding, &targets);
    for &target in &targets {
        // A filepos beyond the decompressed text cannot point at any anchor.
        let Some(&string_pos) = target_map.get(&target) else {
            continue;
        };
        let mut chosen = raw_sections.len() - 1;
        for (idx, &(_s, end)) in raw_sections.iter().enumerate() {
            if string_pos < end {
                chosen = idx;
                break;
            }
        }
        let (sec_start, sec_end) = raw_sections[chosen];
        let mut pos = string_pos.clamp(sec_start, sec_end);
        while pos > sec_start && !text.is_char_boundary(pos) {
            pos -= 1;
        }
        anchors[chosen].push((pos - sec_start, target));
        filepos_sections.insert(target, SectionId(chosen as u32));
    }

    let mut slugger = Slugger::default();
    for &target in &targets {
        slugger.reserve(&format!("filepos-{target}"));
    }

    let mut sections: Vec<String> = Vec::with_capacity(raw_sections.len());
    let mut toc: Vec<TocItem> = Vec::new();
    let mut total_bytes = 0u64;
    for (idx, &(start, end)) in raw_sections.iter().enumerate() {
        let raw_section = text.get(start..end).unwrap_or("");
        let anchored = insert_anchors(raw_section, &anchors[idx]);
        let rewritten = rewrite_section_tags(
            &anchored,
            SectionId(idx as u32),
            &mut slugger,
            limits,
            &mut toc,
        );
        let bytes_len = rewritten.len();
        if bytes_len > limits.xhtml_bytes_max {
            return Err(FormatError::ResourceTooLarge);
        }
        total_bytes += bytes_len as u64;
        if total_bytes > limits.archive_total_uncompressed_max {
            return Err(FormatError::ResourceTooLarge);
        }
        sections.push(rewritten);
    }

    Ok(Preprocessed {
        sections,
        toc,
        filepos_sections,
    })
}

/// Split the text stream on `<mbp:pagebreak ...>` tags.
fn split_pagebreaks(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut segments = Vec::new();
    let mut seg_start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            if let Some(end) = pagebreak_tag_end(text, i) {
                segments.push((seg_start, i));
                seg_start = end;
                i = end;
                continue;
            }
        }
        i += 1;
    }
    segments.push((seg_start, text.len()));
    segments
}

fn pagebreak_tag_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.get(start) != Some(&b'<') {
        return None;
    }
    let mut j = start + 1;
    if bytes.get(j) == Some(&b'/')
        || bytes.get(j) == Some(&b'!')
        || bytes.get(j) == Some(&b'?')
    {
        return None;
    }
    let name_start = j;
    while j < bytes.len() {
        let b = bytes[j];
        if b.is_ascii_alphanumeric() || b == b':' || b == b'-' || b == b'_' {
            j += 1;
        } else {
            break;
        }
    }
    let name = &text[name_start..j];
    if !name.eq_ignore_ascii_case("mbp:pagebreak") {
        return None;
    }
    match bytes.get(j).copied() {
        Some(b'>') | Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r') | Some(b'/') | None => {}
        Some(_) => return None,
    }
    find_tag_end(text, j)
}

/// Find the byte index just after the closing `>` of a tag starting at `from`,
/// respecting quoted attribute values.
fn find_tag_end(text: &str, from: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = from;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None => {
                if b == b'"' || b == b'\'' {
                    quote = Some(b);
                } else if b == b'>' {
                    return Some(i + 1);
                }
            }
        }
        i += 1;
    }
    None
}

// ---------------------------------------------------------------------------
// Minimal HTML tag scanner
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ParsedAttr {
    name: String,
    value: String,
    has_value: bool,
}

#[derive(Debug, Clone)]
struct ParsedTag {
    name: String,
    closing: bool,
    self_closing: bool,
    attrs: Vec<ParsedAttr>,
    /// Byte index just after this tag.
    end: usize,
    /// Comment / doctype / processing instruction: copy verbatim.
    raw_special: bool,
}

fn parse_tag(s: &str, start: usize) -> Option<ParsedTag> {
    let bytes = s.as_bytes();
    if bytes.get(start) != Some(&b'<') {
        return None;
    }
    let mut i = start + 1;
    if i >= bytes.len() {
        return None;
    }
    if s[i..].starts_with("!--") {
        let end = s[i + 3..]
            .find("-->")
            .map(|p| i + 3 + p + 3)
            .unwrap_or(bytes.len());
        return Some(ParsedTag {
            name: String::new(),
            closing: false,
            self_closing: true,
            attrs: Vec::new(),
            end,
            raw_special: true,
        });
    }
    if bytes[i] == b'!' || bytes[i] == b'?' {
        let end = find_tag_end(s, i).unwrap_or(bytes.len());
        return Some(ParsedTag {
            name: String::new(),
            closing: false,
            self_closing: true,
            attrs: Vec::new(),
            end,
            raw_special: true,
        });
    }
    let closing = if bytes[i] == b'/' {
        i += 1;
        true
    } else {
        false
    };
    let name_start = i;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphanumeric() || b == b':' || b == b'-' || b == b'_' {
            i += 1;
        } else {
            break;
        }
    }
    if i == name_start {
        return None;
    }
    let name = s[name_start..i].to_ascii_lowercase();
    let mut attrs: Vec<ParsedAttr> = Vec::new();
    let mut self_closing = false;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let b = bytes[i];
        if b == b'>' {
            i += 1;
            break;
        }
        if b == b'/' {
            self_closing = true;
            i += 1;
            continue;
        }
        // Attribute name.
        let an_start = i;
        while i < bytes.len() {
            let c = bytes[i];
            if c.is_ascii_whitespace() || c == b'=' || c == b'>' || c == b'/' {
                break;
            }
            i += 1;
        }
        if i == an_start {
            i += 1;
            continue;
        }
        let aname = s[an_start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut has_value = false;
        let mut value = String::new();
        if i < bytes.len() && bytes[i] == b'=' {
            has_value = true;
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let vstart = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                value = s[vstart..i].to_string();
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                let vstart = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                let raw = &s[vstart..i];
                // HTML allows `<img src=x/>`: a trailing slash before `>` is the
                // self-closing marker, not part of an unquoted value.
                if let Some(stripped) = raw.strip_suffix('/') {
                    if bytes.get(i) == Some(&b'>') {
                        value = stripped.to_string();
                        self_closing = true;
                    } else {
                        value = raw.to_string();
                    }
                } else {
                    value = raw.to_string();
                }
            }
            value = decode_entities(&value);
        }
        attrs.push(ParsedAttr {
            name: aname,
            value,
            has_value,
        });
        if attrs.len() >= 256 {
            // Pathological tag: consume the rest up to '>' and stop parsing attrs.
            if let Some(end) = find_tag_end(s, i) {
                i = end;
            } else {
                i = bytes.len();
            }
            break;
        }
    }
    Some(ParsedTag {
        name,
        closing,
        self_closing,
        attrs,
        end: i.min(bytes.len()),
        raw_special: false,
    })
}

fn escape_attr(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    out
}

fn render_attrs(attrs: &[ParsedAttr]) -> String {
    let mut out = String::new();
    for attr in attrs {
        if attr.has_value {
            out.push(' ');
            out.push_str(&attr.name);
            out.push_str("=\"");
            out.push_str(&escape_attr(&attr.value));
            out.push('"');
        } else {
            out.push(' ');
            out.push_str(&attr.name);
        }
    }
    out
}

fn render_void_tag(tag_name: &str, attrs: &[ParsedAttr], with_src: Option<String>, self_closing: bool) -> String {
    let mut out = String::new();
    out.push('<');
    out.push_str(tag_name);
    out.push_str(&render_attrs(attrs));
    if let Some(src) = with_src {
        out.push_str(" src=\"");
        out.push_str(&escape_attr(&src));
        out.push('"');
    }
    if self_closing {
        out.push_str(" /");
    }
    out.push('>');
    out
}

fn parse_decimal(raw: &str) -> Option<usize> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    trimmed.parse::<usize>().ok()
}

fn collect_filepos_targets(section: &str, targets: &mut BTreeSet<usize>) {
    let bytes = section.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            if let Some(tag) = parse_tag(section, i) {
                if !tag.raw_special && !tag.closing && tag.name == "a" {
                    if let Some(attr) = tag.attrs.iter().find(|a| a.name == "filepos") {
                        if let Some(target) = parse_decimal(&attr.value) {
                            targets.insert(target);
                        }
                    }
                }
                if tag.end > i {
                    i = tag.end;
                    continue;
                }
            }
        }
        i += 1;
    }
}

fn insert_anchors(section: &str, anchors: &[(usize, usize)]) -> String {
    if anchors.is_empty() {
        return section.to_string();
    }
    let mut sorted = anchors.to_vec();
    sorted.sort_by_key(|&(pos, target)| (pos, target));
    let mut out = String::with_capacity(section.len() + sorted.len() * 36);
    let mut cursor = 0usize;
    for (pos, target) in sorted {
        let mut pos = pos.clamp(cursor, section.len());
        while pos > cursor && !section.is_char_boundary(pos) {
            pos -= 1;
        }
        out.push_str(&section[cursor..pos]);
        out.push_str("<span id=\"filepos-");
        out.push_str(&target.to_string());
        out.push_str("\"></span>");
        cursor = pos;
    }
    out.push_str(&section[cursor..]);
    out
}

fn rewrite_section_tags(
    section: &str,
    section_id: SectionId,
    slugger: &mut Slugger,
    limits: &Limits,
    toc: &mut Vec<TocItem>,
) -> String {
    let mut out = String::with_capacity(section.len() + section.len() / 16);
    let bytes = section.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            // Copy the run of plain text up to the next '<'.
            let next = section[i..].find('<').map(|p| i + p).unwrap_or(bytes.len());
            out.push_str(&section[i..next]);
            i = next;
            continue;
        }
        let Some(tag) = parse_tag(section, i) else {
            out.push('<');
            i += 1;
            continue;
        };
        let raw_tag = &section[i..tag.end.max(i)];
        if tag.raw_special || tag.closing || tag.end <= i {
            out.push_str(raw_tag);
            i = tag.end.max(i + 1);
            continue;
        }
        match tag.name.as_str() {
            "img" | "image" => {
                let recindex_attr = tag.attrs.iter().find(|a| a.name == "recindex");
                if tag.name == "image" || recindex_attr.is_some() {
                    let recindex_present = recindex_attr.is_some();
                    let target = recindex_attr
                        .and_then(|a| parse_decimal(&a.value))
                        .filter(|n| *n >= 1);
                    let mut attrs: Vec<ParsedAttr> = tag
                        .attrs
                        .iter()
                        .filter(|a| {
                            a.name != "recindex" && !(recindex_present && a.name == "src")
                        })
                        .cloned()
                        .collect();
                    // Never let a rewritten image carry duplicate attributes.
                    let mut seen = HashSet::new();
                    attrs.retain(|a| seen.insert(a.name.clone()));
                    let src = target.map(|n| format!("mobi-image/{n}"));
                    out.push_str(&render_void_tag("img", &attrs, src, tag.self_closing));
                } else {
                    out.push_str(raw_tag);
                }
            }
            "a" => {
                if tag.attrs.iter().any(|a| a.name == "filepos") {
                    let target = tag
                        .attrs
                        .iter()
                        .find(|a| a.name == "filepos")
                        .and_then(|a| parse_decimal(&a.value));
                    let attrs: Vec<ParsedAttr> = tag
                        .attrs
                        .iter()
                        .filter(|a| a.name != "filepos" && a.name != "href")
                        .cloned()
                        .collect();
                    let mut out_attrs = attrs;
                    if let Some(target) = target {
                        out_attrs.push(ParsedAttr {
                            name: "href".into(),
                            value: format!("#filepos-{target}"),
                            has_value: true,
                        });
                    }
                    out.push_str("<a");
                    out.push_str(&render_attrs(&out_attrs));
                    out.push('>');
                } else {
                    out.push_str(raw_tag);
                }
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let level = (tag.name.as_bytes()[1] - b'0') as usize;
                let close_start = find_closing_tag(section, tag.end, &tag.name);
                let inner = match close_start {
                    Some(close) => &section[tag.end..close],
                    None => &section[tag.end..],
                };
                let title = html_to_plain(inner);
                let id = slugger.unique(&slugify(&title));
                let attrs: Vec<ParsedAttr> = tag
                    .attrs
                    .iter()
                    .filter(|a| a.name != "id")
                    .cloned()
                    .collect();
                out.push('<');
                out.push_str(&tag.name);
                out.push_str(&render_attrs(&attrs));
                out.push_str(" id=\"");
                out.push_str(&escape_attr(&id));
                out.push('"');
                if tag.self_closing {
                    out.push_str(" /");
                }
                out.push('>');
                if !title.is_empty() {
                    let depth = level.saturating_sub(1);
                    if toc.len() < limits.toc_items_max && depth <= limits.toc_depth_max {
                        toc.push(TocItem {
                            title: truncate_chars(&title, 200),
                            section: section_id,
                            fragment: Some(id),
                            depth: depth as u16,
                        });
                    }
                }
            }
            _ => out.push_str(raw_tag),
        }
        i = tag.end.max(i + 1);
    }
    out
}

fn find_closing_tag(s: &str, from: usize, name: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = from;
    while i < bytes.len() {
        let rel = s[i..].find("</")?;
        let p = i + rel;
        let after = p + 2;
        if let Some(cand) = s.get(after..after + name.len()) {
            if cand.eq_ignore_ascii_case(name) {
                let next = bytes.get(after + name.len()).copied();
                if matches!(next, None | Some(b'>') | Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r') | Some(b'/')) {
                    return Some(p);
                }
            }
        }
        i = p + 2;
    }
    None
}

fn html_to_plain(inner: &str) -> String {
    let bytes = inner.as_bytes();
    let mut out = String::with_capacity(inner.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            if inner[i..].starts_with("<!--") {
                if let Some(p) = inner[i + 4..].find("-->") {
                    i = i + 4 + p + 3;
                    continue;
                }
                break;
            }
            if let Some(p) = inner[i..].find('>') {
                i += p + 1;
                continue;
            }
            break;
        }
        let ch = match inner[i..].chars().next() {
            Some(ch) => ch,
            None => break,
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    collapse_ws(&decode_entities(&out))
}

fn decode_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while let Some(rel) = input[i..].find('&') {
        let amp = i + rel;
        out.push_str(&input[i..amp]);
        let rest = &input[amp + 1..];
        let mut decoded: Option<String> = None;
        let mut consumed = 0usize;
        if let Some(semi) = rest.bytes().take(32).position(|b| b == b';') {
            if let Some(text) = decode_entity(&rest[..semi]) {
                decoded = Some(text);
                consumed = semi + 1;
            }
        }
        if let Some(text) = decoded {
            out.push_str(&text);
            i = amp + 1 + consumed;
        } else {
            out.push('&');
            i = amp + 1;
        }
    }
    if i < input.len() {
        out.push_str(&input[i..]);
    }
    out
}

fn decode_entity(entity: &str) -> Option<String> {
    if let Some(num) = entity.strip_prefix('#') {
        let code = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
            u32::from_str_radix(hex, 16).ok()?
        } else {
            num.parse::<u32>().ok()?
        };
        if code == 0 {
            return Some("\u{FFFD}".into());
        }
        return char::from_u32(code).map(|c| c.to_string());
    }
    let text = match entity.to_ascii_lowercase().as_str() {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => "\u{00A0}",
        "copy" => "\u{00A9}",
        "hellip" => "\u{2026}",
        "mdash" => "\u{2014}",
        "ndash" => "\u{2013}",
        "lsquo" => "\u{2018}",
        "rsquo" => "\u{2019}",
        "ldquo" => "\u{201C}",
        "rdquo" => "\u{201D}",
        _ => return None,
    };
    Some(text.to_string())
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
    fn reserve(&mut self, id: &str) {
        self.used.insert(id.to_string());
    }

    fn unique(&mut self, base: &str) -> String {
        let base = if base.is_empty() {
            "section".to_string()
        } else {
            base.to_string()
        };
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
        } else if (ch == '-' || ch.is_whitespace()) && !out.is_empty() && !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

// ---------------------------------------------------------------------------
// Reference / link parsing helpers
// ---------------------------------------------------------------------------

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

/// Accept `mobi-image/<n>` with an optional known image extension.
fn parse_mobi_image_ref(path: &str) -> Option<usize> {
    let mut parts = path.split('/');
    if parts.next() != Some("mobi-image") {
        return None;
    }
    let tail = parts.next()?;
    if parts.next().is_some() || tail.is_empty() {
        return None;
    }
    let num_part = match tail.rsplit_once('.') {
        Some((head, ext)) => {
            let ext_lower = ext.to_ascii_lowercase();
            if !matches!(ext_lower.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg") {
                return None;
            }
            head
        }
        None => tail,
    };
    if num_part.is_empty() || !num_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    num_part.parse::<usize>().ok()
}

fn parse_filepos_fragment(fragment: &str) -> Option<usize> {
    let digits = fragment.strip_prefix("filepos-")?;
    parse_decimal(digits)
}

fn parse_section_filename(path: &str) -> Option<usize> {
    let lower = path.to_ascii_lowercase();
    let rest = lower.strip_prefix("mobi-")?;
    let digits = rest.strip_suffix(".html")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<usize>().ok()
}

fn sniff_image_mime(prefix: &[u8]) -> Option<&'static str> {
    if prefix.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if prefix.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if prefix.starts_with(b"GIF87a") || prefix.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if prefix.len() >= 12 && &prefix[0..4] == b"RIFF" && &prefix[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if let Ok(text) = std::str::from_utf8(prefix) {
        let trimmed = text.trim_start_matches('\u{feff}').trim_start();
        let lower = trimmed.to_ascii_lowercase();
        if (lower.starts_with("<?xml")
            || lower.starts_with("<svg")
            || lower.starts_with("<!doctype svg"))
            && lower.contains("<svg")
        {
            return Some("image/svg+xml");
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palmdoc_lz77_decodes_literals_runs_backrefs_and_spaces() {
        // Literal run, NUL + ASCII literal, a LZ77 back-reference (dist 5, len 3),
        // an overlapping back-reference (dist 1, len 4) and the space transform.
        let input = [
            0x03, b'a', b'b', b'c', // "abc"
            0x00, 0x41, // "\0A"
            0x80, 0x28, // dist 5, len 3 -> "abc"
            0x80, 0x09, // dist 1, len 4 -> four 'c' bytes
            0xc1, // space + 'A'
        ];
        let out = decompress_palmdoc(&input, 256).expect("decompress");
        assert_eq!(out, b"abc\0Aabccccc A".to_vec());

        let limited = decompress_palmdoc(&input, 4).expect("bounded decompress");
        assert_eq!(limited, b"abc\0".to_vec());

        assert!(matches!(
            decompress_palmdoc(&[0x80], 16),
            Err(FormatError::InvalidDocument(_))
        ));
        assert!(matches!(
            decompress_palmdoc(&[b'a', 0x80, 0x00], 16),
            Err(FormatError::InvalidDocument(_))
        ));
        assert!(matches!(
            decompress_palmdoc(&[b'a', 0x80, 0x18], 16),
            Err(FormatError::InvalidDocument(_))
        ));
        assert!(matches!(
            decompress_palmdoc(&[0x04, b'a'], 16),
            Err(FormatError::InvalidDocument(_))
        ));
    }

    #[test]
    fn trims_trailing_entries_and_multibyte_overlap() {
        let mut record = b"abc".to_vec();
        record.extend_from_slice(&[0x7f, 0x01]); // multibyte overlap: n = (0x01 & 3) + 1 = 2
        record.extend_from_slice(&[0x00, 0x00, 0x00, 0x04]); // trailing entry size 4
        assert_eq!(trim_trailing_entries(&record, 0).expect("no flags"), record.as_slice());
        assert_eq!(trim_trailing_entries(&record, 3).expect("trim both"), b"abc");
        assert_eq!(trim_trailing_entries(&record, 2).expect("trim trailer"), b"abc\x7f\x01");
        assert!(matches!(
            trim_trailing_entries(b"abc\x00\x00\x00\x00", 2),
            Err(FormatError::InvalidDocument(_))
        ));
    }

    #[test]
    fn decodes_cp1252_and_utf8_with_sparse_byte_map() {
        let raw = [0x80, b'A', 0xe9];
        let text = decode_text(&raw, 1252);
        assert_eq!(text, "\u{20AC}A\u{00E9}");
        let targets: BTreeSet<usize> = (0..=raw.len()).collect();
        let map = map_byte_targets(&raw, 1252, &targets);
        assert_eq!(map[&0], 0);
        assert_eq!(map[&1], 3);
        assert_eq!(map[&2], 4);
        assert_eq!(map[&3], text.len());

        let raw = "中A".as_bytes();
        let text = decode_text(raw, 65001);
        assert_eq!(text, "中A");
        let targets: BTreeSet<usize> = (0..=raw.len()).collect();
        let map = map_byte_targets(raw, 65001, &targets);
        assert_eq!(map[&0], 0);
        assert_eq!(map[&1], 0);
        assert_eq!(map[&2], 0);
        assert_eq!(map[&3], 3);
        assert_eq!(map[&4], 4);

        let raw = [0xff, b'A'];
        assert_eq!(decode_text(&raw, 65001), "\u{FFFD}A");
        let targets: BTreeSet<usize> = (0..=raw.len()).collect();
        let map = map_byte_targets(&raw, 65001, &targets);
        assert_eq!(map[&0], 0);
        assert_eq!(map[&1], 3);
        assert_eq!(map[&2], 4);
    }

    #[test]
    fn parses_filepos_fragments_and_image_refs() {
        assert_eq!(parse_filepos_fragment("filepos-42"), Some(42));
        assert_eq!(parse_filepos_fragment("filepos-0042"), Some(42));
        assert_eq!(parse_filepos_fragment("filepos-"), None);
        assert_eq!(parse_filepos_fragment("section-42"), None);
        assert_eq!(parse_mobi_image_ref("mobi-image/1"), Some(1));
        assert_eq!(parse_mobi_image_ref("mobi-image/001.png"), Some(1));
        assert_eq!(parse_mobi_image_ref("mobi-image/2.JPEG"), Some(2));
        assert_eq!(parse_mobi_image_ref("mobi-image/0"), Some(0));
        assert_eq!(parse_mobi_image_ref("mobi-image/../1.png"), None);
        assert_eq!(parse_mobi_image_ref("mobi-image/1.txt"), None);
        assert_eq!(parse_mobi_image_ref("other/1.png"), None);
    }
}

uly_format_api::export_format!(MobiSource);
