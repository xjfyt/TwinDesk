// Bundled light TwinDesk icon, shown in colour (not tinted as a template).
const TRAY_ICON: &[u8] = include_bytes!("../../assets/tray.png");

pub(super) fn rgba() -> Option<(Vec<u8>, u32, u32)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(TRAY_ICON));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buffer = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buffer).ok()?;
    let pixels = &buffer[..info.buffer_size()];
    let rgba = match (info.color_type, info.bit_depth) {
        (png::ColorType::Rgba, png::BitDepth::Eight) => pixels.to_vec(),
        (png::ColorType::Rgb, png::BitDepth::Eight) => {
            let (rgb, _) = pixels.as_chunks::<3>();
            let mut rgba = Vec::with_capacity(rgb.len() * 4);
            for rgb in rgb {
                rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 0xff]);
            }
            rgba
        }
        _ => return None,
    };
    Some((rgba, info.width, info.height))
}
