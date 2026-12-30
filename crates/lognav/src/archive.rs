use crate::detect::{
    has_gz_magic, has_zip_magic, is_binary_path, is_gz_path, is_skipped_folder, is_source_path,
    is_zip_path, sniff_is_binary,
};
use crate::framer::{stream_records, PrefixReader, StreamOutcome};
use crate::model::{Record, SkippedCounts};
use flate2::read::MultiGzDecoder;
use flate2::Crc;
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Cursor, Read};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use walkdir::WalkDir;
use zip::ZipArchive;

pub const MAX_ENTRIES_PER_ARCHIVE: usize = 4_096;
pub const MAX_BYTES_PER_ENTRY: u64 = 256 * 1024 * 1024; // 256 MiB
pub const MAX_BYTES_PER_RUN: u64 = 2 * 1024 * 1024 * 1024; // 2 GiB
pub const MAX_NESTING_DEPTH: usize = 2;
pub const RATIO_CHECK_MIN_INFLATED: u64 = 1024 * 1024; // 1 MiB
pub const MAX_COMPRESSION_RATIO: f64 = 200.0;
const MAX_NESTED_ZIP_RAM: u64 = 32 * 1024 * 1024; // 32 MiB cap for zip-inside-zip
/// Stream name of piped input: `stdin:42` works as a handle while the same input is piped in.
pub const STDIN_STREAM: &str = "stdin";
const PEEK_LEN: usize = 8 * 1024;

#[derive(Debug, Default)]
pub struct WalkSummary {
    pub streams: usize,
    pub total_bytes: u64,
    pub skipped: SkippedCounts,
    pub first_corrupt: Option<String>,
    pub partial_reasons: Vec<String>,
}

#[derive(Debug)]
pub struct RunGuard {
    pub total_bytes_run: Arc<AtomicU64>,
    pub max_bytes_run: u64,
}

impl Default for RunGuard {
    fn default() -> Self {
        Self {
            total_bytes_run: Arc::new(AtomicU64::new(0)),
            max_bytes_run: MAX_BYTES_PER_RUN,
        }
    }
}

/// Tracks compressed bytes read from an underlying stream so `GuardedReader` can check ratio.
pub struct CompressedCounter<R> {
    inner: R,
    compressed_bytes: Arc<AtomicU64>,
}

impl<R: Read> CompressedCounter<R> {
    pub fn new(inner: R, compressed_bytes: Arc<AtomicU64>) -> Self {
        Self {
            inner,
            compressed_bytes,
        }
    }
}

impl<R: Read> Read for CompressedCounter<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.compressed_bytes.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// Safety-capped reader enforcing per-entry cap, per-run cap, and compression ratio guard.
/// Also computes streaming CRC32 + exact inflated byte count.
pub struct GuardedReader<R> {
    inner: R,
    entry_bytes: u64,
    max_entry_bytes: u64,
    run_bytes: Arc<AtomicU64>,
    max_run_bytes: u64,
    compressed_bytes: Option<Arc<AtomicU64>>,
    fixed_compressed_size: Option<u64>,
    crc: Crc,
    pub hit_limit: Option<String>,
}

impl<R: Read> GuardedReader<R> {
    pub fn new(
        inner: R,
        run_guard: &RunGuard,
        compressed_bytes: Option<Arc<AtomicU64>>,
        fixed_compressed_size: Option<u64>,
    ) -> Self {
        Self {
            inner,
            entry_bytes: 0,
            max_entry_bytes: MAX_BYTES_PER_ENTRY,
            run_bytes: Arc::clone(&run_guard.total_bytes_run),
            max_run_bytes: run_guard.max_bytes_run,
            compressed_bytes,
            fixed_compressed_size,
            crc: Crc::new(),
            hit_limit: None,
        }
    }

    pub fn bytes_read(&self) -> u64 {
        self.entry_bytes
    }

    pub fn crc32(&self) -> u32 {
        self.crc.sum()
    }
}

