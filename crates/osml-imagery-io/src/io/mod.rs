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
#[cfg(feature = "nitf")]
use crate::parser::StructureRegistry;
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
/// ```
/// # #[cfg(feature = "nitf")] {
/// # let config = osml_imagery_io::MemoryImageConfig::new(64, 64).with_block_size(32, 32);
/// # let image = osml_imagery_io::BufferedImageAssetProvider::new("image:0", config);
/// # for (r, c) in (0..2u32).flat_map(|r| (0..2u32).map(move |c| (r, c))) {
/// #     let block = osml_imagery_io::DlTensor::from_vec([1, 32, 32], vec![(r * 2 + c) as u8; 1024])?;
/// #     image.set_block(r, c, block)?;
/// # }
/// # let mut w = osml_imagery_io::create(osml_imagery_io::ByteSink::memory(), osml_imagery_io::Format::Nitf)?;
/// # w.add_asset("image:0", image.into(), "", "", [osml_imagery_io::Role::DATA])?;
/// # let Some(osml_imagery_io::SinkOutput::Memory(nitf)) = w.close()?.pop() else { unreachable!() };
/// use osml_imagery_io::{open, AssetType, ByteSource};
///
/// // `open("image.ntf")` reads a local file; here the file is in memory.
/// let reader = open(ByteSource::bytes(nitf))?;
/// let keys = reader.get_asset_keys(Some(AssetType::Image), None);
/// assert_eq!(keys, ["image:0"]);
/// # }
/// # Ok::<(), osml_imagery_io::Error>(())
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
/// ```
/// # #[cfg(feature = "nitf")] {
/// use osml_imagery_io::{create, open, BufferedImageAssetProvider, ByteSink, ByteSource};
/// use osml_imagery_io::{DlTensor, Format, MemoryImageConfig, Role, SinkOutput};
///
/// let image = BufferedImageAssetProvider::new("image:0", MemoryImageConfig::new(64, 64));
/// image.set_block(0, 0, DlTensor::from_vec([1, 64, 64], vec![7u8; 64 * 64])?)?;
///
/// // `create("out.ntf", …)` writes a local file; here the file goes to memory.
/// let mut writer = create(ByteSink::memory(), Format::Nitf)?;
/// writer.add_asset("image:0", image.into(), "Image", "", [Role::DATA])?;
/// let Some(SinkOutput::Memory(bytes)) = writer.close()?.pop() else { unreachable!() };
/// assert_eq!(Format::sniff(&bytes), Some(Format::Nitf));
/// assert!(open(ByteSource::bytes(bytes))?.has_asset("image:0"));
/// # }
/// # Ok::<(), osml_imagery_io::Error>(())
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
/// ```
/// # #[cfg(feature = "nitf")] {
/// # let config = osml_imagery_io::MemoryImageConfig::new(64, 64).with_block_size(32, 32);
/// # let image = osml_imagery_io::BufferedImageAssetProvider::new("image:0", config);
/// # for (r, c) in (0..2u32).flat_map(|r| (0..2u32).map(move |c| (r, c))) {
/// #     let block = osml_imagery_io::DlTensor::from_vec([1, 32, 32], vec![(r * 2 + c) as u8; 1024])?;
/// #     image.set_block(r, c, block)?;
/// # }
/// # let mut w = osml_imagery_io::create(osml_imagery_io::ByteSink::memory(), osml_imagery_io::Format::Nitf)?;
/// # w.add_asset("image:0", image.into(), "", "", [osml_imagery_io::Role::DATA])?;
/// # let Some(osml_imagery_io::SinkOutput::Memory(base)) = w.close()?.pop() else { unreachable!() };
/// # let config = osml_imagery_io::MemoryImageConfig::new(32, 32).with_block_size(32, 32);
/// # let image = osml_imagery_io::BufferedImageAssetProvider::new("image:0", config);
/// # for (r, c) in (0..1u32).flat_map(|r| (0..1u32).map(move |c| (r, c))) {
/// #     let block = osml_imagery_io::DlTensor::from_vec([1, 32, 32], vec![(r * 1 + c) as u8; 1024])?;
/// #     image.set_block(r, c, block)?;
/// # }
/// # let mut w = osml_imagery_io::create(osml_imagery_io::ByteSink::memory(), osml_imagery_io::Format::Nitf)?;
/// # w.add_asset("image:0", image.into(), "", "", [osml_imagery_io::Role::DATA])?;
/// # let Some(osml_imagery_io::SinkOutput::Memory(level1)) = w.close()?.pop() else { unreachable!() };
/// use osml_imagery_io::{AssetType, ByteSource, Format, OpenOptions, Role};
///
/// // Roles inferred from the names: image.ntf is data, image.ntf.r1 overview:1.
/// // `.source("image.ntf")` names a local file the same way.
/// let pyramid = OpenOptions::new()
///     .source(ByteSource::bytes(base.clone()).named("image.ntf"))
///     .source(ByteSource::bytes(level1.clone()).named("image.ntf.r1"))
///     .open()?;
/// assert_eq!(
///     pyramid.get_asset_keys(Some(AssetType::Image), None),
///     ["image:0", "image:0:overview:1"]
/// );
///
/// // Nameless sources need explicit roles.
/// let pyramid = OpenOptions::new()
///     .format(Format::Nitf)
///     .source_with_roles(ByteSource::bytes(base), [Role::DATA])
///     .source_with_roles(ByteSource::bytes(level1), [Role::overview(1)])
///     .open()?;
/// let overview = pyramid.get_asset("image:0:overview:1")?.into_image()?;
/// assert_eq!(overview.num_rows(), 32);
/// # }
/// # Ok::<(), osml_imagery_io::Error>(())
/// ```
#[derive(Default)]
pub struct OpenOptions {
    format: Option<Format>,
    sources: Vec<(ByteSource, Option<Vec<Role>>)>,
    structures: Structures,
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

