//! WPS Office publication source (`.wps`, `.wpsx`, `.wpt`).
//!
//! The `.wps` extension is container-agnostic in the wild: a file with that
//! name may be an OOXML/ZIP package, a legacy OLE2 compound document, a
//! Kingsoft private-format file, or even RTF. This plugin therefore detects
//! the real container from the file header instead of trusting the extension:
//!
//! - **ZIP/OPC** containing `word/document.xml` (WordprocessingML) — decoded
//!   with the same converter used for `.docx`, including headings, tables,
//!   formatting, hyperlinks and embedded images. This covers `.wpsxWriter`
//!   files exported by modern WPS Office as well as `.wps` files that are
//!   really OOXML packages.
//! - **RTF** — best-effort plain-text extraction.
//! - **OLE2/CFB** (legacy binary `.wps`, Word `.doc` saved with a `.wps`
//!   extension, or Kingsoft's private format) — rejected with clear guidance
//!   to save as `.docx`/PDF in WPS Office, matching the reader's existing
//!   stance on legacy binary Word documents.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use uly_core::*;
use uly_word_convert::{
    convert_document_xml, media_type_for_name, normalize_target, read_metadata,
    read_numbering, read_notes, read_rels, read_zip_entry_string, ResourceEntry,
};
use zip::read::ZipArchive;

const MAX_XML_BYTES: usize = 8 * 1024 * 1024;

const OLE_SIGNATURE: &[u8] = &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
const ZIP_SIGNATURE: &[u8] = &[0x50, 0x4B, 0x03, 0x04];

pub struct WpsSource {
    info: PublicationInfo,
    html: Vec<u8>,
    zip_path: std::path::PathBuf,
    resources: Vec<ResourceEntry>,
    resource_by_target: HashMap<String, ResourceId>,
}

impl WpsSource {
    pub fn open(path: &Path, limits: &Limits) -> Result<Self, FormatError> {
        let mut file = File::open(path)?;
        let mut header = [0u8; 16];
        let n = file.read(&mut header).unwrap_or(0);
        drop(file);

        if n >= OLE_SIGNATURE.len() && &header[..OLE_SIGNATURE.len()] == OLE_SIGNATURE {
            return Err(FormatError::NotImplemented(
                "legacy binary WPS / OLE2 document is not supported; open it in WPS Office and save as .docx or PDF".into(),
            ));
        }

        if n >= 4 && &header[..4] == ZIP_SIGNATURE {
            return Self::open_ooxml(path, limits);
        }

        if n >= 5 && header[..5].iter().eq(b"{\\rtf") {
            return Self::open_rtf(path, limits);
        }

        Err(FormatError::NotImplemented(
            "unrecognized WPS document container; please save the file as .docx or PDF in WPS Office".into(),
        ))
    }

