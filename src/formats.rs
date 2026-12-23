//! Publication format registry and lazy format-plugin loader.
//!
//! The host keeps only lightweight, format-independent metadata here
//! (extensions, display names, plugin library names). All parsing, decoding and
//! rendering code for a format lives in its own dynamic library and is loaded
//! with `dlopen` only when a book of that format is actually opened. Closing the
//! book calls the plugin's destructor and unloads the library again, so unused
//! formats cost no memory.
//!
//! To add a format:
//! 1. Add a plugin crate under `crates/formats/<name>` implementing
//!    `PublicationSource` and invoking `uly_format_api::export_format!`.
//! 2. Add a variant to `PublicationFormat`, its extension mapping, display
//!    name, plugin slug and extensions below.
//! 3. Add its extensions to `OPENABLE_EXTENSIONS` so file pickers/help text
//!    expose it.

use crate::core::{
    EpubCleanOptions, FormatError, Limits, LinkOutcome, PublicationInfo, PublicationSource, RawSection, ResolveOutcome,
    ResourceBase, ResourceId, ResourceRef, SectionId, SourceDiagnostics, TocApplyResult, TocGeneration,
    TocOptions, TocRuleInfo,
};
use std::ffi::{c_char, c_int, c_void, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use uly_format_api::{
    error_from_json, path_as_bytes, UlyApi, UlyBuf, ABI_VERSION, METHOD_EXTRACT_TEXT, METHOD_INFO,
    METHOD_LOAD_SECTION_RAW, METHOD_READING_START, METHOD_READ_RESOURCE, METHOD_READ_RESOURCE_AT, METHOD_READ_RESOURCE_PREFIX,
    METHOD_APPLY_TOC, METHOD_PREVIEW_TOC, METHOD_RESOLVE_LINK, METHOD_RESOLVE_REFERENCE,
    METHOD_RESOURCE_MEDIA_TYPE, METHOD_RESOURCE_REF, METHOD_SAVE_EPUB3,
    METHOD_SAVE_EPUB3_TO_FILE, METHOD_SECTION_COUNT,
    METHOD_TOC_RULES, METHOD_DIAGNOSTICS, SectionMeta,
};

/// Extensions users can currently open.
pub const OPENABLE_EXTENSIONS: &[&str] = &[
    "epub", "md", "markdown", "mdown", "mkd", "mkdn", "txt", "text", "pdf", "mobi", "prc",
    "azw", "azw3", "docx", "doc", "wps", "wpsx", "wpt", "wptx",
];

/// Extensions recognized but intentionally not implemented yet. Kept as a
/// public registry hook; currently every recognized format is supported.
pub const RESERVED_EXTENSIONS: &[&str] = &[];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PublicationFormat {
    Epub,
    Markdown,
    /// Plain UTF-8 text, rendered as reflowable paragraphs.
    Txt,
    /// PDF documents rendered page-by-page through the macOS PDF engine.
    Pdf,
    /// DRM-free PalmDOC / MOBI6 books (reflowable HTML text records).
    Mobi,
    /// DRM-free KF8/AZW3 books (reflowable KF8 HTML/CSS flows).
    Azw3,
    /// Microsoft Word documents (.docx OOXML; legacy .doc detected with guidance).
    Doc,
    /// WPS Office documents (.wps/.wpsx/.wpt; OOXML payloads are decoded,
    /// legacy binary/private containers get conversion guidance).
    Wps,
}

impl PublicationFormat {
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?;
        Self::from_extension(ext)
    }

    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.trim_start_matches('.').to_ascii_lowercase().as_str() {
            "epub" => Some(Self::Epub),
            "md" | "markdown" | "mdown" | "mkd" | "mkdn" => Some(Self::Markdown),
            "txt" | "text" => Some(Self::Txt),
            "pdf" => Some(Self::Pdf),
            "mobi" | "prc" | "azw" => Some(Self::Mobi),
            "azw3" => Some(Self::Azw3),
            "docx" | "doc" => Some(Self::Doc),
            "wps" | "wpsx" | "wpt" | "wptx" => Some(Self::Wps),
            _ => None,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Epub => "EPUB",
            Self::Markdown => "Markdown",
            Self::Txt => "Text",
            Self::Pdf => "PDF",
            Self::Mobi => "MOBI",
            Self::Azw3 => "AZW3",
            Self::Doc => "Word",
            Self::Wps => "WPS",
        }
    }

    pub fn is_supported(self) -> bool {
        true
    }

    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Epub => &["epub"],
            Self::Markdown => &["md", "markdown", "mdown", "mkd", "mkdn"],
            Self::Txt => &["txt", "text"],
            Self::Pdf => &["pdf"],
            Self::Mobi => &["mobi", "prc", "azw"],
            Self::Azw3 => &["azw3"],
            Self::Doc => &["docx", "doc"],
            Self::Wps => &["wps", "wpsx", "wpt", "wptx"],
        }
    }

    /// Plugin library stem for this format (resolved to the platform DLL name).
    fn plugin_slug(self) -> &'static str {
        match self {
            Self::Epub => "epub",
            Self::Markdown => "markdown",
            Self::Txt => "txt",
            Self::Pdf => "pdf",
            Self::Mobi => "mobi",
            Self::Azw3 => "azw3",
            Self::Doc => "doc",
            Self::Wps => "wps",
        }
    }
}

