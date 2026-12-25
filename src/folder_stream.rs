use crate::core::make_short_id;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;
use tar::{Archive, Builder, EntryType, Header};

pub const ZSTD_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];
pub const ZSTD_DEFAULT_LEVEL: i32 = 2;
pub const IO_BUF_SIZE: usize = 1024 * 1024; // 1MB streaming buffer

const DISK_CHECK_INTERVAL: u64 = 16 * 1024 * 1024; // Check free space every 16MB written
const MAX_TAR_DEPTH: usize = 128;
const AUTO_MAX_ENTRIES: usize = 1000;
const AUTO_MAX_SAMPLE_FILES: usize = 8;
const AUTO_SAMPLE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompressionMode {
    #[default]
    Auto,
    Off,
    On,
}

impl CompressionMode {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "on" | "true" | "1" | "zstd" | "yes" => Self::On,
            "off" | "false" | "0" | "none" | "no" => Self::Off,
            _ => Self::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Off => "off",
            Self::On => "on",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FolderStats {
    pub file_count: u64,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderTransferResult {
    pub stored_name: String,
    pub display_name: String,
    pub total_bytes: u64,
    pub file_count: u64,
}

#[derive(Debug, Default)]
pub struct StreamProgress {
    pub bytes: AtomicU64,
    pub files: AtomicU64,
}

impl StreamProgress {
    pub fn add_bytes(&self, n: u64) {
        self.bytes.fetch_add(n, Ordering::Relaxed);
    }

    pub fn inc_files(&self) {
        self.files.fetch_add(1, Ordering::Relaxed);
    }
}

/// Returns true for temporary transfer artifacts that must never be streamed or listed.
fn is_temp_artifact_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".part") || lower.ends_with(".part_dir")
}

fn is_illegal_windows_char(c: char) -> bool {
    matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || (c as u32) < 0x20
}

fn is_windows_reserved_name(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or(segment);
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Sanitizes a single folder name into a safe cross-platform segment (never empty, never reserved).
fn sanitize_segment(name: &str, fallback: &str) -> String {
    let base = name
        .rsplit(['/', '\\'])
        .find(|s| !s.is_empty())
        .unwrap_or(fallback);
    let cleaned: String = base
        .chars()
        .map(|c| if is_illegal_windows_char(c) { '_' } else { c })
        .collect();
    let trimmed = cleaned.trim_matches(|c| c == ' ' || c == '.');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return fallback.to_string();
    }
    if is_windows_reserved_name(trimmed) {
        return format!("_{trimmed}");
    }
    trimmed.to_string()
}

/// Generates a unique folder name inside `dir` without splitting on `.`
/// (`folder` -> `folder_1`, `my.proj` -> `my.proj_1`).
fn unique_folder_path(dir: &Path, base_name: &str) -> (String, PathBuf) {
    let mut stored_name = base_name.to_string();
    let mut dest = dir.join(&stored_name);
    let mut counter = 1u32;
    while dest.exists() {
        stored_name = format!("{base_name}_{counter}");
        dest = dir.join(&stored_name);
        counter = counter.saturating_add(1);
    }
    (stored_name, dest)
}

fn ensure_source_dir(dir: &Path) -> Result<(), String> {
    let meta = fs::metadata(dir).map_err(|e| format!("无法读取源文件夹: {e}"))?;
    if !meta.is_dir() {
        return Err("指定路径不是文件夹".to_string());
    }
    Ok(())
}

fn sorted_dir_entries(dir: &Path) -> Result<Vec<(String, PathBuf, fs::Metadata)>, String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("读取目录失败 {}: {e}", dir.display()))?;
    let mut out = Vec::new();
    for entry_res in entries {
        let entry = entry_res.map_err(|e| format!("遍历目录项失败: {e}"))?;
        let path = entry.path();
        let sym_meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        // Strictly skip symlinks / reparse points to prevent escapes and directory cycles.
        if sym_meta.file_type().is_symlink() {
            continue;
        }
        let Some(name_os) = path.file_name() else {
            continue;
        };
        let name = name_os.to_string_lossy().to_string();
        if name.is_empty() || is_temp_artifact_name(&name) {
            continue;
        }
        out.push((name, path, sym_meta));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn file_mtime_secs(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn scan_folder_stats(dir: &Path) -> FolderStats {
    let mut stats = FolderStats::default();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(entries) = fs::read_dir(&cur) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let ft = meta.file_type();
            if ft.is_symlink() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if is_temp_artifact_name(name) {
                continue;
            }
            if ft.is_dir() {
                stack.push(path);
            } else if ft.is_file() {
                stats.file_count = stats.file_count.saturating_add(1);
                stats.total_bytes = stats.total_bytes.saturating_add(meta.len());
            }
        }
    }
    stats
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExtClass {
    Compressible,
    Incompressible,
    Unknown,
}

fn classify_filename(name: &str, ext: Option<&str>) -> ExtClass {
    if let Some(ext) = ext {
        match ext.to_ascii_lowercase().as_str() {
            // Text, code, config, logs, structured documents
            "txt" | "md" | "markdown" | "json" | "jsonl" | "ndjson" | "xml" | "csv" | "tsv"
            | "log" | "sql" | "rs" | "js" | "mjs" | "cjs" | "ts" | "mts" | "cts" | "jsx"
            | "tsx" | "py" | "pyi" | "java" | "kt" | "kts" | "c" | "h" | "cpp" | "cc" | "cxx"
            | "hpp" | "hh" | "cs" | "go" | "rb" | "php" | "swift" | "scala" | "html" | "htm"
            | "css" | "scss" | "sass" | "less" | "vue" | "svelte" | "yaml" | "yml" | "toml"
            | "ini" | "cfg" | "conf" | "env" | "sh" | "bash" | "zsh" | "bat" | "cmd" | "ps1"
            | "gradle" | "properties" | "cmake" | "svg" | "tex" | "rst" | "diff" | "patch"
            | "proto" | "graphql" | "gql" | "lock" | "sum" | "asm" | "lua" | "r" | "pl"
            | "ex" | "exs" | "erl" | "hs" | "ml" | "zig" | "nim" | "dart" | "glsl" | "hlsl"
            | "wgsl" | "tf" | "hcl" => return ExtClass::Compressible,

            // Already-compressed media, archives, installers, binaries
            "mp4" | "mkv" | "mov" | "avi" | "wmv" | "flv" | "webm" | "m4v" | "mpg" | "mpeg"
            | "3gp" | "jpg" | "jpeg" | "png" | "webp" | "gif" | "avif" | "heic" | "heif"
            | "jxl" | "mp3" | "aac" | "m4a" | "ogg" | "opus" | "flac" | "wma" | "zip" | "7z"
            | "rar" | "gz" | "tgz" | "zst" | "zstd" | "xz" | "txz" | "bz2" | "tbz2" | "lz4"
            | "br" | "cab" | "pdf" | "docx" | "xlsx" | "pptx" | "odt" | "ods" | "odp" | "epub"
            | "apk" | "aab" | "ipa" | "jar" | "war" | "whl" | "exe" | "dll" | "so" | "dylib"
            | "msi" | "dmg" | "bin" | "iso" | "img" | "vhd" | "vhdx" | "vmdk" | "qcow2"
            | "woff2" => return ExtClass::Incompressible,

            _ => {}
        }
    }

    match name.to_ascii_lowercase().as_str() {
        "makefile" | "dockerfile" | "readme" | "license" | "changelog" | "notice"
        | ".gitignore" | ".gitattributes" | ".editorconfig" | ".env" | ".dockerignore" => {
            ExtClass::Compressible
        }
        _ => ExtClass::Unknown,
    }
}

fn sample_is_compressible(path: &Path) -> Option<bool> {
    let mut f = File::open(path).ok()?;
    let mut buf = vec![0u8; AUTO_SAMPLE_BYTES];
    let mut filled = 0usize;
    while filled < buf.len() {
        match f.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(_) => return None,
        }
    }
    if filled < 64 {
        return None;
    }
    let sample = &buf[..filled];
    let compressed = zstd::bulk::compress(sample, 1).ok()?;
    Some(compressed.len() * 100 < sample.len() * 85)
}

