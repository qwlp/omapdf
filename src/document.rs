use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    ops::Deref,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Clone, Debug)]
pub struct Word {
    pub text: String,
    pub rect: Rect,
}

#[derive(Clone, Debug)]
pub struct Link {
    pub rect: Rect,
    pub target: String,
}

#[derive(Clone, Debug)]
pub struct Outline {
    pub title: String,
    pub page: usize,
    pub depth: usize,
    pub position: Option<[f32; 2]>,
}

/// MuPDF exposes trailing UTF-16 NUL bookmark padding as replacement characters.
/// Strip only the suffix; meaningful Unicode and replacement characters inside
/// a title must retain their position.
pub fn clean_outline_title(title: &str) -> String {
    title
        .trim_end_matches(|c: char| c == '\0' || c == '\u{fffd}' || c.is_whitespace())
        .to_owned()
}

/// Immutable once loaded; cloned document snapshots share the same page index.
#[derive(Clone, Debug)]
pub struct SharedVec<T>(Arc<OnceLock<Vec<T>>>);
impl<T> Default for SharedVec<T> {
    fn default() -> Self {
        Self(Arc::new(OnceLock::new()))
    }
}
impl<T> SharedVec<T> {
    pub fn ready(&self) -> bool {
        self.0.get().is_some()
    }
    fn set(&self, values: Vec<T>) {
        let _ = self.0.set(values);
    }
}
impl<T> From<Vec<T>> for SharedVec<T> {
    fn from(values: Vec<T>) -> Self {
        Self(Arc::new(OnceLock::from(values)))
    }
}
impl<T> FromIterator<T> for SharedVec<T> {
    fn from_iter<I: IntoIterator<Item = T>>(values: I) -> Self {
        values.into_iter().collect::<Vec<_>>().into()
    }
}
impl<T> Deref for SharedVec<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        self.0.get().map(Vec::as_slice).unwrap_or(&[])
    }
}
impl<'a, T> IntoIterator for &'a SharedVec<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
impl<T: Clone> SharedVec<T> {
    pub fn push(&mut self, item: T) {
        let slot = Arc::make_mut(&mut self.0);
        if slot.get().is_none() {
            let _ = slot.set(vec![]);
        }
        slot.get_mut().unwrap().push(item);
    }
}

#[derive(Debug)]
struct PageTextIndex {
    joined: String,
    lower: String,
    word_ranges: Vec<(u32, u32)>,
    lower_word_ranges: Option<Vec<(u32, u32)>>,
    is_ascii: bool,
    has_internal_whitespace: bool,
}

impl PageTextIndex {
    fn build(words: &[Word]) -> Self {
        let approx_bytes: usize = words.iter().map(|w| w.text.len() + 1).sum();
        let mut joined = String::with_capacity(approx_bytes);
        let mut word_ranges = Vec::with_capacity(words.len());
        let mut is_ascii = true;
        let mut has_internal_whitespace = false;
        for word in words {
            if !joined.is_empty() {
                joined.push(' ');
            }
            let start = joined.len() as u32;
            joined.push_str(&word.text);
            let end = joined.len() as u32;
            word_ranges.push((start, end));
            if is_ascii && !word.text.is_ascii() {
                is_ascii = false;
            }
            if !has_internal_whitespace && word.text.chars().any(char::is_whitespace) {
                has_internal_whitespace = true;
            }
        }
        if is_ascii {
            let lower = joined.to_ascii_lowercase();
            Self {
                joined,
                lower,
                word_ranges,
                lower_word_ranges: None,
                is_ascii: true,
                has_internal_whitespace,
            }
        } else {
            let mut lower = String::with_capacity(joined.len());
            let mut lower_ranges = Vec::with_capacity(words.len());
            for word in words {
                if !lower.is_empty() {
                    lower.push(' ');
                }
                let start = lower.len() as u32;
                for ch in word.text.chars() {
                    for lc in ch.to_lowercase() {
                        lower.push(lc);
                    }
                }
                let end = lower.len() as u32;
                lower_ranges.push((start, end));
            }
            Self {
                joined,
                lower,
                word_ranges,
                lower_word_ranges: Some(lower_ranges),
                is_ascii: false,
                has_internal_whitespace,
            }
        }
    }

    fn lower_ranges(&self) -> &[(u32, u32)] {
        self.lower_word_ranges
            .as_deref()
            .unwrap_or(&self.word_ranges)
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SharedTextIndex(Arc<OnceLock<PageTextIndex>>);

#[derive(Clone, Debug)]
pub struct Page {
    pub width: f32,
    pub height: f32,
    pub words: SharedVec<Word>,
    pub links: SharedVec<Link>,
    pub(crate) text_index: SharedTextIndex,
}

fn is_ascii_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn find_in_haystack(
    haystack: &str,
    needle: &str,
    ranges: &[(u32, u32)],
    whole_word: bool,
) -> Vec<(usize, usize)> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return vec![];
    }
    let mut hits = Vec::new();
    let bytes = haystack.as_bytes();
    let mut cursor = 0usize;
    while cursor + needle.len() <= haystack.len() {
        let Some(rel) = haystack[cursor..].find(needle) else {
            break;
        };
        let start = cursor + rel;
        let end = start + needle.len();
        if whole_word {
            let left_ok =
                (start > 0 && is_ascii_word(bytes[start - 1])) != is_ascii_word(bytes[start]);
            let right_ok =
                is_ascii_word(bytes[end - 1]) != (end < bytes.len() && is_ascii_word(bytes[end]));
            if !left_ok || !right_ok {
                cursor = start + 1;
                continue;
            }
        }
        let word_start = ranges.partition_point(|&(_, w_end)| (w_end as usize) <= start);
        let word_end = ranges.partition_point(|&(w_start, _)| (w_start as usize) < end);
        hits.push((word_start, word_end));
        cursor = end;
    }
    hits
}