/// Detect the format and construct the corresponding publication source.
///
/// Only the matching format's dynamic library is loaded. Dropping the returned
/// source destroys the plugin handle and unloads its library.
pub fn open_publication(
    path: &Path,
    limits: &Limits,
) -> Result<Box<dyn PublicationSource>, FormatError> {
    let format = PublicationFormat::from_path(path).ok_or(FormatError::UnsupportedFormat)?;
    if !format.is_supported() {
        return Err(FormatError::UnsupportedFormat);
    }
    Ok(Box::new(DynamicSource::open(format, path, limits)?))
}

// ---------------------------------------------------------------------------
// Dynamic loading (raw POSIX dlopen / dlsym / dlclose)
// ---------------------------------------------------------------------------

#[cfg(not(unix))]
compile_error!("format plugins currently require dlopen (macOS/Unix)");

extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
    fn dlerror() -> *const c_char;
}

// RTLD_NOW | RTLD_LOCAL on macOS/Unix.
const DLOPEN_FLAGS: c_int = 0x2 | 0x4;

fn dlerror_string() -> String {
    unsafe {
        let ptr = dlerror();
        if ptr.is_null() {
            "unknown dynamic loader error".into()
        } else {
            std::ffi::CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    }
}

struct Dylib {
    handle: *mut c_void,
}

impl Drop for Dylib {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                let _ = dlclose(self.handle);
            }
            self.handle = std::ptr::null_mut();
        }
    }
}

impl Dylib {
    fn open(path: &Path) -> Result<Self, String> {
        let c_path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| "plugin path contains NUL byte".to_string())?;
        unsafe {
            // Clear any stale loader error before calling dlopen.
            let _ = dlerror();
            let handle = dlopen(c_path.as_ptr(), DLOPEN_FLAGS);
            if handle.is_null() {
                return Err(dlerror_string());
            }
            Ok(Self { handle })
        }
    }

    fn symbol(&self, name: &str) -> Result<*mut c_void, String> {
        let c_name = CString::new(name).map_err(|_| "symbol name contains NUL byte".to_string())?;
        unsafe {
            let _ = dlerror();
            let ptr = dlsym(self.handle, c_name.as_ptr());
            if ptr.is_null() {
                return Err(dlerror_string());
            }
            Ok(ptr)
        }
    }
}

fn plugin_library_name(format: PublicationFormat) -> String {
    format!(
        "{}uly_format_{}{}",
        std::env::consts::DLL_PREFIX,
        format.plugin_slug(),
        std::env::consts::DLL_SUFFIX
    )
}