    /// Resolve NITF/NSIF header, TRE, and DES definitions through `registry`,
    /// whose search paths and registered definitions take priority over the
    /// built-ins. Without this, only the built-in definitions are used.
    ///
    /// One registry may be shared by many opens; it caches each definition it
    /// parses, so sharing it also saves re-parsing.
    ///
    /// ```
    /// # let config = osml_imagery_io::MemoryImageConfig::new(64, 64).with_block_size(32, 32);
    /// # let image = osml_imagery_io::BufferedImageAssetProvider::new("image:0", config);
    /// # for (r, c) in (0..2u32).flat_map(|r| (0..2u32).map(move |c| (r, c))) {
    /// #     let block = osml_imagery_io::DlTensor::from_vec([1, 32, 32], vec![(r * 2 + c) as u8; 1024])?;
    /// #     image.set_block(r, c, block)?;
    /// # }
    /// # let mut w = osml_imagery_io::create(osml_imagery_io::ByteSink::memory(), osml_imagery_io::Format::Nitf)?;
    /// # w.add_asset("image:0", image.into(), "", "", [osml_imagery_io::Role::DATA])?;
    /// # let Some(osml_imagery_io::SinkOutput::Memory(nitf)) = w.close()?.pop() else { unreachable!() };
    /// use std::sync::Arc;
    /// use osml_imagery_io::{structures::StructureRegistry, ByteSource, OpenOptions};
    ///
    /// // A directory of `.ksy` files; one that does not exist contributes nothing.
    /// let mut registry = StructureRegistry::new();
    /// registry.add_search_path("/path/to/my/structures");
    /// let reader = OpenOptions::new()
    ///     .structures(Arc::new(registry))
    ///     .source(ByteSource::bytes(nitf))
    ///     .open()?;
    /// assert!(reader.has_asset("image:0"));
    /// # Ok::<(), osml_imagery_io::Error>(())
    /// ```
    #[cfg(feature = "nitf")]
    #[cfg_attr(docsrs, doc(cfg(feature = "nitf")))]
    pub fn structures(mut self, registry: Arc<StructureRegistry>) -> Self {
        self.structures = Structures(Some(registry));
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
        let Self {
            format,
            sources,
            structures,
        } = self;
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
            return Ok(DatasetReader::from_impl(reader_for(
                format,
                buffer,
                &structures,
            )?));
        }

