//! Previews for files that are not text: a hex dump at worst, and something that says what the
//! file actually is wherever its format is cheap to read.
//!
//! Everything here runs while the picker renders, so each reader looks at a bounded part of the
//! file: a header, a table at a known offset, or a sample.

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

#[cfg(feature = "image")]
use helix_view::graphics::Color;
use helix_view::{graphics::Style, Theme};
use tui::text::{Span, Spans};

/// How much of the file to read for the hex dump and for format sniffing.
const SNIFF: usize = 8 * 1024;
/// Lines of hex to produce; the preview pane shows what fits.
const HEX_LINES: usize = 256;
/// Columns in a rendered waveform.
const WAVE_COLUMNS: usize = 160;

pub struct Styles {
    text: Style,
    label: Style,
    value: Style,
    dim: Style,
}

impl Styles {
    pub fn new(theme: &Theme) -> Self {
        Self {
            text: theme.get("ui.text"),
            label: theme.get("keyword"),
            value: theme.get("string"),
            dim: theme.get("comment"),
        }
    }
}

fn line(spans: Vec<Span<'static>>) -> Spans<'static> {
    Spans(spans)
}

fn field(styles: &Styles, name: &str, value: String) -> Spans<'static> {
    line(vec![
        Span::styled(format!("{name:<14}"), styles.label),
        Span::styled(value, styles.value),
    ])
}

fn heading(styles: &Styles, text: String) -> Spans<'static> {
    line(vec![Span::styled(text, styles.text)])
}

/// Builds the preview for a file that is not text.
pub fn binary(path: &Path, theme: &Theme, width: u16, height: u16) -> Vec<Spans<'static>> {
    let styles = Styles::new(theme);
    let Ok(mut file) = File::open(path) else {
        return vec![heading(&styles, "<unreadable>".into())];
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut head = vec![0u8; SNIFF.min(len as usize)];
    if file.read_exact(&mut head).is_err() {
        head.clear();
    }

    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    let extension = extension.as_deref();
    let mut lines = match () {
        _ if head.starts_with(b"\x7fELF") => elf(&head, &styles),
        _ if head.starts_with(b"!<arch>\n") => ar(&head, len, &styles),
        _ if head.starts_with(b"MZ") => pe(&head, &styles),
        _ if head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06") => {
            zip(&mut file, &head, len, &styles)
        }
        _ if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WAVE") => {
            wav(&mut file, &head, len, &styles)
        }
        // Formats with a magic number come first; a heuristic must never shadow one.
        _ if is_image(&head) => image(path, &head, &styles, width, height),
        _ if head.starts_with(b"%PDF-") => pdf(&mut file, &head, len, &styles),
        _ if head.starts_with(b"OggS") => ogg(&mut file, &head, len, &styles),
        _ if head.starts_with(b"fLaC") => flac(&head, &styles),
        _ if head.starts_with(b"ID3") || mp3_frame(&head).is_some() => mp3(&head, len, &styles),
        // Formats whose magic is weak or absent, where the name is the better evidence.
        _ if extension == Some("mp3") => mp3(&head, len, &styles),
        _ if head.starts_with(b"FORM") && head.get(8..12) == Some(b"AIFF") => {
            aiff(&head, len, &styles)
        }
        _ if head.starts_with(b"MThd") => midi(&head, &styles),
        _ if head.starts_with(b"DDS ") => dds(&head, &styles),
        _ if head.starts_with(b"\xabKTX 20\xbb\r\n\x1a\n") => ktx2(&head, &styles),
        _ if head.starts_with(&0x5CA1_AB13u32.to_le_bytes()) => astc(&head, &styles),
        _ if head.get(0..4) == Some(&0x0352_5650u32.to_le_bytes()[..]) => pvr(&head, &styles),
        _ if head.starts_with(b"\x73\xb1") => basis(&head, len, &styles),
        _ if head.starts_with(b"glTF") => glb(&head, len, &styles),
        _ if head.starts_with(b"BLENDER") => blender(&head, len, &styles),
        _ if head.starts_with(b"Kaydara FBX Binary") => fbx(&head, len, &styles),
        _ if head.starts_with(b"ply\n") || head.starts_with(b"ply\r\n") => ply(&head, &styles),
        _ if head.starts_with(b"VOX ") => vox(&head, len, &styles),
        _ if head.starts_with(&0x0723_0203u32.to_le_bytes()) => spirv(&head, len, &styles),
        _ if head.starts_with(b"\0asm") => wasm(&head, len, &styles),
        _ if head.starts_with(b"SQLite format 3\0") => sqlite(&head, len, &styles),
        _ if head.starts_with(b"\x1f\x8b") => gzip(&mut file, &head, len, &styles),
        _ if head.starts_with(&0xFD2F_B528u32.to_le_bytes()) => {
            Some(vec![heading(&styles, format!("zstd stream, {}", size(len)))])
        }
        _ if head.starts_with(b"BZh") => Some(vec![heading(
            &styles,
            format!("bzip2 stream, {}", size(len)),
        )]),
        _ if head.starts_with(b"\xfd7zXZ\0") => Some(vec![heading(
            &styles,
            format!("xz stream, {}", size(len)),
        )]),
        _ if head.starts_with(b"7z\xbc\xaf\x27\x1c") => Some(vec![heading(
            &styles,
            format!("7-Zip archive, {}", size(len)),
        )]),
        _ if head.starts_with(b"Rar!\x1a\x07") => Some(vec![heading(
            &styles,
            format!("RAR archive, {}", size(len)),
        )]),
        _ if head.get(257..262) == Some(b"ustar") => tar(&mut file, &head, len, &styles),
        _ if head.starts_with(b"\0\x01\0\0") || head.starts_with(b"OTTO")
            || head.starts_with(b"true") || head.starts_with(b"ttcf") => font(&head, &styles),
        _ if head.starts_with(b"wOFF") || head.starts_with(b"wOF2") => {
            Some(vec![heading(&styles, format!("WOFF font, {}", size(len)))])
        }
        _ if head.get(4..8) == Some(b"ftyp") => mp4(&head, len, &styles),
        _ => image(path, &head, &styles, width, height),
    }
    .unwrap_or_default();

    if !lines.is_empty() {
        lines.push(Spans::default());
    }
    lines.extend(hex(&head, &styles));
    lines
}

fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn hex(bytes: &[u8], styles: &Styles) -> Vec<Spans<'static>> {
    bytes
        .chunks(16)
        .take(HEX_LINES)
        .enumerate()
        .map(|(row, chunk)| {
            let mut hex = String::with_capacity(48);
            for (i, byte) in chunk.iter().enumerate() {
                if i == 8 {
                    hex.push(' ');
                }
                hex.push_str(&format!("{byte:02x} "));
            }
            let ascii: String = chunk
                .iter()
                .map(|&b| {
                    if (0x20..0x7f).contains(&b) {
                        b as char
                    } else {
                        '.'
                    }
                })
                .collect();
            line(vec![
                Span::styled(format!("{:08x}  ", row * 16), styles.dim),
                Span::styled(format!("{hex:<49}"), styles.text),
                Span::styled(format!("|{ascii}|"), styles.dim),
            ])
        })
        .collect()
}

fn u16_at(bytes: &[u8], at: usize, little: bool) -> Option<u16> {
    let raw = bytes.get(at..at + 2)?.try_into().ok()?;
    Some(if little {
        u16::from_le_bytes(raw)
    } else {
        u16::from_be_bytes(raw)
    })
}

fn u32_at(bytes: &[u8], at: usize, little: bool) -> Option<u32> {
    let raw = bytes.get(at..at + 4)?.try_into().ok()?;
    Some(if little {
        u32::from_le_bytes(raw)
    } else {
        u32::from_be_bytes(raw)
    })
}

fn elf(head: &[u8], styles: &Styles) -> Option<Vec<Spans<'static>>> {
    let class = match head.get(4)? {
        1 => "32-bit",
        2 => "64-bit",
        _ => "unknown width",
    };
    let little = *head.get(5)? == 1;
    let kind = match u16_at(head, 16, little)? {
        1 => "relocatable",
        2 => "executable",
        3 => "shared object",
        4 => "core dump",
        _ => "unknown",
    };
    let machine = match u16_at(head, 18, little)? {
        0x03 => "x86",
        0x28 => "ARM",
        0x2a => "SuperH",
        0x32 => "IA-64",
        0x3e => "x86-64",
        0xb7 => "AArch64",
        0xf3 => "RISC-V",
        other => return Some(vec![field(styles, "ELF", format!("machine {other:#x}"))]),
    };
    // e_entry is 4 bytes wide in a 32-bit ELF and 8 in a 64-bit one, both at offset 24.
    let entry = if *head.get(4)? == 2 {
        let raw: [u8; 8] = head.get(24..32)?.try_into().ok()?;
        if little {
            u64::from_le_bytes(raw)
        } else {
            u64::from_be_bytes(raw)
        }
    } else {
        u32_at(head, 24, little)? as u64
    };
    Some(vec![
        heading(styles, format!("ELF {class} {kind}, {machine}")),
        field(styles, "entry", format!("{entry:#x}")),
    ])
}

fn pe(head: &[u8], styles: &Styles) -> Option<Vec<Spans<'static>>> {
    let pe_offset = u32_at(head, 0x3c, true)? as usize;
    if head.get(pe_offset..pe_offset + 4)? != b"PE\0\0" {
        return None;
    }
    let machine = match u16_at(head, pe_offset + 4, true)? {
        0x014c => "x86",
        0x8664 => "x86-64",
        0xaa64 => "AArch64",
        0x01c4 => "ARM",
        other => return Some(vec![field(styles, "PE", format!("machine {other:#x}"))]),
    };
    let sections = u16_at(head, pe_offset + 6, true)?;
    let characteristics = u16_at(head, pe_offset + 22, true)?;
    let kind = if characteristics & 0x2000 != 0 {
        "DLL"
    } else {
        "executable"
    };
    Some(vec![
        heading(styles, format!("PE {kind}, {machine}")),
        field(styles, "sections", sections.to_string()),
    ])
}

fn ar(head: &[u8], len: u64, styles: &Styles) -> Option<Vec<Spans<'static>>> {
    let mut lines = vec![heading(styles, format!("ar archive, {}", size(len)))];
    let mut at = 8usize;
    while at + 60 <= head.len() {
        let name = std::str::from_utf8(head.get(at..at + 16)?).ok()?.trim_end();
        let member_len: u64 = std::str::from_utf8(head.get(at + 48..at + 58)?)
            .ok()?
            .trim()
            .parse()
            .ok()?;
        if !name.is_empty() && !name.starts_with('/') {
            lines.push(line(vec![
                Span::styled(format!("  {name:<24}"), styles.value),
                Span::styled(size(member_len), styles.dim),
            ]));
        }
        at += 60 + member_len as usize + (member_len as usize & 1);
        if lines.len() > 64 {
            lines.push(heading(styles, "  …".into()));
            break;
        }
    }
    Some(lines)
}

fn zip(file: &mut File, head: &[u8], len: u64, styles: &Styles) -> Option<Vec<Spans<'static>>> {
    // The central directory is found through the end-of-central-directory record, which sits in
    // the last 64KiB, so nothing before it has to be read.
    let tail_len = len.min(66_000) as usize;
    let mut tail = vec![0u8; tail_len];
    file.seek(SeekFrom::End(-(tail_len as i64))).ok()?;
    file.read_exact(&mut tail).ok()?;
    let eocd = tail
        .windows(4)
        .rposition(|window| window == b"PK\x05\x06")?;
    let entries = u16_at(&tail, eocd + 10, true)?;
    let directory_at = u32_at(&tail, eocd + 16, true)? as u64;

    let mut directory = vec![0u8; (len - directory_at).min(1 << 20) as usize];
    file.seek(SeekFrom::Start(directory_at)).ok()?;
    file.read_exact(&mut directory).ok()?;

    let mut lines = vec![heading(
        styles,
        format!(
            "{}, {entries} entries, {}",
            zip_container(head, &directory),
            size(len)
        ),
    )];
    let mut at = 0usize;
    while directory.get(at..at + 4) == Some(b"PK\x01\x02") {
        let compressed = u32_at(&directory, at + 20, true)? as u64;
        let uncompressed = u32_at(&directory, at + 24, true)? as u64;
        let name_len = u16_at(&directory, at + 28, true)? as usize;
        let extra_len = u16_at(&directory, at + 30, true)? as usize;
        let comment_len = u16_at(&directory, at + 32, true)? as usize;
        let name = String::from_utf8_lossy(directory.get(at + 46..at + 46 + name_len)?);
        if lines.len() <= 128 {
            lines.push(line(vec![
                Span::styled(format!("  {name:<48}"), styles.value),
                Span::styled(
                    format!("{:>10}  {:>10}", size(uncompressed), size(compressed)),
                    styles.dim,
                ),
            ]));
        }
        at += 46 + name_len + extra_len + comment_len;
    }
    if entries as usize > 128 {
        lines.push(heading(styles, "  …".into()));
    }
    Some(lines)
}