impl Page {
    fn text_index(&self) -> &PageTextIndex {
        self.text_index
            .0
            .get_or_init(|| PageTextIndex::build(&self.words))
    }

    pub fn word_at(&self, x: f32, y: f32) -> Option<usize> {
        self.words.iter().position(|word| {
            x >= word.rect.x - 1.
                && x <= word.rect.x + word.rect.width + 1.
                && y >= word.rect.y - 1.
                && y <= word.rect.y + word.rect.height + 1.
        })
    }

    pub fn find_regex(&self, pattern: &regex::Regex) -> Vec<(usize, usize)> {
        if !self.words.ready() {
            return vec![];
        }
        let index = self.text_index();
        pattern
            .find_iter(&index.joined)
            .filter(|matched| !matched.is_empty())
            .map(|matched| {
                let start = index
                    .word_ranges
                    .partition_point(|&(_, end)| (end as usize) <= matched.start());
                let end = index
                    .word_ranges
                    .partition_point(|&(start, _)| (start as usize) < matched.end());
                (start, end)
            })
            .collect()
    }

    /// Fast literal search over the cached text index. Returns `None` when the
    /// caller should fall back to `find_regex` (e.g. non-ASCII case folding or
    /// Unicode word boundaries).
    pub(crate) fn find_literal(
        &self,
        normalized: &str,
        normalized_lower: &str,
        case_sensitive: bool,
        whole_word: bool,
    ) -> Option<Vec<(usize, usize)>> {
        if !self.words.ready() {
            return Some(vec![]);
        }
        let index = self.text_index();
        if index.has_internal_whitespace {
            return None;
        }
        if case_sensitive {
            if whole_word && (!index.is_ascii || !normalized.is_ascii()) {
                return None;
            }
            Some(find_in_haystack(
                &index.joined,
                normalized,
                &index.word_ranges,
                whole_word,
            ))
        } else {
            if !index.is_ascii || !normalized.is_ascii() {
                return None;
            }
            Some(find_in_haystack(
                &index.lower,
                normalized_lower,
                &index.word_ranges,
                whole_word,
            ))
        }
    }

    pub fn text(&self) -> String {
        self.words
            .iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn find_terms(&self, terms: &[String], first_only: bool) -> Vec<(usize, usize)> {
        if terms.is_empty() || !self.words.ready() || self.words.len() < terms.len() {
            return vec![];
        }
        let index = self.text_index();
        let first = terms[0].as_str();
        let ranges = index.lower_ranges();
        let lower = index.lower.as_str();
        let max_start_word = ranges.len() - terms.len();
        let mut results = Vec::new();
        let mut cursor = 0usize;
        let mut last_checked_word: Option<usize> = None;
        while cursor < lower.len() {
            let Some(rel) = lower[cursor..].find(first) else {
                break;
            };
            let pos = cursor + rel;
            let end = pos + first.len();
            let word_idx = ranges.partition_point(|&(_, w_end)| (w_end as usize) <= pos);
            if word_idx > max_start_word {
                break;
            }
            let (w_start, w_end) = (ranges[word_idx].0 as usize, ranges[word_idx].1 as usize);
            if pos >= w_start && end <= w_end && last_checked_word != Some(word_idx) {
                last_checked_word = Some(word_idx);
                let all_match = terms[1..].iter().enumerate().all(|(offset, term)| {
                    let (s, e) = ranges[word_idx + 1 + offset];
                    lower[s as usize..e as usize].contains(term.as_str())
                });
                if all_match {
                    results.push((word_idx, word_idx + terms.len()));
                    if first_only {
                        return results;
                    }
                }
                if w_end >= lower.len() {
                    break;
                }
                cursor = w_end + 1;
            } else {
                cursor = pos + lower[pos..].chars().next().map_or(1, char::len_utf8);
            }
        }
        results
    }

    pub fn find(&self, query: &str) -> Vec<(usize, usize)> {
        let terms: Vec<_> = query.split_whitespace().map(str::to_lowercase).collect();
        self.find_terms(&terms, false)
    }
}

/// A password stays in memory only while an unlocked document/session worker owns it.
struct Password(Vec<u8>);
impl std::fmt::Debug for Password {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[redacted]")
    }
}
impl Drop for Password {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}
impl Password {
    fn text(&self) -> &str {
        std::str::from_utf8(&self.0).expect("UTF-8 password")
    }
}
static PASSWORDS: std::sync::LazyLock<
    Mutex<std::collections::BTreeMap<PathBuf, std::sync::Weak<Password>>>,
> = std::sync::LazyLock::new(|| Mutex::new(std::collections::BTreeMap::new()));

#[derive(Debug)]
pub struct PasswordRequired {
    pub rejected: bool,
}
impl std::fmt::Display for PasswordRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.rejected {
            "Incorrect password; try again"
        } else {
            "This document requires a password"
        })
    }
}
impl std::error::Error for PasswordRequired {}

