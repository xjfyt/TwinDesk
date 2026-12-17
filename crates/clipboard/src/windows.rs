use crate::{ClipResult, Item, MAX_TEXT, READ_FAILED, TOO_LARGE, WRITE_FAILED, picture};
use clipboard_win::{
    Clipboard,
    formats::{CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT},
    is_format_avail as has, raw,
};
use image::RgbaImage;
use std::io::Cursor;

const EXCLUDE: &str = "ExcludeClipboardContentFromMonitorProcessing";

pub fn sequence() -> Option<u64> {
    raw::seq_num().map(|n| u64::from(n.get()))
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

pub fn read(pictures: bool, _explicit: bool) -> ClipResult<Option<Item>> {
    // Hold the same OpenClipboard lock for the privacy flags and payload.
    let clipboard = Clipboard::new_attempts(10).map_err(|_| READ_FAILED)?;
    if has(CF_HDROP) || private()? {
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
        if !units.is_empty() {
            return Ok(Some(Item::Text(
                String::from_utf16(&units).map_err(|_| READ_FAILED)?,
            )));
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
    drop(clipboard);
    let image = if id == png {
        picture::decode(&data)?
    } else {
        let decoder = image::codecs::bmp::BmpDecoder::new_without_file_header(Cursor::new(data))
            .map_err(|_| picture::INVALID)?;
        picture::native(decoder)?
    };
    Ok(Some(Item::Image(image)))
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

pub fn write(item: Item, remote: bool, check: impl FnOnce() -> ClipResult<()>) -> ClipResult<()> {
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
    let _guard = Clipboard::new_attempts(10).map_err(|_| WRITE_FAILED)?;
    check()?;
    raw::empty().map_err(|_| WRITE_FAILED)?;
    if let Some(id) = exclusion {
        raw::set_without_clear(id, &1u32.to_le_bytes()).map_err(|_| WRITE_FAILED)?;
    }
    for (id, data) in formats {
        raw::set_without_clear(id, &data).map_err(|_| WRITE_FAILED)?;
    }
    Ok(())
}
