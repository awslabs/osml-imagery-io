//! The [`RangeFetcher`] — the single `(offset, len) -> bytes` fetch entry point —
//! and the public [`RangeReader`] transport trait it fetches through.
//!
//! A fetcher owns three things: a [`RangeReader`] (the actual byte source), a
//! [`RangeCache`] of already-fetched ranges, and a
//! [`PrefetchPolicy`](crate::remote::PrefetchPolicy) that decides which ranges to
//! pull. [`RangeFetcher::read_range`] serves from cache when possible; on a miss
//! it asks the policy for a plan, coalesces the plan into a minimal set of
//! non-overlapping fetches, pulls the missing pieces through the reader, caches
//! them, and returns the requested bytes.
//!
//! Putting the byte source behind [`RangeReader`] is what lets the unit tests run
//! with a pure in-memory fake — no `Py<PyAny>`, no Python interpreter, no threads.
//! The Python-backed reader (fsspec / file-like objects) implements the same
//! trait, as does any consumer transport (object_store, reqwest, …).

use std::ops::Range;
use std::sync::{Arc, Mutex};

use bytes::Bytes;

use crate::error::{CodecError, Error};
use crate::remote::cache::RangeCache;
use crate::remote::policy::PrefetchPolicy;

/// A positioned, random-access byte source: the transport a
/// [`ByteSource::ranged`](crate::ByteSource::ranged) reads through.
///
/// The shape follows the Rust byte-range convention (parquet's `ChunkReader`,
/// object_store's `get_range` / `get_ranges`): reads take `&self` on a
/// `Send + Sync` source, ranges are `Range<u64>` byte offsets (end exclusive),
/// and responses are [`bytes::Bytes`], so an object-store response passes
/// through the library's cache without being copied.
///
/// # Contract
///
/// - [`get_bytes`](RangeReader::get_bytes) returns **exactly** `range.end -
///   range.start` bytes, or an error. A short response is treated as an error
///   by the library.
/// - [`get_byte_ranges`](RangeReader::get_byte_ranges) returns one `Bytes` per
///   requested range, in input order, each its exact length. The default issues
///   sequential `get_bytes` calls; transports override it to issue the ranges
///   concurrently (the library batches a block's scattered pieces into one
///   call).
/// - The library only requests ranges within `0..len()`.
/// - Transport failures should be reported with
///   [`Error::transport`](crate::Error::transport), which keeps the transport's
///   own error reachable through [`std::error::Error::source`].
///
/// # Concurrency
///
/// Methods take `&self`, and the library may call them from several threads at
/// once (concurrent `get_block` callers, R-set members). An implementation that
/// keeps a cursor (seek-then-read) must serialize access itself.
///
/// # Async transports
///
/// The API is synchronous. An async consumer implements `get_bytes` /
/// `get_byte_ranges` by blocking on its own runtime (issuing a batch's ranges
/// concurrently there) and calls the library from a blocking-task pool.
///
/// # Example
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
/// use std::ops::Range;
/// use std::sync::atomic::{AtomicUsize, Ordering};
/// use std::sync::Arc;
/// use bytes::Bytes;
/// use osml_imagery_io::{open, ByteSource, Error, RangeReader, Window};
///
/// /// Serves bytes it already holds; an object-store client would issue a ranged
/// /// GET in `get_bytes` and send a batch concurrently in `get_byte_ranges`.
/// struct Store {
///     object: Bytes,
///     requests: AtomicUsize,
/// }
///
/// impl RangeReader for Store {
///     fn len(&self) -> u64 {
///         self.object.len() as u64
///     }
///
///     fn get_bytes(&self, range: Range<u64>) -> Result<Bytes, Error> {
///         self.requests.fetch_add(1, Ordering::Relaxed);
///         let range = range.start as usize..range.end as usize;
///         // `Bytes::slice` shares the buffer, so nothing is copied.
///         self.object.get(range.clone()).ok_or_else(|| Error::transport("range past end"))?;
///         Ok(self.object.slice(range))
///     }
/// }
///
/// let store = Arc::new(Store { object: nitf, requests: AtomicUsize::new(0) });
/// let reader = open(ByteSource::ranged(store.clone()).named("image.ntf"))?;
/// let image = reader.get_asset("image:0")?.into_image()?;
/// let chip = image.read_window(Window::new(0, 0, 16, 16), 0, None, None)?;
/// assert_eq!(chip.shape(), [1, 16, 16]);
/// println!("{} requests", store.requests.load(Ordering::Relaxed));
/// # }
/// # Ok::<(), osml_imagery_io::Error>(())
/// ```
pub trait RangeReader: Send + Sync {
    /// Total size of the source in bytes.
    fn len(&self) -> u64;