fn plugin_candidate_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let push_dir = |dir: PathBuf, out: &mut Vec<PathBuf>| {
        if !out.iter().any(|d| d == &dir) {
            out.push(dir);
        }
    };

    if let Some(dir) = std::env::var_os("ULYREADER_FORMAT_DIR") {
        if !dir.is_empty() {
            push_dir(PathBuf::from(dir), &mut dirs);
        }
    }

    let add_exe_relative = |exe: &Path, dirs: &mut Vec<PathBuf>| {
        if let Some(exe_dir) = exe.parent() {
            push_dir(exe_dir.join("plugins"), dirs);
            push_dir(exe_dir.to_path_buf(), dirs);
            push_dir(exe_dir.join("../Frameworks"), dirs);
            push_dir(exe_dir.join("../Resources"), dirs);
            push_dir(exe_dir.join(".."), dirs);
        }
    };

    if let Ok(exe) = std::env::current_exe() {
        add_exe_relative(&exe, &mut dirs);
        if let Ok(canonical) = exe.canonicalize() {
            add_exe_relative(&canonical, &mut dirs);
        }
    }

    // Development / test fallback where the plugin dylibs sit in the Cargo
    // target directory alongside the host binary.
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    push_dir(manifest_dir.join("target/debug"), &mut dirs);
    push_dir(manifest_dir.join("target/release"), &mut dirs);
    dirs
}

fn load_plugin(format: PublicationFormat) -> Result<(Dylib, UlyApi), FormatError> {
    let name = plugin_library_name(format);
    let mut errors: Vec<String> = Vec::new();
    for dir in plugin_candidate_dirs() {
        let candidate = dir.join(&name);
        if !candidate.is_file() {
            continue;
        }
        let dylib = match Dylib::open(&candidate) {
            Ok(dylib) => dylib,
            Err(err) => {
                errors.push(format!("{}: {err}", candidate.display()));
                continue;
            }
        };
        let entry_ptr = match dylib.symbol("uly_format_entry_v1") {
            Ok(ptr) => ptr,
            Err(err) => {
                errors.push(format!("{}: {err}", candidate.display()));
                continue;
            }
        };
        let entry: unsafe extern "C" fn() -> *const UlyApi = unsafe { std::mem::transmute(entry_ptr) };
        let api_ptr = unsafe { entry() };
        if api_ptr.is_null() {
            errors.push(format!("{}: entry returned null API", candidate.display()));
            continue;
        }
        let api = unsafe { *api_ptr };
        if api.abi_version != ABI_VERSION {
            errors.push(format!(
                "{}: ABI version {} does not match host version {}",
                candidate.display(),
                api.abi_version,
                ABI_VERSION
            ));
            continue;
        }
        return Ok((dylib, api));
    }

    let detail = if errors.is_empty() {
        let searched: Vec<String> = plugin_candidate_dirs()
            .iter()
            .map(|d| d.display().to_string())
            .collect();
        format!("format plugin `{name}` not found (searched: {})", searched.join(", "))
    } else {
        format!("failed to load format plugin `{name}`: {}", errors.join("; "))
    };
    Err(FormatError::InvalidDocument(detail))
}

// ---------------------------------------------------------------------------
// PublicationSource bridge backed by a plugin handle
// ---------------------------------------------------------------------------

struct DynamicSource {
    _dylib: Dylib,
    api: UlyApi,
    handle: *mut c_void,
    info: PublicationInfo,
}

// All host access to a book source is serialized on the reader worker thread;
// the raw plugin handle is only ever used there.
unsafe impl Send for DynamicSource {}

impl Drop for DynamicSource {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                (self.api.close)(self.handle);
            }
            self.handle = std::ptr::null_mut();
        }
        // `_dylib` drops next, calling dlclose after the plugin handle is gone.
    }
}

