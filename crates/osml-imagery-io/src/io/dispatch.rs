//! Format dispatch: the reader and writer implementation for each [`Format`].
//!
//! The one place that names the per-format reader and writer types. Callers
//! check [`Format::ensure_supported`] first, so a compiled-out format never
//! reaches the arms that return `Unsupported` here; those arms exist so the
//! match stays exhaustive under every feature combination.

use std::io::Write;

use super::Structures;
use crate::error::CodecError;
use crate::format::Format;
use crate::owned_buffer::OwnedBuffer;
use crate::traits::{DatasetReaderImpl, DatasetWriterImpl};

/// The `format` reader over `buffer`. NITF and NSIF both open through the JBP
/// reader, which accepts either, resolving structure definitions through
/// `structures` (built-ins only when `None`).
// With every format compiled out only the `Unsupported` arm remains.
#[cfg_attr(
    not(any(
        feature = "nitf",
        feature = "tiff",
        feature = "jpeg2000",
        feature = "jpeg",
        feature = "png",
        feature = "dted"
    )),
    allow(unused_variables, unreachable_code)
)]
pub(crate) fn reader_for(
    format: Format,
    buffer: OwnedBuffer,
    structures: &Structures,
) -> Result<Box<dyn DatasetReaderImpl>, CodecError> {
    // Only the NITF arm reads the registry.
    #[cfg(not(feature = "nitf"))]
    let _ = structures;
    Ok(match format {
        #[cfg(feature = "nitf")]
        Format::Nitf | Format::Nsif | Format::Nsif10 | Format::Nsif11 => Box::new(
            crate::jbp::JBPDatasetReader::from_buffer_with_registry(buffer, structures.registry())?,
        ),
        #[cfg(feature = "tiff")]
        Format::Tiff => Box::new(crate::tiff::TIFFDatasetReader::from_buffer(buffer)?),
        #[cfg(feature = "jpeg2000")]
        Format::Jpeg2000 => Box::new(crate::j2k::J2KDatasetReader::from_buffer(buffer)?),
        #[cfg(feature = "jpeg")]
        Format::Jpeg => Box::new(crate::jpeg::JPEGDatasetReader::from_buffer(buffer)?),
        #[cfg(feature = "png")]
        Format::Png => Box::new(crate::png::PNGDatasetReader::from_buffer(buffer)?),
        #[cfg(feature = "dted")]
        Format::Dted => Box::new(crate::dted::DTEDDatasetReader::from_buffer(buffer)?),
        #[allow(unreachable_patterns)]
        other => {
            other.ensure_supported()?;
            unreachable!("{other} is supported but has no reader")
        }
    })
}

/// The `format` writer emitting through `output`, resolving NITF structure
/// definitions through `structures` (built-ins only when `None`).
#[cfg_attr(
    not(any(
        feature = "nitf",
        feature = "tiff",
        feature = "jpeg2000",
        feature = "jpeg",
        feature = "png",
        feature = "dted"
    )),
    allow(unused_variables, unreachable_code)
)]
pub(crate) fn writer_for(
    format: Format,
    output: Box<dyn Write + Send>,
    structures: &Structures,
) -> Result<Box<dyn DatasetWriterImpl>, CodecError> {
    // Only the NITF arm reads the registry.
    #[cfg(not(feature = "nitf"))]
    let _ = structures;
    Ok(match format {
        #[cfg(feature = "nitf")]
        Format::Nitf | Format::Nsif | Format::Nsif10 | Format::Nsif11 => {
            use crate::jbp::{JBPDatasetWriter, NitfFormat};

            // Plain NSIF output is NSIF01.01, the version JBP-2024.1 profiles,
            // unless the file metadata's FVER keeps an NSIF source's version. A
            // format that names its version writes exactly that version.
            let (version, pinned) = match format {
                Format::Nitf => (NitfFormat::Nitf21, true),
                Format::Nsif10 => (NitfFormat::Nsif10, true),
                Format::Nsif11 => (NitfFormat::Nsif11, true),
                _ => (NitfFormat::Nsif11, false),
            };
            let writer = JBPDatasetWriter::new_with_output_and_registry(
                output,
                version,
                structures.registry(),
            )?;
            Box::new(if pinned { writer.pin_version() } else { writer })
        }
        #[cfg(feature = "tiff")]
        Format::Tiff => Box::new(crate::tiff::TIFFDatasetWriter::new_with_output(output)?),
        #[cfg(feature = "jpeg2000")]
        Format::Jpeg2000 => Box::new(crate::j2k::J2KDatasetWriter::new_with_output(output)?),
        #[cfg(feature = "jpeg")]
        Format::Jpeg => Box::new(crate::jpeg::JPEGDatasetWriter::new_with_output(output)?),
        #[cfg(feature = "png")]
        Format::Png => Box::new(crate::png::PNGDatasetWriter::new_with_output(output)?),
        #[cfg(feature = "dted")]
        Format::Dted => Box::new(crate::dted::DTEDDatasetWriter::new_with_output(output)?),
        #[allow(unreachable_patterns)]
        other => {
            other.ensure_supported()?;
            unreachable!("{other} is supported but has no writer")
        }
    })
}
