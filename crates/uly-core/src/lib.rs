//! Format-independent domain types, themes, limits, locations, and traits.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub mod mathml;
pub use mathml::normalize_mathml_tables;
pub mod typography;
pub use typography::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BookId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SectionId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ResourceId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Affinity {
    Before,
    After,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Locator {
    Start,
    End,
    Named { id: String },
    DomPoint {
        path: Vec<u16>,
        utf16_offset: u32,
        affinity: Affinity,
    },
}

impl Default for Locator {
    fn default() -> Self {
        Locator::Start
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadingLocation {
    pub section: SectionId,
    pub anchor: Locator,
}

impl ReadingLocation {
    pub fn start(section: SectionId) -> Self {
        Self { section, anchor: Locator::Start }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TocItem {
    pub title: String,
    pub section: SectionId,
    pub fragment: Option<String>,
    pub depth: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublicationInfo {
    pub title: String,
    pub authors: Vec<String>,
    pub language: Option<String>,
    pub identifier: Option<String>,
    pub toc: Vec<TocItem>,
}

/// Per-page geometry and render-plan diagnostics reported by a format plugin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageDiagnostics {
    pub section: SectionId,
    /// False when the page box is invalid or cannot be rendered.
    pub valid: bool,
    /// Display-oriented page size in PDF points (after rotation).
    pub width_pt: f64,
    pub height_pt: f64,
    pub rotation: u16,
    /// Bounded raster size the reader will render this page at.
    pub render_width: u32,
    pub render_height: u32,
    /// Rendered pixels per PDF point (long edge is capped by the plugin).
    pub scale: f64,
}

/// EPUB 3 conformance and cleanup audit reported by the EPUB plugin.
/// Counts are collected from a bounded scan of the OPF and packaged chapters /
/// stylesheets; `scan_truncated` is set when the archive exceeds scan limits.
/// Coverage and skip counters explain exactly what was and was not scanned.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct EpubAudit {
    pub package_version: String,
    pub is_epub3: bool,
    pub has_nav: bool,
    pub has_ncx: bool,
    pub has_guide: bool,
    pub has_dcterms_modified: bool,
    pub has_legacy_cover_meta: bool,
    /// Spine documents whose media type is neither XHTML nor SVG.
    pub spine_legacy_docs: usize,
    /// Manifest entries pointing at remote URLs.
    pub remote_manifest_items: usize,
    /// Markup attributes (src/href/poster/data) pointing at remote URLs.
    pub remote_resource_refs: usize,
    pub scripts: usize,
    pub inline_events: usize,
    /// `style` attributes plus `<style>` blocks.
    pub inline_styles: usize,
    /// Elements such as iframe/object/embed/form/audio/video/canvas/link/meta.
    pub removed_elements: usize,
    pub legacy_attrs: usize,
    pub css_imports: usize,
    pub css_remote_refs: usize,
    pub css_legacy_prefixes: usize,
    pub css_local_fonts: usize,
    pub unsafe_css: usize,
    pub scanned_documents: usize,
    pub scanned_stylesheets: usize,
    pub scan_truncated: bool,
    /// Total XHTML/HTML documents and CSS stylesheets targeted by the audit.
    pub total_documents: usize,
    pub total_stylesheets: usize,
    /// Total uncompressed bytes of all audit target files.
    pub total_target_bytes: usize,
    /// Bytes actually read and scanned by the audit.
    pub scanned_bytes: usize,
    /// Audit limits enforced during the scan.
    pub document_limit: usize,
    pub stylesheet_limit: usize,
    pub scan_bytes_limit: usize,
    pub document_bytes_limit: usize,
    pub stylesheet_bytes_limit: usize,
    /// Files skipped, grouped by the exact limit or failure that stopped them.
    pub skipped_due_to_document_limit: usize,
    pub skipped_due_to_stylesheet_limit: usize,
    pub skipped_due_to_byte_limit: usize,
    pub skipped_due_to_file_size_limit: usize,
    pub skipped_due_to_read_error: usize,
    /// First few manifest paths that were not scanned (bounded sample).
    pub skipped_paths: Vec<String>,

    // EPUBCheck-inspired structural checks (OCF container / OPF package).
    /// `mimetype` entry absent (PKG_006).
    pub mimetype_missing: bool,
    /// `mimetype` is not the first ZIP entry (PKG_006).
    pub mimetype_not_first: bool,
    /// `mimetype` is compressed instead of Stored (PKG_006).
    pub mimetype_not_stored: bool,
    /// `mimetype` body is not exactly `application/epub+zip` (PKG_007).
    pub mimetype_bad_content: bool,
    /// ZIP entries colliding after case-folding (OPF_060).
    pub duplicate_entries_folded: usize,
    /// Entry names containing spaces (PKG_010).
    pub spaces_in_names: usize,
    /// Packaged resources placed under META-INF/ (PKG_025).
    pub resources_in_meta_inf: usize,
    /// `unique-identifier` missing or not resolving to an element (OPF_030/048).
    pub missing_unique_identifier: bool,
    /// Linear spine `idref`s that do not resolve to a manifest item (OPF_049).
    pub unresolved_spine_idrefs: usize,
    /// Manifest items whose files are absent from the archive (RSC_007).
    pub missing_manifest_files: usize,
    /// Packaged content files not declared in the manifest (OPF_003).
    pub undeclared_content_files: usize,

    // Bounded markup / CSS / accessibility checks modeled on EPUBCheck.
    /// Empty `href` attributes (HTM_045).
    pub empty_hrefs: usize,
    /// Relative URLs carrying a query component (RSC_033).
    pub query_hrefs: usize,
    /// Remote references that are not HTTPS (RSC_031).
    pub non_https_remotes: usize,
    /// `direction` / `unicode-bidi` declarations forbidden in EPUB CSS (CSS_001).
    pub css_forbidden_props: usize,
    /// Empty `url()` references (CSS_002).
    pub css_empty_urls: usize,
    /// `<img>` elements without an `alt` attribute (accessibility).
    pub imgs_missing_alt: usize,
    /// Legacy raster math formulas: bitmap `<img>` (GIF/PNG/JPEG/WebP) carrying
    /// LaTeX-like `alt` text from TeX4ht/Calibre conversions, convertible to MathML.
    pub legacy_raster_math_images: usize,

    // Additional structural/semantic checks (metadata, XML, ids, links).
    /// Required `dc:title` missing or empty (OPF_041/042).
    pub missing_title: bool,
    /// Required `dc:language` missing or empty (OPF_041/042).
    pub missing_language: bool,
    /// Duplicate `id` values on manifest items (OPF_061).
    pub duplicate_manifest_ids: usize,
    /// `dcterms:modified` is present but malformed/not UTC, or appears more than once.
    pub dcterms_modified_invalid: bool,
    /// Content documents that fail well-formed XML parsing (EPUB3 XHTML requirement).
    pub malformed_documents: usize,
    /// EPUB3 nav document exists but has no `epub:type="toc"` navigation.
    pub nav_without_toc: bool,
    /// Duplicate `id` (or legacy `name`) values within a single content document.
    pub duplicate_document_ids: usize,
    /// Local `href`/`src` targets that do not resolve to a packaged file.
    pub broken_resource_links: usize,
    /// Local fragment links (`#id`) whose target id is missing in the target document.
    pub broken_fragments: usize,
}

/// Optional format-level diagnostics used by the reading checkup. Formats
/// without extra metadata can omit this (the host falls back to generic checks).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SourceDiagnostics {
    pub pages: Vec<PageDiagnostics>,
    pub title_from_metadata: bool,
    pub author_from_metadata: bool,
    pub outline_raw: usize,
    pub outline_dropped_invalid: usize,
    pub outline_truncated: bool,
    /// Present for EPUB sources; other formats leave this as `None`.
    pub epub: Option<EpubAudit>,
}

/// Options controlling TXT table-of-contents detection.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TocOptions {
    /// `None` / `"auto"` chooses the best built-in rule, another string selects a
    /// built-in rule id, and `"custom"` uses `custom_regex`.
    pub rule: Option<String>,
    pub custom_regex: Option<String>,
    pub min_chapter_chars: usize,
    pub max_chapter_chars: usize,
}

impl Default for TocOptions {
    fn default() -> Self {
        Self {
            rule: None,
            custom_regex: None,
            min_chapter_chars: 100,
            max_chapter_chars: 50_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TocRuleInfo {
    pub id: String,
    pub name: String,
    pub description: String,
    pub match_count: usize,
}

/// Result of running TOC detection without changing the open book.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TocGeneration {
    pub rule_id: String,
    pub rule_name: String,
    pub chapter_count: usize,
    pub section_count: usize,
    pub toc: Vec<TocItem>,
    pub warnings: Vec<String>,
    pub fallback_used: bool,
}

/// Result of applying a TOC plan to the open book.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TocApplyResult {
    pub generation: TocGeneration,
    pub rules: Vec<TocRuleInfo>,
    pub anchor_section: Option<SectionId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    Image,
    Font,
    Stylesheet,
    Other,
}

/// Adapter-normalized archive/virtual path of a document or resource.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ResourceBase(pub String);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceRef {
    pub id: ResourceId,
    pub kind: ResourceKind,
    pub media_type: String,
    /// Archive path of this resource (used as base for references inside it).
    pub base: ResourceBase,
}

/// Optional target size for a resource read. Plugins that rasterize on demand
/// (PDF pages) render at this device-pixel width; other formats ignore it and
/// return their original bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceTarget {
    pub width_px: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ResolveOutcome {
    Resource(ResourceRef),
    External,
    Missing,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LinkOutcome {
    Section { section: SectionId, fragment: Option<String> },
    External,
    Missing,
}

#[derive(Debug, Clone)]
pub struct RawSection {
    pub section: SectionId,
    pub base: ResourceBase,
    pub media_type: String,
    pub bytes: Vec<u8>,
    pub language: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResourceInfo {
    pub id: ResourceId,
    pub kind: ResourceKind,
    pub media_type: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// Intrinsic page size of a fixed-layout (pre-paginated) EPUB section, taken
/// from its XHTML viewport metadata. The frontend uses this ratio and renders
/// the section as a single edge-to-edge page instead of reflowing columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct FixedPage {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct SectionDocument {
    pub section: SectionId,
    pub html: String,
    pub css: String,
    pub lang: Option<String>,
    pub dir: String,
    pub resources: Vec<ResourceInfo>,
    pub fonts_ready: Vec<ResourceId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fixed_page: Option<FixedPage>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NamedAnchor {
    pub id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UserErrorCode {
    InvalidArchive,
    UnsupportedFormat,
    DrmProtected,
    FixedLayout,
    InvalidPackage,
    EmptySpine,
    SectionFailed,
    InternalError,
}

#[derive(Debug, Clone, Serialize)]
pub struct UserError {
    pub code: String,
    pub message: String,
    pub hint: Option<String>,
}

impl UserError {
    pub fn new(code: &str, message: &str, hint: Option<&str>) -> Self {
        Self { code: code.to_string(), message: message.to_string(), hint: hint.map(|s| s.to_string()) }
    }
}

// ---------------------------------------------------------------------------
// Limits (provisional, calibrated in P0/P1 memory work)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Limits {
    pub archive_bytes_max: u64,
    pub archive_entries_max: usize,
    pub archive_total_uncompressed_max: u64,
    pub xml_bytes_max: usize,
    pub xhtml_bytes_max: usize,
    pub markdown_bytes_max: usize,
    pub txt_bytes_max: usize,
    pub css_sheet_bytes_max: usize,
    pub css_total_bytes_max: usize,
    pub image_bytes_max: usize,
    pub image_dimension_max: u32,
    pub image_pixels_max: u64,
    pub image_probe_prefix_max: usize,
    pub font_bytes_max: usize,
    pub metadata_bytes_max: usize,
    pub toc_items_max: usize,
    pub toc_depth_max: usize,
    pub cache_bytes_max: usize,
    pub transient_bytes_max: usize,
    pub ipc_message_bytes_max: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            archive_bytes_max: 2 * 1024 * 1024 * 1024,
            archive_entries_max: 10_000,
            archive_total_uncompressed_max: 2 * 1024 * 1024 * 1024,
            xml_bytes_max: 4 * 1024 * 1024,
            xhtml_bytes_max: 8 * 1024 * 1024,
            markdown_bytes_max: 8 * 1024 * 1024,
            // Total plain-text file cap; text is chunked into sections and each
            // rendered section is still bounded by xhtml_bytes_max.
            txt_bytes_max: 64 * 1024 * 1024,
            css_sheet_bytes_max: 2 * 1024 * 1024,
            css_total_bytes_max: 2 * 1024 * 1024,
            image_bytes_max: 40 * 1024 * 1024,
            image_dimension_max: 10_000,
            image_pixels_max: 32_000_000,
            image_probe_prefix_max: 256 * 1024,
            font_bytes_max: 20 * 1024 * 1024,
            metadata_bytes_max: 2 * 1024 * 1024,
            toc_items_max: 2048,
            toc_depth_max: 8,
            cache_bytes_max: 64 * 1024 * 1024,
            transient_bytes_max: 16 * 1024 * 1024,
            ipc_message_bytes_max: 16 * 1024 * 1024,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FormatError {
    #[error("unsupported format")]
    UnsupportedFormat,
    #[error("format not implemented yet: {0}")]
    NotImplemented(String),
    #[error("invalid archive: {0}")]
    InvalidArchive(String),
    #[error("resource too large")]
    ResourceTooLarge,
    #[error("book is encrypted")]
    Encrypted,
    #[error("fixed-layout books are not supported yet")]
    FixedLayout,
    #[error("invalid package: {0}")]
    InvalidPackage(String),
    #[error("invalid document: {0}")]
    InvalidDocument(String),
    #[error("resource not found")]
    NotFound,
    #[error("I/O error")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum ContentError {
    #[error("section too large")]
    SectionTooLarge,
    #[error("malformed content: {0}")]
    Malformed(String),
    #[error("normalization failed: {0}")]
    Other(String),
}

// ---------------------------------------------------------------------------
// ReadingTheme
// ---------------------------------------------------------------------------

/// Reading background palette id (settings call this 背景颜色).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeId {
    EyeCare,
    Green,
    Warm,
    White,
    Dark,
}

impl Default for ThemeId {
    fn default() -> Self {
        // Warm Editorial is the default reading surface (ink on warm paper).
        ThemeId::Warm
    }
}

impl ThemeId {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "eye-care" => Some(ThemeId::EyeCare),
            "green" => Some(ThemeId::Green),
            "warm" => Some(ThemeId::Warm),
            "white" => Some(ThemeId::White),
            "dark" => Some(ThemeId::Dark),
            _ => None,
        }
    }
}

/// How publisher colors (text, backgrounds, borders) interact with the reading theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ColorMode {
    /// Honor the publication's own palette (default).
    Publisher,
    /// Map publication colors onto the active reading theme's roles.
    Theme,
}

impl Default for ColorMode {
    fn default() -> Self {
        ColorMode::Publisher
    }
}

impl ColorMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "publisher" => Some(ColorMode::Publisher),
            "theme" => Some(ColorMode::Theme),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReaderSettings {
    /// Font id from `font_options()`: "songti" (default) | "source-serif" | "wenkai" | "kaiti" | "pingfang".
    pub font: String,
    pub font_size_px: f32,
    pub line_height: f32,
    pub paragraph_gap_em: f32,
    pub letter_spacing_em: f32,
    pub background: ThemeId,
    /// Publisher color policy; defaults to following the publication palette.
    #[serde(default)]
    pub color_mode: ColorMode,
    /// Explicit first-line indent; `None` follows the section language profile.
    #[serde(default)]
    pub paragraph_indent_em: Option<f32>,
    /// Explicit body alignment; `None` follows the section language profile.
    #[serde(default)]
    pub text_align: Option<TextAlign>,
    /// Which reader settings were explicitly chosen by the user. Legacy
    /// settings files without this field are migrated in [`Self::normalized`].
    #[serde(default)]
    pub typography_overrides: Option<TypographyOverrides>,
}

impl Default for ReaderSettings {
    fn default() -> Self {
        Self {
            // Profile-neutral baseline: language profiles select the actual
            // reading stack when no explicit user font override is present.
            font: DEFAULT_FONT_ID.into(),
            font_size_px: 20.0,
            // Comfortable literary reading rhythm: generous leading, a restrained
            // paragraph gap, and light tracking.
            line_height: 1.9,
            paragraph_gap_em: 0.6,
            letter_spacing_em: 0.03,
            background: ThemeId::Warm,
            color_mode: ColorMode::Publisher,
            paragraph_indent_em: None,
            text_align: None,
            typography_overrides: Some(TypographyOverrides::default()),
        }
    }
}

impl ReaderSettings {
    /// Clamp all values to supported ranges and normalize the font id.
    ///
    /// Legacy settings files (written before multilingual typography) carry no
    /// override flags; values that differ from the old defaults are inferred to
    /// be explicit user choices so existing preferences keep applying.
    pub fn normalized(mut self) -> Self {
        self.font = normalize_font_id(&self.font);
        self.font_size_px = if self.font_size_px.is_finite() { self.font_size_px.clamp(15.0, 32.0) } else { 20.0 };
        self.line_height = if self.line_height.is_finite() { self.line_height.clamp(1.4, 2.4) } else { 1.9 };
        self.paragraph_gap_em = if self.paragraph_gap_em.is_finite() { self.paragraph_gap_em.clamp(0.0, 1.8) } else { 0.6 };
        self.letter_spacing_em = if self.letter_spacing_em.is_finite() {
            self.letter_spacing_em.clamp(-0.02, 0.2)
        } else {
            0.03
        };
        self.paragraph_indent_em = self
            .paragraph_indent_em
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(0.0, 6.0));
        let baseline = ReaderSettings::default();
        let mut overrides = self.typography_overrides.unwrap_or_else(|| {
            // Legacy migration: compare with the pre-multilingual defaults.
            TypographyOverrides {
                font: self.font != baseline.font,
                line_height: (self.line_height - baseline.line_height).abs() > 1e-4,
                paragraph_gap: (self.paragraph_gap_em - baseline.paragraph_gap_em).abs() > 1e-4,
                paragraph_indent: self.paragraph_indent_em.is_some(),
                text_align: self.text_align.is_some(),
                letter_spacing: (self.letter_spacing_em - baseline.letter_spacing_em).abs() > 1e-4,
            }
        });
        // Optional explicit values are authoritative for their own flags.
        overrides.paragraph_indent = self.paragraph_indent_em.is_some();
        overrides.text_align = self.text_align.is_some();
        self.typography_overrides = Some(overrides);
        self
    }
}

/// Default reading typeface: a Chinese serif (Songti SC on macOS, with the
/// bundled Source Han Serif fallback in the same stack).
pub const DEFAULT_FONT_ID: &str = "songti";

pub fn normalize_font_id(id: &str) -> String {
    match id {
        "wenkai" | "source-serif" | "songti" | "kaiti" | "pingfang" => id.to_string(),
        _ => DEFAULT_FONT_ID.into(),
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FontChoice {
    pub id: &'static str,
    pub label: &'static str,
}

pub fn font_options() -> Vec<FontChoice> {
    vec![
        FontChoice { id: "songti", label: "宋体-简（默认 · 系统）" },
        FontChoice { id: "source-serif", label: "思源宋体（内置）" },
        FontChoice { id: "wenkai", label: "霞鹜文楷（内置）" },
        FontChoice { id: "kaiti", label: "楷体-简（系统）" },
        FontChoice { id: "pingfang", label: "苹方-简（系统）" },
    ]
}

#[derive(Debug, Clone, Serialize)]
pub struct BackgroundChoice {
    pub id: ThemeId,
    pub label: &'static str,
    pub background: String,
    pub heading_primary: String,
    pub text: String,
    pub secondary: String,
}

pub fn background_options() -> Vec<BackgroundChoice> {
    vec![
        BackgroundChoice {
            id: ThemeId::Warm,
            label: "暖纸 · 默认",
            background: "#F7F4EC".into(),
            heading_primary: "#292720".into(),
            text: "#403D36".into(),
            secondary: "#746E64".into(),
        },
        BackgroundChoice {
            id: ThemeId::Dark,
            label: "夜间",
            background: "#24231F".into(),
            heading_primary: "#E9E0D0".into(),
            text: "#C9C2B5".into(),
            secondary: "#91897D".into(),
        },
        BackgroundChoice {
            id: ThemeId::EyeCare,
            label: "护眼暖沙",
            background: "#E8E1CF".into(),
            heading_primary: "#2E2C27".into(),
            text: "#423F38".into(),
            secondary: "#625B4E".into(),
        },
        BackgroundChoice {
            id: ThemeId::Green,
            label: "豆绿护眼",
            background: "#CBE3CF".into(),
            heading_primary: "#223126".into(),
            text: "#354739".into(),
            secondary: "#4E6353".into(),
        },
        BackgroundChoice {
            id: ThemeId::White,
            label: "素纸",
            background: "#FAF8F2".into(),
            heading_primary: "#26241F".into(),
            text: "#3E3B35".into(),
            secondary: "#6B665D".into(),
        },
    ]
}

/// Editorial ink palette. Every reading-surface color is named by its role so
/// components never hard-code raw colors: background, chapter-title ink,
/// section-heading ink, body ink, and secondary information ink.
#[derive(Debug, Clone, Serialize)]
pub struct ThemeColors {
    pub background: String,
    /// Mat / desk surface behind the paper sheet (slightly removed from the
    /// paper tone so the page reads as a physical sheet resting on it).
    pub surface: String,
    /// Shadow ink used for the sheet's soft edge shadows and paper grain.
    pub shadow: String,
    pub heading_primary: String,
    pub heading_secondary: String,
    pub text: String,
    pub secondary: String,
    pub rule: String,
    pub rule_strong: String,
    pub selection: String,
}

/// GitHub-like syntax highlighting palette for code blocks, kept in the same
/// reading palette family as the page so light/dark themes stay coherent.
#[derive(Debug, Clone, Serialize)]
pub struct CodeColors {
    pub background: String,
    pub border: String,
    pub text: String,
    pub comment: String,
    pub keyword: String,
    pub string: String,
    pub number: String,
    pub function: String,
    pub tag: String,
    pub variable: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct FontStacks {
    pub latin_cjk: String,
    pub traditional: String,
    pub quote: String,
    pub heading: String,
    pub mono: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct TypographySpec {
    pub font_size_px: f32,
    pub line_height: f32,
    pub paragraph_gap_em: f32,
    pub paragraph_indent_em: f32,
    pub letter_spacing_em: f32,
    pub max_measure_em: f32,
    pub font_stacks: FontStacks,
}

/// Portrait page aspect ratios (height / width) for book-like reading pages.
///
/// A5 (148 × 210 mm) is the default literary-book reference; B5 (176 × 250 mm)
/// is the alternative for larger reading layouts. These are visual proportions
/// for reflowable content, not physical paper sizes or fixed EPUB dimensions.
pub const A5_ASPECT_RATIO: f32 = 210.0 / 148.0;
pub const B5_ASPECT_RATIO: f32 = 250.0 / 176.0;

/// Named page proportion presets. Themes may also set `PageSpec::aspect_ratio`
/// directly for a custom proportion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PageFormat {
    A5,
    B5,
}

impl Default for PageFormat {
    fn default() -> Self {
        PageFormat::A5
    }
}

impl PageFormat {
    /// Page height divided by page width.
    pub fn aspect_ratio(self) -> f32 {
        match self {
            PageFormat::A5 => A5_ASPECT_RATIO,
            PageFormat::B5 => B5_ASPECT_RATIO,
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "a5" | "A5" => Some(PageFormat::A5),
            "b5" | "B5" => Some(PageFormat::B5),
            _ => None,
        }
    }
}

/// Page geometry contract shared by Rust and the frontend.
///
/// The page is one portrait sheet with a fixed aspect ratio, scaled uniformly
/// to fit inside the viewport (never overflowing it) and centered on both axes.
/// Inner margins and typography scale with the page so the composition stays
/// balanced at every window size. The surrounding surface uses a distinct mat
/// color (`ThemeColors::surface`) and the sheet carries soft edge shadows and
/// a faint paper grain for a physical page feel.
#[derive(Debug, Clone, Serialize)]
pub struct PageSpec {
    pub format: PageFormat,
    /// Page height / width. Defaults to A5 (210 / 148 ≈ 1.419).
    pub aspect_ratio: f32,
    /// Breathing room around the page as a fraction of min(viewport w, h).
    pub viewport_padding_ratio: f32,
    /// Minimum breathing room around the page in CSS px (clamped on tiny windows
    /// so the page still fits).
    pub viewport_padding_min_px: f32,
    /// Inner page margin on each side as a fraction of page width.
    pub page_padding_x_ratio: f32,
    /// Inner page margin top and bottom as a fraction of page height.
    pub page_padding_y_ratio: f32,
    /// Page width at which the user's font size applies 1:1; typography scales
    /// proportionally with page width around this reference.
    pub reference_width_px: f32,
    /// Clamps for proportional typography scaling on very small/large pages.
    pub min_type_scale: f32,
    pub max_type_scale: f32,
    /// Effective body font never drops below this many CSS px.
    pub min_font_px: f32,
    /// Off-screen multicol column gap in em (page step = column + gap).
    pub column_gap_em: f32,
}

impl Default for PageSpec {
    fn default() -> Self {
        Self {
            format: PageFormat::A5,
            aspect_ratio: A5_ASPECT_RATIO,
            viewport_padding_ratio: 0.025,
            viewport_padding_min_px: 12.0,
            page_padding_x_ratio: 0.085,
            page_padding_y_ratio: 0.075,
            reference_width_px: 800.0,
            min_type_scale: 0.75,
            max_type_scale: 1.6,
            min_font_px: 13.0,
            column_gap_em: 2.0,
        }
    }
}

impl PageSpec {
    /// Page spec for a named format preset (A5 default, B5 larger-layout alternative).
    pub fn for_format(format: PageFormat) -> Self {
        Self { format, aspect_ratio: format.aspect_ratio(), ..Self::default() }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ReadingTheme {
    pub id: ThemeId,
    pub colors: ThemeColors,
    pub code: CodeColors,
    pub typography: TypographySpec,
    pub page: PageSpec,
    /// Paper-like surface for dark-theme image plates (white/transparent artwork);
    /// light themes derive their plates from existing paper/ink roles instead.
    pub media_plate: String,
}

pub fn font_stacks_for(font_id: &str) -> FontStacks {
    // Bundled Source Serif 4 (Latin) leads every serif stack: it is the Latin
    // companion to Source Han Serif, scaled 107% in @font-face to match CJK
    // optical size. Kaiti/Kai quotes use the same Latin serif for consistency.
    const KAI_QUOTE: &str =
        "\"Uly Latin Serif\", \"Kaiti SC\", \"STKaiti\", \"Kaiti TC\", \"Songti SC\", \"Songti TC\", serif";
    const MONO: &str = "\"SF Mono\", \"Menlo\", \"Songti SC\", monospace";
    match font_id {
        "source-serif" => FontStacks {
            latin_cjk: "\"Uly Latin Serif\", \"Uly Source Serif\", \"Songti SC\", \"STSong\", \"Songti TC\", \"PingFang SC\", serif".into(),
            traditional: "\"Uly Latin Serif\", \"Uly Source Serif\", \"Songti TC\", \"Songti SC\", \"STSong\", \"PingFang TC\", serif".into(),
            quote: KAI_QUOTE.into(),
            heading: "\"Uly Latin Serif\", \"Uly Source Serif\", \"Songti SC\", \"STSong\", \"Songti TC\", serif".into(),
            mono: MONO.into(),
        },
        "wenkai" => FontStacks {
            latin_cjk: "\"Uly Latin Serif\", \"Uly WenKai\", \"Songti SC\", \"Uly Source Serif\", \"STSong\", \"Songti TC\", \"PingFang SC\", serif".into(),
            traditional: "\"Uly Latin Serif\", \"Uly WenKai\", \"Songti TC\", \"Songti SC\", \"Uly Source Serif\", \"STSong\", \"PingFang TC\", serif".into(),
            quote: "\"Uly Latin Serif\", \"Kaiti SC\", \"STKaiti\", \"Kaiti TC\", \"Uly WenKai\", \"Songti SC\", serif".into(),
            heading: "\"Uly Latin Serif\", \"Uly WenKai\", \"Songti SC\", \"STSong\", \"Songti TC\", serif".into(),
            mono: MONO.into(),
        },
        "kaiti" => FontStacks {
            latin_cjk: "\"Uly Latin Serif\", \"Kaiti SC\", \"STKaiti\", \"Kaiti TC\", \"Songti SC\", \"STSong\", serif".into(),
            traditional: "\"Uly Latin Serif\", \"Kaiti TC\", \"Kaiti SC\", \"STKaiti\", \"Songti TC\", \"Songti SC\", serif".into(),
            quote: KAI_QUOTE.into(),
            heading: "\"Uly Latin Serif\", \"Kaiti SC\", \"STKaiti\", \"Kaiti TC\", \"Songti SC\", serif".into(),
            mono: MONO.into(),
        },
        // PingFang SC carries its own harmonized Latin/sans companion; keep it
        // sans-serif end to end rather than mixing a serif Latin face.
        "pingfang" => FontStacks {
            latin_cjk: "\"PingFang SC\", \"Hiragino Sans GB\", \"Helvetica Neue\", \"Songti SC\", sans-serif".into(),
            traditional: "\"PingFang TC\", \"PingFang SC\", \"Hiragino Sans GB\", \"Helvetica Neue\", sans-serif".into(),
            quote: "\"Uly Latin Serif\", \"Kaiti SC\", \"STKaiti\", \"Kaiti TC\", \"PingFang SC\", sans-serif".into(),
            heading: "\"PingFang SC\", \"Hiragino Sans GB\", \"Helvetica Neue\", sans-serif".into(),
            mono: MONO.into(),
        },
        // Default: Songti SC (system Chinese serif) with bundled Source Han Serif as
        // a guaranteed fallback so CJK serif typography never drops to sans-serif.
        _ => FontStacks {
            latin_cjk: "\"Uly Latin Serif\", \"Songti SC\", \"Uly Source Serif\", \"STSong\", \"Songti TC\", \"PingFang SC\", serif".into(),
            traditional: "\"Uly Latin Serif\", \"Songti TC\", \"Songti SC\", \"Uly Source Serif\", \"STSong\", \"PingFang TC\", serif".into(),
            quote: KAI_QUOTE.into(),
            heading: "\"Uly Latin Serif\", \"Songti SC\", \"Uly Source Serif\", \"STSong\", \"Songti TC\", serif".into(),
            mono: MONO.into(),
        },
    }
}

/// Editorial ink palettes, in role order:
/// (background, heading-primary, heading-secondary, text, secondary,
///  rule, rule-strong, selection, surface, shadow).
///
/// Warm's secondary ink is `#746E64` rather than the originally proposed
/// `#777168`: the latter measures 4.40:1 on `#F7F4EC` and fails WCAG AA for
/// normal text, while `#746E64` measures 4.60:1 with the same warm-gray hue.
/// Every reading role (heading, body, secondary) is >= 4.5:1 on its paper.
fn theme_palette(id: ThemeId) -> [&'static str; 10] {
    match id {
        ThemeId::Warm => [
            "#F7F4EC", "#292720", "#37342E", "#403D36", "#746E64", "#D9D2C2", "#A79C88", "#DDD0B6",
            "#E2DBCB", "#2A251B",
        ],
        ThemeId::Dark => [
            "#24231F", "#E9E0D0", "#D5C9B6", "#C9C2B5", "#91897D", "#3A382F", "#5E5A50", "#3D4237",
            "#181714", "#0B0A08",
        ],
        ThemeId::EyeCare => [
            "#E8E1CF", "#2E2C27", "#39362F", "#423F38", "#625B4E", "#CEC4AF", "#9A8F78", "#D3C5A6",
            "#D8CFBB", "#2A251D",
        ],
        ThemeId::Green => [
            "#CBE3CF", "#223126", "#2D3E31", "#354739", "#4E6353", "#B2CBB7", "#7E9984", "#B9D7BF",
            "#B7D2BC", "#1A291E",
        ],
        ThemeId::White => [
            "#FAF8F2", "#26241F", "#35322C", "#3E3B35", "#6B665D", "#E4DFD3", "#B3AC9E", "#E6E0D3",
            "#E7E2D7", "#2A2721",
        ],
    }
}

/// Code block surface and syntax inks for each reading palette. Every syntax
/// ink is tuned to keep >= 4.5:1 contrast against `background`.
fn code_palette(id: ThemeId) -> CodeColors {
    match id {
        ThemeId::Warm => CodeColors {
            background: "#EFEBE0".into(),
            border: "#D8D1C2".into(),
            text: "#2E2C26".into(),
            comment: "#6B665D".into(),
            keyword: "#B0242B".into(),
            string: "#1E5B83".into(),
            number: "#8A4B08".into(),
            function: "#6B3FA0".into(),
            tag: "#2C6A3F".into(),
            variable: "#7A3E6B".into(),
        },
        ThemeId::Dark => CodeColors {
            background: "#2C2B26".into(),
            border: "#3F3D35".into(),
            text: "#D7D0C3".into(),
            comment: "#9C9589".into(),
            keyword: "#F0807A".into(),
            string: "#8FC7EA".into(),
            number: "#E5B567".into(),
            function: "#C9A0F0".into(),
            tag: "#8CCF98".into(),
            variable: "#D7A0C4".into(),
        },
        ThemeId::EyeCare => CodeColors {
            background: "#DED6C2".into(),
            border: "#C9BFA8".into(),
            text: "#2E2C27".into(),
            comment: "#625B4E".into(),
            keyword: "#A3262D".into(),
            string: "#1B557A".into(),
            number: "#7E4305".into(),
            function: "#633995".into(),
            tag: "#285F38".into(),
            variable: "#6D365C".into(),
        },
        ThemeId::Green => CodeColors {
            background: "#BEDCC4".into(),
            border: "#A5C2AA".into(),
            text: "#223126".into(),
            comment: "#3E5344".into(),
            keyword: "#8F1F26".into(),
            string: "#174D6E".into(),
            number: "#703A00".into(),
            function: "#56308A".into(),
            tag: "#235733".into(),
            variable: "#613052".into(),
        },
        ThemeId::White => CodeColors {
            background: "#F1EEE5".into(),
            border: "#DDD8CB".into(),
            text: "#2E2C26".into(),
            comment: "#6B665D".into(),
            keyword: "#B0242B".into(),
            string: "#1E5B83".into(),
            number: "#8A4B08".into(),
            function: "#6B3FA0".into(),
            tag: "#2C6A3F".into(),
            variable: "#7A3E6B".into(),
        },
    }
}

impl ReadingTheme {
    pub fn from_settings(settings: &ReaderSettings) -> Self {
        let s = settings.clone().normalized();
        let [
            background,
            heading_primary,
            heading_secondary,
            text,
            secondary,
            rule,
            rule_strong,
            selection,
            surface,
            shadow,
        ] = theme_palette(s.background);
        Self {
            id: s.background,
            colors: ThemeColors {
                background: background.into(),
                surface: surface.into(),
                shadow: shadow.into(),
                heading_primary: heading_primary.into(),
                heading_secondary: heading_secondary.into(),
                text: text.into(),
                secondary: secondary.into(),
                rule: rule.into(),
                rule_strong: rule_strong.into(),
                selection: selection.into(),
            },
            code: code_palette(s.background),
            typography: TypographySpec {
                font_size_px: s.font_size_px,
                line_height: s.line_height,
                paragraph_gap_em: s.paragraph_gap_em,
                paragraph_indent_em: 2.0,
                letter_spacing_em: s.letter_spacing_em,
                max_measure_em: 34.0,
                font_stacks: font_stacks_for(&s.font),
            },
            page: PageSpec::default(),
            media_plate: match s.background {
                ThemeId::Dark => "#EDE6D8".into(),
                _ => background.into(),
            },
        }
    }

    /// Return this theme with a different page proportion preset (A5 default,
    /// B5 for larger reading layouts). Future/custom themes can also adjust
    /// `theme.page.aspect_ratio` directly.
    pub fn with_page_format(mut self, format: PageFormat) -> Self {
        self.page = PageSpec::for_format(format);
        self
    }
}

pub fn clamp_font_size(size_px: f32) -> f32 {
    let v = if size_px.is_finite() { size_px } else { 20.0 };
    v.clamp(15.0, 32.0)
}

// ---------------------------------------------------------------------------
// Format-independent publication source
// ---------------------------------------------------------------------------

/// User-selectable cleanup actions for "Save As EPUB 3".
///
/// The source document is never modified: these options only affect the newly
/// written archive. Safety-critical sanitization (removing scripts, event
/// handlers, executable URLs and unsafe CSS constructs) is always applied;
/// the options choose how much additional legacy/formatting content to keep.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct EpubCleanOptions {
    /// Remove `style` attributes, `<style>` blocks and inline CSS.
    pub strip_inline_styles: bool,
    /// Remove deprecated presentational attributes/elements (align, bgcolor, ...).
    pub strip_legacy_markup: bool,
    /// Remove embedded media / interactive elements entirely. When false their
    /// fallback children are preserved instead of dropping the whole subtree.
    pub strip_embedded_media: bool,
    /// Strict CSS cleanup. When false advanced CSS features (vendor prefixes,
    /// `@keyframes`, `@page`, `local()` font fallbacks, `!important`) are kept
    /// while unsafe constructs are still removed.
    pub sanitize_css: bool,
    /// Add `alt=""` to images that have no alt attribute.
    pub fill_missing_alt: bool,
    /// Remove external `http(s)`/`mailto` hyperlinks (link text is kept).
    pub strip_remote_links: bool,
    /// Also emit a legacy NCX table of contents for older reading systems.
    pub include_ncx: bool,
    /// Convert legacy raster math formulas (bitmap `<img>` with LaTeX `alt`)
    /// into MathML. Formulas that cannot be parsed safely keep their image.
    pub convert_legacy_math: bool,
}

impl Default for EpubCleanOptions {
    fn default() -> Self {
        Self {
            strip_inline_styles: true,
            strip_legacy_markup: true,
            strip_embedded_media: true,
            sanitize_css: true,
            fill_missing_alt: true,
            strip_remote_links: false,
            include_ncx: false,
            convert_legacy_math: true,
        }
    }
}

impl EpubCleanOptions {
    /// Minimal repair: keep formatting, legacy markup and fallback content.
    pub fn minimal() -> Self {
        Self {
            strip_inline_styles: false,
            strip_legacy_markup: false,
            strip_embedded_media: false,
            sanitize_css: false,
            fill_missing_alt: false,
            strip_remote_links: false,
            include_ncx: true,
            convert_legacy_math: false,
        }
    }

    /// Recommended cleanup (same as `Default`).
    pub fn standard() -> Self {
        Self::default()
    }

    /// Strict cleanup for distribution: drop external links as well.
    pub fn strict() -> Self {
        Self {
            strip_remote_links: true,
            ..Self::default()
        }
    }

    /// Resolve a named preset (`minimal` / `standard` / `strict`).
    pub fn from_preset(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "minimal" | "preserve" | "keep" => Some(Self::minimal()),
            "standard" | "default" => Some(Self::standard()),
            "strict" => Some(Self::strict()),
            _ => None,
        }
    }
}

pub trait PublicationSource: Send {
    fn info(&self) -> &PublicationInfo;
    fn section_count(&self) -> usize;
    fn reading_start(&self) -> SectionId;

    /// Resolve a reference found in a document/stylesheet whose path is `base`.
    fn resolve_reference(&mut self, base: &ResourceBase, href: &str) -> ResolveOutcome;

    /// Resolve a hyperlink to an internal section target (or classify as external/missing).
    fn resolve_link(&mut self, base: &ResourceBase, href: &str) -> LinkOutcome;

    fn load_section_raw(&mut self, id: SectionId, limits: &Limits) -> Result<RawSection, FormatError>;

    fn resource_media_type(&self, id: ResourceId) -> Option<String>;

    fn resource_ref(&self, id: ResourceId) -> Option<ResourceRef>;

    /// Read at most `cap` bytes from the start (image header probes); when
    /// `complete` is true, read the whole resource and fail if it exceeds `cap`.
    fn read_resource_prefix(&mut self, res: &ResourceRef, cap: usize, complete: bool) -> Result<Vec<u8>, FormatError>;

    /// Read a complete resource with the kind's cap enforced (actual bytes checked).
    fn read_resource(&mut self, res: &ResourceRef, limits: &Limits) -> Result<Vec<u8>, FormatError>;

    /// Read a resource sized for a target display width in device pixels.
    /// Formats that render on demand (PDF) honor the target; all others fall
    /// back to the original resource bytes.
    fn read_resource_at(
        &mut self,
        res: &ResourceRef,
        limits: &Limits,
        target: Option<ResourceTarget>,
    ) -> Result<Vec<u8>, FormatError> {
        let _ = target;
        self.read_resource(res, limits)
    }

    /// Optional plain-text extraction for formats whose visual pages are not
    /// naturally textual (e.g. PDF). Returning `Ok(None)` keeps the generic
    /// HTML normalization + `html_to_text` path used by EPUB/Markdown.
    fn extract_text(&mut self, _id: SectionId) -> Result<Option<String>, FormatError> {
        Ok(None)
    }

    /// Optional format-specific diagnostics (page geometry, outline integrity,
    /// metadata origin). Returning `Ok(None)` lets the host fall back to checks
    /// that only need the generic source API.
    fn diagnostics(&mut self, _limits: &Limits) -> Result<Option<SourceDiagnostics>, FormatError> {
        Ok(None)
    }

    /// Build a cleaned, self-contained EPUB 3 archive for this publication.
    /// Formats other than EPUB return `NotImplemented`. The returned bytes are
    /// the complete `.epub` file; callers decide where to save them.
    fn save_epub3(&mut self, _limits: &Limits) -> Result<Vec<u8>, FormatError> {
        Err(FormatError::NotImplemented(
            "EPUB3 save is only supported for EPUB and TXT books".into(),
        ))
    }

    /// Stream a cleaned EPUB 3 archive directly to `path`. Formats with a
    /// streaming writer override this to avoid holding the whole archive in
    /// memory; the default keeps compatibility for byte-oriented sources.
    fn save_epub3_to_file(
        &mut self,
        path: &std::path::Path,
        limits: &Limits,
    ) -> Result<(), FormatError> {
        let bytes = self.save_epub3(limits)?;
        write_atomic_file(path, &bytes)
    }

    /// Build a cleaned EPUB 3 archive using explicit cleanup options.
    /// Formats that don't support options fall back to `save_epub3`.
    fn save_epub3_with_options(
        &mut self,
        limits: &Limits,
        _options: &EpubCleanOptions,
    ) -> Result<Vec<u8>, FormatError> {
        self.save_epub3(limits)
    }

    /// Stream a cleaned EPUB 3 archive to `path` using explicit cleanup options.
    fn save_epub3_to_file_with_options(
        &mut self,
        path: &std::path::Path,
        limits: &Limits,
        _options: &EpubCleanOptions,
    ) -> Result<(), FormatError> {
        self.save_epub3_to_file(path, limits)
    }

    /// Available TOC detection rules (TXT only; empty for other formats).
    fn toc_rules(&self) -> Vec<TocRuleInfo> {
        Vec::new()
    }

    /// Compute a TOC plan without mutating the source.
    fn preview_toc(
        &mut self,
        _options: &TocOptions,
        _limits: &Limits,
    ) -> Result<TocGeneration, FormatError> {
        Err(FormatError::NotImplemented(
            "TOC rules are only supported for TXT books".into(),
        ))
    }

    /// Rebuild sections and TOC for the source using `options`, optionally
    /// returning the new section containing the old `anchor_section` start.
    fn apply_toc(
        &mut self,
        _options: &TocOptions,
        _limits: &Limits,
        _anchor_section: Option<SectionId>,
    ) -> Result<TocApplyResult, FormatError> {
        Err(FormatError::NotImplemented(
            "TOC rules are only supported for TXT books".into(),
        ))
    }
}

/// Write bytes to `path` using a sibling temp file + rename when possible.
/// The fallback to a direct write supports sandboxed hosts whose save-panel
/// grant covers only the selected file.
pub fn write_atomic_file(path: &std::path::Path, bytes: &[u8]) -> Result<(), FormatError> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => std::path::Path::new("."),
    };
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("output.epub");
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = parent.join(format!(".{name}.tmp-{}-{stamp}", std::process::id()));
    if std::fs::write(&tmp, bytes).is_ok() {
        if std::fs::rename(&tmp, path).is_ok() {
            return Ok(());
        }
        let _ = std::fs::remove_file(&tmp);
    }
    std::fs::write(path, bytes).map_err(FormatError::Io)
}

pub fn allowed_xml_escape(s: &str) -> bool {
    s.chars().all(|c| c == '\n' || c == '\r' || c == '\t' || !c.is_control())
}

pub fn is_forbidden_scheme(value: &str) -> bool {
    let v = value.trim();
    if v.is_empty() {
        return false;
    }
    if v.starts_with("//") {
        return true;
    }
    let mut chars = v.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() => {}
        _ => return false,
    }
    for c in chars {
        if c == ':' {
            return true;
        }
        if !(c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.') {
            return false;
        }
    }
    false
}

/// Allowed image MIME types. SVG enters only as an `<img>` resource after
/// content-pipeline validation (no scripts, foreignObject, or external refs);
/// inline SVG DOM is always stripped by the HTML sanitizer.
pub fn image_mime_allowed(mime: &str) -> bool {
    matches!(
        mime,
        "image/png" | "image/jpeg" | "image/jpg" | "image/gif" | "image/webp" | "image/svg+xml"
    )
}

pub fn font_mime_allowed(mime: &str) -> bool {
    matches!(
        mime,
        "font/woff"
            | "font/woff2"
            | "font/ttf"
            | "font/otf"
            | "application/font-woff"
            | "application/font-woff2"
            | "application/x-font-woff"
            | "application/x-font-ttf"
            | "application/x-font-otf"
            | "application/font-sfnt"
            | "application/vnd.ms-opentype"
    )
}

pub fn allowed_tags() -> HashSet<&'static str> {
    [
        "div", "section", "article", "header", "footer", "main", "aside", "nav", "p", "h1", "h2", "h3", "h4",
        "h5", "h6", "blockquote", "pre", "code", "em", "strong", "i", "b", "u", "s", "small", "sub", "sup",
        "span", "br", "hr", "ul", "ol", "li", "dl", "dt", "dd", "figure", "figcaption", "img", "table",
        "thead", "tbody", "tfoot", "tr", "th", "td", "caption", "colgroup", "col", "a", "ruby", "rb", "rt",
        "rtc", "rp", "cite", "q", "abbr", "dfn", "time", "mark", "del", "ins",
        "details", "summary",
        // MathML (presentation subset) for EPUB math content.
        "math", "mrow", "mi", "mn", "mo", "mtext", "mspace", "ms", "mfrac", "msqrt", "mroot",
        "mstyle", "merror", "mpadded", "mphantom", "menclose", "msub", "msup", "msubsup",
        "munder", "mover", "munderover", "mmultiscripts", "mprescripts", "none",
        "mtable", "mtr", "mtd", "mlabeledtr", "mfenced", "semantics", "mglyph", "maction",
    ]
    .into_iter()
    .collect()
}