impl DynamicSource {
    fn open(format: PublicationFormat, path: &Path, limits: &Limits) -> Result<Self, FormatError> {
        let (dylib, api) = load_plugin(format)?;

        let limits_json = serde_json::to_vec(limits)
            .map_err(|e| FormatError::InvalidDocument(format!("failed to serialize limits: {e}")))?;
        let path_bytes = path_as_bytes(path);
        let mut handle: *mut c_void = std::ptr::null_mut();
        let mut err_buf = UlyBuf::empty();
        let status = unsafe {
            (api.open)(
                path_bytes.as_ptr(),
                path_bytes.len(),
                limits_json.as_ptr(),
                limits_json.len(),
                &mut handle,
                &mut err_buf,
            )
        };
        let err_bytes = unsafe { copy_and_free(&api, err_buf) };
        if status != 0 {
            return Err(error_from_json(&err_bytes));
        }
        if handle.is_null() {
            return Err(FormatError::InvalidDocument(
                "format plugin returned a null handle".into(),
            ));
        }

        let mut source = Self {
            _dylib: dylib,
            api,
            handle,
            info: PublicationInfo {
                title: String::new(),
                authors: Vec::new(),
                language: None,
                identifier: None,
                toc: Vec::new(),
            },
        };
        let (json, _) = source.call_plugin(METHOD_INFO, &[])?;
        source.info = serde_json::from_slice(&json)
            .map_err(|e| FormatError::InvalidDocument(format!("invalid publication info from plugin: {e}")))?;
        Ok(source)
    }

    /// Invoke the plugin's generic call entry point and copy/free result buffers.
    fn call_plugin(&self, method: u32, args: &[u8]) -> Result<(Vec<u8>, Vec<u8>), FormatError> {
        let mut out_json = UlyBuf::empty();
        let mut out_blob = UlyBuf::empty();
        let mut out_err = UlyBuf::empty();
        let status = unsafe {
            (self.api.call)(
                self.handle,
                method,
                args.as_ptr(),
                args.len(),
                &mut out_json,
                &mut out_blob,
                &mut out_err,
            )
        };
        let json = unsafe { copy_and_free(&self.api, out_json) };
        let blob = unsafe { copy_and_free(&self.api, out_blob) };
        let err = unsafe { copy_and_free(&self.api, out_err) };
        if status != 0 {
            if !err.is_empty() {
                return Err(error_from_json(&err));
            }
            return Err(FormatError::InvalidDocument(format!(
                "format plugin call {method} failed"
            )));
        }
        Ok((json, blob))
    }

    fn call_json<T: serde::de::DeserializeOwned>(
        &self,
        method: u32,
        args: &serde_json::Value,
    ) -> Result<T, FormatError> {
        let args = serde_json::to_vec(args)
            .map_err(|e| FormatError::InvalidDocument(format!("failed to serialize plugin args: {e}")))?;
        let (json, _) = self.call_plugin(method, &args)?;
        serde_json::from_slice(&json)
            .map_err(|e| FormatError::InvalidDocument(format!("invalid plugin response: {e}")))
    }
}

/// Copy a plugin-owned buffer into a Vec, then ask the plugin to free it.
unsafe fn copy_and_free(api: &UlyApi, buf: UlyBuf) -> Vec<u8> {
    let data = unsafe { buf.as_slice().to_vec() };
    unsafe {
        (api.free_buf)(buf);
    }
    data
}

impl PublicationSource for DynamicSource {
    fn info(&self) -> &PublicationInfo {
        &self.info
    }

    fn section_count(&self) -> usize {
        self.call_json::<usize>(METHOD_SECTION_COUNT, &serde_json::json!({}))
            .unwrap_or(0)
    }

    fn reading_start(&self) -> SectionId {
        self.call_json::<SectionId>(METHOD_READING_START, &serde_json::json!({}))
            .unwrap_or(SectionId(0))
    }

    fn resolve_reference(&mut self, base: &ResourceBase, href: &str) -> ResolveOutcome {
        match self.call_json::<ResolveOutcome>(
            METHOD_RESOLVE_REFERENCE,
            &serde_json::json!({ "base": base, "href": href }),
        ) {
            Ok(outcome) => outcome,
            Err(_) => ResolveOutcome::Missing,
        }
    }

