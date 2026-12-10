//! Resident-range cache for the remote fetcher.
//!
//! A [`RangeCache`] stores byte ranges that have already been fetched so a
//! repeated access is served from memory instead of re-invoking the underlying
//! [`RangeReader`](crate::remote::RangeReader). v1 keeps every fetched range
//! resident (no eviction — a documented Non-Goal); the structure is deliberately
//! simple so LRU / tiered eviction can be layered on later without changing the
//! public shape.

use bytes::{Bytes, BytesMut};

/// One contiguous resident byte range: the bytes plus the absolute file offset
/// at which they start.
struct CachedRange {
    start: u64,
    data: Bytes,
}

impl CachedRange {
    /// The absolute end offset (exclusive) of this cached range.
    fn end(&self) -> u64 {
        self.start + self.data.len() as u64
    }
}

/// A cache of resident, non-overlapping byte ranges keyed by absolute offset.
///
/// Segments are kept sorted by start offset and never overlap. Each segment
/// holds the [`Bytes`] the reader returned (or a zero-copy sub-slice of it), so
/// a request that one segment covers is served **without copying**: an
/// object-store-shaped reader's response buffer passes straight through to the
/// caller. On insert only the parts of the new range not already resident are
/// stored (sliced, not copied), so the same byte is never held twice. A request
/// spanning several adjacent segments is the one case that copies (it
/// concatenates them into a fresh buffer).
#[derive(Default)]
pub struct RangeCache {
    ranges: Vec<CachedRange>,
}

impl RangeCache {
    /// Create an empty cache.
    pub fn new() -> Self {
        Self { ranges: Vec::new() }
    }

    /// Index of the first segment whose end is past `offset` (the only segment
    /// that can contain `offset`), or `ranges.len()`.
    fn first_ending_after(&self, offset: u64) -> usize {
        self.ranges.partition_point(|r| r.end() <= offset)
    }

    /// Return the bytes for `[offset, offset + len)` if the cache fully covers
    /// the request, otherwise `None`.
    ///
    /// Zero-copy when a single segment covers the request; a request spanning
    /// several contiguous segments is concatenated into a new buffer. A
    /// zero-length request is always considered covered (returns empty bytes)
    /// so callers never fetch nothing.
    pub fn get(&self, offset: u64, len: usize) -> Option<Bytes> {
        if len == 0 {
            return Some(Bytes::new());
        }
        let end = offset + len as u64;
        let first = self.first_ending_after(offset);
        let seg = self.ranges.get(first)?;
        if seg.start > offset {
            return None;
        }
        if end <= seg.end() {
            let local = (offset - seg.start) as usize;
            return Some(seg.data.slice(local..local + len));
        }
        // Spans several segments: they must be contiguous through `end`.
        let mut out = BytesMut::with_capacity(len);
        let mut pos = offset;
        for seg in &self.ranges[first..] {
            if seg.start != pos && pos != offset {
                return None; // gap
            }
            let local_start = (pos - seg.start) as usize;
            let local_end = (end.min(seg.end()) - seg.start) as usize;
            out.extend_from_slice(&seg.data[local_start..local_end]);
            pos = seg.start + local_end as u64;
            if pos == end {
                return Some(out.freeze());
            }
        }
        None
    }

    /// True if `[offset, offset + len)` is fully covered by resident bytes.
    pub fn contains(&self, offset: u64, len: usize) -> bool {
        if len == 0 {
            return true;
        }
        let end = offset + len as u64;
        let mut pos = offset;
        for seg in &self.ranges[self.first_ending_after(offset)..] {
            if seg.start > pos {
                return false;
            }
            pos = seg.end();
            if pos >= end {
                return true;
            }
        }
        false
    }

    /// Insert a fetched range at `start`.
    ///
    /// Only the parts of `data` not already resident are stored, each as a
    /// zero-copy slice of `data`, so the cache stays non-overlapping. Overlapping
    /// bytes are identical for a consistent source, so which copy is kept is
    /// immaterial; the resident one is kept, so earlier slices stay valid.
    pub fn insert(&mut self, start: u64, data: Bytes) {
        if data.is_empty() {
            return;
        }
        let end = start + data.len() as u64;
        let mut gaps: Vec<CachedRange> = Vec::new();
        let mut pos = start;
        for seg in &self.ranges[self.first_ending_after(start)..] {
            if seg.start >= end {
                break;
            }
            if seg.start > pos {
                gaps.push(slice_of(&data, start, pos, seg.start));
            }
            pos = pos.max(seg.end());
        }
        if pos < end {
            gaps.push(slice_of(&data, start, pos, end));
        }
        if gaps.is_empty() {
            return;
        }
        self.ranges.extend(gaps);
        self.ranges.sort_by_key(|r| r.start);
    }

    /// Total number of bytes resident in the cache (across all ranges).
    #[cfg(test)]
    pub fn resident_bytes(&self) -> usize {
        self.ranges.iter().map(|r| r.data.len()).sum()
    }
}

