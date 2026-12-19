use crate::{ClipResult, Item, MAX_TEXT, READ_FAILED, TOO_LARGE, WRITE_FAILED, picture};
use clipboard_win::{
    Clipboard,
    formats::{CF_BITMAP, CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT},
    is_format_avail as has, raw,
    types::HWND,
};
use image::RgbaImage;
use std::{
    collections::HashMap,
    ffi::c_char,
    io::Cursor,
    path::PathBuf,
    ptr,
    sync::{Mutex, OnceLock},
};

#[path = "windows/monitor.rs"]
mod monitor;
pub(crate) use monitor::Monitor;

const EXCLUDE: &str = "ExcludeClipboardContentFromMonitorProcessing";
const MAX_FILES: usize = 10_000;

// EmptyClipboard after OpenClipboard(NULL) leaves no owner for SetClipboardData.
// Use a message-only system STATIC window for the duration of the write. All
// formats are rendered immediately, so no window or message loop must outlive it.
#[link(name = "user32")]
unsafe extern "system" {
    fn CreateWindowExA(
        ex_style: u32,
        class: *const c_char,
        name: *const c_char,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: HWND,
        menu: HWND,
        instance: HWND,
        param: *mut std::ffi::c_void,
    ) -> HWND;
    fn DestroyWindow(window: HWND) -> i32;
}

struct Owner(HWND);

impl Owner {
    fn new() -> ClipResult<Self> {
        const HWND_MESSAGE: HWND = -3isize as HWND;
        // SAFETY: the system class name is static and NUL-terminated, all
        // optional parameters are null, and HWND_MESSAGE is a Win32 sentinel.
        let window = unsafe {
            CreateWindowExA(
                0,
                c"STATIC".as_ptr(),
                ptr::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if window.is_null() {
            return Err(WRITE_FAILED);
        }
        Ok(Self(window))
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        // SAFETY: this non-Send owner destroys its window on the creating thread.
        unsafe { DestroyWindow(self.0) };
    }
}

pub fn sequence() -> Option<u64> {
    raw::seq_num().map(|n| u64::from(n.get()))
}

pub fn excluded(settings: &crate::recent::Settings) -> bool {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, GetLastError},
        System::{
            DataExchange::GetClipboardOwner,
            Threading::{
                OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
            },
        },
        UI::WindowsAndMessaging::GetWindowThreadProcessId,
    };
    let mut pid = 0;
    // Most image paths fit in a few hundred units; grow only when Windows
    // says the buffer was too small instead of allocating 64 KiB per copy.
    let mut path = vec![0u16; 1024];
    let mut len = path.len() as u32;
    // SAFETY: Win32 owns the HWND. OpenProcess grants query access only;
    // the UTF-16 output buffer holds `len` code units and we close our handle.
    unsafe {
        let owner = GetClipboardOwner();
        if owner.is_null() || GetWindowThreadProcessId(owner, &mut pid) == 0 {
            return true;
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return true;
        }
        let mut ok = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len);
        if ok == 0 && GetLastError() == ERROR_INSUFFICIENT_BUFFER {
            path.resize(32_768, 0);
            len = path.len() as u32;
            ok = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len);
        }
        CloseHandle(process);
        if ok == 0 {
            return true;
        }
    }
    let Ok(path) = String::from_utf16(&path[..len as usize]) else {
        return true;
    };
    path.rsplit('\\')
        .next()
        .is_none_or(|name| name.is_empty() || settings.excludes(name))
}

fn format(name: &'static str) -> ClipResult<u32> {
    // RegisterClipboardFormatW returns the same process-wide ID for a name;
    // cache it instead of repeating the user32 call on every clipboard read.
    static IDS: OnceLock<Mutex<HashMap<&'static str, u32>>> = OnceLock::new();
    let ids = IDS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(&id) = ids.lock().unwrap().get(name) {
        return Ok(id);
    }
    let id = raw::register_format(name)
        .map(|n| n.get())
        .ok_or("无法注册剪贴板格式")?;
    ids.lock().unwrap().insert(name, id);
    Ok(id)
}

fn private() -> ClipResult<bool> {
    // Never fall through to other formats for a concealed clipboard.
    for name in [
        EXCLUDE,
        "Clipboard Viewer Ignore",
        "x-kde-passwordManagerHint",
    ] {
        if has(format(name)?) {
            return Ok(true);
        }
    }
    let history = format("CanIncludeInClipboardHistory")?;
    let mut flag = [0u8; 4];
    Ok(has(history)
        && (raw::get(history, &mut flag).ok() != Some(4) || u32::from_le_bytes(flag) != 1))
}