pub fn should_compress_folder(dir: &Path, mode: CompressionMode) -> bool {
    match mode {
        CompressionMode::Off => return false,
        CompressionMode::On => return true,
        CompressionMode::Auto => {}
    }

    let mut compressible_bytes: u64 = 0;
    let mut incompressible_bytes: u64 = 0;
    let mut inspected_entries: usize = 0;
    let mut sampled_unknowns: usize = 0;
    let mut stack = vec![dir.to_path_buf()];

    'walk: while let Some(cur) = stack.pop() {
        let Ok(entries) = fs::read_dir(&cur) else {
            continue;
        };
        for entry in entries.flatten() {
            if inspected_entries >= AUTO_MAX_ENTRIES {
                break 'walk;
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let ft = meta.file_type();
            if ft.is_symlink() {
                continue;
            }
            let Some(name_os) = path.file_name() else {
                continue;
            };
            let name = name_os.to_string_lossy();
            if is_temp_artifact_name(&name) {
                continue;
            }
            if ft.is_dir() {
                stack.push(path);
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            inspected_entries += 1;
            let len = meta.len();
            if len == 0 {
                continue;
            }
            let ext = path.extension().and_then(|e| e.to_str());
            match classify_filename(&name, ext) {
                ExtClass::Compressible => {
                    compressible_bytes = compressible_bytes.saturating_add(len);
                }
                ExtClass::Incompressible => {
                    incompressible_bytes = incompressible_bytes.saturating_add(len);
                }
                ExtClass::Unknown => {
                    if sampled_unknowns < AUTO_MAX_SAMPLE_FILES {
                        sampled_unknowns += 1;
                        match sample_is_compressible(&path) {
                            Some(true) => {
                                compressible_bytes = compressible_bytes.saturating_add(len);
                            }
                            Some(false) => {
                                incompressible_bytes = incompressible_bytes.saturating_add(len);
                            }
                            None => {}
                        }
                    }
                }
            }
        }
    }

    let decided_bytes = compressible_bytes.saturating_add(incompressible_bytes);
    if decided_bytes == 0 || compressible_bytes == 0 {
        return false;
    }
    // Compress when at least 40% of classified bytes are compressible.
    (compressible_bytes as u128) * 100 >= (decided_bytes as u128) * 40
}

struct ProgressReader<'a, R> {
    inner: R,
    progress: Option<&'a StreamProgress>,
}

impl<R: Read> Read for ProgressReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0
            && let Some(p) = self.progress
        {
            p.add_bytes(n as u64);
        }
        Ok(n)
    }
}

fn append_tar_dir<W: Write>(
    builder: &mut Builder<W>,
    posix_path: &str,
    mtime: u64,
) -> Result<(), String> {
    let dir_path = if posix_path.ends_with('/') {
        posix_path.to_string()
    } else {
        format!("{posix_path}/")
    };
    let mut header = Header::new_gnu();
    header.set_entry_type(EntryType::Directory);
    header.set_size(0);
    header.set_mode(0o755);
    header.set_mtime(mtime);
    header.set_uid(0);
    header.set_gid(0);
    builder
        .append_data(&mut header, &dir_path, io::empty())
        .map_err(|e| format!("写入 TAR 目录项失败 ({dir_path}): {e}"))
}

fn write_tar_tree<W: Write>(
    builder: &mut Builder<W>,
    root_dir: &Path,
    root_name: &str,
    progress: Option<&StreamProgress>,
) -> Result<FolderStats, String> {
    let root_meta = fs::metadata(root_dir).map_err(|e| format!("读取根目录失败: {e}"))?;
    append_tar_dir(builder, root_name, file_mtime_secs(&root_meta))?;

    let mut stats = FolderStats::default();
    let mut stack: Vec<(PathBuf, String)> = vec![(root_dir.to_path_buf(), root_name.to_string())];

    while let Some((cur_dir, cur_rel)) = stack.pop() {
        let entries = sorted_dir_entries(&cur_dir)?;
        let mut subdirs = Vec::new();
        for (name, path, meta) in entries {
            let rel_posix = format!("{cur_rel}/{name}");
            let ft = meta.file_type();
            if ft.is_dir() {
                append_tar_dir(builder, &rel_posix, file_mtime_secs(&meta))?;
                subdirs.push((path, rel_posix));
            } else if ft.is_file() {
                let file = File::open(&path)
                    .map_err(|e| format!("打开文件失败 {}: {e}", path.display()))?;
                let file_meta = file
                    .metadata()
                    .map_err(|e| format!("读取文件信息失败 {}: {e}", path.display()))?;
                let size = file_meta.len();
                let mut header = Header::new_gnu();
                header.set_entry_type(EntryType::Regular);
                header.set_size(size);
                header.set_mode(0o644);
                header.set_mtime(file_mtime_secs(&file_meta));
                header.set_uid(0);
                header.set_gid(0);
                let progress_reader = ProgressReader {
                    inner: file,
                    progress,
                };
                if size > 64 * 1024 {
                    let cap = (size as usize).min(IO_BUF_SIZE);
                    let mut reader = BufReader::with_capacity(cap, progress_reader);
                    builder
                        .append_data(&mut header, &rel_posix, &mut reader)
                        .map_err(|e| format!("写入 TAR 文件失败 ({rel_posix}): {e}"))?;
                } else {
                    let mut reader = progress_reader;
                    builder
                        .append_data(&mut header, &rel_posix, &mut reader)
                        .map_err(|e| format!("写入 TAR 文件失败 ({rel_posix}): {e}"))?;
                }
                stats.file_count = stats.file_count.saturating_add(1);
                stats.total_bytes = stats.total_bytes.saturating_add(size);
                if let Some(p) = progress {
                    p.inc_files();
                }
            }
        }
        // Push in reverse order so sorted traversal pops in ascending lexicographical order.
        for sub in subdirs.into_iter().rev() {
            stack.push(sub);
        }
    }

    Ok(stats)
}

pub fn write_folder_tar_stream<W: Write>(
    dir: &Path,
    root_name: &str,
    use_zstd: bool,
    writer: W,
    progress: Option<&StreamProgress>,
) -> Result<FolderStats, String> {
    ensure_source_dir(dir)?;
    let fallback = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("folder");
    let safe_root = sanitize_segment(root_name, &sanitize_segment(fallback, "folder"));
    let buf_writer = BufWriter::with_capacity(IO_BUF_SIZE, writer);

    if use_zstd {
        let encoder = zstd::stream::write::Encoder::new(buf_writer, ZSTD_DEFAULT_LEVEL)
            .map_err(|e| format!("初始化 zstd 编码器失败: {e}"))?;
        let mut builder = Builder::new(encoder);
        let stats = write_tar_tree(&mut builder, dir, &safe_root, progress)?;
        let encoder = builder
            .into_inner()
            .map_err(|e| format!("完成 TAR 归档失败: {e}"))?;
        let mut buf_writer = encoder
            .finish()
            .map_err(|e| format!("完成 zstd 压缩流失败: {e}"))?;
        buf_writer
            .flush()
            .map_err(|e| format!("刷新输出流失败: {e}"))?;
        Ok(stats)
    } else {
        let mut builder = Builder::new(buf_writer);
        let stats = write_tar_tree(&mut builder, dir, &safe_root, progress)?;
        let mut buf_writer = builder
            .into_inner()
            .map_err(|e| format!("完成 TAR 归档失败: {e}"))?;
        buf_writer
            .flush()
            .map_err(|e| format!("刷新输出流失败: {e}"))?;
        Ok(stats)
    }
}

struct PrefixReader<R> {
    prefix: [u8; 4],
    prefix_len: usize,
    prefix_pos: usize,
    inner: R,
}

impl<R: Read> PrefixReader<R> {
    fn new_peeking(mut inner: R) -> io::Result<(Self, bool)> {
        let mut prefix = [0u8; 4];
        let mut filled = 0usize;
        while filled < prefix.len() {
            match inner.read(&mut prefix[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        let is_zstd = filled == 4 && prefix == ZSTD_MAGIC;
        Ok((
            Self {
                prefix,
                prefix_len: filled,
                prefix_pos: 0,
                inner,
            },
            is_zstd,
        ))
    }
}

impl<R: Read> Read for PrefixReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.prefix_pos < self.prefix_len {
            let avail = self.prefix_len - self.prefix_pos;
            let to_copy = avail.min(buf.len());
            buf[..to_copy].copy_from_slice(&self.prefix[self.prefix_pos..self.prefix_pos + to_copy]);
            self.prefix_pos += to_copy;
            return Ok(to_copy);
        }
        self.inner.read(buf)
    }
}

struct PartDirGuard {
    path: PathBuf,
    committed: bool,
}

impl Drop for PartDirGuard {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Validates a raw TAR entry path strictly against traversal, absolute paths,
/// Windows drive letters, NTFS ADS, illegal chars, trailing dots/spaces, and reserved names.
/// Returns sanitized relative path segments (empty vec only for root `"."` / `"./"` directory).
fn validate_tar_entry_path(raw: &str, is_dir: bool) -> Result<Vec<String>, String> {
    if raw.is_empty() {
        return Err("拒绝空的归档路径".to_string());
    }
    if raw.contains('\0') {
        return Err("拒绝包含 NUL 字符的路径".to_string());
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(format!("拒绝绝对路径: {raw}"));
    }
    if raw.contains('\\') {
        return Err(format!("拒绝包含反斜杠的非法路径: {raw}"));
    }
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(format!("拒绝包含盘符的路径: {raw}"));
    }
    if !is_dir && raw.ends_with('/') {
        return Err(format!("拒绝以斜杠结尾的文件路径: {raw}"));
    }

    let mut s = raw;
    if is_dir {
        s = s.trim_end_matches('/');
    }
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    if s.is_empty() || s == "." {
        return if is_dir {
            Ok(Vec::new())
        } else {
            Err(format!("拒绝非法文件路径: {raw}"))
        };
    }

