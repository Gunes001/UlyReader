//! AZW3 / KF8 publication source.
//!
//! Supports DRM-free standalone KF8 files stored in a Palm database (`BOOK` +
//! `MOBI`, version 8) with PalmDOC or HUFF/CDIC compression. KF8 markup is
//! reconstructed from the FDST flow table and the SKEL/DIV index tables, and
//! `kindle:pos`, `kindle:embed` and `kindle:flow` references are rewritten to
//! the reader's ordinary section/resource references.

use percent_encoding::percent_decode_str;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;
use uly_core::*;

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

struct SkeletonEntry {
    _name: String,
    div_count: usize,
    skel_pos: usize,
    skel_len: usize,
}

struct DivEntry {
    insert_pos: usize,
    #[allow(dead_code)]
    toc_text: Option<String>,
    #[allow(dead_code)]
    filenum: u32,
    #[allow(dead_code)]
    seqnum: u32,
    #[allow(dead_code)]
    start_pos: usize,
    length: usize,
}

#[derive(Debug, Clone)]
struct Edit {
    start: usize,
    end: usize,
    bytes: Vec<u8>,
}

pub struct Azw3Source {
    info: PublicationInfo,
    file: File,
    records: Vec<RecordRange>,
    sections: Vec<String>,
    resources: Vec<ResourceStore>,
    embed_map: HashMap<u32, ResourceId>,
}