impl<R: Read> Read for GuardedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.hit_limit.is_some() {
            return Ok(0);
        }
        if self.entry_bytes >= self.max_entry_bytes {
            self.hit_limit = Some("per-entry 256MiB cap".to_string());
            return Ok(0);
        }
        let cur_run = self.run_bytes.load(Ordering::Relaxed);
        if cur_run >= self.max_run_bytes {
            self.hit_limit = Some("per-run 2GiB cap".to_string());
            return Ok(0);
        }

        let max_here = (self.max_entry_bytes - self.entry_bytes)
            .min(self.max_run_bytes - cur_run)
            .min(buf.len() as u64) as usize;
        if max_here == 0 {
            self.hit_limit = Some("byte cap".to_string());
            return Ok(0);
        }

        let n = self.inner.read(&mut buf[..max_here])?;
        if n == 0 {
            return Ok(0);
        }

        self.entry_bytes += n as u64;
        self.run_bytes.fetch_add(n as u64, Ordering::Relaxed);
        self.crc.update(&buf[..n]);

        // Compression ratio guard after 1 MiB inflated
        if self.entry_bytes >= RATIO_CHECK_MIN_INFLATED {
            let comp = self
                .compressed_bytes
                .as_ref()
                .map(|c| c.load(Ordering::Relaxed))
                .or(self.fixed_compressed_size);
            if let Some(c) = comp {
                let denom = c.max(1) as f64;
                if (self.entry_bytes as f64) / denom > MAX_COMPRESSION_RATIO {
                    self.hit_limit = Some("compression ratio >200x".to_string());
                    return Ok(0);
                }
            }
        }

        Ok(n)
    }
}

#[derive(Debug, Default)]
pub struct DedupeState {
    pub enabled: bool,
    pub seen_crc: HashSet<(u64, u32)>,
    pub seen_sizes: HashSet<u64>,
    pub seen_raw_sig: HashSet<(u64, u64)>,
}

impl DedupeState {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            ..Default::default()
        }
    }

    pub fn record_stream(&mut self, size: u64, crc32: u32) {
        if self.enabled && size > 0 {
            self.seen_sizes.insert(size);
            self.seen_crc.insert((size, crc32));
        }
    }

    pub fn is_seen_crc(&self, size: u64, crc32: u32) -> bool {
        self.enabled && size > 0 && self.seen_crc.contains(&(size, crc32))
    }
}

/// `.env`, `id_rsa`, `credentials.json` and the like, also when compressed.
fn is_credential_file(path: &str) -> bool {
    ::redact::is_secret_file(path.strip_suffix(".gz").unwrap_or(path))
}

/// The same, or a loose manifest with a Kubernetes `Secret` in it.
fn is_credential_source(path: &str) -> bool {
    let manifest = [".yaml", ".yml"].iter().any(|e| path.ends_with(e));
    is_credential_file(path)
        || (manifest
            && std::fs::read_to_string(path).is_ok_and(|s| ::redact::is_secret_source(path, &s)))
}

/// Validate that all input paths exist (excluding `-` for stdin). Returns error message on first missing path.
pub fn validate_input_paths(paths: &[String]) -> Result<(), String> {
    for p in paths {
        if p == "-" {
            continue;
        }
        if !Path::new(p).exists() {
            return Err(format!("path not found: {p}"));
        }
    }
    Ok(())
}

/// Discover files deterministically. Within each directory, loose files come BEFORE archives
/// so loose-file CRC32s are registered first and duplicate ZIP entries are skipped without inflating!
/// Only what a walk finds is filtered; a path given by name is always read.
fn collect_input_files(paths: &[String], skipped: &mut SkippedCounts) -> Vec<InputItem> {
    let mut items = Vec::new();
    for raw in paths {
        if raw == "-" {
            items.push(InputItem::Stdin);
            continue;
        }
        let path = PathBuf::from(raw);
        if path.is_file() {
            items.push(InputItem::File(path));
        } else if path.is_dir() {
            let mut loose = Vec::new();
            let mut archives = Vec::new();
            let mut sources = 0;
            for entry in WalkDir::new(&path)
                .follow_links(false)
                .sort_by_file_name()
                .into_iter()
                .filter_entry(|e| {
                    let skip =
                        e.depth() > 0 && e.file_type().is_dir() && is_skipped_folder(e.path());
                    skipped.folders += usize::from(skip);
                    !skip
                })
                .filter_map(Result::ok)
            {
                if !entry.file_type().is_file() {
                    continue;
                }
                if is_source_path(entry.path()) {
                    sources += 1;
                    continue;
                }
                let p = entry.into_path();
                let s = p.to_string_lossy();
                if is_zip_path(&s) || is_gz_path(&s) {
                    archives.push(InputItem::File(p));
                } else {
                    loose.push(InputItem::File(p));
                }
            }
            skipped.source += sources;
            items.extend(loose);
            items.extend(archives);
        }
    }
    items
}

