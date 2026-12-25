use crate::core::{
    MAX_CLIPBOARD_IMAGE_BYTES, normalize_clipboard_text, sha256_hex, sha256_text_hex,
};
use crate::state::AppState;
use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::{Arc, Mutex, OnceLock};

const MAX_RAW_DIB_BYTES: usize = 64 * 1024 * 1024;
const MAX_IMAGE_DIM: u32 = 16_384;
const MAX_DECODED_IMAGE_BYTES: usize = 128 * 1024 * 1024;
const RECENT_HASH_CAP: usize = 32;
const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'];

const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;
const BI_ALPHABITFIELDS: u32 = 6;
const LCS_SRGB: u32 = 0x7352_4742;
const LCS_GM_IMAGES: u32 = 4;

#[derive(Default)]
struct HashRing {
    items: VecDeque<String>,
}

impl HashRing {
    fn record(&mut self, hash: &str) {
        if hash.is_empty() {
            return;
        }
        if let Some(pos) = self.items.iter().position(|h| h == hash) {
            self.items.remove(pos);
        }
        if self.items.len() >= RECENT_HASH_CAP {
            self.items.pop_front();
        }
        self.items.push_back(hash.to_string());
    }

    fn contains(&self, hash: &str) -> bool {
        !hash.is_empty() && self.items.iter().any(|h| h == hash)
    }
}

fn recent_written_hashes() -> &'static Mutex<HashRing> {
    static RING: OnceLock<Mutex<HashRing>> = OnceLock::new();
    RING.get_or_init(|| Mutex::new(HashRing::default()))
}

fn record_written_hash(hash: &str) {
    if let Ok(mut ring) = recent_written_hashes().lock() {
        ring.record(hash);
    }
}

fn is_recent_written_hash(hash: &str) -> bool {
    recent_written_hashes()
        .lock()
        .map(|ring| ring.contains(hash))
        .unwrap_or(false)
}

#[inline]
fn read_u16_le(buf: &[u8], off: usize) -> Option<u16> {
    let bytes: [u8; 2] = buf.get(off..off + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(bytes))
}

#[inline]
fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
    let bytes: [u8; 4] = buf.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

#[inline]
fn read_i32_le(buf: &[u8], off: usize) -> Option<i32> {
    let bytes: [u8; 4] = buf.get(off..off + 4)?.try_into().ok()?;
    Some(i32::from_le_bytes(bytes))
}

#[inline]
fn extract_mask_channel(value: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max_val = mask >> shift;
    if max_val == 0 {
        return 0;
    }
    let raw = (value & mask) >> shift;
    if max_val == 255 {
        raw as u8
    } else {
        ((raw as u64 * 255 + (max_val as u64 / 2)) / max_val as u64) as u8
    }
}

