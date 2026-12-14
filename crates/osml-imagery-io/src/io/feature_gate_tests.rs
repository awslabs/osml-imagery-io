//! Compiled-out capabilities fail with `Unsupported` naming the cargo feature
//! that would enable them. Each test only exists in builds that lack the
//! feature, so run these with `--no-default-features --features <subset>`.

#![allow(dead_code, unused_imports)]

use super::*;
use crate::error::{Error, ErrorKind};
use crate::traits::ImageAssetProvider;
use crate::types::AssetType;

fn fixture(name: &str) -> String {
    format!("{}/../../data/unit/{name}", env!("CARGO_MANIFEST_DIR"))
}

#[track_caller]
fn assert_unsupported(err: Error, feature: &str) {
    assert_eq!(err.kind(), ErrorKind::Unsupported, "{err}");
    let quoted = format!("'{feature}'");
    assert!(
        err.to_string().contains(&quoted),
        "{err} should name {quoted}"
    );
}

#[track_caller]
fn assert_open_unsupported(name: &str, feature: &str) {
    match open(fixture(name)) {
        Ok(_) => panic!("{name} opened without the '{feature}' feature"),
        Err(e) => assert_unsupported(e, feature),
    }
}

#[cfg(not(feature = "tiff"))]
#[test]
fn tiff_without_feature() {
    assert_open_unsupported("tiff-256x256-1band-8bit-tiled-deflate.tif", "tiff");
}

#[cfg(not(feature = "jpeg2000"))]
#[test]
fn jpeg2000_without_feature() {
    assert_open_unsupported("j2k-128x128-1band-8bit-rpcl-3tileparts.j2k", "jpeg2000");
}

#[cfg(not(feature = "dted"))]
#[test]
fn dted_without_feature() {
    assert_open_unsupported("dted-16x16-1band-int16.dt1", "dted");
}

#[cfg(not(feature = "nitf"))]
#[test]
fn nitf_without_feature() {
    assert_open_unsupported("nitf21-8x8-1band-8bit-nc.ntf", "nitf");
}

#[cfg(not(feature = "jpeg"))]
#[test]
fn jpeg_without_feature() {
    // SOI followed by an APP0 marker: enough for sniffing to say JPEG.
    let jpeg = ByteSource::bytes(b"\xFF\xD8\xFF\xE0\0\x10JFIF\0".to_vec());
    match open(jpeg) {
        Ok(_) => panic!("JPEG opened without the 'jpeg' feature"),
        Err(e) => assert_unsupported(e, "jpeg"),
    }
    let dir = tempfile::tempdir().unwrap();
    match create(dir.path().join("out.jpg"), Format::Jpeg) {
        Ok(_) => panic!("JPEG writer created without the 'jpeg' feature"),
        Err(e) => assert_unsupported(e, "jpeg"),
    }
}

#[cfg(not(feature = "png"))]
#[test]
fn png_without_feature() {
    let png = ByteSource::bytes(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec());
    match open(png) {
        Ok(_) => panic!("PNG opened without the 'png' feature"),
        Err(e) => assert_unsupported(e, "png"),
    }
    let dir = tempfile::tempdir().unwrap();
    match create(dir.path().join("out.png"), Format::Png) {
        Ok(_) => panic!("PNG writer created without the 'png' feature"),
        Err(e) => assert_unsupported(e, "png"),
    }
}

/// Opens a NITF fixture and decodes its first block.
#[cfg(feature = "nitf")]
fn decode_first_nitf_block(name: &str) -> crate::Result<()> {
    let reader = open(fixture(name))?;
    let key = reader.get_asset_keys(Some(AssetType::Image), None)[0].clone();
    let image = reader
        .get_asset(&key)?
        .into_image()
        .expect("an image asset");
    image.get_block(0, 0, 0, None)?;
    Ok(())
}

/// A NITF container opens, but a block whose compression needs a
/// compiled-out codec fails when it is decoded.
#[cfg(all(feature = "nitf", not(feature = "jpeg2000")))]
#[test]
fn nitf_j2k_block_without_jpeg2000() {
    let err = decode_first_nitf_block("nitf21-64x64-3band-8bit-j2k.ntf")
        .expect_err("J2K block decoded without the 'jpeg2000' feature");
    assert_unsupported(err, "jpeg2000");
}

#[cfg(all(feature = "nitf", not(feature = "jpeg")))]
#[test]
fn nitf_jpeg_block_without_jpeg() {
    let err = decode_first_nitf_block("nitf21-64x64-3band-8bit-jpeg.ntf")
        .expect_err("JPEG block decoded without the 'jpeg' feature");
    assert_unsupported(err, "jpeg");
}