/// Names what a zip actually holds. OpenDocument and EPUB put an uncompressed `mimetype` entry
/// first precisely so it can be read without inflating anything; the rest are recognised by the
/// entries their format requires.
fn zip_container(head: &[u8], directory: &[u8]) -> String {
    if head.get(30..38) == Some(b"mimetype") {
        let stored_len = u32_at(head, 18, true).unwrap_or(0) as usize;
        let mime = String::from_utf8_lossy(head.get(38..38 + stored_len).unwrap_or_default());
        let named = match mime.trim() {
            "application/epub+zip" => "EPUB book",
            "application/vnd.oasis.opendocument.text" => "OpenDocument text",
            "application/vnd.oasis.opendocument.spreadsheet" => "OpenDocument spreadsheet",
            "application/vnd.oasis.opendocument.presentation" => "OpenDocument presentation",
            "application/vnd.oasis.opendocument.graphics" => "OpenDocument drawing",
            other => return format!("zip archive ({other})"),
        };
        return named.to_string();
    }
    let has = |needle: &str| {
        directory
            .windows(needle.len())
            .any(|window| window == needle.as_bytes())
    };
    if has("word/document.xml") {
        "Word document (OOXML)"
    } else if has("xl/workbook.xml") {
        "Excel workbook (OOXML)"
    } else if has("ppt/presentation.xml") {
        "PowerPoint deck (OOXML)"
    } else if has("AndroidManifest.xml") {
        "Android package"
    } else if has("META-INF/MANIFEST.MF") {
        "Java archive"
    } else if has("Payload/") {
        "iOS application"
    } else if has(".nuspec") {
        "NuGet package"
    } else if has("METADATA") && has(".dist-info/") {
        "Python wheel"
    } else if has("main.lua") || has("conf.lua") {
        "LÖVE game"
    } else {
        "zip archive"
    }
    .to_string()
}

fn wav(file: &mut File, head: &[u8], len: u64, styles: &Styles) -> Option<Vec<Spans<'static>>> {
    let channels = u16_at(head, 22, true)?;
    let rate = u32_at(head, 24, true)?;
    let bits = u16_at(head, 34, true)?;
    let seconds = if rate > 0 && bits > 0 && channels > 0 {
        (len as f64 - 44.0) / (rate as f64 * (bits / 8) as f64 * channels as f64)
    } else {
        0.0
    };
    let mut lines = vec![
        heading(styles, format!("WAV, {}", size(len))),
        field(styles, "rate", format!("{rate} Hz")),
        field(styles, "channels", channels.to_string()),
        field(styles, "depth", format!("{bits}-bit")),
        field(styles, "duration", format!("{seconds:.1} s")),
    ];
    if bits == 16 {
        if let Some(wave) = waveform(file, len, channels.max(1) as usize, styles) {
            lines.push(Spans::default());
            lines.extend(wave);
        }
    }
    Some(lines)
}

/// A waveform drawn from a sample of the file: one peak per column, taken by reading a small
/// window at each of `WAVE_COLUMNS` positions rather than the whole file.
fn waveform(
    file: &mut File,
    len: u64,
    channels: usize,
    styles: &Styles,
) -> Option<Vec<Spans<'static>>> {
    const ROWS: usize = 8;
    const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let data_len = len.saturating_sub(44);
    if data_len == 0 {
        return None;
    }
    let stride = (data_len / WAVE_COLUMNS as u64).max(2) & !1;
    let window = stride.min(512) as usize & !1;
    let mut buffer = vec![0u8; window.max(2)];
    let mut peaks = Vec::with_capacity(WAVE_COLUMNS);
    for column in 0..WAVE_COLUMNS {
        let at = 44 + column as u64 * stride;
        if at + buffer.len() as u64 > len {
            break;
        }
        file.seek(SeekFrom::Start(at)).ok()?;
        if file.read_exact(&mut buffer).is_err() {
            break;
        }
        let peak = buffer
            .chunks_exact(2 * channels)
            .map(|frame| i16::from_le_bytes([frame[0], frame[1]]).unsigned_abs())
            .max()
            .unwrap_or(0);
        peaks.push(peak);
    }
    let loudest = peaks.iter().copied().max().unwrap_or(1).max(1) as f32;

    let mut rows = vec![String::with_capacity(peaks.len()); ROWS];
    for peak in &peaks {
        let filled = (*peak as f32 / loudest * (ROWS * BLOCKS.len()) as f32) as usize;
        for (row, line) in rows.iter_mut().enumerate() {
            let from_bottom = ROWS - 1 - row;
            let in_this_row = filled.saturating_sub(from_bottom * BLOCKS.len());
            line.push(match in_this_row {
                0 => ' ',
                full if full >= BLOCKS.len() => BLOCKS[BLOCKS.len() - 1],
                partial => BLOCKS[partial - 1],
            });
        }
    }
    Some(
        rows.into_iter()
            .map(|row| line(vec![Span::styled(row, styles.value)]))
            .collect(),
    )
}