pub fn dib_to_png(dib: &[u8]) -> Result<Vec<u8>, String> {
    if dib.len() < 40 {
        return Err("DIB 数据过短，缺少 BITMAPINFOHEADER".to_string());
    }
    if dib.len() > MAX_RAW_DIB_BYTES {
        return Err("DIB 数据超过 64MB 安全上限".to_string());
    }

    let header_size = read_u32_le(dib, 0).ok_or("无效 DIB header_size")? as usize;
    if header_size < 40 || header_size > dib.len() {
        return Err(format!("不支持的 DIB 头长度: {header_size}"));
    }

    let width_i32 = read_i32_le(dib, 4).ok_or("无效 DIB 宽度")?;
    let height_i32 = read_i32_le(dib, 8).ok_or("无效 DIB 高度")?;
    let bit_count = read_u16_le(dib, 14).ok_or("无效 DIB 位深")?;
    let compression = read_u32_le(dib, 16).ok_or("无效 DIB 压缩类型")?;
    let clr_used = read_u32_le(dib, 32).ok_or("无效 DIB 调色板数量")?;

    if width_i32 <= 0 || height_i32 == 0 {
        return Err("DIB 图片尺寸无效".to_string());
    }
    let width = width_i32 as u32;
    let height = height_i32.unsigned_abs();
    let top_down = height_i32 < 0;

    if width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
        return Err(format!("DIB 图片尺寸超出限制: {width}x{height}"));
    }
    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .ok_or("DIB 像素数量溢出")?;
    let rgba_len = pixel_count.checked_mul(4).ok_or("DIB RGBA 缓冲溢出")?;
    if rgba_len > MAX_DECODED_IMAGE_BYTES {
        return Err("DIB 解码后内存超过 128MB 安全上限".to_string());
    }

    let has_inline_masks = header_size >= 52;
    let extra_mask_bytes = if !has_inline_masks {
        match compression {
            BI_BITFIELDS => 12usize,
            BI_ALPHABITFIELDS => 16usize,
            _ => 0usize,
        }
    } else {
        0usize
    };

    let masks_off = if has_inline_masks { 40 } else { header_size };
    let (r_mask, g_mask, b_mask, a_mask) = match compression {
        BI_BITFIELDS | BI_ALPHABITFIELDS => {
            let needed = if compression == BI_ALPHABITFIELDS || header_size >= 56 {
                16
            } else {
                12
            };
            if masks_off + needed > dib.len() {
                return Err("DIB bitfields 掩码截断".to_string());
            }
            let r = read_u32_le(dib, masks_off).unwrap_or(0);
            let g = read_u32_le(dib, masks_off + 4).unwrap_or(0);
            let b = read_u32_le(dib, masks_off + 8).unwrap_or(0);
            let a = if needed == 16 {
                read_u32_le(dib, masks_off + 12).unwrap_or(0)
            } else {
                0
            };
            (r, g, b, a)
        }
        BI_RGB => {
            if bit_count == 32 {
                (0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000)
            } else if bit_count == 16 {
                (0x7C00, 0x03E0, 0x001F, 0)
            } else {
                (0, 0, 0, 0)
            }
        }
        other => {
            return Err(format!("不支持的 DIB 压缩格式: {other}"));
        }
    };

    let palette_entries = if clr_used > 0 {
        clr_used as usize
    } else if bit_count <= 8 {
        1usize << bit_count
    } else {
        0usize
    };
    let palette_off = header_size
        .checked_add(extra_mask_bytes)
        .ok_or("DIB 调色板偏移溢出")?;
    let palette_bytes = palette_entries
        .checked_mul(4)
        .ok_or("DIB 调色板长度溢出")?;
    let pixels_off = palette_off
        .checked_add(palette_bytes)
        .ok_or("DIB 像素偏移溢出")?;
    if pixels_off > dib.len() {
        return Err("DIB 头/调色板超出数据范围".to_string());
    }

    let row_bits = (width as usize)
        .checked_mul(bit_count as usize)
        .ok_or("DIB 行宽溢出")?;
    let stride = row_bits
        .checked_add(31)
        .map(|v| (v / 32) * 4)
        .ok_or("DIB 行步长溢出")?;
    let needed_pixels = stride
        .checked_mul(height as usize)
        .ok_or("DIB 像素数据长度溢出")?;
    if pixels_off
        .checked_add(needed_pixels)
        .is_none_or(|end| end > dib.len())
    {
        return Err("DIB 像素数据不完整".to_string());
    }

    let palette = &dib[palette_off..pixels_off];
    let pixels = &dib[pixels_off..pixels_off + needed_pixels];
    let mut rgba = vec![0u8; rgba_len];
    let mut any_nonzero_alpha = false;
    let check_alpha = bit_count == 32 && a_mask != 0;

    for dst_y in 0..height as usize {
        let src_y = if top_down {
            dst_y
        } else {
            (height as usize) - 1 - dst_y
        };
        let src_row = &pixels[src_y * stride..(src_y + 1) * stride];
        let dst_row = &mut rgba[dst_y * width as usize * 4..(dst_y + 1) * width as usize * 4];

        match bit_count {
            32 => {
                for x in 0..width as usize {
                    let s = x * 4;
                    let val = u32::from_le_bytes([
                        src_row[s],
                        src_row[s + 1],
                        src_row[s + 2],
                        src_row[s + 3],
                    ]);
                    let (r, g, b, a) = if compression == BI_RGB {
                        (src_row[s + 2], src_row[s + 1], src_row[s], src_row[s + 3])
                    } else {
                        let a = if a_mask != 0 {
                            extract_mask_channel(val, a_mask)
                        } else {
                            255
                        };
                        (
                            extract_mask_channel(val, r_mask),
                            extract_mask_channel(val, g_mask),
                            extract_mask_channel(val, b_mask),
                            a,
                        )
                    };
                    if a != 0 {
                        any_nonzero_alpha = true;
                    }
                    let d = x * 4;
                    dst_row[d] = r;
                    dst_row[d + 1] = g;
                    dst_row[d + 2] = b;
                    dst_row[d + 3] = if check_alpha { a } else { 255 };
                }
            }
            24 => {
                for x in 0..width as usize {
                    let s = x * 3;
                    let d = x * 4;
                    dst_row[d] = src_row[s + 2];
                    dst_row[d + 1] = src_row[s + 1];
                    dst_row[d + 2] = src_row[s];
                    dst_row[d + 3] = 255;
                }
            }
            16 => {
                for x in 0..width as usize {
                    let s = x * 2;
                    let val = u16::from_le_bytes([src_row[s], src_row[s + 1]]) as u32;
                    let d = x * 4;
                    dst_row[d] = extract_mask_channel(val, r_mask);
                    dst_row[d + 1] = extract_mask_channel(val, g_mask);
                    dst_row[d + 2] = extract_mask_channel(val, b_mask);
                    dst_row[d + 3] = 255;
                }
            }
            8 => {
                if palette.is_empty() {
                    return Err("8 位 DIB 缺少调色板".to_string());
                }
                for x in 0..width as usize {
                    let idx = src_row[x] as usize;
                    let entry_off = idx * 4;
                    let (r, g, b) = if entry_off + 3 <= palette.len() {
                        (
                            palette[entry_off + 2],
                            palette[entry_off + 1],
                            palette[entry_off],
                        )
                    } else {
                        (0, 0, 0)
                    };
                    let d = x * 4;
                    dst_row[d] = r;
                    dst_row[d + 1] = g;
                    dst_row[d + 2] = b;
                    dst_row[d + 3] = 255;
                }
            }
            other => {
                return Err(format!("不支持的 DIB 位深: {other}"));
            }
        }
    }

    // 许多 Windows 截图工具在 32bpp BI_RGB/BITFIELDS DIB 中将 Alpha 字节全写为 0；
    // 若整张图没有任何非零 Alpha，则按不透明 RGB 编码，避免误变成全透明图。
    let use_rgba = check_alpha && any_nonzero_alpha;
    let mut out = Vec::with_capacity((rgba_len / 4).min(2 * 1024 * 1024));
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        if use_rgba {
            encoder.set_color(png::ColorType::Rgba);
            let mut writer = encoder
                .write_header()
                .map_err(|e| format!("写入 PNG 头失败: {e}"))?;
            writer
                .write_image_data(&rgba)
                .map_err(|e| format!("写入 PNG 像素失败: {e}"))?;
        } else {
            encoder.set_color(png::ColorType::Rgb);
            let mut rgb = Vec::with_capacity(pixel_count * 3);
            for px in rgba.chunks_exact(4) {
                rgb.push(px[0]);
                rgb.push(px[1]);
                rgb.push(px[2]);
            }
            let mut writer = encoder
                .write_header()
                .map_err(|e| format!("写入 PNG 头失败: {e}"))?;
            writer
                .write_image_data(&rgb)
                .map_err(|e| format!("写入 PNG 像素失败: {e}"))?;
        }
    }

    if out.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        return Err("编码后的 PNG 截图超过 20MB 上限".to_string());
    }
    Ok(out)
}

