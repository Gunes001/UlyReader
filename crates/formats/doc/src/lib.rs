//! Microsoft Word publication source (.docx, and .doc detection).
//!
//! Supports Office Open XML `.docx` (WordprocessingML) documents by reading the
//! main document story (`word/document.xml`) and converting paragraphs, headings,
//! basic runs (bold/italic/underline/strike), hyperlinks, tables and embedded
//! images into a single sanitized HTML section. Metadata is read from
//! `docProps/core.xml` / `docProps/app.xml` when present.
//!
//! Legacy binary `.doc` (OLE compound) files are detected and reported with a
//! clear unsupported error (conversion to `.docx` is required). Encrypted
//! OOXML packages are rejected.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use uly_core::*;
use zip::read::ZipArchive;

use uly_word_convert::{
    convert_document_xml, media_type_for_name, normalize_target, read_metadata,
    read_numbering, read_notes, read_rels, read_zip_entry_string, ResourceEntry,
};
pub struct DocSource {
    info: PublicationInfo,
    html: Vec<u8>,
    zip_path: std::path::PathBuf,
    resources: Vec<ResourceEntry>,
    resource_by_target: HashMap<String, ResourceId>,
}

impl DocSource {
    pub fn open(path: &Path, limits: &Limits) -> Result<Self, FormatError> {
        let mut file = File::open(path)?;
        let mut header = [0u8; 8];
        let n = file.read(&mut header).unwrap_or(0);

        // Legacy binary .doc (OLE Compound File) signature
        if n >= 8 && header == [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1] {
            return Err(FormatError::NotImplemented(
                "legacy binary .doc is not supported; please convert the file to .docx".into(),
            ));
        }
        let is_zip = n >= 4 && header[0..4] == [0x50, 0x4B, 0x03, 0x04];
        if !is_zip {
            return Err(FormatError::NotImplemented(
                "unsupported Word document format (expected .docx OOXML); please convert to .docx".into(),
            ));
        }

        let file2 = File::open(path)?;
        let mut zip = ZipArchive::new(file2)
            .map_err(|e| FormatError::InvalidArchive(format!("invalid docx zip: {e}")))?;

        if zip.by_name("EncryptedPackage").is_ok() || zip.by_name("EncryptionInfo").is_ok() {
            return Err(FormatError::Encrypted);
        }

        let rels = read_rels(&mut zip, "word/_rels/document.xml.rels");
        let mut resources: Vec<ResourceEntry> = Vec::new();
        let mut resource_by_target: HashMap<String, ResourceId> = HashMap::new();
        let mut rel_targets: HashMap<String, (String, String)> = HashMap::new(); // rId -> (target, type)

        for (rid, target, typ) in &rels {
            let target_norm = normalize_target(target);
            rel_targets.insert(rid.clone(), (target_norm.clone(), typ.clone()));
            let t = typ.to_ascii_lowercase();
            if t.ends_with("/image") {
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

        let mut html = String::new();
        html.push_str("<!doctype html><html><head><meta charset=\"utf-8\"></head><body>");
        html.push_str(&converted.html);
        html.push_str("</body></html>");

        let info = PublicationInfo { title, authors, language, identifier: None, toc: converted.toc };
        Ok(Self { info, html: html.into_bytes(), zip_path: path.to_path_buf(), resources, resource_by_target })
    }
}

impl PublicationSource for DocSource {
    fn info(&self) -> &PublicationInfo { &self.info }
    fn section_count(&self) -> usize { 1 }
    fn reading_start(&self) -> SectionId { SectionId(0) }

    fn resolve_reference(&mut self, _base: &ResourceBase, href: &str) -> ResolveOutcome {
        let href = href.trim();
        if href.is_empty() { return ResolveOutcome::Missing; }
        let lower = href.to_ascii_lowercase();
        if lower.starts_with("http:") || lower.starts_with("https:") || lower.starts_with("mailto:") || lower.starts_with("data:") {
            return ResolveOutcome::External;
        }
        if lower.starts_with('#') { return ResolveOutcome::Missing; }
        if let Some(id) = href.strip_prefix("docimg:") {
            if let Ok(n) = id.parse::<u32>() {
                if let Some(entry) = self.resources.iter().find(|r| r.id.0 == n) {
                    return ResolveOutcome::Resource(ResourceRef { id: entry.id, kind: entry.kind, media_type: entry.media_type.clone(), base: ResourceBase(format!("docimg:{}", entry.id.0)) });
                }
            }
        }
        let norm = normalize_target(href);
        if let Some(id) = self.resource_by_target.get(&norm).or_else(|| self.resource_by_target.get(href)) {
            if let Some(entry) = self.resources.iter().find(|r| r.id == *id) {
                return ResolveOutcome::Resource(ResourceRef { id: entry.id, kind: entry.kind, media_type: entry.media_type.clone(), base: ResourceBase(format!("docimg:{}", entry.id.0)) });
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
        Ok(RawSection { section: SectionId(0), base: ResourceBase("doc:main".into()), media_type: "application/xhtml+xml".into(), bytes: self.html.clone(), language: self.info.language.clone() })
    }

    fn resource_media_type(&self, id: ResourceId) -> Option<String> {
        self.resources.iter().find(|r| r.id == id).map(|r| r.media_type.clone())
    }

    fn resource_ref(&self, id: ResourceId) -> Option<ResourceRef> {
        self.resources.iter().find(|r| r.id == id).map(|r| ResourceRef { id: r.id, kind: r.kind, media_type: r.media_type.clone(), base: ResourceBase(format!("docimg:{}", r.id.0)) })
    }

    fn read_resource(&mut self, res: &ResourceRef, limits: &Limits) -> Result<Vec<u8>, FormatError> {
        let entry = self.resources.iter().find(|r| r.id == res.id).cloned().ok_or(FormatError::NotFound)?;
        let file = File::open(&self.zip_path)?;
        let mut zip = ZipArchive::new(file).map_err(|e| FormatError::InvalidArchive(format!("invalid docx zip: {e}")))?;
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
        let mut zip = ZipArchive::new(file).map_err(|e| FormatError::InvalidArchive(format!("invalid docx zip: {e}")))?;
        let mut zf = zip.by_name(&entry.path).map_err(|_| FormatError::NotFound)?;
        let mut buf = Vec::new();
        (&mut zf).take(cap as u64).read_to_end(&mut buf).map_err(FormatError::Io)?;
        Ok(buf)
    }
}

uly_format_api::export_format!(DocSource);
