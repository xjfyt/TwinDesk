use crate::{ClipResult, Item, MAX_TEXT, READ_FAILED, TOO_LARGE, WRITE_FAILED, picture};
use clipboard_win::{
    Clipboard,
    formats::{CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT},
    is_format_avail as has, raw,
    types::HWND,
};
use image::RgbaImage;
use std::{ffi::c_char, io::Cursor, ptr};

const EXCLUDE: &str = "ExcludeClipboardContentFromMonitorProcessing";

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
        Foundation::CloseHandle,
        System::{
            DataExchange::GetClipboardOwner,
            Threading::{
                OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
            },
        },
        UI::WindowsAndMessaging::GetWindowThreadProcessId,
    };
    let mut pid = 0;
    let mut path = vec![0u16; 32768];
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
        let ok = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len);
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

fn format(name: &str) -> ClipResult<u32> {
    raw::register_format(name)
        .map(|n| n.get())
        .ok_or("无法注册剪贴板格式")
}

fn private() -> ClipResult<bool> {
    for name in [
        EXCLUDE,
        "Clipboard Viewer Ignore",
        "x-kde-passwordManagerHint",
        // Virtual files (e.g. mail attachments) need not offer CF_HDROP.
        "FileGroupDescriptor",
        "FileGroupDescriptorW",
        "FileContents",
    ] {
        if has(format(name)?) {
            return Ok(true);
        }
    }
    for name in ["CanIncludeInClipboardHistory", "CanUploadToCloudClipboard"] {
        let id = format(name)?;
        let mut flag = [0; 4];
        if has(id) && (raw::get(id, &mut flag).ok() != Some(4) || u32::from_le_bytes(flag) != 1) {
            return Ok(true);
        }
    }
    Ok(false)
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

fn decode_dib(mut data: Vec<u8>) -> ClipResult<RgbaImage> {
    // Packed V4/V5 BI_BITFIELDS DIBs store RGBA masks *inside* the
    // header. image 0.25.10's headerless decoder skips another 12 bytes
    // after it. Present the equivalent 56-byte V3 header in place instead.
    let mut start = 0;
    if let [size @ (108 | 124), 0, 0, 0, ..] = data.as_slice()
        && data.len() >= usize::from(*size)
        && data[16..20] == 3u32.to_le_bytes()
    {
        start = usize::from(*size) - 56;
        data.copy_within(..56, start);
        data[start..start + 4].copy_from_slice(&56u32.to_le_bytes());
    }
    let decoder =
        image::codecs::bmp::BmpDecoder::new_without_file_header(Cursor::new(&data[start..]))
            .map_err(|_| picture::INVALID)?;
    picture::native(decoder)
}

// GetClipboardData can trigger delayed rendering, advancing the sequence
// without another application having acquired the clipboard. Recheck the
// rendered formats and return that sequence while we still hold the lock.
fn rendered_sequence(expected: u64) -> ClipResult<Option<u64>> {
    let current = sequence();
    if current != Some(expected) && (has(CF_HDROP) || private()?) {
        return Ok(None);
    }
    Ok(current)
}

pub fn read(
    pictures: bool,
    _explicit: bool,
    expected: u64,
    settings: &crate::recent::Settings,
) -> ClipResult<Option<(Item, u64)>> {
    // Hold the same OpenClipboard lock for the privacy flags and payload.
    let clipboard = Clipboard::new_attempts(10).map_err(|_| READ_FAILED)?;
    if sequence() != Some(expected)
        || has(CF_HDROP)
        || private()?
        || (!settings.skip_apps.is_empty() && excluded(settings))
    {
        return Ok(None);
    }
    if has(CF_UNICODETEXT) {
        let data = bytes(CF_UNICODETEXT, MAX_TEXT * 2 + 16)?;
        let units: Vec<_> = data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&p| u16::from_le_bytes(p))
            .take_while(|&u| u != 0)
            .collect();
        // GlobalSize may include padding. Never publish an unterminated
        // allocation as if every byte belonged to the copied string.
        if units.len() == data.len() / 2 {
            return Err(READ_FAILED);
        }
        if !units.is_empty() {
            let text = String::from_utf16(&units).map_err(|_| READ_FAILED)?;
            return Ok(rendered_sequence(expected)?.map(|seq| (Item::Text(text), seq)));
        }
    }
    if !pictures {
        return Ok(None);
    }
    let png = format("PNG")?;
    let Some(id) = [png, CF_DIBV5, CF_DIB].into_iter().find(|&f| has(f)) else {
        return Ok(None);
    };
    let data = bytes(id, picture::MAX_NATIVE)?;
    let Some(seq) = rendered_sequence(expected)? else {
        return Ok(None);
    };
    drop(clipboard);
    let image = if id == png {
        picture::decode(&data)?
    } else {
        decode_dib(data)?
    };
    Ok(Some((Item::Image(image), seq)))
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

#[test]
fn packed_dibv5_preserves_first_pixel_alpha_and_row_order() {
    let image = RgbaImage::from_raw(1, 2, vec![255, 0, 12, 100, 7, 40, 255, 0]).unwrap();
    let bytes = dib(image.clone());
    assert_eq!(&bytes[124..], &[255, 40, 7, 0, 12, 0, 255, 100]);
    assert_eq!(decode_dib(bytes).unwrap(), image);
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
        published |= raw::set_without_clear(id, &data).is_ok();
    }
    if !published {
        return Err(WRITE_FAILED);
    }
    // Capture this while locked so a copy just after CloseClipboard is seen.
    Ok(sequence())
}
