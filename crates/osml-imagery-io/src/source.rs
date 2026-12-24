//! [`ByteSource`] — the bytes of one file, as handed to the readers.
//!
//! A read source is one of three things, mirroring the three backings every
//! reader is built from: a memory-mapped local file, in-memory bytes, or a
//! caller-supplied [`RangeReader`]. The representation is private so new source
//! kinds can be added without a breaking change, and
//! [`OwnedBuffer`](crate::OwnedBuffer) stays an internal mechanism.

use std::fmt;
use std::fs::File;
use std::ops::Range;
use std::path::{Path, PathBuf};

use bytes::Bytes;
use memmap2::Mmap;

use crate::error::CodecError;
use crate::format::{Format, SNIFF_LEN};
use crate::owned_buffer::OwnedBuffer;
use crate::remote::{HeaderAwarePolicy, RangeFetcher, RangeReader, DEFAULT_HEADER_LEN};

/// The bytes of one file to read: a local path, in-memory bytes, or a
/// caller-supplied [`RangeReader`].
///
/// Construct with [`ByteSource::path`], [`ByteSource::bytes`], or
/// [`ByteSource::ranged`], or convert from a path (`&str`, `String`, `&Path`,
/// `PathBuf`) or bytes (`Vec<u8>`, [`Bytes`]).
///
/// A ranged source is read on demand: bytes are fetched as the reader needs
/// them, with a format-tuned eager prefetch of the file's header region, and
/// cached for the life of the source. The prefetch policy is internal.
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
/// use std::sync::Arc;
/// use osml_imagery_io::{open, ByteSource, Format};
///
/// let from_path = ByteSource::from("image.ntf"); // opened (memory-mapped) by `open`
/// assert_eq!(from_path.name().as_deref(), Some("image.ntf"));
///
/// // In-memory bytes: `Vec<u8>` and `Bytes` convert without copying.
/// let reader = open(ByteSource::bytes(nitf.clone()))?;
/// assert!(reader.has_asset("image:0"));
///
/// // A `RangeReader` (see its docs for a full one) is read on demand. The name
/// // tunes the header prefetch and is the format-detection fallback.
/// # struct InMemory(bytes::Bytes);
/// # impl osml_imagery_io::RangeReader for InMemory {
/// #     fn len(&self) -> u64 { self.0.len() as u64 }
/// #     fn get_bytes(&self, r: std::ops::Range<u64>) -> osml_imagery_io::Result<bytes::Bytes> {
/// #         Ok(self.0.slice(r.start as usize..r.end as usize))
/// #     }
/// # }
/// let remote = ByteSource::ranged(Arc::new(InMemory(nitf))).named("s3://bucket/image.ntf");
/// let reader = open(remote)?;
/// assert!(reader.has_asset("image:0"));
/// # }
/// # Ok::<(), osml_imagery_io::Error>(())
/// ```
#[non_exhaustive]
pub struct ByteSource {
    kind: SourceKind,
    /// File name for a nameless source (see [`ByteSource::named`]).
    name: Option<String>,
}

enum SourceKind {
    Path(PathBuf),
    Bytes(Bytes),
    Ranged(Box<dyn RangeReader>),
}

impl ByteSource {
    /// A local file, memory-mapped when opened.
    pub fn path(p: impl AsRef<Path>) -> Self {
        Self::of(SourceKind::Path(p.as_ref().to_path_buf()))
    }

    /// In-memory bytes. `Vec<u8>`, [`Bytes`], and `&'static [u8]` convert
    /// without copying.
    pub fn bytes(b: impl Into<Bytes>) -> Self {
        Self::of(SourceKind::Bytes(b.into()))
    }

    /// A caller-supplied transport, read on demand.
    pub fn ranged(r: impl RangeReader + 'static) -> Self {
        Self::of(SourceKind::Ranged(Box::new(r)))
    }

    /// Gives the source a file name, such as the object-store key or URL a
    /// [`ranged`](ByteSource::ranged) reader fetches from.
    ///
    /// The name is used as a path's would be: its extension is the
    /// format-detection fallback when the header is not recognized, and an
    /// R-set suffix (`image.ntf.r2`) infers the file's role in a multi-file
    /// dataset (see [`OpenOptions`](crate::OpenOptions)). It also lets a
    /// ranged source tune its header prefetch to the format before the first
    /// request. A [`path`](ByteSource::path) source is already named; naming it
    /// overrides the path for these purposes only.
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    fn of(kind: SourceKind) -> Self {
        Self { kind, name: None }
    }