    fn open_ooxml(path: &Path, limits: &Limits) -> Result<Self, FormatError> {
        let file = File::open(path)?;
        let mut zip = ZipArchive::new(file)
            .map_err(|e| FormatError::InvalidArchive(format!("invalid WPS OOXML zip: {e}")))?;

        if zip.by_name("EncryptedPackage").is_ok() || zip.by_name("EncryptionInfo").is_ok() {
            return Err(FormatError::Encrypted);
        }
        if zip.by_name("word/document.xml").is_err() {
            return Err(FormatError::NotImplemented(
                "this WPS file is not a WordprocessingML document; please save it as .docx or PDF in WPS Office".into(),
            ));
        }

        let rels = read_rels(&mut zip, "word/_rels/document.xml.rels");
        let mut resources: Vec<ResourceEntry> = Vec::new();
        let mut resource_by_target: HashMap<String, ResourceId> = HashMap::new();
        let mut rel_targets: HashMap<String, (String, String)> = HashMap::new();

        for (rid, target, typ) in &rels {
            let target_norm = normalize_target(target);
            rel_targets.insert(rid.clone(), (target_norm.clone(), typ.clone()));
            if typ.to_ascii_lowercase().ends_with("/image") {
                if let Some(media_type) = media_type_for_name(&target_norm) {
                    let id = ResourceId(resources.len() as u32);
                    resource_by_target.insert(target_norm.clone(), id);
                    resource_by_target.insert(target.clone(), id);
                    let zip_path = if target_norm.starts_with('/') {
                        target_norm.trim_start_matches('/').to_string()
                    } else {
                        format!("word/{}", target_norm)
                    };
                    resources.push(ResourceEntry { id, path: zip_path, media_type: media_type.to_string(), kind: ResourceKind::Image });
                }
            }
        }

        let (title, authors, language) = read_metadata(&mut zip, path);
        let numbering = read_numbering(&mut zip);
        let notes = read_notes(&mut zip, &rel_targets, &resource_by_target, &numbering);
        let doc_xml = read_zip_entry_string(&mut zip, "word/document.xml", limits)?;
        let converted = convert_document_xml(&doc_xml, &rel_targets, &resource_by_target, &numbering, &notes)?;

        let mut html = String::from("<!doctype html><html><head><meta charset=\"utf-8\"></head><body>");
        html.push_str(&converted.html);
        html.push_str("</body></html>");

        let info = PublicationInfo { title, authors, language, identifier: None, toc: converted.toc };
        Ok(Self { info, html: html.into_bytes(), zip_path: path.to_path_buf(), resources, resource_by_target })
    }

    fn open_rtf(path: &Path, limits: &Limits) -> Result<Self, FormatError> {
        let mut file = File::open(path)?;
        let cap = limits.xml_bytes_max.min(MAX_XML_BYTES);
        let mut buf = Vec::new();
        (&mut file).take((cap as u64) + 1).read_to_end(&mut buf).map_err(FormatError::Io)?;
        if buf.len() > cap { return Err(FormatError::ResourceTooLarge); }

        let text = rtf_to_text(&String::from_utf8_lossy(&buf));
        let title = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Untitled").to_string();
        let mut html = String::from("<!doctype html><html><head><meta charset=\"utf-8\"></head><body>");
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            html.push_str("<p>");
            html.push_str(&escape_html(line.trim()));
            html.push_str("</p>\n");
        }
        html.push_str("</body></html>");

        let info = PublicationInfo { title, authors: Vec::new(), language: None, identifier: None, toc: Vec::new() };
        Ok(Self { info, html: html.into_bytes(), zip_path: path.to_path_buf(), resources: Vec::new(), resource_by_target: HashMap::new() })
    }
}

impl PublicationSource for WpsSource {
    fn info(&self) -> &PublicationInfo { &self.info }
    fn section_count(&self) -> usize { 1 }
    fn reading_start(&self) -> SectionId { SectionId(0) }

    fn resolve_reference(&mut self, _base: &ResourceBase, href: &str) -> ResolveOutcome {
        if href.is_empty() { return ResolveOutcome::Missing; }
        let lower = href.to_ascii_lowercase();
        if lower.starts_with("http:") || lower.starts_with("https:") || lower.starts_with("mailto:") || lower.starts_with("data:") {
            return ResolveOutcome::External;
        }
        if let Some(id) = href.strip_prefix("docimg:") {
            if let Ok(n) = id.parse::<u32>() {
                if let Some(entry) = self.resources.iter().find(|r| r.id.0 == n) {
                    return ResolveOutcome::Resource(ResourceRef {
                        id: entry.id,
                        kind: entry.kind,
                        media_type: entry.media_type.clone(),
                        base: ResourceBase(format!("wpsimg:{}", entry.id.0)),
                    });
                }
            }
        }
        let norm = normalize_target(href);
        if let Some(id) = self.resource_by_target.get(&norm).or_else(|| self.resource_by_target.get(href)) {
            if let Some(entry) = self.resources.iter().find(|r| r.id == *id) {
                return ResolveOutcome::Resource(ResourceRef {
                    id: entry.id,
                    kind: entry.kind,
                    media_type: entry.media_type.clone(),
                    base: ResourceBase(format!("wpsimg:{}", entry.id.0)),
                });
            }
        }
        ResolveOutcome::Missing
    }

