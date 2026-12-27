//! Rust-only tests of `open` / `create`: local, in-memory, and recording
//! `RangeReader` sources, detection order, and R-set routing. Nothing here
//! touches Python.

use std::sync::Arc;

use bytes::Bytes;

use super::*;
use crate::buffered::{BufferedImageAssetProvider, MemoryImageConfig};
use crate::error::ErrorKind;
use crate::remote::FakeReader;
use crate::sink::SinkOutput;
use crate::tensor::DlTensor;
use crate::traits::AssetProvider;
use crate::types::PixelType;

fn fixture(name: &str) -> String {
    format!("{}/../../data/unit/{name}", env!("CARGO_MANIFEST_DIR"))
}

fn fixture_bytes(name: &str) -> Vec<u8> {
    std::fs::read(fixture(name)).unwrap()
}

const NITF_256: &str = "nitf21-256x256-3band-8bit-nc.ntf";
const NITF_8: &str = "nitf21-8x8-1band-8bit-nc.ntf";
const TIFF: &str = "tiff-256x256-1band-8bit-tiled-deflate.tif";
const DTED: &str = "dted-16x16-1band-int16.dt1";

fn image(reader: &DatasetReader, key: &str) -> Arc<dyn ImageAssetProvider> {
    reader.get_asset(key).unwrap().into_image().unwrap()
}

fn first_block(reader: &DatasetReader) -> DlTensor {
    let key = reader.get_asset_keys(Some(AssetType::Image), None)[0].clone();
    image(reader, &key).get_block(0, 0, 0, None).unwrap()
}

/// A recording ranged source over `data`, plus its request logs.
fn recorded(data: Vec<u8>) -> (FakeReader, impl Fn() -> Vec<(u64, usize)>) {
    let reader = FakeReader::new(data);
    let log = reader.log_handle();
    (reader, move || log.lock().unwrap().clone())
}

/// A `cols x rows` single-band u8 image whose pixel values are `seed + i`.
fn u8_image(key: &str, cols: u32, rows: u32, seed: u8) -> BufferedImageAssetProvider {
    let config = MemoryImageConfig::new(cols, rows)
        .with_bands(1)
        .with_block_size(cols, rows)
        .with_pixel_type(PixelType::UInt8);
    let provider = BufferedImageAssetProvider::new(key, config);
    let pixels: Vec<u8> = (0..cols * rows)
        .map(|i| seed.wrapping_add(i as u8))
        .collect();
    let tensor = DlTensor::from_vec([1, rows as usize, cols as usize], pixels).unwrap();
    provider.set_full_image(tensor).unwrap();
    provider
}

fn memory_output(outputs: &[SinkOutput], idx: usize) -> Bytes {
    match &outputs[idx] {
        SinkOutput::Memory(b) => b.clone(),
        other => panic!("expected a memory output, got {other:?}"),
    }
}

// ------------------------------------------------------------------ sources

#[test]
fn opens_a_local_path_and_reads_a_block() {
    let reader = open(fixture(NITF_256)).unwrap();
    assert_eq!(
        reader.get_asset_keys(Some(AssetType::Image), None),
        vec!["image:0"]
    );
    assert_eq!(first_block(&reader).shape(), [3, 256, 256]);
    reader.close().unwrap();
}

#[test]
fn opens_in_memory_bytes_by_magic() {
    for name in [
        NITF_8,
        TIFF,
        DTED,
        "j2k-128x128-1band-8bit-rpcl-3tileparts.j2k",
    ] {
        let from_path = first_block(&open(fixture(name)).unwrap());
        let from_bytes = first_block(&open(ByteSource::bytes(fixture_bytes(name))).unwrap());
        assert_eq!(
            from_bytes.as_bytes().unwrap(),
            from_path.as_bytes().unwrap(),
            "{name}"
        );
    }
}

#[test]
fn opens_a_recording_range_reader_on_demand() {
    let data = fixture_bytes(TIFF);
    let len = data.len();
    let (reader, calls) = recorded(data);
    let dataset = open(ByteSource::ranged(reader)).unwrap();
    let block = first_block(&dataset);
    assert_eq!(block.shape()[0], 1);
    let fetched: usize = calls().iter().map(|&(_, n)| n).sum();
    assert!(!calls().is_empty());
    assert!(fetched <= len, "never more than the file");
}