impl PublicationSource for Box<dyn PublicationSource> {
    fn info(&self) -> &PublicationInfo { (**self).info() }
    fn section_count(&self) -> usize { (**self).section_count() }
    fn reading_start(&self) -> SectionId { (**self).reading_start() }
    fn resolve_reference(&mut self, base: &ResourceBase, href: &str) -> ResolveOutcome {
        (**self).resolve_reference(base, href)
    }
    fn resolve_link(&mut self, base: &ResourceBase, href: &str) -> LinkOutcome {
        (**self).resolve_link(base, href)
    }
    fn load_section_raw(&mut self, id: SectionId, limits: &Limits) -> Result<RawSection, FormatError> {
        (**self).load_section_raw(id, limits)
    }
    fn resource_media_type(&self, id: ResourceId) -> Option<String> {
        (**self).resource_media_type(id)
    }
    fn resource_ref(&self, id: ResourceId) -> Option<ResourceRef> {
        (**self).resource_ref(id)
    }
    fn read_resource_prefix(&mut self, res: &ResourceRef, cap: usize, complete: bool) -> Result<Vec<u8>, FormatError> {
        (**self).read_resource_prefix(res, cap, complete)
    }
    fn read_resource(&mut self, res: &ResourceRef, limits: &Limits) -> Result<Vec<u8>, FormatError> {
        (**self).read_resource(res, limits)
    }
    fn read_resource_at(
        &mut self,
        res: &ResourceRef,
        limits: &Limits,
        target: Option<ResourceTarget>,
    ) -> Result<Vec<u8>, FormatError> {
        (**self).read_resource_at(res, limits, target)
    }
    fn extract_text(&mut self, id: SectionId) -> Result<Option<String>, FormatError> {
        (**self).extract_text(id)
    }
    fn diagnostics(&mut self, limits: &Limits) -> Result<Option<SourceDiagnostics>, FormatError> {
        (**self).diagnostics(limits)
    }
    fn save_epub3(&mut self, limits: &Limits) -> Result<Vec<u8>, FormatError> {
        (**self).save_epub3(limits)
    }
    fn save_epub3_to_file(
        &mut self,
        path: &std::path::Path,
        limits: &Limits,
    ) -> Result<(), FormatError> {
        (**self).save_epub3_to_file(path, limits)
    }
    fn save_epub3_with_options(
        &mut self,
        limits: &Limits,
        options: &EpubCleanOptions,
    ) -> Result<Vec<u8>, FormatError> {
        (**self).save_epub3_with_options(limits, options)
    }
    fn save_epub3_to_file_with_options(
        &mut self,
        path: &std::path::Path,
        limits: &Limits,
        options: &EpubCleanOptions,
    ) -> Result<(), FormatError> {
        (**self).save_epub3_to_file_with_options(path, limits, options)
    }
    fn toc_rules(&self) -> Vec<TocRuleInfo> {
        (**self).toc_rules()
    }
    fn preview_toc(
        &mut self,
        options: &TocOptions,
        limits: &Limits,
    ) -> Result<TocGeneration, FormatError> {
        (**self).preview_toc(options, limits)
    }
    fn apply_toc(
        &mut self,
        options: &TocOptions,
        limits: &Limits,
        anchor_section: Option<SectionId>,
    ) -> Result<TocApplyResult, FormatError> {
        (**self).apply_toc(options, limits, anchor_section)
    }
}

/// Detect `alt` text describing a legacy raster formula/table image. Many
/// EPUB2 math books (notably TeX4ht/Calibre conversions) store formulas as GIFs
/// with a LaTeX-like `alt` (sometimes with plain math syntax and no backslash)
/// or a `{%}`/`{}` placeholder. Shared by the reader's image sizing, the EPUB
/// audit, and the EPUB3 MathML conversion so all three agree on detection.
pub fn is_math_image_alt(alt: &str) -> bool {
    let trimmed = alt.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 512 {
        return false;
    }
    if trimmed == "{%}" || trimmed == "{}" {
        return true;
    }
    if trimmed.contains('\\') {
        return true;
    }
    let mut has_math_operator = false;
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() || ch.is_ascii_whitespace() {
            continue;
        }
        match ch {
            '^' | '_' | '=' | '|' | '+' | '*' | '/' | '<' | '>' => {
                has_math_operator = true;
            }
            '-' | '(' | ')' | '[' | ']' | '{' | '}' | '.' | ',' | ';' | ':' | '\'' | '"'
            | '~' | '%' | '!' | '&' => {}
            // Non-ASCII prose (CJK etc.) means this is an ordinary image
            // description, not a formula.
            _ => return false,
        }
    }
    has_math_operator
}