    /// True if the source holds no bytes.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Read the bytes in `range` (absolute offsets, end exclusive).
    fn get_bytes(&self, range: Range<u64>) -> Result<Bytes, Error>;

    /// Read several ranges, returning one `Bytes` per range in input order.
    ///
    /// Default: sequential [`get_bytes`](RangeReader::get_bytes). Transports
    /// override it to issue the ranges concurrently.
    fn get_byte_ranges(&self, ranges: &[Range<u64>]) -> Result<Vec<Bytes>, Error> {
        ranges.iter().map(|r| self.get_bytes(r.clone())).collect()
    }
}

impl<T: RangeReader + ?Sized> RangeReader for Arc<T> {
    fn len(&self) -> u64 {
        (**self).len()
    }
    fn is_empty(&self) -> bool {
        (**self).is_empty()
    }
    fn get_bytes(&self, range: Range<u64>) -> Result<Bytes, Error> {
        (**self).get_bytes(range)
    }
    fn get_byte_ranges(&self, ranges: &[Range<u64>]) -> Result<Vec<Bytes>, Error> {
        (**self).get_byte_ranges(ranges)
    }
}

impl<T: RangeReader + ?Sized> RangeReader for Box<T> {
    fn len(&self) -> u64 {
        (**self).len()
    }
    fn is_empty(&self) -> bool {
        (**self).is_empty()
    }
    fn get_bytes(&self, range: Range<u64>) -> Result<Bytes, Error> {
        (**self).get_bytes(range)
    }
    fn get_byte_ranges(&self, ranges: &[Range<u64>]) -> Result<Vec<Bytes>, Error> {
        (**self).get_byte_ranges(ranges)
    }
}

/// The cache + policy behind [`RangeFetcher`]'s short-held lock.
///
/// Everything mutated during a fetch lives here so the mutex is held only for
/// cache lookups, planning, and inserts — never across the network wait. The
/// [`RangeReader`] itself is **not** in here: it is lock-free (`&self`) so N
/// threads can fetch through it concurrently.
struct CacheState {
    cache: RangeCache,
    policy: Box<dyn PrefetchPolicy>,
}

impl CacheState {
    /// Coalesce `planned` and drop the spans already resident, so each missing
    /// byte is fetched at most once.
    fn uncached(&self, planned: Vec<Range<u64>>) -> Vec<Range<u64>> {
        coalesce(planned)
            .into_iter()
            .filter(|span| {
                !self
                    .cache
                    .contains(span.start, (span.end - span.start) as usize)
            })
            .collect()
    }
}

/// Fetches and caches byte ranges from a [`RangeReader`] under a
/// [`PrefetchPolicy`].
///
/// This is the type the `Remote` `OwnedBuffer` backing holds. It is intentionally
/// unaware of imagery formats; the header hint that tunes the policy is supplied
/// by [`ByteSource`](crate::ByteSource) from the format being opened.
///
/// # Concurrency (the lock refactor)
///
/// The `reader` is lock-free — its `&self` [`RangeReader`] methods let N threads
/// fetch concurrently, so overlapping `get_block` callers across blocks issue
/// their batched fetches in parallel. Only the mutable cache/policy sits behind a
/// [`Mutex`], and that lock is **released across the network fetch**: each read
/// consults the cache and plans under the lock, drops it, fetches via
/// [`RangeReader::get_byte_ranges`], then re-locks to insert and serve. Two
/// callers that miss the same span may both fetch it (a benign duplicate-fetch
/// race): [`RangeCache::insert`] keeps the resident copy and drops the
/// duplicate, so the cache stays coherent.
///
/// All fetches — including the self-heal fallback when a buggy policy
/// under-plans — go through the batched `get_byte_ranges` path, upholding the
/// containment invariant (concurrent reads never touch a stateful `seek`+`read`
/// cursor in the Python-backed reader).
///
/// # Zero copy
///
/// Fetched [`Bytes`] are cached as returned; a read that one cached response
/// covers is a sub-slice of that response, not a copy.
pub struct RangeFetcher {
    reader: Box<dyn RangeReader>,
    state: Mutex<CacheState>,
    total_size: u64,
}