enum InputItem {
    Stdin,
    File(PathBuf),
}

/// Walk all input paths (files, dirs, zips, gzs, nested zip->gz, stdin) and stream framed records.
pub fn walk_streams<F>(
    paths: &[String],
    dedupe_enabled: bool,
    full_mode: bool,
    mut cb: F,
) -> io::Result<WalkSummary>
where
    F: FnMut(Record) -> ControlFlow<()>,
{
    let mut summary = WalkSummary::default();
    let items = collect_input_files(paths, &mut summary.skipped);
    let mut dedupe = DedupeState::new(dedupe_enabled);
    let run_guard = RunGuard::default();

    for item in items {
        if run_guard.total_bytes_run.load(Ordering::Relaxed) >= run_guard.max_bytes_run {
            summary.skipped.partial += 1;
            summary.partial_reasons.push("per-run 2GiB cap".to_string());
            break;
        }
        match item {
            InputItem::Stdin => {
                let stdin = io::stdin();
                let lock = stdin.lock();
                if process_plain_reader(
                    STDIN_STREAM,
                    lock,
                    0,
                    &run_guard,
                    &mut dedupe,
                    full_mode,
                    &mut summary,
                    &mut cb,
                )?
                .is_break()
                {
                    break;
                }
            }
            InputItem::File(path) => {
                let display = path.to_string_lossy().to_string();
                if is_credential_source(&display) {
                    summary.skipped.secret += 1;
                    continue;
                }
                if is_binary_path(&display) {
                    summary.skipped.binary += 1;
                    continue;
                }

                let meta = match std::fs::metadata(&path) {
                    Ok(m) => m,
                    Err(_) => {
                        summary.skipped.partial += 1;
                        continue;
                    }
                };
                let file_len = meta.len();

                // Peek first bytes to detect zip/gz magic even without extension
                let mut file = match File::open(&path) {
                    Ok(f) => f,
                    Err(_) => {
                        summary.skipped.partial += 1;
                        continue;
                    }
                };
                let mut magic = [0u8; 4];
                let mn = read_exact_or_eof(&mut file, &mut magic)?;

                if is_zip_path(&display) || has_zip_magic(&magic[..mn]) {
                    drop(file);
                    if process_zip_file(
                        &path,
                        &display,
                        1,
                        &run_guard,
                        &mut dedupe,
                        full_mode,
                        &mut summary,
                        &mut cb,
                    )?
                    .is_break()
                    {
                        break;
                    }
                    continue;
                }

                if is_gz_path(&display) || has_gz_magic(&magic[..mn]) {
                    // Check compressed-file dedupe for identical .gz files
                    if dedupe.enabled && file_len > 0 {
                        let sig = compute_file_prefix_hash(&path, file_len)?;
                        if !dedupe.seen_raw_sig.insert(sig) {
                            summary.skipped.dup += 1;
                            continue;
                        }
                    }
                    let full_reader = PrefixReader::new(magic[..mn].to_vec(), file);
                    let comp_counter = Arc::new(AtomicU64::new(0));
                    let counted = CompressedCounter::new(full_reader, Arc::clone(&comp_counter));
                    let gz = MultiGzDecoder::new(counted);
                    let guarded = GuardedReader::new(gz, &run_guard, Some(comp_counter), None);
                    if process_guarded_stream(
                        &display,
                        guarded,
                        &mut dedupe,
                        full_mode,
                        &mut summary,
                        &mut cb,
                    )?
                    .is_break()
                    {
                        break;
                    }
                    continue;
                }

                // Loose regular file: fast pre-check if exact size was already seen
                if dedupe.enabled && file_len > 0 && dedupe.seen_sizes.contains(&file_len) {
                    let crc = compute_file_crc32(&path)?;
                    if dedupe.is_seen_crc(file_len, crc) {
                        summary.skipped.dup += 1;
                        continue;
                    }
                }

                let full_reader = PrefixReader::new(magic[..mn].to_vec(), file);
                if process_plain_reader(
                    &display,
                    full_reader,
                    0,
                    &run_guard,
                    &mut dedupe,
                    full_mode,
                    &mut summary,
                    &mut cb,
                )?
                .is_break()
                {
                    break;
                }
            }
        }
    }

    Ok(summary)
}

