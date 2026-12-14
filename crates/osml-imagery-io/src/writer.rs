//! [`DatasetWriter`]: write access to a new dataset of any format.

use std::fmt;
use std::sync::Arc;

use crate::error::{CodecError, Result};
use crate::role::Role;
use crate::sink::{SinkCommit, SinkOutput};
use crate::traits::{AssetProvider, DatasetWriterImpl, MetadataProvider};

/// Write access to a new dataset, whatever its format.
///
/// A newtype over the format's writer, bound to the sinks that writer emits
/// through. The sink contract is applied here, once for every format:
///
/// - [`close`](DatasetWriter::close) encodes the dataset, then commits every
///   sink in open order and returns one [`SinkOutput`] per sink. Every sink is
///   attempted even if an earlier commit fails; the first error is returned.
/// - If encoding fails, every sink is aborted instead.
/// - Dropping the writer without `close` aborts every sink.
///
/// Each sink therefore receives exactly one commit or abort.
///
/// ```
/// # #[cfg(feature = "nitf")] {
/// use std::sync::Arc;
/// use osml_imagery_io::{create, BufferedImageAssetProvider, BufferedMetadataProvider};
/// use osml_imagery_io::{ByteSink, DlTensor, Format, MemoryImageConfig, Role, SinkOutput};
///
/// let config = MemoryImageConfig::new(100, 80).with_bands(3).with_block_size(100, 80);
/// let image = BufferedImageAssetProvider::new("image:0", config);
/// image.set_block(0, 0, DlTensor::from_vec([3, 80, 100], vec![255u8; 3 * 80 * 100])?)?;
///
/// let header = BufferedMetadataProvider::new();
/// header.set("FTITLE", serde_json::json!("An example"));
///
/// let mut writer = create(ByteSink::memory(), Format::Nitf)?;
/// writer.set_metadata(Arc::new(header))?;
/// writer.add_asset("image:0", image.into(), "White", "A white image", ["data"])?;
/// let outputs = writer.close()?; // encodes, then commits the sink
/// let [SinkOutput::Memory(bytes)] = &outputs[..] else { unreachable!() };
///
/// let reader = osml_imagery_io::open(osml_imagery_io::ByteSource::bytes(bytes.clone()))?;
/// let title = reader.metadata().get_value("FTITLE").unwrap();
/// assert_eq!(title.as_str().unwrap().trim_end(), "An example"); // fixed-width, space-padded
/// # }
/// # Ok::<(), osml_imagery_io::Error>(())
/// ```
pub struct DatasetWriter {
    inner: Box<dyn DatasetWriterImpl>,
    sinks: Vec<SinkCommit>,
}

impl DatasetWriter {
    /// Wraps `inner`, whose outputs are the write halves of `sinks` (in open
    /// order).
    pub(crate) fn with_sinks(inner: Box<dyn DatasetWriterImpl>, sinks: Vec<SinkCommit>) -> Self {
        Self { inner, sinks }
    }

    /// Adds an asset to the dataset.
    ///
    /// `roles` accepts [`Role`]s or strings: `[Role::DATA]`, `["data"]`.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if an
    /// asset with `key` was already added, or if the format cannot hold this
    /// kind of asset.
    pub fn add_asset<R: Into<Role>>(
        &mut self,
        key: &str,
        provider: AssetProvider,
        title: &str,
        description: &str,
        roles: impl IntoIterator<Item = R>,
    ) -> Result<()> {
        let roles: Vec<Role> = roles.into_iter().map(Into::into).collect();
        Ok(self
            .inner
            .add_asset(key, provider, title, description, &roles)?)
    }

    /// Sets the dataset-level metadata (for NITF, the file header fields).
    pub fn set_metadata(&mut self, metadata: Arc<dyn MetadataProvider>) -> Result<()> {
        Ok(self.inner.set_metadata(metadata)?)
    }

    /// Strict (`true`) or permissive (`false`, the default) validation of
    /// numeric metadata field encodings — for example BCS-NPI TRE fields,
    /// which strict mode rejects when they contain `+`, `-`, or `.`.
    pub fn set_strict_encoding(&mut self, strict: bool) {
        self.inner.set_strict_encoding(strict);
    }

    /// Encodes the dataset and commits every sink, returning one
    /// [`SinkOutput`] per sink in open order — for an R-set pyramid, the base
    /// file then each overview level.
    ///
    /// A writer built from a format writer that owns its own output (see the
    /// `From` impls) has no sinks and returns an empty list.
    pub fn close(mut self) -> Result<Vec<SinkOutput>> {
        let sinks = std::mem::take(&mut self.sinks);

        if let Err(e) = self.inner.close() {
            for sink in sinks {
                sink.abort();
            }
            return Err(e.into());
        }

        let mut outputs = Vec::with_capacity(sinks.len());
        let mut first_error = None;
        for sink in sinks {
            match sink.finish() {
                Ok(out) => outputs.push(out),
                Err(e) => {
                    first_error.get_or_insert(CodecError::Io(e));
                }
            }
        }
        match first_error {
            Some(e) => Err(e.into()),
            None => Ok(outputs),
        }
    }
}