        let (base_format, base_buffer) = slots[routes.base].resolve(format)?;
        let base = reader_for(base_format, base_buffer, &structures)?;
        let mut overviews = Vec::with_capacity(routes.overviews.len());
        for &(level, idx) in &routes.overviews {
            let (overview_format, buffer) = slots[idx].resolve(format)?;
            let reader = reader_for(overview_format, buffer, &structures)?;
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
            .field("structures", &self.structures.is_set())
            .finish()
    }
}

/// The caller's structure registry for NITF/NSIF, if any. Empty when the
/// `nitf` feature is off, so the dispatch signatures do not depend on it.
#[derive(Default)]
pub(crate) struct Structures(#[cfg(feature = "nitf")] Option<Arc<StructureRegistry>>);

impl Structures {
    fn is_set(&self) -> bool {
        #[cfg(feature = "nitf")]
        return self.0.is_some();
        #[cfg(not(feature = "nitf"))]
        false
    }

    /// The caller's registry, or a fresh one with the built-in definitions.
    #[cfg(feature = "nitf")]
    pub(crate) fn registry(&self) -> Arc<StructureRegistry> {
        self.0
            .clone()
            .unwrap_or_else(|| Arc::new(StructureRegistry::new()))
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
/// ```
/// # #[cfg(feature = "nitf")] {
/// use osml_imagery_io::{BufferedImageAssetProvider, ByteSink, CreateOptions, DlTensor};
/// use osml_imagery_io::{Format, MemoryImageConfig, Role, SinkOutput};
///
/// let image = |key: &str, size: u32| -> osml_imagery_io::Result<BufferedImageAssetProvider> {
///     let image = BufferedImageAssetProvider::new(key, MemoryImageConfig::new(size, size));
///     let n = (size * size) as usize;
///     image.set_block(0, 0, DlTensor::from_vec([1, size as usize, size as usize], vec![0u8; n])?)?;
///     Ok(image)
/// };
///
/// // An R-set pyramid: a base file and one overview file. With paths,
/// // `.sink("out.ntf").sink("out.ntf.r1")` infers the same roles from the names.
/// let mut writer = CreateOptions::new(Format::Nitf)
///     .sink_with_roles(ByteSink::memory(), [Role::DATA])
///     .sink_with_roles(ByteSink::memory(), [Role::overview(1)])
///     .create()?;
/// writer.add_asset("image:0", image("image:0", 64)?.into(), "", "", [Role::DATA])?;
/// writer.add_asset(
///     "image:0:overview:1",
///     image("image:0:overview:1", 32)?.into(),
///     "",
///     "",
///     [Role::OVERVIEW],
/// )?;
/// let outputs = writer.close()?;
/// assert_eq!(outputs.len(), 2);
/// assert!(matches!(outputs[1], SinkOutput::Memory(_)));
/// # }
/// # Ok::<(), osml_imagery_io::Error>(())
/// ```
pub struct CreateOptions {
    format: Format,
    sinks: Vec<(ByteSink, Option<Vec<Role>>)>,
    strict_encoding: bool,
    structures: Structures,
}

impl CreateOptions {
    /// Writes `format`, with no sinks and permissive encoding.
    pub fn new(format: Format) -> Self {
        Self {
            format,
            sinks: Vec::new(),
            strict_encoding: false,
            structures: Structures::default(),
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

    /// Encode NITF/NSIF headers, TREs, and DESs with the definitions `registry`
    /// resolves, as [`OpenOptions::structures`] does for reading. Without
    /// this, only the built-in definitions are used.
    #[cfg(feature = "nitf")]
    #[cfg_attr(docsrs, doc(cfg(feature = "nitf")))]
    pub fn structures(mut self, registry: Arc<StructureRegistry>) -> Self {
        self.structures = Structures(Some(registry));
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
            structures,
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
            let mut writer = writer_for(format, output, &structures)?;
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
            .field("structures", &self.structures.is_set())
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