    let mut segments = Vec::new();
    for seg in s.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(format!("拒绝路径穿越条目: {raw}"));
        }
        if seg.chars().any(is_illegal_windows_char) {
            return Err(format!("拒绝包含非法字符的路径段: {raw}"));
        }
        if seg.ends_with(' ') || seg.ends_with('.') {
            return Err(format!("拒绝末尾包含空格或句点的路径段: {raw}"));
        }
        if is_windows_reserved_name(seg) {
            return Err(format!("拒绝 Windows 保留设备名: {raw}"));
        }
        segments.push(seg.to_string());
        if segments.len() > MAX_TAR_DEPTH {
            return Err(format!("目录层级过深（超过 {MAX_TAR_DEPTH} 层）"));
        }
    }

    if !is_dir && segments.is_empty() {
        return Err(format!("拒绝非法文件路径: {raw}"));
    }
    Ok(segments)
}

fn join_confined(root: &Path, segments: &[String]) -> Result<PathBuf, String> {
    let mut target = root.to_path_buf();
    for seg in segments {
        let seg_path = Path::new(seg);
        let mut comps = seg_path.components();
        match (comps.next(), comps.next()) {
            (Some(Component::Normal(c)), None) => target.push(c),
            _ => return Err(format!("非法路径组件: {seg}")),
        }
    }
    if !target.starts_with(root) {
        return Err("路径越界，已拒绝解压".to_string());
    }
    Ok(target)
}

fn check_disk_space<F: Fn(&Path) -> u64>(
    check_path: &Path,
    initial_free: u64,
    total_written: u64,
    need_bytes: u64,
    reserve_bytes: u64,
    free_bytes_fn: &F,
) -> Result<(), String> {
    if reserve_bytes == 0 {
        return Ok(());
    }
    let free_now = free_bytes_fn(check_path);
    if free_now == 0 {
        return Ok(());
    }
    if free_now < reserve_bytes.saturating_add(need_bytes) {
        return Err(format!(
            "磁盘剩余空间不足：可用 {:.2} GB，需预留 {} MB 安全空间",
            free_now as f64 / 1_073_741_824.0,
            reserve_bytes / (1024 * 1024)
        ));
    }
    // Handles OS caching / static mocks where free_now does not decrement during extraction.
    if free_now == initial_free
        && total_written
            .saturating_add(need_bytes)
            .saturating_add(reserve_bytes)
            > initial_free
    {
        return Err(format!(
            "磁盘空间不足以完成解压：可用 {:.2} GB，需预留 {} MB 安全空间",
            initial_free as f64 / 1_073_741_824.0,
            reserve_bytes / (1024 * 1024)
        ));
    }
    Ok(())
}

fn extract_tar_inner<R: Read, F: Fn(&Path) -> u64>(
    reader: R,
    dest_parent: &Path,
    fallback_name: &str,
    reserve_bytes: u64,
    free_bytes_fn: &F,
    progress: Option<&StreamProgress>,
) -> Result<FolderTransferResult, String> {
    fs::create_dir_all(dest_parent).map_err(|e| format!("创建目标目录失败: {e}"))?;

    let initial_free = if reserve_bytes > 0 {
        let free = free_bytes_fn(dest_parent);
        if free > 0 && free < reserve_bytes {
            return Err(format!(
                "磁盘剩余空间不足：可用 {:.2} GB，需预留 {} MB 安全空间",
                free as f64 / 1_073_741_824.0,
                reserve_bytes / (1024 * 1024)
            ));
        }
        free
    } else {
        0
    };

    let safe_fallback = sanitize_segment(fallback_name, "folder");
    let part_dir = dest_parent.join(format!(".{safe_fallback}.{}.part_dir", make_short_id()));
    fs::create_dir_all(&part_dir).map_err(|e| format!("创建临时解压目录失败: {e}"))?;
    let mut part_guard = PartDirGuard {
        path: part_dir.clone(),
        committed: false,
    };

    let mut archive = Archive::new(reader);
    let entries = archive
        .entries()
        .map_err(|e| format!("解析 TAR 归档流失败: {e}"))?;

    let mut copy_buf = vec![0u8; IO_BUF_SIZE];
    let mut total_bytes: u64 = 0;
    let mut file_count: u64 = 0;
    let mut saw_any_entry = false;
    let mut has_root_file = false;
    let mut top_level_names: HashSet<String> = HashSet::new();

    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| format!("读取 TAR 条目失败: {e}"))?;
        let entry_type = entry.header().entry_type();
        let is_dir = entry_type.is_dir();
        let is_file = entry_type.is_file();

        if !is_dir && !is_file {
            return Err(format!(
                "拒绝不安全的 TAR 条目类型 ({:?})",
                entry_type
            ));
        }

        let raw_bytes = entry.path_bytes();
        let raw_path =
            std::str::from_utf8(&raw_bytes).map_err(|_| "拒绝非 UTF-8 编码的归档路径".to_string())?;
        let segments = validate_tar_entry_path(raw_path, is_dir)?;
        saw_any_entry = true;

        if segments.is_empty() {
            continue;
        }
        top_level_names.insert(segments[0].clone());
        if is_file && segments.len() == 1 {
            has_root_file = true;
        }

        let target = join_confined(&part_dir, &segments)?;
        if is_dir {
            fs::create_dir_all(&target).map_err(|e| format!("创建目录失败: {e}"))?;
            continue;
        }

        let expected_size = entry
            .header()
            .size()
            .map_err(|e| format!("读取文件大小失败: {e}"))?;
        check_disk_space(
            &part_dir,
            initial_free,
            total_bytes,
            expected_size,
            reserve_bytes,
            free_bytes_fn,
        )?;

        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建父目录失败: {e}"))?;
        }
        // `copy_buf` is already 1MB, so writing directly to `file` avoids allocating a 1MB
        // BufWriter per file on folders containing tens of thousands of tiny files.
        let mut writer = File::create(&target).map_err(|e| format!("创建解压文件失败: {e}"))?;

        let mut file_written: u64 = 0;
        let mut last_check_at: u64 = 0;
        loop {
            let n = entry
                .read(&mut copy_buf)
                .map_err(|e| format!("读取 TAR 文件数据失败: {e}"))?;
            if n == 0 {
                break;
            }
            file_written = file_written.saturating_add(n as u64);
            if file_written > expected_size {
                return Err("TAR 文件实际长度超出头部声明".to_string());
            }
            let new_total = total_bytes.saturating_add(file_written);
            if file_written.saturating_sub(last_check_at) >= DISK_CHECK_INTERVAL {
                last_check_at = file_written;
                let remaining = expected_size.saturating_sub(file_written);
                check_disk_space(
                    &part_dir,
                    initial_free,
                    new_total,
                    remaining,
                    reserve_bytes,
                    free_bytes_fn,
                )?;
            }
            writer
                .write_all(&copy_buf[..n])
                .map_err(|e| format!("写入解压文件失败: {e}"))?;
            if let Some(p) = progress {
                p.add_bytes(n as u64);
            }
        }
        writer
            .flush()
            .map_err(|e| format!("刷新解压文件失败: {e}"))?;
        drop(writer);

        if file_written != expected_size {
            return Err(format!(
                "TAR 文件内容被截断（期望 {expected_size} 字节，实得 {file_written} 字节）"
            ));
        }

        total_bytes = total_bytes.saturating_add(file_written);
        file_count = file_count.saturating_add(1);
        if let Some(p) = progress {
            p.inc_files();
        }
    }

    if !saw_any_entry {
        return Err("归档流为空或不包含有效条目".to_string());
    }

    // If all entries sit under a single sanitized top-level folder, unwrap it so we don't double-nest.
    let (src_to_rename, display_name, renaming_part_dir) =
        if !has_root_file && top_level_names.len() == 1 {
            let root_seg = top_level_names
                .into_iter()
                .next()
                .unwrap_or_else(|| safe_fallback.clone());
            let unwrapped = join_confined(&part_dir, &[root_seg.clone()])?;
            let safe_display = sanitize_segment(&root_seg, &safe_fallback);
            (unwrapped, safe_display, false)
        } else {
            (part_dir.clone(), safe_fallback, true)
        };

    let mut last_err = None;
    for _ in 0..1024 {
        let (stored_name, final_path) = unique_folder_path(dest_parent, &display_name);
        match fs::rename(&src_to_rename, &final_path) {
            Ok(()) => {
                if renaming_part_dir {
                    part_guard.committed = true;
                }
                return Ok(FolderTransferResult {
                    stored_name,
                    display_name,
                    total_bytes,
                    file_count,
                });
            }
            Err(e) => {
                if final_path.exists() {
                    last_err = Some(e);
                    continue;
                }
                return Err(format!("提交解压文件夹失败: {e}"));
            }
        }
    }

    Err(format!(
        "无法为文件夹分配唯一名称: {}",
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "重命名冲突".to_string())
    ))
}