#[test]
fn sniffing_costs_no_extra_request() {
    // Detected and explicit opens issue the same requests — for a nameless
    // source (default 64 KiB prefetch) and for a named one (the extension's
    // prefetch, e.g. DTED's 4 KiB).
    let cases: &[(&str, Format, Option<&str>)] = &[
        (TIFF, Format::Tiff, None),
        (NITF_256, Format::Nitf, None),
        (DTED, Format::Dted, Some("s3://bucket/cell.dt1")),
        (NITF_256, Format::Nitf, Some("s3://bucket/image.ntf")),
    ];
    for &(name, format, url) in cases {
        let run = |explicit: Option<Format>| {
            let (reader, calls) = recorded(fixture_bytes(name));
            let mut source = ByteSource::ranged(reader);
            if let Some(url) = url {
                source = source.named(url);
            }
            let mut opts = OpenOptions::new().source(source);
            if let Some(f) = explicit {
                opts = opts.format(f);
            }
            let dataset = opts.open().unwrap();
            first_block(&dataset);
            calls()
        };
        assert_eq!(run(None), run(Some(format)), "{name} {url:?}");
    }
}

#[test]
fn ranged_png_detected_without_name_reads_every_byte() {
    // Monolithic formats need the whole file; a nameless ranged PNG is still
    // detected and read (one header prefetch, then the remainder).
    let mut png = Vec::new();
    {
        let mut writer = create(ByteSink::memory(), Format::Png).unwrap();
        writer
            .add_asset(
                "image:0",
                AssetProvider::from(u8_image("image:0", 8, 8, 1)),
                "",
                "",
                [Role::DATA],
            )
            .unwrap();
        png.extend_from_slice(&memory_output(&writer.close().unwrap(), 0));
    }
    let (reader, _calls) = recorded(png);
    let dataset = open(ByteSource::ranged(reader)).unwrap();
    let block = first_block(&dataset);
    assert_eq!(block.as_bytes().unwrap()[..3], [1, 2, 3]);
}

// ---------------------------------------------------------------- detection

#[test]
fn magic_outranks_a_wrong_extension() {
    let dir = tempfile::tempdir().unwrap();
    let misnamed = dir.path().join("really-a-tiff.ntf");
    std::fs::copy(fixture(TIFF), &misnamed).unwrap();
    let reader = open(misnamed.as_path()).unwrap();
    let expected = first_block(&open(fixture(TIFF)).unwrap());
    assert_eq!(
        first_block(&reader).as_bytes().unwrap(),
        expected.as_bytes().unwrap()
    );
}

#[test]
fn explicit_format_outranks_magic() {
    let err = OpenOptions::new()
        .format(Format::Dted)
        .source(fixture(TIFF))
        .open()
        .unwrap_err();
    // The DTED reader rejected the TIFF: the explicit format was used.
    assert_ne!(err.kind(), ErrorKind::Unsupported);
    assert!(open(fixture(TIFF)).is_ok());
}

#[test]
fn extension_is_the_fallback_when_magic_is_unknown() {
    let (format, _) = ByteSource::bytes(b"no known magic here".to_vec())
        .named("s3://bucket/image.ntf.r2")
        .resolve(None)
        .unwrap();
    assert_eq!(format, Format::Nitf);
    let (format, _) = ByteSource::bytes(fixture_bytes(NITF_8))
        .named("image.tif")
        .resolve(None)
        .unwrap();
    assert_eq!(format, Format::Nitf, "magic first");
    let (format, _) = ByteSource::bytes(fixture_bytes(NITF_8))
        .resolve(Some(Format::Tiff))
        .unwrap();
    assert_eq!(format, Format::Tiff, "explicit first");
}

#[test]
fn undetermined_format_is_invalid_data() {
    let err = open(ByteSource::bytes(b"fake data".to_vec())).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidData);
    assert!(err.to_string().contains("cannot determine the format"));

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mystery.xyz");
    std::fs::write(&path, b"fake data").unwrap();
    let err = open(path.as_path()).unwrap_err();
    assert!(err.to_string().contains("mystery.xyz"), "{err}");
}