    /// The name used for detection and role inference: the explicit
    /// [`named`](ByteSource::named) name, else a path source's path.
    pub fn name(&self) -> Option<String> {
        match (&self.name, &self.kind) {
            (Some(n), _) => Some(n.clone()),
            (None, SourceKind::Path(p)) => Some(p.to_string_lossy().into_owned()),
            (None, _) => None,
        }
    }

    /// Resolve the source into the buffer a reader is built from, and the
    /// format to read it as.
    ///
    /// An `explicit` format is used as given. Otherwise the format is detected:
    /// magic bytes ([`Format::sniff`]) first, then the name's extension
    /// ([`Format::from_path`]). Sniffing reads the first
    /// [`SNIFF_LEN`](crate::format::SNIFF_LEN) bytes, which a ranged source
    /// fetches as part of its header prefetch, so detection costs no extra
    /// request. A ranged source tunes that prefetch to the extension's format
    /// when it has one, and otherwise uses the largest hint (64 KiB).
    ///
    /// # Errors
    ///
    /// `Unsupported` if the format's feature is compiled out (checked before
    /// any byte is read when the format is explicit), `InvalidFormat` if no
    /// format can be determined, plus the source's own I/O errors.
    pub(crate) fn resolve(
        self,
        explicit: Option<Format>,
    ) -> Result<(Format, OwnedBuffer), CodecError> {
        if let Some(format) = explicit {
            format.ensure_supported()?;
            return Ok((format, self.into_buffer(format)?));
        }

        let name = self.name();
        let by_name = name.as_deref().and_then(Format::from_path);
        let buffer = match self.kind {
            SourceKind::Ranged(reader) => {
                // The name's format, when known, sets the prefetch exactly as an
                // explicit format would; otherwise prefetch the largest header.
                match by_name {
                    Some(f) => Self::of(SourceKind::Ranged(reader)).into_buffer(f)?,
                    None => OwnedBuffer::from_remote(RangeFetcher::with_policy(
                        reader,
                        Box::new(HeaderAwarePolicy::new(DEFAULT_HEADER_LEN)),
                    )),
                }
            }
            kind => Self::of(kind).into_buffer(Format::Tiff)?,
        };

        let head = buffer.read_range(0, buffer.len().min(SNIFF_LEN))?;
        let format = Format::sniff(&head).or(by_name).ok_or_else(|| {
            CodecError::InvalidFormat(match &name {
                Some(n) => format!(
                    "cannot determine the format of '{n}': the file header and \
                     extension are not recognized"
                ),
                None => "cannot determine the format: the file header is not \
                         recognized; give the format explicitly"
                    .to_string(),
            })
        })?;
        format.ensure_supported()?;
        Ok((format, buffer))
    }

    /// Resolve the source into the buffer a `format` reader is built from.
    ///
    /// - A path is memory-mapped.
    /// - Bytes are wrapped without copying.
    /// - A ranged source becomes a `Remote` buffer over a [`RangeFetcher`] with
    ///   the format's eager header hint ([`remote_header_hint`]). Formats with no
    ///   hint (PNG, JPEG) need every byte to decode anything, so the whole source
    ///   is fetched in one request instead.
    pub(crate) fn into_buffer(self, format: Format) -> Result<OwnedBuffer, CodecError> {
        match self.kind {
            SourceKind::Path(path) => {
                let file = File::open(&path)?;
                // SAFETY: the file must not be modified while mapped — the same
                // assumption made by any memory-mapped reader.
                let mmap = unsafe { Mmap::map(&file)? };
                Ok(OwnedBuffer::from_mmap(mmap))
            }
            SourceKind::Bytes(bytes) => Ok(OwnedBuffer::from_bytes(bytes)),
            SourceKind::Ranged(reader) => match remote_header_hint(format) {
                Some(hint) => Ok(OwnedBuffer::from_remote(RangeFetcher::with_policy(
                    reader,
                    Box::new(HeaderAwarePolicy::new(hint)),
                ))),
                None => fetch_whole(reader.as_ref()),
            },
        }
    }
}

/// The eager header-region prefetch, in bytes, for reading `format` through a
/// ranged source; `None` for formats read whole.
///
/// Header and offset tables cluster at the front of TIFF, JPEG 2000, and NITF,
/// so a 64 KiB prefetch coalesces the bootstrap reads into one request; DTED's
/// headers are 3,428 bytes, so 4 KiB covers them. Under-sizing self-heals with
/// an extra fetch — the prefetch is an optimization, not a correctness
/// requirement.
///
/// PNG and standalone JPEG are monolithic: any decode needs the entire
/// codestream, so range reads would only split one mandatory whole-file read
/// into several requests.
pub(crate) fn remote_header_hint(format: Format) -> Option<u64> {
    match format {
        Format::Tiff
        | Format::Jpeg2000
        | Format::Nitf
        | Format::Nsif
        | Format::Nsif10
        | Format::Nsif11 => Some(64 * 1024),
        Format::Dted => Some(4 * 1024),
        Format::Png | Format::Jpeg => None,
    }
}