#[allow(clippy::too_many_arguments)]
fn process_plain_reader<R: Read, F>(
    stream_name: &str,
    reader: R,
    _depth: usize,
    run_guard: &RunGuard,
    dedupe: &mut DedupeState,
    full_mode: bool,
    summary: &mut WalkSummary,
    cb: &mut F,
) -> io::Result<ControlFlow<()>>
where
    F: FnMut(Record) -> ControlFlow<()>,
{
    let guarded = GuardedReader::new(reader, run_guard, None, None);
    process_guarded_stream(stream_name, guarded, dedupe, full_mode, summary, cb)
}

fn process_guarded_stream<R: Read, F>(
    stream_name: &str,
    mut guarded: GuardedReader<R>,
    dedupe: &mut DedupeState,
    full_mode: bool,
    summary: &mut WalkSummary,
    cb: &mut F,
) -> io::Result<ControlFlow<()>>
where
    F: FnMut(Record) -> ControlFlow<()>,
{
    let mut peek = vec![0u8; PEEK_LEN];
    let n = read_exact_or_eof(&mut guarded, &mut peek)?;
    peek.truncate(n);

    if peek.is_empty() {
        return Ok(ControlFlow::Continue(()));
    }

    if sniff_is_binary(&peek, stream_name) {
        summary.skipped.binary += 1;
        return Ok(ControlFlow::Continue(()));
    }

    let mut stopped = false;
    let outcome: StreamOutcome = stream_records(stream_name, peek, &mut guarded, full_mode, |r| {
        let cf = cb(r);
        if cf.is_break() {
            stopped = true;
        }
        cf
    })?;

    // Drain any unread bytes ONLY if we didn't stop early, so CRC32 is exact for dedupe
    let bytes = guarded.bytes_read();
    summary.streams += 1;
    summary.total_bytes += bytes;
    summary.skipped.corrupt += outcome.corrupt_records;
    if summary.first_corrupt.is_none() {
        summary.first_corrupt = outcome.first_corrupt;
    }

    if let Some(reason) = guarded.hit_limit {
        summary.skipped.partial += 1;
        summary
            .partial_reasons
            .push(format!("{stream_name}: {reason}"));
    } else if outcome.partial {
        summary.skipped.partial += 1;
    } else if !stopped {
        dedupe.record_stream(bytes, guarded.crc32());
    }

    if stopped {
        Ok(ControlFlow::Break(()))
    } else {
        Ok(ControlFlow::Continue(()))
    }
}

#[allow(clippy::too_many_arguments)]
fn process_zip_file<F>(
    path: &Path,
    display_prefix: &str,
    depth: usize,
    run_guard: &RunGuard,
    dedupe: &mut DedupeState,
    full_mode: bool,
    summary: &mut WalkSummary,
    cb: &mut F,
) -> io::Result<ControlFlow<()>>
where
    F: FnMut(Record) -> ControlFlow<()>,
{
    let file = match File::open(path) {
        Ok(f) => f,
        Err(_) => {
            summary.skipped.partial += 1;
            return Ok(ControlFlow::Continue(()));
        }
    };
    process_zip_archive(
        file,
        display_prefix,
        depth,
        run_guard,
        dedupe,
        full_mode,
        summary,
        cb,
    )
}