    fn resolve_link(&mut self, base: &ResourceBase, href: &str) -> LinkOutcome {
        match self.call_json::<LinkOutcome>(
            METHOD_RESOLVE_LINK,
            &serde_json::json!({ "base": base, "href": href }),
        ) {
            Ok(outcome) => outcome,
            Err(_) => LinkOutcome::Missing,
        }
    }

    fn load_section_raw(&mut self, id: SectionId, limits: &Limits) -> Result<RawSection, FormatError> {
        let args = serde_json::to_vec(&serde_json::json!({ "id": id, "limits": limits }))
            .map_err(|e| FormatError::InvalidDocument(format!("failed to serialize plugin args: {e}")))?;
        let (json, blob) = self.call_plugin(METHOD_LOAD_SECTION_RAW, &args)?;
        let meta: SectionMeta = serde_json::from_slice(&json)
            .map_err(|e| FormatError::InvalidDocument(format!("invalid section metadata from plugin: {e}")))?;
        Ok(RawSection {
            section: meta.section,
            base: meta.base,
            media_type: meta.media_type,
            bytes: blob,
            language: meta.language,
        })
    }

    fn resource_media_type(&self, id: ResourceId) -> Option<String> {
        self.call_json::<Option<String>>(METHOD_RESOURCE_MEDIA_TYPE, &serde_json::json!({ "id": id }))
            .unwrap_or(None)
    }

    fn resource_ref(&self, id: ResourceId) -> Option<ResourceRef> {
        self.call_json::<Option<ResourceRef>>(METHOD_RESOURCE_REF, &serde_json::json!({ "id": id }))
            .unwrap_or(None)
    }

    fn read_resource_prefix(
        &mut self,
        res: &ResourceRef,
        cap: usize,
        complete: bool,
    ) -> Result<Vec<u8>, FormatError> {
        let args = serde_json::to_vec(
            &serde_json::json!({ "res": res, "cap": cap, "complete": complete }),
        )
        .map_err(|e| FormatError::InvalidDocument(format!("failed to serialize plugin args: {e}")))?;
        let (_, blob) = self.call_plugin(METHOD_READ_RESOURCE_PREFIX, &args)?;
        Ok(blob)
    }

    fn read_resource(&mut self, res: &ResourceRef, limits: &Limits) -> Result<Vec<u8>, FormatError> {
        let args = serde_json::to_vec(&serde_json::json!({ "res": res, "limits": limits }))
            .map_err(|e| FormatError::InvalidDocument(format!("failed to serialize plugin args: {e}")))?;
        let (_, blob) = self.call_plugin(METHOD_READ_RESOURCE, &args)?;
        Ok(blob)
    }

    fn read_resource_at(
        &mut self,
        res: &ResourceRef,
        limits: &Limits,
        target: Option<uly_core::ResourceTarget>,
    ) -> Result<Vec<u8>, FormatError> {
        let args = serde_json::to_vec(
            &serde_json::json!({ "res": res, "limits": limits, "target": target }),
        )
        .map_err(|e| FormatError::InvalidDocument(format!("failed to serialize plugin args: {e}")))?;
        match self.call_plugin(METHOD_READ_RESOURCE_AT, &args) {
            Ok((_, blob)) => Ok(blob),
            Err(FormatError::InvalidDocument(msg)) if msg.contains("unknown plugin method") => {
                self.read_resource(res, limits)
            }
            Err(FormatError::NotImplemented(_)) => self.read_resource(res, limits),
            Err(e) => Err(e),
        }
    }

    fn extract_text(&mut self, id: SectionId) -> Result<Option<String>, FormatError> {
        let args = serde_json::to_vec(&serde_json::json!({ "id": id }))
            .map_err(|e| FormatError::InvalidDocument(format!("failed to serialize plugin args: {e}")))?;
        let (json, blob) = self.call_plugin(METHOD_EXTRACT_TEXT, &args)?;
        let present: bool = serde_json::from_slice(&json)
            .map_err(|e| FormatError::InvalidDocument(format!("invalid extract_text response: {e}")))?;
        if !present {
            return Ok(None);
        }
        let text = String::from_utf8(blob)
            .map_err(|_| FormatError::InvalidDocument("plugin returned non-UTF-8 text".into()))?;
        Ok(Some(text))
    }