/// Decodes a PNG a row at a time, sampling as it goes.
///
/// A preview needs a few thousand pixels, but decoding into an image materialises every one of
/// them: 36MB for a 12 megapixel file, allocated and written only to be thrown away. Rows are
/// decoded into the same small buffer instead, so the cost is the inflate the format requires
/// and nothing else.
#[cfg(feature = "image")]
fn sample_png(path: &Path, target_width: u32, target_height: u32) -> Option<Vec<Vec<[u8; 4]>>> {
    use png::{ColorType, Transformations};

    let mut decoder = png::Decoder::new(std::io::BufReader::new(File::open(path).ok()?));
    // Expand palette and low bit depths to 8 bit channels so every row has the same shape.
    decoder.set_transformations(Transformations::EXPAND | Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    if info.interlaced {
        // Interlaced rows arrive out of order, which this does not try to reassemble.
        return None;
    }
    let (source_width, source_height) = (info.width, info.height);
    let channels = match info.color_type {
        ColorType::Grayscale => 1,
        ColorType::GrayscaleAlpha => 2,
        ColorType::Rgb => 3,
        ColorType::Rgba => 4,
        ColorType::Indexed => return None,
    };
    if source_width == 0 || source_height == 0 {
        return None;
    }

    // Sums per output pixel, so each output row averages the source rows that fall into it.
    let mut sums = vec![[0u32; 5]; (target_width * target_height) as usize];
    let mut source_row = 0u32;
    while let Some(row) = reader.next_row().ok()? {
        let out_y = (source_row * target_height / source_height).min(target_height - 1);
        // Only a few source rows per output row are worth sampling.
        let rows_per_output = (source_height / target_height).max(1);
        if rows_per_output <= 4 || source_row.is_multiple_of((rows_per_output / 4).max(1)) {
            let data = row.data();
            for out_x in 0..target_width {
                let x0 = out_x * source_width / target_width;
                let x1 = ((out_x + 1) * source_width / target_width).max(x0 + 1);
                let step = ((x1 - x0) / 4).max(1);
                let sum = &mut sums[(out_y * target_width + out_x) as usize];
                let mut sx = x0;
                while sx < x1.min(source_width) {
                    let at = sx as usize * channels;
                    let (r, g, b, a) = match channels {
                        1 => {
                            let v = *data.get(at)?;
                            (v, v, v, 255)
                        }
                        2 => {
                            let v = *data.get(at)?;
                            (v, v, v, *data.get(at + 1)?)
                        }
                        3 => (*data.get(at)?, *data.get(at + 1)?, *data.get(at + 2)?, 255),
                        _ => (
                            *data.get(at)?,
                            *data.get(at + 1)?,
                            *data.get(at + 2)?,
                            *data.get(at + 3)?,
                        ),
                    };
                    sum[0] += r as u32;
                    sum[1] += g as u32;
                    sum[2] += b as u32;
                    sum[3] += a as u32;
                    sum[4] += 1;
                    sx += step;
                }
            }
        }
        source_row += 1;
    }

    Some(
        (0..target_height)
            .map(|y| {
                (0..target_width)
                    .map(|x| {
                        let sum = sums[(y * target_width + x) as usize];
                        let n = sum[4].max(1);
                        [
                            (sum[0] / n) as u8,
                            (sum[1] / n) as u8,
                            (sum[2] / n) as u8,
                            (sum[3] / n) as u8,
                        ]
                    })
                    .collect()
            })
            .collect(),
    )
}

/// Draws the image with one character per two pixel rows: the upper half block is painted in
/// the top pixel's colour over a background of the bottom pixel's, which gives square-ish pixels
/// and twice the vertical resolution of a space.
#[cfg(feature = "image")]
fn render_image(path: &Path, width: u16, height: u16) -> Option<Vec<Spans<'static>>> {
    use image::DynamicImage;

    let mut reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    // Enough for a 64MP image; past that a preview is not worth the decode.
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let (source_width, source_height) = reader.into_dimensions().ok()?;
    if source_width == 0 || source_height == 0 {
        return None;
    }
    // Fit inside the pane, counting two pixel rows per character row.
    let scale = (width as f64 / source_width as f64)
        .min(height as f64 * 2.0 / source_height as f64)
        .min(1.0);
    let target_width = ((source_width as f64 * scale) as u32).max(1);
    let target_height = ((source_height as f64 * scale) as u32).max(1);

    // PNGs are sampled while they decode, which avoids materialising the full image.
    if let Some(rows) = sample_png(path, target_width, target_height) {
        return Some(half_blocks(&rows, target_width, target_height));
    }

    let mut reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().ok()?;

    // Averaging a bounded grid of samples per output pixel costs the same whatever the source
    // size, unlike a resampling filter that reads every source pixel.
    const SAMPLES: u32 = 4;
    let sample = |x: u32, y: u32| -> [u8; 4] {
        let (mut r, mut g, mut b, mut a, mut n) = (0u32, 0u32, 0u32, 0u32, 0u32);
        let x0 = x * source_width / target_width;
        let x1 = ((x + 1) * source_width / target_width).max(x0 + 1);
        let y0 = y * source_height / target_height;
        let y1 = ((y + 1) * source_height / target_height).max(y0 + 1);
        let step_x = ((x1 - x0) / SAMPLES).max(1);
        let step_y = ((y1 - y0) / SAMPLES).max(1);
        let mut sy = y0;
        while sy < y1.min(source_height) {
            let mut sx = x0;
            while sx < x1.min(source_width) {
                let pixel = match &image {
                    DynamicImage::ImageRgb8(buffer) => {
                        let p = buffer.get_pixel(sx, sy).0;
                        [p[0], p[1], p[2], 255]
                    }
                    DynamicImage::ImageRgba8(buffer) => buffer.get_pixel(sx, sy).0,
                    other => {
                        use image::GenericImageView as _;
                        other.get_pixel(sx, sy).0
                    }
                };
                r += pixel[0] as u32;
                g += pixel[1] as u32;
                b += pixel[2] as u32;
                a += pixel[3] as u32;
                n += 1;
                sx += step_x;
            }
            sy += step_y;
        }
        let n = n.max(1);
        [(r / n) as u8, (g / n) as u8, (b / n) as u8, (a / n) as u8]
    };

    let rows: Vec<Vec<[u8; 4]>> = (0..target_height)
        .map(|y| (0..target_width).map(|x| sample(x, y)).collect())
        .collect();
    Some(half_blocks(&rows, target_width, target_height))
}

/// Turns rows of pixels into rows of half blocks: the glyph's colour is the upper pixel and its
/// background the lower one, so each character cell shows two pixels.
#[cfg(feature = "image")]
fn half_blocks(rows: &[Vec<[u8; 4]>], width: u32, height: u32) -> Vec<Spans<'static>> {
    // Transparency is shown against a checkerboard, as image viewers do.
    let over_checker = |pixel: [u8; 4], x: u32, y: u32| -> (u8, u8, u8) {
        let alpha = pixel[3] as u32;
        if alpha == 255 {
            return (pixel[0], pixel[1], pixel[2]);
        }
        let checker: u32 = if (x / 4 + y / 4).is_multiple_of(2) { 0x50 } else { 0x30 };
        let blend = |channel: u8| ((channel as u32 * alpha + checker * (255 - alpha)) / 255) as u8;
        (blend(pixel[0]), blend(pixel[1]), blend(pixel[2]))
    };
    (0..height.div_ceil(2))
        .map(|row| {
            let spans = (0..width)
                .map(|column| {
                    let top = over_checker(
                        rows[(row * 2) as usize][column as usize],
                        column,
                        row * 2,
                    );
                    let style = if row * 2 + 1 < height {
                        let bottom = over_checker(
                            rows[(row * 2 + 1) as usize][column as usize],
                            column,
                            row * 2 + 1,
                        );
                        Style::default()
                            .fg(Color::Rgb(top.0, top.1, top.2))
                            .bg(Color::Rgb(bottom.0, bottom.1, bottom.2))
                    } else {
                        Style::default().fg(Color::Rgb(top.0, top.1, top.2))
                    };
                    Span::styled("▀", style)
                })
                .collect();
            Spans(spans)
        })
        .collect()
}

