//! [`ByteSink`] — the bytes of one output file — and the [`StreamWriter`] commit
//! contract.
//!
//! A write sink is one of three things: a local file, an in-memory buffer whose
//! bytes are handed back when the dataset closes, or a caller-supplied
//! [`StreamWriter`] (an object-store upload, a socket, a Python file handle). The
//! representation is private so new sink kinds can be added without a breaking
//! change.
//!
//! # Contract
//!
//! A sink may receive any number of writes at any point between open and close;
//! exactly one of [`StreamWriter::finish`] or [`StreamWriter::abort`] ends it.
//! Both are the library's calls: closing a dataset successfully calls `finish` on
//! every sink and reports commit errors from `close`; any failure, and dropping
//! the dataset writer without closing it, calls `abort` instead, so a partial
//! object is never committed through a sink that can discard.
//!
//! Local paths keep their historical behavior: `File::create` truncates, and a
//! failure mid-write leaves a partial file.
//!
//! # Positioned writes (reserved)
//!
//! Formats with header fields known only after the body (NITF file and segment
//! lengths for compressed segments, the TIFF first-IFD offset, COG's
//! IFDs-before-data layout) need to patch earlier bytes. The primitive reserved
//! for that is a positioned write that leaves the append position alone,
//! mirroring [`RangeReader`](crate::RangeReader):
//!
//! ```text
//! pub trait RangeWriter: StreamWriter {
//!     fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<()>;
//! }
//! impl ByteSink { pub fn range_writer(w: impl RangeWriter + 'static) -> Self; }
//! ```
//!
//! It ships with the first incremental format writer; today every writer
//! assembles the whole file in memory and emits it at close.

use std::fmt;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bytes::Bytes;

/// A sequential output transport with an explicit commit/discard ending.
///
/// Implement this over a transport the library does not know about — an
/// object-store multipart upload, an HTTP body, a pipe. The library writes
/// through [`Write`] and then calls exactly one of [`finish`](Self::finish) or
/// [`abort`](Self::abort). Writes may arrive at any point between open and
/// close; implementations must not rely on a single write at close.
///
/// Both methods default to no-ops, so a plain [`Write`] that needs no commit step
/// implements the trait with an empty `impl` block.
///
/// An async transport bridges inside the implementation (for example, an
/// object_store `BufWriter`'s `shutdown()` and `abort()` map onto `finish` and
/// `abort`); the trait is synchronous, like [`RangeReader`](crate::RangeReader).
///
/// # Example
///
/// ```
/// # #[cfg(feature = "nitf")] {
/// use std::io::{self, Write};
/// use std::sync::{Arc, Mutex};
/// use osml_imagery_io::{create, BufferedImageAssetProvider, ByteSink, DlTensor, Format};
/// use osml_imagery_io::{MemoryImageConfig, Role, SinkOutput, StreamWriter};
///
/// /// Stages bytes, then publishes them to `store` only on `finish`, as an
/// /// object-store multipart upload completes or aborts.
/// struct Upload {
///     staged: Vec<u8>,
///     store: Arc<Mutex<Option<Vec<u8>>>>,
/// }
///
/// impl Write for Upload {
///     fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
///         self.staged.extend_from_slice(buf);
///         Ok(buf.len())
///     }
///     fn flush(&mut self) -> io::Result<()> {
///         Ok(())
///     }
/// }
///
/// impl StreamWriter for Upload {
///     fn finish(self: Box<Self>) -> io::Result<()> {
///         *self.store.lock().unwrap() = Some(self.staged);
///         Ok(())
///     }
///     // `abort` keeps its default: the staged bytes are dropped.
/// }
///
/// let image = || -> osml_imagery_io::Result<BufferedImageAssetProvider> {
///     let image = BufferedImageAssetProvider::new("image:0", MemoryImageConfig::new(16, 16));
///     image.set_block(0, 0, DlTensor::zeros([1, 16, 16], osml_imagery_io::PixelType::UInt8))?;
///     Ok(image)
/// };
///
/// // Closed: committed.
/// let store = Arc::new(Mutex::new(None));
/// let upload = Upload { staged: Vec::new(), store: store.clone() };
/// let mut writer = create(ByteSink::writer(upload).named("s3://bucket/a.ntf"), Format::Nitf)?;
/// writer.add_asset("image:0", image()?.into(), "", "", [Role::DATA])?;
/// assert_eq!(writer.close()?, [SinkOutput::Writer]);
/// assert!(store.lock().unwrap().as_ref().is_some_and(|b| b.starts_with(b"NITF")));
///
/// // Dropped without `close`: aborted, nothing published.
/// let store = Arc::new(Mutex::new(None));
/// let upload = Upload { staged: Vec::new(), store: store.clone() };
/// let mut writer = create(ByteSink::writer(upload), Format::Nitf)?;
/// writer.add_asset("image:0", image()?.into(), "", "", [Role::DATA])?;
/// drop(writer);
/// assert!(store.lock().unwrap().is_none());
/// # }
/// # Ok::<(), osml_imagery_io::Error>(())
/// ```
pub trait StreamWriter: Write + Send {
    /// Commit. Called exactly once, after the last write, when the dataset
    /// closed successfully. An error here is reported from the dataset's
    /// `close`.
    fn finish(self: Box<Self>) -> io::Result<()> {
        Ok(())
    }