pub fn extract_tar_stream<R: Read, F: Fn(&Path) -> u64>(
    reader: R,
    dest_parent: &Path,
    fallback_name: &str,
    zstd_hint: Option<bool>,
    reserve_bytes: u64,
    free_bytes_fn: F,
    progress: Option<&StreamProgress>,
) -> Result<FolderTransferResult, String> {
    match zstd_hint {
        Some(true) => {
            let decoder = zstd::stream::read::Decoder::new(reader)
                .map_err(|e| format!("初始化 zstd 解码器失败: {e}"))?;
            extract_tar_inner(
                decoder,
                dest_parent,
                fallback_name,
                reserve_bytes,
                &free_bytes_fn,
                progress,
            )
        }
        Some(false) => extract_tar_inner(
            reader,
            dest_parent,
            fallback_name,
            reserve_bytes,
            &free_bytes_fn,
            progress,
        ),
        None => {
            let (prefixed, is_zstd) = PrefixReader::new_peeking(reader)
                .map_err(|e| format!("读取归档流头部失败: {e}"))?;
            if is_zstd {
                let decoder = zstd::stream::read::Decoder::new(prefixed)
                    .map_err(|e| format!("初始化 zstd 解码器失败: {e}"))?;
                extract_tar_inner(
                    decoder,
                    dest_parent,
                    fallback_name,
                    reserve_bytes,
                    &free_bytes_fn,
                    progress,
                )
            } else {
                extract_tar_inner(
                    prefixed,
                    dest_parent,
                    fallback_name,
                    reserve_bytes,
                    &free_bytes_fn,
                    progress,
                )
            }
        }
    }
}

// ---------- Minimal Zero-Temp-File Store-ZIP (ZIP32 / ZIP64) Streaming Writer ----------

const ZIP_SIG_LFH: u32 = 0x0403_4B50;
const ZIP_SIG_DATA_DESC: u32 = 0x0807_4B50;
const ZIP_SIG_CDH: u32 = 0x0201_4B50;
const ZIP_SIG_EOCD64: u32 = 0x0606_4B50;
const ZIP_SIG_EOCD64_LOC: u32 = 0x0706_4B50;
const ZIP_SIG_EOCD: u32 = 0x0605_4B50;
const ZIP_FLAG_DATA_DESC: u16 = 1 << 3;
const ZIP_FLAG_UTF8: u16 = 1 << 11;
const ZIP_VERSION_20: u16 = 20;
const ZIP_VERSION_45: u16 = 45;
const ZIP_UNIX_OS: u16 = 3 << 8;

fn crc32_table() -> &'static [u32; 256] {
    static TABLE: OnceLock<[u32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for i in 0..256u32 {
            let mut c = i;
            for _ in 0..8 {
                c = if (c & 1) != 0 {
                    0xEDB8_8320u32 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            t[i as usize] = c;
        }
        t
    })
}

struct Crc32 {
    state: u32,
}

impl Crc32 {
    fn new() -> Self {
        Self { state: 0xFFFF_FFFF }
    }

    fn update(&mut self, bytes: &[u8]) {
        let table = crc32_table();
        let mut c = self.state;
        for &b in bytes {
            c = table[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
        }
        self.state = c;
    }

    fn finalize(self) -> u32 {
        !self.state
    }
}

/// Converts unix timestamp seconds to MS-DOS `(time, date)` pair in UTC (clamped to 1980..=2107).
fn unix_to_dos_datetime(secs: u64) -> (u16, u16) {
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hour = (sod / 3600) as u16;
    let minute = ((sod % 3600) / 60) as u16;
    let second = (sod % 60) as u16;

    // Howard Hinnant's civil_from_days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u16;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u16;
    let year = y + i64::from(m <= 2);

    if year < 1980 {
        return (0, (1 << 5) | 1); // 1980-01-01 00:00:00
    }
    let dos_year = (year.min(2107) - 1980) as u16;
    let dos_time = (hour << 11) | (minute << 5) | (second / 2);
    let dos_date = (dos_year << 9) | (m << 5) | d;
    (dos_time, dos_date)
}

struct CountingWriter<W> {
    inner: W,
    written: u64,
}

impl<W: Write> CountingWriter<W> {
    fn new(inner: W) -> Self {
        Self { inner, written: 0 }
    }

    fn write_all_counted(&mut self, buf: &[u8]) -> Result<(), String> {
        self.inner
            .write_all(buf)
            .map_err(|e| format!("写入 ZIP 流失败: {e}"))?;
        self.written = self.written.saturating_add(buf.len() as u64);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), String> {
        self.inner
            .flush()
            .map_err(|e| format!("刷新 ZIP 流失败: {e}"))
    }
}

struct ZipEntryMeta {
    name: String,
    is_dir: bool,
    dos_time: u16,
    dos_date: u16,
    crc32: u32,
    size: u64,
    local_header_offset: u64,
    used_zip64_desc: bool,
}

fn write_zip_lfh_dir<W: Write>(
    out: &mut CountingWriter<W>,
    name: &str,
    dos_time: u16,
    dos_date: u16,
) -> Result<u64, String> {
    let offset = out.written;
    let name_bytes = name.as_bytes();
    let name_len = u16::try_from(name_bytes.len())
        .map_err(|_| format!("ZIP 目录路径过长: {name}"))?;

    let mut hdr = [0u8; 30];
    hdr[0..4].copy_from_slice(&ZIP_SIG_LFH.to_le_bytes());
    hdr[4..6].copy_from_slice(&ZIP_VERSION_20.to_le_bytes());
    hdr[6..8].copy_from_slice(&ZIP_FLAG_UTF8.to_le_bytes());
    // method=0, time/date, crc=0, comp=0, uncomp=0
    hdr[10..12].copy_from_slice(&dos_time.to_le_bytes());
    hdr[12..14].copy_from_slice(&dos_date.to_le_bytes());
    hdr[26..28].copy_from_slice(&name_len.to_le_bytes());
    out.write_all_counted(&hdr)?;
    out.write_all_counted(name_bytes)?;
    Ok(offset)
}

fn write_zip_lfh_file<W: Write>(
    out: &mut CountingWriter<W>,
    name: &str,
    dos_time: u16,
    dos_date: u16,
    use_zip64: bool,
) -> Result<u64, String> {
    let offset = out.written;
    let name_bytes = name.as_bytes();
    let name_len = u16::try_from(name_bytes.len())
        .map_err(|_| format!("ZIP 文件路径过长: {name}"))?;

    let version = if use_zip64 {
        ZIP_VERSION_45
    } else {
        ZIP_VERSION_20
    };
    let flags = ZIP_FLAG_DATA_DESC | ZIP_FLAG_UTF8;
    let extra_len: u16 = if use_zip64 { 20 } else { 0 };
    let size_placeholder: u32 = if use_zip64 { u32::MAX } else { 0 };

    let mut hdr = [0u8; 30];
    hdr[0..4].copy_from_slice(&ZIP_SIG_LFH.to_le_bytes());
    hdr[4..6].copy_from_slice(&version.to_le_bytes());
    hdr[6..8].copy_from_slice(&flags.to_le_bytes());
    hdr[10..12].copy_from_slice(&dos_time.to_le_bytes());
    hdr[12..14].copy_from_slice(&dos_date.to_le_bytes());
    // crc=0 (written in trailing data descriptor)
    hdr[18..22].copy_from_slice(&size_placeholder.to_le_bytes());
    hdr[22..26].copy_from_slice(&size_placeholder.to_le_bytes());
    hdr[26..28].copy_from_slice(&name_len.to_le_bytes());
    hdr[28..30].copy_from_slice(&extra_len.to_le_bytes());
    out.write_all_counted(&hdr)?;
    out.write_all_counted(name_bytes)?;
    if use_zip64 {
        let mut extra = [0u8; 20];
        extra[0..2].copy_from_slice(&0x0001u16.to_le_bytes());
        extra[2..4].copy_from_slice(&16u16.to_le_bytes());
        // uncompressed_size=0, compressed_size=0 (deferred to ZIP64 data descriptor)
        out.write_all_counted(&extra)?;
    }
    Ok(offset)
}

fn write_zip_data_descriptor<W: Write>(
    out: &mut CountingWriter<W>,
    crc32: u32,
    size: u64,
    use_zip64: bool,
) -> Result<(), String> {
    if use_zip64 {
        let mut dd = [0u8; 24];
        dd[0..4].copy_from_slice(&ZIP_SIG_DATA_DESC.to_le_bytes());
        dd[4..8].copy_from_slice(&crc32.to_le_bytes());
        dd[8..16].copy_from_slice(&size.to_le_bytes());
        dd[16..24].copy_from_slice(&size.to_le_bytes());
        out.write_all_counted(&dd)
    } else {
        let s32 = size as u32;
        let mut dd = [0u8; 16];
        dd[0..4].copy_from_slice(&ZIP_SIG_DATA_DESC.to_le_bytes());
        dd[4..8].copy_from_slice(&crc32.to_le_bytes());
        dd[8..12].copy_from_slice(&s32.to_le_bytes());
        dd[12..16].copy_from_slice(&s32.to_le_bytes());
        out.write_all_counted(&dd)
    }
}

fn write_zip_cd_and_eocd<W: Write>(
    out: &mut CountingWriter<W>,
    entries: &[ZipEntryMeta],
    limit_u32: u64,
    limit_u16: u64,
) -> Result<(), String> {
    let cd_offset = out.written;
    for e in entries {
        let name_bytes = e.name.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| format!("ZIP 中央目录路径过长: {}", e.name))?;
        let need_size64 = e.used_zip64_desc || e.size >= limit_u32;
        let need_offset64 = e.local_header_offset >= limit_u32;

        let mut extra = Vec::new();
        if need_size64 || need_offset64 {
            let payload_len = (if need_size64 { 16u16 } else { 0 })
                + (if need_offset64 { 8u16 } else { 0 });
            extra.extend_from_slice(&0x0001u16.to_le_bytes());
            extra.extend_from_slice(&payload_len.to_le_bytes());
            if need_size64 {
                extra.extend_from_slice(&e.size.to_le_bytes());
                extra.extend_from_slice(&e.size.to_le_bytes());
            }
            if need_offset64 {
                extra.extend_from_slice(&e.local_header_offset.to_le_bytes());
            }
        }

        let version_needed = if extra.is_empty() {
            ZIP_VERSION_20
        } else {
            ZIP_VERSION_45
        };
        let version_made_by = ZIP_UNIX_OS | version_needed;
        let flags = if e.is_dir {
            ZIP_FLAG_UTF8
        } else {
            ZIP_FLAG_DATA_DESC | ZIP_FLAG_UTF8
        };
        let size_field = if need_size64 {
            u32::MAX
        } else {
            e.size as u32
        };
        let offset_field = if need_offset64 {
            u32::MAX
        } else {
            e.local_header_offset as u32
        };
        let ext_attr: u32 = if e.is_dir {
            0x0000_0010 | (0o040755u32 << 16)
        } else {
            0o100644u32 << 16
        };

        let mut cdh = [0u8; 46];
        cdh[0..4].copy_from_slice(&ZIP_SIG_CDH.to_le_bytes());
        cdh[4..6].copy_from_slice(&version_made_by.to_le_bytes());
        cdh[6..8].copy_from_slice(&version_needed.to_le_bytes());
        cdh[8..10].copy_from_slice(&flags.to_le_bytes());
        // method=0
        cdh[12..14].copy_from_slice(&e.dos_time.to_le_bytes());
        cdh[14..16].copy_from_slice(&e.dos_date.to_le_bytes());
        cdh[16..20].copy_from_slice(&e.crc32.to_le_bytes());
        cdh[20..24].copy_from_slice(&size_field.to_le_bytes());
        cdh[24..28].copy_from_slice(&size_field.to_le_bytes());
        cdh[28..30].copy_from_slice(&name_len.to_le_bytes());
        cdh[30..32].copy_from_slice(&(extra.len() as u16).to_le_bytes());
        // comment_len=0, disk_start=0, internal_attr=0
        cdh[38..42].copy_from_slice(&ext_attr.to_le_bytes());
        cdh[42..46].copy_from_slice(&offset_field.to_le_bytes());
        out.write_all_counted(&cdh)?;
        out.write_all_counted(name_bytes)?;
        if !extra.is_empty() {
            out.write_all_counted(&extra)?;
        }
    }