fn is_image(head: &[u8]) -> bool {
    head.starts_with(b"\x89PNG\r\n\x1a\n")
        || head.starts_with(b"GIF8")
        || head.starts_with(b"BM")
        || head.starts_with(b"qoif")
        || head.starts_with(b"\xff\xd8\xff")
        || (head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP"))
}

fn image(
    #[cfg_attr(not(feature = "image"), allow(unused_variables))] path: &Path,
    head: &[u8],
    styles: &Styles,
    #[cfg_attr(not(feature = "image"), allow(unused_variables))] width: u16,
    #[cfg_attr(not(feature = "image"), allow(unused_variables))] height: u16,
) -> Option<Vec<Spans<'static>>> {
    let (format, image_width, image_height) = if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        ("PNG", u32_at(head, 16, false)?, u32_at(head, 20, false)?)
    } else if head.starts_with(b"GIF8") {
        (
            "GIF",
            u16_at(head, 6, true)? as u32,
            u16_at(head, 8, true)? as u32,
        )
    } else if head.starts_with(b"BM") {
        ("BMP", u32_at(head, 18, true)?, u32_at(head, 22, true)?)
    } else if head.starts_with(b"qoif") {
        ("QOI", u32_at(head, 4, false)?, u32_at(head, 8, false)?)
    } else if head.starts_with(b"\xff\xd8\xff") {
        let (jpeg_width, jpeg_height) = jpeg_size(head)?;
        ("JPEG", jpeg_width, jpeg_height)
    } else {
        return None;
    };
    #[cfg_attr(not(feature = "image"), allow(unused_mut))]
    let mut lines = vec![heading(
        styles,
        format!("{format} image, {image_width} × {image_height}"),
    )];
    #[cfg(feature = "image")]
    if let Some(pixels) = render_image(path, width, height.saturating_sub(2)) {
        lines.push(Spans::default());
        lines.extend(pixels);
    }
    Some(lines)
}


fn u64_at(bytes: &[u8], at: usize, little: bool) -> Option<u64> {
    let raw = bytes.get(at..at + 8)?.try_into().ok()?;
    Some(if little {
        u64::from_le_bytes(raw)
    } else {
        u64::from_be_bytes(raw)
    })
}

fn duration(seconds: f64) -> String {
    let minutes = (seconds / 60.0) as u64;
    format!("{}:{:05.2}", minutes, seconds - (minutes * 60) as f64)
}

fn pdf(file: &mut File, head: &[u8], len: u64, styles: &Styles) -> Option<Vec<Spans<'static>>> {
    let version = std::str::from_utf8(head.get(5..8)?).ok()?;
    let mut lines = vec![heading(styles, format!("PDF {version}, {}", size(len)))];
    // Counting page objects is exact only for uncompressed object streams, so it is reported as
    // what it is: a count of the page objects that are visible without inflating anything.
    let scan_len = len.min(4 << 20) as usize;
    let mut scan = vec![0u8; scan_len];
    file.seek(SeekFrom::Start(0)).ok()?;
    file.read_exact(&mut scan).ok()?;
    let pages = scan
        .windows(10)
        .filter(|window| *window == b"/Type /Pag" || *window == b"/Type/Page")
        .count();
    if pages > 0 {
        lines.push(field(styles, "page objects", pages.to_string()));
    }
    if scan.windows(12).any(|w| w == b"/Linearized") {
        lines.push(field(styles, "linearized", "yes".into()));
    }
    if scan.windows(10).any(|w| w == b"/Encrypt  " || w == b"/Encrypt<<") {
        lines.push(field(styles, "encrypted", "yes".into()));
    }
    Some(lines)
}

fn ogg(file: &mut File, head: &[u8], len: u64, styles: &Styles) -> Option<Vec<Spans<'static>>> {
    // The identification header is in the first page, right after its 27 byte header plus the
    // segment table.
    let segments = *head.get(26)? as usize;
    let packet = head.get(27 + segments..)?;
    let (codec, channels, rate) = if packet.starts_with(b"\x01vorbis") {
        ("Ogg Vorbis", *packet.get(11)? as u32, u32_at(packet, 12, true)?)
    } else if packet.starts_with(b"OpusHead") {
        ("Ogg Opus", *packet.get(9)? as u32, u32_at(packet, 12, true)?)
    } else if packet.starts_with(b"\x7fFLAC") {
        ("Ogg FLAC", 0, 0)
    } else {
        ("Ogg stream", 0, 0)
    };
    let mut lines = vec![heading(styles, format!("{codec}, {}", size(len)))];
    if rate > 0 {
        lines.push(field(styles, "rate", format!("{rate} Hz")));
        lines.push(field(styles, "channels", channels.to_string()));
        // The last page's granule position is the stream's final sample index.
        let tail_len = len.min(65_536) as usize;
        let mut tail = vec![0u8; tail_len];
        if file.seek(SeekFrom::End(-(tail_len as i64))).is_ok()
            && file.read_exact(&mut tail).is_ok()
        {
            if let Some(page) = tail.windows(4).rposition(|w| w == b"OggS") {
                let granule = u64_at(&tail, page + 6, true).unwrap_or(0);
                // Opus granule positions are always at 48kHz.
                let granule_rate = if codec == "Ogg Opus" { 48_000 } else { rate };
                if granule > 0 && granule_rate > 0 {
                    lines.push(field(
                        styles,
                        "duration",
                        duration(granule as f64 / granule_rate as f64),
                    ));
                }
            }
        }
    }
    Some(lines)
}

fn flac(head: &[u8], styles: &Styles) -> Option<Vec<Spans<'static>>> {
    // STREAMINFO follows the 4 byte magic and a 4 byte block header, and packs the rate,
    // channel count and depth into 20 bits, 3 bits and 5 bits.
    let info = head.get(8..)?;
    let packed = u64_at(info, 10, false)?;
    let rate = (packed >> 44) as u32;
    let channels = ((packed >> 41) & 0x7) + 1;
    let bits = ((packed >> 36) & 0x1f) + 1;
    let samples = packed & 0xf_ffff_ffff;
    let mut lines = vec![heading(styles, "FLAC".to_string())];
    lines.push(field(styles, "rate", format!("{rate} Hz")));
    lines.push(field(styles, "channels", channels.to_string()));
    lines.push(field(styles, "depth", format!("{bits}-bit")));
    if rate > 0 && samples > 0 {
        lines.push(field(
            styles,
            "duration",
            duration(samples as f64 / rate as f64),
        ));
    }
    Some(lines)
}