impl Azw3Source {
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
        if !(db_type == b"BOOK" && db_creator == b"MOBI") {
            return Err(FormatError::InvalidDocument(
                "unsupported Palm database type for AZW3".into(),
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
            let end = if i + 1 < record_count {
                offsets[i + 1]
            } else {
                file_len
            };
            records.push(RecordRange { start, end });
        }

        let rec0_len = records[0].len();
        if rec0_len > limits.metadata_bytes_max as u64 {
            return Err(FormatError::ResourceTooLarge);
        }
        let rec0 = read_exact_at(&file, records[0].start, rec0_len as usize)?;
        if rec0.len() < 16 {
            return Err(FormatError::InvalidDocument(
                "record 0 is too small for a PalmDOC header".into(),
            ));
        }
        let compression = be_u16(&rec0, 0).unwrap_or(0);
        let text_length = be_u32(&rec0, 4).unwrap_or(0) as u64;
        let text_records = be_u16(&rec0, 8).unwrap_or(0) as usize;
        let record_size = be_u16(&rec0, 10).unwrap_or(0);
        let encryption = be_u16(&rec0, 12).unwrap_or(0);
        if encryption != 0 {
            return Err(FormatError::Encrypted);
        }
        if !matches!(compression, UNCOMPRESSED | PALMDOC_LZ77 | HUFF_CDIC) {
            return Err(FormatError::InvalidDocument(format!(
                "unsupported PalmDOC compression type {compression}"
            )));
        }
        if text_length > limits.archive_total_uncompressed_max as u64 {
            return Err(FormatError::ResourceTooLarge);
        }
        if text_records == 0 {
            return Err(FormatError::InvalidDocument(
                "KF8 file has no text records".into(),
            ));
        }
        if text_records > limits.archive_entries_max
            || text_records + 1 > records.len()
        {
            return Err(FormatError::ResourceTooLarge);
        }

        if rec0.len() < 24 || &rec0[16..20] != b"MOBI" {
            return Err(FormatError::InvalidDocument(
                "missing MOBI header in record 0".into(),
            ));
        }
        let header_len = be_u32(&rec0, 0x14).unwrap_or(0) as usize;
        if header_len < 8 {
            return Err(FormatError::InvalidDocument(
                "MOBI header is too short".into(),
            ));
        }
        let header_end = 16usize
            .checked_add(header_len)
            .filter(|end| *end <= rec0.len())
            .ok_or_else(|| FormatError::InvalidDocument("MOBI header is truncated".into()))?;
        let field_u32 = |off: usize| -> Option<u32> {
            if off.checked_add(4)? > header_end {
                return None;
            }
            be_u32(&rec0, off)
        };
        let field_u16 = |off: usize| -> Option<u16> {
            if off.checked_add(2)? > header_end {
                return None;
            }
            be_u16(&rec0, off)
        };

        let version = field_u32(0x24).unwrap_or(0);
        if version != 8 {
            return Err(FormatError::InvalidDocument(
                "not a standalone KF8/AZW3 file".into(),
            ));
        }
        let encoding = field_u32(0x1c).unwrap_or(0);
        if !matches!(encoding, 1252 | 65001) {
            return Err(FormatError::InvalidDocument(
                "unsupported text encoding in AZW3 header".into(),
            ));
        }

        let drm_offset = field_u32(0xa8).unwrap_or(0);
        let drm_count = field_u32(0xac).unwrap_or(0);
        let has_drm_table = drm_count != 0 && drm_count != NO_INDEX;
        let has_drm_offset = drm_offset != 0 && drm_offset != NO_INDEX;
        if has_drm_table || (has_drm_offset && drm_count == NO_INDEX) {
            return Err(FormatError::Encrypted);
        }

        let trailing_flags = if header_len >= 0xE4 {
            field_u16(0xf2).unwrap_or(0) as u16
        } else {
            0
        };
        let first_image_raw = field_u32(0x6c).unwrap_or(NO_INDEX);
        let fdst_idx = field_u32(0xc0).unwrap_or(NO_INDEX);
        let ncx_idx = field_u32(0xf4).unwrap_or(NO_INDEX);
        let div_idx = field_u32(0xf8).unwrap_or(NO_INDEX);
        let skel_idx = field_u32(0xfc).unwrap_or(NO_INDEX);
        let huff_offset = field_u32(0x70).unwrap_or(NO_INDEX);
        let huff_count = field_u32(0x74).unwrap_or(0) as usize;
        let exth_flags = field_u16(0x80).unwrap_or(0);
        let locale = field_u32(0x5c).unwrap_or(0);
        let title_offset = field_u32(0x54).unwrap_or(0) as usize;
        let title_len = field_u32(0x58).unwrap_or(0) as usize;

        let exth = if exth_flags & 0x40 != 0 || rec0.get(header_end..header_end + 4) == Some(b"EXTH") {
            parse_exth(&rec0[header_end..], encoding, limits)?
        } else {
            ExthMeta::default()
        };

        let full_name = if title_offset < rec0.len() && title_len > 0 {
            let end = title_offset.saturating_add(title_len).min(rec0.len());
            decode_text(&rec0[title_offset..end], encoding)
        } else {
            String::new()
        };
        let pdb_name_raw = &pdb_header[..32];
        let pdb_name_end = pdb_name_raw
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(pdb_name_raw.len());
        let pdb_name = decode_text(&pdb_name_raw[..pdb_name_end], 1252);
        let file_stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();

        let mut title = collapse_ws(full_name.trim_matches('\0'));
        if title.is_empty() {
            if let Some(updated) = exth.updated_title.clone() {
                title = updated;
            }
        }
        if title.is_empty() {
            title = collapse_ws(&pdb_name);
        }
        if title.is_empty() {
            title = collapse_ws(&file_stem);
        }
        if title.is_empty() {
            title = "Untitled".into();
        }
        let title = truncate_chars(&title, 512);

        // -----------------------------------------------------------------
        // Decode the text stream.
        // -----------------------------------------------------------------
        let mut raw_stream: Vec<u8> = Vec::new();
        let total_limit = usize::try_from(limits.archive_total_uncompressed_max)
            .map_err(|_| FormatError::ResourceTooLarge)?;
        let mut huff_reader: Option<HuffCdic> = None;
        if compression == HUFF_CDIC {
            let huff_start = huff_offset as usize;
            if huff_offset == NO_INDEX || huff_count < 2 {
                return Err(FormatError::InvalidDocument(
                    "invalid HUFF/CDIC record table".into(),
                ));
            }
            let huff_end = huff_start
                .checked_add(huff_count)
                .filter(|end| *end <= records.len())
                .ok_or_else(|| FormatError::InvalidDocument("HUFF/CDIC record out of range".into()))?;
            let _ = huff_end;
            let mut reader = HuffCdic::new();
            let mut loaded_huff = false;
            for k in 0..huff_count {
                let rec_idx = huff_start + k;
                let range = records[rec_idx];
                if range.len() > limits.transient_bytes_max as u64 {
                    return Err(FormatError::ResourceTooLarge);
                }
                let data = read_exact_at(&file, range.start, range.len() as usize)?;
                if k == 0 {
                    reader.load_huff(&data)?;
                    loaded_huff = true;
                } else {
                    reader.load_cdic(&data)?;
                }
            }
            if !loaded_huff || reader.dictionary.is_empty() {
                return Err(FormatError::InvalidDocument(
                    "HUFF/CDIC dictionary is empty".into(),
                ));
            }
            huff_reader = Some(reader);
        }

        let per_record_cap = (record_size as usize).max(4096).saturating_mul(4);
        for i in 0..text_records {
            let rec_idx = 1 + i;
            let range = records
                .get(rec_idx)
                .ok_or_else(|| FormatError::InvalidDocument("missing text record".into()))?;
            if range.len() > limits.transient_bytes_max as u64 {
                return Err(FormatError::ResourceTooLarge);
            }
            let raw = read_exact_at(&file, range.start, range.len() as usize)?;
            let trimmed = trim_trailing_entries(&raw, trailing_flags)?;
            let remaining = total_limit.saturating_sub(raw_stream.len());
            let limit = remaining.min(per_record_cap).max(1);
            let decoded = match compression {
                UNCOMPRESSED => {
                    if trimmed.len() > limit {
                        return Err(FormatError::ResourceTooLarge);
                    }
                    trimmed.to_vec()
                }
                PALMDOC_LZ77 => decompress_palmdoc(trimmed, limit)?,
                HUFF_CDIC => huff_reader
                    .as_mut()
                    .expect("huff reader")
                    .unpack(trimmed, limit)?,
                _ => unreachable!(),
            };
            if raw_stream.len() + decoded.len() > total_limit {
                return Err(FormatError::ResourceTooLarge);
            }
            raw_stream.extend_from_slice(&decoded);
        }

        // -----------------------------------------------------------------
        // FDST flow table.
        // -----------------------------------------------------------------
        let flows = if fdst_idx == NO_INDEX {
            vec![(0usize, raw_stream.len())]
        } else {
            parse_fdst(&file, &records, fdst_idx as usize, raw_stream.len(), limits)?
        };
        if flows.is_empty() || flows[0].1 > raw_stream.len() || flows[0].0 > flows[0].1 {
            return Err(FormatError::InvalidDocument(
                "invalid KF8 flow table".into(),
            ));
        }
        let flow0 = &raw_stream[flows[0].0..flows[0].1];

        // -----------------------------------------------------------------
        // SKEL / DIV index tables and section reconstruction.
        // -----------------------------------------------------------------
        let mut sections_bytes: Vec<Vec<u8>> = Vec::new();
        let mut raw_ranges: Vec<(usize, usize)> = Vec::new();
        let mut elems: Vec<DivEntry> = Vec::new();

        let skels = if skel_idx == NO_INDEX {
            Vec::new()
        } else {
            parse_skel(&read_index(&file, &records, skel_idx as usize, encoding, limits)?)
        };
        if div_idx != NO_INDEX {
            let idx = read_index(&file, &records, div_idx as usize, encoding, limits)?;
            elems = parse_divs(&idx)?;
        }

        if skels.is_empty() {
            if flow0.is_empty() {
                return Err(FormatError::InvalidDocument(
                    "AZW3 book contains no readable content".into(),
                ));
            }
            sections_bytes.push(flow0.to_vec());
            raw_ranges.push((0, flow0.len()));
        } else {
            let mut divptr = 0usize;
            for skel in &skels {
                let skel_end = skel
                    .skel_pos
                    .checked_add(skel.skel_len)
                    .filter(|end| *end <= flow0.len())
                    .ok_or_else(|| FormatError::InvalidDocument("skeleton range out of bounds".into()))?;
                let mut skeleton = flow0[skel.skel_pos..skel_end].to_vec();
                let raw_start = skel.skel_pos;
                let mut baseptr = skel_end;
                for _ in 0..skel.div_count {
                    let elem = elems.get(divptr).ok_or_else(|| {
                        FormatError::InvalidDocument("div table is shorter than skeleton div count".into())
                    })?;
                    divptr += 1;
                    let part_end = baseptr
                        .checked_add(elem.length)
                        .filter(|end| *end <= flow0.len())
                        .ok_or_else(|| FormatError::InvalidDocument("div part out of bounds".into()))?;
                    let part = &flow0[baseptr..part_end];
                    let insert_at = elem.insert_pos.saturating_sub(skel.skel_pos).min(skeleton.len());
                    let mut merged =
                        Vec::with_capacity(skeleton.len().saturating_add(part.len()));
                    merged.extend_from_slice(&skeleton[..insert_at]);
                    merged.extend_from_slice(part);
                    merged.extend_from_slice(&skeleton[insert_at..]);
                    skeleton = merged;
                    baseptr = part_end;
                }
                raw_ranges.push((raw_start, baseptr));
                sections_bytes.push(skeleton);
            }
        }
        if sections_bytes.len() > limits.archive_entries_max {
            return Err(FormatError::ResourceTooLarge);
        }

        // Per-section edits for anchors/links, applied only after every
        // position has been resolved against the original raw sections.
        let mut edits: Vec<Vec<Edit>> = vec![Vec::new(); sections_bytes.len()];
        let mut injected: Vec<HashSet<String>> = vec![HashSet::new(); sections_bytes.len()];

        // -----------------------------------------------------------------
        // Table of contents (NCX index).
        // -----------------------------------------------------------------
        let mut toc: Vec<TocItem> = Vec::new();
        if ncx_idx != NO_INDEX {
            let ncx = read_index(&file, &records, ncx_idx as usize, encoding, limits)?;
            for entry in &ncx.entries {
                if toc.len() >= limits.toc_items_max {
                    break;
                }
                let title = tag_value(&entry.tags, 3, 0)
                    .and_then(|off| ncx.cncx.get(&off).cloned())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| entry.key.clone());
                let depth = tag_value(&entry.tags, 4, 0).unwrap_or(0) as u16;
                if depth as usize >= limits.toc_depth_max {
                    continue;
                }
                let target = match (
                    tag_value(&entry.tags, 6, 0),
                    tag_value(&entry.tags, 6, 1),
                ) {
                    (Some(fid), Some(off)) => resolve_pos_target(
                        &sections_bytes,
                        &raw_ranges,
                        &elems,
                        fid,
                        off,
                        &mut edits,
                        &mut injected,
                    ),
                    _ => tag_value(&entry.tags, 1, 0).and_then(|pos| {
                        resolve_raw_target(
                            &sections_bytes,
                            &raw_ranges,
                            pos,
                            &mut edits,
                            &mut injected,
                        )
                    }),
                };
                let Some((section, fragment)) = target else {
                    continue;
                };
                let section_u32 = u32::try_from(section)
                    .map_err(|_| FormatError::InvalidDocument("too many sections".into()))?;
                toc.push(TocItem {
                    title: truncate_chars(&collapse_ws(&title), 512),
                    section: SectionId(section_u32),
                    fragment,
                    depth,
                });
            }
        }

        // -----------------------------------------------------------------
        // Rewrite kindle:pos internal links on the original section bytes.
        // -----------------------------------------------------------------
        for (sec_idx, section) in sections_bytes.iter().enumerate() {
            let mut search = 0usize;
            while search < section.len() {
                let Some(rel) = find_ci(&section[search..], b"kindle:pos:fid:") else {
                    break;
                };
                let token_start = search + rel;
                let mut p = token_start + b"kindle:pos:fid:".len();
                let fid_start = p;
                while p < section.len() && is_base32(section[p]) {
                    p += 1;
                }
                let fid_text = &section[fid_start..p];
                // Expect ":off:"
                if !starts_with_ci(&section[p..], b":off:") {
                    search = p.max(token_start + 1);
                    continue;
                }
                p += b":off:".len();
                let off_start = p;
                while p < section.len() && is_base32(section[p]) {
                    p += 1;
                }
                let off_text = &section[off_start..p];
                // Consume any trailing query component up to the attribute/url delimiter.
                while p < section.len() && !is_url_delimiter(section[p]) {
                    p += 1;
                }
                let token_end = p;
                let replacement = match (decode_base32(fid_text), decode_base32(off_text)) {
                    (Some(fid), Some(off)) => {
                        match resolve_pos_target(
                            &sections_bytes,
                            &raw_ranges,
                            &elems,
                            fid,
                            off,
                            &mut edits,
                            &mut injected,
                        ) {
                            Some((target_sec, fragment)) => {
                                let mut href = format!("azw3-{target_sec}.html");
                                if let Some(frag) = fragment {
                                    href.push('#');
                                    href.push_str(&frag);
                                }
                                href
                            }
                            None => "#".to_string(),
                        }
                    }
                    _ => "#".to_string(),
                };
                edits[sec_idx].push(Edit {
                    start: token_start,
                    end: token_end,
                    bytes: replacement.into_bytes(),
                });
                search = token_end.max(token_start + 1);
            }
        }

        // Apply collected edits in descending order.
        for (sec_idx, section) in sections_bytes.iter_mut().enumerate() {
            let list = &mut edits[sec_idx];
            list.sort_by(|a, b| b.start.cmp(&a.start).then_with(|| b.end.cmp(&a.end)));
            for edit in list.iter() {
                if edit.start <= edit.end && edit.end <= section.len() {
                    section.splice(edit.start..edit.end, edit.bytes.iter().copied());
                }
            }
        }

        // -----------------------------------------------------------------
        // Rewrite kindle:embed references and inline kindle:flow pieces.
        // -----------------------------------------------------------------
        let mut flow_payloads: Vec<Option<Vec<u8>>> = Vec::with_capacity(flows.len());
        for (idx, &(start, end)) in flows.iter().enumerate() {
            if idx == 0 {
                flow_payloads.push(None);
                continue;
            }
            if start > end || end > raw_stream.len() {
                return Err(FormatError::InvalidDocument(
                    "invalid KF8 flow range".into(),
                ));
            }
            let rewritten = rewrite_kindle_embeds(&raw_stream[start..end]);
            flow_payloads.push(Some(rewritten));
        }

        let mut final_sections: Vec<String> = Vec::with_capacity(sections_bytes.len());
        for section in &sections_bytes {
            let embedded = rewrite_kindle_embeds(section);
            let with_flows = rewrite_kindle_flow_tags(&embedded, &flow_payloads);
            final_sections.push(decode_text(&with_flows, encoding));
        }

        // -----------------------------------------------------------------
        // Resource records (images) starting at first_image_index.
        // -----------------------------------------------------------------
        let mut resources: Vec<ResourceStore> = Vec::new();
        let mut embed_map: HashMap<u32, ResourceId> = HashMap::new();
        if first_image_raw != NO_INDEX {
            let first_image = first_image_raw as usize;
            if first_image < records.len() {
                for rec_idx in first_image..records.len() {
                    let embed_num = rec_idx - first_image + 1;
                    if embed_num > u32::MAX as usize {
                        break;
                    }
                    let range = records[rec_idx];
                    let sniff_len = range.len().min(512) as usize;
                    if sniff_len < 4 {
                        continue;
                    }
                    let prefix = match read_exact_at(&file, range.start, sniff_len) {
                        Ok(bytes) => bytes,
                        Err(_) => continue,
                    };
                    if is_skipped_resource_record(&prefix) {
                        continue;
                    }
                    let Some(mime) = sniff_image_mime(&prefix) else {
                        continue;
                    };
                    if !image_mime_allowed(mime) {
                        continue;
                    }
                    if resources.len() >= 100_000 {
                        break;
                    }
                    let id = ResourceId(resources.len() as u32);
                    resources.push(ResourceStore {
                        record: rec_idx,
                        rel: format!("azw3-image/{embed_num}"),
                        media_type: mime.to_string(),
                        kind: ResourceKind::Image,
                    });
                    embed_map.insert(embed_num as u32, id);
                }
            }
        }

        let language = exth
            .language
            .clone()
            .or_else(|| language_from_lcid(locale));
        let identifier = exth.asin.clone().or_else(|| exth.cde_content_key.clone());
        let info = PublicationInfo {
            title,
            authors: exth.authors,
            language,
            identifier,
            toc,
        };

        Ok(Self {
            info,
            file,
            records,
            sections: final_sections,
            resources,
            embed_map,
        })
    }
}