    fn diagnostics(&mut self, limits: &Limits) -> Result<Option<SourceDiagnostics>, FormatError> {
        let args = serde_json::to_vec(&serde_json::json!({ "limits": limits }))
            .map_err(|e| FormatError::InvalidDocument(format!("failed to serialize plugin args: {e}")))?;
        match self.call_plugin(METHOD_DIAGNOSTICS, &args) {
            // Plugins that have no extra diagnostics return `null` for the
            // optional response. Treat that as "no diagnostics", not as a
            // malformed response.
            Ok((json, _)) => serde_json::from_slice::<Option<SourceDiagnostics>>(&json)
                .map_err(|e| FormatError::InvalidDocument(format!("invalid diagnostics response: {e}"))),
            Err(FormatError::InvalidDocument(msg)) if msg.contains("unknown plugin method") => Ok(None),
            Err(FormatError::NotImplemented(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn save_epub3(&mut self, limits: &Limits) -> Result<Vec<u8>, FormatError> {
        self.save_epub3_with_options(limits, &EpubCleanOptions::default())
    }

    fn save_epub3_with_options(
        &mut self,
        limits: &Limits,
        options: &EpubCleanOptions,
    ) -> Result<Vec<u8>, FormatError> {
        let args = serde_json::to_vec(&serde_json::json!({ "limits": limits, "options": options }))
            .map_err(|e| FormatError::InvalidDocument(format!("failed to serialize plugin args: {e}")))?;
        let (_, blob) = self.call_plugin(METHOD_SAVE_EPUB3, &args)?;
        Ok(blob)
    }

    fn save_epub3_to_file(
        &mut self,
        path: &Path,
        limits: &Limits,
    ) -> Result<(), FormatError> {
        self.save_epub3_to_file_with_options(path, limits, &EpubCleanOptions::default())
    }

    fn save_epub3_to_file_with_options(
        &mut self,
        path: &Path,
        limits: &Limits,
        options: &EpubCleanOptions,
    ) -> Result<(), FormatError> {
        let args = serde_json::to_vec(&serde_json::json!({
            "path": uly_format_api::path_as_bytes(path),
            "limits": limits,
            "options": options,
        }))
        .map_err(|e| FormatError::InvalidDocument(format!("failed to serialize plugin args: {e}")))?;
        let _ = self.call_plugin(METHOD_SAVE_EPUB3_TO_FILE, &args)?;
        Ok(())
    }

    fn toc_rules(&self) -> Vec<TocRuleInfo> {
        self.call_json::<Vec<TocRuleInfo>>(METHOD_TOC_RULES, &serde_json::json!({}))
            .unwrap_or_default()
    }

    fn preview_toc(
        &mut self,
        options: &TocOptions,
        limits: &Limits,
    ) -> Result<TocGeneration, FormatError> {
        let args = serde_json::to_vec(
            &serde_json::json!({ "options": options, "limits": limits }),
        )
        .map_err(|e| FormatError::InvalidDocument(format!("failed to serialize plugin args: {e}")))?;
        let (json, _) = self.call_plugin(METHOD_PREVIEW_TOC, &args)?;
        serde_json::from_slice(&json)
            .map_err(|e| FormatError::InvalidDocument(format!("invalid preview_toc response: {e}")))
    }

    fn apply_toc(
        &mut self,
        options: &TocOptions,
        limits: &Limits,
        anchor_section: Option<SectionId>,
    ) -> Result<TocApplyResult, FormatError> {
        let args = serde_json::to_vec(&serde_json::json!({
            "options": options,
            "limits": limits,
            "anchor_section": anchor_section,
        }))
        .map_err(|e| FormatError::InvalidDocument(format!("failed to serialize plugin args: {e}")))?;
        let (json, _) = self.call_plugin(METHOD_APPLY_TOC, &args)?;
        serde_json::from_slice(&json)
            .map_err(|e| FormatError::InvalidDocument(format!("invalid apply_toc response: {e}")))
    }
}