fn bytes(id: u32, max: usize) -> ClipResult<Vec<u8>> {
    let len = raw::size(id).ok_or(READ_FAILED)?.get();
    if len > max {
        return Err(TOO_LARGE);
    }
    let mut data = vec![0; len];
    if raw::get(id, &mut data).map_err(|_| READ_FAILED)? != len {
        return Err(READ_FAILED);
    }
    Ok(data)
}

fn le_u16(data: &[u8], offset: usize) -> Option<u16> {
    data.get(offset..offset + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
}

fn le_u32(data: &[u8], offset: usize) -> Option<u32> {
    data.get(offset..offset + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

// A packed V4/V5 BI_BITFIELDS DIB stores its RGBA masks inside the header.
// image 0.25's headerless decoder reads them for V3 but seeks 12 bytes past
// the header for V4/V5, shifting the pixels. The same DIB with an equivalent
// 56-byte V3 header decodes correctly.
fn v3_bitfields(data: &mut [u8], header: usize, masks: [u32; 4]) -> usize {
    let start = header - 56;
    data.copy_within(..40, start);
    let out = &mut data[start..header];
    out[..4].copy_from_slice(&56u32.to_le_bytes());
    out[16..20].copy_from_slice(&3u32.to_le_bytes());
    for (dest, mask) in out[40..].as_chunks_mut::<4>().0.iter_mut().zip(masks) {
        dest.copy_from_slice(&mask.to_le_bytes());
    }
    start
}

fn has_alpha(pixels: &[u8]) -> bool {
    pixels.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0)
}

fn decode_dib(mut data: Vec<u8>) -> ClipResult<RgbaImage> {
    let header = le_u32(&data, 0).ok_or(picture::INVALID)? as usize;
    if header < 12 || header > data.len() {
        return Err(picture::INVALID);
    }
    let (bpp, compression) = if header == 12 {
        (le_u16(&data, 10).ok_or(picture::INVALID)?, 0)
    } else {
        if header < 40 {
            return Err(picture::INVALID);
        }
        (
            le_u16(&data, 14).ok_or(picture::INVALID)?,
            le_u32(&data, 16).ok_or(picture::INVALID)?,
        )
    };
    let start = if header >= 108 {
        if matches!(compression, 3 | 6) {
            let masks = [
                le_u32(&data, 40).ok_or(picture::INVALID)?,
                le_u32(&data, 44).ok_or(picture::INVALID)?,
                le_u32(&data, 48).ok_or(picture::INVALID)?,
                le_u32(&data, 52).ok_or(picture::INVALID)?,
            ];
            v3_bitfields(&mut data, header, masks)
        } else if compression == 0 && bpp == 32 && has_alpha(&data[header..]) {
            // V5 BI_RGB 32-bpp may carry alpha in the reserved byte. All-zero
            // reserved bytes mean an opaque copy (the common legacy layout).
            v3_bitfields(
                &mut data,
                header,
                [0x00ff_0000, 0x0000_ff00, 0x0000_00ff, 0xff00_0000],
            )
        } else if header > 124 {
            // Windows accepts extended V5 headers; the image decoder knows
            // only the standard 124-byte one.
            let start = header - 124;
            data.copy_within(..124, start);
            data[start..start + 4].copy_from_slice(&124u32.to_le_bytes());
            start
        } else {
            0
        }
    } else {
        0
    };
    let decoder =
        image::codecs::bmp::BmpDecoder::new_without_file_header(Cursor::new(&data[start..]))
            .map_err(|_| picture::INVALID)?;
    picture::native(decoder)
}

fn decode_bmp(data: &[u8]) -> ClipResult<RgbaImage> {
    let decoder =
        image::codecs::bmp::BmpDecoder::new(Cursor::new(data)).map_err(|_| picture::INVALID)?;
    picture::native(decoder)
}

// Windows 11 converts CF_DIB to CF_DIBV5 incorrectly for 32-bpp BI_BITFIELDS
// (the mask bytes shift the pixel array). Ask for the format the owner put
// on the clipboard first; EnumClipboardFormats lists original formats before
// synthesized conversions.
fn dib_candidates() -> [u32; 2] {
    use windows_sys::Win32::System::DataExchange::EnumClipboardFormats;
    let (mut dib, mut v5) = (None, None);
    let mut current = 0u32;
    for index in 0..128 {
        // SAFETY: called on the clipboard lock held by the caller.
        current = unsafe { EnumClipboardFormats(current) };
        if current == 0 {
            break;
        }
        if current == CF_DIB && dib.is_none() {
            dib = Some(index);
        }
        if current == CF_DIBV5 && v5.is_none() {
            v5 = Some(index);
        }
    }
    match (dib, v5) {
        (Some(d), Some(v)) if d < v => [CF_DIB, CF_DIBV5],
        (Some(_), Some(_)) => [CF_DIBV5, CF_DIB],
        (Some(_), None) => [CF_DIB, CF_DIBV5],
        (None, Some(_)) => [CF_DIBV5, CF_DIB],
        (None, None) => [CF_DIBV5, CF_DIB],
    }
}

#[derive(Debug, PartialEq)]
enum DropKind {
    Files,
    Image,
    Skip,
}

fn drop_kind(has_image: bool, shell_selection: bool, effect: Option<u32>) -> DropKind {
    if effect.is_some_and(|flags| flags & 1 == 0) {
        // A cut must not fall through to its preview.
        DropKind::Skip
    } else if has_image && !(shell_selection && effect.is_some()) {
        // IM clients can include a temporary HDROP alongside a bitmap.
        // Require the shell selection and an explicit copy effect before
        // treating a mixed-format item as a file transfer.
        DropKind::Image
    } else {
        DropKind::Files
    }
}

fn clipboard_files() -> ClipResult<Vec<PathBuf>> {
    // Check the block and entry count before clipboard-win reserves its vector.
    if raw::size(CF_HDROP).ok_or(READ_FAILED)?.get() > 32 * 1024 * 1024 {
        return Err(TOO_LARGE);
    }
    // SAFETY: the clipboard is locked for the entire query. Windows owns this HDROP.
    unsafe {
        let drop = windows_sys::Win32::System::DataExchange::GetClipboardData(CF_HDROP);
        if drop.is_null() {
            return Err(READ_FAILED);
        }
        let count =
            windows_sys::Win32::UI::Shell::DragQueryFileW(drop, u32::MAX, ptr::null_mut(), 0);
        if count == 0 {
            return Err(READ_FAILED); // delayed rendering, retry this generation
        }
        if count as usize > MAX_FILES {
            return Err(TOO_LARGE);
        }
    }
    let mut paths = Vec::new();
    raw::get_file_list_path(&mut paths).map_err(|_| READ_FAILED)?;
    if paths.iter().any(|p| disk_path(p).is_none()) {
        return Ok(Vec::new());
    }
    Ok(paths)
}

// GetClipboardData can trigger delayed rendering, advancing the sequence
// without another application having acquired the clipboard. Recheck the
// rendered formats and return that sequence while we still hold the lock.
fn rendered_sequence(expected: u64) -> ClipResult<Option<u64>> {
    let current = sequence();
    if current != Some(expected) && private()? {
        return Ok(None);
    }
    Ok(current)
}

pub fn read(
    pictures: bool,
    files: bool,
    _explicit: bool,
    expected: u64,
    settings: &crate::recent::Settings,
) -> ClipResult<Option<(Item, u64)>> {
    let png = format("PNG")?;
    let mime_png = format("image/png")?;
    let jpeg = [
        format("JFIF")?,
        format("JPEG")?,
        format("image/jpeg")?,
        format("image/jpg")?,
    ];
    let mut expected = expected;
    let dibs = {
        // Hold the same OpenClipboard lock for the privacy flags and payload.
        let clipboard = Clipboard::new_attempts(10).map_err(|_| READ_FAILED)?;
        if sequence() != Some(expected)
            || private()?
            || (!settings.skip_apps.is_empty() && excluded(settings))
        {
            return Ok(None);
        }
        let has_image = has(png)
            || has(mime_png)
            || jpeg.into_iter().any(has)
            || has(CF_DIBV5)
            || has(CF_DIB)
            || has(CF_BITMAP);
        if has(CF_HDROP) {
            if !files && !has_image {
                return Ok(None);
            }
            let format_id = format("Preferred DropEffect")?;
            let effect = if has(format_id) {
                let mut flag = [0u8; 4];
                if raw::get(format_id, &mut flag).ok() != Some(4) {
                    return Err(READ_FAILED);
                }
                Some(u32::from_le_bytes(flag))
            } else {
                None
            };
            let shell = has_image && has(format("Shell IDList Array")?);
            match drop_kind(has_image, shell, effect) {
                DropKind::Skip => return Ok(None),
                DropKind::Files if !files => return Ok(None),
                DropKind::Files => {
                    let paths = clipboard_files()?;
                    if paths.is_empty() {
                        return Ok(None);
                    }
                    return Ok(rendered_sequence(expected)?.map(|seq| (Item::Files(paths), seq)));
                }
                DropKind::Image => {}
            }
        }
        if !has_image && has(CF_UNICODETEXT) {
            let data = bytes(CF_UNICODETEXT, MAX_TEXT * 2 + 16)?;
            let units: Vec<_> = data
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&p| u16::from_le_bytes(p))
                .take_while(|&u| u != 0)
                .collect();
            // Ignore unterminated allocations and their padding.
            if units.len() < data.len() / 2
                && !units.is_empty()
                && let Ok(text) = String::from_utf16(&units)
            {
                return Ok(rendered_sequence(expected)?.map(|seq| (Item::Text(text), seq)));
            }
        }
        if !has_image || !pictures {
            return Ok(None);
        }
        let dibs = dib_candidates();
        drop(clipboard);
        dibs
    };
    // Decode outside the clipboard lock. A delayed-rendered format can bump
    // the sequence while it is read; keep that sequence so the worker does not
    // mistake our own read for a new copy.
    let mut last_error = None;
    for id in [png, mime_png]
        .into_iter()
        .chain(dibs)
        .chain(jpeg)
        .chain([CF_BITMAP])
    {
        if !has(id) {
            continue;
        }
        let (data, seq) = {
            let clipboard = Clipboard::new_attempts(10).map_err(|_| READ_FAILED)?;
            if sequence() != Some(expected) || private()? {
                return Ok(None);
            }
            let data = if id == CF_BITMAP {
                use windows_sys::Win32::{
                    Graphics::Gdi::{BITMAP, GetObjectW},
                    System::DataExchange::GetClipboardData,
                };
                let mut bitmap = BITMAP::default();
                // SAFETY: OS-owned handle remains valid under the clipboard lock.
                let size = size_of::<BITMAP>() as i32;
                if unsafe { GetObjectW(GetClipboardData(id), size, (&raw mut bitmap).cast()) }
                    != size
                {
                    return Err(READ_FAILED);
                }
                if bitmap.bmWidth <= 0
                    || bitmap.bmHeight <= 0
                    || bitmap.bmWidth > 65535
                    || bitmap.bmHeight > 65535
                    || i64::from(bitmap.bmWidth) * i64::from(bitmap.bmHeight) > 80_000_000
                {
                    return Err(TOO_LARGE);
                }
                let mut out = Vec::new();
                if raw::get_bitmap(&mut out).is_err() {
                    last_error = Some(READ_FAILED);
                    if let Some(seq) = sequence() {
                        expected = seq;
                    }
                    continue;
                }
                out
            } else {
                match bytes(id, picture::MAX_NATIVE) {
                    Ok(data) => data,
                    Err(error) => {
                        last_error = Some(error);
                        if let Some(seq) = sequence() {
                            expected = seq;
                        }
                        continue;
                    }
                }
            };
            let Some(seq) = rendered_sequence(expected)? else {
                return Ok(None);
            };
            drop(clipboard);
            (data, seq)
        };
        let decoded = if id == CF_BITMAP {
            decode_bmp(&data)
        } else if id == png || id == mime_png {
            picture::decode(&data)
        } else if jpeg.contains(&id) {
            picture::jpeg(&data)
        } else {
            decode_dib(data)
        };
        match decoded {
            Ok(image) => return Ok(Some((Item::Image(image), seq))),
            Err(error) => {
                // Formats can be present but unusable (for example a "PNG"
                // placeholder from an IM client); try the next representation.
                last_error = Some(error);
                expected = seq;
            }
        }
    }
    match last_error {
        Some(error) => Err(error),
        None => Ok(None),
    }
}

// Also publish a bottom-up BGRA DIBV5 for applications that don't consume PNG.
fn dib(mut image: RgbaImage) -> Vec<u8> {
    let (w, h) = image.dimensions();
    image::imageops::flip_vertical_in_place(&mut image);
    let mut data = image.into_raw();
    for pixel in data.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let mut header = [0u32; 31];
    header[..6].copy_from_slice(&[124, w, h, (32 << 16) | 1, 3, data.len() as u32]);
    header[10..15].copy_from_slice(&[0xff0000, 0xff00, 0xff, 0xff000000, 0x73524742]);
    header[27] = 4; // LCS_GM_IMAGES
    let mut result = Vec::with_capacity(124 + data.len());
    result.extend(header.into_iter().flat_map(u32::to_le_bytes));
    result.extend_from_slice(&data);
    result
}

// Explorer expects ordinary drive paths, even though canonicalize() on Windows
// returns verbatim paths. Device namespaces and network shares stay local.
pub(super) fn disk_path(path: &std::path::Path) -> Option<&str> {
    let text = path.to_str()?;
    let text = text.strip_prefix(r"\\?\").unwrap_or(text);
    (path.is_absolute()
        && path.parent().is_some()
        && text.as_bytes().get(1) == Some(&b':')
        && !text.contains('\0'))
    .then_some(text)
}

// DROPFILES (20 bytes, wide) + NUL-terminated UTF-16 paths + final NUL.
fn drop_files(paths: &[PathBuf]) -> ClipResult<Vec<u8>> {
    if paths.is_empty() || paths.len() > MAX_FILES {
        return Err(WRITE_FAILED);
    }
    let mut data = Vec::new();
    data.extend_from_slice(&20u32.to_le_bytes()); // pFiles
    data.extend_from_slice(&[0u8; 8]); // pt
    data.extend_from_slice(&0i32.to_le_bytes()); // fNC
    data.extend_from_slice(&1i32.to_le_bytes()); // fWide
    for path in paths {
        let disk = disk_path(path).ok_or(WRITE_FAILED)?;
        data.extend(disk.encode_utf16().flat_map(u16::to_le_bytes));
        data.extend_from_slice(&0u16.to_le_bytes());
        if data.len() > 32 * 1024 * 1024 {
            return Err(WRITE_FAILED);
        }
    }
    data.extend_from_slice(&0u16.to_le_bytes());
    Ok(data)
}

pub fn write(
    item: Item,
    remote: bool,
    check: impl FnOnce() -> ClipResult<()>,
) -> ClipResult<Option<u64>> {
    // Do all conversion before opening (and especially before emptying) the clipboard.
    let formats = match item {
        Item::Text(text) => {
            let utf16 = text
                .encode_utf16()
                .chain([0])
                .flat_map(u16::to_le_bytes)
                .collect();
            vec![(CF_UNICODETEXT, utf16)]
        }
        Item::Image(image) => vec![
            (format("PNG")?, picture::for_system(&image)?),
            (CF_DIBV5, dib(image)),
        ],
        Item::Files(paths) => vec![
            (CF_HDROP, drop_files(&paths)?),
            // Explorer copies (not moves) the staged files on Ctrl+V.
            (format("Preferred DropEffect")?, 1u32.to_le_bytes().to_vec()),
        ],
    };
    let exclusion = remote.then(|| format(EXCLUDE)).transpose()?;
    let owner = Owner::new()?;
    let _guard = Clipboard::new_attempts_for(owner.0, 10).map_err(|_| WRITE_FAILED)?;
    check()?;
    raw::empty().map_err(|_| WRITE_FAILED)?;
    if let Some(id) = exclusion {
        raw::set_without_clear(id, &1u32.to_le_bytes()).map_err(|_| WRITE_FAILED)?;
    }
    // PNG and DIBV5 are alternate representations. A failure to set the
    // second one must not turn an already successful write into a local copy.
    let mut published = false;
    for (id, data) in formats {
        let ok = raw::set_without_clear(id, &data).is_ok();
        if id == CF_HDROP && !ok {
            return Err(WRITE_FAILED);
        }
        published |= ok;
    }
    if !published {
        return Err(WRITE_FAILED);
    }
    // Capture this while locked so a copy just after CloseClipboard is seen.
    Ok(sequence())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explorer_copy_beats_preview_but_a_cut_or_temporary_bitmap_is_never_a_file() {
        assert_eq!(drop_kind(true, true, Some(5)), DropKind::Files);
        assert_eq!(drop_kind(true, true, Some(2)), DropKind::Skip);
        assert_eq!(drop_kind(true, false, Some(1)), DropKind::Image);
        assert_eq!(drop_kind(true, true, None), DropKind::Image);
        assert_eq!(drop_kind(false, false, None), DropKind::Files);
    }

    #[test]
    fn jpeg_representation_is_bounded_and_invalid_data_can_fall_back() {
        let mut data = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut data)
            .encode(&[12, 60, 120], 1, 1, image::ExtendedColorType::Rgb8)
            .unwrap();
        assert_eq!(picture::jpeg(&data).unwrap().dimensions(), (1, 1));
        assert!(picture::jpeg(&data[..8]).is_err());
    }

    fn header(size: usize, width: i32, height: i32, bpp: u16, compression: u32) -> Vec<u8> {
        let mut data = vec![0u8; size];
        data[..4].copy_from_slice(&(size as u32).to_le_bytes());
        data[4..8].copy_from_slice(&width.to_le_bytes());
        data[8..12].copy_from_slice(&height.to_le_bytes());
        data[12..14].copy_from_slice(&1u16.to_le_bytes());
        data[14..16].copy_from_slice(&bpp.to_le_bytes());
        data[16..20].copy_from_slice(&compression.to_le_bytes());
        data
    }

    #[test]
    fn packed_dibv5_preserves_first_pixel_alpha_and_row_order() {
        let image = RgbaImage::from_raw(1, 2, vec![255, 0, 12, 100, 7, 40, 255, 0]).unwrap();
        let bytes = dib(image.clone());
        assert_eq!(&bytes[124..], &[255, 40, 7, 0, 12, 0, 255, 100]);
        assert_eq!(decode_dib(bytes).unwrap(), image);
    }

    #[test]
    fn dibv5_rgb_uses_alpha_only_when_present_and_keeps_pixel_order() {
        let mut opaque = header(124, 1, 1, 32, 0);
        opaque.extend_from_slice(&[10, 20, 30, 0]);
        assert_eq!(
            decode_dib(opaque).unwrap().get_pixel(0, 0).0,
            [30, 20, 10, 255]
        );
        let mut alpha = header(124, 1, 1, 32, 0);
        alpha.extend_from_slice(&[10, 20, 30, 128]);
        assert_eq!(
            decode_dib(alpha).unwrap().get_pixel(0, 0).0,
            [30, 20, 10, 128]
        );
    }

    #[test]
    fn top_down_32bpp_and_bottom_up_24bpp_dibs_decode() {
        let mut top_down = header(40, 2, -2, 32, 0);
        top_down.extend_from_slice(&[1, 2, 3, 0, 4, 5, 6, 0, 7, 8, 9, 0, 10, 11, 12, 0]);
        let image = decode_dib(top_down).unwrap();
        assert_eq!(image.get_pixel(0, 0).0, [3, 2, 1, 255]);
        assert_eq!(image.get_pixel(1, 0).0, [6, 5, 4, 255]);
        assert_eq!(image.get_pixel(0, 1).0, [9, 8, 7, 255]);
        assert_eq!(image.get_pixel(1, 1).0, [12, 11, 10, 255]);

        let mut bottom_up = header(40, 1, 2, 24, 0);
        bottom_up.extend_from_slice(&[10, 20, 30, 0, 40, 50, 60, 0]);
        let image = decode_dib(bottom_up).unwrap();
        assert_eq!(image.get_pixel(0, 0).0, [60, 50, 40, 255]);
        assert_eq!(image.get_pixel(0, 1).0, [30, 20, 10, 255]);
    }

    #[test]
    fn oversized_v5_header_and_invalid_dibs() {
        let mut extended = header(148, 1, 1, 24, 0);
        extended.extend_from_slice(&[1, 2, 3, 0]);
        assert_eq!(
            decode_dib(extended).unwrap().get_pixel(0, 0).0,
            [3, 2, 1, 255]
        );
        for bad in [vec![], vec![124, 0, 0, 0], vec![8, 0, 0, 0, 0, 0, 0, 0]] {
            assert_eq!(decode_dib(bad), Err(picture::INVALID));
        }
    }

    #[test]
    fn drop_files_uses_wide_double_terminated_paths() {
        let paths = [PathBuf::from(r"\\?\C:\a\b.txt"), PathBuf::from(r"D:\c.png")];
        let data = drop_files(&paths).unwrap();
        assert_eq!(&data[..4], &20u32.to_le_bytes());
        assert_eq!(&data[16..20], &1i32.to_le_bytes());
        let units: Vec<u16> = data[20..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| u16::from_le_bytes(*p))
            .collect();
        let expected: Vec<u16> = r"C:\a\b.txt"
            .encode_utf16()
            .chain([0])
            .chain(r"D:\c.png".encode_utf16())
            .chain([0, 0])
            .collect();
        assert_eq!(units, expected);
        assert!(drop_files(&[PathBuf::from("relative.txt")]).is_err());
        assert!(drop_files(&[]).is_err());
        assert!(drop_files(&[PathBuf::from(r"\\server\share\file")]).is_err());
    }
}