impl PublicationSource for Azw3Source {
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
        let Some(n) = parse_azw3_image_ref(&decoded) else {
            return ResolveOutcome::Rejected;
        };
        if n == 0 || n > u32::MAX as usize {
            return ResolveOutcome::Rejected;
        }
        let Some(&id) = self.embed_map.get(&(n as u32)) else {
            return ResolveOutcome::Missing;
        };
        let Some(resource) = self.resources.get(id.0 as usize) else {
            return ResolveOutcome::Missing;
        };
        ResolveOutcome::Resource(ResourceRef {
            id,
            kind: resource.kind,
            media_type: resource.media_type.clone(),
            base: ResourceBase(resource.rel.clone()),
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
            base: ResourceBase(format!("azw3-{}.html", id.0)),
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

fn be_u64(data: &[u8], off: usize) -> Option<u64> {
    let bytes = data.get(off..off.checked_add(8)?)?;
    Some(u64::from_be_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]))
}

fn read_record(
    file: &File,
    records: &[RecordRange],
    idx: usize,
    cap: usize,
) -> Result<Vec<u8>, FormatError> {
    let range = *records.get(idx).ok_or(FormatError::NotFound)?;
    if range.len() > cap as u64 {
        return Err(FormatError::ResourceTooLarge);
    }
    read_exact_at(file, range.start, range.len() as usize)
}

// ---------------------------------------------------------------------------
// Compression: PalmDOC and HUFF/CDIC
// ---------------------------------------------------------------------------

fn trim_trailing_entries(record: &[u8], flags: u16) -> Result<&[u8], FormatError> {
    let mut data = record;
    let mut trailer_bits = flags >> 1;
    while trailer_bits != 0 {
        if trailer_bits & 1 != 0 {
            if data.len() < 4 {
                return Err(FormatError::InvalidDocument(
                    "invalid trailing data entry in AZW3 record".into(),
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
                    "invalid trailing data entry size in AZW3 record".into(),
                ));
            }
            data = &data[..data.len() - num];
        }
        trailer_bits >>= 1;
    }
    if flags & 1 != 0 {
        if data.is_empty() {
            return Err(FormatError::InvalidDocument(
                "missing multibyte overlap bytes in AZW3 record".into(),
            ));
        }
        let n = (data[data.len() - 1] as usize & 0x03) + 1;
        if n > data.len() {
            return Err(FormatError::InvalidDocument(
                "invalid multibyte overlap size in AZW3 record".into(),
            ));
        }
        data = &data[..data.len() - n];
    }
    Ok(data)
}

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

enum DictEntry {
    Raw(Vec<u8>),
    Expanded(Vec<u8>),
    Placeholder,
}

struct HuffCdic {
    #[allow(dead_code)]
    dict1: Vec<(u8, bool, u32)>,
    mincode: [u32; 33],
    maxcode: [u32; 33],
    dictionary: Vec<DictEntry>,
}

impl HuffCdic {
    fn new() -> Self {
        Self {
            dict1: Vec::new(),
            mincode: [0; 33],
            maxcode: [0; 33],
            dictionary: Vec::new(),
        }
    }