#[test]
fn nsif_sniffs_as_nsif_and_opens_through_the_jbp_reader() {
    let bytes = fixture_bytes("nsif10-8x8-1band-8bit-nc.nsif");
    let (format, _) = ByteSource::bytes(bytes.clone()).resolve(None).unwrap();
    assert_eq!(format, Format::Nsif);
    for explicit in [None, Some(Format::Nitf), Some(Format::Nsif)] {
        let mut opts = OpenOptions::new().source(ByteSource::bytes(bytes.clone()));
        if let Some(f) = explicit {
            opts = opts.format(f);
        }
        first_block(&opts.open().unwrap());
    }
}

/// NSIF01.01 (JBP §5.11.1.1, §5.11.1.2) has the NITF 02.10 header layout, so the
/// NSIF fixture with its FVER rewritten is a valid NSIF 01.01 file.
#[test]
fn nsif_01_01_sniffs_as_nsif_and_opens_through_the_jbp_reader() {
    let mut bytes = fixture_bytes("nsif10-8x8-1band-8bit-nc.nsif");
    assert_eq!(&bytes[..9], b"NSIF01.00");
    bytes[4..9].copy_from_slice(b"01.01");
    let (format, _) = ByteSource::bytes(bytes.clone()).resolve(None).unwrap();
    assert_eq!(format, Format::Nsif);
    for explicit in [None, Some(Format::Nitf), Some(Format::Nsif)] {
        let mut opts = OpenOptions::new().source(ByteSource::bytes(bytes.clone()));
        if let Some(f) = explicit {
            opts = opts.format(f);
        }
        let dataset = opts.open().unwrap();
        assert_eq!(
            dataset.metadata().get_value("FVER"),
            Some(serde_json::json!("01.01"))
        );
        first_block(&dataset);
    }
}

#[test]
fn missing_file_is_io() {
    let err = open("/nonexistent/osml/no-such.ntf").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Io);
}