    let cd_size = out.written.saturating_sub(cd_offset);
    let entry_count = entries.len() as u64;
    let need_zip64_eocd = entry_count >= limit_u16 || cd_size >= limit_u32 || cd_offset >= limit_u32;

    if need_zip64_eocd {
        let eocd64_offset = out.written;
        let mut eocd64 = [0u8; 56];
        eocd64[0..4].copy_from_slice(&ZIP_SIG_EOCD64.to_le_bytes());
        eocd64[4..12].copy_from_slice(&44u64.to_le_bytes());
        eocd64[12..14].copy_from_slice(&(ZIP_UNIX_OS | ZIP_VERSION_45).to_le_bytes());
        eocd64[14..16].copy_from_slice(&ZIP_VERSION_45.to_le_bytes());
        // disk=0, cd_disk=0
        eocd64[24..32].copy_from_slice(&entry_count.to_le_bytes());
        eocd64[32..40].copy_from_slice(&entry_count.to_le_bytes());
        eocd64[40..48].copy_from_slice(&cd_size.to_le_bytes());
        eocd64[48..56].copy_from_slice(&cd_offset.to_le_bytes());
        out.write_all_counted(&eocd64)?;

        let mut loc = [0u8; 20];
        loc[0..4].copy_from_slice(&ZIP_SIG_EOCD64_LOC.to_le_bytes());
        // disk_with_eocd64=0
        loc[8..16].copy_from_slice(&eocd64_offset.to_le_bytes());
        loc[16..20].copy_from_slice(&1u32.to_le_bytes());
        out.write_all_counted(&loc)?;
    }

    let eocd_entries: u16 = if entry_count >= limit_u16 {
        u16::MAX
    } else {
        entry_count as u16
    };
    let eocd_cd_size: u32 = if cd_size >= limit_u32 {
        u32::MAX
    } else {
        cd_size as u32
    };
    let eocd_cd_offset: u32 = if cd_offset >= limit_u32 {
        u32::MAX
    } else {
        cd_offset as u32
    };

    let mut eocd = [0u8; 22];
    eocd[0..4].copy_from_slice(&ZIP_SIG_EOCD.to_le_bytes());
    // disk=0, cd_disk=0
    eocd[8..10].copy_from_slice(&eocd_entries.to_le_bytes());
    eocd[10..12].copy_from_slice(&eocd_entries.to_le_bytes());
    eocd[12..16].copy_from_slice(&eocd_cd_size.to_le_bytes());
    eocd[16..20].copy_from_slice(&eocd_cd_offset.to_le_bytes());
    // comment_len=0
    out.write_all_counted(&eocd)
}