/// The `[from, to)` absolute sub-range of `data` (which starts at `base`), as a
/// zero-copy cached segment.
fn slice_of(data: &Bytes, base: u64, from: u64, to: u64) -> CachedRange {
    CachedRange {
        start: from,
        data: data.slice((from - base) as usize..(to - base) as usize),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl RangeCache {
        fn insert_vec(&mut self, start: u64, data: Vec<u8>) {
            self.insert(start, Bytes::from(data));
        }
    }

    fn get(cache: &RangeCache, offset: u64, len: usize) -> Option<Vec<u8>> {
        cache.get(offset, len).map(|b| b.to_vec())
    }

    #[test]
    fn test_empty_cache_misses() {
        let cache = RangeCache::new();
        assert!(!cache.contains(0, 10));
        assert_eq!(get(&cache, 0, 10), None);
    }

    #[test]
    fn test_insert_and_get_exact() {
        let mut cache = RangeCache::new();
        cache.insert_vec(100, vec![1, 2, 3, 4]);
        assert!(cache.contains(100, 4));
        assert_eq!(get(&cache, 100, 4), Some(vec![1, 2, 3, 4]));
    }

    #[test]
    fn test_get_sub_range() {
        let mut cache = RangeCache::new();
        cache.insert_vec(10, vec![0, 1, 2, 3, 4, 5]);
        assert_eq!(get(&cache, 12, 2), Some(vec![2, 3]));
    }

    #[test]
    fn test_partial_coverage_misses() {
        let mut cache = RangeCache::new();
        cache.insert_vec(0, vec![0, 1, 2, 3]);
        // Request extends past the cached range.
        assert!(!cache.contains(2, 5));
        assert_eq!(get(&cache, 2, 5), None);
    }

    #[test]
    fn test_zero_length_always_covered() {
        let cache = RangeCache::new();
        assert!(cache.contains(50, 0));
        assert_eq!(get(&cache, 50, 0), Some(Vec::new()));
    }

    #[test]
    fn test_adjacent_ranges_merge() {
        let mut cache = RangeCache::new();
        cache.insert_vec(0, vec![0, 1, 2, 3]);
        cache.insert_vec(4, vec![4, 5, 6, 7]);
        // Now a single span [0, 8) exists and covers a cross-boundary request.
        assert!(cache.contains(2, 4));
        assert_eq!(get(&cache, 2, 4), Some(vec![2, 3, 4, 5]));
        assert_eq!(cache.resident_bytes(), 8);
    }

    #[test]
    fn test_overlapping_ranges_merge_without_duplication() {
        let mut cache = RangeCache::new();
        cache.insert_vec(0, vec![0, 1, 2, 3, 4]);
        cache.insert_vec(3, vec![3, 4, 5, 6]);
        assert_eq!(get(&cache, 0, 7), Some(vec![0, 1, 2, 3, 4, 5, 6]));
        assert_eq!(cache.resident_bytes(), 7);
    }

    #[test]
    fn test_disjoint_ranges_stay_separate() {
        let mut cache = RangeCache::new();
        cache.insert_vec(0, vec![0, 1]);
        cache.insert_vec(100, vec![9, 9]);
        assert!(cache.contains(0, 2));
        assert!(cache.contains(100, 2));
        // A request spanning the gap is not covered.
        assert!(!cache.contains(0, 102));
        assert_eq!(cache.resident_bytes(), 4);
    }
}

#[cfg(test)]
mod bytes_tests {
    use super::*;

    #[test]
    fn single_segment_hit_is_zero_copy() {
        let mut cache = RangeCache::new();
        let data = Bytes::from((0u8..100).collect::<Vec<_>>());
        let base = data.as_ptr();
        cache.insert(1000, data);
        let got = cache.get(1010, 20).unwrap();
        assert_eq!(got.as_ptr(), base.wrapping_add(10));
    }

    #[test]
    fn insert_keeps_resident_bytes_and_stores_only_gaps() {
        let mut cache = RangeCache::new();
        let a = Bytes::from(vec![1u8; 10]); // [10, 20)
        let a_ptr = a.as_ptr();
        cache.insert(10, a);
        cache.insert(30, Bytes::from(vec![3u8; 10])); // [30, 40)
                                                      // [0, 50) overlaps both; only [0,10), [20,30), [40,50) are new.
        cache.insert(0, Bytes::from(vec![9u8; 50]));
        assert_eq!(cache.resident_bytes(), 50);
        assert_eq!(cache.ranges.len(), 5);
        // The earlier segment is untouched (same allocation).
        assert_eq!(cache.get(10, 10).unwrap().as_ptr(), a_ptr);
        let all = cache.get(0, 50).unwrap();
        assert_eq!(&all[..10], &[9u8; 10]);
        assert_eq!(&all[10..20], &[1u8; 10]);
        assert_eq!(&all[30..40], &[3u8; 10]);
    }

    #[test]
    fn contains_spans_adjacent_segments_but_not_gaps() {
        let mut cache = RangeCache::new();
        cache.insert(0, Bytes::from(vec![0u8; 10]));
        cache.insert(10, Bytes::from(vec![0u8; 10]));
        cache.insert(30, Bytes::from(vec![0u8; 10]));
        assert!(cache.contains(5, 10));
        assert!(!cache.contains(15, 20));
        assert!(cache.get(15, 20).is_none());
        assert!(!cache.contains(25, 3));
    }

    #[test]
    fn duplicate_insert_is_a_no_op() {
        let mut cache = RangeCache::new();
        cache.insert(0, Bytes::from(vec![1u8; 10]));
        cache.insert(0, Bytes::from(vec![1u8; 10]));
        cache.insert(2, Bytes::from(vec![1u8; 4]));
        assert_eq!(cache.resident_bytes(), 10);
        assert_eq!(cache.ranges.len(), 1);
    }
}
