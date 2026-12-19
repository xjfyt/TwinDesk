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
    // Normalize the pixel orientation before stripping metadata. Otherwise a
    // portrait phone photo can turn sideways when forwarded as a plain PNG.
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder).map_err(|_| INVALID)?;
    image.apply_orientation(orientation);
    Ok(image.into_rgba8())
}

pub fn jpeg(bytes: &[u8]) -> ClipResult<RgbaImage> {
    if bytes.len() > MAX_NATIVE {
        return Err(INVALID);
    }
    let decoder = image::codecs::jpeg::JpegDecoder::new(Cursor::new(bytes)).map_err(|_| INVALID)?;
    native(decoder)
}

// Reject an invalid first chunk before reserving the declared payload.
// The final decode still checks the complete image independently.
pub fn check_header(prefix: &[u8]) -> ClipResult<()> {
    let mut decoder = png::Decoder::new(Cursor::new(prefix));
    let (w, h) = decoder.read_header_info().map_err(|_| INVALID)?.size();
    check_size(w, h)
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

fn encode(
    image: &RgbaImage,
    limit: usize,
    mut current: impl FnMut() -> bool,
) -> ClipResult<Option<Vec<u8>>> {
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
    // Check the generation between blocks of input, even for a highly
    // compressible screenshot that produces very little output.
    for block in image.as_raw().chunks(4 * 1024 * 1024) {
        if !current() {
            return Ok(None);
        }
        stream.write_all(block).map_err(|_| INVALID)?;
    }
    stream.finish().map_err(|_| INVALID)?;
    writer.finish().map_err(|_| INVALID)?;
    Ok(Some(out.data))
}

pub fn for_system(image: &RgbaImage) -> ClipResult<Vec<u8>> {
    // Normalizing indexed/16-bit PNGs can increase their compressed size.
    encode(image, MAX_PNG * 4, || true)?.ok_or(INVALID)
}

pub fn for_peer(
    image: &mut RgbaImage,
    mut current: impl FnMut() -> bool,
) -> ClipResult<Option<Vec<u8>>> {
    for attempt in 0..6 {
        if let Ok(result) = encode(image, MAX_PNG, &mut current) {
            return Ok(result);
        }
        if attempt == 5 {
            break;
        }
        if !current() {
            return Ok(None);
        }
        let (w, h) = image.dimensions();
        *image = imageops::thumbnail(image, (w * 2 / 3).max(1), (h * 2 / 3).max(1));
    }
    Err(INVALID)
}

#[test]
fn superseded_screenshot_stops_mid_stream_without_downscaling_or_returning_partial_data() {
    let mut pixels = RgbaImage::new(1025, 1024);
    let mut checks = 0;
    let result = for_peer(&mut pixels, || {
        checks += 1;
        checks == 1
    });
    assert_eq!(result, Ok(None));
    assert_eq!(checks, 2);
    assert_eq!(pixels.dimensions(), (1025, 1024));
    // The block boundary splits a scanline in this image.
    let png = for_peer(&mut pixels, || true).unwrap().unwrap();
    assert_eq!(decode(&png).unwrap(), pixels);
}

#[test]
fn normalize_portrait_jpeg_before_sending_png() {
    let mut encoded = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut encoded)
        .encode(
            &[0, 0, 0, 255, 255, 255],
            2,
            1,
            image::ExtendedColorType::Rgb8,
        )
        .unwrap();
    // EXIF orientation 6 (90 degrees clockwise), with no thumbnail.
    let exif=b"\xff\xe1\x00\x22Exif\0\0II\x2a\x00\x08\x00\x00\x00\x01\x00\x12\x01\x03\x00\x01\x00\x00\x00\x06\x00\x00\x00\x00\x00\x00\x00";
    encoded.splice(2..2, exif.iter().copied());
    let pixels = jpeg(&encoded).unwrap();
    assert_eq!(pixels.dimensions(), (1, 2));
    assert_eq!(decode(&for_system(&pixels).unwrap()).unwrap(), pixels);
}