fn authenticate(native: &mut mupdf::Document, password: Option<&Password>) -> Result<()> {
    if native.needs_password()?
        && !native.authenticate(password.map(Password::text).unwrap_or(""))?
    {
        return Err(PasswordRequired {
            rejected: password.is_some(),
        }
        .into());
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct Document {
    pub path: PathBuf,
    pub id: String,
    pub title: String,
    pub pages: Vec<Page>,
    pub outline: Vec<Outline>,
    pub revision: crate::reload::Revision,
    pub reflowable: bool,
    pub epub_options: EpubOptions,
    pub author: String,
    indexing: Arc<parking_lot::Mutex<()>>,
    password: Option<Arc<Password>>,
}

/// EPUB pagination is independent of screen zoom, so annotations have stable coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct EpubOptions {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub serif: bool,
    pub font_size: f32,
    pub line_height: f32,
    pub width: f32,
    pub height: f32,
}
impl Default for EpubOptions {
    fn default() -> Self {
        Self {
            serif: false,
            font_size: 12.,
            line_height: 1.45,
            width: 420.,
            height: 595.,
        }
    }
}
impl EpubOptions {
    pub fn validate(self) -> Result<Self> {
        anyhow::ensure!(
            self.font_size.is_finite()
                && (8.0..=28.).contains(&self.font_size)
                && self.line_height.is_finite()
                && (1.0..=2.).contains(&self.line_height)
                && self.width.is_finite()
                && (240.0..=900.).contains(&self.width)
                && self.height.is_finite()
                && (320.0..=1200.).contains(&self.height),
            "Invalid EPUB typography settings"
        );
        Ok(self)
    }
}

// MuPDF clones share the style context, including the mutable user CSS pointer.
// Concurrent set_user_css calls can double-free it; chapter parsing can also read
// freed CSS or another book's typography. Hold this guard through native access,
// and reapply each document's options before accessing its lazy EPUB chapters.
// A background indexer releases this lock between pages. Fair handoff prevents
// it immediately reacquiring the lock and starving foreground opens/renders.
pub(crate) struct NativeState {
    aa_configured: bool,
    applied_css: Option<EpubOptions>,
}
static NATIVE_ACCESS: parking_lot::FairMutex<NativeState> =
    parking_lot::FairMutex::new(NativeState {
        aa_configured: false,
        applied_css: None,
    });
pub(crate) type NativeAccess<'a> = parking_lot::FairMutexGuard<'a, NativeState>;

// Pin one set of font files for lazy chapter layout and subsequent raster workers.
// File descriptors also keep arbitrary host paths out of the CSS parser.
fn epub_code_css() -> &'static str {
    static FONTS: OnceLock<(String, Vec<std::fs::File>)> = OnceLock::new();
    &FONTS.get_or_init(load_code_fonts).0
}

fn load_code_fonts() -> (String, Vec<std::fs::File>) {
    use std::os::fd::AsRawFd;
    let appearance = crate::appearance::Appearance::load();
    let mut files = Vec::new();
    let mut css = String::new();
    for (pattern, weight, style) in [
        ("monospace", "normal", "normal"),
        ("monospace:bold", "bold", "normal"),
        ("monospace:italic", "normal", "italic"),
        ("monospace:bold:italic", "bold", "italic"),
    ] {
        let path = if pattern == "monospace" {
            appearance.font_file().map(Path::to_owned)
        } else {
            crate::appearance::host_font(pattern)
                .filter(|(family, _)| family == &appearance.font)
                .map(|(_, path)| path)
        };
        let Some(file) = path.and_then(|path| std::fs::File::open(path).ok()) else {
            if files.is_empty() {
                break;
            }
            continue;
        };
        css.push_str(&format!("@font-face {{ font-family: OmapdfMono; font-weight: {weight}; font-style: {style}; src: url('/proc/self/fd/{}'); }}\n",file.as_raw_fd()));
        files.push(file);
    }
    if !files.is_empty() {
        css.push_str("pre, pre *, code, code *, kbd, samp, tt, td.codeline, td.codeline * { font-family: OmapdfMono, monospace !important; }");
    }
    (css, files)
}

// MuPDF's HTML table layout evaluates percentage widths on table cells against `em`
// instead of available table width, causing code-listing tables (e.g. PragProg's
// `table.processedcode` with `td.codeline { width: 100% }` or Pygments' `highlighttable`)
// to divide space equally across columns and push code halfway across the page.
fn epub_user_css(options: EpubOptions) -> String {
    let EpubOptions {
        width,
        line_height,
        serif,
        ..
    } = options;
    let code_css = epub_code_css();
    let family = if serif { "serif" } else { "sans-serif" };
    // Reclaim space on narrow pages while keeping code proportional to the reader's text size.
    let margin = (width * 0.04).min(24.);
    let code_size = (width / 4.).clamp(78., 90.);
    format!(
        "{code_css}
         body {{ font-family: {family}; line-height: {line_height}; margin: 18pt {margin}pt; }}
         p {{ line-height: {line_height} !important; }}
         img, svg {{ max-width: 100%; }}
         pre, pre code, td.codeline {{ white-space: pre-wrap !important; text-align: left; }}
         pre, pre code {{ overflow-wrap: break-word; }}
         pre, td.codeline {{ font-size: {code_size}% !important; line-height: 1.25 !important; }}
         pre code, td.codeline code {{ font-size: 100% !important; }}
         table.processedcode, .processedcode, table.highlighttable {{ width: auto !important; border-spacing: 0 !important; }}
         table.processedcode td {{ padding-top: 0 !important; padding-bottom: 0 !important; }}
         td, th {{ width: auto !important; }}"
    )
}

fn ensure_epub_css(access: &mut NativeAccess<'_>, options: EpubOptions) -> Result<()> {
    if access.applied_css != Some(options) {
        let mut context = mupdf::Context::get();
        context.set_user_css(&epub_user_css(options))?;
        access.applied_css = Some(options);
    }
    Ok(())
}

pub(crate) fn native_access_for(
    reflowable: bool,
    options: EpubOptions,
) -> Result<NativeAccess<'static>> {
    let mut guard = NATIVE_ACCESS.lock();
    options.validate()?;
    if !guard.aa_configured {
        let mut context = mupdf::Context::get();
        context.set_text_aa_level(8);
        context.set_graphics_aa_level(8);
        guard.aa_configured = true;
    }
    if reflowable {
        ensure_epub_css(&mut guard, options)?;
    }
    Ok(guard)
}