#[allow(clippy::too_many_arguments)]
fn process_zip_archive<R: Read + io::Seek, F>(
    reader: R,
    display_prefix: &str,
    depth: usize,
    run_guard: &RunGuard,
    dedupe: &mut DedupeState,
    full_mode: bool,
    summary: &mut WalkSummary,
    cb: &mut F,
) -> io::Result<ControlFlow<()>>
where
    F: FnMut(Record) -> ControlFlow<()>,
{
    let mut archive = match ZipArchive::new(reader) {
        Ok(a) => a,
        Err(_) => {
            summary.skipped.corrupt += 1;
            return Ok(ControlFlow::Continue(()));
        }
    };

    let total_entries = archive.len();
    let cap_entries = total_entries.min(MAX_ENTRIES_PER_ARCHIVE);
    if total_entries > MAX_ENTRIES_PER_ARCHIVE {
        summary.skipped.partial += 1;
        summary.partial_reasons.push(format!(
            "{display_prefix}: >{MAX_ENTRIES_PER_ARCHIVE} entries"
        ));
    }

    for i in 0..cap_entries {
        if run_guard.total_bytes_run.load(Ordering::Relaxed) >= run_guard.max_bytes_run {
            summary.skipped.partial += 1;
            summary.partial_reasons.push("per-run 2GiB cap".to_string());
            return Ok(ControlFlow::Break(()));
        }

        let entry = match archive.by_index(i) {
            Ok(e) => e,
            Err(_) => {
                summary.skipped.corrupt += 1;
                continue;
            }
        };

        if entry.is_dir() {
            continue;
        }

        let member_name = entry.name().to_string();
        let entry_uncompressed = entry.size();
        let entry_compressed = entry.compressed_size();
        let entry_crc = entry.crc32();

        if is_credential_file(&member_name) {
            summary.skipped.secret += 1;
            continue;
        }

        // 1. Skip binary extensions BEFORE inflating a single byte!
        if is_binary_path(&member_name) {
            summary.skipped.binary += 1;
            continue;
        }

        // 2. Skip obvious zip bombs from central directory metadata before inflating
        if entry_uncompressed > MAX_BYTES_PER_ENTRY {
            summary.skipped.partial += 1;
            summary.partial_reasons.push(format!(
                "{display_prefix}!{member_name}: exceeds 256MiB cap"
            ));
            continue;
        }
        if entry_uncompressed >= RATIO_CHECK_MIN_INFLATED
            && entry_compressed > 0
            && (entry_uncompressed as f64 / entry_compressed as f64) > MAX_COMPRESSION_RATIO
        {
            summary.skipped.partial += 1;
            summary
                .partial_reasons
                .push(format!("{display_prefix}!{member_name}: ratio >200x"));
            continue;
        }

        // 3. Deduplicate using ZIP central directory (size, crc32) BEFORE inflating!
        if dedupe.is_seen_crc(entry_uncompressed, entry_crc) {
            summary.skipped.dup += 1;
            continue;
        }

        let stream_name = format!("{display_prefix}!{member_name}");

        // Nested `.gz` inside `.zip` (depth + 1 <= MAX_NESTING_DEPTH)
        if is_gz_path(&member_name) {
            if depth >= MAX_NESTING_DEPTH {
                summary.skipped.partial += 1;
                continue;
            }
            // Register the compressed .gz member CRC so duplicate zipped .gz members skip before inflating
            dedupe.record_stream(entry_uncompressed, entry_crc);

            let comp_counter = Arc::new(AtomicU64::new(0));
            let counted = CompressedCounter::new(entry, Arc::clone(&comp_counter));
            let gz = MultiGzDecoder::new(counted);
            let guarded = GuardedReader::new(gz, run_guard, Some(comp_counter), None);
            if process_guarded_stream(&stream_name, guarded, dedupe, full_mode, summary, cb)?
                .is_break()
            {
                return Ok(ControlFlow::Break(()));
            }
            continue;
        }

        // Nested `.zip` inside `.zip` (depth + 1 <= MAX_NESTING_DEPTH, bounded to 32 MiB)
        if is_zip_path(&member_name) {
            if depth >= MAX_NESTING_DEPTH || entry_uncompressed > MAX_NESTED_ZIP_RAM {
                summary.skipped.partial += 1;
                continue;
            }
            dedupe.record_stream(entry_uncompressed, entry_crc);
            let mut inner_bytes = Vec::with_capacity(entry_uncompressed.min(1024 * 1024) as usize);
            let mut guarded_zip =
                GuardedReader::new(entry, run_guard, None, Some(entry_compressed.max(1)));
            guarded_zip.max_entry_bytes = MAX_NESTED_ZIP_RAM;
            if guarded_zip.read_to_end(&mut inner_bytes).is_err() || guarded_zip.hit_limit.is_some()
            {
                summary.skipped.partial += 1;
                continue;
            }
            if process_zip_archive(
                Cursor::new(inner_bytes),
                &stream_name,
                depth + 1,
                run_guard,
                dedupe,
                full_mode,
                summary,
                cb,
            )?
            .is_break()
            {
                return Ok(ControlFlow::Break(()));
            }
            continue;
        }

        // Normal zip member: peek first 4 bytes in case it's gzipped without .gz extension
        let mut entry_reader = entry;
        let mut head = [0u8; 4];
        let hn = read_exact_or_eof(&mut entry_reader, &mut head)?;
        if hn == 0 {
            continue;
        }

        if has_gz_magic(&head[..hn]) && depth < MAX_NESTING_DEPTH {
            dedupe.record_stream(entry_uncompressed, entry_crc);
            let pref = PrefixReader::new(head[..hn].to_vec(), entry_reader);
            let comp_counter = Arc::new(AtomicU64::new(0));
            let counted = CompressedCounter::new(pref, Arc::clone(&comp_counter));
            let gz = MultiGzDecoder::new(counted);
            let guarded = GuardedReader::new(gz, run_guard, Some(comp_counter), None);
            if process_guarded_stream(&stream_name, guarded, dedupe, full_mode, summary, cb)?
                .is_break()
            {
                return Ok(ControlFlow::Break(()));
            }
            continue;
        }

        let pref = PrefixReader::new(head[..hn].to_vec(), entry_reader);
        let guarded = GuardedReader::new(pref, run_guard, None, Some(entry_compressed.max(1)));
        if process_guarded_stream(&stream_name, guarded, dedupe, full_mode, summary, cb)?.is_break()
        {
            return Ok(ControlFlow::Break(()));
        }
    }

    Ok(ControlFlow::Continue(()))
}