#[test]
fn no_source_or_sink_is_invalid_input() {
    assert_eq!(
        OpenOptions::new().open().unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        CreateOptions::new(Format::Png).create().unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
}

// ----------------------------------------------------------------- R-sets

/// `img.ntf` (256x256) plus `img.ntf.r1` / `img.ntf.r3` (8x8) in a temp dir.
fn rset_dir() -> (tempfile::TempDir, [String; 3]) {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("img.ntf");
    let r1 = dir.path().join("img.ntf.r1");
    let r3 = dir.path().join("img.ntf.r3");
    std::fs::copy(fixture(NITF_256), &base).unwrap();
    std::fs::copy(fixture(NITF_8), &r1).unwrap();
    std::fs::copy(fixture(NITF_8), &r3).unwrap();
    let s = |p: std::path::PathBuf| p.to_str().unwrap().to_string();
    (dir, [s(base), s(r1), s(r3)])
}

#[test]
fn rset_paths_infer_roles_from_suffix_in_any_order() {
    let (_dir, [base, r1, r3]) = rset_dir();
    let reader = OpenOptions::new()
        .source(r3.as_str())
        .source(base.as_str())
        .source(r1.as_str())
        .open()
        .unwrap();
    let keys = reader.get_asset_keys(Some(AssetType::Image), None);
    for k in ["image:0", "image:0:overview:1", "image:0:overview:3"] {
        assert!(keys.contains(&k.to_string()), "{k} in {keys:?}");
    }
    assert!(!reader.has_asset("image:0:overview:2"));
    assert_eq!(image(&reader, "image:0").num_rows(), 256);
    let overview = reader.get_asset("image:0:overview:1").unwrap();
    assert!(overview.roles().contains(&Role::OVERVIEW));
    assert_eq!(image(&reader, "image:0:overview:3").num_rows(), 8);
    assert_eq!(
        reader.get_asset_keys(Some(AssetType::Text), None),
        Vec::<String>::new()
    );
}

#[test]
fn second_data_path_is_rejected() {
    let err = OpenOptions::new()
        .source(fixture(NITF_256))
        .source(fixture(NITF_8))
        .open()
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
    assert!(err.to_string().contains("R-set pattern"), "{err}");
}

#[test]
fn duplicate_overview_level_is_rejected() {
    let (_dir, [base, r1, _]) = rset_dir();
    let err = OpenOptions::new()
        .source(base.as_str())
        .source(r1.as_str())
        .source_with_roles(fixture(NITF_8), [Role::overview(1)])
        .open()
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
}

#[test]
fn nameless_sources_route_by_explicit_roles() {
    let reader = OpenOptions::new()
        .format(Format::Nitf)
        .source_with_roles(ByteSource::bytes(fixture_bytes(NITF_8)), ["overview:2"])
        .source_with_roles(ByteSource::bytes(fixture_bytes(NITF_256)), [Role::DATA])
        .source_with_roles(ByteSource::bytes(fixture_bytes(NITF_8)), ["metadata"])
        .open()
        .unwrap();
    assert_eq!(image(&reader, "image:0").num_rows(), 256);
    assert_eq!(image(&reader, "image:0:overview:2").num_rows(), 8);

    let err = OpenOptions::new()
        .source(ByteSource::bytes(fixture_bytes(NITF_256)))
        .source(ByteSource::bytes(fixture_bytes(NITF_8)))
        .open()
        .unwrap_err();
    assert_eq!(
        err.kind(),
        ErrorKind::InvalidInput,
        "a second nameless source needs roles"
    );
}

#[test]
fn named_ranged_sources_infer_rset_roles() {
    let (base, _) = recorded(fixture_bytes(NITF_256));
    let (r1, _) = recorded(fixture_bytes(NITF_8));
    let reader = OpenOptions::new()
        .source(ByteSource::ranged(base).named("s3://b/img.ntf"))
        .source(ByteSource::ranged(r1).named("s3://b/img.ntf.r1"))
        .open()
        .unwrap();
    assert!(reader.has_asset("image:0:overview:1"));
}

#[test]
fn overview_without_an_image_is_rejected() {
    // A NITF holding only a text segment.
    let mut writer = create(ByteSink::memory(), Format::Nitf).unwrap();
    writer
        .add_asset(
            "text:0",
            AssetProvider::from(crate::buffered::BufferedTextAssetProvider::new(
                "text:0",
                "hello".to_string(),
                "utf-8",
            )),
            "",
            "",
            [Role::DATA],
        )
        .unwrap();
    let text_only = memory_output(&writer.close().unwrap(), 0);

    let err = OpenOptions::new()
        .source_with_roles(fixture(NITF_256), [Role::DATA])
        .source_with_roles(ByteSource::bytes(text_only), [Role::overview(1)])
        .open()
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidData);
    assert!(
        err.to_string().contains("does not contain an image asset"),
        "{err}"
    );
}

// ------------------------------------------------------------------ writing

#[test]
fn creates_into_memory_and_reopens() {
    for format in [Format::Nitf, Format::Nsif, Format::Tiff, Format::Png] {
        let mut writer = create(ByteSink::memory(), format).unwrap();
        writer
            .add_asset(
                "image:0",
                AssetProvider::from(u8_image("image:0", 16, 8, 10)),
                "title",
                "description",
                [Role::DATA],
            )
            .unwrap();
        let outputs = writer.close().unwrap();
        assert_eq!(outputs.len(), 1);
        let file = memory_output(&outputs, 0);
        let (detected, _) = ByteSource::bytes(file.clone()).resolve(None).unwrap();
        assert_eq!(detected, format);
        let block = first_block(&open(ByteSource::bytes(file)).unwrap());
        assert_eq!(block.shape(), [1, 8, 16], "{format}");
        assert_eq!(block.as_bytes().unwrap()[..2], [10, 11], "{format}");
    }
}

/// Writes an 8x8 image as `format` with optional file metadata, returning the
/// file's FHDR + FVER.
fn written_magic(
    format: Format,
    metadata: Option<Arc<dyn crate::traits::MetadataProvider>>,
) -> Vec<u8> {
    let mut writer = create(ByteSink::memory(), format).unwrap();
    if let Some(metadata) = metadata {
        writer.set_metadata(metadata).unwrap();
    }
    writer
        .add_asset(
            "image:0",
            AssetProvider::from(u8_image("image:0", 8, 8, 0)),
            "",
            "",
            [Role::DATA],
        )
        .unwrap();
    memory_output(&writer.close().unwrap(), 0)[..9].to_vec()
}

