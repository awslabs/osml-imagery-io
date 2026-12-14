//! Writes the seed corpora under `corpus/<target>/`:
//!
//! - every file in `data/unit/`, under the `open_*` target of its sniffed format;
//! - small synthetic files written through `create`, so each format and each
//!   compression scheme the writers support has a well-formed seed (`data/unit`
//!   has no standalone JPEG or PNG);
//! - for `codec_config`, one input per chunk (up to four per image) of every
//!   `open_*` seed's tile index: its `CodecConfig` token followed by the chunk.
//!
//! Usage (from `fuzz/`): `cargo run --release --bin seed_corpus`. Existing files
//! of the same name are overwritten; nothing else in `corpus/` is touched.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use osml_imagery_io::{
    create, open, AssetProvider, AssetType, BufferedImageAssetProvider, BufferedMetadataProvider,
    ByteSink, ByteSource, DlTensor, Format, MemoryImageConfig, PixelType, Role, SinkOutput,
};
use osml_imagery_io_fuzz::{chunk_bytes, join_codec_input};
use serde_json::{json, Value};

const FORMATS: [(Format, &str); 6] = [
    (Format::Nitf, "open_nitf"),
    (Format::Tiff, "open_tiff"),
    (Format::Jpeg2000, "open_jpeg2000"),
    (Format::Jpeg, "open_jpeg"),
    (Format::Png, "open_png"),
    (Format::Dted, "open_dted"),
];

fn target_for(format: Format) -> &'static str {
    match format {
        Format::Nsif => "open_nitf",
        f => {
            FORMATS
                .iter()
                .find(|(g, _)| *g == f)
                .expect("known format")
                .1
        }
    }
}

/// A `[bands, rows, cols]` image in `block`-sized blocks with `hints` on the asset.
fn image(
    shape: [u32; 3],
    block: u32,
    ty: PixelType,
    hints: &[(&str, Value)],
) -> BufferedImageAssetProvider {
    let [bands, rows, cols] = shape;
    let config = MemoryImageConfig::new(cols, rows)
        .with_bands(bands)
        .with_block_size(block, block)
        .with_pixel_type(ty);
    let metadata = BufferedMetadataProvider::new();
    for (k, v) in hints {
        metadata.set(k, v.clone());
    }
    let provider =
        BufferedImageAssetProvider::new("image:0", config).with_metadata(Arc::new(metadata));
    let n = (bands * rows * cols) as usize * ty.bytes_per_pixel();
    let pixels: Vec<u8> = (0..n).map(|i| (i * 7 + i / 13) as u8).collect();
    let tensor = DlTensor::from_bytes(shape.map(|v| v as usize), ty, pixels).expect("tensor");
    provider.set_full_image(tensor).expect("set_full_image");
    provider
}

fn encode(
    format: Format,
    image: BufferedImageAssetProvider,
    metadata: &[(&str, Value)],
) -> Vec<u8> {
    let mut writer = create(ByteSink::memory(), format).expect("create");
    writer
        .add_asset(
            "image:0",
            AssetProvider::from(image),
            "seed",
            "",
            Vec::<Role>::new(),
        )
        .expect("add_asset");
    if !metadata.is_empty() {
        let m = BufferedMetadataProvider::new();
        for (k, v) in metadata {
            m.set(k, v.clone());
        }
        writer.set_metadata(Arc::new(m)).expect("set_metadata");
    }
    match writer.close().expect("close").into_iter().next() {
        Some(SinkOutput::Memory(bytes)) => bytes.to_vec(),
        other => panic!("expected one in-memory output, got {other:?}"),
    }
}

fn nitf_hints(ic: &str, imode: &str, block: u32) -> Vec<(&'static str, Value)> {
    vec![
        ("IC", json!(ic)),
        ("IMODE", json!(imode)),
        ("NPPBH", json!(block.to_string())),
        ("NPPBV", json!(block.to_string())),
    ]
}

fn dted_metadata() -> Vec<(&'static str, Value)> {
    vec![
        ("dted:origin_longitude", json!(-109.0)),
        ("dted:origin_latitude", json!(38.0)),
        ("dted:longitude_interval", json!(30)),
        ("dted:latitude_interval", json!(30)),
        ("dted:level", json!("DTED1")),
        ("dted:security_code", json!("U")),
        ("dted:vertical_datum", json!("MSL")),
        ("dted:horizontal_datum", json!("WGS84")),
        ("dted:producer_code", json!("US")),
        ("dted:edition_number", json!("01")),
        ("dted:compilation_date", json!("0101")),
        ("dted:partial_cell_indicator", json!("00")),
        ("dted:absolute_horizontal_accuracy", json!("0050")),
        ("dted:absolute_vertical_accuracy", json!("0030")),
        ("dted:relative_vertical_accuracy", json!("0020")),
        ("dted:vertical_accuracy", json!(20)),
    ]
}

