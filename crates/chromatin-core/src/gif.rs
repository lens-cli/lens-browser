use std::collections::HashMap;
use std::io::Cursor;

use crate::error::{EXIT_FAILURE, LensError};

struct BitWriter {
    bytes: Vec<u8>,
    buffer: u32,
    bits: u8,
}

impl BitWriter {
    fn new() -> Self {
        Self { bytes: Vec::new(), buffer: 0, bits: 0 }
    }

    fn write(&mut self, value: u16, count: u8) {
        self.buffer |= (value as u32) << self.bits;
        self.bits += count;
        while self.bits >= 8 {
            self.bytes.push((self.buffer & 0xff) as u8);
            self.buffer >>= 8;
            self.bits -= 8;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.bytes.push((self.buffer & 0xff) as u8);
        }
        self.bytes
    }
}

fn lzw_encode(indices: &[u8]) -> Vec<u8> {
    let mut writer = BitWriter::new();
    let clear = 256u16;
    let end = 257u16;
    let mut code_size = 9u8;
    let mut next_code = 258u16;
    let mut dictionary: HashMap<u32, u16> = HashMap::new();
    writer.write(clear, code_size);
    let Some((&first, rest)) = indices.split_first() else {
        writer.write(end, code_size);
        return writer.finish();
    };
    let mut current = first as u16;
    for &byte in rest {
        let key = ((current as u32) << 8) | byte as u32;
        if let Some(&code) = dictionary.get(&key) {
            current = code;
        } else {
            writer.write(current, code_size);
            if next_code < 4096 {
                dictionary.insert(key, next_code);
                next_code += 1;
                if next_code > (1 << code_size) && code_size < 12 {
                    code_size += 1;
                }
            } else {
                writer.write(clear, code_size);
                dictionary.clear();
                next_code = 258;
                code_size = 9;
            }
            current = byte as u16;
        }
    }
    writer.write(current, code_size);
    writer.write(end, code_size);
    writer.finish()
}

fn palette() -> Vec<[u8; 3]> {
    let mut colors = Vec::with_capacity(256);
    for r in 0..6u16 {
        for g in 0..6u16 {
            for b in 0..6u16 {
                colors.push([(r * 51) as u8, (g * 51) as u8, (b * 51) as u8]);
            }
        }
    }
    while colors.len() < 256 {
        colors.push([0, 0, 0]);
    }
    colors
}

fn color_index(r: u8, g: u8, b: u8) -> u8 {
    let ri = ((r as u16 * 6) / 256) as u8;
    let gi = ((g as u16 * 6) / 256) as u8;
    let bi = ((b as u16 * 6) / 256) as u8;
    ri * 36 + gi * 6 + bi
}

struct Frame {
    width: u16,
    height: u16,
    indices: Vec<u8>,
}

fn decode_png_resized(bytes: &[u8], max_width: u32) -> Result<Frame, LensError> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|err| LensError::new("record_failed", format!("Invalid screencast PNG: {err}"), EXIT_FAILURE))?;
    let mut buffer = vec![0u8; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut buffer)
        .map_err(|err| LensError::new("record_failed", format!("Cannot decode screencast PNG: {err}"), EXIT_FAILURE))?;
    let width = info.width;
    let height = info.height;
    let channels = info.color_type.samples();
    let bytes = &buffer[..info.buffer_size()];
    let pixel_rgb = |x: u32, y: u32| -> (u8, u8, u8) {
        let offset = ((y * width + x) as usize) * channels;
        match info.color_type {
            png::ColorType::Rgba => (bytes[offset], bytes[offset + 1], bytes[offset + 2]),
            png::ColorType::Rgb => (bytes[offset], bytes[offset + 1], bytes[offset + 2]),
            png::ColorType::Grayscale => (bytes[offset], bytes[offset], bytes[offset]),
            png::ColorType::GrayscaleAlpha => (bytes[offset], bytes[offset], bytes[offset]),
            png::ColorType::Indexed => (bytes[offset], bytes[offset], bytes[offset]),
        }
    };
    let scale = if max_width > 0 && width > max_width {
        (width + max_width - 1) / max_width
    } else {
        1
    };
    let target_width = (width / scale).max(1);
    let target_height = (height / scale).max(1);
    let mut indices = Vec::with_capacity((target_width * target_height) as usize);
    for ty in 0..target_height {
        let sy = (ty * scale).min(height - 1);
        for tx in 0..target_width {
            let sx = (tx * scale).min(width - 1);
            let (r, g, b) = pixel_rgb(sx, sy);
            indices.push(color_index(r, g, b));
        }
    }
    Ok(Frame {
        width: target_width as u16,
        height: target_height as u16,
        indices,
    })
}