/// Fetch the whole source in one request.
fn fetch_whole(reader: &dyn RangeReader) -> Result<OwnedBuffer, CodecError> {
    let len = reader.len();
    let range: Range<u64> = 0..len;
    let bytes = if len == 0 {
        Bytes::new()
    } else {
        reader.get_bytes(range)?
    };
    if bytes.len() as u64 != len {
        return Err(CodecError::Transport(
            format!(
                "RangeReader returned {} bytes for range 0..{len}, expected {len}",
                bytes.len()
            )
            .into(),
        ));
    }
    Ok(OwnedBuffer::from_bytes(bytes))
}

impl fmt::Debug for ByteSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            SourceKind::Path(p) => f.debug_tuple("ByteSource::Path").field(p).finish(),
            SourceKind::Bytes(b) => f
                .debug_struct("ByteSource::Bytes")
                .field("len", &b.len())
                .finish(),
            SourceKind::Ranged(r) => f
                .debug_struct("ByteSource::Ranged")
                .field("len", &r.len())
                .finish(),
        }
    }
}

impl From<&str> for ByteSource {
    fn from(p: &str) -> Self {
        Self::path(p)
    }
}

impl From<String> for ByteSource {
    fn from(p: String) -> Self {
        Self::of(SourceKind::Path(PathBuf::from(p)))
    }
}

impl From<&Path> for ByteSource {
    fn from(p: &Path) -> Self {
        Self::path(p)
    }
}

impl From<PathBuf> for ByteSource {
    fn from(p: PathBuf) -> Self {
        Self::of(SourceKind::Path(p))
    }
}

impl From<Vec<u8>> for ByteSource {
    fn from(b: Vec<u8>) -> Self {
        Self::bytes(b)
    }
}

impl From<Bytes> for ByteSource {
    fn from(b: Bytes) -> Self {
        Self::bytes(b)
    }
}