    /// Discard. Called instead of [`finish`](Self::finish) when writing failed
    /// or the dataset writer was dropped without `close`. Object-store sinks
    /// abort the upload here.
    fn abort(self: Box<Self>) {}
}

/// Where the bytes of one output file go: a local path, memory, or a
/// caller-supplied [`StreamWriter`].
///
/// Construct with [`ByteSink::path`], [`ByteSink::memory`], or
/// [`ByteSink::writer`], or convert from a path (`&str`, `String`, `&Path`,
/// `PathBuf`).
///
/// ```
/// use osml_imagery_io::ByteSink;
///
/// // Nothing is created until a dataset is created on the sink.
/// let to_file = ByteSink::from("out.ntf");
/// assert_eq!(to_file.name().as_deref(), Some("out.ntf"));
///
/// // A nameless sink can be named, for role inference in a multi-file dataset.
/// let to_memory = ByteSink::memory().named("out.ntf.r1");
/// assert_eq!(to_memory.name().as_deref(), Some("out.ntf.r1"));
/// ```
///
/// [`create`](crate::create) has a complete write to memory, and
/// [`StreamWriter`] one through a caller-supplied transport.
#[non_exhaustive]
pub struct ByteSink {
    /// `None` once the sink is opened.
    kind: Option<SinkKind>,
    /// File name for a nameless sink (see [`ByteSink::named`]).
    name: Option<String>,
}

enum SinkKind {
    Path(PathBuf),
    Memory,
    Writer(Box<dyn StreamWriter>),
}

impl ByteSink {
    /// A local file, created (or truncated) when the dataset is created.
    pub fn path(p: impl AsRef<Path>) -> Self {
        Self::of(SinkKind::Path(p.as_ref().to_path_buf()))
    }

    /// An in-memory buffer; the file's bytes are returned from close as
    /// [`SinkOutput::Memory`]. The simplest route to an object store: close,
    /// then hand the bytes to the caller's own client.
    pub fn memory() -> Self {
        Self::of(SinkKind::Memory)
    }

    /// A caller-supplied transport.
    pub fn writer(w: impl StreamWriter + 'static) -> Self {
        Self::of(SinkKind::Writer(Box::new(w)))
    }

    /// Gives the sink a file name, such as the object-store key or URL a
    /// [`writer`](ByteSink::writer) uploads to. As with a path, an R-set
    /// suffix in the name (`image.ntf.r2`) infers the file's role in a
    /// multi-file dataset (see [`CreateOptions`](crate::CreateOptions)). A
    /// [`path`](ByteSink::path) sink is already named; naming it overrides the
    /// path for role inference only.
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    fn of(kind: SinkKind) -> Self {
        Self {
            kind: Some(kind),
            name: None,
        }
    }

    /// The name used for role inference: the explicit
    /// [`named`](ByteSink::named) name, else a path sink's path.
    pub fn name(&self) -> Option<String> {
        match (&self.name, &self.kind) {
            (Some(n), _) => Some(n.clone()),
            (None, Some(SinkKind::Path(p))) => Some(p.to_string_lossy().into_owned()),
            (None, _) => None,
        }
    }
}

impl Drop for ByteSink {
    /// A [`writer`](ByteSink::writer) sink dropped without being opened — for
    /// example because creating the dataset failed, or its roles route nothing
    /// — is aborted, so its transport never commits.
    fn drop(&mut self) {
        if let Some(SinkKind::Writer(w)) = self.kind.take() {
            w.abort();
        }
    }
}

impl fmt::Debug for ByteSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            Some(SinkKind::Path(p)) => f.debug_tuple("ByteSink::Path").field(p).finish(),
            Some(SinkKind::Memory) => f.write_str("ByteSink::Memory"),
            Some(SinkKind::Writer(_)) => f.write_str("ByteSink::Writer(..)"),
            None => f.write_str("ByteSink(opened)"),
        }
    }
}