/// Decodes the MPEG audio frame header at `start`, if that is really what is there.
///
/// The sync word is only eleven set bits, which turns up constantly in compressed data, so
/// every other field is checked too and the caller only offers positions where a frame must
/// begin: the start of the file, or the first byte after an ID3 tag.
fn mp3_frame_at(head: &[u8], start: usize) -> Option<(u32, u32, &'static str)> {
    const BITRATES: [u32; 16] = [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
    ];
    const RATES: [u32; 4] = [44100, 48000, 32000, 0];
    let frame = head.get(start..start + 4)?;
    if frame[0] != 0xff || frame[1] & 0xe0 != 0xe0 {
        return None;
    }
    // Reserved values for the MPEG version, the layer, the bitrate and the sample rate.
    if (frame[1] >> 3) & 0x3 == 1 || (frame[1] >> 1) & 0x3 == 0 {
        return None;
    }
    if matches!(frame[2] >> 4, 0 | 15) || (frame[2] >> 2) & 0x3 == 3 {
        return None;
    }
    let bitrate = BITRATES[(frame[2] >> 4) as usize];
    let rate = RATES[((frame[2] >> 2) & 0x3) as usize];
    let mode = match frame[3] >> 6 {
        0 => "stereo",
        1 => "joint stereo",
        2 => "dual channel",
        _ => "mono",
    };
    (bitrate > 0 && rate > 0).then_some((bitrate, rate, mode))
}

/// Where the audio starts: after an ID3v2 tag if there is one, otherwise at the beginning.
fn mp3_audio_start(head: &[u8]) -> usize {
    if head.starts_with(b"ID3") {
        // The tag size is four syncsafe bytes, each holding seven bits.
        let size = head
            .get(6..10)
            .map(|bytes| {
                bytes
                    .iter()
                    .fold(0usize, |size, byte| (size << 7) | (*byte as usize & 0x7f))
            })
            .unwrap_or(0);
        10 + size
    } else {
        0
    }
}

fn mp3_frame(head: &[u8]) -> Option<(u32, u32, &'static str)> {
    mp3_frame_at(head, mp3_audio_start(head))
}

fn mp3(head: &[u8], len: u64, styles: &Styles) -> Option<Vec<Spans<'static>>> {
    let mut lines = vec![heading(styles, format!("MP3, {}", size(len)))];
    if head.starts_with(b"ID3") {
        lines.push(field(
            styles,
            "tag",
            format!("ID3v2.{}", head.get(3).copied().unwrap_or(0)),
        ));
    }
    if let Some((bitrate, rate, mode)) = mp3_frame(head) {
        lines.push(field(styles, "bitrate", format!("{bitrate} kbps")));
        lines.push(field(styles, "rate", format!("{rate} Hz")));
        lines.push(field(styles, "mode", mode.to_string()));
        lines.push(field(
            styles,
            "duration",
            format!("~{}", duration(len as f64 * 8.0 / (bitrate as f64 * 1000.0))),
        ));
    }
    Some(lines)
}

fn aiff(head: &[u8], len: u64, styles: &Styles) -> Option<Vec<Spans<'static>>> {
    let comm = head.windows(4).position(|w| w == b"COMM")?;
    let channels = u16_at(head, comm + 8, false)?;
    let frames = u32_at(head, comm + 10, false)?;
    let bits = u16_at(head, comm + 14, false)?;
    // The sample rate is an 80 bit extended float; its exponent and high mantissa bits are
    // enough for the rates audio files actually use.
    let exponent = u16_at(head, comm + 16, false)? as i32 - 16383;
    let mantissa = u64_at(head, comm + 18, false)?;
    let rate = ((mantissa >> 32) as f64 * 2f64.powi(exponent - 31)) as u32;
    let mut lines = vec![heading(styles, format!("AIFF, {}", size(len)))];
    lines.push(field(styles, "rate", format!("{rate} Hz")));
    lines.push(field(styles, "channels", channels.to_string()));
    lines.push(field(styles, "depth", format!("{bits}-bit")));
    if rate > 0 {
        lines.push(field(
            styles,
            "duration",
            duration(frames as f64 / rate as f64),
        ));
    }
    Some(lines)
}

fn midi(head: &[u8], styles: &Styles) -> Option<Vec<Spans<'static>>> {
    let format = u16_at(head, 8, false)?;
    let tracks = u16_at(head, 10, false)?;
    let division = u16_at(head, 12, false)?;
    let mut lines = vec![
        heading(styles, format!("MIDI format {format}")),
        field(styles, "tracks", tracks.to_string()),
    ];
    if division & 0x8000 == 0 {
        lines.push(field(styles, "division", format!("{division} ticks/beat")));
    }
    // Track names are the first meta event of each track often enough to be worth showing.
    for (track, at) in head
        .windows(4)
        .enumerate()
        .filter(|(_, w)| *w == b"MTrk")
        .map(|(at, _)| at)
        .enumerate()
        .take(16)
    {
        if head.get(at + 8..at + 10) == Some(&[0xff, 0x03]) {
            let name_len = *head.get(at + 10)? as usize;
            let name = String::from_utf8_lossy(head.get(at + 11..at + 11 + name_len)?);
            lines.push(line(vec![
                Span::styled(format!("  track {track:<3}"), styles.dim),
                Span::styled(name.into_owned(), styles.value),
            ]));
        }
    }
    Some(lines)
}

fn dds(head: &[u8], styles: &Styles) -> Option<Vec<Spans<'static>>> {
    let height = u32_at(head, 12, true)?;
    let width = u32_at(head, 16, true)?;
    let mips = u32_at(head, 28, true)?;
    let fourcc = head.get(84..88)?;
    let format = if fourcc == b"DX10" {
        let dxgi = u32_at(head, 128, true)?;
        format!("DX10 (DXGI {dxgi})")
    } else if fourcc.iter().all(|b| b.is_ascii_graphic()) {
        String::from_utf8_lossy(fourcc).into_owned()
    } else {
        "uncompressed".to_string()
    };
    Some(vec![
        heading(styles, format!("DDS texture, {width} × {height}")),
        field(styles, "format", format),
        field(styles, "mipmaps", mips.max(1).to_string()),
    ])
}

fn ktx2(head: &[u8], styles: &Styles) -> Option<Vec<Spans<'static>>> {
    let vk_format = u32_at(head, 12, true)?;
    let width = u32_at(head, 20, true)?;
    let height = u32_at(head, 24, true)?;
    let levels = u32_at(head, 40, true)?;
    let supercompression = match u32_at(head, 44, true)? {
        0 => "none",
        1 => "BasisLZ",
        2 => "zstd",
        3 => "zlib",
        _ => "unknown",
    };
    Some(vec![
        heading(styles, format!("KTX2 texture, {width} × {height}")),
        field(styles, "vk format", vk_format.to_string()),
        field(styles, "levels", levels.max(1).to_string()),
        field(styles, "supercompr.", supercompression.to_string()),
    ])
}