/// File metadata carrying only `FVER`.
fn fver_metadata(fver: &str) -> Arc<dyn crate::traits::MetadataProvider> {
    let metadata = crate::buffered::BufferedMetadataProvider::new();
    metadata.set("FVER", serde_json::json!(fver));
    Arc::new(metadata)
}

/// NSIF output is NSIF01.01 by default; a copy of an NSIF file, which carries the
/// source's FVER in its file metadata, keeps the source's version.
#[test]
fn nsif_output_defaults_to_01_01_and_a_copy_keeps_the_source_version() {
    assert_eq!(written_magic(Format::Nsif, None), b"NSIF01.01");

    let mut v11 = fixture_bytes("nsif10-8x8-1band-8bit-nc.nsif");
    v11[4..9].copy_from_slice(b"01.01");
    for source in [fixture_bytes("nsif10-8x8-1band-8bit-nc.nsif"), v11] {
        let reader = open(ByteSource::bytes(source.clone())).unwrap();
        assert_eq!(
            written_magic(Format::Nsif, Some(reader.metadata())),
            source[..9]
        );
    }

    // A NITF source names no NSIF version, so the copy is the default 01.01.
    let nitf = open(ByteSource::bytes(fixture_bytes(NITF_8))).unwrap();
    assert_eq!(
        written_magic(Format::Nsif, Some(nitf.metadata())),
        b"NSIF01.01"
    );
}

/// Every NSIF format alias writes the version it names, and a named version
/// wins over a conflicting FVER in the file metadata; plain `nsif` follows FVER.
#[test]
fn nsif_format_aliases_write_their_version() {
    let cases: &[(&str, Option<&str>, &[u8; 9])] = &[
        ("nsif", None, b"NSIF01.01"),
        ("nsif", Some("01.00"), b"NSIF01.00"),
        ("nsif", Some("01.01"), b"NSIF01.01"),
        ("nsif10", None, b"NSIF01.00"),
        ("nsif1.0", None, b"NSIF01.00"),
        ("nsif10", Some("01.01"), b"NSIF01.00"),
        ("nsif1.0", Some("01.01"), b"NSIF01.00"),
        ("nsif11", None, b"NSIF01.01"),
        ("nsif1.1", None, b"NSIF01.01"),
        ("nsif11", Some("01.00"), b"NSIF01.01"),
        ("nsif1.1", Some("01.00"), b"NSIF01.01"),
        ("nitf", Some("01.00"), b"NITF02.10"),
    ];
    for &(alias, fver, magic) in cases {
        let format: Format = alias.parse().unwrap();
        assert_eq!(
            written_magic(format, fver.map(fver_metadata)),
            magic,
            "{alias} with FVER {fver:?}"
        );
    }
}

/// A version-named NSIF format reads any NITF/NSIF file, as `Nsif` does.
#[test]
fn version_named_nsif_formats_read_like_nsif() {
    let bytes = fixture_bytes("nsif10-8x8-1band-8bit-nc.nsif");
    for format in [Format::Nsif10, Format::Nsif11] {
        let opts = OpenOptions::new()
            .source(ByteSource::bytes(bytes.clone()))
            .format(format);
        first_block(&opts.open().unwrap());
    }
}

#[test]
fn creates_a_local_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out.tif");
    let mut writer = create(path.as_path(), Format::Tiff).unwrap();
    writer
        .add_asset(
            "image:0",
            AssetProvider::from(u8_image("image:0", 8, 8, 0)),
            "",
            "",
            [Role::DATA],
        )
        .unwrap();
    assert_eq!(
        writer.close().unwrap(),
        vec![SinkOutput::Path(path.clone())]
    );
    assert_eq!(
        first_block(&open(path.as_path()).unwrap()).shape(),
        [1, 8, 8]
    );
}