/// Stream a single target handle spec (supports `path`, `archive.zip!member`, `archive.zip!member.gz`, `a.zip!b.zip!c.log`).
pub fn stream_single_spec<F>(
    spec: &str,
    full_mode: bool,
    mut cb: F,
) -> Result<StreamOutcome, String>
where
    F: FnMut(Record) -> ControlFlow<()>,
{
    let parts: Vec<&str> = spec.split('!').collect();
    let root_path = Path::new(parts[0]);
    if let Some(name) = parts.iter().find(|p| is_credential_source(p)) {
        return Err(format!(
            "{name} is a credential file; lognav does not print it"
        ));
    }
    let run_guard = RunGuard::default();
    if !root_path.exists() && spec == STDIN_STREAM {
        let mut guarded = GuardedReader::new(io::stdin().lock(), &run_guard, None, None);
        let mut peek = vec![0u8; PEEK_LEN];
        let pn = read_exact_or_eof(&mut guarded, &mut peek).map_err(|e| e.to_string())?;
        peek.truncate(pn);
        return stream_records(spec, peek, &mut guarded, full_mode, &mut cb)
            .map_err(|e| e.to_string());
    }
    if !root_path.exists() {
        return Err(format!("path not found: {}", parts[0]));
    }

    if parts.len() == 1 {
        let mut file = File::open(root_path).map_err(|e| format!("open {}: {e}", parts[0]))?;
        let mut head = [0u8; 4];
        let hn = read_exact_or_eof(&mut file, &mut head).map_err(|e| e.to_string())?;
        let pref = PrefixReader::new(head[..hn].to_vec(), file);
        if is_gz_path(parts[0]) || has_gz_magic(&head[..hn]) {
            let comp = Arc::new(AtomicU64::new(0));
            let counted = CompressedCounter::new(pref, Arc::clone(&comp));
            let gz = MultiGzDecoder::new(counted);
            let mut guarded = GuardedReader::new(gz, &run_guard, Some(comp), None);
            let mut peek = vec![0u8; PEEK_LEN];
            let pn = read_exact_or_eof(&mut guarded, &mut peek).map_err(|e| e.to_string())?;
            peek.truncate(pn);
            return stream_records(spec, peek, &mut guarded, full_mode, &mut cb)
                .map_err(|e| e.to_string());
        } else {
            let mut guarded = GuardedReader::new(pref, &run_guard, None, None);
            let mut peek = vec![0u8; PEEK_LEN];
            let pn = read_exact_or_eof(&mut guarded, &mut peek).map_err(|e| e.to_string())?;
            peek.truncate(pn);
            return stream_records(spec, peek, &mut guarded, full_mode, &mut cb)
                .map_err(|e| e.to_string());
        }
    }

    // Archive handle: `zip!member` or `zip!inner.zip!member` or `zip!member.gz`
    let file = File::open(root_path).map_err(|e| format!("open {}: {e}", parts[0]))?;
    stream_from_zip_chain(file, spec, &parts[1..], &run_guard, full_mode, &mut cb)
}

