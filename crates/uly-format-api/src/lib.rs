//! Stable C ABI shared by the host and lazily loaded format plugins.
//!
//! Each format plugin is a `cdylib` exporting `uly_format_entry_v1`, which
//! returns a pointer to a [`UlyApi`] function table. All calls use JSON for
//! structured requests/responses and raw buffers for section/resource bytes, so
//! the host never links any format-specific code.

use serde::{Deserialize, Serialize};
use std::ffi::c_void;
use uly_core::{
    EpubCleanOptions, FormatError, Limits, LinkOutcome, PublicationSource, RawSection,
    ResolveOutcome, ResourceBase, ResourceId, ResourceRef, ResourceTarget, SectionId, TocOptions,
};

pub const ABI_VERSION: u32 = 1;

pub const METHOD_INFO: u32 = 0;
pub const METHOD_SECTION_COUNT: u32 = 1;
pub const METHOD_READING_START: u32 = 2;
pub const METHOD_RESOLVE_REFERENCE: u32 = 3;
pub const METHOD_RESOLVE_LINK: u32 = 4;
pub const METHOD_LOAD_SECTION_RAW: u32 = 5;
pub const METHOD_RESOURCE_MEDIA_TYPE: u32 = 6;
pub const METHOD_RESOURCE_REF: u32 = 7;
pub const METHOD_READ_RESOURCE_PREFIX: u32 = 8;
pub const METHOD_READ_RESOURCE: u32 = 9;
pub const METHOD_EXTRACT_TEXT: u32 = 10;
pub const METHOD_SAVE_EPUB3: u32 = 11;
pub const METHOD_TOC_RULES: u32 = 12;
pub const METHOD_PREVIEW_TOC: u32 = 13;
pub const METHOD_APPLY_TOC: u32 = 14;
pub const METHOD_SAVE_EPUB3_TO_FILE: u32 = 15;
pub const METHOD_DIAGNOSTICS: u32 = 16;
pub const METHOD_READ_RESOURCE_AT: u32 = 17;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct UlyBuf {
    pub ptr: *mut u8,
    pub len: usize,
    pub cap: usize,
}

impl UlyBuf {
    pub const fn empty() -> Self {
        Self { ptr: std::ptr::null_mut(), len: 0, cap: 0 }
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0 || self.ptr.is_null()
    }

    /// Copy the buffer into a Vec. Caller remains responsible for `free_buf`.
    pub unsafe fn as_slice(&self) -> &[u8] {
        if self.is_empty() {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
        }
    }
}

pub type UlyOpenFn = unsafe extern "C" fn(
    path: *const u8,
    path_len: usize,
    limits: *const u8,
    limits_len: usize,
    out_handle: *mut *mut c_void,
    out_err: *mut UlyBuf,
) -> i32;

pub type UlyCloseFn = unsafe extern "C" fn(handle: *mut c_void);

pub type UlyCallFn = unsafe extern "C" fn(
    handle: *mut c_void,
    method: u32,
    args: *const u8,
    args_len: usize,
    out_json: *mut UlyBuf,
    out_blob: *mut UlyBuf,
    out_err: *mut UlyBuf,
) -> i32;

pub type UlyFreeBufFn = unsafe extern "C" fn(buf: UlyBuf);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct UlyApi {
    pub abi_version: u32,
    pub _reserved: u32,
    pub open: UlyOpenFn,
    pub close: UlyCloseFn,
    pub call: UlyCallFn,
    pub free_buf: UlyFreeBufFn,
}

// The API table contains only function pointers and constant data.
unsafe impl Send for UlyApi {}
unsafe impl Sync for UlyApi {}