#[test]
fn writes_and_reads_an_rset_pyramid_with_roles() {
    let mut writer = CreateOptions::new(Format::Nitf)
        .sink_with_roles(ByteSink::memory(), [Role::DATA])
        .sink_with_roles(ByteSink::memory(), [Role::overview(1)])
        .create()
        .unwrap();
    writer
        .add_asset(
            "image:0",
            AssetProvider::from(u8_image("image:0", 16, 16, 0)),
            "",
            "",
            [Role::DATA],
        )
        .unwrap();
    writer
        .add_asset(
            "image:0:overview:1",
            AssetProvider::from(u8_image("image:0:overview:1", 8, 8, 100)),
            "",
            "",
            [Role::OVERVIEW],
        )
        .unwrap();
    let outputs = writer.close().unwrap();
    assert_eq!(outputs.len(), 2);

    let reader = OpenOptions::new()
        .source_with_roles(ByteSource::bytes(memory_output(&outputs, 0)), [Role::DATA])
        .source_with_roles(
            ByteSource::bytes(memory_output(&outputs, 1)),
            [Role::overview(1)],
        )
        .open()
        .unwrap();
    assert_eq!(image(&reader, "image:0").num_rows(), 16);
    let overview = image(&reader, "image:0:overview:1");
    assert_eq!(overview.num_rows(), 8);
    assert_eq!(
        overview
            .get_block(0, 0, 0, None)
            .unwrap()
            .as_bytes()
            .unwrap()[0],
        100
    );
}

#[test]
fn rset_paths_route_writes_by_suffix() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("out.ntf");
    let r1 = dir.path().join("out.ntf.r1");
    let mut writer = CreateOptions::new(Format::Nitf)
        .sink(r1.as_path())
        .sink(base.as_path())
        .create()
        .unwrap();
    writer
        .add_asset(
            "image:0",
            AssetProvider::from(u8_image("image:0", 16, 16, 0)),
            "",
            "",
            [Role::DATA],
        )
        .unwrap();
    writer
        .add_asset(
            "image:0:overview:1",
            AssetProvider::from(u8_image("image:0:overview:1", 8, 8, 0)),
            "",
            "",
            [Role::OVERVIEW],
        )
        .unwrap();
    // Commits follow the order sinks were added.
    assert_eq!(
        writer.close().unwrap(),
        vec![SinkOutput::Path(r1.clone()), SinkOutput::Path(base.clone())]
    );
    assert_eq!(image(&open(r1.as_path()).unwrap(), "image:0").num_rows(), 8);
    assert_eq!(
        image(&open(base.as_path()).unwrap(), "image:0").num_rows(),
        16
    );
}

#[test]
fn write_routing_errors() {
    let err = CreateOptions::new(Format::Nitf)
        .sink("a.ntf")
        .sink("b.ntf")
        .create()
        .unwrap_err();
    assert!(err.to_string().contains("R-set pattern"), "{err}");

    let err = CreateOptions::new(Format::Nitf)
        .sink_with_roles(ByteSink::memory(), ["overview:1"])
        .sink_with_roles(ByteSink::memory(), ["overview:2"])
        .create()
        .unwrap_err();
    assert!(err.to_string().contains("two roles"), "{err}");

    let err = CreateOptions::new(Format::Nitf)
        .sink(ByteSink::memory())
        .sink(ByteSink::memory())
        .create()
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
}

#[test]
fn failed_or_unrouted_writer_sinks_are_aborted() {
    use crate::sink::tests::{endings, RecordingWriter};
    // Routing fails: neither sink is opened, and each is aborted once.
    let (a, log_a) = RecordingWriter::new();
    let (b, log_b) = RecordingWriter::new();
    let err = CreateOptions::new(Format::Png)
        .sink(ByteSink::writer(a).named("a.png"))
        .sink(ByteSink::writer(b).named("b.png"))
        .create()
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
    assert_eq!(endings(&log_a.lock().unwrap()), (0, 1));
    assert_eq!(endings(&log_b.lock().unwrap()), (0, 1));

    // An unrouted sink is aborted at create; the routed one commits at close.
    let (base, log_base) = RecordingWriter::new();
    let (extra, log_extra) = RecordingWriter::new();
    let mut writer = CreateOptions::new(Format::Png)
        .sink_with_roles(ByteSink::writer(base), [Role::DATA])
        .sink_with_roles(ByteSink::writer(extra), [Role::METADATA])
        .create()
        .unwrap();
    assert_eq!(endings(&log_extra.lock().unwrap()), (0, 1));
    writer
        .add_asset(
            "image:0",
            AssetProvider::from(u8_image("image:0", 4, 4, 0)),
            "",
            "",
            [Role::DATA],
        )
        .unwrap();
    assert_eq!(writer.close().unwrap(), vec![SinkOutput::Writer]);
    assert_eq!(endings(&log_base.lock().unwrap()), (1, 0));
}