fn stream_from_zip_chain<R: Read + io::Seek, F>(
    reader: R,
    full_spec: &str,
    remaining_parts: &[&str],
    run_guard: &RunGuard,
    full_mode: bool,
    cb: &mut F,
) -> Result<StreamOutcome, String>
where
    F: FnMut(Record) -> ControlFlow<()>,
{
    let mut archive = ZipArchive::new(reader).map_err(|e| format!("invalid zip archive: {e}"))?;
    let member_name = remaining_parts[0];
    let mut entry = archive
        .by_name(member_name)
        .map_err(|_| format!("archive member not found: {member_name}"))?;

    if remaining_parts.len() > 1 {
        let mut buf = Vec::new();
        let mut guarded = GuardedReader::new(entry, run_guard, None, None);
        guarded.max_entry_bytes = MAX_NESTED_ZIP_RAM;
        guarded.read_to_end(&mut buf).map_err(|e| e.to_string())?;
        return stream_from_zip_chain(
            Cursor::new(buf),
            full_spec,
            &remaining_parts[1..],
            run_guard,
            full_mode,
            cb,
        );
    }

    let mut head = [0u8; 4];
    let hn = read_exact_or_eof(&mut entry, &mut head).map_err(|e| e.to_string())?;
    let pref = PrefixReader::new(head[..hn].to_vec(), entry);

    if is_gz_path(member_name) || has_gz_magic(&head[..hn]) {
        let comp = Arc::new(AtomicU64::new(0));
        let counted = CompressedCounter::new(pref, Arc::clone(&comp));
        let gz = MultiGzDecoder::new(counted);
        let mut guarded = GuardedReader::new(gz, run_guard, Some(comp), None);
        let mut peek = vec![0u8; PEEK_LEN];
        let pn = read_exact_or_eof(&mut guarded, &mut peek).map_err(|e| e.to_string())?;
        peek.truncate(pn);
        stream_records(full_spec, peek, &mut guarded, full_mode, cb).map_err(|e| e.to_string())
    } else {
        let mut guarded = GuardedReader::new(pref, run_guard, None, None);
        let mut peek = vec![0u8; PEEK_LEN];
        let pn = read_exact_or_eof(&mut guarded, &mut peek).map_err(|e| e.to_string())?;
        peek.truncate(pn);
        stream_records(full_spec, peek, &mut guarded, full_mode, cb).map_err(|e| e.to_string())
    }
}

fn read_exact_or_eof<R: Read>(r: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        match r.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(total)
}

fn compute_file_crc32(path: &Path) -> io::Result<u32> {
    let mut file = File::open(path)?;
    let mut crc = Crc::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        crc.update(&buf[..n]);
    }
    Ok(crc.sum())
}

fn compute_file_prefix_hash(path: &Path, len: u64) -> io::Result<(u64, u64)> {
    let mut file = File::open(path)?;
    let mut buf = [0u8; 4096];
    let n = read_exact_or_eof(&mut file, &mut buf)?;
    // FNV-1a 64-bit
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in &buf[..n] {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    Ok((len, hash))
}