fn astc(head: &[u8], styles: &Styles) -> Option<Vec<Spans<'static>>> {
    let block = format!("{}×{}×{}", head.get(4)?, head.get(5)?, head.get(6)?);
    let dim = |at: usize| -> Option<u32> {
        Some(u32::from(*head.get(at)?)
            | u32::from(*head.get(at + 1)?) << 8
            | u32::from(*head.get(at + 2)?) << 16)
    };
    Some(vec![
        heading(
            styles,
            format!("ASTC texture, {} × {}", dim(7)?, dim(10)?),
        ),
        field(styles, "block", block),
    ])
}

fn pvr(head: &[u8], styles: &Styles) -> Option<Vec<Spans<'static>>> {
    let height = u32_at(head, 24, true)?;
    let width = u32_at(head, 28, true)?;
    let mips = u32_at(head, 44, true)?;
    Some(vec![
        heading(styles, format!("PVR texture, {width} × {height}")),
        field(styles, "mipmaps", mips.max(1).to_string()),
    ])
}

fn basis(head: &[u8], len: u64, styles: &Styles) -> Option<Vec<Spans<'static>>> {
    let images = u16_at(head, 18, true)?;
    Some(vec![
        heading(styles, format!("Basis Universal texture, {}", size(len))),
        field(styles, "images", images.to_string()),
    ])
}

fn glb(head: &[u8], len: u64, styles: &Styles) -> Option<Vec<Spans<'static>>> {
    let version = u32_at(head, 4, true)?;
    let json_len = u32_at(head, 12, true)? as usize;
    let json = head.get(20..20 + json_len.min(head.len().saturating_sub(20)))?;
    let json = String::from_utf8_lossy(json);
    let mut lines = vec![heading(
        styles,
        format!("glTF binary v{version}, {}", size(len)),
    )];
    for (label, key) in [
        ("meshes", "\"meshes\""),
        ("materials", "\"materials\""),
        ("textures", "\"textures\""),
        ("animations", "\"animations\""),
        ("nodes", "\"nodes\""),
    ] {
        // Counting the objects in each array is enough for a preview and avoids parsing JSON.
        if let Some(at) = json.find(key) {
            let count = json[at..]
                .split_once('[')
                .map(|(_, rest)| {
                    let mut depth = 1usize;
                    let mut objects = 0usize;
                    for ch in rest.chars() {
                        match ch {
                            '[' => depth += 1,
                            ']' => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            '{' if depth == 1 => objects += 1,
                            _ => {}
                        }
                    }
                    objects
                })
                .unwrap_or(0);
            if count > 0 {
                lines.push(field(styles, label, count.to_string()));
            }
        }
    }
    if let Some(at) = json.find("\"generator\"") {
        if let Some(value) = json[at..].split('"').nth(3) {
            lines.push(field(styles, "generator", value.to_string()));
        }
    }
    Some(lines)
}

fn blender(head: &[u8], len: u64, styles: &Styles) -> Option<Vec<Spans<'static>>> {
    let pointer = if *head.get(7)? == b'_' { "32-bit" } else { "64-bit" };
    let version = String::from_utf8_lossy(head.get(9..12)?).into_owned();
    Some(vec![heading(
        styles,
        format!("Blender file v{version}, {pointer}, {}", size(len)),
    )])
}

fn fbx(head: &[u8], len: u64, styles: &Styles) -> Option<Vec<Spans<'static>>> {
    let version = u32_at(head, 23, true)?;
    Some(vec![heading(
        styles,
        format!("FBX binary v{version}, {}", size(len)),
    )])
}

fn ply(head: &[u8], styles: &Styles) -> Option<Vec<Spans<'static>>> {
    let text = String::from_utf8_lossy(head);
    let header = text.split("end_header").next()?;
    let mut lines = vec![heading(styles, "PLY mesh".to_string())];
    for entry in header.lines() {
        if let Some(rest) = entry.strip_prefix("format ") {
            lines.push(field(styles, "format", rest.trim().to_string()));
        } else if let Some(rest) = entry.strip_prefix("element ") {
            let mut parts = rest.split_whitespace();
            if let (Some(name), Some(count)) = (parts.next(), parts.next()) {
                lines.push(field(styles, name, count.to_string()));
            }
        }
    }
    Some(lines)
}

fn vox(head: &[u8], len: u64, styles: &Styles) -> Option<Vec<Spans<'static>>> {
    let mut lines = vec![heading(
        styles,
        format!("MagicaVoxel model, {}", size(len)),
    )];
    if let Some(at) = head.windows(4).position(|w| w == b"SIZE") {
        lines.push(field(
            styles,
            "size",
            format!(
                "{} × {} × {}",
                u32_at(head, at + 12, true)?,
                u32_at(head, at + 16, true)?,
                u32_at(head, at + 20, true)?
            ),
        ));
    }
    let models = head.windows(4).filter(|w| *w == b"XYZI").count();
    if models > 0 {
        lines.push(field(styles, "models", models.to_string()));
    }
    Some(lines)
}

fn spirv(head: &[u8], len: u64, styles: &Styles) -> Option<Vec<Spans<'static>>> {
    let version = u32_at(head, 4, true)?;
    let bound = u32_at(head, 12, true)?;
    Some(vec![
        heading(styles, format!("SPIR-V module, {}", size(len))),
        field(
            styles,
            "version",
            format!("{}.{}", (version >> 16) & 0xff, (version >> 8) & 0xff),
        ),
        field(styles, "id bound", bound.to_string()),
    ])
}

fn wasm(head: &[u8], len: u64, styles: &Styles) -> Option<Vec<Spans<'static>>> {
    const SECTIONS: [&str; 13] = [
        "custom", "type", "import", "function", "table", "memory", "global", "export", "start",
        "element", "code", "data", "data count",
    ];
    let version = u32_at(head, 4, true)?;
    let mut lines = vec![
        heading(styles, format!("WebAssembly module, {}", size(len))),
        field(styles, "version", version.to_string()),
    ];
    let mut at = 8usize;
    while let Some(&id) = head.get(at) {
        // Section sizes are LEB128.
        let mut section_len = 0u64;
        let mut shift = 0;
        let mut cursor = at + 1;
        loop {
            let byte = *head.get(cursor)?;
            section_len |= u64::from(byte & 0x7f) << shift;
            cursor += 1;
            shift += 7;
            if byte & 0x80 == 0 || shift > 56 {
                break;
            }
        }
        let name = SECTIONS.get(id as usize).copied().unwrap_or("unknown");
        lines.push(line(vec![
            Span::styled(format!("  {name:<12}"), styles.value),
            Span::styled(size(section_len), styles.dim),
        ]));
        at = cursor + section_len as usize;
        if lines.len() > 24 {
            break;
        }
    }
    Some(lines)
}