impl From<&str> for ByteSink {
    fn from(p: &str) -> Self {
        Self::path(p)
    }
}

impl From<String> for ByteSink {
    fn from(p: String) -> Self {
        Self::path(p)
    }
}

impl From<&Path> for ByteSink {
    fn from(p: &Path) -> Self {
        Self::path(p)
    }
}

impl From<PathBuf> for ByteSink {
    fn from(p: PathBuf) -> Self {
        Self::of(SinkKind::Path(p))
    }
}

/// What one sink produced, returned from close in sink open order.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SinkOutput {
    /// The local file that was written.
    Path(PathBuf),
    /// The complete file, from [`ByteSink::memory`].
    Memory(Bytes),
    /// A caller-supplied [`StreamWriter`] was finished.
    Writer,
}

// =========================================================================
// Crate-internal: an opened sink and the writer/commit pair format writers use
// =========================================================================

/// An opened [`ByteSink`]: a [`Write`] that ends in exactly one of
/// [`finish`](Self::finish) or [`abort`](Self::abort). Dropping it unfinished
/// aborts.
///
/// Any failed write or flush poisons the sink: a later `finish` aborts instead
/// and reports the failure, so a sink never commits bytes after an error.
pub(crate) struct OpenSink {
    state: Option<OpenState>,
    failed: bool,
}

enum OpenState {
    Path {
        path: PathBuf,
        file: BufWriter<File>,
    },
    Memory(Vec<u8>),
    Writer(BufWriter<Box<dyn StreamWriter>>),
}

impl OpenSink {
    /// Open `sink`. A path is created (truncated) here, as `File::create` does.
    pub(crate) fn open(mut sink: ByteSink) -> io::Result<Self> {
        let kind = sink.kind.take().expect("a ByteSink is opened once");
        let state = match kind {
            SinkKind::Path(path) => {
                let file = BufWriter::new(File::create(&path)?);
                OpenState::Path { path, file }
            }
            SinkKind::Memory => OpenState::Memory(Vec::new()),
            // Buffered so small writes to a costly transport (each Python write
            // crosses the GIL) are batched.
            SinkKind::Writer(w) => OpenState::Writer(BufWriter::new(w)),
        };
        Ok(Self {
            state: Some(state),
            failed: false,
        })
    }

    fn state_mut(&mut self) -> io::Result<&mut OpenState> {
        self.state.as_mut().ok_or_else(closed_error)
    }

    /// Commit: flush everything and hand back what the sink produced. If any
    /// earlier write failed, or the final flush fails, the sink is aborted and
    /// the error returned.
    pub(crate) fn finish(mut self) -> io::Result<SinkOutput> {
        if self.failed {
            self.abort_in_place();
            return Err(io::Error::other(
                "write sink not committed: an earlier write failed",
            ));
        }
        // `into_inner` writes out any buffered bytes without an extra `flush` of
        // the transport; committing is the transport's own `finish`.
        match self.state.take() {
            None => Err(closed_error()),
            Some(OpenState::Path { path, file }) => {
                file.into_inner().map_err(|e| e.into_error())?;
                Ok(SinkOutput::Path(path))
            }
            Some(OpenState::Memory(buf)) => Ok(SinkOutput::Memory(Bytes::from(buf))),
            Some(OpenState::Writer(bw)) => match bw.into_inner() {
                Ok(inner) => {
                    inner.finish()?;
                    Ok(SinkOutput::Writer)
                }
                Err(e) => {
                    let err = io::Error::new(e.error().kind(), e.error().to_string());
                    let (inner, _unwritten) = e.into_inner().into_parts();
                    inner.abort();
                    Err(err)
                }
            },
        }
    }

    /// Discard. Buffered bytes are dropped without reaching the transport.
    pub(crate) fn abort(mut self) {
        self.abort_in_place();
    }

    fn abort_in_place(&mut self) {
        match self.state.take() {
            // A local file keeps whatever reached it (documented behavior).
            None | Some(OpenState::Path { .. }) | Some(OpenState::Memory(_)) => {}
            Some(OpenState::Writer(bw)) => {
                let (inner, _discarded) = bw.into_parts();
                inner.abort();
            }
        }
    }
}

