//! Opening and creating datasets: [`open`], [`create`], [`OpenOptions`],
//! [`CreateOptions`].
//!
//! Reading and writing are separate entry points with separate return types. A
//! free function covers the one-file case; an options builder covers an
//! explicit format, several files (an R-set pyramid), and file roles.
//!
//! **Read format detection** is explicit format, then magic bytes, then the
//! file name's extension. **File roles** are given per file or inferred from its
//! name — a name ending in an R-set suffix `.rN` is `overview:N`, anything else
//! `data` — and route each file: the `data` file is the base dataset, each
//! `overview:N` file supplies pyramid level N.

mod dispatch;
mod routing;

use std::fmt;
use std::sync::Arc;

use crate::composite::{CompositeDatasetReader, CompositeDatasetWriter};
use crate::error::{CodecError, Result};
use crate::format::Format;
use crate::owned_buffer::OwnedBuffer;
use crate::reader::DatasetReader;
use crate::role::Role;
use crate::sink::{open_sink, ByteSink};
use crate::source::ByteSource;
use crate::traits::{DatasetReaderImpl, DatasetWriterImpl, ImageAssetProvider};
use crate::types::AssetType;
use crate::writer::DatasetWriter;

use dispatch::{reader_for, writer_for};
use routing::{route, FileRoles};

/// Opens one file for reading, detecting its format.
///
/// The format is detected from the file's magic bytes, falling back to the
/// extension of its name (a path, or a [`ByteSource::named`] name). Use
/// [`OpenOptions`] to give the format, open an R-set pyramid, or set roles.
///
/// ```ignore
/// let reader = osml_imagery_io::open("image.ntf")?;
/// let keys = reader.get_asset_keys(None, None);
/// ```
///
/// # Errors
///
/// `Io` / `Transport` if the source cannot be read, `InvalidData` if no format
/// can be determined or the file does not parse, `Unsupported` if the
/// format's feature is compiled out.
pub fn open(source: impl Into<ByteSource>) -> Result<DatasetReader> {
    OpenOptions::new().source(source).open()
}

/// Creates a dataset in `format`, written to one file.
///
/// The sink is opened (a path is created or truncated) before this returns.
/// Use [`CreateOptions`] for an R-set pyramid, roles, or strict encoding.
///
/// ```ignore
/// use osml_imagery_io::{create, ByteSink, Format};
///
/// let writer = create(ByteSink::memory(), Format::Tiff)?;
/// ```
///
/// # Errors
///
/// `Io` if the sink cannot be opened, `Unsupported` if the format's feature
/// is compiled out.
pub fn create(sink: impl Into<ByteSink>, format: Format) -> Result<DatasetWriter> {
    CreateOptions::new(format).sink(sink).create()
}

/// Options for opening a dataset: its format, and its files with their roles.
///
/// Consumed by [`open`](OpenOptions::open). Each
/// [`source`](OpenOptions::source) call adds one file; several files form an
/// R-set pyramid, assembled into one dataset whose overview files appear as
/// `image:0:overview:N` assets.
///
/// ```ignore
/// use osml_imagery_io::{ByteSource, Format, OpenOptions, Role};
///
/// // Roles inferred from the names: image.ntf is data, image.ntf.r1 overview:1.
/// let pyramid = OpenOptions::new()
///     .source("image.ntf")
///     .source("image.ntf.r1")
///     .open()?;
///
/// // Nameless sources need explicit roles.
/// let pyramid = OpenOptions::new()
///     .format(Format::Nitf)
///     .source_with_roles(ByteSource::bytes(base), [Role::DATA])
///     .source_with_roles(ByteSource::bytes(level1), [Role::overview(1)])
///     .open()?;
/// ```
#[derive(Default)]
pub struct OpenOptions {
    format: Option<Format>,
    sources: Vec<(ByteSource, Option<Vec<Role>>)>,
}

impl OpenOptions {
    /// No format and no sources.
    pub fn new() -> Self {
        Self::default()
    }

    /// Read every file as `f` instead of detecting each file's format.
    pub fn format(mut self, f: Format) -> Self {
        self.format = Some(f);
        self
    }

    /// Adds a file whose roles are inferred from its name: `[overview:N]` for a
    /// name ending in `.rN` (N >= 1), `[data]` otherwise. A nameless source
    /// ([`ByteSource::bytes`], [`ByteSource::ranged`]) is `[data]` when it is
    /// the only file and otherwise needs
    /// [`source_with_roles`](OpenOptions::source_with_roles).
    pub fn source(mut self, s: impl Into<ByteSource>) -> Self {
        self.sources.push((s.into(), None));
        self
    }