pub fn encode_animated_gif(png_frames: &[Vec<u8>], delay_ms: u16, max_width: u32) -> Result<(Vec<u8>, usize, u16, u16), LensError> {
    if png_frames.is_empty() {
        return Err(LensError::new("record_failed", "No frames were captured.", EXIT_FAILURE));
    }
    let frames: Vec<Frame> = png_frames
        .iter()
        .map(|bytes| decode_png_resized(bytes, max_width))
        .collect::<Result<Vec<_>, _>>()?;
    let width = frames[0].width;
    let height = frames[0].height;
    let delay_cs = ((delay_ms as u32 + 5) / 10).clamp(2, 65535) as u16;
    let palette = palette();
    let mut output = Vec::new();
    output.extend_from_slice(b"GIF89a");
    output.extend_from_slice(&width.to_le_bytes());
    output.extend_from_slice(&height.to_le_bytes());
    output.push(0xF7);
    output.push(0);
    output.push(0);
    for color in &palette {
        output.extend_from_slice(color);
    }
    output.extend_from_slice(&[0x21, 0xFF, 0x0B]);
    output.extend_from_slice(b"NETSCAPE2.0");
    output.extend_from_slice(&[0x03, 0x01, 0x00, 0x00, 0x00]);
    let mut encoded_frames = 0usize;
    for frame in &frames {
        output.extend_from_slice(&[0x21, 0xF9, 0x04, 0x04]);
        output.extend_from_slice(&delay_cs.to_le_bytes());
        output.extend_from_slice(&[0x00, 0x00]);
        output.push(0x2C);
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&frame.width.to_le_bytes());
        output.extend_from_slice(&frame.height.to_le_bytes());
        output.push(0x00);
        output.push(8);
        let encoded = lzw_encode(&frame.indices);
        let mut offset = 0usize;
        while offset < encoded.len() {
            let chunk = (encoded.len() - offset).min(255);
            output.push(chunk as u8);
            output.extend_from_slice(&encoded[offset..offset + chunk]);
            offset += chunk;
        }
        output.push(0x00);
        encoded_frames += 1;
    }
    output.push(0x3B);
    Ok((output, encoded_frames, width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lzw_decode(data: &[u8]) -> Vec<u8> {
        let mut table: Vec<Vec<u8>> = (0..256u16).map(|value| vec![value as u8]).collect();
        table.push(Vec::new());
        table.push(Vec::new());
        let mut code_size = 9u8;
        let mut bit_position = 0usize;
        let read_code = |bit_position: &mut usize, code_size: u8| -> Option<u16> {
            if *bit_position + code_size as usize > data.len() * 8 {
                return None;
            }
            let mut value = 0u16;
            for offset in 0..code_size {
                let position = *bit_position + offset as usize;
                let bit = (data[position / 8] >> (position % 8)) & 1;
                value |= (bit as u16) << offset;
            }
            *bit_position += code_size as usize;
            Some(value)
        };
        let mut output = Vec::new();
        let mut next_code = 258usize;
        let mut previous: Option<Vec<u8>> = None;
        loop {
            let Some(code) = read_code(&mut bit_position, code_size) else { break };
            let code = code as usize;
            if code == 256 {
                table.truncate(258);
                code_size = 9;
                next_code = 258;
                previous = None;
                continue;
            }
            if code == 257 {
                break;
            }
            let entry = if code < table.len() {
                table[code].clone()
            } else if code == table.len() {
                let mut value = previous.clone().unwrap_or_default();
                value.push(value[0]);
                value
            } else {
                panic!("invalid code {code}");
            };
            output.extend_from_slice(&entry);
            if let Some(prev) = previous {
                if next_code < 4096 {
                    let mut added = prev.clone();
                    added.push(entry[0]);
                    table.push(added);
                    next_code += 1;
                    if next_code == (1 << code_size) && code_size < 12 {
                        code_size += 1;
                    }
                }
            }
            previous = Some(entry);
        }
        output
    }

    #[test]
    fn lzw_round_trips_indices_across_code_size_growth() {
        let mut indices = Vec::new();
        for index in 0..40_000u32 {
            indices.push(((index * 37 + index / 11) % 216) as u8);
        }
        let encoded = lzw_encode(&indices);
        let decoded = lzw_decode(&encoded);
        assert_eq!(decoded, indices);
    }
}