impl RangeFetcher {
    /// Create a fetcher over `reader` using the default header-aware policy.
    #[cfg(test)]
    pub fn new(reader: Box<dyn RangeReader>) -> Self {
        Self::with_policy(
            reader,
            Box::new(super::policy::HeaderAwarePolicy::default()),
        )
    }

    /// Create a fetcher over `reader` with an explicit prefetch policy.
    pub fn with_policy(reader: Box<dyn RangeReader>, policy: Box<dyn PrefetchPolicy>) -> Self {
        let total_size = reader.len();
        Self {
            reader,
            state: Mutex::new(CacheState {
                cache: RangeCache::new(),
                policy,
            }),
            total_size,
        }
    }

    /// Total size of the underlying source in bytes.
    pub fn total_size(&self) -> u64 {
        self.total_size
    }

    /// Validate `[offset, offset + len)` against `total_size`, returning `end`.
    fn check_bounds(&self, offset: u64, len: usize) -> Result<u64, CodecError> {
        let end = offset
            .checked_add(len as u64)
            .ok_or_else(|| CodecError::Decode("range offset+len overflows u64".to_string()))?;
        if end > self.total_size {
            return Err(CodecError::Decode(format!(
                "range out of bounds: end {} > total_size {}",
                end, self.total_size
            )));
        }
        Ok(end)
    }

    /// Lock the cache state, mapping a poisoned mutex to a `CodecError`.
    fn lock_state(&self) -> Result<std::sync::MutexGuard<'_, CacheState>, CodecError> {
        self.state
            .lock()
            .map_err(|_| CodecError::Transport("remote cache mutex poisoned".into()))
    }

    /// Fetch `spans` in one batched [`RangeReader::get_byte_ranges`] call,
    /// checking that the reader honored the exact-length contract.
    fn fetch(&self, spans: &[Range<u64>]) -> Result<Vec<Bytes>, CodecError> {
        let fetched = self.reader.get_byte_ranges(spans)?;
        if fetched.len() != spans.len() {
            return Err(CodecError::Transport(
                format!(
                    "RangeReader returned {} ranges, expected {}",
                    fetched.len(),
                    spans.len()
                )
                .into(),
            ));
        }
        for (span, data) in spans.iter().zip(&fetched) {
            let expected = span.end - span.start;
            if data.len() as u64 != expected {
                return Err(CodecError::Transport(
                    format!(
                        "RangeReader returned {} bytes for range {}..{}, expected {}",
                        data.len(),
                        span.start,
                        span.end,
                        expected
                    )
                    .into(),
                ));
            }
        }
        Ok(fetched)
    }

    /// Fetch `spans` with the lock released, then re-lock only to insert.
    fn fetch_into_cache(&self, spans: &[Range<u64>]) -> Result<(), CodecError> {
        if spans.is_empty() {
            return Ok(());
        }
        let fetched = self.fetch(spans)?;
        let mut s = self.lock_state()?;
        for (span, data) in spans.iter().zip(fetched) {
            s.cache.insert(span.start, data);
        }
        Ok(())
    }

    /// Serve `[offset, offset + len)` from the cache, self-healing with a single
    /// batched fetch (lock released) if a buggy policy left the range uncovered.
    fn serve_or_heal(&self, offset: u64, len: usize) -> Result<Bytes, CodecError> {
        // Read under the lock, release it before any network call.
        if let Some(bytes) = self.lock_state()?.cache.get(offset, len) {
            return Ok(bytes);
        }
        // Self-heal: fetch exactly the requested range through the batched path
        // (never the cursor), then insert and serve. `len == 0` never reaches
        // here (cache.get treats it as covered).
        let span = offset..offset + len as u64;
        let data = self
            .fetch(std::slice::from_ref(&span))?
            .pop()
            .ok_or_else(|| CodecError::Transport("self-heal fetch returned no data".into()))?;
        self.lock_state()?.cache.insert(offset, data.clone());
        Ok(data)
    }

    /// Read `[offset, offset + len)`, fetching (and caching, with prefetch) any
    /// bytes not already resident.
    ///
    /// The requested range is validated against `total_size`; an out-of-bounds
    /// request is a `CodecError::Decode`. On a cache miss the policy plans the
    /// ranges to fetch, they are coalesced into non-overlapping spans, and the
    /// spans not already cached are pulled through the reader — **with the cache
    /// lock released** — and inserted, and the requested bytes are then served
    /// from cache. See the type-level concurrency note.
    pub fn read_range(&self, offset: u64, len: usize) -> Result<Bytes, CodecError> {
        let end = self.check_bounds(offset, len)?;

        // Step 1: consult the cache + plan under a short-held lock, then UNLOCK.
        let to_fetch = {
            let s = self.lock_state()?;
            if let Some(bytes) = s.cache.get(offset, len) {
                return Ok(bytes); // fast path: already resident
            }
            s.uncached(s.policy.plan(offset..end, self.total_size))
        };

        // Step 2: FETCH with the lock released, then re-lock only to insert.
        self.fetch_into_cache(&to_fetch)?;

        // Step 3: serve from cache (self-healing if under-planned).
        self.serve_or_heal(offset, len)
    }

    /// Read multiple ranges, issuing **one** batched
    /// [`RangeReader::get_byte_ranges`] call for the bytes not already resident.
    ///
    /// This is the batch counterpart to [`read_range`](Self::read_range): it
    /// validates every requested range, plans + coalesces the union of their
    /// uncached spans, fetches all of them through the reader in a single
    /// `get_byte_ranges` (which the fsspec-backed reader fans out as one
    /// `cat_ranges`) **with the cache lock released**, inserts them, and then
    /// serves each requested range from the cache in input order. A range already
    /// covered by the cache issues no fetch.
    ///
    /// Returns one `Bytes` per input range, in order, each exactly its requested
    /// length. An out-of-bounds range is a `CodecError::Decode`; a reader failure
    /// surfaces unchanged.
    #[cfg(any(test, all(feature = "nitf", feature = "jpeg2000")))]
    pub fn read_ranges(&self, ranges: &[(u64, usize)]) -> Result<Vec<Bytes>, CodecError> {
        if ranges.is_empty() {
            return Ok(Vec::new());
        }

        // Validate every range up front (matches read_range's bounds check).
        for &(offset, len) in ranges {
            self.check_bounds(offset, len)?;
        }

        // Step 1: plan the union of uncached spans across all requested ranges
        // under a short-held lock, coalescing so each byte is fetched at most
        // once, then UNLOCK.
        let to_fetch = {
            let s = self.lock_state()?;
            let mut planned: Vec<Range<u64>> = Vec::new();
            for &(offset, len) in ranges {
                if len == 0 || s.cache.contains(offset, len) {
                    continue;
                }
                planned.extend(s.policy.plan(offset..offset + len as u64, self.total_size));
            }
            s.uncached(planned)
        };

        // Step 2: fetch every not-already-cached span in a single batched call.
        self.fetch_into_cache(&to_fetch)?;

        // Step 3: serve each requested range from cache, in input order,
        // self-healing any range a buggy policy under-planned.
        ranges
            .iter()
            .map(|&(offset, len)| self.serve_or_heal(offset, len))
            .collect()
    }
}