    fn resolve_link(&mut self, _base: &ResourceBase, href: &str) -> LinkOutcome {
        let href = href.trim();
        let lower = href.to_ascii_lowercase();
        if lower.starts_with("http:") || lower.starts_with("https:") || lower.starts_with("mailto:") {
            return LinkOutcome::External;
        }
        if let Some(fragment) = href.strip_prefix('#') {
            let fragment = fragment.trim();
            if !fragment.is_empty() {
                return LinkOutcome::Section { section: SectionId(0), fragment: Some(fragment.to_string()) };
            }
        }
        LinkOutcome::Missing
    }

    fn load_section_raw(&mut self, id: SectionId, _limits: &Limits) -> Result<RawSection, FormatError> {
        if id.0 != 0 { return Err(FormatError::NotFound); }
        Ok(RawSection {
            section: SectionId(0),
            base: ResourceBase("wps:main".into()),
            media_type: "application/xhtml+xml".into(),
            bytes: self.html.clone(),
            language: self.info.language.clone(),
        })
    }

    fn resource_media_type(&self, id: ResourceId) -> Option<String> {
        self.resources.iter().find(|r| r.id == id).map(|r| r.media_type.clone())
    }

    fn resource_ref(&self, id: ResourceId) -> Option<ResourceRef> {
        self.resources.iter().find(|r| r.id == id).map(|r| ResourceRef {
            id: r.id,
            kind: r.kind,
            media_type: r.media_type.clone(),
            base: ResourceBase(format!("wpsimg:{}", r.id.0)),
        })
    }

    fn read_resource(&mut self, res: &ResourceRef, limits: &Limits) -> Result<Vec<u8>, FormatError> {
        let entry = self.resources.iter().find(|r| r.id == res.id).cloned().ok_or(FormatError::NotFound)?;
        let file = File::open(&self.zip_path)?;
        let mut zip = ZipArchive::new(file).map_err(|e| FormatError::InvalidArchive(format!("invalid WPS OOXML zip: {e}")))?;
        let mut zf = zip.by_name(&entry.path).map_err(|_| FormatError::NotFound)?;
        let cap = limits.image_bytes_max;
        let mut buf = Vec::new();
        (&mut zf).take((cap as u64) + 1).read_to_end(&mut buf).map_err(FormatError::Io)?;
        if buf.len() > cap { return Err(FormatError::ResourceTooLarge); }
        Ok(buf)
    }

    fn read_resource_prefix(&mut self, res: &ResourceRef, cap: usize, _complete: bool) -> Result<Vec<u8>, FormatError> {
        let entry = self.resources.iter().find(|r| r.id == res.id).cloned().ok_or(FormatError::NotFound)?;
        let file = File::open(&self.zip_path)?;
        let mut zip = ZipArchive::new(file).map_err(|e| FormatError::InvalidArchive(format!("invalid WPS OOXML zip: {e}")))?;
        let mut zf = zip.by_name(&entry.path).map_err(|_| FormatError::NotFound)?;
        let mut buf = Vec::new();
        (&mut zf).take(cap as u64).read_to_end(&mut buf).map_err(FormatError::Io)?;
        Ok(buf)
    }
}