// ---------------------------------------------------------------------------
// Shared DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorDto {
    pub kind: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SectionMeta {
    pub section: SectionId,
    pub base: ResourceBase,
    pub media_type: String,
    pub language: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RefArgs {
    base: ResourceBase,
    href: String,
}

#[derive(Debug, Deserialize)]
struct IdArgs {
    id: u32,
}

#[derive(Debug, Deserialize)]
struct SectionArgs {
    id: SectionId,
    limits: Limits,
}

#[derive(Debug, Deserialize)]
struct LimitsArgs {
    limits: Limits,
}

#[derive(Debug, Deserialize)]
struct SaveFileArgs {
    path: Vec<u8>,
    limits: Limits,
    #[serde(default)]
    options: EpubCleanOptions,
}

#[derive(Debug, Deserialize)]
struct SaveArgs {
    limits: Limits,
    #[serde(default)]
    options: EpubCleanOptions,
}

#[derive(Debug, Deserialize)]
struct PreviewTocArgs {
    options: TocOptions,
    limits: Limits,
}

#[derive(Debug, Deserialize)]
struct ApplyTocArgs {
    options: TocOptions,
    limits: Limits,
    anchor_section: Option<SectionId>,
}

#[derive(Debug, Deserialize)]
struct ResPrefixArgs {
    res: ResourceRef,
    cap: usize,
    complete: bool,
}

#[derive(Debug, Deserialize)]
struct ResReadArgs {
    res: ResourceRef,
    limits: Limits,
}

#[derive(Debug, Deserialize)]
struct ResReadAtArgs {
    res: ResourceRef,
    limits: Limits,
    target: Option<ResourceTarget>,
}

#[derive(Debug)]
pub struct CallOutcome {
    pub json: Vec<u8>,
    pub blob: Vec<u8>,
}

// ---------------------------------------------------------------------------
// Helpers used by the host and the exported macro
// ---------------------------------------------------------------------------

pub fn path_from_bytes(bytes: &[u8]) -> &std::path::Path {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    std::path::Path::new(OsStr::from_bytes(bytes))
}

pub fn path_as_bytes(path: &std::path::Path) -> &[u8] {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes()
}

pub fn leak_buffer(data: Vec<u8>) -> UlyBuf {
    let mut data = std::mem::ManuallyDrop::new(data);
    if data.capacity() == 0 {
        return UlyBuf::empty();
    }
    let ptr = data.as_mut_ptr();
    let len = data.len();
    let cap = data.capacity();
    UlyBuf { ptr, len, cap }
}

pub unsafe fn free_buffer(buf: UlyBuf) {
    if !buf.ptr.is_null() && buf.cap > 0 {
        unsafe {
            let _ = Vec::from_raw_parts(buf.ptr, buf.len, buf.cap);
        }
    }
}

pub fn error_kind(err: &FormatError) -> (&'static str, String) {
    match err {
        FormatError::UnsupportedFormat => ("unsupported_format", "unsupported format".into()),
        FormatError::NotImplemented(msg) => ("not_implemented", msg.clone()),
        FormatError::InvalidArchive(msg) => ("invalid_archive", msg.clone()),
        FormatError::ResourceTooLarge => ("resource_too_large", "resource too large".into()),
        FormatError::Encrypted => ("encrypted", "book is encrypted".into()),
        FormatError::FixedLayout => ("fixed_layout", "fixed-layout books are not supported yet".into()),
        FormatError::InvalidPackage(msg) => ("invalid_package", msg.clone()),
        FormatError::InvalidDocument(msg) => ("invalid_document", msg.clone()),
        FormatError::NotFound => ("not_found", "resource not found".into()),
        FormatError::Io(e) => ("io", e.to_string()),
    }
}

pub fn error_to_json(err: &FormatError) -> Vec<u8> {
    let (kind, message) = error_kind(err);
    let dto = ErrorDto { kind: kind.into(), message };
    serde_json::to_vec(&dto).unwrap_or_else(|_| b"{\"kind\":\"invalid_document\",\"message\":\"error serialization failed\"}".to_vec())
}

pub fn error_from_json(bytes: &[u8]) -> FormatError {
    let dto: ErrorDto = serde_json::from_slice(bytes).unwrap_or_else(|_| ErrorDto {
        kind: "invalid_document".into(),
        message: String::from_utf8_lossy(bytes).into_owned(),
    });
    match dto.kind.as_str() {
        "unsupported_format" => FormatError::UnsupportedFormat,
        "not_implemented" => FormatError::NotImplemented(dto.message),
        "invalid_archive" => FormatError::InvalidArchive(dto.message),
        "resource_too_large" => FormatError::ResourceTooLarge,
        "encrypted" => FormatError::Encrypted,
        "fixed_layout" => FormatError::FixedLayout,
        "invalid_package" => FormatError::InvalidPackage(dto.message),
        "not_found" => FormatError::NotFound,
        "io" => FormatError::Io(std::io::Error::new(std::io::ErrorKind::Other, dto.message)),
        _ => FormatError::InvalidDocument(dto.message),
    }
}

fn to_call_outcome<T: Serialize>(value: &T) -> Result<CallOutcome, FormatError> {
    let json = serde_json::to_vec(value)
        .map_err(|e| FormatError::InvalidDocument(format!("plugin JSON serialization failed: {e}")))?;
    Ok(CallOutcome { json, blob: Vec::new() })
}

fn parse_args<T: for<'de> Deserialize<'de>>(args: &[u8]) -> Result<T, FormatError> {
    serde_json::from_slice(args)
        .map_err(|e| FormatError::InvalidDocument(format!("invalid plugin call arguments: {e}")))
}

/// Dispatch a plugin call against a boxed source. Used by the exported macro.
pub fn dispatch_call<S: PublicationSource>(
    source: &mut S,
    method: u32,
    args: &[u8],
) -> Result<CallOutcome, FormatError> {
    match method {
        METHOD_INFO => to_call_outcome(source.info()),
        METHOD_SECTION_COUNT => to_call_outcome(&source.section_count()),
        METHOD_READING_START => to_call_outcome(&source.reading_start()),
        METHOD_RESOLVE_REFERENCE => {
            let a: RefArgs = parse_args(args)?;
            let out: ResolveOutcome = source.resolve_reference(&a.base, &a.href);
            to_call_outcome(&out)
        }
        METHOD_RESOLVE_LINK => {
            let a: RefArgs = parse_args(args)?;
            let out: LinkOutcome = source.resolve_link(&a.base, &a.href);
            to_call_outcome(&out)
        }
        METHOD_LOAD_SECTION_RAW => {
            let a: SectionArgs = parse_args(args)?;
            let raw: RawSection = source.load_section_raw(a.id, &a.limits)?;
            let meta = SectionMeta {
                section: raw.section,
                base: raw.base,
                media_type: raw.media_type,
                language: raw.language,
            };
            let json = serde_json::to_vec(&meta)
                .map_err(|e| FormatError::InvalidDocument(format!("plugin JSON serialization failed: {e}")))?;
            Ok(CallOutcome { json, blob: raw.bytes })
        }
        METHOD_RESOURCE_MEDIA_TYPE => {
            let a: IdArgs = parse_args(args)?;
            let out: Option<String> = source.resource_media_type(ResourceId(a.id));
            to_call_outcome(&out)
        }
        METHOD_RESOURCE_REF => {
            let a: IdArgs = parse_args(args)?;
            let out: Option<ResourceRef> = source.resource_ref(ResourceId(a.id));
            to_call_outcome(&out)
        }
        METHOD_READ_RESOURCE_PREFIX => {
            let a: ResPrefixArgs = parse_args(args)?;
            let blob = source.read_resource_prefix(&a.res, a.cap, a.complete)?;
            Ok(CallOutcome { json: Vec::new(), blob })
        }
        METHOD_READ_RESOURCE => {
            let a: ResReadArgs = parse_args(args)?;
            let blob = source.read_resource(&a.res, &a.limits)?;
            Ok(CallOutcome { json: Vec::new(), blob })
        }
        METHOD_READ_RESOURCE_AT => {
            let a: ResReadAtArgs = parse_args(args)?;
            let blob = source.read_resource_at(&a.res, &a.limits, a.target)?;
            Ok(CallOutcome { json: Vec::new(), blob })
        }
        METHOD_EXTRACT_TEXT => {
            let a: IdArgs = parse_args(args)?;
            match source.extract_text(SectionId(a.id))? {
                Some(text) => {
                    let json = serde_json::to_vec(&true)
                        .map_err(|e| FormatError::InvalidDocument(e.to_string()))?;
                    Ok(CallOutcome { json, blob: text.into_bytes() })
                }
                None => {
                    let json = serde_json::to_vec(&false)
                        .map_err(|e| FormatError::InvalidDocument(e.to_string()))?;
                    Ok(CallOutcome { json, blob: Vec::new() })
                }
            }
        }
        METHOD_DIAGNOSTICS => {
            let a: LimitsArgs = parse_args(args)?;
            let out = source.diagnostics(&a.limits)?;
            to_call_outcome(&out)
        }
        METHOD_SAVE_EPUB3 => {
            let a: SaveArgs = parse_args(args)?;
            let blob = source.save_epub3_with_options(&a.limits, &a.options)?;
            Ok(CallOutcome { json: Vec::new(), blob })
        }
        METHOD_SAVE_EPUB3_TO_FILE => {
            let a: SaveFileArgs = parse_args(args)?;
            let path = path_from_bytes(&a.path);
            source.save_epub3_to_file_with_options(path, &a.limits, &a.options)?;
            Ok(CallOutcome { json: Vec::new(), blob: Vec::new() })
        }
        METHOD_TOC_RULES => {
            let rules = source.toc_rules();
            to_call_outcome(&rules)
        }
        METHOD_PREVIEW_TOC => {
            let a: PreviewTocArgs = parse_args(args)?;
            let out = source.preview_toc(&a.options, &a.limits)?;
            to_call_outcome(&out)
        }
        METHOD_APPLY_TOC => {
            let a: ApplyTocArgs = parse_args(args)?;
            let out = source.apply_toc(&a.options, &a.limits, a.anchor_section)?;
            to_call_outcome(&out)
        }
        other => Err(FormatError::InvalidDocument(format!("unknown plugin method {other}"))),
    }
}

/// Re-exported dependencies for the plugin export macro.
pub mod __private {
    pub use serde_json;
    pub use uly_core;
}

#[doc(hidden)]
pub fn __uly_open_impl<S: PublicationSource + PublicationSourcePlugin + 'static>(
    path: *const u8,
    path_len: usize,
    limits: *const u8,
    limits_len: usize,
    out_handle: *mut *mut c_void,
    out_err: *mut UlyBuf,
) -> i32 {
    unsafe {
        if !out_handle.is_null() {
            *out_handle = std::ptr::null_mut();
        }
        if !out_err.is_null() {
            *out_err = UlyBuf::empty();
        }
    }
    let fail = |err: FormatError, out_err: *mut UlyBuf| -> i32 {
        if !out_err.is_null() {
            unsafe {
                *out_err = leak_buffer(error_to_json(&err));
            }
        }
        1
    };
    if path.is_null() || limits.is_null() || out_handle.is_null() {
        return fail(FormatError::InvalidDocument("null argument to plugin open".into()), out_err);
    }
    let path_bytes = unsafe { std::slice::from_raw_parts(path, path_len) };
    let limits_bytes = unsafe { std::slice::from_raw_parts(limits, limits_len) };
    let limits: Limits = match serde_json::from_slice(limits_bytes) {
        Ok(l) => l,
        Err(e) => {
            return fail(
                FormatError::InvalidDocument(format!("invalid limits for plugin open: {e}")),
                out_err,
            )
        }
    };
    let path = path_from_bytes(path_bytes);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| <S as PublicationSourcePlugin>::open(path, &limits)));
    match result {
        Ok(Ok(source)) => {
            unsafe {
                *out_handle = Box::into_raw(Box::new(source)) as *mut c_void;
            }
            0
        }
        Ok(Err(err)) => fail(err, out_err),
        Err(_) => fail(FormatError::InvalidDocument("format plugin panicked while opening".into()), out_err),
    }
}