impl Write for OpenSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let result = match self.state_mut()? {
            OpenState::Path { file, .. } => file.write(buf),
            OpenState::Memory(v) => v.write(buf),
            OpenState::Writer(w) => w.write(buf),
        };
        self.failed |= result.is_err();
        result
    }

    fn flush(&mut self) -> io::Result<()> {
        let result = match self.state_mut()? {
            OpenState::Path { file, .. } => file.flush(),
            OpenState::Memory(_) => Ok(()),
            OpenState::Writer(w) => w.flush(),
        };
        self.failed |= result.is_err();
        result
    }
}

impl Drop for OpenSink {
    fn drop(&mut self) {
        self.abort_in_place();
    }
}

type SharedSink = Arc<Mutex<Option<OpenSink>>>;

fn closed_error() -> io::Error {
    io::Error::other("write sink is already closed")
}

/// The [`Write`] half of an opened sink, handed to a format writer as its
/// `Box<dyn Write + Send>` output. Writes after the paired [`SinkCommit`] has
/// finished or aborted fail.
pub(crate) struct SinkWrite(SharedSink);

impl Write for SinkWrite {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut guard = self.0.lock().map_err(|_| closed_error())?;
        guard.as_mut().ok_or_else(closed_error)?.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut guard = self.0.lock().map_err(|_| closed_error())?;
        guard.as_mut().ok_or_else(closed_error)?.flush()
    }
}

/// The commit half of an opened sink, held by the dataset-level writer that
/// decides between [`finish`](Self::finish) and [`abort`](Self::abort).
/// Dropping it unfinished aborts.
pub(crate) struct SinkCommit(SharedSink);

impl SinkCommit {
    fn take(&self) -> Option<OpenSink> {
        // A poisoned lock means a write panicked mid-call; the sink is still
        // ended exactly once, here.
        match self.0.lock() {
            Ok(mut g) => g.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        }
    }

    /// Commit the sink. See [`OpenSink::finish`].
    pub(crate) fn finish(self) -> io::Result<SinkOutput> {
        self.take().ok_or_else(closed_error)?.finish()
    }

    /// Discard the sink. See [`OpenSink::abort`].
    pub(crate) fn abort(self) {
        if let Some(s) = self.take() {
            s.abort();
        }
    }
}

impl Drop for SinkCommit {
    fn drop(&mut self) {
        if let Some(s) = self.take() {
            s.abort();
        }
    }
}