    fn load_huff(&mut self, huff: &[u8]) -> Result<(), FormatError> {
        if huff.len() < 24 || &huff[0..8] != b"HUFF\x00\x00\x00\x18" {
            return Err(FormatError::InvalidDocument(
                "invalid HUFF header".into(),
            ));
        }
        let off1 = be_u32(huff, 8).ok_or_else(|| {
            FormatError::InvalidDocument("truncated HUFF header".into())
        })? as usize;
        let off2 = be_u32(huff, 12).ok_or_else(|| {
            FormatError::InvalidDocument("truncated HUFF header".into())
        })? as usize;
        let mut dict1 = Vec::with_capacity(256);
        for i in 0..256 {
            let v = be_u32(huff, off1 + i * 4).ok_or_else(|| {
                FormatError::InvalidDocument("truncated HUFF table 1".into())
            })?;
            let codelen = (v & 0x1f) as u8;
            let term = v & 0x80 != 0;
            let maxcode_raw = v >> 8;
            if codelen == 0 || (codelen <= 8 && !term) {
                return Err(FormatError::InvalidDocument(
                    "invalid HUFF table 1 entry".into(),
                ));
            }
            let maxcode = (((maxcode_raw as u64 + 1) << (32 - codelen as u32)) - 1) as u32;
            dict1.push((codelen, term, maxcode));
        }
        self.dict1 = dict1;
        self.mincode = [0; 33];
        self.maxcode = [0; 33];
        for cl in 1..=32u32 {
            let base = off2 + ((cl as usize - 1) * 8);
            let min_raw = be_u32(huff, base).ok_or_else(|| {
                FormatError::InvalidDocument("truncated HUFF table 2".into())
            })?;
            let max_raw = be_u32(huff, base + 4).ok_or_else(|| {
                FormatError::InvalidDocument("truncated HUFF table 2".into())
            })?;
            self.mincode[cl as usize] = min_raw.wrapping_shl(32 - cl);
            let maxcode = (((max_raw as u64 + 1) << (32 - cl)) - 1) as u32;
            self.maxcode[cl as usize] = maxcode;
        }
        Ok(())
    }

    fn load_cdic(&mut self, cdic: &[u8]) -> Result<(), FormatError> {
        if cdic.len() < 16 || &cdic[0..8] != b"CDIC\x00\x00\x00\x10" {
            return Err(FormatError::InvalidDocument(
                "invalid CDIC header".into(),
            ));
        }
        let phrases = be_u32(cdic, 8).ok_or_else(|| {
            FormatError::InvalidDocument("truncated CDIC header".into())
        })? as usize;
        let bits = be_u32(cdic, 12).ok_or_else(|| {
            FormatError::InvalidDocument("truncated CDIC header".into())
        })?;
        if bits > 16 || phrases <= self.dictionary.len() {
            return Err(FormatError::InvalidDocument(
                "invalid CDIC dictionary parameters".into(),
            ));
        }
        let capacity = 1usize.checked_shl(bits).unwrap_or(usize::MAX);
        let n = capacity.min(phrases - self.dictionary.len());
        let entries_start = 16usize;
        let entries_bytes = n.checked_mul(2).ok_or_else(|| {
            FormatError::InvalidDocument("CDIC dictionary is too large".into())
        })?;
        if entries_start + entries_bytes > cdic.len() {
            return Err(FormatError::InvalidDocument(
                "truncated CDIC offset table".into(),
            ));
        }
        for i in 0..n {
            let rel = be_u16(cdic, entries_start + i * 2).ok_or_else(|| {
                FormatError::InvalidDocument("truncated CDIC offset table".into())
            })? as usize;
            let header_off = entries_start + rel;
            let blen = be_u16(cdic, header_off).ok_or_else(|| {
                FormatError::InvalidDocument("truncated CDIC entry".into())
            })?;
            let len = (blen & 0x7fff) as usize;
            let data_start = header_off + 2;
            let data_end = data_start.checked_add(len).ok_or_else(|| {
                FormatError::InvalidDocument("CDIC entry is too large".into())
            })?;
            if data_end > cdic.len() {
                return Err(FormatError::InvalidDocument(
                    "truncated CDIC entry".into(),
                ));
            }
            let data = cdic[data_start..data_end].to_vec();
            if blen & 0x8000 != 0 {
                self.dictionary.push(DictEntry::Expanded(data));
            } else {
                self.dictionary.push(DictEntry::Raw(data));
            }
        }
        Ok(())
    }

    fn unpack(&mut self, data: &[u8], limit: usize) -> Result<Vec<u8>, FormatError> {
        self.unpack_depth(data, limit, 0)
    }