/// Helper trait so the macro can call the inherent `open` on a source type.
pub trait PublicationSourcePlugin: PublicationSource + Sized {
    fn open(path: &std::path::Path, limits: &Limits) -> Result<Self, FormatError>;
}

#[doc(hidden)]
pub fn __uly_call_impl<S: PublicationSource>(
    handle: *mut c_void,
    method: u32,
    args: *const u8,
    args_len: usize,
    out_json: *mut UlyBuf,
    out_blob: *mut UlyBuf,
    out_err: *mut UlyBuf,
) -> i32 {
    unsafe {
        if !out_json.is_null() {
            *out_json = UlyBuf::empty();
        }
        if !out_blob.is_null() {
            *out_blob = UlyBuf::empty();
        }
        if !out_err.is_null() {
            *out_err = UlyBuf::empty();
        }
    }
    if handle.is_null() || out_err.is_null() {
        if !out_err.is_null() {
            unsafe {
                *out_err = leak_buffer(error_to_json(&FormatError::InvalidDocument(
                    "null handle in plugin call".into(),
                )));
            }
        }
        return 1;
    }
    let args_bytes = if args.is_null() || args_len == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(args, args_len) }
    };
    let source = unsafe { &mut *(handle as *mut S) };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| dispatch_call(source, method, args_bytes)));
    match result {
        Ok(Ok(outcome)) => {
            unsafe {
                if !out_json.is_null() {
                    *out_json = leak_buffer(outcome.json);
                }
                if !out_blob.is_null() {
                    *out_blob = leak_buffer(outcome.blob);
                }
            }
            0
        }
        Ok(Err(err)) => {
            unsafe {
                *out_err = leak_buffer(error_to_json(&err));
            }
            1
        }
        Err(_) => {
            unsafe {
                *out_err = leak_buffer(error_to_json(&FormatError::InvalidDocument(
                    "format plugin panicked during call".into(),
                )));
            }
            1
        }
    }
}