    /// Adds a file with explicit roles. `data` marks the base file (at most
    /// one; without one, the first file is the base); `overview:N` marks R-set
    /// pyramid level N (one file per level). Any other role is accepted and
    /// routes nothing.
    pub fn source_with_roles<R: Into<Role>>(
        mut self,
        s: impl Into<ByteSource>,
        roles: impl IntoIterator<Item = R>,
    ) -> Self {
        let roles = roles.into_iter().map(Into::into).collect();
        self.sources.push((s.into(), Some(roles)));
        self
    }

    /// Opens the dataset.
    ///
    /// One file opens as that file's reader. Several files open as one
    /// dataset: the base file's assets, plus each overview file's first image
    /// as asset `image:0:overview:N` with role `overview`. Files whose roles
    /// route nothing are not opened.
    ///
    /// # Errors
    ///
    /// As [`open`]; also `InvalidInput` for no source, a malformed
    /// `overview:` role, two `data` files, two files at one overview level,
    /// or a second nameless file without roles, and `InvalidData` for an
    /// overview file without an image.
    pub fn open(self) -> Result<DatasetReader> {
        let Self { format, sources } = self;
        if sources.is_empty() {
            return Err(CodecError::InvalidInput(
                "no source to open; add one with OpenOptions::source".to_string(),
            )
            .into());
        }

        let count = sources.len();
        let mut files = Vec::with_capacity(count);
        let mut slots = Vec::with_capacity(count);
        for (idx, (source, roles)) in sources.into_iter().enumerate() {
            files.push(FileRoles::new(roles, source.name(), idx, count)?);
            slots.push(Slot::Pending(source));
        }
        let routes = route(&files)?;

        if count == 1 {
            let (format, buffer) = slots[0].resolve(format)?;
            return Ok(DatasetReader::from_impl(reader_for(format, buffer)?));
        }

        let (base_format, base_buffer) = slots[routes.base].resolve(format)?;
        let base = reader_for(base_format, base_buffer)?;
        let mut overviews = Vec::with_capacity(routes.overviews.len());
        for &(level, idx) in &routes.overviews {
            let (overview_format, buffer) = slots[idx].resolve(format)?;
            let reader = reader_for(overview_format, buffer)?;
            let image = primary_image(reader.as_ref()).ok_or_else(|| {
                CodecError::InvalidFormat(format!(
                    "R-set file {} does not contain an image asset",
                    files[idx].describe(idx)
                ))
            })?;
            overviews.push((level, image));
        }
        Ok(DatasetReader::from_impl(Box::new(
            CompositeDatasetReader::new(base, overviews),
        )))
    }
}

impl fmt::Debug for OpenOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenOptions")
            .field("format", &self.format)
            .field("sources", &self.sources)
            .finish()
    }
}

/// A source not yet read, or the buffer it resolved to — so a file routed
/// twice (base and overview) is read once.
enum Slot {
    Pending(ByteSource),
    Resolved(Format, OwnedBuffer),
    Taken,
}

impl Slot {
    fn resolve(&mut self, explicit: Option<Format>) -> Result<(Format, OwnedBuffer), CodecError> {
        if let Slot::Pending(_) = self {
            let Slot::Pending(source) = std::mem::replace(self, Slot::Taken) else {
                unreachable!()
            };
            let (format, buffer) = source.resolve(explicit)?;
            *self = Slot::Resolved(format, buffer);
        }
        match self {
            Slot::Resolved(format, buffer) => Ok((*format, buffer.clone())),
            _ => unreachable!("a failed source is never resolved again"),
        }
    }
}

/// The first image asset of `reader`.
fn primary_image(reader: &dyn DatasetReaderImpl) -> Option<Arc<dyn ImageAssetProvider>> {
    let keys = reader.get_asset_keys(Some(AssetType::Image), None);
    let asset = reader.get_asset(keys.first()?).ok()?;
    asset.as_image().cloned()
}

/// Options for creating a dataset: its format, its files with their roles,
/// and encoding strictness.
///
/// Consumed by [`create`](CreateOptions::create). Each
/// [`sink`](CreateOptions::sink) call adds one file; several files form an
/// R-set pyramid, and assets keyed `image:0:overview:N` are written to the
/// `overview:N` file.
///
/// ```ignore
/// use osml_imagery_io::{CreateOptions, Format};
///
/// let mut writer = CreateOptions::new(Format::Nitf)
///     .sink("out.ntf")
///     .sink("out.ntf.r1")
///     .create()?;
/// ```
pub struct CreateOptions {
    format: Format,
    sinks: Vec<(ByteSink, Option<Vec<Role>>)>,
    strict_encoding: bool,
}