pub fn png_to_dib_and_dibv5(png_bytes: &[u8]) -> Result<(Vec<u8>, Vec<u8>), String> {
    if png_bytes.is_empty() {
        return Err("PNG 数据为空".to_string());
    }
    if png_bytes.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        return Err("PNG 截图超过 20MB 上限".to_string());
    }
    if !png_bytes.starts_with(&PNG_SIGNATURE) {
        return Err("无效的 PNG 文件头".to_string());
    }

    let mut limits = png::Limits::default();
    limits.bytes = MAX_DECODED_IMAGE_BYTES;
    let mut decoder = png::Decoder::new_with_limits(Cursor::new(png_bytes), limits);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("解析 PNG 头失败: {e}"))?;
    let info_w = reader.info().width;
    let info_h = reader.info().height;
    if info_w == 0 || info_h == 0 || info_w > MAX_IMAGE_DIM || info_h > MAX_IMAGE_DIM {
        return Err(format!("PNG 尺寸超出限制: {info_w}x{info_h}"));
    }

    let buf_size = reader
        .output_buffer_size()
        .ok_or("PNG 解码缓冲大小溢出")?;
    if buf_size > MAX_DECODED_IMAGE_BYTES {
        return Err("PNG 解码内存超过 128MB 安全上限".to_string());
    }

    let mut src = vec![0u8; buf_size];
    let output_info = reader
        .next_frame(&mut src)
        .map_err(|e| format!("解码 PNG 像素失败: {e}"))?;
    let width = output_info.width as usize;
    let height = output_info.height as usize;
    let pixels = &src[..output_info.buffer_size()];
    let row_bytes = width.checked_mul(4).ok_or("DIB 行宽溢出")?;
    let image_size = row_bytes.checked_mul(height).ok_or("DIB 图像大小溢出")?;
    if image_size > MAX_RAW_DIB_BYTES {
        return Err("转换后的 DIB 数据超过 64MB 安全上限".to_string());
    }

    let mut bgra = vec![0u8; image_size];
    let src_stride = output_info.line_size;
    for src_y in 0..height {
        let dst_y = height - 1 - src_y; // bottom-up DIB for maximum Windows compatibility
        let src_row = &pixels[src_y * src_stride..(src_y + 1) * src_stride];
        let dst_row = &mut bgra[dst_y * row_bytes..(dst_y + 1) * row_bytes];
        match output_info.color_type {
            png::ColorType::Rgba => {
                for x in 0..width {
                    let s = x * 4;
                    let d = x * 4;
                    dst_row[d] = src_row[s + 2];
                    dst_row[d + 1] = src_row[s + 1];
                    dst_row[d + 2] = src_row[s];
                    dst_row[d + 3] = src_row[s + 3];
                }
            }
            png::ColorType::Rgb => {
                for x in 0..width {
                    let s = x * 3;
                    let d = x * 4;
                    dst_row[d] = src_row[s + 2];
                    dst_row[d + 1] = src_row[s + 1];
                    dst_row[d + 2] = src_row[s];
                    dst_row[d + 3] = 255;
                }
            }
            png::ColorType::GrayscaleAlpha => {
                for x in 0..width {
                    let s = x * 2;
                    let d = x * 4;
                    let g = src_row[s];
                    dst_row[d] = g;
                    dst_row[d + 1] = g;
                    dst_row[d + 2] = g;
                    dst_row[d + 3] = src_row[s + 1];
                }
            }
            png::ColorType::Grayscale => {
                for x in 0..width {
                    let d = x * 4;
                    let g = src_row[x];
                    dst_row[d] = g;
                    dst_row[d + 1] = g;
                    dst_row[d + 2] = g;
                    dst_row[d + 3] = 255;
                }
            }
            other => {
                return Err(format!("不支持的 PNG 解码颜色格式: {other:?}"));
            }
        }
    }

    // CF_DIB (BITMAPINFOHEADER, 40 bytes)
    let mut dib = Vec::with_capacity(40 + image_size);
    dib.extend_from_slice(&40u32.to_le_bytes());
    dib.extend_from_slice(&(width as i32).to_le_bytes());
    dib.extend_from_slice(&(height as i32).to_le_bytes());
    dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    dib.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    dib.extend_from_slice(&BI_RGB.to_le_bytes());
    dib.extend_from_slice(&(image_size as u32).to_le_bytes());
    dib.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    dib.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    dib.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    dib.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant
    dib.extend_from_slice(&bgra);

    // CF_DIBV5 (BITMAPV5HEADER, 124 bytes)
    let mut dibv5 = Vec::with_capacity(124 + image_size);
    dibv5.extend_from_slice(&124u32.to_le_bytes());
    dibv5.extend_from_slice(&(width as i32).to_le_bytes());
    dibv5.extend_from_slice(&(height as i32).to_le_bytes());
    dibv5.extend_from_slice(&1u16.to_le_bytes()); // bV5Planes
    dibv5.extend_from_slice(&32u16.to_le_bytes()); // bV5BitCount
    dibv5.extend_from_slice(&BI_BITFIELDS.to_le_bytes());
    dibv5.extend_from_slice(&(image_size as u32).to_le_bytes());
    dibv5.extend_from_slice(&0i32.to_le_bytes()); // bV5XPelsPerMeter
    dibv5.extend_from_slice(&0i32.to_le_bytes()); // bV5YPelsPerMeter
    dibv5.extend_from_slice(&0u32.to_le_bytes()); // bV5ClrUsed
    dibv5.extend_from_slice(&0u32.to_le_bytes()); // bV5ClrImportant
    dibv5.extend_from_slice(&0x00FF_0000u32.to_le_bytes()); // RedMask
    dibv5.extend_from_slice(&0x0000_FF00u32.to_le_bytes()); // GreenMask
    dibv5.extend_from_slice(&0x0000_00FFu32.to_le_bytes()); // BlueMask
    dibv5.extend_from_slice(&0xFF00_0000u32.to_le_bytes()); // AlphaMask
    dibv5.extend_from_slice(&LCS_SRGB.to_le_bytes()); // bV5CSType
    dibv5.extend_from_slice(&[0u8; 36]); // bV5Endpoints
    dibv5.extend_from_slice(&0u32.to_le_bytes()); // bV5GammaRed
    dibv5.extend_from_slice(&0u32.to_le_bytes()); // bV5GammaGreen
    dibv5.extend_from_slice(&0u32.to_le_bytes()); // bV5GammaBlue
    dibv5.extend_from_slice(&LCS_GM_IMAGES.to_le_bytes()); // bV5Intent
    dibv5.extend_from_slice(&0u32.to_le_bytes()); // bV5ProfileData
    dibv5.extend_from_slice(&0u32.to_le_bytes()); // bV5ProfileSize
    dibv5.extend_from_slice(&0u32.to_le_bytes()); // bV5Reserved
    dibv5.extend_from_slice(&bgra);

    Ok((dib, dibv5))
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows::Win32::Foundation::{
        GlobalFree, HANDLE, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM,
    };
    use windows::Win32::System::DataExchange::{
        AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
        GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
        RegisterClipboardFormatW, RemoveClipboardFormatListener, SetClipboardData,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
    };
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        HWND_MESSAGE, MSG, PostThreadMessageW, RegisterClassW, TranslateMessage, WINDOW_EX_STYLE,
        WINDOW_STYLE, WM_CLIPBOARDUPDATE, WM_QUIT, WNDCLASSW,
    };
    use windows::core::PCWSTR;

    const CF_DIB: u32 = 8;
    const CF_UNICODETEXT: u32 = 13;
    const CF_DIBV5: u32 = 17;

    static GLOBAL_STATE: OnceLock<Arc<AppState>> = OnceLock::new();
    static LISTENER_TID: AtomicU32 = AtomicU32::new(0);
    static LAST_SEEN_SEQ: AtomicU32 = AtomicU32::new(0);
    static PNG_FORMAT_ID: OnceLock<u32> = OnceLock::new();

    enum ClipboardSnapshot {
        Text(String),
        Png(Vec<u8>),
        Dib(Vec<u8>),
    }

    fn png_format_id() -> u32 {
        *PNG_FORMAT_ID.get_or_init(|| {
            let name: Vec<u16> = "PNG\0".encode_utf16().collect();
            unsafe { RegisterClipboardFormatW(PCWSTR(name.as_ptr())) }
        })
    }

    unsafe fn open_clipboard_retry() -> bool {
        for _ in 0..6 {
            if unsafe { OpenClipboard(None).is_ok() } {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        false
    }

    unsafe fn read_hglobal_bytes(format: u32, max_bytes: usize) -> Option<Vec<u8>> {
        let handle: HANDLE = unsafe { GetClipboardData(format).ok()? };
        let hmem = HGLOBAL(handle.0);
        let size = unsafe { GlobalSize(hmem) };
        if size == 0 || size > max_bytes {
            return None;
        }
        let ptr = unsafe { GlobalLock(hmem) as *const u8 };
        if ptr.is_null() {
            return None;
        }
        let slice = unsafe { std::slice::from_raw_parts(ptr, size) };
        let out = slice.to_vec();
        let _ = unsafe { GlobalUnlock(hmem) };
        Some(out)
    }

    unsafe fn read_text_locked() -> Option<String> {
        if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT).is_err() } {
            return None;
        }
        let handle: HANDLE = unsafe { GetClipboardData(CF_UNICODETEXT).ok()? };
        let hmem = HGLOBAL(handle.0);
        let ptr = unsafe { GlobalLock(hmem) as *const u16 };
        if ptr.is_null() {
            return None;
        }
        let max_bytes = unsafe { GlobalSize(hmem) };
        let max_u16 = max_bytes / 2;
        let slice = unsafe { std::slice::from_raw_parts(ptr, max_u16) };
        let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        let text = String::from_utf16_lossy(&slice[..end]);
        let _ = unsafe { GlobalUnlock(hmem) };
        Some(text)
    }

    fn read_clipboard_snapshot() -> Option<ClipboardSnapshot> {
        unsafe {
            if !open_clipboard_retry() {
                return None;
            }
            let snap = (|| -> Option<ClipboardSnapshot> {
                // 优先读取文本，避免 Excel/Word 富文本附带的渲染位图被误判为截图
                if let Some(text) = read_text_locked() {
                    let norm = normalize_clipboard_text(&text);
                    if !norm.is_empty() {
                        return Some(ClipboardSnapshot::Text(norm));
                    }
                }

                let png_fmt = png_format_id();
                if png_fmt != 0 && IsClipboardFormatAvailable(png_fmt).is_ok() {
                    if let Some(bytes) = read_hglobal_bytes(png_fmt, MAX_CLIPBOARD_IMAGE_BYTES)
                        && bytes.starts_with(&PNG_SIGNATURE)
                    {
                        return Some(ClipboardSnapshot::Png(bytes));
                    }
                }
                if IsClipboardFormatAvailable(CF_DIBV5).is_ok()
                    && let Some(bytes) = read_hglobal_bytes(CF_DIBV5, MAX_RAW_DIB_BYTES)
                {
                    return Some(ClipboardSnapshot::Dib(bytes));
                }
                if IsClipboardFormatAvailable(CF_DIB).is_ok()
                    && let Some(bytes) = read_hglobal_bytes(CF_DIB, MAX_RAW_DIB_BYTES)
                {
                    return Some(ClipboardSnapshot::Dib(bytes));
                }
                None
            })();
            let _ = CloseClipboard();
            snap
        }
    }

    unsafe fn set_hglobal_data(format: u32, data: &[u8]) -> bool {
        let Ok(hmem) = (unsafe { GlobalAlloc(GMEM_MOVEABLE, data.len()) }) else {
            return false;
        };
        let dst = unsafe { GlobalLock(hmem) as *mut u8 };
        if dst.is_null() {
            let _ = unsafe { GlobalFree(Some(hmem)) };
            return false;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len());
            let _ = GlobalUnlock(hmem);
            if SetClipboardData(format, Some(HANDLE(hmem.0))).is_ok() {
                // 成功后系统接管 hmem 所有权，不要再释放
                true
            } else {
                let _ = GlobalFree(Some(hmem));
                false
            }
        }
    }

    pub fn write_system_clipboard(text: &str) {
        let norm = normalize_clipboard_text(text);
        let hash = sha256_text_hex(&norm);
        record_written_hash(&hash);

        let win_text = norm.replace('\n', "\r\n");
        let mut utf16: Vec<u16> = win_text.encode_utf16().collect();
        utf16.push(0);
        let raw_bytes: &[u8] =
            unsafe { std::slice::from_raw_parts(utf16.as_ptr() as *const u8, utf16.len() * 2) };

        unsafe {
            if !open_clipboard_retry() {
                return;
            }
            let _ = EmptyClipboard();
            let _ = set_hglobal_data(CF_UNICODETEXT, raw_bytes);
            LAST_SEEN_SEQ.store(GetClipboardSequenceNumber(), Ordering::SeqCst);
            let _ = CloseClipboard();
        }
    }

    pub fn write_system_clipboard_image(png_bytes: &[u8]) -> Result<(), String> {
        if png_bytes.is_empty() {
            return Err("PNG 数据为空".to_string());
        }
        if png_bytes.len() > MAX_CLIPBOARD_IMAGE_BYTES {
            return Err("PNG 截图超过 20MB 上限".to_string());
        }
        let (dib, dibv5) = png_to_dib_and_dibv5(png_bytes)?;
        let hash = sha256_hex(png_bytes);
        record_written_hash(&hash);

        let png_fmt = png_format_id();
        unsafe {
            if !open_clipboard_retry() {
                return Err("无法打开系统剪贴板".to_string());
            }
            let _ = EmptyClipboard();
            let mut wrote = false;
            if png_fmt != 0 {
                wrote |= set_hglobal_data(png_fmt, png_bytes);
            }
            wrote |= set_hglobal_data(CF_DIBV5, &dibv5);
            wrote |= set_hglobal_data(CF_DIB, &dib);
            LAST_SEEN_SEQ.store(GetClipboardSequenceNumber(), Ordering::SeqCst);
            let _ = CloseClipboard();
            if wrote {
                Ok(())
            } else {
                Err("写入系统剪贴板图片失败".to_string())
            }
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_CLIPBOARDUPDATE
            && let Some(state) = GLOBAL_STATE.get()
        {
            let seq = unsafe { GetClipboardSequenceNumber() };
            let prev = LAST_SEEN_SEQ.swap(seq, Ordering::SeqCst);
            if seq == 0 || seq != prev {
                if let Some(snapshot) = read_clipboard_snapshot() {
                    match snapshot {
                        ClipboardSnapshot::Text(norm) => {
                            let hash = sha256_text_hex(&norm);
                            if !is_recent_written_hash(&hash) && !state.is_recent_clip_hash(&hash) {
                                state.on_local_clipboard_text(&norm);
                            }
                        }
                        ClipboardSnapshot::Png(png_bytes) => {
                            let hash = sha256_hex(&png_bytes);
                            if !is_recent_written_hash(&hash) && !state.is_recent_clip_hash(&hash) {
                                state.on_local_clipboard_image(png_bytes);
                            }
                        }
                        ClipboardSnapshot::Dib(dib_bytes) => match dib_to_png(&dib_bytes) {
                            Ok(png_bytes) => {
                                let hash = sha256_hex(&png_bytes);
                                if !is_recent_written_hash(&hash)
                                    && !state.is_recent_clip_hash(&hash)
                                {
                                    state.on_local_clipboard_image(png_bytes);
                                }
                            }
                            Err(e) => {
                                eprintln!("[clipboard] DIB->PNG conversion skipped: {e}");
                            }
                        },
                    }
                }
            }
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    pub fn spawn_clipboard_watcher(state: Arc<AppState>) {
        // 初始化基准序列号与文本哈希，避免启动时把历史剪贴板当作新内容推送
        let seq = unsafe { GetClipboardSequenceNumber() };
        LAST_SEEN_SEQ.store(seq, Ordering::SeqCst);
        if let Some(ClipboardSnapshot::Text(norm)) = read_clipboard_snapshot() {
            let hash = sha256_text_hex(&norm);
            record_written_hash(&hash);
        }
        let _ = GLOBAL_STATE.set(Arc::clone(&state));

        std::thread::Builder::new()
            .name("win32-clipboard".to_string())
            .spawn(move || unsafe {
                LISTENER_TID.store(GetCurrentThreadId(), Ordering::SeqCst);

                let hinstance = GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0));
                let class_name: Vec<u16> = "LanToolboxClipListener\0".encode_utf16().collect();
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(wnd_proc),
                    hInstance: hinstance.unwrap_or_default(),
                    lpszClassName: PCWSTR(class_name.as_ptr()),
                    ..Default::default()
                };
                let _ = RegisterClassW(&wc);

                let Ok(hwnd) = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    PCWSTR(class_name.as_ptr()),
                    PCWSTR(class_name.as_ptr()),
                    WINDOW_STYLE(0),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    hinstance,
                    None,
                ) else {
                    return;
                };

                let _ = AddClipboardFormatListener(hwnd);

                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    if state.is_stopping() {
                        break;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                let _ = RemoveClipboardFormatListener(hwnd);
                let _ = DestroyWindow(hwnd);
            })
            .ok();
    }

    pub fn stop_clipboard_watcher() {
        let tid = LISTENER_TID.load(Ordering::SeqCst);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
    }
}

