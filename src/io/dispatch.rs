//! Format dispatch: the reader and writer implementation for each [`Format`].
//!
//! The one place that names the per-format reader and writer types. Callers
//! check [`Format::ensure_supported`] first, so a compiled-out format never
//! reaches the arms that return `Unsupported` here; those arms exist so the
//! match stays exhaustive under every feature combination.

use std::io::Write;
use std::sync::Arc;

use crate::error::CodecError;
use crate::format::Format;
use crate::owned_buffer::OwnedBuffer;
use crate::traits::{DatasetReaderImpl, DatasetWriterImpl};

/// The `format` reader over `buffer`. NITF and NSIF both open through the JBP
/// reader, which accepts either.
pub(crate) fn reader_for(
    format: Format,
    buffer: OwnedBuffer,
) -> Result<Box<dyn DatasetReaderImpl>, CodecError> {
    Ok(match format {
        Format::Nitf | Format::Nsif => Box::new(crate::jbp::JBPDatasetReader::from_buffer(buffer)?),
        #[cfg(feature = "libtiff")]
        Format::Tiff => Box::new(crate::tiff::TIFFDatasetReader::from_buffer(buffer)?),
        #[cfg(feature = "openjpeg")]
        Format::Jpeg2000 => Box::new(crate::j2k::J2KDatasetReader::from_buffer(buffer)?),
        #[cfg(feature = "libjpeg-turbo")]
        Format::Jpeg => Box::new(crate::jpeg::JPEGDatasetReader::from_buffer(buffer)?),
        Format::Png => Box::new(crate::png::PNGDatasetReader::from_buffer(buffer)?),
        Format::Dted => Box::new(crate::dted::DTEDDatasetReader::from_buffer(buffer)?),
        #[allow(unreachable_patterns)]
        other => {
            other.ensure_supported()?;
            unreachable!("{other} is supported but has no reader")
        }
    })
}

/// The `format` writer emitting through `output`.
pub(crate) fn writer_for(
    format: Format,
    output: Box<dyn Write + Send>,
) -> Result<Box<dyn DatasetWriterImpl>, CodecError> {
    use crate::jbp::{JBPDatasetWriter, NitfFormat};
    use crate::parser::StructureRegistry;

    Ok(match format {
        Format::Nitf | Format::Nsif => {
            let version = if format == Format::Nitf {
                NitfFormat::Nitf21
            } else {
                NitfFormat::Nsif10
            };
            Box::new(JBPDatasetWriter::new_with_output_and_registry(
                output,
                version,
                Arc::new(StructureRegistry::new()),
            )?)
        }
        #[cfg(feature = "libtiff")]
        Format::Tiff => Box::new(crate::tiff::TIFFDatasetWriter::new_with_output(output)?),
        #[cfg(feature = "openjpeg")]
        Format::Jpeg2000 => Box::new(crate::j2k::J2KDatasetWriter::new_with_output(output)?),
        #[cfg(feature = "libjpeg-turbo")]
        Format::Jpeg => Box::new(crate::jpeg::JPEGDatasetWriter::new_with_output(output)?),
        Format::Png => Box::new(crate::png::PNGDatasetWriter::new_with_output(output)?),
        Format::Dted => Box::new(crate::dted::DTEDDatasetWriter::new_with_output(output)?),
        #[allow(unreachable_patterns)]
        other => {
            other.ensure_supported()?;
            unreachable!("{other} is supported but has no writer")
        }
    })
}