impl Drop for DatasetWriter {
    /// Aborts every sink not committed by [`close`](DatasetWriter::close).
    fn drop(&mut self) {
        for sink in self.sinks.drain(..) {
            sink.abort();
        }
    }
}

impl fmt::Debug for DatasetWriter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DatasetWriter")
            .field("sinks", &self.sinks.len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::Mutex;

    use super::*;
    use crate::composite::CompositeDatasetWriter;
    use crate::sink::tests::{endings, Event, RecordingWriter};
    use crate::sink::{open_sink, ByteSink};

    /// Mimics the format writers: holds its sink output and, on close, emits
    /// the file in several writes then flushes — or fails, writing part of it
    /// first. Records the roles it was given.
    struct StubWriter {
        output: Mutex<Option<Box<dyn Write + Send>>>,
        fail_close: bool,
        roles: Arc<Mutex<Vec<Role>>>,
    }

    impl StubWriter {
        fn boxed(output: Box<dyn Write + Send>, fail_close: bool) -> Box<dyn DatasetWriterImpl> {
            Box::new(Self {
                output: Mutex::new(Some(output)),
                fail_close,
                roles: Arc::default(),
            })
        }
    }

    impl DatasetWriterImpl for StubWriter {
        fn add_asset(
            &mut self,
            _key: &str,
            _provider: AssetProvider,
            _title: &str,
            _description: &str,
            roles: &[Role],
        ) -> std::result::Result<(), CodecError> {
            self.roles.lock().unwrap().extend_from_slice(roles);
            Ok(())
        }

        fn set_metadata(
            &mut self,
            _m: Arc<dyn MetadataProvider>,
        ) -> std::result::Result<(), CodecError> {
            Ok(())
        }

        fn close(&mut self) -> std::result::Result<(), CodecError> {
            let mut out = self.output.lock().unwrap().take().expect("closed once");
            out.write_all(b"head").map_err(CodecError::Io)?;
            if self.fail_close {
                return Err(CodecError::Encode("injected encode failure".into()));
            }
            out.write_all(b"body").map_err(CodecError::Io)?;
            out.flush().map_err(CodecError::Io)?;
            Ok(())
        }
    }

    fn recording_sink() -> (Box<dyn Write + Send>, SinkCommit, Arc<Mutex<Vec<Event>>>) {
        let (rec, log) = RecordingWriter::new();
        let (out, commit) = open_sink(ByteSink::writer(rec)).unwrap();
        (out, commit, log)
    }

    fn image() -> AssetProvider {
        use crate::buffered::{BufferedImageAssetProvider, MemoryImageConfig};
        use crate::types::PixelType;
        let cfg = MemoryImageConfig::new(4, 4).with_pixel_type(PixelType::UInt8);
        BufferedImageAssetProvider::new("image_0", cfg).into()
    }

    #[test]
    fn add_asset_accepts_strings_and_roles() {
        let (out, commit) = open_sink(ByteSink::memory()).unwrap();
        let roles = Arc::new(Mutex::new(Vec::new()));
        let stub = StubWriter {
            output: Mutex::new(Some(out)),
            fail_close: false,
            roles: roles.clone(),
        };
        let mut w = DatasetWriter::with_sinks(Box::new(stub), vec![commit]);
        w.add_asset("a", image(), "t", "d", ["data", "thumbnail"])
            .unwrap();
        w.add_asset("b", image(), "t", "d", [Role::MASK]).unwrap();
        w.add_asset("c", image(), "t", "d", vec![String::from("x")])
            .unwrap();
        w.add_asset("d", image(), "t", "d", &[Role::OVERVIEW])
            .unwrap();
        assert_eq!(
            *roles.lock().unwrap(),
            ["data", "thumbnail", "mask", "x", "overview"]
        );
        w.close().unwrap();
    }

    #[test]
    fn success_finishes_once_after_last_write() {
        let (out, commit, log) = recording_sink();
        let w = DatasetWriter::with_sinks(StubWriter::boxed(out, false), vec![commit]);
        assert_eq!(w.close().unwrap(), vec![SinkOutput::Writer]);

        let log = log.lock().unwrap();
        assert_eq!(endings(&log), (1, 0));
        assert_eq!(log.last(), Some(&Event::Finish));
        assert!(log.contains(&Event::Write(b"headbody".to_vec())));
    }

    #[test]
    fn inner_failure_aborts() {
        let (out, commit, log) = recording_sink();
        let w = DatasetWriter::with_sinks(StubWriter::boxed(out, true), vec![commit]);
        assert_eq!(
            w.close().unwrap_err().kind(),
            crate::error::ErrorKind::Encode
        );
        let log = log.lock().unwrap();
        assert_eq!(endings(&log), (0, 1));
        // The partial "head" was still buffered and never reached the sink.
        assert!(!log.iter().any(|e| matches!(e, Event::Write(_))));
    }

    #[test]
    fn write_failure_aborts() {
        let (mut rec, log) = RecordingWriter::new();
        rec.fail_writes = true;
        let (out, commit) = open_sink(ByteSink::writer(rec)).unwrap();
        let w = DatasetWriter::with_sinks(StubWriter::boxed(out, false), vec![commit]);
        assert!(w.close().is_err());
        assert_eq!(endings(&log.lock().unwrap()), (0, 1));
    }

    #[test]
    fn drop_without_close_aborts() {
        let (out, commit, log) = recording_sink();
        let w = DatasetWriter::with_sinks(StubWriter::boxed(out, false), vec![commit]);
        drop(w);
        assert_eq!(endings(&log.lock().unwrap()), (0, 1));
    }

    #[test]
    fn memory_sink_output_through_writer() {
        let (out, commit) = open_sink(ByteSink::memory()).unwrap();
        let w = DatasetWriter::with_sinks(StubWriter::boxed(out, false), vec![commit]);
        match w.close().unwrap().as_slice() {
            [SinkOutput::Memory(b)] => assert_eq!(&b[..], b"headbody"),
            other => panic!("unexpected outputs {other:?}"),
        }
    }

    /// Multi-sink (R-set composite): outputs in open order; every commit is
    /// attempted even when an earlier one fails, and the first error wins.
    #[test]
    fn multi_sink_order_and_commit_errors() {
        let (base_out, base_commit) = open_sink(ByteSink::memory()).unwrap();
        let (mut rec, log) = RecordingWriter::new();
        rec.fail_finish = true;
        let (r1_out, r1_commit) = open_sink(ByteSink::writer(rec)).unwrap();
        let (r2_rec, r2_log) = RecordingWriter::new();
        let (r2_out, r2_commit) = open_sink(ByteSink::writer(r2_rec)).unwrap();

        let composite = CompositeDatasetWriter::new(
            StubWriter::boxed(base_out, false),
            vec![
                (1, StubWriter::boxed(r1_out, false)),
                (2, StubWriter::boxed(r2_out, false)),
            ],
        );
        let w =
            DatasetWriter::with_sinks(Box::new(composite), vec![base_commit, r1_commit, r2_commit]);
        let err = w.close().unwrap_err();
        assert!(err.to_string().contains("injected commit failure"), "{err}");
        assert_eq!(endings(&log.lock().unwrap()), (1, 0));
        assert_eq!(
            endings(&r2_log.lock().unwrap()),
            (1, 0),
            "later sink still committed"
        );
    }

    /// Outputs come back in open order: base then each level.
    #[test]
    fn multi_sink_outputs_in_open_order() {
        let (o0, c0) = open_sink(ByteSink::memory()).unwrap();
        let (o1, c1) = open_sink(ByteSink::memory()).unwrap();
        let composite = CompositeDatasetWriter::new(
            StubWriter::boxed(o0, false),
            vec![(1, StubWriter::boxed(o1, false))],
        );
        let w = DatasetWriter::with_sinks(Box::new(composite), vec![c0, c1]);
        let outs = w.close().unwrap();
        assert_eq!(outs.len(), 2);
        assert!(outs.iter().all(|o| matches!(o, SinkOutput::Memory(_))));
    }

    /// A failure in one composite sub-writer aborts every sink, including those
    /// whose sub-writer already emitted its file.
    #[test]
    fn multi_sink_inner_failure_aborts_all() {
        let (r0, log0) = RecordingWriter::new();
        let (r1, log1) = RecordingWriter::new();
        let (o0, c0) = open_sink(ByteSink::writer(r0)).unwrap();
        let (o1, c1) = open_sink(ByteSink::writer(r1)).unwrap();
        let composite = CompositeDatasetWriter::new(
            StubWriter::boxed(o0, false),
            vec![(1, StubWriter::boxed(o1, true))],
        );
        let w = DatasetWriter::with_sinks(Box::new(composite), vec![c0, c1]);
        assert!(w.close().is_err());
        assert_eq!(endings(&log0.lock().unwrap()), (0, 1));
        assert_eq!(endings(&log1.lock().unwrap()), (0, 1));
    }
}