/// Open `sink` and split it into the output a format writer takes and the
/// commit handle the dataset-level writer keeps.
pub(crate) fn open_sink(sink: ByteSink) -> io::Result<(Box<dyn Write + Send>, SinkCommit)> {
    let shared: SharedSink = Arc::new(Mutex::new(Some(OpenSink::open(sink)?)));
    Ok((Box::new(SinkWrite(Arc::clone(&shared))), SinkCommit(shared)))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// One event a [`RecordingWriter`] observed.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) enum Event {
        Write(Vec<u8>),
        Flush,
        Finish,
        Abort,
    }

    /// A [`StreamWriter`] that records every call, optionally failing writes or
    /// `finish`.
    pub(crate) struct RecordingWriter {
        pub(crate) log: Arc<Mutex<Vec<Event>>>,
        pub(crate) fail_writes: bool,
        pub(crate) fail_finish: bool,
    }

    impl RecordingWriter {
        pub(crate) fn new() -> (Self, Arc<Mutex<Vec<Event>>>) {
            let log = Arc::new(Mutex::new(Vec::new()));
            (
                Self {
                    log: Arc::clone(&log),
                    fail_writes: false,
                    fail_finish: false,
                },
                log,
            )
        }
    }

    impl Write for RecordingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.fail_writes {
                return Err(io::Error::other("injected write failure"));
            }
            self.log.lock().unwrap().push(Event::Write(buf.to_vec()));
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            self.log.lock().unwrap().push(Event::Flush);
            Ok(())
        }
    }

    impl StreamWriter for RecordingWriter {
        fn finish(self: Box<Self>) -> io::Result<()> {
            self.log.lock().unwrap().push(Event::Finish);
            if self.fail_finish {
                return Err(io::Error::other("injected commit failure"));
            }
            Ok(())
        }
        fn abort(self: Box<Self>) {
            self.log.lock().unwrap().push(Event::Abort);
        }
    }

    /// Count of terminal events (`Finish` + `Abort`) in a log.
    pub(crate) fn endings(log: &[Event]) -> (usize, usize) {
        let f = log.iter().filter(|e| **e == Event::Finish).count();
        let a = log.iter().filter(|e| **e == Event::Abort).count();
        (f, a)
    }

    fn written(log: &[Event]) -> Vec<u8> {
        log.iter()
            .filter_map(|e| match e {
                Event::Write(b) => Some(b.as_slice()),
                _ => None,
            })
            .flatten()
            .copied()
            .collect()
    }

    #[test]
    fn writer_sink_multi_write_then_finish_once_last() {
        let (rec, log) = RecordingWriter::new();
        let (mut out, commit) = open_sink(ByteSink::writer(rec)).unwrap();
        out.write_all(b"abc").unwrap();
        out.write_all(b"def").unwrap();
        out.flush().unwrap();
        out.write_all(b"ghi").unwrap();
        assert_eq!(commit.finish().unwrap(), SinkOutput::Writer);

        let log = log.lock().unwrap();
        assert_eq!(written(&log), b"abcdefghi");
        assert_eq!(endings(&log), (1, 0));
        assert_eq!(
            log.last(),
            Some(&Event::Finish),
            "finish follows the last write"
        );
        // Writes after commit fail rather than reaching the transport.
        drop(log);
        assert!(out.write_all(b"late").is_err());
    }

    #[test]
    fn writer_sink_abort_discards_buffered_bytes() {
        let (rec, log) = RecordingWriter::new();
        let (mut out, commit) = open_sink(ByteSink::writer(rec)).unwrap();
        out.write_all(b"buffered").unwrap(); // stays in the BufWriter
        commit.abort();
        let log = log.lock().unwrap();
        assert_eq!(
            *log,
            vec![Event::Abort],
            "buffered bytes never reach the sink"
        );
    }

    #[test]
    fn writer_sink_drop_unfinished_aborts() {
        let (rec, log) = RecordingWriter::new();
        let (out, commit) = open_sink(ByteSink::writer(rec)).unwrap();
        drop(out);
        drop(commit);
        assert_eq!(endings(&log.lock().unwrap()), (0, 1));
    }

    #[test]
    fn writer_sink_dropped_unopened_aborts_once() {
        let (rec, log) = RecordingWriter::new();
        drop(ByteSink::writer(rec).named("s3://b/k.ntf"));
        assert_eq!(endings(&log.lock().unwrap()), (0, 1));
    }

    #[test]
    fn writer_sink_failed_write_poisons_finish() {
        let (mut rec, log) = RecordingWriter::new();
        rec.fail_writes = true;
        let (mut out, commit) = open_sink(ByteSink::writer(rec)).unwrap();
        // Larger than the BufWriter capacity, so it reaches the transport now.
        assert!(out.write_all(&vec![0u8; 64 * 1024]).is_err());
        assert!(commit.finish().is_err());
        assert_eq!(
            endings(&log.lock().unwrap()),
            (0, 1),
            "aborted, never finished"
        );
    }

    #[test]
    fn writer_sink_commit_error_reported() {
        let (mut rec, log) = RecordingWriter::new();
        rec.fail_finish = true;
        let (_out, commit) = open_sink(ByteSink::writer(rec)).unwrap();
        let err = commit.finish().unwrap_err();
        assert!(err.to_string().contains("injected commit failure"));
        assert_eq!(endings(&log.lock().unwrap()), (1, 0));
    }

    #[test]
    fn memory_sink_returns_bytes() {
        let (mut out, commit) = open_sink(ByteSink::memory()).unwrap();
        out.write_all(b"hello ").unwrap();
        out.write_all(b"world").unwrap();
        match commit.finish().unwrap() {
            SinkOutput::Memory(b) => assert_eq!(&b[..], b"hello world"),
            other => panic!("expected memory output, got {other:?}"),
        }
    }

    #[test]
    fn path_sink_creates_truncates_and_reports_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.bin");
        std::fs::write(&path, b"old contents, longer than new").unwrap();

        let (mut out, commit) = open_sink(ByteSink::from(path.as_path())).unwrap();
        // `File::create` truncates at open, before any write.
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
        out.write_all(b"new").unwrap();
        assert_eq!(commit.finish().unwrap(), SinkOutput::Path(path.clone()));
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
    }

    #[test]
    fn path_sink_open_error_surfaces() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("no-such-dir").join("out.bin");
        assert!(open_sink(ByteSink::path(&missing)).is_err());
    }

    #[test]
    fn from_impls_are_paths() {
        for sink in [
            ByteSink::from("a.ntf"),
            ByteSink::from(String::from("a.ntf")),
            ByteSink::from(Path::new("a.ntf")),
            ByteSink::from(PathBuf::from("a.ntf")),
        ] {
            assert!(matches!(sink.kind, Some(SinkKind::Path(ref p)) if p == Path::new("a.ntf")));
        }
    }
}