#[cfg(windows)]
pub fn write_system_clipboard(text: &str) {
    win::write_system_clipboard(text);
}

#[cfg(windows)]
pub fn write_system_clipboard_image(png_bytes: &[u8]) -> Result<(), String> {
    win::write_system_clipboard_image(png_bytes)
}

#[cfg(windows)]
pub fn spawn_clipboard_watcher(state: Arc<AppState>) {
    win::spawn_clipboard_watcher(state);
}

#[cfg(windows)]
pub fn stop_clipboard_watcher() {
    win::stop_clipboard_watcher();
}

#[cfg(not(windows))]
pub fn write_system_clipboard(_text: &str) {}

#[cfg(not(windows))]
pub fn write_system_clipboard_image(_png_bytes: &[u8]) -> Result<(), String> {
    Err("当前平台不支持写入系统剪贴板图片".to_string())
}

#[cfg(not(windows))]
pub fn spawn_clipboard_watcher(_state: Arc<AppState>) {}

#[cfg(not(windows))]
pub fn stop_clipboard_watcher() {}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_32bpp_dib(width: i32, height: i32, bgra_rows: &[[u8; 4]], top_down: bool) -> Vec<u8> {
        let w = width as usize;
        let h = height.unsigned_abs() as usize;
        assert_eq!(bgra_rows.len(), w * h);
        let signed_h = if top_down { -(h as i32) } else { h as i32 };
        let image_size = (w * h * 4) as u32;
        let mut dib = Vec::with_capacity(40 + image_size as usize);
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&width.to_le_bytes());
        dib.extend_from_slice(&signed_h.to_le_bytes());
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&32u16.to_le_bytes());
        dib.extend_from_slice(&BI_RGB.to_le_bytes());
        dib.extend_from_slice(&image_size.to_le_bytes());
        dib.extend_from_slice(&[0u8; 16]);
        for px in bgra_rows {
            dib.extend_from_slice(px);
        }
        dib
    }

    fn decode_png_rgba(png_bytes: &[u8]) -> (u32, u32, png::ColorType, Vec<u8>) {
        let decoder = png::Decoder::new(Cursor::new(png_bytes));
        let mut reader = decoder.read_info().expect("valid png");
        let mut buf = vec![0u8; reader.output_buffer_size().expect("buf size")];
        let info = reader.next_frame(&mut buf).expect("decode frame");
        buf.truncate(info.buffer_size());
        (info.width, info.height, info.color_type, buf)
    }

    #[test]
    fn test_dib_to_png_bottom_up_32bpp_all_zero_alpha_becomes_opaque_rgb() {
        // bottom-up 2x2: row 0 in DIB is bottom row (blue, white), row 1 is top row (red, green)
        let dib = make_32bpp_dib(
            2,
            2,
            &[
                [255, 0, 0, 0],     // bottom-left: blue (BGRA)
                [255, 255, 255, 0], // bottom-right: white
                [0, 0, 255, 0],     // top-left: red
                [0, 255, 0, 0],     // top-right: green
            ],
            false,
        );
        let png_bytes = dib_to_png(&dib).expect("dib->png");
        assert!(png_bytes.starts_with(&PNG_SIGNATURE));
        let (w, h, color, data) = decode_png_rgba(&png_bytes);
        assert_eq!((w, h, color), (2, 2, png::ColorType::Rgb));
        // top-left red, top-right green, bottom-left blue, bottom-right white
        assert_eq!(
            data,
            vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255]
        );
    }

    #[test]
    fn test_dib_to_png_top_down_32bpp_preserves_alpha() {
        let dib = make_32bpp_dib(
            2,
            2,
            &[
                [0, 0, 255, 200], // top-left: red a=200
                [0, 255, 0, 128], // top-right: green a=128
                [255, 0, 0, 255], // bottom-left: blue a=255
                [0, 0, 0, 0],     // bottom-right: transparent
            ],
            true,
        );
        let png_bytes = dib_to_png(&dib).expect("dib->png");
        let (w, h, color, data) = decode_png_rgba(&png_bytes);
        assert_eq!((w, h, color), (2, 2, png::ColorType::Rgba));
        assert_eq!(
            data,
            vec![
                255, 0, 0, 200, 0, 255, 0, 128, 0, 0, 255, 255, 0, 0, 0, 0
            ]
        );
    }

    #[test]
    fn test_png_to_dib_and_dibv5_roundtrip() {
        let orig_dib = make_32bpp_dib(
            2,
            2,
            &[
                [10, 20, 30, 255],
                [40, 50, 60, 128],
                [70, 80, 90, 255],
                [100, 110, 120, 64],
            ],
            true,
        );
        let png_bytes = dib_to_png(&orig_dib).expect("dib->png");
        let (dib, dibv5) = png_to_dib_and_dibv5(&png_bytes).expect("png->dib/dibv5");
        assert_eq!(read_u32_le(&dib, 0), Some(40));
        assert_eq!(read_u32_le(&dibv5, 0), Some(124));
        assert_eq!(read_i32_le(&dib, 8), Some(2)); // bottom-up
        let roundtrip_png = dib_to_png(&dib).expect("dib->png roundtrip");
        let (_, _, _, p1) = decode_png_rgba(&png_bytes);
        let (_, _, _, p2) = decode_png_rgba(&roundtrip_png);
        assert_eq!(p1, p2);
        let roundtrip_v5 = dib_to_png(&dibv5).expect("dibv5->png roundtrip");
        let (_, _, _, p3) = decode_png_rgba(&roundtrip_v5);
        assert_eq!(p1, p3);
    }

    #[test]
    fn test_clipboard_image_size_cap() {
        let oversized = vec![0u8; MAX_CLIPBOARD_IMAGE_BYTES + 1];
        assert!(png_to_dib_and_dibv5(&oversized).is_err());
    }

    #[test]
    fn test_sha256_hash_dedup_ring() {
        let mut ring = HashRing::default();
        let h1 = sha256_text_hex("hello\r\nworld");
        let h2 = sha256_text_hex("hello\nworld");
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), 64);
        assert!(h1.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));

        ring.record(&h1);
        assert!(ring.contains(&h2));
        for i in 0..RECENT_HASH_CAP {
            ring.record(&sha256_hex(format!("img-{i}").as_bytes()));
        }
        assert!(!ring.contains(&h1));
        assert!(ring.contains(&sha256_hex(format!("img-{}", RECENT_HASH_CAP - 1).as_bytes())));
    }
}