/// Merge overlapping or adjacent ranges into a minimal set of non-overlapping,
/// sorted spans so each byte is fetched at most once.
fn coalesce(mut ranges: Vec<Range<u64>>) -> Vec<Range<u64>> {
    ranges.retain(|r| r.end > r.start);
    ranges.sort_by_key(|r| r.start);

    let mut merged: Vec<Range<u64>> = Vec::with_capacity(ranges.len());
    for r in ranges {
        match merged.last_mut() {
            Some(last) if r.start <= last.end => {
                last.end = last.end.max(r.end);
            }
            _ => merged.push(r),
        }
    }
    merged
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::remote::policy::HeaderAwarePolicy;
    use std::sync::{Arc, Mutex};

    /// Shared log of per-range `(offset, len)` reads, in call order.
    type RangeLog = Arc<Mutex<Vec<(u64, usize)>>>;
    /// Shared log of batched `read_many` invocations (one entry per call).
    type ManyLog = Arc<Mutex<Vec<Vec<(u64, usize)>>>>;

    /// An in-memory [`RangeReader`] backed by [`Bytes`] with a call log, so
    /// tests can assert exactly which ranges were fetched and that the whole
    /// buffer is never pulled in one shot.
    ///
    /// Responses are zero-copy slices of the backing `Bytes`, the way an
    /// object_store-backed reader hands back its response buffers, so tests can
    /// check pointer identity through the cache and `OwnedBuffer`.
    pub struct FakeReader {
        data: Bytes,
        /// Log of `(offset, len)` reads, in call order. Shared so a test can hold
        /// a handle after moving the reader into a fetcher. A batched
        /// `get_byte_ranges` records each of its ranges here too (so
        /// byte-accounting still works).
        pub log: RangeLog,
        /// Log of batched `get_byte_ranges` invocations, one entry per call
        /// holding that call's full range list. Lets a test assert a batch went
        /// out as **one** call (i.e. one `cat_ranges`), not N serial reads.
        pub many_log: ManyLog,
    }

    impl FakeReader {
        pub fn new(data: impl Into<Bytes>) -> Self {
            Self {
                data: data.into(),
                log: Arc::new(Mutex::new(Vec::new())),
                many_log: Arc::new(Mutex::new(Vec::new())),
            }
        }

        /// A shared handle to this reader's per-range call log.
        pub fn log_handle(&self) -> RangeLog {
            Arc::clone(&self.log)
        }

        /// A shared handle to this reader's batched invocation log.
        pub fn many_log_handle(&self) -> ManyLog {
            Arc::clone(&self.many_log)
        }
    }

    fn as_pair(r: &Range<u64>) -> (u64, usize) {
        (r.start, (r.end - r.start) as usize)
    }

    impl RangeReader for FakeReader {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }

        fn get_bytes(&self, range: Range<u64>) -> Result<Bytes, Error> {
            if range.end > self.data.len() as u64 || range.start > range.end {
                return Err(CodecError::Decode("fake read out of bounds".to_string()).into());
            }
            self.log.lock().unwrap().push(as_pair(&range));
            Ok(self.data.slice(range.start as usize..range.end as usize))
        }

        /// Override the sequential default so tests can distinguish a single
        /// batched fetch from N `get_bytes`. Records the batch in `many_log`,
        /// then reads each range (which also appends to the per-range `log`).
        fn get_byte_ranges(&self, ranges: &[Range<u64>]) -> Result<Vec<Bytes>, Error> {
            self.many_log
                .lock()
                .unwrap()
                .push(ranges.iter().map(as_pair).collect());
            ranges.iter().map(|r| self.get_bytes(r.clone())).collect()
        }
    }

    /// A reader that always fails, to exercise error propagation.
    struct FailingReader {
        size: u64,
    }

    impl RangeReader for FailingReader {
        fn len(&self) -> u64 {
            self.size
        }
        fn get_bytes(&self, _range: Range<u64>) -> Result<Bytes, Error> {
            Err(std::io::Error::other("network down").into())
        }
    }

    /// A reader that violates the exact-length contract.
    struct ShortReader;

    impl RangeReader for ShortReader {
        fn len(&self) -> u64 {
            100
        }
        fn get_bytes(&self, range: Range<u64>) -> Result<Bytes, Error> {
            Ok(Bytes::from(vec![
                0u8;
                (range.end - range.start) as usize / 2
            ]))
        }
    }

    fn calls(log: &Arc<Mutex<Vec<(u64, usize)>>>) -> Vec<(u64, usize)> {
        log.lock().unwrap().clone()
    }

    fn total_fetched(log: &Arc<Mutex<Vec<(u64, usize)>>>) -> usize {
        log.lock().unwrap().iter().map(|(_, len)| *len).sum()
    }

    #[test]
    fn test_read_range_returns_correct_bytes() {
        let data: Vec<u8> = (0..=255).collect();
        let reader = FakeReader::new(data.clone());
        let fetcher = RangeFetcher::with_policy(
            Box::new(reader),
            Box::new(HeaderAwarePolicy::new(0)), // no eager header
        );
        let bytes = fetcher.read_range(100, 10).unwrap();
        assert_eq!(bytes, &data[100..110]);
    }

    #[test]
    fn test_fetches_only_requested_range_without_header_prefetch() {
        let data: Vec<u8> = (0..200).map(|i| (i % 256) as u8).collect();
        let reader = FakeReader::new(data);
        let log = reader.log_handle();
        let fetcher =
            RangeFetcher::with_policy(Box::new(reader), Box::new(HeaderAwarePolicy::new(0)));
        fetcher.read_range(50, 20).unwrap();
        // Exactly one fetch, of exactly the requested range — never the whole file.
        assert_eq!(calls(&log), vec![(50, 20)]);
        assert!(total_fetched(&log) < 200);
    }

    #[test]
    fn test_repeated_access_hits_cache() {
        let data: Vec<u8> = (0..100).collect();
        let reader = FakeReader::new(data);
        let log = reader.log_handle();
        let fetcher =
            RangeFetcher::with_policy(Box::new(reader), Box::new(HeaderAwarePolicy::new(0)));
        let first = fetcher.read_range(10, 5).unwrap();
        let second = fetcher.read_range(10, 5).unwrap();
        assert_eq!(first, second);
        // The second read was served from cache: still exactly one fetch.
        assert_eq!(calls(&log).len(), 1);
    }

    #[test]
    fn test_sub_range_of_cached_hits_cache() {
        let data: Vec<u8> = (0..100).collect();
        let reader = FakeReader::new(data);
        let log = reader.log_handle();
        let fetcher =
            RangeFetcher::with_policy(Box::new(reader), Box::new(HeaderAwarePolicy::new(0)));
        fetcher.read_range(10, 20).unwrap(); // caches [10, 30)
        fetcher.read_range(15, 5).unwrap(); // sub-range, no new fetch
        assert_eq!(calls(&log).len(), 1);
    }

    #[test]
    fn test_header_prefetch_coalesces_into_one_read() {
        let data: Vec<u8> = (0..1000).map(|i| (i % 256) as u8).collect();
        let reader = FakeReader::new(data);
        let log = reader.log_handle();
        // Header region [0, 100) plus a request at [20, 40) within it.
        let fetcher =
            RangeFetcher::with_policy(Box::new(reader), Box::new(HeaderAwarePolicy::new(100)));
        fetcher.read_range(20, 20).unwrap();
        // One coalesced fetch covering the header region.
        assert_eq!(calls(&log), vec![(0, 100)]);
        // A subsequent access within the prefetched region is a cache hit.
        fetcher.read_range(50, 10).unwrap();
        assert_eq!(calls(&log).len(), 1);
    }

    #[test]
    fn test_whole_file_never_pulled_across_many_accesses() {
        let data: Vec<u8> = (0..5000).map(|i| (i % 256) as u8).collect();
        let reader = FakeReader::new(data);
        let log = reader.log_handle();
        let fetcher =
            RangeFetcher::with_policy(Box::new(reader), Box::new(HeaderAwarePolicy::new(64)));
        for off in (0..5000).step_by(500) {
            fetcher.read_range(off as u64, 10).unwrap();
        }
        // Sum of fetched bytes is far below the 5000-byte file.
        assert!(
            total_fetched(&log) < 5000,
            "fetched {} bytes of a 5000-byte file",
            total_fetched(&log)
        );
    }

    #[test]
    fn test_error_propagates_as_codec_error() {
        let fetcher = RangeFetcher::with_policy(
            Box::new(FailingReader { size: 1000 }),
            Box::new(HeaderAwarePolicy::new(0)),
        );
        let err = fetcher.read_range(0, 10).unwrap_err();
        assert!(matches!(err, CodecError::Io(_)));
    }

    #[test]
    fn test_out_of_bounds_request_errors() {
        let reader = FakeReader::new(vec![0u8; 100]);
        let fetcher =
            RangeFetcher::with_policy(Box::new(reader), Box::new(HeaderAwarePolicy::new(0)));
        let err = fetcher.read_range(90, 20).unwrap_err();
        assert!(err.to_string().contains("out of bounds"));
    }

    #[test]
    fn test_zero_length_read_fetches_nothing() {
        let reader = FakeReader::new(vec![0u8; 100]);
        let log = reader.log_handle();
        let fetcher =
            RangeFetcher::with_policy(Box::new(reader), Box::new(HeaderAwarePolicy::new(0)));
        let bytes = fetcher.read_range(50, 0).unwrap();
        assert!(bytes.is_empty());
        assert!(calls(&log).is_empty());
    }

    #[test]
    fn test_coalesce_merges_overlapping_and_adjacent() {
        let merged = coalesce(vec![0..10, 10..20, 5..15, 100..110]);
        assert_eq!(merged, vec![0..20, 100..110]);
    }

    /// Sequential-default reader: only `get_bytes` is implemented.
    struct SeqReader(FakeReader);

    impl RangeReader for SeqReader {
        fn len(&self) -> u64 {
            self.0.len()
        }
        fn get_bytes(&self, range: Range<u64>) -> Result<Bytes, Error> {
            self.0.get_bytes(range)
        }
    }

    #[test]
    fn test_get_byte_ranges_default_returns_one_buffer_per_range_in_order() {
        let data: Vec<u8> = (0..=255).collect();
        let reader = SeqReader(FakeReader::new(data.clone()));
        let log = reader.0.log_handle();
        let ranges = [100..110, 0..4, 250..256];
        let result = reader.get_byte_ranges(&ranges).unwrap();
        // One buffer per range, in input order, each exactly its requested length.
        assert_eq!(result.len(), ranges.len());
        assert_eq!(result[0], &data[100..110]);
        assert_eq!(result[1], &data[0..4]);
        assert_eq!(result[2], &data[250..256]);
        // The default impl issues one get_bytes per range, in order.
        assert_eq!(calls(&log), vec![(100, 10), (0, 4), (250, 6)]);
    }

    #[test]
    fn test_get_byte_ranges_default_empty_input_returns_empty() {
        let reader = SeqReader(FakeReader::new(vec![0u8; 100]));
        let log = reader.0.log_handle();
        assert!(reader.get_byte_ranges(&[]).unwrap().is_empty());
        assert!(calls(&log).is_empty());
    }

    #[test]
    fn test_get_byte_ranges_default_propagates_error() {
        let reader = FailingReader { size: 1000 };
        let err = reader
            .get_byte_ranges(std::slice::from_ref(&(0..10)))
            .unwrap_err();
        assert_eq!(err.kind(), crate::ErrorKind::Io);
    }

    #[test]
    fn test_is_empty_defaults_to_len() {
        assert!(FakeReader::new(Vec::new()).is_empty());
        assert!(!FakeReader::new(vec![1u8]).is_empty());
    }

    #[test]
    fn test_arc_and_box_forward_every_method() {
        let data: Vec<u8> = (0..64).collect();
        let arc: Arc<FakeReader> = Arc::new(FakeReader::new(data.clone()));
        let many = arc.many_log_handle();
        let boxed: Box<dyn RangeReader> = Box::new(Arc::clone(&arc));
        assert_eq!(boxed.len(), 64);
        assert!(!boxed.is_empty());
        assert_eq!(boxed.get_bytes(3..7).unwrap(), &data[3..7]);
        // The override (not the sequential default) is reached through both
        // wrappers.
        boxed.get_byte_ranges(&[0..1, 8..9]).unwrap();
        assert_eq!(many.lock().unwrap().len(), 1);
    }

    #[test]
    fn test_short_response_is_a_transport_error() {
        let fetcher =
            RangeFetcher::with_policy(Box::new(ShortReader), Box::new(HeaderAwarePolicy::new(0)));
        let err = fetcher.read_range(0, 10).unwrap_err();
        assert!(matches!(err, CodecError::Transport(_)), "{err:?}");
        assert!(err.to_string().contains("expected 10"), "{err}");
    }

    #[test]
    fn test_cache_hit_returns_slice_of_reader_response() {
        // Object-store-shaped: the reader hands back slices of its own buffer,
        // and the fetcher passes them through the cache by reference.
        let data = Bytes::from((0..1000).map(|i| (i % 256) as u8).collect::<Vec<_>>());
        let base = data.as_ptr();
        let fetcher = RangeFetcher::with_policy(
            Box::new(FakeReader::new(data)),
            Box::new(HeaderAwarePolicy::new(100)),
        );
        let first = fetcher.read_range(20, 10).unwrap(); // fetches [0, 100)
        let second = fetcher.read_range(50, 30).unwrap(); // cache hit
        assert_eq!(first.as_ptr(), base.wrapping_add(20));
        assert_eq!(second.as_ptr(), base.wrapping_add(50));
    }

    #[test]
    fn test_total_size_reported() {
        let reader = FakeReader::new(vec![0u8; 4096]);
        let fetcher = RangeFetcher::new(Box::new(reader));
        assert_eq!(fetcher.total_size(), 4096);
    }

    #[test]
    fn test_read_ranges_returns_bytes_in_order() {
        let data: Vec<u8> = (0..=255).collect();
        let reader = FakeReader::new(data.clone());
        let fetcher =
            RangeFetcher::with_policy(Box::new(reader), Box::new(HeaderAwarePolicy::new(0)));
        let ranges = [(100, 10), (0, 4), (250, 6)];
        let result = fetcher.read_ranges(&ranges).unwrap();
        assert_eq!(result.len(), 3);
        assert_eq!(result[0], &data[100..110]);
        assert_eq!(result[1], &data[0..4]);
        assert_eq!(result[2], &data[250..256]);
    }

    #[test]
    fn test_read_ranges_issues_single_batched_read_many() {
        // The core Option-1 guarantee: scattered parts go out as ONE read_many
        // (one cat_ranges), not N serial reads.
        let data: Vec<u8> = (0..2000).map(|i| (i % 256) as u8).collect();
        let reader = FakeReader::new(data);
        let many_log = reader.many_log_handle();
        let fetcher =
            RangeFetcher::with_policy(Box::new(reader), Box::new(HeaderAwarePolicy::new(0)));
        // Six scattered parts, à la a J2K tile's tile-parts.
        let ranges = [
            (13, 40),
            (500, 100),
            (900, 20),
            (1200, 64),
            (1600, 8),
            (1900, 50),
        ];
        fetcher.read_ranges(&ranges).unwrap();
        let many = many_log.lock().unwrap();
        assert_eq!(many.len(), 1, "expected exactly one batched read_many call");
        assert_eq!(many[0].len(), 6, "all six parts in the one batch");
    }

    #[test]
    fn test_read_ranges_byte_identical_to_individual_read_range() {
        let data: Vec<u8> = (0..1024).map(|i| (i * 7 % 256) as u8).collect();
        let ranges = [(10, 40), (300, 200), (700, 1), (900, 124)];

        let reader_batch = FakeReader::new(data.clone());
        let batch =
            RangeFetcher::with_policy(Box::new(reader_batch), Box::new(HeaderAwarePolicy::new(0)));
        let batched = batch.read_ranges(&ranges).unwrap();

        let reader_serial = FakeReader::new(data.clone());
        let serial =
            RangeFetcher::with_policy(Box::new(reader_serial), Box::new(HeaderAwarePolicy::new(0)));
        for (i, &(o, l)) in ranges.iter().enumerate() {
            assert_eq!(batched[i], serial.read_range(o, l).unwrap());
        }
    }

    #[test]
    fn test_read_ranges_serves_cached_without_refetch() {
        let data: Vec<u8> = (0..500).map(|i| (i % 256) as u8).collect();
        let reader = FakeReader::new(data);
        let log = reader.log_handle();
        let many_log = reader.many_log_handle();
        let fetcher =
            RangeFetcher::with_policy(Box::new(reader), Box::new(HeaderAwarePolicy::new(0)));
        // Prime the cache with one range. Post-lock-refactor every fetch (even a
        // single read_range) goes through the cursor-free read_many path, so this
        // records one batched call of just the primed range.
        fetcher.read_range(100, 50).unwrap();
        assert_eq!(calls(&log).len(), 1);
        assert_eq!(many_log.lock().unwrap().as_slice(), &[vec![(100, 50)]]);
        // A batch mixing the cached range with two new ones fetches only the two.
        fetcher
            .read_ranges(&[(100, 50), (0, 10), (400, 20)])
            .unwrap();
        let many = many_log.lock().unwrap();
        // Two read_many calls total: the prime, then the batch of the two misses.
        assert_eq!(many.len(), 2);
        // The cached [100,150) is not re-fetched; only the two misses batch.
        assert_eq!(many[1], vec![(0, 10), (400, 20)]);
    }

    #[test]
    fn test_read_ranges_empty_input_returns_empty_and_fetches_nothing() {
        let reader = FakeReader::new(vec![0u8; 100]);
        let log = reader.log_handle();
        let many_log = reader.many_log_handle();
        let fetcher =
            RangeFetcher::with_policy(Box::new(reader), Box::new(HeaderAwarePolicy::new(0)));
        let result = fetcher.read_ranges(&[]).unwrap();
        assert!(result.is_empty());
        assert!(calls(&log).is_empty());
        assert!(many_log.lock().unwrap().is_empty());
    }

    #[test]
    fn test_read_ranges_out_of_bounds_errors() {
        let reader = FakeReader::new(vec![0u8; 100]);
        let fetcher =
            RangeFetcher::with_policy(Box::new(reader), Box::new(HeaderAwarePolicy::new(0)));
        let err = fetcher.read_ranges(&[(50, 10), (90, 20)]).unwrap_err();
        assert!(err.to_string().contains("out of bounds"));
    }

    #[test]
    fn test_read_ranges_zero_length_range_yields_empty() {
        let data: Vec<u8> = (0..100).collect();
        let reader = FakeReader::new(data.clone());
        let fetcher =
            RangeFetcher::with_policy(Box::new(reader), Box::new(HeaderAwarePolicy::new(0)));
        let result = fetcher.read_ranges(&[(10, 0), (20, 5)]).unwrap();
        assert!(result[0].is_empty());
        assert_eq!(result[1], &data[20..25]);
    }
}