fn sqlite(head: &[u8], len: u64, styles: &Styles) -> Option<Vec<Spans<'static>>> {
    let page_size = match u16_at(head, 16, false)? {
        1 => 65_536,
        other => other as u32,
    };
    let pages = u32_at(head, 28, false)?;
    Some(vec![
        heading(styles, format!("SQLite database, {}", size(len))),
        field(styles, "page size", size(page_size as u64)),
        field(styles, "pages", pages.to_string()),
    ])
}

fn gzip(file: &mut File, head: &[u8], len: u64, styles: &Styles) -> Option<Vec<Spans<'static>>> {
    let flags = *head.get(3)?;
    let mut lines = vec![heading(styles, format!("gzip stream, {}", size(len)))];
    if flags & 0x08 != 0 {
        // FNAME: a NUL terminated original file name after the 10 byte header, plus any extra
        // field that precedes it.
        let mut at = 10;
        if flags & 0x04 != 0 {
            at += 2 + u16_at(head, at, true)? as usize;
        }
        if let Some(end) = head.get(at..)?.iter().position(|&b| b == 0) {
            let name = String::from_utf8_lossy(head.get(at..at + end)?);
            lines.push(field(styles, "original", name.into_owned()));
        }
    }
    // ISIZE, the uncompressed size modulo 2^32, is the last four bytes.
    let mut trailer = [0u8; 4];
    if file.seek(SeekFrom::End(-4)).is_ok() && file.read_exact(&mut trailer).is_ok() {
        let uncompressed = u32::from_le_bytes(trailer) as u64;
        lines.push(field(styles, "uncompressed", size(uncompressed)));
        if uncompressed > 0 {
            lines.push(field(
                styles,
                "ratio",
                format!("{:.1}×", uncompressed as f64 / len as f64),
            ));
        }
    }
    Some(lines)
}

fn tar(file: &mut File, head: &[u8], len: u64, styles: &Styles) -> Option<Vec<Spans<'static>>> {
    let mut lines = vec![heading(styles, format!("tar archive, {}", size(len)))];
    let mut block = [0u8; 512];
    let mut at = 0u64;
    let mut entries = 0usize;
    // Entries are 512 byte headers followed by their contents rounded up to 512, so walking
    // them only reads one block per entry.
    while at + 512 <= len && entries < 128 {
        if at == 0 {
            block.copy_from_slice(head.get(0..512)?);
        } else {
            file.seek(SeekFrom::Start(at)).ok()?;
            if file.read_exact(&mut block).is_err() {
                break;
            }
        }
        if block[0] == 0 {
            break;
        }
        let name_end = block[..100].iter().position(|&b| b == 0).unwrap_or(100);
        let name = String::from_utf8_lossy(&block[..name_end]).into_owned();
        let entry_len = std::str::from_utf8(&block[124..135])
            .ok()
            .and_then(|octal| u64::from_str_radix(octal.trim_end_matches([' ', '\0']).trim(), 8).ok())
            .unwrap_or(0);
        // Skip the pax and GNU extended headers that carry metadata for the entry after them.
        let metadata_entry = matches!(block[156], b'x' | b'g' | b'L' | b'K');
        if !name.is_empty() && !metadata_entry {
            let kind = match block[156] {
                b'5' => "/",
                b'2' => " -> link",
                _ => "",
            };
            lines.push(line(vec![
                Span::styled(format!("  {:<48}", format!("{name}{kind}")), styles.value),
                Span::styled(size(entry_len), styles.dim),
            ]));
            entries += 1;
        }
        at += 512 + entry_len.div_ceil(512) * 512;
    }
    Some(lines)
}

fn font(head: &[u8], styles: &Styles) -> Option<Vec<Spans<'static>>> {
    if head.starts_with(b"ttcf") {
        let fonts = u32_at(head, 8, false)?;
        return Some(vec![
            heading(styles, "TrueType collection".to_string()),
            field(styles, "fonts", fonts.to_string()),
        ]);
    }
    let kind = if head.starts_with(b"OTTO") {
        "OpenType (CFF)"
    } else {
        "TrueType"
    };
    let tables = u16_at(head, 4, false)?;
    let mut lines = vec![
        heading(styles, format!("{kind} font")),
        field(styles, "tables", tables.to_string()),
    ];
    // The table directory gives where head and maxp live, which carry the units per em and the
    // glyph count.
    for index in 0..tables as usize {
        let entry = 12 + index * 16;
        let tag = head.get(entry..entry + 4)?;
        let offset = u32_at(head, entry + 8, false)? as usize;
        if tag == b"head" {
            lines.push(field(
                styles,
                "units/em",
                u16_at(head, offset + 18, false)?.to_string(),
            ));
        } else if tag == b"maxp" {
            lines.push(field(
                styles,
                "glyphs",
                u16_at(head, offset + 4, false)?.to_string(),
            ));
        }
    }
    Some(lines)
}

fn mp4(head: &[u8], len: u64, styles: &Styles) -> Option<Vec<Spans<'static>>> {
    let brand = String::from_utf8_lossy(head.get(8..12)?).into_owned();
    let mut lines = vec![heading(
        styles,
        format!("MP4 container ({}), {}", brand.trim(), size(len)),
    )];
    // mvhd carries the timescale and duration; it sits inside moov, which is often near the
    // start and otherwise found in whatever was read.
    if let Some(at) = head.windows(4).position(|w| w == b"mvhd") {
        let version = *head.get(at + 4)?;
        let (timescale, ticks) = if version == 1 {
            (
                u32_at(head, at + 20, false)? as u64,
                u64_at(head, at + 24, false)?,
            )
        } else {
            (
                u32_at(head, at + 12, false)? as u64,
                u32_at(head, at + 16, false)? as u64,
            )
        };
        if timescale > 0 {
            lines.push(field(
                styles,
                "duration",
                duration(ticks as f64 / timescale as f64),
            ));
        }
    }
    Some(lines)
}

fn jpeg_size(head: &[u8]) -> Option<(u32, u32)> {
    let mut at = 2usize;
    while at + 9 < head.len() {
        if head[at] != 0xff {
            at += 1;
            continue;
        }
        let marker = head[at + 1];
        let segment = u16_at(head, at + 2, false)? as usize;
        // SOF0..SOF15, skipping the markers that are not frame headers.
        if (0xc0..=0xcf).contains(&marker) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
            return Some((
                u16_at(head, at + 7, false)? as u32,
                u16_at(head, at + 5, false)? as u32,
            ));
        }
        at += 2 + segment;
    }
    None
}