    fn unpack_depth(
        &mut self,
        data: &[u8],
        limit: usize,
        depth: usize,
    ) -> Result<Vec<u8>, FormatError> {
        if depth > 32 {
            return Err(FormatError::InvalidDocument(
                "HUFF/CDIC dictionary recursion limit reached".into(),
            ));
        }
        let mut padded = Vec::with_capacity(data.len() + 8);
        padded.extend_from_slice(data);
        padded.extend_from_slice(&[0u8; 8]);
        let bitsleft = data.len().saturating_mul(8) as isize;
        let mut pos = 0usize;
        let mut x = be_u64(&padded, pos).ok_or_else(|| {
            FormatError::InvalidDocument("empty HUFF/CDIC input".into())
        })?;
        let mut n: i32 = 32;
        let mut out: Vec<u8> = Vec::with_capacity(limit.min(1 << 16));
        let mut bits_remaining = bitsleft;
        while out.len() < limit {
            if n <= 0 {
                pos += 4;
                x = be_u64(&padded, pos).ok_or_else(|| {
                    FormatError::InvalidDocument("truncated HUFF/CDIC stream".into())
                })?;
                n += 32;
            }
            if n <= 0 || n > 64 {
                return Err(FormatError::InvalidDocument(
                    "invalid HUFF/CDIC bit position".into(),
                ));
            }
            let code = ((x >> n) & 0xffff_ffff) as u32;
            let (codelen, term, mut maxcode) = *self
                .dict1
                .get((code >> 24) as usize)
                .ok_or_else(|| FormatError::InvalidDocument("invalid HUFF prefix".into()))?;
            let mut codelen = codelen as usize;
            if !term {
                while codelen < 32 && code < self.mincode[codelen] {
                    codelen += 1;
                }
                if codelen > 32 {
                    return Err(FormatError::InvalidDocument(
                        "invalid HUFF code length".into(),
                    ));
                }
                maxcode = self.maxcode[codelen];
            }
            n -= codelen as i32;
            bits_remaining -= codelen as isize;
            if bits_remaining < 0 {
                break;
            }
            let shift = 32usize
                .checked_sub(codelen)
                .ok_or_else(|| FormatError::InvalidDocument("invalid HUFF code length".into()))?;
            let r = (maxcode.wrapping_sub(code) >> shift) as usize;
            let entry = std::mem::replace(
                self.dictionary.get_mut(r).ok_or_else(|| {
                    FormatError::InvalidDocument("HUFF/CDIC dictionary index out of range".into())
                })?,
                DictEntry::Placeholder,
            );
            let bytes = match entry {
                DictEntry::Expanded(bytes) => {
                    let out_bytes = bytes.clone();
                    if let Some(slot) = self.dictionary.get_mut(r) {
                        *slot = DictEntry::Expanded(bytes);
                    }
                    out_bytes
                }
                DictEntry::Raw(raw) => {
                    let expanded = self.unpack_depth(&raw, limit, depth + 1)?;
                    if let Some(slot) = self.dictionary.get_mut(r) {
                        *slot = DictEntry::Expanded(expanded.clone());
                    }
                    expanded
                }
                DictEntry::Placeholder => {
                    return Err(FormatError::InvalidDocument(
                        "recursive HUFF/CDIC dictionary entry".into(),
                    ));
                }
            };
            if out.len().saturating_add(bytes.len()) > limit {
                return Err(FormatError::ResourceTooLarge);
            }
            out.extend_from_slice(&bytes);
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// FDST / INDX / CNCX parsing
// ---------------------------------------------------------------------------

fn parse_fdst(
    file: &File,
    records: &[RecordRange],
    idx: usize,
    stream_len: usize,
    limits: &Limits,
) -> Result<Vec<(usize, usize)>, FormatError> {
    let data = read_record(file, records, idx, limits.metadata_bytes_max)?;
    if data.len() < 12 || &data[..4] != b"FDST" {
        return Err(FormatError::InvalidDocument(
            "invalid KF8 FDST record".into(),
        ));
    }
    let sec_start = be_u32(&data, 4).unwrap_or(0) as usize;
    let count = be_u32(&data, 8).unwrap_or(0) as usize;
    if count == 0 || count > limits.archive_entries_max {
        return Err(FormatError::InvalidDocument(
            "invalid KF8 flow count".into(),
        ));
    }
    let needed = count
        .checked_mul(8)
        .and_then(|n| sec_start.checked_add(n))
        .ok_or_else(|| FormatError::InvalidDocument("FDST table is too large".into()))?;
    if needed > data.len() {
        return Err(FormatError::InvalidDocument(
            "truncated FDST table".into(),
        ));
    }
    let mut flows = Vec::with_capacity(count);
    let mut prev_end = 0usize;
    for i in 0..count {
        let base = sec_start + i * 8;
        let start = be_u32(&data, base).unwrap_or(0) as usize;
        let end = be_u32(&data, base + 4).unwrap_or(0) as usize;
        if start > end || end > stream_len || start < prev_end {
            return Err(FormatError::InvalidDocument(
                "invalid KF8 flow range".into(),
            ));
        }
        flows.push((start, end));
        prev_end = end;
    }
    Ok(flows)
}

struct IndexEntry {
    key: String,
    tags: HashMap<u8, Vec<u64>>,
}

struct IndexData {
    entries: Vec<IndexEntry>,
    cncx: HashMap<u64, String>,
}

#[derive(Clone, Copy)]
struct TagDef {
    tag: u8,
    num_values: u8,
    bitmask: u8,
    eof: u8,
}

fn indx_header(data: &[u8]) -> Result<[u32; 45], FormatError> {
    if data.len() < 184 || &data[..4] != b"INDX" {
        return Err(FormatError::InvalidDocument("invalid INDX record".into()));
    }
    let mut fields = [0u32; 45];
    for (i, slot) in fields.iter_mut().enumerate() {
        *slot = be_u32(data, 4 + i * 4).ok_or_else(|| {
            FormatError::InvalidDocument("truncated INDX header".into())
        })?;
    }
    Ok(fields)
}

fn read_index(
    file: &File,
    records: &[RecordRange],
    idx: usize,
    encoding: u32,
    limits: &Limits,
) -> Result<IndexData, FormatError> {
    let header_rec = read_record(file, records, idx, limits.metadata_bytes_max)?;
    let fields = indx_header(&header_rec)?;
    let count = fields[5] as usize;
    let ncncx = fields[12] as usize;
    if count > limits.archive_entries_max || ncncx > limits.archive_entries_max {
        return Err(FormatError::ResourceTooLarge);
    }
    let last_index_record = idx
        .checked_add(count)
        .filter(|v| *v < records.len())
        .ok_or_else(|| FormatError::InvalidDocument("INDX record count out of range".into()))?;
    let _ = last_index_record;

    let mut cncx = HashMap::new();
    if ncncx > 0 {
        let start = idx
            .checked_add(count)
            .and_then(|v| v.checked_add(1))
            .ok_or_else(|| FormatError::InvalidDocument("CNCX offset overflow".into()))?;
        if start + ncncx > records.len() {
            return Err(FormatError::InvalidDocument(
                "CNCX records out of range".into(),
            ));
        }
        for k in 0..ncncx {
            let raw = read_record(file, records, start + k, limits.metadata_bytes_max)?;
            let base_off = (k as u64) * 0x10000;
            let mut pos = 0usize;
            while pos < raw.len() {
                let (len_val, consumed) = decint(&raw[pos..]);
                if consumed == 0 {
                    break;
                }
                let len = usize::try_from(len_val).unwrap_or(usize::MAX);
                if len > 0 {
                    let s = pos + consumed;
                    let e = s.saturating_add(len);
                    if e <= raw.len() {
                        cncx.insert(base_off + pos as u64, decode_text(&raw[s..e], encoding));
                    }
                    pos = e.min(raw.len());
                } else {
                    pos += consumed;
                }
            }
        }
    }

    let mut tagx_pos = fields[44] as usize;
    if header_rec.get(tagx_pos..tagx_pos + 4) != Some(b"TAGX") {
        tagx_pos = find_bytes(&header_rec[184.min(header_rec.len())..], b"TAGX")
            .map(|p| p + 184.min(header_rec.len()))
            .ok_or_else(|| FormatError::InvalidDocument("missing TAGX in INDX record".into()))?;
    }
    let tagx = &header_rec[tagx_pos..];
    if tagx.len() < 12 || &tagx[..4] != b"TAGX" {
        return Err(FormatError::InvalidDocument("invalid TAGX record".into()));
    }
    let first_entry_offset = be_u32(tagx, 4).unwrap_or(0) as usize;
    let control_byte_count = be_u32(tagx, 8).unwrap_or(0) as usize;
    if first_entry_offset > tagx.len() || first_entry_offset < 12 || control_byte_count > 32 {
        return Err(FormatError::InvalidDocument("invalid TAGX header".into()));
    }
    let mut tags = Vec::new();
    let mut p = 12usize;
    while p + 4 <= first_entry_offset {
        tags.push(TagDef {
            tag: tagx[p],
            num_values: tagx[p + 1],
            bitmask: tagx[p + 2],
            eof: tagx[p + 3],
        });
        p += 4;
    }

    let mut entries = Vec::new();
    for rec_i in idx + 1..=idx + count {
        let data = read_record(file, records, rec_i, limits.metadata_bytes_max)?;
        let dfields = indx_header(&data)?;
        let idxt_pos = dfields[4] as usize;
        let entry_count = dfields[5] as usize;
        if entry_count > limits.archive_entries_max {
            return Err(FormatError::ResourceTooLarge);
        }
        let table_end = idxt_pos
            .checked_add(4)
            .and_then(|v| v.checked_add(entry_count.checked_mul(2)?))
            .ok_or_else(|| FormatError::InvalidDocument("IDXT table is too large".into()))?;
        if table_end > data.len() || data.get(idxt_pos..idxt_pos + 4) != Some(b"IDXT") {
            return Err(FormatError::InvalidDocument("invalid IDXT table".into()));
        }
        let mut offsets = Vec::with_capacity(entry_count + 1);
        for j in 0..entry_count {
            offsets.push(be_u16(&data, idxt_pos + 4 + j * 2).unwrap_or(0) as usize);
        }
        offsets.push(idxt_pos);
        for j in 0..entry_count {
            let start = offsets[j];
            let end = offsets[j + 1];
            if start > end || end > data.len() {
                return Err(FormatError::InvalidDocument(
                    "invalid index entry range".into(),
                ));
            }
            let rec = &data[start..end];
            if rec.is_empty() {
                continue;
            }
            let ident_len = rec[0] as usize;
            let consumed = 1 + ident_len;
            if consumed > rec.len() {
                return Err(FormatError::InvalidDocument(
                    "truncated index entry identifier".into(),
                ));
            }
            let key = decode_text(&rec[1..consumed], encoding);
            let tags_map = parse_entry_tags(&rec[consumed..], control_byte_count, &tags)?;
            entries.push(IndexEntry {
                key,
                tags: tags_map,
            });
        }
    }
    Ok(IndexData { entries, cncx })
}

fn parse_entry_tags(
    rest: &[u8],
    control_byte_count: usize,
    tags: &[TagDef],
) -> Result<HashMap<u8, Vec<u64>>, FormatError> {
    let ctrl_len = control_byte_count.min(rest.len());
    let control = &rest[..ctrl_len];
    let mut pos = ctrl_len;
    let mut ctrl_idx = 0usize;
    let mut pending: Vec<(u8, Option<usize>, Option<usize>, usize)> = Vec::new();
    for def in tags {
        if def.eof == 0x01 {
            ctrl_idx += 1;
            continue;
        }
        let Some(&ctrl_byte) = control.get(ctrl_idx) else {
            continue;
        };
        let value = ctrl_byte & def.bitmask;
        if value == 0 {
            continue;
        }
        let mut value_count: Option<usize> = None;
        let mut value_bytes: Option<usize> = None;
        if value == def.bitmask {
            if def.bitmask.count_ones() > 1 {
                let (vb, used) = decint(&rest[pos..]);
                if used == 0 {
                    return Err(FormatError::InvalidDocument(
                        "truncated index tag value length".into(),
                    ));
                }
                pos += used;
                value_bytes = Some(usize::try_from(vb).map_err(|_| {
                    FormatError::InvalidDocument("index tag value length overflow".into())
                })?);
            } else {
                value_count = Some(1);
            }
        } else {
            let mut mask = def.bitmask;
            let mut v = value;
            while mask & 1 == 0 {
                mask >>= 1;
                v >>= 1;
            }
            value_count = Some(v as usize);
        }
        pending.push((def.tag, value_count, value_bytes, def.num_values as usize));
    }
    let mut out: HashMap<u8, Vec<u64>> = HashMap::new();
    for (tag, value_count, value_bytes, num_values) in pending {
        let mut values = Vec::new();
        if let Some(vc) = value_count {
            let total = vc.checked_mul(num_values).ok_or_else(|| {
                FormatError::InvalidDocument("index tag value count overflow".into())
            })?;
            if total > 1_000_000 {
                return Err(FormatError::ResourceTooLarge);
            }
            for _ in 0..total {
                if pos >= rest.len() {
                    return Err(FormatError::InvalidDocument(
                        "truncated index tag values".into(),
                    ));
                }
                let (v, used) = decint(&rest[pos..]);
                if used == 0 {
                    return Err(FormatError::InvalidDocument(
                        "truncated index tag value".into(),
                    ));
                }
                pos += used;
                values.push(v);
            }
        } else if let Some(vb) = value_bytes {
            let mut consumed_total = 0usize;
            while consumed_total < vb {
                if pos >= rest.len() {
                    return Err(FormatError::InvalidDocument(
                        "truncated index tag values".into(),
                    ));
                }
                let (v, used) = decint(&rest[pos..]);
                if used == 0 {
                    return Err(FormatError::InvalidDocument(
                        "truncated index tag value".into(),
                    ));
                }
                pos += used;
                consumed_total = consumed_total.saturating_add(used);
                values.push(v);
                if values.len() > 1_000_000 {
                    return Err(FormatError::ResourceTooLarge);
                }
            }
        }
        out.insert(tag, values);
    }
    Ok(out)
}

fn decint(bytes: &[u8]) -> (u64, usize) {
    let mut val: u64 = 0;
    let mut used = 0usize;
    for &b in bytes {
        val = val.wrapping_shl(7) | (b & 0x7f) as u64;
        used += 1;
        if b & 0x80 != 0 {
            break;
        }
    }
    (val, used)
}

fn tag_value(tags: &HashMap<u8, Vec<u64>>, tag: u8, index: usize) -> Option<u64> {
    tags.get(&tag)?.get(index).copied()
}

fn parse_skel(index: &IndexData) -> Vec<SkeletonEntry> {
    let mut out = Vec::new();
    for entry in &index.entries {
        let div_count = tag_value(&entry.tags, 1, 0).unwrap_or(0) as usize;
        let skel_pos = tag_value(&entry.tags, 6, 0).unwrap_or(0) as usize;
        let skel_len = tag_value(&entry.tags, 6, 1).unwrap_or(0) as usize;
        out.push(SkeletonEntry {
            _name: entry.key.clone(),
            div_count,
            skel_pos,
            skel_len,
        });
    }
    out
}

fn parse_divs(index: &IndexData) -> Result<Vec<DivEntry>, FormatError> {
    let mut out = Vec::with_capacity(index.entries.len());
    for entry in &index.entries {
        let insert_pos = entry
            .key
            .trim()
            .parse::<usize>()
            .map_err(|_| FormatError::InvalidDocument("invalid DIV table position".into()))?;
        let toc_text = tag_value(&entry.tags, 2, 0)
            .and_then(|off| index.cncx.get(&off).cloned());
        let filenum = tag_value(&entry.tags, 3, 0).unwrap_or(0) as u32;
        let seqnum = tag_value(&entry.tags, 4, 0).unwrap_or(0) as u32;
        let start_pos = tag_value(&entry.tags, 6, 0).unwrap_or(0) as usize;
        let length = tag_value(&entry.tags, 6, 1).unwrap_or(0) as usize;
        out.push(DivEntry {
            insert_pos,
            toc_text,
            filenum,
            seqnum,
            start_pos,
            length,
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// KF8 anchor / link resolution and markup rewriting
// ---------------------------------------------------------------------------

fn resolve_pos_target(
    sections: &[Vec<u8>],
    raw_ranges: &[(usize, usize)],
    elems: &[DivEntry],
    fid: u64,
    off: u64,
    edits: &mut [Vec<Edit>],
    injected: &mut [HashSet<String>],
) -> Option<(usize, Option<String>)> {
    let elem = elems.get(usize::try_from(fid).ok()?)?;
    let raw_pos = elem.insert_pos.checked_add(usize::try_from(off).ok()?)?;
    resolve_raw_target(sections, raw_ranges, raw_pos as u64, edits, injected)
}

fn resolve_raw_target(
    sections: &[Vec<u8>],
    raw_ranges: &[(usize, usize)],
    raw_pos_u64: u64,
    edits: &mut [Vec<Edit>],
    injected: &mut [HashSet<String>],
) -> Option<(usize, Option<String>)> {
    let raw_pos = usize::try_from(raw_pos_u64).ok()?;
    let section = find_section_for_pos(raw_ranges, raw_pos)?;
    let (raw_start, raw_end) = raw_ranges[section];
    let local = raw_pos.saturating_sub(raw_start).min(raw_end.saturating_sub(raw_start));
    let html = &sections[section];
    let local = local.min(html.len());
    let anchor = find_anchor_before(html, local);
    let fragment = match anchor {
        Some(hit) => {
            if let Some((insert_at, attr_value, aid_key)) = hit.injection {
                if injected[section].insert(aid_key) {
                    let mut bytes = Vec::with_capacity(attr_value.len() + 8);
                    bytes.extend_from_slice(b" id=\"");
                    bytes.extend_from_slice(attr_value.as_bytes());
                    bytes.push(b'"');
                    edits[section].push(Edit {
                        start: insert_at,
                        end: insert_at,
                        bytes,
                    });
                }
            }
            hit.fragment
        }
        None => None,
    };
    Some((section, fragment))
}

fn find_section_for_pos(raw_ranges: &[(usize, usize)], pos: usize) -> Option<usize> {
    if raw_ranges.is_empty() {
        return None;
    }
    if let Some(idx) = raw_ranges
        .iter()
        .position(|&(start, end)| pos >= start && pos < end)
    {
        return Some(idx);
    }
    // Boundary / slightly out-of-range positions belong to the nearest
    // preceding section, or the first section when before everything.
    let mut best: Option<usize> = None;
    for (idx, &(start, _end)) in raw_ranges.iter().enumerate() {
        if start <= pos {
            best = Some(idx);
        }
    }
    Some(best.unwrap_or(0))
}

struct AnchorHit {
    fragment: Option<String>,
    injection: Option<(usize, String, String)>,
}

fn find_anchor_before(html: &[u8], pos: usize) -> Option<AnchorHit> {
    let pos = pos.min(html.len());
    let tail = &html[pos..];
    let pgt_rel = tail.iter().position(|&b| b == b'>');
    let plt_rel = tail.iter().position(|&b| b == b'<');
    let include_tag = match pgt_rel {
        Some(pgt) => match plt_rel {
            Some(plt) if plt == 0 => true,
            Some(plt) => pgt < plt,
            None => false,
        },
        None => false,
    };
    let mut search_end = if include_tag {
        pos + pgt_rel? + 1
    } else {
        pos
    };
    while search_end > 0 {
        let Some(gt) = html[..search_end].iter().rposition(|&b| b == b'>') else {
            break;
        };
        let Some(lt) = html[..gt].iter().rposition(|&b| b == b'<') else {
            break;
        };
        let tag = &html[lt..=gt];
        if let Some(hit) = anchor_from_tag(tag, gt) {
            return Some(hit);
        }
        search_end = lt;
    }
    None
}

fn anchor_from_tag(tag: &[u8], gt_pos: usize) -> Option<AnchorHit> {
    if tag.len() < 3 || tag[0] != b'<' {
        return None;
    }
    let text = std::str::from_utf8(tag).ok()?;
    let mut p = 1usize;
    let bytes = text.as_bytes();
    while p < bytes.len() && !bytes[p].is_ascii_whitespace() && bytes[p] != b'>' && bytes[p] != b'/' {
        p += 1;
    }
    let tag_name = text[1..p].to_ascii_lowercase();
    let mut id: Option<String> = None;
    let mut name: Option<String> = None;
    let mut aid: Option<String> = None;
    while p < bytes.len() {
        while p < bytes.len() && (bytes[p].is_ascii_whitespace() || bytes[p] == b'/') {
            p += 1;
        }
        if p >= bytes.len() || bytes[p] == b'>' {
            break;
        }
        let name_start = p;
        while p < bytes.len()
            && !bytes[p].is_ascii_whitespace()
            && bytes[p] != b'='
            && bytes[p] != b'>'
            && bytes[p] != b'/'
        {
            p += 1;
        }
        let attr_name = text[name_start..p].to_ascii_lowercase();
        while p < bytes.len() && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        if p < bytes.len() && bytes[p] == b'=' {
            p += 1;
            while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            let value = if p < bytes.len() && (bytes[p] == b'"' || bytes[p] == b'\'') {
                let quote = bytes[p];
                p += 1;
                let start = p;
                while p < bytes.len() && bytes[p] != quote {
                    p += 1;
                }
                let v = &text[start..p];
                if p < bytes.len() {
                    p += 1;
                }
                v.to_string()
            } else {
                let start = p;
                while p < bytes.len()
                    && !bytes[p].is_ascii_whitespace()
                    && bytes[p] != b'>'
                {
                    p += 1;
                }
                text[start..p].to_string()
            };
            match attr_name.as_str() {
                "id" if id.is_none() && !value.is_empty() => id = Some(value),
                "name" if name.is_none() && !value.is_empty() => name = Some(value),
                "aid" if aid.is_none() && !value.is_empty() => aid = Some(value),
                _ => {}
            }
        } else {
            // boolean attribute; ensure loop progresses
            if p == name_start {
                p += 1;
            }
        }
    }
    if let Some(id) = id {
        return Some(AnchorHit {
            fragment: Some(id),
            injection: None,
        });
    }
    if tag_name == "a" {
        if let Some(name) = name {
            return Some(AnchorHit {
                fragment: Some(name),
                injection: None,
            });
        }
    }
    if let Some(aid) = aid {
        let sanitized: String = aid
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let fragment = format!("uly-aid-{sanitized}");
        let insert_at = if gt_pos > 0 && tag[gt_pos - 1] == b'/' {
            gt_pos - 1
        } else {
            gt_pos
        };
        return Some(AnchorHit {
            fragment: Some(fragment.clone()),
            injection: Some((insert_at, fragment.clone(), fragment)),
        });
    }
    None
}

fn find_ci(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle))
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn starts_with_ci(data: &[u8], prefix: &[u8]) -> bool {
    data.len() >= prefix.len() && data[..prefix.len()].eq_ignore_ascii_case(prefix)
}

fn is_base32(b: u8) -> bool {
    matches!(b, b'0'..=b'9' | b'A'..=b'V' | b'a'..=b'v')
}

fn decode_base32(text: &[u8]) -> Option<u64> {
    if text.is_empty() {
        return None;
    }
    let mut value: u64 = 0;
    for &b in text {
        let digit = match b {
            b'0'..=b'9' => (b - b'0') as u64,
            b'A'..=b'V' => (b - b'A' + 10) as u64,
            b'a'..=b'v' => (b - b'a' + 10) as u64,
            _ => return None,
        };
        value = value.checked_mul(32)?.checked_add(digit)?;
    }
    Some(value)
}

fn is_url_delimiter(b: u8) -> bool {
    matches!(b, b'"' | b'\'' | b')' | b'(' | b' ' | b'\t' | b'\r' | b'\n' | b'<' | b'>' | b',' | b';')
}

fn rewrite_kindle_embeds(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0usize;
    while i < data.len() {
        if i + 13 <= data.len() && data[i..i + 13].eq_ignore_ascii_case(b"kindle:embed:") {
            let mut p = i + 13;
            let start = p;
            while p < data.len() && is_base32(data[p]) {
                p += 1;
            }
            if p > start {
                if let Some(num) = decode_base32(&data[start..p]) {
                    while p < data.len() && !is_url_delimiter(data[p]) {
                        p += 1;
                    }
                    out.extend_from_slice(format!("azw3-image/{num}").as_bytes());
                    i = p;
                    continue;
                }
            }
        }
        out.push(data[i]);
        i += 1;
    }
    out
}

fn rewrite_kindle_flow_tags(data: &[u8], flows: &[Option<Vec<u8>>]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0usize;
    while i < data.len() {
        if data[i] == b'<' {
            // Find matching '>' respecting quoted attribute values.
            let mut p = i + 1;
            let mut quote: Option<u8> = None;
            while p < data.len() {
                let b = data[p];
                if let Some(q) = quote {
                    if b == q {
                        quote = None;
                    }
                } else if b == b'"' || b == b'\'' {
                    quote = Some(b);
                } else if b == b'>' {
                    break;
                }
                p += 1;
            }
            if p < data.len() {
                let tag = &data[i..=p];
                if let Some(rel) = find_ci(tag, b"kindle:flow:") {
                    let tok_start = i + rel + b"kindle:flow:".len();
                    let mut q = tok_start;
                    while q < data.len() && is_base32(data[q]) {
                        q += 1;
                    }
                    if q > tok_start {
                        if let Some(flow_num) = decode_base32(&data[tok_start..q]) {
                            let flow_num = flow_num as usize;
                            if flow_num >= 1 && flow_num < flows.len() {
                                if let Some(ref flow) = flows[flow_num] {
                                    let lower: Vec<u8> = flow
                                        .iter()
                                        .map(|b| b.to_ascii_lowercase())
                                        .collect();
                                    let has_svg = find_bytes(&lower, b"<svg").is_some();
                                    let has_image = find_bytes(&lower, b"<image").is_some();
                                    if !has_svg {
                                        let mut repl = b"<style type=\"text/css\">\n".to_vec();
                                        repl.extend_from_slice(flow);
                                        repl.extend_from_slice(b"\n</style>");
                                        out.extend_from_slice(&repl);
                                        i = p + 1;
                                        continue;
                                    } else if has_image {
                                        if let Some(svg_pos) = find_bytes(&lower, b"<svg") {
                                            out.extend_from_slice(&flow[svg_pos..]);
                                            i = p + 1;
                                            continue;
                                        }
                                    }
                                }
                            }
                            // Non-inline or invalid flow reference: drop the tag so
                            // no unresolved kindle: scheme survives into the DOM.
                            i = p + 1;
                            continue;
                        }
                    }
                }
                out.extend_from_slice(tag);
                i = p + 1;
                continue;
            }
        }
        out.push(data[i]);
        i += 1;
    }
    out
}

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
                let raw = decode_text(content, encoding);
                let name = collapse_ws(raw.trim_matches('\0'));
                if !name.is_empty() && meta.authors.len() < 32 && !meta.authors.contains(&name) {
                    meta.authors.push(truncate_chars(&name, 512));
                }
            }
            113 => {
                if meta.asin.is_none() {
                    let raw = decode_text(content, encoding);
                    let value = collapse_ws(raw.trim_matches('\0'));
                    if !value.is_empty() {
                        meta.asin = Some(truncate_chars(&value, 512));
                    }
                }
            }
            504 => {
                if meta.cde_content_key.is_none() {
                    let raw = decode_text(content, encoding);
                    let value = collapse_ws(raw.trim_matches('\0'));
                    if !value.is_empty() {
                        meta.cde_content_key = Some(truncate_chars(&value, 512));
                    }
                }
            }
            503 => {
                if meta.updated_title.is_none() {
                    let raw = decode_text(content, encoding);
                    let value = collapse_ws(raw.trim_matches('\0'));
                    if !value.is_empty() {
                        meta.updated_title = Some(truncate_chars(&value, 512));
                    }
                }
            }
            524 if meta.language.is_none() => {
                let raw = decode_text(content, encoding);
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

fn collapse_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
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

fn parse_azw3_image_ref(path: &str) -> Option<usize> {
    let mut parts = path.split('/');
    if parts.next() != Some("azw3-image") {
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

fn parse_section_filename(path: &str) -> Option<usize> {
    let lower = path.to_ascii_lowercase();
    let rest = lower.strip_prefix("azw3-")?;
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

fn is_skipped_resource_record(prefix: &[u8]) -> bool {
    const SKIP: [&[u8]; 11] = [
        b"FLIS", b"FCIS", b"SRCS", b"BOUN", b"FDST", b"DATP", b"AUDI", b"VIDE", b"RESC", b"CMET",
        b"PAGE",
    ];
    if prefix.starts_with(b"\xe9\x8e\r\n") {
        return true;
    }
    if SKIP.iter().any(|magic| prefix.starts_with(magic)) {
        return true;
    }
    if prefix.starts_with(b"FONT") || prefix.starts_with(b"CONT") || prefix.starts_with(b"CRES") {
        return true;
    }
    false
}

uly_format_api::export_format!(Azw3Source);
