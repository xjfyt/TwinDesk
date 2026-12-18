//! TD-072. One independently decodable stereo IMA ADPCM block per 20 ms.
//! Use the IMA WAV layout: two LE predictor/index headers, then alternating
//! four-byte groups for left and right, low nibble first. The first sample
//! is the predictor, so the last nibble in each channel is padding.
use super::BLOCK;

const FRAMES: usize = BLOCK / 4;
const HEADER: usize = 8;
pub(super) const SIZE: usize = HEADER + FRAMES;
const _: () = assert!(FRAMES.is_multiple_of(8));

const STEPS: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];
const CHANGE: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

struct Predictor {
    value: i32,
    index: usize,
}

impl Predictor {
    fn apply(&mut self, code: u8) -> i16 {
        let magnitude = usize::from(code & 7);
        // IMA truncates each component separately.
        let step = STEPS[self.index];
        let mut delta = step >> 3;
        if magnitude & 4 != 0 {
            delta += step;
        }
        if magnitude & 2 != 0 {
            delta += step >> 1;
        }
        if magnitude & 1 != 0 {
            delta += step >> 2;
        }
        self.value = (self.value + if code & 8 == 0 { delta } else { -delta })
            .clamp(i16::MIN.into(), i16::MAX.into());
        self.index = (self.index as i32 + CHANGE[magnitude]).clamp(0, 88) as usize;
        self.value as i16
    }

    fn code(&mut self, sample: i32) -> u8 {
        let diff = sample - self.value;
        let magnitude = (4 * diff.abs() / STEPS[self.index]).min(7) as u8;
        let code = if diff < 0 { 8 | magnitude } else { magnitude };
        self.apply(code);
        code
    }
}

pub(super) fn encode(pcm: &[u8]) -> Option<[u8; SIZE]> {
    if pcm.len() != BLOCK {
        return None;
    }
    let mut packet = [0u8; SIZE];
    for channel in 0..2 {
        let read = |frame: usize| {
            let i = frame * 4 + channel * 2;
            i32::from(i16::from_le_bytes([pcm[i], pcm[i + 1]]))
        };
        // Start near the local slope instead of ramping up from silence.
        let slope = (read(1) - read(0)).abs();
        let index = STEPS.partition_point(|&v| v < slope).min(88);
        let mut predictor = Predictor {
            value: read(0),
            index,
        };
        let h = channel * 4;
        packet[h..h + 2].copy_from_slice(&(predictor.value as i16).to_le_bytes());
        packet[h + 2] = index as u8;
        for (n, group) in packet[HEADER..]
            .as_chunks_mut::<8>()
            .0
            .iter_mut()
            .enumerate()
        {
            for (i, byte) in group[h..h + 4].iter_mut().enumerate() {
                let frame = 1 + n * 8 + i * 2;
                *byte = predictor.code(read(frame));
                if frame + 1 < FRAMES {
                    *byte |= predictor.code(read(frame + 1)) << 4;
                }
            }
        }
    }
    Some(packet)
}

pub(super) fn decode(packet: &[u8]) -> Option<Vec<u8>> {
    if packet.len() != SIZE {
        return None;
    }
    for h in [0, 4] {
        if packet[h + 2] > 88 || packet[h + 3] != 0 || packet[SIZE - 5 + h] & 0xf0 != 0 {
            return None;
        }
    }
    let mut pcm = vec![0; BLOCK];
    for channel in 0..2 {
        let h = channel * 4;
        let mut predictor = Predictor {
            value: i16::from_le_bytes([packet[h], packet[h + 1]]).into(),
            index: usize::from(packet[h + 2]),
        };
        let mut write = |frame: usize, sample: i16| {
            let i = frame * 4 + channel * 2;
            pcm[i..i + 2].copy_from_slice(&sample.to_le_bytes());
        };
        write(0, predictor.value as i16);
        for (n, group) in packet[HEADER..].as_chunks::<8>().0.iter().enumerate() {
            for (i, &byte) in group[h..h + 4].iter().enumerate() {
                let frame = 1 + n * 8 + i * 2;
                write(frame, predictor.apply(byte & 15));
                if frame + 1 < FRAMES {
                    write(frame + 1, predictor.apply(byte >> 4));
                }
            }
        }
    }
    Some(pcm)
}