fn open_native(
    path: &Path,
    options: EpubOptions,
    access: &mut NativeAccess<'_>,
    password: Option<&Password>,
) -> Result<mupdf::Document> {
    let maybe_reflowable = !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"));
    if maybe_reflowable {
        ensure_epub_css(access, options)?;
    }
    let mut document = mupdf::Document::open(path)?;
    authenticate(&mut document, password)?;
    if document.is_reflowable()? {
        ensure_epub_css(access, options)?;
        document.layout(options.width, options.height, options.font_size)?;
    }
    Ok(document)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct EpubOptionsKey {
    serif: bool,
    font_size: u32,
    line_height: u32,
    width: u32,
    height: u32,
}
impl From<EpubOptions> for EpubOptionsKey {
    fn from(o: EpubOptions) -> Self {
        Self {
            serif: o.serif,
            font_size: o.font_size.to_bits(),
            line_height: o.line_height.to_bits(),
            width: o.width.to_bits(),
            height: o.height.to_bits(),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct NativeKey {
    path: PathBuf,
    revision: crate::reload::Revision,
    epub_options: EpubOptionsKey,
    password_tag: Option<[u8; 32]>,
}

fn password_tag(password: Option<&Password>) -> Option<[u8; 32]> {
    use sha2::Digest;
    password.map(|p| sha2::Sha256::digest(&p.0).into())
}

struct CachedNative {
    key: NativeKey,
    document_id: String,
    reflowable: bool,
    native: mupdf::Document,
}

struct OpenResult {
    reflowable: bool,
    title: String,
    author: String,
    pages: Vec<Page>,
    outline: Vec<Outline>,
}

enum TextJob {
    Open {
        key: NativeKey,
        options: EpubOptions,
        password: Option<Arc<Password>>,
        eager: bool,
        cached_geometry: Option<Arc<[(f32, f32)]>>,
        content_id: String,
        reflow_id: String,
        reply: std::sync::mpsc::Sender<Result<OpenResult>>,
    },
    ExtractPage {
        key: NativeKey,
        document_id: String,
        reflowable: bool,
        options: EpubOptions,
        password: Option<Arc<Password>>,
        page_index: usize,
        page: Page,
        reply: std::sync::mpsc::Sender<Result<()>>,
    },
    ExtractBatch {
        key: NativeKey,
        document_id: String,
        reflowable: bool,
        options: EpubOptions,
        password: Option<Arc<Password>>,
        pages: Vec<(usize, Page)>,
        reply: std::sync::mpsc::Sender<Result<()>>,
    },
    Release(String),
}

#[derive(Default)]
struct TextQueue {
    foreground: std::collections::VecDeque<TextJob>,
    background: std::collections::VecDeque<TextJob>,
}

struct TextWorker {
    queue: Arc<(parking_lot::Mutex<TextQueue>, parking_lot::Condvar)>,
}

impl TextWorker {
    fn global() -> &'static Self {
        static WORKER: OnceLock<TextWorker> = OnceLock::new();
        WORKER.get_or_init(Self::start)
    }

    fn start() -> Self {
        let queue = Arc::new((
            parking_lot::Mutex::new(TextQueue::default()),
            parking_lot::Condvar::new(),
        ));
        let worker_queue = queue.clone();
        std::thread::Builder::new()
            .name("pdf-text".into())
            .spawn(move || {
                let mut cache: std::collections::VecDeque<CachedNative> =
                    std::collections::VecDeque::new();
                let (lock, cv) = &*worker_queue;
                loop {
                    let job = {
                        let mut state = lock.lock();
                        loop {
                            if let Some(job) = state.foreground.pop_front() {
                                break job;
                            }
                            if let Some(job) = state.background.pop_front() {
                                break job;
                            }
                            cv.wait(&mut state);
                        }
                    };
                    match job {
                        TextJob::Release(id) => {
                            cache.retain(|entry| entry.document_id != id);
                        }
                        TextJob::Open {
                            key,
                            options,
                            password,
                            eager,
                            cached_geometry,
                            content_id,
                            reflow_id,
                            reply,
                        } => {
                            let res = Self::handle_open(
                                &mut cache,
                                key,
                                options,
                                password.as_deref(),
                                eager,
                                cached_geometry,
                                &content_id,
                                &reflow_id,
                            );
                            let _ = reply.send(res);
                        }
                        TextJob::ExtractPage {
                            key,
                            document_id,
                            reflowable,
                            options,
                            password,
                            page_index,
                            page,
                            reply,
                        } => {
                            let res = (|| {
                                if page.words.ready() && page.links.ready() {
                                    return Ok(());
                                }
                                let mut access = native_access_for(reflowable, options)?;
                                let entry = Self::get_or_open(
                                    &mut cache,
                                    &key,
                                    &document_id,
                                    options,
                                    password.as_deref(),
                                    &mut access,
                                )?;
                                Document::extract_page(&entry.native, page_index, &page)
                            })();
                            let _ = reply.send(res);
                        }
                        TextJob::ExtractBatch {
                            key,
                            document_id,
                            reflowable,
                            options,
                            password,
                            pages,
                            reply,
                        } => {
                            let res = (|| {
                                {
                                    let mut access = native_access_for(reflowable, options)?;
                                    let _ = Self::get_or_open(
                                        &mut cache,
                                        &key,
                                        &document_id,
                                        options,
                                        password.as_deref(),
                                        &mut access,
                                    )?;
                                }
                                for (index, page) in pages {
                                    if page.words.ready() && page.links.ready() {
                                        continue;
                                    }
                                    let _access = native_access_for(reflowable, options)?;
                                    let Some(entry) = cache.iter().find(|entry| entry.key == key)
                                    else {
                                        anyhow::bail!("Document handle evicted");
                                    };
                                    Document::extract_page(&entry.native, index, &page)?;
                                }
                                Ok(())
                            })();
                            let _ = reply.send(res);
                        }
                    }
                }
            })
            .expect("Cannot start PDF text worker");
        Self { queue }
    }

    fn get_or_open<'a>(
        cache: &'a mut std::collections::VecDeque<CachedNative>,
        key: &NativeKey,
        document_id: &str,
        options: EpubOptions,
        password: Option<&Password>,
        access: &mut NativeAccess<'_>,
    ) -> Result<&'a mut CachedNative> {
        let current_rev = crate::reload::Revision::read(&key.path)?;
        if current_rev != key.revision {
            cache.retain(|entry| entry.key.path != key.path);
            anyhow::bail!("Document changed on disk");
        }
        if let Some(pos) = cache.iter().position(|entry| &entry.key == key) {
            let entry = cache.remove(pos).unwrap();
            cache.push_front(entry);
            return Ok(cache.front_mut().unwrap());
        }
        cache.retain(|entry| entry.key.path != key.path || entry.key.revision == key.revision);
        let native = open_native(&key.path, options, access, password)
            .with_context(|| format!("Cannot read {}", key.path.display()))?;
        let reflowable = native.is_reflowable()?;
        cache.push_front(CachedNative {
            key: key.clone(),
            document_id: document_id.to_owned(),
            reflowable,
            native,
        });
        cache.truncate(4);
        Ok(cache.front_mut().unwrap())
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_open(
        cache: &mut std::collections::VecDeque<CachedNative>,
        key: NativeKey,
        options: EpubOptions,
        password: Option<&Password>,
        eager: bool,
        cached_geometry: Option<Arc<[(f32, f32)]>>,
        content_id: &str,
        reflow_id: &str,
    ) -> Result<OpenResult> {
        let maybe_reflowable = !key
            .path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"));
        let mut access = native_access_for(maybe_reflowable, options)?;
        let entry = Self::get_or_open(cache, &key, content_id, options, password, &mut access)?;
        let reflowable = entry.reflowable;
        if reflowable {
            entry.document_id = reflow_id.to_owned();
        }
        let native = &entry.native;
        let title = native
            .metadata(mupdf::MetadataName::Title)
            .ok()
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| {
                key.path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            });
        let author = native
            .metadata(mupdf::MetadataName::Author)
            .unwrap_or_default();
        let total = native.page_count()?;
        anyhow::ensure!(
            total > 0 && total <= 100_000,
            "Document has no pages or exceeds the page limit"
        );
        let mut pages = Vec::with_capacity(total as usize);
        for index in 0..total {
            let loaded = if index == 0
                || eager
                || cached_geometry
                    .as_ref()
                    .is_none_or(|sizes| sizes.len() != total as usize)
            {
                let page = native.load_page(index)?;
                let bounds = page.bounds()?;
                Some((page, bounds))
            } else {
                None
            };
            let (width, height) = if let Some((_, bounds)) = &loaded {
                (bounds.x1 - bounds.x0, bounds.y1 - bounds.y0)
            } else {
                cached_geometry.as_ref().unwrap()[index as usize]
            };
            anyhow::ensure!(
                width.is_finite() && height.is_finite() && width > 0. && height > 0.,
                "Invalid page geometry"
            );
            let content = Page {
                width,
                height,
                words: SharedVec::default(),
                links: SharedVec::default(),
                text_index: SharedTextIndex::default(),
            };
            if eager || index == 0 {
                let (page, bounds) = loaded.unwrap();
                Document::extract_loaded(&page, bounds, &content)?;
            }
            pages.push(content);
        }

        fn flatten(
            source: &[mupdf::Outline],
            depth: usize,
            output: &mut Vec<Outline>,
            total: usize,
        ) {
            for entry in source {
                // Group headings may have no destination of their own. Keep their
                // level and use the first navigable child rather than dropping them.
                fn first_destination(
                    entry: &mupdf::Outline,
                    total: usize,
                ) -> Option<mupdf::link::LinkDestination> {
                    entry
                        .dest
                        .filter(|dest| (dest.loc.page_number as usize) < total)
                        .or_else(|| {
                            entry
                                .down
                                .iter()
                                .find_map(|child| first_destination(child, total))
                        })
                }
                if let Some(dest) = first_destination(entry, total) {
                    let page = dest.loc.page_number as usize;
                    if page < total {
                        output.push(Outline {
                            title: clean_outline_title(&entry.title),
                            page,
                            depth,
                            position: match dest.kind {
                                mupdf::DestinationKind::XYZ { left, top, .. } => {
                                    Some([left.unwrap_or(0.), top.unwrap_or(0.)])
                                }
                                _ => None,
                            },
                        });
                    }
                }
                flatten(&entry.down, depth + 1, output, total);
            }
        }
        let mut outline = vec![];
        flatten(&native.outlines()?, 0, &mut outline, pages.len());
        Ok(OpenResult {
            reflowable,
            title,
            author,
            pages,
            outline,
        })
    }

    fn send_foreground(&self, job: TextJob) {
        let (lock, cv) = &*self.queue;
        lock.lock().foreground.push_back(job);
        cv.notify_one();
    }

    fn send_background(&self, job: TextJob) {
        let (lock, cv) = &*self.queue;
        lock.lock().background.push_back(job);
        cv.notify_one();
    }
}

pub fn release_cached_document(id: &str) {
    TextWorker::global().send_foreground(TextJob::Release(id.to_owned()));
}

type GeometryCache = std::collections::VecDeque<(String, Arc<[(f32, f32)]>)>;
fn geometry_cache() -> &'static parking_lot::Mutex<GeometryCache> {
    static CACHE: std::sync::LazyLock<parking_lot::Mutex<GeometryCache>> =
        std::sync::LazyLock::new(Default::default);
    &CACHE
}
impl Document {
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with_options(path, EpubOptions::default())
    }
    pub fn open_with_options(path: &Path, options: EpubOptions) -> Result<Self> {
        Self::open_impl(path, options, true)
    }
    pub fn open_preview(path: &Path, options: EpubOptions) -> Result<Self> {
        Self::open_impl(path, options, false)
    }
    pub fn unlock_preview(path: &Path, options: EpubOptions, password: String) -> Result<Self> {
        Self::open_authenticated(
            path,
            options,
            false,
            Some(Arc::new(Password(password.into_bytes()))),
        )
    }
    pub(crate) fn reopen_native(&self, access: &mut NativeAccess<'_>) -> Result<mupdf::Document> {
        open_native(
            &self.path,
            self.epub_options,
            access,
            self.password.as_deref(),
        )
    }
    fn native_key(&self) -> NativeKey {
        NativeKey {
            path: self.path.clone(),
            revision: self.revision,
            epub_options: self.epub_options.into(),
            password_tag: password_tag(self.password.as_deref()),
        }
    }
    pub(crate) fn authenticate_native(&self, native: &mut mupdf::Document) -> Result<()> {
        authenticate(native, self.password.as_deref())
    }
    fn open_impl(path: &Path, options: EpubOptions, eager: bool) -> Result<Self> {
        let canonical = path.canonicalize()?;
        let password = PASSWORDS
            .lock()
            .map_err(|_| anyhow::anyhow!("Document session unavailable"))?
            .get(&canonical)
            .and_then(std::sync::Weak::upgrade);
        Self::open_authenticated(&canonical, options, eager, password)
    }
    fn open_authenticated(
        path: &Path,
        options: EpubOptions,
        eager: bool,
        password: Option<Arc<Password>>,
    ) -> Result<Self> {
        let path = path
            .canonicalize()
            .with_context(|| format!("Cannot open {}", path.display()))?;
        let mut file = std::fs::File::open(&path)?;
        let revision = crate::reload::Revision::from_metadata(&file.metadata()?);
        let cache = dirs::cache_dir().map(|path| path.join("omapdf/fingerprints-v1"));
        let (content_id, reflow_id) = crate::fingerprint::document_ids(
            &mut file,
            &path,
            revision,
            &serde_json::to_vec(&options)?,
            cache.as_deref(),
        )?;
        // Chapter-specific margins can change EPUB bounds. Reuse only exact
        // measurements for this content and typography, never an assumed size.
        let cached = if eager {
            None
        } else {
            let guard = geometry_cache().lock();
            guard
                .iter()
                .find(|(key, _)| key == &content_id || key == &reflow_id)
                .map(|(_, sizes)| sizes.clone())
        };
        let key = NativeKey {
            path: path.clone(),
            revision,
            epub_options: options.into(),
            password_tag: password_tag(password.as_deref()),
        };
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        TextWorker::global().send_foreground(TextJob::Open {
            key,
            options,
            password: password.clone(),
            eager,
            cached_geometry: cached.clone(),
            content_id: content_id.clone(),
            reflow_id: reflow_id.clone(),
            reply: reply_tx,
        });
        let OpenResult {
            reflowable,
            title,
            author,
            pages,
            outline,
        } = reply_rx.recv().context("PDF text worker stopped")??;
        let id = if reflowable { reflow_id } else { content_id };
        anyhow::ensure!(
            crate::reload::Revision::read(&path)? == revision,
            "Document changed while opening; waiting for a complete write"
        );
        if cached.is_none() {
            let sizes = pages
                .iter()
                .map(|p| (p.width, p.height))
                .collect::<Vec<_>>();
            let mut geometry = geometry_cache().lock();
            geometry.retain(|(key, _)| key != &id);
            geometry.push_front((id.clone(), sizes.into()));
            geometry.truncate(8);
        }
        if let Some(password) = &password {
            let mut sessions = PASSWORDS
                .lock()
                .map_err(|_| anyhow::anyhow!("Document session unavailable"))?;
            sessions.retain(|_, value| value.strong_count() > 0);
            sessions.insert(path.clone(), Arc::downgrade(password));
        }
        Ok(Self {
            password,
            path,
            id,
            title,
            pages,
            outline,
            revision,
            reflowable,
            epub_options: options,
            author,
            indexing: Default::default(),
        })
    }
    pub fn text_ready(&self, page: usize) -> bool {
        self.pages
            .get(page)
            .is_some_and(|page| page.words.ready() && page.links.ready())
    }
    pub fn indexed_pages(&self) -> usize {
        self.pages.iter().filter(|page| page.words.ready()).count()
    }
    pub fn ensure_page_text(&self, page: usize) -> Result<()> {
        if self.text_ready(page) {
            return Ok(());
        }
        let content = self.pages.get(page).context("Page out of range")?.clone();
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        TextWorker::global().send_foreground(TextJob::ExtractPage {
            key: self.native_key(),
            document_id: self.id.clone(),
            reflowable: self.reflowable,
            options: self.epub_options,
            password: self.password.clone(),
            page_index: page,
            page: content,
            reply: reply_tx,
        });
        reply_rx.recv().context("PDF text worker stopped")?
    }
    pub fn ensure_all_text(&self) -> Result<()> {
        self.ensure_all_text_until(&std::sync::atomic::AtomicBool::new(false))
    }
    pub fn ensure_all_text_until(&self, cancel: &std::sync::atomic::AtomicBool) -> Result<()> {
        self.ensure_pages_text(0..self.pages.len(), cancel)
    }
    pub fn ensure_pages_text(
        &self,
        range: std::ops::Range<usize>,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<()> {
        anyhow::ensure!(range.end <= self.pages.len(), "Page out of range");
        let done = || {
            cancel.load(std::sync::atomic::Ordering::Relaxed)
                || range.clone().all(|i| self.text_ready(i))
        };
        if done() {
            return Ok(());
        }
        // Small selections may run ahead of a full-document indexer.
        let _indexing = if range.len() == self.pages.len() {
            Some(loop {
                if let Some(lock) = self
                    .indexing
                    .try_lock_for(std::time::Duration::from_millis(15))
                {
                    break lock;
                }
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    return Ok(());
                }
            })
        } else {
            None
        };
        if done() {
            return Ok(());
        }
        let key = self.native_key();
        let pending: Vec<(usize, Page)> = range
            .filter(|&i| !self.text_ready(i))
            .map(|i| (i, self.pages[i].clone()))
            .collect();
        let foreground = pending.len() <= 16;
        for chunk in pending.chunks(8) {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            let (reply_tx, reply_rx) = std::sync::mpsc::channel();
            let job = TextJob::ExtractBatch {
                key: key.clone(),
                document_id: self.id.clone(),
                reflowable: self.reflowable,
                options: self.epub_options,
                password: self.password.clone(),
                pages: chunk.to_vec(),
                reply: reply_tx,
            };
            if foreground {
                TextWorker::global().send_foreground(job);
            } else {
                TextWorker::global().send_background(job);
            }
            reply_rx.recv().context("PDF text worker stopped")??;
        }
        Ok(())
    }
    pub(crate) fn extract_page(
        native: &mupdf::Document,
        index: usize,
        output: &Page,
    ) -> Result<()> {
        let page = native.load_page(index as i32)?;
        Self::extract_loaded(&page, page.bounds()?, output)
    }
    fn extract_loaded(page: &mupdf::Page, bounds: mupdf::Rect, output: &Page) -> Result<()> {
        let rect = |r: mupdf::Rect| Rect {
            x: r.x0 - bounds.x0,
            y: r.y0 - bounds.y0,
            width: r.x1 - r.x0,
            height: r.y1 - r.y0,
        };
        let words = page
            .words(mupdf::TextExtractOptions::default())?
            .into_iter()
            .map(|word| Word {
                text: word.text,
                rect: rect(word.bounds),
            })
            .collect();
        let links = page
            .links()?
            .map(|link| {
                let target = link
                    .dest
                    .map(|dest| {
                        if let mupdf::DestinationKind::XYZ { left, top, .. } = dest.kind {
                            format!(
                                "#{}@{},{}",
                                dest.loc.page_number + 1,
                                left.unwrap_or(0.),
                                top.unwrap_or(0.)
                            )
                        } else {
                            format!("#{}", dest.loc.page_number + 1)
                        }
                    })
                    .unwrap_or(link.uri);
                Link {
                    rect: rect(link.bounds),
                    target,
                }
            })
            .collect();
        output.links.set(links);
        output.words.set(words);
        Ok(())
    }

    pub fn render(&self, page: usize, width: u32, directory: &Path, dark: bool) -> Result<PathBuf> {
        anyhow::ensure!(page < self.pages.len(), "Page out of range");
        std::fs::create_dir_all(directory)?;
        let path = directory.join(format!("{}-{page}-{width}-{dark}.png", self.id));
        if !path.exists() {
            let renderer = crate::raster::Rasterizer::new();
            let rendered = renderer.render(std::sync::Arc::new(self.clone()), page, width, dark)?;
            let mut bytes = rendered.as_bytes(0).context("Empty raster")?.to_vec();
            for pixel in bytes.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
            let size = rendered.size(0);
            image::RgbaImage::from_raw(size.width.0 as u32, size.height.0 as u32, bytes)
                .context("Invalid raster")?
                .save(&path)?;
            prune_cache(directory, &path);
        }
        Ok(path)
    }

    /// Relocate a saved book position by nearby text when EPUB pagination changes.
    pub fn remap_location(
        &self,
        previous: &Self,
        location: &crate::state::Location,
    ) -> crate::state::Location {
        let mut mapped = location.clone();
        mapped.document = self.id.clone();
        let fraction = location.page as f32 / previous.pages.len().max(1) as f32;
        mapped.page = ((fraction * self.pages.len() as f32) as usize).min(self.pages.len() - 1);
        if let Some(old_page) = previous.pages.get(location.page) {
            let y = -location.offset[1] * old_page.width;
            let word = old_page
                .words
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| (a.rect.y - y).abs().total_cmp(&(b.rect.y - y).abs()))
                .map(|(i, _)| i)
                .unwrap_or(0);
            for length in [6, 3, 1] {
                let text = old_page.words[word..(word + length).min(old_page.words.len())]
                    .iter()
                    .map(|w| w.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                if let Some((page, start, _)) = self.find_text_near(&text, fraction) {
                    mapped.page = page;
                    mapped.offset = [
                        0.,
                        -self.pages[page].words[start].rect.y / self.pages[page].width,
                    ];
                    break;
                }
            }
        }
        mapped
    }
    pub fn find_text_near(&self, text: &str, fraction: f32) -> Option<(usize, usize, usize)> {
        let terms: Vec<String> = text.split_whitespace().map(str::to_lowercase).collect();
        if terms.is_empty() || self.pages.is_empty() {
            return None;
        }
        let total = self.pages.len();
        let dist = |page: usize| (page as f32 / total as f32 - fraction).abs();
        let center = (fraction * total as f32)
            .floor()
            .clamp(0., (total - 1) as f32) as usize;
        let mut best: Option<(usize, usize, usize, f32)> = None;
        let mut left = center;
        let mut right = center + 1;
        let mut have_left = true;
        while have_left || right < total {
            let next_page = match (have_left, right < total) {
                (true, true) => {
                    if dist(left) <= dist(right) {
                        let p = left;
                        if left == 0 {
                            have_left = false;
                        } else {
                            left -= 1;
                        }
                        p
                    } else {
                        let p = right;
                        right += 1;
                        p
                    }
                }
                (true, false) => {
                    let p = left;
                    if left == 0 {
                        have_left = false;
                    } else {
                        left -= 1;
                    }
                    p
                }
                (false, true) => {
                    let p = right;
                    right += 1;
                    p
                }
                (false, false) => break,
            };
            let d = dist(next_page);
            if let Some((_, _, _, best_d)) = best
                && d > best_d
            {
                break;
            }
            if let Some(&(start, end)) = self.pages[next_page].find_terms(&terms, true).first() {
                let replace = match best {
                    None => true,
                    Some((best_p, _, _, best_d)) => {
                        d < best_d || (d.total_cmp(&best_d).is_eq() && next_page < best_p)
                    }
                };
                if replace {
                    best = Some((next_page, start, end, d));
                }
            }
        }
        best.map(|(page, start, end, _)| (page, start, end))
    }

    /// Resolve common figure, table, section, equation and bibliography references.
    pub fn smart_target(&self, page: usize, index: usize) -> Option<(usize, usize)> {
        let words = &self.pages.get(page)?.words;
        let word = &words.get(index)?.text;
        let reference = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '.');
        let label = reference.to_lowercase();
        let labels = [
            "figure", "fig.", "fig", "table", "section", "sec.", "equation", "eq.",
        ];
        let (kind, number) = if labels.contains(&label.as_str()) {
            (
                Some(label),
                words
                    .get(index + 1)?
                    .text
                    .trim_matches(|c: char| !c.is_alphanumeric() && c != '.')
                    .trim_end_matches('.')
                    .to_string(),
            )
        } else if index > 0 && labels.contains(&words[index - 1].text.to_lowercase().as_str()) {
            (
                Some(words[index - 1].text.to_lowercase()),
                reference.trim_end_matches('.').to_string(),
            )
        } else if word.starts_with('[') || word.starts_with('(') {
            (
                None,
                word.trim_matches(|c: char| !c.is_ascii_digit()).to_string(),
            )
        } else {
            return None;
        };
        if number.is_empty() {
            return None;
        }
        let bracket = format!("[{number}]");
        let paren = format!("({number})");
        let mut best = None;
        for (p, content) in self.pages.iter().enumerate() {
            for (i, word) in content.words.iter().enumerate() {
                if p == page && i.abs_diff(index) < 3 {
                    continue;
                }
                let matches = if let Some(kind) = &kind {
                    let prefix = kind.trim_end_matches('.');
                    word.text
                        .get(..prefix.len())
                        .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
                        && content.words.get(i + 1).is_some_and(|w| {
                            w.text
                                .trim_matches(|c: char| !c.is_alphanumeric() && c != '.')
                                .trim_end_matches('.')
                                == number
                        })
                } else {
                    word.text == bracket || word.text == paren
                };
                if matches {
                    let line_start =
                        i == 0 || (content.words[i - 1].rect.y - word.rect.y).abs() > 3.;
                    let rank = (!line_start, p.abs_diff(page), p, i);
                    if best.is_none_or(|old| rank < old) {
                        best = Some(rank);
                    }
                }
            }
        }
        best.map(|(_, _, p, i)| (p, i))
    }
}