pub fn write_folder_zip_stream<W: Write>(
    dir: &Path,
    root_name: &str,
    writer: W,
    progress: Option<&StreamProgress>,
) -> Result<FolderStats, String> {
    ensure_source_dir(dir)?;
    let fallback = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("folder");
    let safe_root = sanitize_segment(root_name, &sanitize_segment(fallback, "folder"));

    let mut out = CountingWriter::new(BufWriter::with_capacity(IO_BUF_SIZE, writer));
    let mut cd_entries: Vec<ZipEntryMeta> = Vec::new();
    let mut stats = FolderStats::default();
    let mut copy_buf = vec![0u8; IO_BUF_SIZE];

    let root_meta = fs::metadata(dir).map_err(|e| format!("读取根目录失败: {e}"))?;
    let (root_time, root_date) = unix_to_dos_datetime(file_mtime_secs(&root_meta));
    let root_zip_name = format!("{safe_root}/");
    let root_offset = write_zip_lfh_dir(&mut out, &root_zip_name, root_time, root_date)?;
    cd_entries.push(ZipEntryMeta {
        name: root_zip_name,
        is_dir: true,
        dos_time: root_time,
        dos_date: root_date,
        crc32: 0,
        size: 0,
        local_header_offset: root_offset,
        used_zip64_desc: false,
    });

    let mut stack: Vec<(PathBuf, String)> = vec![(dir.to_path_buf(), safe_root)];
    while let Some((cur_dir, cur_rel)) = stack.pop() {
        let entries = sorted_dir_entries(&cur_dir)?;
        let mut subdirs = Vec::new();
        for (name, path, meta) in entries {
            let rel_posix = format!("{cur_rel}/{name}");
            let ft = meta.file_type();
            if ft.is_dir() {
                let dir_zip_name = format!("{rel_posix}/");
                let (dos_time, dos_date) = unix_to_dos_datetime(file_mtime_secs(&meta));
                let offset = write_zip_lfh_dir(&mut out, &dir_zip_name, dos_time, dos_date)?;
                cd_entries.push(ZipEntryMeta {
                    name: dir_zip_name,
                    is_dir: true,
                    dos_time,
                    dos_date,
                    crc32: 0,
                    size: 0,
                    local_header_offset: offset,
                    used_zip64_desc: false,
                });
                subdirs.push((path, rel_posix));
            } else if ft.is_file() {
                let mut file = File::open(&path)
                    .map_err(|e| format!("打开文件失败 {}: {e}", path.display()))?;
                let file_meta = file
                    .metadata()
                    .map_err(|e| format!("读取文件信息失败 {}: {e}", path.display()))?;
                let expected_size = file_meta.len();
                let use_zip64 = expected_size >= u32::MAX as u64;
                let (dos_time, dos_date) = unix_to_dos_datetime(file_mtime_secs(&file_meta));

                let offset =
                    write_zip_lfh_file(&mut out, &rel_posix, dos_time, dos_date, use_zip64)?;
                let mut hasher = Crc32::new();
                let mut written: u64 = 0;

                loop {
                    let n = file
                        .read(&mut copy_buf)
                        .map_err(|e| format!("读取文件失败 {}: {e}", path.display()))?;
                    if n == 0 {
                        break;
                    }
                    written = written.saturating_add(n as u64);
                    if !use_zip64 && written >= u32::MAX as u64 {
                        return Err(format!("文件在打包过程中超过 4GB，已中止: {rel_posix}"));
                    }
                    hasher.update(&copy_buf[..n]);
                    out.write_all_counted(&copy_buf[..n])?;
                    if let Some(p) = progress {
                        p.add_bytes(n as u64);
                    }
                }

                let crc = hasher.finalize();
                write_zip_data_descriptor(&mut out, crc, written, use_zip64)?;

                cd_entries.push(ZipEntryMeta {
                    name: rel_posix,
                    is_dir: false,
                    dos_time,
                    dos_date,
                    crc32: crc,
                    size: written,
                    local_header_offset: offset,
                    used_zip64_desc: use_zip64,
                });
                stats.file_count = stats.file_count.saturating_add(1);
                stats.total_bytes = stats.total_bytes.saturating_add(written);
                if let Some(p) = progress {
                    p.inc_files();
                }
            }
        }
        for sub in subdirs.into_iter().rev() {
            stack.push(sub);
        }
    }

    write_zip_cd_and_eocd(&mut out, &cd_entries, u32::MAX as u64, u16::MAX as u64)?;
    out.flush()?;
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::io::Cursor;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "lan_toolbox_fs_test_{label}_{}",
                make_short_id()
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn write_file_bytes(path: &Path, data: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(path, data).expect("write test file");
    }

    fn has_any_part_dir(dir: &Path) -> bool {
        fs::read_dir(dir)
            .expect("read dir")
            .flatten()
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .ends_with(".part_dir")
            })
    }

    /// Crafts a raw 512-byte POSIX/USTAR tar header directly (bypassing `tar::Builder` safety checks)
    /// so security tests can inject `../evil`, `/abs`, `C:\evil`, symlinks, hardlinks, FIFOs, etc.
    fn push_raw_tar_entry(out: &mut Vec<u8>, path: &str, typeflag: u8, payload: &[u8]) {
        let mut hdr = [0u8; 512];
        let pbytes = path.as_bytes();
        assert!(pbytes.len() <= 100, "test path fits in name field");
        hdr[..pbytes.len()].copy_from_slice(pbytes);
        hdr[100..108].copy_from_slice(b"0000755\0");
        hdr[108..116].copy_from_slice(b"0000000\0");
        hdr[116..124].copy_from_slice(b"0000000\0");
        let size_oct = format!("{:011o}\0", payload.len());
        hdr[124..136].copy_from_slice(size_oct.as_bytes());
        hdr[136..148].copy_from_slice(b"00000000000\0");
        hdr[148..156].copy_from_slice(b"        ");
        hdr[156] = typeflag;
        hdr[257..263].copy_from_slice(b"ustar\0");
        hdr[263..265].copy_from_slice(b"00");

        let checksum: u32 = hdr.iter().map(|&b| b as u32).sum();
        let chk_str = format!("{checksum:06o}\0 ");
        hdr[148..156].copy_from_slice(chk_str.as_bytes());

        out.extend_from_slice(&hdr);
        out.extend_from_slice(payload);
        let rem = payload.len() % 512;
        if rem != 0 {
            out.extend(std::iter::repeat_n(0u8, 512 - rem));
        }
    }

    fn finish_raw_tar(out: &mut Vec<u8>) {
        out.extend(std::iter::repeat_n(0u8, 1024));
    }

    fn read_u16(buf: &[u8], off: usize) -> u16 {
        u16::from_le_bytes([buf[off], buf[off + 1]])
    }

    fn read_u32(buf: &[u8], off: usize) -> u32 {
        u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
    }

    fn read_u64(buf: &[u8], off: usize) -> u64 {
        u64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
    }

    #[test]
    fn test_compression_mode_parse_and_display() {
        assert_eq!(CompressionMode::from_str_lossy("auto"), CompressionMode::Auto);
        assert_eq!(CompressionMode::from_str_lossy("ON"), CompressionMode::On);
        assert_eq!(CompressionMode::from_str_lossy("zstd"), CompressionMode::On);
        assert_eq!(CompressionMode::from_str_lossy("off"), CompressionMode::Off);
        assert_eq!(CompressionMode::from_str_lossy("false"), CompressionMode::Off);
        assert_eq!(CompressionMode::from_str_lossy("weird"), CompressionMode::Auto);
        assert_eq!(CompressionMode::Auto.as_str(), "auto");
        assert_eq!(CompressionMode::On.as_str(), "on");
        assert_eq!(CompressionMode::Off.as_str(), "off");
    }

    #[test]
    fn test_should_compress_heuristic_auto_on_off() {
        let text_dir = TempDir::new("heur_text");
        write_file_bytes(&text_dir.path.join("main.rs"), "fn main() {}\n".repeat(100).as_bytes());
        write_file_bytes(&text_dir.path.join("config.json"), br#"{"key":"value"}"#);
        assert!(should_compress_folder(&text_dir.path, CompressionMode::Auto));
        assert!(!should_compress_folder(&text_dir.path, CompressionMode::Off));
        assert!(should_compress_folder(&text_dir.path, CompressionMode::On));

        let media_dir = TempDir::new("heur_media");
        write_file_bytes(&media_dir.path.join("video.mp4"), &vec![0xAAu8; 4096]);
        write_file_bytes(&media_dir.path.join("photo.jpg"), &vec![0xBBu8; 2048]);
        write_file_bytes(&media_dir.path.join("readme.txt"), b"tiny");
        assert!(!should_compress_folder(&media_dir.path, CompressionMode::Auto));
        assert!(should_compress_folder(&media_dir.path, CompressionMode::On));

        let empty_dir = TempDir::new("heur_empty");
        assert!(!should_compress_folder(&empty_dir.path, CompressionMode::Auto));
        assert!(should_compress_folder(&empty_dir.path, CompressionMode::On));

        // Unknown extension containing repetitive text should compress; pseudo-random bytes should not.
        let unk_text = TempDir::new("heur_unk_text");
        write_file_bytes(&unk_text.path.join("data.customext"), "ABCDEFGH".repeat(256).as_bytes());
        assert!(should_compress_folder(&unk_text.path, CompressionMode::Auto));

        let unk_bin = TempDir::new("heur_unk_bin");
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let random_bytes: Vec<u8> = (0..4096)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x & 0xFF) as u8
            })
            .collect();
        write_file_bytes(&unk_bin.path.join("blob.custombin"), &random_bytes);
        assert!(!should_compress_folder(&unk_bin.path, CompressionMode::Auto));
    }

    #[test]
    fn test_tar_roundtrip_nested_empty_and_chinese() {
        let src = TempDir::new("tar_src");
        let dst = TempDir::new("tar_dst");

        let long_cn = format!("{}.txt", "中文长文件名测试数据".repeat(4)); // > 120 UTF-8 bytes
        write_file_bytes(&src.path.join("hello.txt"), b"hello world");
        write_file_bytes(&src.path.join("嵌套目录").join(&long_cn), "你好，局域网工具箱！".as_bytes());
        write_file_bytes(&src.path.join("empty.bin"), b"");
        write_file_bytes(&src.path.join("temp.part"), b"should skip");
        write_file_bytes(&src.path.join(".hidden.part_dir").join("skip.txt"), b"skip me");
        fs::create_dir_all(src.path.join("空文件夹")).expect("empty subdir");

        let stats = scan_folder_stats(&src.path);
        assert_eq!(stats.file_count, 3);

        let send_prog = StreamProgress::default();
        let mut buf = Vec::new();
        let enc_stats = write_folder_tar_stream(&src.path, "测试项目", false, &mut buf, Some(&send_prog))
            .expect("encode tar");
        assert_eq!(enc_stats, stats);
        assert_eq!(send_prog.files.load(Ordering::Relaxed), 3);
        assert_eq!(send_prog.bytes.load(Ordering::Relaxed), stats.total_bytes);

        let recv_prog = StreamProgress::default();
        let res = extract_tar_stream(
            Cursor::new(&buf),
            &dst.path,
            "fallback",
            Some(false),
            0,
            |_| 0,
            Some(&recv_prog),
        )
        .expect("extract tar");
        assert_eq!(res.stored_name, "测试项目");
        assert_eq!(res.display_name, "测试项目");
        assert_eq!(res.file_count, 3);
        assert_eq!(res.total_bytes, stats.total_bytes);
        assert_eq!(recv_prog.files.load(Ordering::Relaxed), 3);
        assert!(!has_any_part_dir(&dst.path));

        let out_root = dst.path.join("测试项目");
        assert_eq!(fs::read(out_root.join("hello.txt")).unwrap(), b"hello world");
        assert_eq!(
            fs::read(out_root.join("嵌套目录").join(&long_cn)).unwrap(),
            "你好，局域网工具箱！".as_bytes()
        );
        assert_eq!(fs::read(out_root.join("empty.bin")).unwrap(), b"");
        assert!(out_root.join("空文件夹").is_dir());
        assert!(!out_root.join("temp.part").exists());
        assert!(!out_root.join(".hidden.part_dir").exists());
    }

    #[test]
    fn test_tar_zstd_roundtrip_and_auto_detect() {
        let src = TempDir::new("zstd_src");
        let dst = TempDir::new("zstd_dst");
        let payload = "SELECT * FROM telemetry_logs WHERE status = 'ok';\n".repeat(400);
        write_file_bytes(&src.path.join("dump.sql"), payload.as_bytes());

        let mut raw_tar = Vec::new();
        write_folder_tar_stream(&src.path, "logs", false, &mut raw_tar, None).expect("raw tar");

        let mut zstd_tar = Vec::new();
        write_folder_tar_stream(&src.path, "logs", true, &mut zstd_tar, None).expect("zstd tar");
        assert_eq!(&zstd_tar[..4], &ZSTD_MAGIC);
        assert!(zstd_tar.len() * 2 < raw_tar.len(), "zstd should shrink repetitive SQL");

        // Auto-detect via magic header (zstd_hint = None)
        let res = extract_tar_stream(
            Cursor::new(&zstd_tar),
            &dst.path,
            "fallback",
            None,
            0,
            |_| 0,
            None,
        )
        .expect("extract zstd auto");
        assert_eq!(res.stored_name, "logs");
        assert_eq!(fs::read(dst.path.join("logs/dump.sql")).unwrap(), payload.as_bytes());
        assert!(!has_any_part_dir(&dst.path));
    }

    #[test]
    fn test_tar_rejects_traversal_and_illegal_paths() {
        let bad_paths = [
            "../evil.txt",
            "folder/../../evil.txt",
            "/abs/evil.txt",
            "C:\\evil.txt",
            "C:/evil.txt",
            "folder\\sub.txt",
            "folder/CON.txt",
            "nul",
            "folder/bad:ads.txt",
            "folder/trail.",
            "folder/trail ",
        ];
        for bad in bad_paths {
            let dst = TempDir::new("sec_path");
            let mut tar_bytes = Vec::new();
            push_raw_tar_entry(&mut tar_bytes, bad, b'0', b"boom");
            finish_raw_tar(&mut tar_bytes);

            let err = extract_tar_stream(
                Cursor::new(&tar_bytes),
                &dst.path,
                "safe",
                Some(false),
                0,
                |_| 0,
                None,
            )
            .expect_err(&format!("expected rejection for {bad:?}"));
            assert!(!err.is_empty());
            assert!(!has_any_part_dir(&dst.path), "part_dir leaked for {bad:?}");
            assert_eq!(fs::read_dir(&dst.path).unwrap().count(), 0, "unexpected output for {bad:?}");
        }
    }

    #[test]
    fn test_tar_rejects_symlink_hardlink_and_fifo() {
        for (typeflag, label) in [(b'2', "symlink"), (b'1', "hardlink"), (b'6', "fifo"), (b'3', "char"), (b'4', "block")] {
            let dst = TempDir::new("sec_type");
            let mut tar_bytes = Vec::new();
            push_raw_tar_entry(&mut tar_bytes, "pkg/ok.txt", b'0', b"ok");
            push_raw_tar_entry(&mut tar_bytes, "pkg/bad_entry", typeflag, b"");
            finish_raw_tar(&mut tar_bytes);

            let err = extract_tar_stream(
                Cursor::new(&tar_bytes),
                &dst.path,
                "pkg",
                Some(false),
                0,
                |_| 0,
                None,
            )
            .expect_err(&format!("expected rejection for {label}"));
            assert!(err.contains("拒绝"));
            assert!(!has_any_part_dir(&dst.path));
            assert_eq!(fs::read_dir(&dst.path).unwrap().count(), 0);
        }
    }

    #[test]
    fn test_tar_cleanup_on_truncated_stream() {
        let src = TempDir::new("trunc_src");
        let dst = TempDir::new("trunc_dst");
        write_file_bytes(&src.path.join("big.txt"), &vec![b'X'; 4096]);

        let mut tar_bytes = Vec::new();
        write_folder_tar_stream(&src.path, "trunc", false, &mut tar_bytes, None).unwrap();
        let cut = tar_bytes.len() / 3;
        let err = extract_tar_stream(
            Cursor::new(&tar_bytes[..cut]),
            &dst.path,
            "trunc",
            Some(false),
            0,
            |_| 0,
            None,
        )
        .expect_err("truncated tar must fail");
        assert!(!err.is_empty());
        assert!(!has_any_part_dir(&dst.path));
        assert_eq!(fs::read_dir(&dst.path).unwrap().count(), 0);

        let mut zstd_bytes = Vec::new();
        write_folder_tar_stream(&src.path, "trunc", true, &mut zstd_bytes, None).unwrap();
        let zcut = zstd_bytes.len() - 4;
        assert!(
            extract_tar_stream(
                Cursor::new(&zstd_bytes[..zcut]),
                &dst.path,
                "trunc",
                None,
                0,
                |_| 0,
                None,
            )
            .is_err()
        );
        assert!(!has_any_part_dir(&dst.path));
        assert_eq!(fs::read_dir(&dst.path).unwrap().count(), 0);
    }

    #[test]
    fn test_tar_disk_space_reserve_check() {
        let dst = TempDir::new("disk_check");
        let mut tar_bytes = Vec::new();
        push_raw_tar_entry(&mut tar_bytes, "pkg/a.bin", b'0', &[1u8; 400]);
        push_raw_tar_entry(&mut tar_bytes, "pkg/b.bin", b'0', &[2u8; 400]);
        finish_raw_tar(&mut tar_bytes);

        let reserve = 200 * 1024 * 1024;
        // Less than reserve right away.
        assert!(
            extract_tar_stream(
                Cursor::new(&tar_bytes),
                &dst.path,
                "pkg",
                Some(false),
                reserve,
                |_| reserve - 1,
                None,
            )
            .is_err()
        );
        assert!(!has_any_part_dir(&dst.path));

        // Static free space allows first 400B file but rejects cumulative 800B > 500B headroom.
        assert!(
            extract_tar_stream(
                Cursor::new(&tar_bytes),
                &dst.path,
                "pkg",
                Some(false),
                reserve,
                |_| reserve + 500,
                None,
            )
            .is_err()
        );
        assert!(!has_any_part_dir(&dst.path));
        assert_eq!(fs::read_dir(&dst.path).unwrap().count(), 0);
    }

    #[test]
    fn test_tar_conflict_auto_rename_and_dot_name() {
        let src = TempDir::new("rename_src");
        let dst = TempDir::new("rename_dst");
        write_file_bytes(&src.path.join("a.txt"), b"ok");

        let mut tar1 = Vec::new();
        write_folder_tar_stream(&src.path, "folder", false, &mut tar1, None).unwrap();

        let r1 = extract_tar_stream(Cursor::new(&tar1), &dst.path, "folder", Some(false), 0, |_| 0, None).unwrap();
        let r2 = extract_tar_stream(Cursor::new(&tar1), &dst.path, "folder", Some(false), 0, |_| 0, None).unwrap();
        let r3 = extract_tar_stream(Cursor::new(&tar1), &dst.path, "folder", Some(false), 0, |_| 0, None).unwrap();
        assert_eq!(r1.stored_name, "folder");
        assert_eq!(r2.stored_name, "folder_1");
        assert_eq!(r2.display_name, "folder");
        assert_eq!(r3.stored_name, "folder_2");

        // Folder names containing dots append `_1` to the whole name rather than splitting extension.
        let mut tar_dot = Vec::new();
        write_folder_tar_stream(&src.path, "my.proj", false, &mut tar_dot, None).unwrap();
        let d1 = extract_tar_stream(Cursor::new(&tar_dot), &dst.path, "x", Some(false), 0, |_| 0, None).unwrap();
        let d2 = extract_tar_stream(Cursor::new(&tar_dot), &dst.path, "x", Some(false), 0, |_| 0, None).unwrap();
        assert_eq!(d1.stored_name, "my.proj");
        assert_eq!(d2.stored_name, "my.proj_1");
        assert!(!has_any_part_dir(&dst.path));
    }

    #[test]
    fn test_tar_multiple_top_level_uses_fallback_name() {
        let dst = TempDir::new("multi_root");
        let mut tar_bytes = Vec::new();
        push_raw_tar_entry(&mut tar_bytes, "alpha.txt", b'0', b"a");
        push_raw_tar_entry(&mut tar_bytes, "sub/beta.txt", b'0', b"b");
        finish_raw_tar(&mut tar_bytes);

        let res = extract_tar_stream(
            Cursor::new(&tar_bytes),
            &dst.path,
            "bundled",
            Some(false),
            0,
            |_| 0,
            None,
        )
        .unwrap();
        assert_eq!(res.stored_name, "bundled");
        assert_eq!(res.file_count, 2);
        assert_eq!(fs::read(dst.path.join("bundled/alpha.txt")).unwrap(), b"a");
        assert_eq!(fs::read(dst.path.join("bundled/sub/beta.txt")).unwrap(), b"b");
        assert!(!has_any_part_dir(&dst.path));
    }

    #[test]
    fn test_zip_store_structure_crc32_utf8() {
        let src = TempDir::new("zip_src");
        let big_data: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
        write_file_bytes(&src.path.join("readme.txt"), b"hello zip!");
        write_file_bytes(&src.path.join("文档").join("中文测试.bin"), &big_data);
        write_file_bytes(&src.path.join("zero.txt"), b"");
        write_file_bytes(&src.path.join("ignored.part"), b"skip");
        fs::create_dir_all(src.path.join("空子目录")).unwrap();

        let prog = StreamProgress::default();
        let mut zip_bytes = Vec::new();
        let stats = write_folder_zip_stream(&src.path, "分享目录", &mut zip_bytes, Some(&prog))
            .expect("write zip");
        assert_eq!(stats.file_count, 3);
        assert_eq!(prog.files.load(Ordering::Relaxed), 3);

        // Locate EOCD and parse Central Directory + verify every LFH, data descriptor, CRC-32, UTF-8 name.
        let eocd_off = zip_bytes
            .windows(4)
            .rposition(|w| w == ZIP_SIG_EOCD.to_le_bytes())
            .expect("EOCD present");
        let entry_count = read_u16(&zip_bytes, eocd_off + 10) as usize;
        let cd_size = read_u32(&zip_bytes, eocd_off + 12) as usize;
        let cd_off = read_u32(&zip_bytes, eocd_off + 16) as usize;
        assert_eq!(cd_off + cd_size, eocd_off);
        assert_eq!(entry_count, 6); // root/, readme.txt, 文档/, 文档/中文测试.bin, 空子目录/, zero.txt

        let mut pos = cd_off;
        let mut parsed: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        for _ in 0..entry_count {
            assert_eq!(read_u32(&zip_bytes, pos), ZIP_SIG_CDH);
            let flags = read_u16(&zip_bytes, pos + 8);
            let method = read_u16(&zip_bytes, pos + 10);
            let cd_crc = read_u32(&zip_bytes, pos + 16);
            let cd_comp = read_u32(&zip_bytes, pos + 20) as usize;
            let cd_uncomp = read_u32(&zip_bytes, pos + 24) as usize;
            let name_len = read_u16(&zip_bytes, pos + 28) as usize;
            let extra_len = read_u16(&zip_bytes, pos + 30) as usize;
            let comment_len = read_u16(&zip_bytes, pos + 32) as usize;
            let lfh_off = read_u32(&zip_bytes, pos + 42) as usize;
            let name = std::str::from_utf8(&zip_bytes[pos + 46..pos + 46 + name_len])
                .expect("UTF-8 filename")
                .to_string();
            pos += 46 + name_len + extra_len + comment_len;

            assert_eq!(method, 0, "must be Store");
            assert_ne!(flags & ZIP_FLAG_UTF8, 0, "UTF-8 flag required");
            assert_eq!(cd_comp, cd_uncomp);

            // Verify matching LFH
            assert_eq!(read_u32(&zip_bytes, lfh_off), ZIP_SIG_LFH);
            let lfh_flags = read_u16(&zip_bytes, lfh_off + 6);
            let lfh_name_len = read_u16(&zip_bytes, lfh_off + 26) as usize;
            let lfh_extra_len = read_u16(&zip_bytes, lfh_off + 28) as usize;
            let data_start = lfh_off + 30 + lfh_name_len + lfh_extra_len;
            let data = zip_bytes[data_start..data_start + cd_uncomp].to_vec();

            if !name.ends_with('/') {
                assert_ne!(lfh_flags & ZIP_FLAG_DATA_DESC, 0, "data descriptor bit 3 required");
                let dd_off = data_start + cd_uncomp;
                assert_eq!(read_u32(&zip_bytes, dd_off), ZIP_SIG_DATA_DESC);
                assert_eq!(read_u32(&zip_bytes, dd_off + 4), cd_crc);
                assert_eq!(read_u32(&zip_bytes, dd_off + 8) as usize, cd_comp);
                assert_eq!(read_u32(&zip_bytes, dd_off + 12) as usize, cd_uncomp);
            }

            let mut h = Crc32::new();
            h.update(&data);
            assert_eq!(h.finalize(), cd_crc, "CRC mismatch for {name}");
            parsed.insert(name, data);
        }

        assert!(parsed.contains_key("分享目录/"));
        assert!(parsed.contains_key("分享目录/空子目录/"));
        assert_eq!(parsed.get("分享目录/readme.txt").unwrap(), b"hello zip!");
        assert_eq!(parsed.get("分享目录/文档/中文测试.bin").unwrap(), &big_data);
        assert_eq!(parsed.get("分享目录/zero.txt").unwrap(), b"");
        assert!(!parsed.keys().any(|k| k.contains(".part")));
    }

    #[test]
    fn test_zip_store_zip64_cd_and_eocd_layout() {
        let entries = vec![ZipEntryMeta {
            name: "huge/file.bin".to_string(),
            is_dir: false,
            dos_time: 0,
            dos_date: (1 << 5) | 1,
            crc32: 0x1234_5678,
            size: 5_000_000_000,
            local_header_offset: 6_000_000_000,
            used_zip64_desc: true,
        }];
        let mut buf = Vec::new();
        let mut cw = CountingWriter::new(&mut buf);
        write_zip_cd_and_eocd(&mut cw, &entries, 0xFFFF_FFFF, 0xFFFF).expect("write zip64 cd");

        // CDH header check
        assert_eq!(read_u32(&buf, 0), ZIP_SIG_CDH);
        assert_eq!(read_u16(&buf, 6), ZIP_VERSION_45);
        assert_eq!(read_u32(&buf, 20), u32::MAX);
        assert_eq!(read_u32(&buf, 24), u32::MAX);
        assert_eq!(read_u16(&buf, 30), 28); // 4-byte header + 3 * 8-byte fields
        assert_eq!(read_u32(&buf, 42), u32::MAX);
        let extra_off = 46 + "huge/file.bin".len();
        assert_eq!(read_u16(&buf, extra_off), 0x0001);
        assert_eq!(read_u16(&buf, extra_off + 2), 24);
        assert_eq!(read_u64(&buf, extra_off + 4), 5_000_000_000);
        assert_eq!(read_u64(&buf, extra_off + 12), 5_000_000_000);
        assert_eq!(read_u64(&buf, extra_off + 20), 6_000_000_000);

        // Also force ZIP64 EOCD emission by passing small limit thresholds.
        let mut buf2 = Vec::new();
        let mut cw2 = CountingWriter::new(&mut buf2);
        write_zip_cd_and_eocd(&mut cw2, &entries, 10, 1).expect("write zip64 eocd");
        assert!(buf2.windows(4).any(|w| w == ZIP_SIG_EOCD64.to_le_bytes()));
        assert!(buf2.windows(4).any(|w| w == ZIP_SIG_EOCD64_LOC.to_le_bytes()));
        let eocd_off = buf2.len() - 22;
        assert_eq!(read_u32(&buf2, eocd_off), ZIP_SIG_EOCD);
        assert_eq!(read_u16(&buf2, eocd_off + 10), u16::MAX);
        assert_eq!(read_u32(&buf2, eocd_off + 12), u32::MAX);
    }

    #[test]
    fn test_zip_store_python_zipfile_interop() {
        let src = TempDir::new("zip_py_src");
        let zip_dir = TempDir::new("zip_py_out");
        let zip_path = zip_dir.path.join("sample.zip");
        write_file_bytes(&src.path.join("a.txt"), b"alpha 123");
        write_file_bytes(&src.path.join("中文").join("说明.md"), "# 标题\n内容".as_bytes());
        fs::create_dir_all(src.path.join("empty_dir")).unwrap();

        let out_file = File::create(&zip_path).unwrap();
        write_folder_zip_stream(&src.path, "测试包", out_file, None).unwrap();

        let py_check = std::process::Command::new("python")
            .arg("-c")
            .arg(
                "import sys, zipfile; \
                 z = zipfile.ZipFile(sys.argv[1]); \
                 assert z.testzip() is None; \
                 names = set(z.namelist()); \
                 assert '测试包/' in names and '测试包/empty_dir/' in names; \
                 assert z.read('测试包/a.txt') == b'alpha 123'; \
                 assert z.read('测试包/中文/说明.md').decode('utf-8') == '# 标题\\n内容'; \
                 print('PY_ZIP_OK')",
            )
            .arg(&zip_path)
            .output();

        if let Ok(out) = py_check {
            if out.status.success() {
                assert!(String::from_utf8_lossy(&out.stdout).contains("PY_ZIP_OK"));
            } else {
                // Only fail if python actually ran our script and rejected the zip (not if python shim is missing).
                let stderr = String::from_utf8_lossy(&out.stderr);
                if stderr.contains("AssertionError") || stderr.contains("BadZipFile") {
                    panic!("Python zipfile rejected Store-ZIP: {stderr}");
                }
            }
        }
    }
}