#[test]
fn unrouted_sinks_are_not_opened() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("out.png");
    let extra = dir.path().join("extra.png");
    let mut writer = CreateOptions::new(Format::Png)
        .sink_with_roles(base.as_path(), [Role::DATA])
        .sink_with_roles(extra.as_path(), [Role::METADATA])
        .create()
        .unwrap();
    writer
        .add_asset(
            "image:0",
            AssetProvider::from(u8_image("image:0", 4, 4, 0)),
            "",
            "",
            [Role::DATA],
        )
        .unwrap();
    assert_eq!(writer.close().unwrap(), vec![SinkOutput::Path(base)]);
    assert!(!extra.exists());
}

// --------------------------------------------------------------- structures

const NITF_FILE_TRES: &str = "nitf21-8x8-1band-8bit-file-tres.ntf";

/// A search-path directory overriding CSDIDA (70 bytes of CEDATA) with two
/// fields of its own.
fn csdida_override() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("tre")).unwrap();
    std::fs::write(
        dir.path().join("tre/tre_csdida.ksy"),
        "meta:\n  id: tre_csdida\n  endian: be\nseq:\n\
         \x20 - id: OVERRIDE_DAY\n    type: str\n    size: 2\n    encoding: BCS-N\n\
         \x20 - id: OVERRIDE_REST\n    type: str\n    size: 68\n    encoding: BCS-A\n",
    )
    .unwrap();
    dir
}

fn registry_with(dir: &tempfile::TempDir) -> Arc<StructureRegistry> {
    let mut registry = StructureRegistry::new();
    registry.add_search_path(dir.path());
    Arc::new(registry)
}

fn csdida(reader: &DatasetReader) -> serde_json::Value {
    reader
        .metadata()
        .entries(None)
        .remove("CSDIDA")
        .expect("CSDIDA decoded")
}

#[test]
fn open_resolves_structures_through_the_given_registry() {
    let builtin = open(fixture(NITF_FILE_TRES)).unwrap();
    assert_eq!(csdida(&builtin)["DAY"], "26");

    let dir = csdida_override();
    let custom = OpenOptions::new()
        .structures(registry_with(&dir))
        .source(fixture(NITF_FILE_TRES))
        .open()
        .unwrap();
    let fields = csdida(&custom);
    assert_eq!(fields["OVERRIDE_DAY"], "26");
    assert!(fields.get("DAY").is_none(), "{fields}");
}

#[test]
fn create_encodes_structures_through_the_given_registry() {
    let dir = csdida_override();
    let rest = format!("{:<68}", "JUL2021WV0303000AAP10000");
    let meta = crate::buffered::BufferedMetadataProvider::new();
    meta.set(
        "CSDIDA",
        serde_json::json!({ "OVERRIDE_DAY": "26", "OVERRIDE_REST": rest }),
    );

    let mut writer = CreateOptions::new(Format::Nitf)
        .structures(registry_with(&dir))
        .sink(ByteSink::memory())
        .create()
        .unwrap();
    writer.set_metadata(Arc::new(meta)).unwrap();
    writer
        .add_asset(
            "image:0",
            AssetProvider::from(u8_image("image:0", 8, 8, 0)),
            "",
            "",
            [Role::DATA],
        )
        .unwrap();
    let bytes = memory_output(&writer.close().unwrap(), 0);

    // Read back with the built-in definition: the custom fields were encoded.
    let fields = csdida(&open(ByteSource::bytes(bytes)).unwrap());
    assert_eq!(fields["DAY"], "26");
    assert_eq!(fields["MONTH"], "JUL");
    assert_eq!(fields["YEAR"], "2021");
}