fn prune_cache(directory: &Path, current: &Path) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    let mut files: Vec<_> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let path = entry.path();
            if path.extension()? != "png" {
                return None;
            }
            let metadata = entry.metadata().ok()?;
            Some((metadata.modified().ok()?, metadata.len(), path))
        })
        .collect();
    let mut bytes: u64 = files.iter().map(|(_, length, _)| length).sum();
    files.sort_unstable();
    for (modified, length, path) in files {
        if bytes <= 256 * 1024 * 1024 {
            break;
        }
        if path != current
            && modified.elapsed().is_ok_and(|age| age.as_secs() > 5)
            && std::fs::remove_file(path).is_ok()
        {
            bytes = bytes.saturating_sub(length);
        }
    }
}

pub fn parse_metadata(xml: &str, pages: &mut [Page]) -> Result<Vec<Outline>> {
    let tree = roxmltree::Document::parse_with_options(
        xml,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    )?;
    let mut outline = vec![];
    for node in tree.descendants().filter(|n| n.has_tag_name("item")) {
        if let Some(page) = node
            .attribute("page")
            .and_then(|s| s.parse::<usize>().ok())
            .and_then(|p| p.checked_sub(1))
            .filter(|p| *p < pages.len())
        {
            outline.push(Outline {
                title: node
                    .children()
                    .filter_map(|child| child.text())
                    .collect::<String>()
                    .trim()
                    .to_string(),
                page,
                position: None,
                depth: node
                    .ancestors()
                    .filter(|n| n.has_tag_name("item"))
                    .count()
                    .saturating_sub(1),
            });
        }
    }
    for node in tree.descendants().filter(|n| n.has_tag_name("page")) {
        let Some(page) = node
            .attribute("number")
            .and_then(|s| s.parse::<usize>().ok())
            .and_then(|p| p.checked_sub(1))
            .and_then(|p| pages.get_mut(p))
        else {
            continue;
        };
        for text in node.children().filter(|n| n.has_tag_name("text")) {
            for anchor in text.descendants().filter(|n| n.has_tag_name("a")) {
                if let Some(target) = anchor.attribute("href") {
                    let number = |key| {
                        text.attribute(key)
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(0.)
                    };
                    page.links.push(Link {
                        target: target.to_string(),
                        rect: Rect {
                            x: number("left"),
                            y: number("top"),
                            width: number("width"),
                            height: number("height"),
                        },
                    });
                }
            }
        }
    }
    Ok(outline)
}

pub fn parse_bbox(xml: &str) -> Result<Vec<Page>> {
    let tree = roxmltree::Document::parse_with_options(
        xml,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    )?;
    let number = |node: roxmltree::Node<'_, '_>, name| -> Result<f32> {
        node.attribute(name)
            .with_context(|| format!("Missing {name}"))?
            .parse()
            .context("Invalid PDF coordinate")
    };
    tree.descendants()
        .filter(|n| n.has_tag_name("page"))
        .map(|node| {
            let width = number(node, "width")?;
            let height = number(node, "height")?;
            anyhow::ensure!(width > 0. && height > 0., "Invalid page size");
            let words = node
                .descendants()
                .filter(|n| n.has_tag_name("word"))
                .map(|word| {
                    let x = number(word, "xMin")?;
                    let y = number(word, "yMin")?;
                    Ok(Word {
                        text: word.text().unwrap_or_default().into(),
                        rect: Rect {
                            x,
                            y,
                            width: number(word, "xMax")? - x,
                            height: number(word, "yMax")? - y,
                        },
                    })
                })
                .collect::<Result<_>>()?;
            Ok(Page {
                width,
                height,
                words,
                links: vec![].into(),
                text_index: SharedTextIndex::default(),
            })
        })
        .collect()
}