impl CreateOptions {
    /// Writes `format`, with no sinks and permissive encoding.
    pub fn new(format: Format) -> Self {
        Self {
            format,
            sinks: Vec::new(),
            strict_encoding: false,
        }
    }

    /// Adds a file whose roles are inferred from its name, as
    /// [`OpenOptions::source`] does. A nameless sink ([`ByteSink::memory`],
    /// [`ByteSink::writer`]) is `[data]` when it is the only file and otherwise
    /// needs [`sink_with_roles`](CreateOptions::sink_with_roles).
    pub fn sink(mut self, s: impl Into<ByteSink>) -> Self {
        self.sinks.push((s.into(), None));
        self
    }

    /// Adds a file with explicit roles, with the rules of
    /// [`OpenOptions::source_with_roles`].
    pub fn sink_with_roles<R: Into<Role>>(
        mut self,
        s: impl Into<ByteSink>,
        roles: impl IntoIterator<Item = R>,
    ) -> Self {
        let roles = roles.into_iter().map(Into::into).collect();
        self.sinks.push((s.into(), Some(roles)));
        self
    }

    /// Strict (`true`) or permissive (`false`, the default) validation of
    /// numeric metadata field encodings; see
    /// [`DatasetWriter::set_strict_encoding`].
    pub fn strict_encoding(mut self, strict: bool) -> Self {
        self.strict_encoding = strict;
        self
    }

    /// Opens every routed sink, in the order added, and creates the dataset.
    ///
    /// [`DatasetWriter::close`] commits the sinks in that order and returns one
    /// output each. Sinks whose roles route nothing are not opened and produce
    /// no output.
    ///
    /// # Errors
    ///
    /// As [`create`]; also `InvalidInput` for no sink, a malformed `overview:`
    /// role, two `data` files, two files at one overview level, one file in two
    /// roles, or a second nameless file without roles.
    pub fn create(self) -> Result<DatasetWriter> {
        let Self {
            format,
            sinks,
            strict_encoding,
        } = self;
        format.ensure_supported()?;
        if sinks.is_empty() {
            return Err(CodecError::InvalidInput(
                "no sink to create; add one with CreateOptions::sink".to_string(),
            )
            .into());
        }

        let count = sinks.len();
        let files = sinks
            .iter()
            .enumerate()
            .map(|(idx, (sink, roles))| FileRoles::new(roles.clone(), sink.name(), idx, count))
            .collect::<Result<Vec<_>, _>>()?;
        let routes = route(&files)?;
        routes.ensure_distinct()?;
        let routed = routes.routed();

        let mut writers: Vec<Option<Box<dyn DatasetWriterImpl>>> = Vec::with_capacity(count);
        let mut commits = Vec::with_capacity(routed.len());
        for (idx, (sink, _)) in sinks.into_iter().enumerate() {
            if !routed.contains(&idx) {
                writers.push(None);
                continue;
            }
            let (output, commit) = open_sink(sink).map_err(CodecError::Io)?;
            commits.push(commit);
            let mut writer = writer_for(format, output)?;
            if strict_encoding {
                writer.set_strict_encoding(true);
            }
            writers.push(Some(writer));
        }

        let mut take = |idx: usize| writers[idx].take().expect("each file is routed once");
        let base = take(routes.base);
        let overviews: Vec<_> = routes
            .overviews
            .iter()
            .map(|&(level, idx)| (level, take(idx)))
            .collect();
        // A lone file keeps its format writer, which may hold overviews
        // natively (TIFF writes them as further IFDs).
        let inner: Box<dyn DatasetWriterImpl> = if overviews.is_empty() {
            base
        } else {
            Box::new(CompositeDatasetWriter::new(base, overviews))
        };
        Ok(DatasetWriter::with_sinks(inner, commits))
    }
}

impl fmt::Debug for CreateOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateOptions")
            .field("format", &self.format)
            .field("sinks", &self.sinks)
            .field("strict_encoding", &self.strict_encoding)
            .finish()
    }
}

// Exercises every format, so it needs them all compiled in.
#[cfg(all(
    test,
    feature = "tiff",
    feature = "jpeg2000",
    feature = "png",
    feature = "dted",
    feature = "nitf"
))]
mod tests;

#[cfg(test)]
mod feature_gate_tests;
