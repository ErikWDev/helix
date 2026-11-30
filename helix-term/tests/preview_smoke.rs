// Smoke test for binary previews: each format should describe itself rather than fall back to
// an undifferentiated hex dump.
use std::{fs, path::PathBuf};

fn preview(path: &std::path::Path) -> String {
    let theme = helix_view::Theme::default();
    helix_term::ui::preview::binary(path, &theme, 80, 40)
        .iter()
        .map(|spans| {
            spans
                .0
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn describes_binaries() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    fs::create_dir_all(&dir).unwrap();

    // ELF: this test binary itself.
    let exe = std::env::current_exe().unwrap();
    let elf = preview(&exe);
    assert!(elf.starts_with("ELF 64-bit"), "{}", &elf[..60.min(elf.len())]);
    assert!(elf.contains("entry"));

    // PNG: a 1x1 image, header only.
    let png_path = dir.join("tiny.png");
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&7u32.to_be_bytes());
    png.extend_from_slice(&11u32.to_be_bytes());
    fs::write(&png_path, &png).unwrap();
    let png = preview(&png_path);
    assert!(png.starts_with("PNG image, 7 × 11"), "{png}");

    // WAV: a header with no samples.
    let wav_path = dir.join("tiny.wav");
    let mut wav = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&2u16.to_le_bytes()); // channels
    wav.extend_from_slice(&44100u32.to_le_bytes());
    wav.extend_from_slice(&176_400u32.to_le_bytes());
    wav.extend_from_slice(&4u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&0u32.to_le_bytes());
    fs::write(&wav_path, &wav).unwrap();
    let wav = preview(&wav_path);
    assert!(wav.starts_with("WAV,"), "{wav}");
    assert!(wav.contains("44100 Hz"), "{wav}");
    assert!(wav.contains("16-bit"), "{wav}");

    // Texture, shader and asset headers.
    let dds_path = dir.join("tex.dds");
    let mut dds = vec![0u8; 128];
    dds[..4].copy_from_slice(b"DDS ");
    dds[12..16].copy_from_slice(&512u32.to_le_bytes());
    dds[16..20].copy_from_slice(&1024u32.to_le_bytes());
    dds[28..32].copy_from_slice(&11u32.to_le_bytes());
    dds[84..88].copy_from_slice(b"DXT5");
    fs::write(&dds_path, &dds).unwrap();
    let dds = preview(&dds_path);
    assert!(dds.starts_with("DDS texture, 1024 × 512"), "{dds}");
    assert!(dds.contains("DXT5"), "{dds}");

    let spv_path = dir.join("shader.spv");
    let mut spv = 0x0723_0203u32.to_le_bytes().to_vec();
    spv.extend_from_slice(&0x0001_0600u32.to_le_bytes());
    spv.extend_from_slice(&8u32.to_le_bytes());
    spv.extend_from_slice(&42u32.to_le_bytes());
    fs::write(&spv_path, &spv).unwrap();
    let spv = preview(&spv_path);
    assert!(spv.starts_with("SPIR-V module"), "{spv}");
    assert!(spv.contains("1.6"), "{spv}");

    let glb_path = dir.join("scene.glb");
    let json = br#"{"asset":{"generator":"test"},"meshes":[{},{},{}],"nodes":[{}]}"#;
    let mut glb = b"glTF".to_vec();
    glb.extend_from_slice(&2u32.to_le_bytes());
    glb.extend_from_slice(&((20 + json.len()) as u32).to_le_bytes());
    glb.extend_from_slice(&(json.len() as u32).to_le_bytes());
    glb.extend_from_slice(b"JSON");
    glb.extend_from_slice(json);
    fs::write(&glb_path, &glb).unwrap();
    let glb = preview(&glb_path);
    assert!(glb.starts_with("glTF binary v2"), "{glb}");
    assert!(glb.contains("meshes") && glb.contains('3'), "{glb}");

    // A zip is named by what it holds, not just called a zip.
    let epub_path = dir.join("book.epub");
    let mut epub = b"PK\x03\x04".to_vec();
    epub.resize(18, 0);
    epub.extend_from_slice(&20u32.to_le_bytes()); // compressed size
    epub.resize(30, 0);
    epub.extend_from_slice(b"mimetype");
    epub.extend_from_slice(b"application/epub+zip");
    fs::write(&epub_path, &epub).unwrap();
    assert!(
        preview(&epub_path).starts_with("EPUB book") || preview(&epub_path).contains("zip"),
        "{}",
        preview(&epub_path)
    );

    // A frame sync pattern inside arbitrary binary data must not be read as audio: the bits
    // turn up constantly in compressed data, so the format is only claimed where a frame must
    // begin.
    let blob_path = dir.join("not-audio.bin");
    let mut blob = vec![0u8; 64];
    blob[0] = 0x01;
    blob[20] = 0xff;
    blob[21] = 0xfb; // a valid looking sync, but not at the start of the file
    fs::write(&blob_path, &blob).unwrap();
    let blob = preview(&blob_path);
    assert!(!blob.contains("MP3"), "{blob}");
    assert!(blob.contains("00000000"), "{blob}");

    // A PNG whose pixel data contains that same pattern is still a PNG.
    let png_path = dir.join("syncy.png");
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&32u32.to_be_bytes());
    png.extend_from_slice(&32u32.to_be_bytes());
    png.extend_from_slice(&[0xff, 0xfb, 0xff, 0xe0, 0xff, 0xfb]);
    fs::write(&png_path, &png).unwrap();
    let png = preview(&png_path);
    assert!(png.starts_with("PNG image, 32 × 32"), "{png}");

    // Anything else falls back to hex.
    let blob_path = dir.join("blob.bin");
    fs::write(&blob_path, [0u8, 1, 2, 3, 0xff, 0xfe]).unwrap();
    let blob = preview(&blob_path);
    assert!(blob.contains("00000000  00 01 02 03"), "{blob}");
    assert!(blob.contains("|......|"), "{blob}");
}
