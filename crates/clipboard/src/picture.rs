use crate::ClipResult;
use image::{DynamicImage, ImageDecoder, RgbaImage, imageops};
use std::io::{self, Cursor, Write};

pub const MAX_PNG: usize = 10 * 1024 * 1024;
const MAX_PIXELS: u64 = 80_000_000;
pub const MAX_NATIVE: usize = MAX_PIXELS as usize * 4 + 1024 * 1024;
pub const INVALID: &str = "剪贴板图片无效或过大";

fn check_size(w: u32, h: u32) -> ClipResult<()> {
    if !(1..=65535).contains(&w)
        || !(1..=65535).contains(&h)
        || u64::from(w) * u64::from(h) > MAX_PIXELS
    {
        return Err(INVALID);
    }
    Ok(())
}

// TIFF and DIB are local-only. Neither the wire format nor a file extension
// can select a decoder for bytes received from the peer.
pub fn native(mut decoder: impl ImageDecoder) -> ClipResult<RgbaImage> {
    let (w, h) = decoder.dimensions();
    check_size(w, h)?;
    if decoder.total_bytes() > MAX_NATIVE as u64 {
        return Err(INVALID);
    }
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_NATIVE as u64);
    decoder.set_limits(limits).map_err(|_| INVALID)?;
    DynamicImage::from_decoder(decoder)
        .map(DynamicImage::into_rgba8)
        .map_err(|_| INVALID)
}

// Trust only the actual IHDR, not the dimensions advertised by the peer.
// Ignore metadata and re-encode the pixels before publishing to another app.
pub fn decode(data: &[u8]) -> ClipResult<RgbaImage> {
    let mut decoder = png::Decoder::new_with_limits(
        Cursor::new(data),
        png::Limits {
            bytes: 16 * 1024 * 1024,
        },
    );
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    decoder.set_transformations(
        png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
    );
    let (w, h) = decoder.read_header_info().map_err(|_| INVALID)?.size();
    check_size(w, h)?;
    let mut reader = decoder.read_info().map_err(|_| INVALID)?;
    if reader.info().animation_control.is_some() {
        return Err(INVALID);
    }
    let len = reader
        .output_buffer_size()
        .filter(|n| *n <= MAX_NATIVE)
        .ok_or(INVALID)?;
    let mut pixels = vec![0; len];
    let frame = reader.next_frame(&mut pixels).map_err(|_| INVALID)?;
    reader.finish().map_err(|_| INVALID)?;
    match frame.color_type {
        png::ColorType::Rgba => RgbaImage::from_raw(w, h, pixels).ok_or(INVALID),
        png::ColorType::GrayscaleAlpha => {
            let gray = image::GrayAlphaImage::from_raw(w, h, pixels).ok_or(INVALID)?;
            Ok(DynamicImage::ImageLumaA8(gray).into_rgba8())
        }
        _ => Err(INVALID),
    }
}

struct LimitedPng {
    data: Vec<u8>,
    limit: usize,
}

impl Write for LimitedPng {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() > self.limit - self.data.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
        self.data.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode(image: &RgbaImage, limit: usize) -> ClipResult<Vec<u8>> {
    let mut out = LimitedPng {
        data: Vec::new(),
        limit,
    };
    let mut encoder = png::Encoder::new(&mut out, image.width(), image.height());
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().map_err(|_| INVALID)?;
    let mut stream = writer.stream_writer().map_err(|_| INVALID)?;
    stream.write_all(image.as_raw()).map_err(|_| INVALID)?;
    stream.finish().map_err(|_| INVALID)?;
    writer.finish().map_err(|_| INVALID)?;
    Ok(out.data)
}

pub fn for_system(image: &RgbaImage) -> ClipResult<Vec<u8>> {
    // Normalizing indexed/16-bit PNGs can increase their compressed size.
    encode(image, MAX_PNG * 4)
}

pub fn for_peer(mut image: RgbaImage) -> ClipResult<(Vec<u8>, u32, u32)> {
    for _ in 0..6 {
        let (w, h) = image.dimensions();
        if let Ok(bytes) = encode(&image, MAX_PNG) {
            return Ok((bytes, w, h));
        }
        image = imageops::thumbnail(&image, (w * 2 / 3).max(1), (h * 2 / 3).max(1));
    }
    Err(INVALID)
}