/// Small synthetic seeds: `(target, file name, bytes)`.
fn synthetic() -> Vec<(&'static str, String, Vec<u8>)> {
    use PixelType::*;
    let mut out = Vec::new();
    let mut push = |format: Format, name: String, bytes: Vec<u8>| {
        out.push((target_for(format), name, bytes));
    };

    for imode in ["B", "P", "R", "S"] {
        let hints = nitf_hints("NC", imode, 16);
        push(
            Format::Nitf,
            format!("synth-nc-{imode}-3x32x32-u16.ntf"),
            encode(Format::Nitf, image([3, 32, 32], 16, UInt16, &hints), &[]),
        );
    }
    for ty in [Int8, Int16, Int32, UInt32, Float32, Float64, Complex64] {
        let hints = nitf_hints("NC", "B", 8);
        push(
            Format::Nitf,
            format!("synth-nc-{ty:?}-1x8x8.ntf").to_lowercase(),
            encode(Format::Nitf, image([1, 8, 8], 8, ty, &hints), &[]),
        );
    }
    for ic in ["C3", "C8"] {
        let hints = nitf_hints(ic, "B", 32);
        push(
            Format::Nitf,
            format!("synth-{ic}-3x64x64-u8.ntf").to_lowercase(),
            encode(Format::Nitf, image([3, 64, 64], 32, UInt8, &hints), &[]),
        );
    }

    for (name, compression) in [
        ("none", 1),
        ("lzw", 5),
        ("jpeg", 7),
        ("deflate", 8),
        ("packbits", 32773),
    ] {
        let hints = [("259", json!(compression))];
        push(
            Format::Tiff,
            format!("synth-{name}-3x48x48-u8.tif"),
            encode(Format::Tiff, image([3, 48, 48], 16, UInt8, &hints), &[]),
        );
    }
    push(
        Format::Tiff,
        "synth-deflate-1x32x32-f32.tif".into(),
        encode(
            Format::Tiff,
            image([1, 32, 32], 16, Float32, &[("259", json!(8))]),
            &[],
        ),
    );

    let tiled = [
        ("J2K_TILE_WIDTH", json!(16)),
        ("J2K_TILE_HEIGHT", json!(16)),
    ];
    push(
        Format::Jpeg2000,
        "synth-tiled16-3x40x40-u8.j2k".into(),
        encode(Format::Jpeg2000, image([3, 40, 40], 40, UInt8, &[]), &tiled),
    );
    push(
        Format::Jpeg2000,
        "synth-lossy-1x32x32-u16.j2k".into(),
        encode(
            Format::Jpeg2000,
            image([1, 32, 32], 32, UInt16, &[]),
            &[("J2K_LOSSLESS", json!(false))],
        ),
    );

    for bands in [1, 3] {
        push(
            Format::Jpeg,
            format!("synth-{bands}x32x32-u8.jpg"),
            encode(Format::Jpeg, image([bands, 32, 32], 32, UInt8, &[]), &[]),
        );
    }
    for (bands, ty) in [(1, UInt8), (3, UInt8), (4, UInt16)] {
        push(
            Format::Png,
            format!("synth-{bands}x24x24-{ty:?}.png").to_lowercase(),
            encode(Format::Png, image([bands, 24, 24], 24, ty, &[]), &[]),
        );
    }
    push(
        Format::Dted,
        "synth-1x121x121-i16.dt1".into(),
        encode(
            Format::Dted,
            image([1, 121, 121], 121, Int16, &[]),
            &dted_metadata(),
        ),
    );
    out
}

/// One `codec_config` input per indexed chunk (up to four per image) of `data`.
fn codec_seeds(data: &[u8]) -> Vec<Vec<u8>> {
    let Ok(reader) = open(ByteSource::bytes(data.to_vec())) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for key in reader.get_asset_keys(Some(AssetType::Image), None) {
        let Ok(Ok(image)) = reader.get_asset(&key).map(AssetProvider::into_image) else {
            continue;
        };
        let (Some(config), Some(index)) = (image.codec_config(), image.tile_index()) else {
            continue;
        };
        let token = config.to_bytes();
        for (_, location) in index.iter().take(4) {
            if let Some(input) =
                chunk_bytes(location, data).and_then(|c| join_codec_input(&token, &c))
            {
                out.push(input);
            }
        }
    }
    out
}

fn write(dir: &Path, name: &str, bytes: &[u8]) {
    fs::create_dir_all(dir).expect("create corpus dir");
    fs::write(dir.join(name), bytes).expect("write seed");
}

fn main() {
    let fuzz_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let corpus = fuzz_dir.join("corpus");
    let unit = fuzz_dir.join("../data/unit");

    let mut seeds: Vec<(&'static str, String, Vec<u8>)> = Vec::new();
    let mut entries: Vec<_> = fs::read_dir(&unit)
        .expect("data/unit exists")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .collect();
    entries.sort();
    for path in entries {
        let bytes = fs::read(&path).expect("read seed");
        let format = Format::sniff(&bytes).or_else(|| Format::from_path(&path));
        let Some(format) = format else { continue };
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        seeds.push((target_for(format), name, bytes));
    }
    seeds.extend(synthetic());

    let mut codec = 0;
    for (target, name, bytes) in &seeds {
        write(&corpus.join(target), name, bytes);
        for (i, input) in codec_seeds(bytes).iter().enumerate() {
            write(
                &corpus.join("codec_config"),
                &format!("{name}.chunk{i}"),
                input,
            );
            codec += 1;
        }
    }
    for (_, target) in FORMATS {
        let n = fs::read_dir(corpus.join(target))
            .map(|d| d.count())
            .unwrap_or(0);
        println!("{target}: {n} files");
    }
    println!("codec_config: {codec} inputs written");
}