/// Minimal RTF-to-text: skips non-text destination groups (font/color tables,
/// headers, metadata), decodes `\uN` Unicode and `\'xx` hex escapes, and keeps
/// paragraph/line breaks. Good enough for legacy WPS files saved as RTF;
/// rich layout is intentionally ignored.
fn rtf_to_text(rtf: &str) -> String {
    let bytes = rtf.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    // Stack of group states: true when the group is a non-text destination.
    let mut skipped: Vec<bool> = Vec::new();
    let mut pending_unicode: Option<i32> = None;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                i += 1;
                let mut dest = false;
                // Detect destination name right after `{`.
                if i < bytes.len() && bytes[i] == b'\\' {
                    let start = i + 1;
                    let mut end = start;
                    while end < bytes.len() && bytes[end].is_ascii_alphabetic() { end += 1; }
                    let word = &rtf[start..end];
                    if matches!(word, "fonttbl" | "colortbl" | "stylesheet" | "info" | "pict" | "object" | "header" | "footer" | "listtable" | "listoverridetable") {
                        dest = true;
                    }
                }
                skipped.push(dest);
            }
            b'}' => {
                i += 1;
                skipped.pop();
            }
            b'\\' if i + 1 < bytes.len() => {
                let c = bytes[i + 1];
                if c == b'\'' && i + 3 < bytes.len() {
                    if !skipped.iter().any(|&s| s) {
                        if let Ok(v) = u8::from_str_radix(&rtf[i + 2..i + 4], 16) {
                            out.push(v as char);
                        }
                    }
                    i += 4;
                } else if c.is_ascii_alphabetic() {
                    let start = i + 1;
                    let mut end = start;
                    while end < bytes.len() && bytes[end].is_ascii_alphabetic() { end += 1; }
                    let word = &rtf[start..end];
                    if !skipped.iter().any(|&s| s) {
                        if word == "u" {
                            let mut j = end;
                            while j < bytes.len() && bytes[j] == b' ' { j += 1; }
                            let mut digits = String::new();
                            while j < bytes.len() && (bytes[j] as char).is_ascii_digit() {
                                digits.push(bytes[j] as char);
                                j += 1;
                            }
                            if let Ok(code) = digits.parse::<i32>() {
                                pending_unicode = Some(if code < 0 { code + 65536 } else { code });
                            }
                            i = j;
                            continue;
                        }
                        if word == "par" || word == "line" { out.push('\n'); }
                        if word == "tab" { out.push('\t'); }
                    }
                    // consume optional numeric parameter and trailing space
                    let mut j = end;
                    while j < bytes.len() && (bytes[j] as char).is_ascii_digit() { j += 1; }
                    if j < bytes.len() && bytes[j] == b' ' && j + 1 < bytes.len() && !bytes[j + 1].is_ascii_alphabetic() { j += 1; }
                    i = j;
                } else {
                    if !skipped.iter().any(|&s| s) { out.push(c as char); }
                    i += 2;
                }
            }
            b'\n' | b'\r' => i += 1,
            c => {
                if !skipped.iter().any(|&s| s) {
                    if let Some(code) = pending_unicode.take() {
                        if let Some(ch) = char::from_u32(code as u32) { out.push(ch); }
                    } else if c >= 0x80 {
                        let start = i;
                        while i < bytes.len() && bytes[i] >= 0x80 { i += 1; }
                        out.push_str(&String::from_utf8_lossy(&bytes[start..i]));
                        continue;
                    } else {
                        out.push(c as char);
                    }
                }
                i += 1;
            }
        }
    }
    out
}

fn escape_html(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\u{00A0}' => o.push_str("&nbsp;"),
            _ => o.push(c),
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rtf_control_words_and_unicode_are_decoded() {
        let rtf = r"{\rtf1\ansi {\fonttbl{\f0 SimSun;}}WPS RTF \u20013?\u25991?\par Bold line\par}";
        let text = rtf_to_text(rtf);
        assert!(text.contains("WPS RTF"), "text: {text:?}");
        assert!(text.contains("中文"), "text: {text:?}");
        assert!(text.contains("Bold line"), "text: {text:?}");
        assert!(!text.contains("fonttbl"), "font table must be skipped: {text:?}");
    }
}

uly_format_api::export_format!(WpsSource);
