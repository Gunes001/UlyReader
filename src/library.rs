//! Start-page library: the most recently opened books and the user's favorites.
//!
//! Only paths are persisted (one small JSON file next to `settings.json`).
//! Filesystem paths never cross the JS bridge: the frontend sees opaque ids
//! derived from the normalized path, and the host resolves those ids back to
//! entries in this in-memory library before opening a file.

use crate::formats::PublicationFormat;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// The start page shows at most this many recently opened books.
pub const MAX_RECENT: usize = 10;
/// Bounds the persisted favorite list as well as the snapshot payload.
pub const MAX_FAVORITES: usize = 50;
const MAX_LIBRARY_BYTES: u64 = 512 * 1024;
const MAX_BOOKMARK_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryEntry {
    pub id: String,
    pub path: PathBuf,
    /// macOS security-scoped bookmark bytes when available.
    bookmark: Option<Vec<u8>>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum StoredInput {
    Plain(PathBuf),
    Detailed {
        path: PathBuf,
        #[serde(default)]
        bookmark: Option<String>,
    },
}

impl StoredInput {
    fn into_parts(self) -> (PathBuf, Option<String>) {
        match self {
            Self::Plain(path) => (path, None),
            Self::Detailed { path, bookmark } => (path, bookmark),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct LibraryFile {
    #[serde(default, rename = "version")]
    _version: u32,
    #[serde(default)]
    recent: Vec<StoredInput>,
    #[serde(default)]
    favorites: Vec<StoredInput>,
}

#[derive(Serialize)]
struct StoredOutput<'a> {
    path: &'a Path,
    #[serde(skip_serializing_if = "Option::is_none")]
    bookmark: Option<String>,
}

#[derive(Serialize)]
struct LibraryFileOutput<'a> {
    version: u32,
    recent: Vec<StoredOutput<'a>>,
    favorites: Vec<StoredOutput<'a>>,
}

#[derive(Debug, Clone, Default)]
pub struct Library {
    recent: Vec<LibraryEntry>,
    favorites: Vec<LibraryEntry>,
    storage_path: Option<PathBuf>,
}

impl Library {
    /// Resolve the persisted library file in Application Support.
    fn default_storage_path() -> Option<PathBuf> {
        let home = std::env::var_os("HOME")?;
        Some(PathBuf::from(home).join("Library/Application Support/UlyReader/library.json"))
    }

    /// Load the persisted library, sanitizing and bounding the stored lists.
    pub fn load() -> Self {
        let Some(path) = Self::default_storage_path() else {
            return Self::default();
        };
        Self::load_from(&path)
    }

    pub fn load_from(path: &Path) -> Self {
        let mut library = Self {
            recent: Vec::new(),
            favorites: Vec::new(),
            storage_path: Some(path.to_path_buf()),
        };
        let Ok(meta) = std::fs::metadata(path) else {
            return library;
        };
        if !meta.is_file() || meta.len() > MAX_LIBRARY_BYTES {
            return library;
        }
        let Ok(text) = std::fs::read_to_string(path) else {
            return library;
        };
        let Ok(file) = serde_json::from_str::<LibraryFile>(&text) else {
            return library;
        };

        let mut seen = HashSet::new();
        for stored in file.recent {
            if library.recent.len() >= MAX_RECENT {
                break;
            }
            if let Some(entry) = entry_from_storage(stored) {
                if seen.insert(entry.id.clone()) {
                    library.recent.push(entry);
                }
            }
        }
        let mut seen = HashSet::new();
        for stored in file.favorites {
            if library.favorites.len() >= MAX_FAVORITES {
                break;
            }
            if let Some(entry) = entry_from_storage(stored) {
                if seen.insert(entry.id.clone()) {
                    library.favorites.push(entry);
                }
            }
        }
        library
    }

    /// Remember a successfully opened book. Moves an existing entry to the top
    /// and keeps at most `MAX_RECENT` entries. Returns true when the list changed.
    pub fn record_opened(&mut self, path: &Path) -> bool {
        let path = normalize_path(path);
        if PublicationFormat::from_path(&path).is_none() {
            return false;
        }
        let bookmark = create_security_bookmark(&path);
        let entry = LibraryEntry {
            id: id_for_path(&path),
            path: path.clone(),
            bookmark: bookmark.clone(),
        };
        let existing = self.recent.iter().position(|item| item.id == entry.id);
        let bookmark_changed = self
            .recent
            .first()
            .map(|item| item.id == entry.id && item.bookmark != entry.bookmark)
            .unwrap_or(false);
        let mut changed = existing != Some(0) || bookmark_changed;
        if let Some(position) = existing {
            self.recent.remove(position);
        }
        self.recent.insert(0, entry);
        self.recent.truncate(MAX_RECENT);
        // Keep the favorite copy current too (it shares the same opaque id).
        for favorite in &mut self.favorites {
            if favorite.id == id_for_path(&path)
                && (favorite.path != path || favorite.bookmark != bookmark)
            {
                favorite.path = path.clone();
                favorite.bookmark = bookmark.clone();
                changed = true;
            }
        }
        changed
    }

    /// Add a recently opened book to the favorites. Idempotent; returns true
    /// only when the favorite list changed.
    pub fn add_favorite(&mut self, id: &str) -> bool {
        if self.favorites.iter().any(|item| item.id == id) {
            return false;
        }
        let Some(entry) = self.recent.iter().find(|item| item.id == id).cloned() else {
            return false;
        };
        self.favorites.insert(0, entry);
        self.favorites.truncate(MAX_FAVORITES);
        true
    }

    /// Remove a favorite without touching the recent list.
    pub fn remove_favorite(&mut self, id: &str) -> bool {
        let before = self.favorites.len();
        self.favorites.retain(|item| item.id != id);
        self.favorites.len() != before
    }

    /// Drop an entry from both lists (used when its file no longer exists).
    pub fn remove_book(&mut self, id: &str) -> bool {
        let recent_before = self.recent.len();
        self.recent.retain(|item| item.id != id);
        let favorites_before = self.favorites.len();
        self.favorites.retain(|item| item.id != id);
        self.recent.len() != recent_before || self.favorites.len() != favorites_before
    }

    /// Resolve an opaque UI id to a stored path. The frontend never supplies paths.
    pub fn find(&self, id: &str) -> Option<PathBuf> {
        self.recent
            .iter()
            .chain(self.favorites.iter())
            .find(|item| item.id == id)
            .map(|item| item.path.clone())
    }

    pub fn recent(&self) -> &[LibraryEntry] {
        &self.recent
    }

    pub fn favorites(&self) -> &[LibraryEntry] {
        &self.favorites
    }

    /// Host-to-UI payload. Contains display names and opaque ids only, never paths.
    pub fn snapshot(&self) -> Value {
        json!({
            "type": "library_snapshot",
            "recent": self.recent.iter().map(entry_payload).collect::<Vec<_>>(),
            "favorites": self.favorites.iter().map(entry_payload).collect::<Vec<_>>(),
        })
    }

    /// Persist atomically. Disabled during self-tests / when persistence is muted.
    pub fn persist(&self) {
        if std::env::var_os("ULY_DEBUG_DRIVE").is_some()
            || std::env::var_os("ULY_NO_PERSIST").is_some()
        {
            return;
        }
        let Some(path) = self.storage_path.as_deref() else {
            return;
        };
        let Some(dir) = path.parent() else {
            return;
        };
        if std::fs::create_dir_all(dir).is_err() {
            return;
        }
        let file = LibraryFileOutput {
            version: 1,
            recent: stored_outputs(&self.recent),
            favorites: stored_outputs(&self.favorites),
        };
        let Ok(json) = serde_json::to_string_pretty(&file) else {
            return;
        };
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

fn stored_outputs(items: &[LibraryEntry]) -> Vec<StoredOutput<'_>> {
    items
        .iter()
        .map(|item| StoredOutput {
            path: item.path.as_path(),
            bookmark: item.bookmark.as_deref().map(encode_hex),
        })
        .collect()
}

fn entry_from_storage(stored: StoredInput) -> Option<LibraryEntry> {
    let (stored_path, bookmark_hex) = stored.into_parts();
    let bookmark = bookmark_hex
        .as_deref()
        .and_then(decode_hex)
        .filter(|bytes| !bytes.is_empty() && bytes.len() <= MAX_BOOKMARK_BYTES);
    let mut path = stored_path;
    if let Some(bytes) = bookmark.as_deref() {
        if let Some(resolved) = resolve_security_bookmark(bytes) {
            path = resolved;
        }
    }
    if path.as_os_str().is_empty() || !path.is_absolute() {
        return None;
    }
    if PublicationFormat::from_path(&path).is_none() {
        return None;
    }
    Some(LibraryEntry {
        id: id_for_path(&path),
        path,
        bookmark,
    })
}

/// Create a read-only security-scoped bookmark so the sandboxed macOS app can
/// reopen a user-selected book after relaunch. Returns None where unsupported
/// or for inaccessible files; raw paths still work for unsandboxed CLI runs.
#[cfg(target_os = "macos")]
fn create_security_bookmark(path: &Path) -> Option<Vec<u8>> {
    use objc2_foundation::{NSURLBookmarkCreationOptions, NSURL};
    if !path.is_file() {
        return None;
    }
    let url = NSURL::from_path(path, false, None)?;
    let options = NSURLBookmarkCreationOptions::WithSecurityScope
        | NSURLBookmarkCreationOptions::SecurityScopeAllowOnlyReadAccess;
    let data = url
        .bookmarkDataWithOptions_includingResourceValuesForKeys_relativeToURL_error(
            options, None, None,
        )
        .ok()?;
    let bytes = data.to_vec();
    if bytes.is_empty() || bytes.len() > MAX_BOOKMARK_BYTES {
        None
    } else {
        Some(bytes)
    }
}

#[cfg(not(target_os = "macos"))]
fn create_security_bookmark(_path: &Path) -> Option<Vec<u8>> {
    None
}

/// Resolve a stored security-scoped bookmark and start access for this process.
/// The resolved URL is retained on the calling thread so access remains valid
/// while the reader worker opens the file.
#[cfg(target_os = "macos")]
fn resolve_security_bookmark(bytes: &[u8]) -> Option<PathBuf> {
    use objc2_foundation::{NSData, NSURLBookmarkResolutionOptions, NSURL};
    use std::cell::RefCell;
    thread_local! {
        static SCOPED_URLS: RefCell<Vec<objc2::rc::Retained<NSURL>>> = const { RefCell::new(Vec::new()) };
    }
    let data = NSData::with_bytes(bytes);
    let options = NSURLBookmarkResolutionOptions::WithSecurityScope
        | NSURLBookmarkResolutionOptions::WithoutUI
        | NSURLBookmarkResolutionOptions::WithoutImplicitStartAccessing;
    // SAFETY: null is a documented valid value for `is_stale`.
    let url = unsafe {
        NSURL::URLByResolvingBookmarkData_options_relativeToURL_bookmarkDataIsStale_error(
            &data,
            options,
            None,
            std::ptr::null_mut(),
        )
    }
    .ok()?;
    let path = url.to_file_path()?;
    // SAFETY: access is balanced by retaining the URL for the process lifetime.
    if unsafe { url.startAccessingSecurityScopedResource() } {
        SCOPED_URLS.with(|urls| urls.borrow_mut().push(url));
    }
    Some(path)
}

#[cfg(not(target_os = "macos"))]
fn resolve_security_bookmark(_bytes: &[u8]) -> Option<PathBuf> {
    None
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let raw = text.as_bytes();
    for pair in raw.chunks_exact(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push((hi * 16 + lo) as u8);
    }
    Some(out)
}

/// Canonicalize when the file exists so symlinks and `..` segments dedupe to
/// the same book; missing files still get a stable absolute representation.
fn normalize_path(path: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    }
}

/// Stable 64-bit FNV-1a id rendered as 16 hex characters. Opaque to the UI.
fn id_for_path(path: &Path) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in path.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn display_name(path: &Path) -> String {
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .map(str::trim)
        .unwrap_or("");
    if !stem.is_empty() {
        return stem.to_string();
    }
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .map(str::trim)
        .unwrap_or("");
    if name.is_empty() {
        "未命名".to_string()
    } else {
        name.to_string()
    }
}

fn format_kind(path: &Path) -> &'static str {
    match PublicationFormat::from_path(path) {
        Some(PublicationFormat::Epub) => "epub",
        Some(PublicationFormat::Markdown) => "markdown",
        Some(PublicationFormat::Txt) => "text",
        Some(PublicationFormat::Pdf) => "pdf",
        Some(PublicationFormat::Mobi) => "mobi",
        Some(PublicationFormat::Azw3) => "azw3",
        Some(PublicationFormat::Doc) => "doc",
        Some(PublicationFormat::Wps) => "wps",
        None => "file",
    }
}

fn entry_payload(entry: &LibraryEntry) -> Value {
    json!({
        "id": entry.id,
        "name": display_name(&entry.path),
        "format": format_kind(&entry.path),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

    fn temp_path(tag: &str) -> PathBuf {
        let n = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("uly-library-{tag}-{}-{n}.json", std::process::id()))
    }

    fn book(name: &str) -> PathBuf {
        PathBuf::from("/tmp/uly-library-books").join(name)
    }

    #[test]
    fn records_ten_recent_books_newest_first_without_duplicates() {
        let mut library = Library::default();
        for i in 0..12 {
            assert!(library.record_opened(&book(&format!("book-{i}.epub"))));
        }
        let recent = library.recent();
        assert_eq!(recent.len(), MAX_RECENT);
        assert!(recent[0].path.ends_with("book-11.epub"));
        assert!(recent[9].path.ends_with("book-2.epub"));
        assert!(recent
            .iter()
            .all(|entry| !entry.path.ends_with("book-1.epub")
                && !entry.path.ends_with("book-0.epub")));

        // Reopening an older entry promotes it without changing the list length.
        assert!(library.record_opened(&book("book-5.epub")));
        assert_eq!(library.recent().len(), MAX_RECENT);
        assert!(library.recent()[0].path.ends_with("book-5.epub"));
        // Reopening the current top book is a no-op.
        assert!(!library.record_opened(&book("book-5.epub")));
        // Reopening an existing book must not evict the oldest entry.
        assert!(library
            .recent()
            .iter()
            .any(|entry| entry.path.ends_with("book-2.epub")));
        // Opening a brand-new book does evict the oldest entry.
        assert!(library.record_opened(&book("book-12.epub")));
        assert!(library
            .recent()
            .iter()
            .all(|entry| !entry.path.ends_with("book-2.epub")));
        assert!(library.recent()[0].path.ends_with("book-12.epub"));
    }

    #[test]
    fn unknown_or_unsupported_files_are_ignored() {
        let mut library = Library::default();
        assert!(!library.record_opened(&book("notes.xyz")));
        assert!(!library.record_opened(&book("no-extension")));
        assert!(library.recent().is_empty());
    }

    #[test]
    fn favorites_survive_recent_eviction_and_remove_independently() {
        let mut library = Library::default();
        library.record_opened(&book("favorite.epub"));
        let favorite_id = library.recent()[0].id.clone();
        assert!(library.add_favorite(&favorite_id));
        assert!(
            !library.add_favorite(&favorite_id),
            "adding twice is idempotent"
        );
        assert_eq!(library.favorites().len(), 1);

        for i in 0..12 {
            library.record_opened(&book(&format!("other-{i}.txt")));
        }
        assert!(library.recent().iter().all(|entry| entry.id != favorite_id));
        assert_eq!(library.favorites().len(), 1);
        assert_eq!(library.favorites()[0].id, favorite_id);
        assert_eq!(library.find(&favorite_id), Some(book("favorite.epub")));

        assert!(library.remove_favorite(&favorite_id));
        assert!(!library.remove_favorite(&favorite_id));
        assert!(library.favorites().is_empty());
        assert_eq!(library.find(&favorite_id), None);
    }

    #[test]
    fn adding_a_non_recent_id_does_not_create_a_favorite() {
        let mut library = Library::default();
        assert!(!library.add_favorite("ffffffffffffffff"));
        assert!(library.favorites().is_empty());
    }

    #[test]
    fn snapshot_hides_paths_and_strips_directory_and_extension() {
        let mut library = Library::default();
        let path = book("父与子的编程之旅：与小卡特一起学Python (z-lib.org).azw3");
        library.record_opened(&path);
        let id = library.recent()[0].id.clone();
        library.add_favorite(&id);
        let snapshot = library.snapshot();
        assert_eq!(snapshot["type"], "library_snapshot");
        let recent = &snapshot["recent"][0];
        assert_eq!(
            recent["name"],
            "父与子的编程之旅：与小卡特一起学Python (z-lib.org)"
        );
        assert_eq!(recent["format"], "azw3");
        assert_eq!(recent["id"], id);
        assert!(recent.get("path").is_none());
        assert!(recent.get("path").is_none());
        assert_eq!(snapshot["favorites"][0]["id"], id);
        assert_eq!(snapshot["favorites"][0]["name"], recent["name"]);
        let serialized = snapshot.to_string();
        assert!(!serialized.contains("/tmp/uly-library-books"));
    }

    #[test]
    fn format_kinds_cover_supported_extensions() {
        assert_eq!(format_kind(&book("a.epub")), "epub");
        assert_eq!(format_kind(&book("a.md")), "markdown");
        assert_eq!(format_kind(&book("a.markdown")), "markdown");
        assert_eq!(format_kind(&book("a.txt")), "text");
        assert_eq!(format_kind(&book("a.pdf")), "pdf");
        assert_eq!(format_kind(&book("a.mobi")), "mobi");
        assert_eq!(format_kind(&book("a.azw3")), "azw3");
    }

    #[test]
    fn persistence_round_trips_bounds_and_dedupes() {
        let path = temp_path("roundtrip");
        let mut library = Library {
            recent: Vec::new(),
            favorites: Vec::new(),
            storage_path: Some(path.clone()),
        };
        for i in 0..12 {
            library.record_opened(&book(&format!("persist-{i}.pdf")));
        }
        let favorite_id = library.recent()[1].id.clone();
        assert!(library.add_favorite(&favorite_id));
        library.persist();
        assert!(path.is_file());

        let loaded = Library::load_from(&path);
        assert_eq!(loaded.recent().len(), MAX_RECENT);
        assert_eq!(loaded.favorites().len(), 1);
        assert_eq!(loaded.favorites()[0].id, favorite_id);
        assert_eq!(loaded.find(&favorite_id), Some(book("persist-10.pdf")));
        assert_eq!(loaded.snapshot(), library.snapshot());

        // Corrupt or oversized files fall back to an empty library.
        std::fs::write(&path, b"{ not json").unwrap();
        assert!(Library::load_from(&path).recent().is_empty());
        std::fs::write(&path, b"{}").unwrap();
        assert!(Library::load_from(&path).recent().is_empty());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn loading_sanitizes_bad_relative_unsupported_and_duplicate_entries() {
        let path = temp_path("sanitize");
        let file = json!({
            "version": 1,
            "recent": [
                "/tmp/uly-books/a.epub",
                "relative/b.epub",
                "/tmp/uly-books/a.epub",
                "/tmp/uly-books/c.exe",
                "/tmp/uly-books/b.md"
            ],
            "favorites": ["/tmp/uly-books/a.epub", "/tmp/uly-books/a.epub"]
        });
        std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
        let library = Library::load_from(&path);
        let names: Vec<&str> = library
            .recent()
            .iter()
            .map(|entry| entry.path.to_str().unwrap())
            .collect();
        assert_eq!(names, vec!["/tmp/uly-books/a.epub", "/tmp/uly-books/b.md"]);
        assert_eq!(library.favorites().len(), 1);
        assert_eq!(library.recent()[0].id, library.favorites()[0].id);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn real_file_records_security_scoped_bookmark_and_round_trips() {
        let file = temp_path("bookmark-book").with_extension("epub");
        std::fs::write(&file, b"epub").unwrap();
        let store = temp_path("bookmark-store");
        let mut library = Library {
            recent: Vec::new(),
            favorites: Vec::new(),
            storage_path: Some(store.clone()),
        };
        assert!(library.record_opened(&file));
        let canonical = std::fs::canonicalize(&file).unwrap();
        assert_eq!(library.recent()[0].path, canonical);
        #[cfg(target_os = "macos")]
        assert!(library.recent()[0]
            .bookmark
            .as_ref()
            .is_some_and(|bytes| !bytes.is_empty()));

        library.persist();
        let text = std::fs::read_to_string(&store).unwrap();
        #[cfg(target_os = "macos")]
        assert!(text.contains("\"bookmark\""));
        let loaded = Library::load_from(&store);
        assert_eq!(loaded.recent().len(), 1);
        assert_eq!(loaded.recent()[0].path, canonical);
        assert_eq!(loaded.recent()[0].id, library.recent()[0].id);
        let _ = std::fs::remove_file(&store);
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn remove_book_clears_recent_and_favorite_entries() {
        let mut library = Library::default();
        library.record_opened(&book("gone.epub"));
        let id = library.recent()[0].id.clone();
        library.add_favorite(&id);
        assert!(library.remove_book(&id));
        assert!(library.recent().is_empty());
        assert!(library.favorites().is_empty());
        assert!(!library.remove_book(&id));
    }
}