#[macro_export]
macro_rules! export_format {
    ($source:ty) => {
        impl $crate::PublicationSourcePlugin for $source {
            fn open(
                path: &::std::path::Path,
                limits: &$crate::__private::uly_core::Limits,
            ) -> ::std::result::Result<Self, $crate::__private::uly_core::FormatError> {
                <$source>::open(path, limits)
            }
        }

        #[no_mangle]
        pub unsafe extern "C" fn __uly_close(handle: *mut ::std::ffi::c_void) {
            if !handle.is_null() {
                let _ = ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| {
                    drop(unsafe { ::std::boxed::Box::from_raw(handle as *mut $source) });
                }));
            }
        }

        #[no_mangle]
        pub unsafe extern "C" fn __uly_open(
            path: *const u8,
            path_len: usize,
            limits: *const u8,
            limits_len: usize,
            out_handle: *mut *mut ::std::ffi::c_void,
            out_err: *mut $crate::UlyBuf,
        ) -> i32 {
            $crate::__uly_open_impl::<$source>(path, path_len, limits, limits_len, out_handle, out_err)
        }

        #[no_mangle]
        pub unsafe extern "C" fn __uly_call(
            handle: *mut ::std::ffi::c_void,
            method: u32,
            args: *const u8,
            args_len: usize,
            out_json: *mut $crate::UlyBuf,
            out_blob: *mut $crate::UlyBuf,
            out_err: *mut $crate::UlyBuf,
        ) -> i32 {
            $crate::__uly_call_impl::<$source>(handle, method, args, args_len, out_json, out_blob, out_err)
        }

        #[no_mangle]
        pub unsafe extern "C" fn __uly_free_buf(buf: $crate::UlyBuf) {
            unsafe {
                $crate::free_buffer(buf);
            }
        }

        #[no_mangle]
        pub extern "C" fn uly_format_entry_v1() -> *const $crate::UlyApi {
            static API: $crate::UlyApi = $crate::UlyApi {
                abi_version: $crate::ABI_VERSION,
                _reserved: 0,
                open: __uly_open,
                close: __uly_close,
                call: __uly_call,
                free_buf: __uly_free_buf,
            };
            &API as *const $crate::UlyApi
        }
    };
}