const _: () = {
    #[allow(dead_code)]
    fn assert_send<T: Send>() {}
    #[allow(dead_code)]
    fn check() {
        assert_send::<ByteSource>();
    }
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::FakeReader;
    use std::io::Write;

    type Log = std::sync::Arc<std::sync::Mutex<Vec<(u64, usize)>>>;
    type BatchLog = std::sync::Arc<std::sync::Mutex<Vec<Vec<(u64, usize)>>>>;

    /// Logs kept after the recording reader moves into the source.
    struct Probe {
        log: Log,
        many_log: BatchLog,
    }

    fn ranged_buffer(len: usize, format: Format) -> (OwnedBuffer, Probe) {
        let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        let reader = FakeReader::new(data);
        let probe = Probe {
            log: reader.log_handle(),
            many_log: reader.many_log_handle(),
        };
        let buffer = ByteSource::ranged(reader).into_buffer(format).unwrap();
        (buffer, probe)
    }

    fn calls(p: &Probe) -> Vec<(u64, usize)> {
        p.log.lock().unwrap().clone()
    }

    fn batches(p: &Probe) -> Vec<Vec<(u64, usize)>> {
        p.many_log.lock().unwrap().clone()
    }

    #[test]
    fn header_hints_match_the_bindings_policy() {
        for f in [Format::Tiff, Format::Jpeg2000, Format::Nitf, Format::Nsif] {
            assert_eq!(remote_header_hint(f), Some(64 * 1024), "{f:?}");
        }
        assert_eq!(remote_header_hint(Format::Dted), Some(4 * 1024));
        assert_eq!(remote_header_hint(Format::Png), None);
        assert_eq!(remote_header_hint(Format::Jpeg), None);
    }

    #[test]
    fn ranged_tiff_prefetches_64k_header_then_serves_from_cache() {
        let (buf, probe) = ranged_buffer(1 << 20, Format::Tiff);
        assert!(buf.resident_bytes().is_none(), "ranged source stays remote");
        assert_eq!(buf.len(), 1 << 20);

        // First header access pulls the whole 64 KiB header region in one fetch.
        buf.read_range(8, 16).unwrap();
        assert_eq!(calls(&probe), vec![(0, 64 * 1024)]);
        // Anything else in the header region is a cache hit.
        buf.read_range(30_000, 4_000).unwrap();
        assert_eq!(calls(&probe).len(), 1);

        // An access deep in the file fetches exactly that range, no header.
        buf.read_range(500_000, 100).unwrap();
        assert_eq!(calls(&probe), vec![(0, 64 * 1024), (500_000, 100)]);
    }

    #[test]
    fn ranged_dted_prefetches_4k_header() {
        let (buf, probe) = ranged_buffer(100_000, Format::Dted);
        buf.read_range(0, 80).unwrap();
        assert_eq!(calls(&probe), vec![(0, 4 * 1024)]);
    }

    #[test]
    fn ranged_nitf_and_j2k_use_the_64k_hint() {
        for f in [Format::Nitf, Format::Nsif, Format::Jpeg2000] {
            let (buf, probe) = ranged_buffer(200_000, f);
            buf.read_range(0, 10).unwrap();
            assert_eq!(calls(&probe), vec![(0, 64 * 1024)], "{f:?}");
        }
    }

    #[test]
    fn ranged_batch_coalesces_into_one_request() {
        let (buf, probe) = ranged_buffer(1 << 20, Format::Tiff);
        // Scattered pieces of one block, two of them adjacent, one overlapping
        // the header region: one batched request; the header-touching piece
        // and the adjacent pair coalesce.
        let parts = [(100, 50), (300_000, 100), (300_100, 100), (700_000, 10)];
        let got = buf.read_ranges(&parts).unwrap();
        assert_eq!(got.len(), 4);
        assert_eq!(
            batches(&probe),
            vec![vec![(0, 64 * 1024), (300_000, 200), (700_000, 10)]]
        );
        // Re-reading the same pieces fetches nothing.
        buf.read_ranges(&parts).unwrap();
        assert_eq!(batches(&probe).len(), 1);
    }

    #[test]
    fn ranged_png_and_jpeg_fetch_whole_source_once() {
        for f in [Format::Png, Format::Jpeg] {
            let (buf, probe) = ranged_buffer(10_000, f);
            assert_eq!(calls(&probe), vec![(0, 10_000)], "{f:?}");
            let resident = buf
                .resident_bytes()
                .expect("monolithic formats are resident");
            assert_eq!(resident.len(), 10_000);
            assert_eq!(resident[251], 0);
        }
    }

    #[test]
    fn ranged_empty_source_fetches_nothing() {
        let (buf, probe) = ranged_buffer(0, Format::Png);
        assert!(buf.is_empty());
        assert!(calls(&probe).is_empty());
    }

    #[test]
    fn bytes_source_is_zero_copy() {
        let data = Bytes::from(vec![5u8; 128]);
        let base = data.as_ptr();
        let buf = ByteSource::from(data).into_buffer(Format::Tiff).unwrap();
        assert_eq!(buf.as_bytes().as_ptr(), base);

        let v = vec![1u8, 2, 3];
        let vptr = v.as_ptr();
        let buf = ByteSource::from(v).into_buffer(Format::Png).unwrap();
        assert_eq!(buf.as_bytes().as_ptr(), vptr);
    }

    #[test]
    fn path_source_memory_maps_the_file() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"II*\0 path source").unwrap();
        file.flush().unwrap();
        let path = file.path().to_path_buf();
        for src in [
            ByteSource::from(path.to_str().unwrap()),
            ByteSource::from(path.to_str().unwrap().to_string()),
            ByteSource::from(path.as_path()),
            ByteSource::from(path.clone()),
        ] {
            let buf = src.into_buffer(Format::Tiff).unwrap();
            assert_eq!(buf.as_bytes(), b"II*\0 path source");
        }
    }

    #[test]
    fn missing_path_is_an_io_error() {
        let err = ByteSource::path("/nonexistent/osml/no-such-file.tif")
            .into_buffer(Format::Tiff)
            .unwrap_err();
        assert_eq!(crate::Error::from(err).kind(), crate::ErrorKind::Io);
    }

    #[test]
    fn short_whole_file_response_is_a_transport_error() {
        struct Short;
        impl RangeReader for Short {
            fn len(&self) -> u64 {
                10
            }
            fn get_bytes(&self, _r: Range<u64>) -> Result<Bytes, crate::Error> {
                Ok(Bytes::from_static(b"abc"))
            }
        }
        let err = ByteSource::ranged(Short)
            .into_buffer(Format::Png)
            .unwrap_err();
        assert!(matches!(err, CodecError::Transport(_)), "{err:?}");
    }

    #[test]
    fn debug_does_not_dump_contents() {
        assert_eq!(
            format!("{:?}", ByteSource::bytes(vec![0u8; 3])),
            "ByteSource::Bytes { len: 3 }"
        );
        assert!(format!("{:?}", ByteSource::from("a.tif")).contains("a.tif"));
    }
}
