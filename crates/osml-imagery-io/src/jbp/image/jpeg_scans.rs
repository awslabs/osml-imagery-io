//! Non-interleaved multi-component JPEG frames (IMODE=B).
//!
//! MIL-STD-188-198A §5.2.3.3.1.3: under IMODE=B a block's JPEG stream holds one
//! frame with one scan per component (n = 1 or 3), each scan non-interleaved
//! (one component). Table VII lists such scans for RGB only, so the components
//! are the bands themselves, with no colour transform. A non-interleaved scan
//! of a component sampled 1x1 is coded exactly like the only scan of a
//! one-component frame of the same size, so a frame is built by merging
//! one-band streams, and decoded by splitting it back into them.
//!
//! Also writes the NITF application data segment (APP6) that every JPEG stream
//! in a NITF image starts with (§5.2.3.3.5.5.1), numbers the components and
//! their quantization tables as Table V does, and tells libjpeg which colour
//! space a stream read from a NITF image is coded in.

use crate::error::CodecError;

const SOI: u8 = 0xD8;
const EOI: u8 = 0xD9;
const SOS: u8 = 0xDA;
const DQT: u8 = 0xDB;
const DHT: u8 = 0xC4;
const DRI: u8 = 0xDD;
const SOF0: u8 = 0xC0;
const SOF1: u8 = 0xC1;
const APP0: u8 = 0xE0;
const APP6: u8 = 0xE6;
const APP14: u8 = 0xEE;
#[cfg(test)]
const APP15: u8 = 0xEF;
const COM: u8 = 0xFE;

/// One marker segment: the marker code and the bytes after the length field.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Segment {
    marker: u8,
    body: Vec<u8>,
}

impl Segment {
    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&[0xFF, self.marker]);
        out.extend_from_slice(&((self.body.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(&self.body);
    }
}

/// A frame component from the frame header (ITU-T T.81 B.2.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Component {
    id: u8,
    sampling: u8,
    tq: u8,
}

/// The frame header fields other than the components.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FrameHeader {
    marker: u8,
    precision: u8,
    lines: u16,
    samples: u16,
}

impl FrameHeader {
    fn segment(&self, components: &[Component]) -> Segment {
        let mut body = vec![self.precision];
        body.extend_from_slice(&self.lines.to_be_bytes());
        body.extend_from_slice(&self.samples.to_be_bytes());
        body.push(components.len() as u8);
        for c in components {
            body.extend_from_slice(&[c.id, c.sampling, c.tq]);
        }
        Segment {
            marker: self.marker,
            body,
        }
    }
}

/// A scan: the table and restart segments seen since the previous scan (or the
/// start of the stream), its header, and its entropy-coded data (with any RSTn).
#[derive(Debug, Clone)]
struct Scan {
    tables: Vec<Segment>,
    header: Segment,
    data: Vec<u8>,
}

impl Scan {
    /// The component selectors of the scan header.
    fn components(&self) -> Vec<u8> {
        let ns = self.header.body.first().copied().unwrap_or(0) as usize;
        (0..ns)
            .filter_map(|k| self.header.body.get(1 + 2 * k).copied())
            .collect()
    }
}

/// The marker structure of one sequential-DCT JPEG stream.
#[derive(Debug, Clone)]
struct Stream {
    /// Table-specification, restart, and comment segments before the frame
    /// header.
    pre_frame: Vec<Segment>,
    header: FrameHeader,
    components: Vec<Component>,
    scans: Vec<Scan>,
}

impl Stream {
    /// Writes the stream after its SOI marker: every segment but the
    /// application segments [`parse`] dropped, then EOI.
    fn write_after_soi(&self, out: &mut Vec<u8>) {
        for seg in &self.pre_frame {
            seg.write(out);
        }
        self.header.segment(&self.components).write(out);
        for scan in &self.scans {
            for seg in &scan.tables {
                seg.write(out);
            }
            scan.header.write(out);
            out.extend_from_slice(&scan.data);
        }
        out.extend_from_slice(&[0xFF, EOI]);
    }

    /// Drops every DQT and DHT segment.
    fn remove_tables(&mut self) {
        let keep = |seg: &Segment| seg.marker != DQT && seg.marker != DHT;
        self.pre_frame.retain(keep);
        for scan in &mut self.scans {
            scan.tables.retain(keep);
        }
    }

    /// Numbers the frame components 0, 1, 2 in frame order, as MIL-STD-188-198A
    /// Table V does for every image type (C1 = 0 for gray; R, G, B or Y, Cb, Cr
    /// = 0, 1, 2), and the scan component selectors to match (Tables VI, VII).
    fn number_components(&mut self) -> Result<(), CodecError> {
        let ids: Vec<u8> = self.components.iter().map(|c| c.id).collect();
        for (n, c) in self.components.iter_mut().enumerate() {
            c.id = n as u8;
        }
        for scan in &mut self.scans {
            let ns = scan.header.body.first().copied().unwrap_or(0) as usize;
            for k in 0..ns {
                let cs = scan
                    .header
                    .body
                    .get_mut(1 + 2 * k)
                    .ok_or_else(|| malformed("short scan header"))?;
                let n = ids.iter().position(|&id| id == *cs).ok_or_else(|| {
                    malformed(format!(
                        "scan selects component {cs}, which the frame does not have"
                    ))
                })?;
                *cs = n as u8;
            }
        }
        Ok(())
    }

    /// Gives component `n` quantization table `n`, a copy of the table it was
    /// coded with, as Table V does for an RGB frame (Tq 0, 1, 2). Only the
    /// tables defined before the frame header are used; a stream that
    /// redefines one later is refused.
    fn one_table_per_component(&mut self) -> Result<(), CodecError> {
        if self
            .scans
            .iter()
            .any(|scan| scan.tables.iter().any(|seg| seg.marker == DQT))
        {
            return Err(malformed(
                "quantization table defined after the frame header",
            ));
        }
        let mut defined: Vec<Option<(u8, Vec<u8>)>> = vec![None; 16];
        for seg in self.pre_frame.iter().filter(|seg| seg.marker == DQT) {
            for (tq, pq, bytes) in quant_tables(&seg.body)? {
                defined[tq as usize] = Some((pq, bytes.to_vec()));
            }
        }
        let mut dqt = Vec::new();
        for (n, c) in self.components.iter_mut().enumerate() {
            let (pq, bytes) = defined
                .get(c.tq as usize)
                .and_then(Option::as_ref)
                .ok_or_else(|| malformed(format!("no quantization table {}", c.tq)))?;
            dqt.push((pq << 4) | n as u8);
            dqt.extend_from_slice(bytes);
            c.tq = n as u8;
        }
        self.pre_frame.retain(|seg| seg.marker != DQT);
        self.pre_frame.insert(
            0,
            Segment {
                marker: DQT,
                body: dqt,
            },
        );
        Ok(())
    }
}

fn malformed(msg: impl Into<String>) -> CodecError {
    CodecError::Decode(format!("Malformed JPEG stream: {}", msg.into()))
}

/// Reads the next marker at `pos`, skipping fill bytes (T.81 B.1.1.2).
fn next_marker(data: &[u8], mut pos: usize) -> Result<(u8, usize), CodecError> {
    if data.get(pos) != Some(&0xFF) {
        return Err(malformed(format!("expected a marker at byte {pos}")));
    }
    while data.get(pos) == Some(&0xFF) {
        pos += 1;
    }
    let marker = *data
        .get(pos)
        .ok_or_else(|| malformed("stream ends inside a marker"))?;
    Ok((marker, pos + 1))
}

/// Reads a marker segment body at `pos` (just after the marker code).
fn segment_body(data: &[u8], pos: usize) -> Result<(&[u8], usize), CodecError> {
    let len = data
        .get(pos..pos + 2)
        .map(|b| u16::from_be_bytes([b[0], b[1]]) as usize)
        .ok_or_else(|| malformed("stream ends inside a segment length"))?;
    if len < 2 {
        return Err(malformed("segment length below 2"));
    }
    let body = data
        .get(pos + 2..pos + len)
        .ok_or_else(|| malformed("stream ends inside a marker segment"))?;
    Ok((body, pos + len))
}

/// The length of the entropy-coded data at the start of `data`: everything up
/// to the first marker other than a stuffed zero or RSTn (T.81 B.1.1.5).
fn entropy_len(data: &[u8]) -> usize {
    let mut i = 0;
    while i + 1 < data.len() {
        if data[i] == 0xFF {
            let next = data[i + 1];
            if next != 0x00 && !(0xD0..=0xD7).contains(&next) && next != 0xFF {
                return i;
            }
        }
        i += 1;
    }
    data.len()
}

/// Parses one SOI..EOI stream (leading 0xFF fill allowed). Only the sequential
/// DCT frames NITF uses (SOF0, SOF1) are accepted.
fn parse(data: &[u8]) -> Result<Stream, CodecError> {
    let start = data
        .iter()
        .position(|&b| b != 0xFF)
        .map_or(data.len(), |p| p.saturating_sub(1));
    let (marker, mut pos) = next_marker(data, start)?;
    if marker != SOI {
        return Err(malformed("no SOI marker"));
    }
    let mut pending: Vec<Segment> = Vec::new();
    let mut frame: Option<(FrameHeader, Vec<Component>, Vec<Segment>)> = None;
    let mut scans = Vec::new();
    loop {
        let (marker, after) = next_marker(data, pos)?;
        if marker == EOI {
            break;
        }
        let (body, end) = segment_body(data, after)?;
        pos = end;
        match marker {
            SOF0 | SOF1 => {
                if frame.is_some() {
                    return Err(malformed("more than one frame header"));
                }
                if body.len() < 6 {
                    return Err(malformed("short frame header"));
                }
                let nf = body[5] as usize;
                if body.len() != 6 + 3 * nf {
                    return Err(malformed("frame header length does not match Nf"));
                }
                let components = body[6..]
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .map(|&[id, sampling, tq]| Component { id, sampling, tq })
                    .collect();
                let header = FrameHeader {
                    marker,
                    precision: body[0],
                    lines: u16::from_be_bytes([body[1], body[2]]),
                    samples: u16::from_be_bytes([body[3], body[4]]),
                };
                frame = Some((header, components, std::mem::take(&mut pending)));
            }
            0xC2..=0xCF if marker != DHT && marker != 0xC8 && marker != 0xCC => {
                return Err(malformed(format!(
                    "frame type 0x{marker:02X} is not sequential DCT"
                )));
            }
            SOS => {
                if frame.is_none() {
                    return Err(malformed("scan before the frame header"));
                }
                let len = entropy_len(&data[pos..]);
                scans.push(Scan {
                    tables: std::mem::take(&mut pending),
                    header: Segment {
                        marker,
                        body: body.to_vec(),
                    },
                    data: data[pos..pos + len].to_vec(),
                });
                pos += len;
            }
            DQT | DHT | DRI | COM => pending.push(Segment {
                marker,
                body: body.to_vec(),
            }),
            // Application data carries nothing the pixels need.
            _ => {}
        }
    }
    let (header, components, pre_frame) = frame.ok_or_else(|| malformed("no frame header"))?;
    Ok(Stream {
        pre_frame,
        header,
        components,
        scans,
    })
}

/// The NITF application data segment (MIL-STD-188-198A §5.2.3.3.5.5.1, Table XV).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NitfApp6 {
    /// The image subheader's IMODE: `b'B'`, `b'P'`, or `b'S'`.
    pub imode: u8,
    /// Image blocks per row (NBPR).
    pub blocks_per_row: u16,
    /// Image blocks per column (NBPC).
    pub blocks_per_column: u16,
    /// Original image colour: 0 monochrome, 1 RGB.
    pub image_color: u8,
    /// Original image sample precision, 1-16.
    pub image_bits: u8,
    /// Compressed colour: 0 monochrome, 1 RGB, 2 YCbCr601.
    pub stream_color: u8,
    /// Compressed sample precision, 8 or 12.
    pub stream_bits: u8,
    /// The default tables used: quality level 1-5, or 0 when the stream
    /// carries all of its tables. A stream with a level leaves its tables out
    /// (see [`with_nitf_app6`]).
    pub quality: u8,
}

impl NitfApp6 {
    fn segment(&self) -> Segment {
        let mut body = b"NITF\0".to_vec();
        body.extend_from_slice(&0x0200u16.to_be_bytes()); // Version 2.00
        body.push(self.imode);
        body.extend_from_slice(&self.blocks_per_row.to_be_bytes());
        body.extend_from_slice(&self.blocks_per_column.to_be_bytes());
        body.push(self.image_color);
        body.push(self.image_bits);
        body.push(0); // Image class: general purpose
                      // JPEG process: 1 baseline (8-bit), 4 extended (12-bit) sequential DCT.
        body.push(if self.stream_bits == 12 { 4 } else { 1 });
        body.push(self.quality);
        body.push(self.stream_color);
        body.push(self.stream_bits);
        // Horizontal and vertical filtering: 1, centred samples (the only value).
        body.extend_from_slice(&[1, 1]);
        body.extend_from_slice(&[0, 0]); // Flags, reserved
        Segment { marker: APP6, body }
    }
}

/// Rewrites a stream the encoder built into the form MIL-STD-188-198A gives a
/// NITF JPEG stream: the NITF application data segment `app6` immediately
/// follows SOI and no other application segment remains (§5.2.3.3.5.5.1); the
/// components are numbered 0, 1, 2 (Table V); and a three-component stream
/// coded in RGB (`app6.stream_color` 1) gives each component its own
/// quantization table (Table V, Tq 0, 1, 2). A stream coded with the default
/// tables of quality level `app6.quality` (1-5) leaves its quantization and
/// Huffman tables out: default tables "are not placed in the compressed data"
/// (§5.2.2.4.1, §5.2.2.5.1.8), and the decoder takes them from COMRAT and
/// Appendix B. The other segments are kept in order.
pub(crate) fn with_nitf_app6(stream: &[u8], app6: &NitfApp6) -> Result<Vec<u8>, CodecError> {
    let encode_err = |e: CodecError| CodecError::Encode(e.to_string());
    let mut parsed = parse(stream).map_err(encode_err)?;
    parsed.number_components().map_err(encode_err)?;
    if app6.stream_color == 1 && parsed.components.len() == 3 {
        parsed.one_table_per_component().map_err(encode_err)?;
    }
    if app6.quality != 0 {
        parsed.remove_tables();
    }
    let mut out = Vec::with_capacity(stream.len() + 64);
    out.extend_from_slice(&[0xFF, SOI]);
    app6.segment().write(&mut out);
    parsed.write_after_soi(&mut out);
    Ok(out)
}

/// The stream with an Adobe APP14 segment after SOI that tells libjpeg the
/// colour transform of a three-component frame: YCbCr601 if `ycbcr`, else none.
///
/// In a NITF image the IREP field records the colour space the components are
/// coded in (MIL-STD-188-198A §5.1.1.2.1). Without the segment libjpeg would
/// guess it from a JFIF marker or the component identifiers, and it takes the
/// identifiers 0, 1, 2 of Table V for YCbCr, also when they are R, G, B. Any
/// JFIF APP0 or Adobe APP14 segment before the first scan header is dropped,
/// as libjpeg would prefer a JFIF marker. The rest is copied as is, so a
/// damaged stream reaches libjpeg as damaged as it was.
pub(crate) fn with_colour_transform(stream: &[u8], ycbcr: bool) -> Vec<u8> {
    let mut adobe = b"Adobe".to_vec();
    adobe.extend_from_slice(&100u16.to_be_bytes()); // DCTEncode version
    adobe.extend_from_slice(&[0, 0, 0, 0]); // Flags0, Flags1
    adobe.push(u8::from(ycbcr)); // Transform: 0 none, 1 YCbCr
    let start = stream
        .iter()
        .position(|&b| b != 0xFF)
        .map_or(stream.len(), |p| p.saturating_sub(1));
    let Ok((SOI, mut pos)) = next_marker(stream, start) else {
        return stream.to_vec();
    };
    let mut out = Vec::with_capacity(stream.len() + 18);
    out.extend_from_slice(&[0xFF, SOI]);
    Segment {
        marker: APP14,
        body: adobe,
    }
    .write(&mut out);
    loop {
        let at = pos;
        let Ok((marker, after)) = next_marker(stream, pos) else {
            out.extend_from_slice(&stream[at..]);
            return out;
        };
        if marker == SOS || marker == EOI {
            out.extend_from_slice(&stream[at..]);
            return out;
        }
        let Ok((body, end)) = segment_body(stream, after) else {
            out.extend_from_slice(&stream[at..]);
            return out;
        };
        let colour_marker = (marker == APP0 && body.starts_with(b"JFIF\0"))
            || (marker == APP14 && body.starts_with(b"Adobe"));
        if !colour_marker {
            out.extend_from_slice(&stream[at..end]);
        }
        pos = end;
    }
}

/// A Huffman table: the number of codes of each length 1-16, then the symbols.
pub(crate) type HuffmanTable<'a> = (&'a [u8; 16], &'a [u8]);

/// The default tables of a one-component stream: the quantization table in
/// zig-zag order, and the DC and AC Huffman tables.
pub(crate) struct DefaultTables<'a> {
    pub quant_zigzag: &'a [u8; 64],
    pub dc: HuffmanTable<'a>,
    pub ac: HuffmanTable<'a>,
}

impl DefaultTables<'static> {
    /// The MIL-STD-188-198A default tables for 8-bit gray scale imagery of
    /// data type 0 at quality level `level` (1-5): Table A-I Q`level` and the
    /// Appendix B Huffman tables.
    pub(crate) fn gray8(level: u8) -> Self {
        use crate::jpeg::comrat as t;
        DefaultTables {
            quant_zigzag: &t::GRAY8_QUANT_TABLES[(level.clamp(1, 5) - 1) as usize],
            dc: (&t::GRAY8_DC_BITS, &t::GRAY8_DC_HUFFVAL),
            ac: (&t::GRAY8_AC_BITS, &t::GRAY8_AC_HUFFVAL),
        }
    }
}

/// The stream with the tables it uses but does not define taken from
/// `tables`, in DQT and DHT segments just after SOI.
///
/// A stream coded with the MIL-STD-188-198A default tables need not carry them;
/// the decoder takes the quantization tables from the COMRAT field and the
/// Huffman tables from Appendix B (§5.2.2.4.1, §5.2.5.1, §5.2.5.2). A table the
/// stream defines takes precedence, so only missing ones are added. A stream
/// that does not parse is returned as it is, for libjpeg to report.
pub(crate) fn with_default_tables(stream: &[u8], tables: &DefaultTables<'_>) -> Vec<u8> {
    let Ok(parsed) = parse(stream) else {
        return stream.to_vec();
    };
    let segments = || {
        parsed
            .pre_frame
            .iter()
            .chain(parsed.scans.iter().flat_map(|scan| &scan.tables))
    };
    let mut quant_defined = [false; 16];
    let mut huff_defined = [[false; 16]; 2];
    for seg in segments() {
        match seg.marker {
            DQT => {
                for (tq, _, _) in quant_tables(&seg.body).unwrap_or_default() {
                    quant_defined[tq as usize] = true;
                }
            }
            DHT => {
                for (class, id) in huffman_table_ids(&seg.body) {
                    huff_defined[(class & 1) as usize][(id & 0x0F) as usize] = true;
                }
            }
            _ => {}
        }
    }

    let mut dqt = Vec::new();
    for c in &parsed.components {
        let tq = (c.tq & 0x0F) as usize;
        if !quant_defined[tq] {
            quant_defined[tq] = true;
            dqt.push(tq as u8);
            dqt.extend_from_slice(tables.quant_zigzag);
        }
    }
    let mut dht = Vec::new();
    for scan in &parsed.scans {
        let body = &scan.header.body;
        let ns = body.first().copied().unwrap_or(0) as usize;
        for k in 0..ns {
            let Some(&tdta) = body.get(2 + 2 * k) else {
                break;
            };
            for (class, id, (bits, vals)) in
                [(0, tdta >> 4, tables.dc), (1, tdta & 0x0F, tables.ac)]
            {
                if !huff_defined[class][id as usize] {
                    huff_defined[class][id as usize] = true;
                    dht.push(((class as u8) << 4) | id);
                    dht.extend_from_slice(bits);
                    dht.extend_from_slice(vals);
                }
            }
        }
    }
    if dqt.is_empty() && dht.is_empty() {
        return stream.to_vec();
    }

    // `parse` found SOI at the first non-fill byte.
    let soi_end = stream.iter().position(|&b| b != 0xFF).map_or(0, |p| p + 1);
    let mut out = Vec::with_capacity(stream.len() + dqt.len() + dht.len() + 8);
    out.extend_from_slice(&stream[..soi_end]);
    for (marker, body) in [(DQT, dqt), (DHT, dht)] {
        if !body.is_empty() {
            Segment { marker, body }.write(&mut out);
        }
    }
    out.extend_from_slice(&stream[soi_end..]);
    out
}

/// The class (`Tc`: 0 DC, 1 AC) and id (`Th`) of each table a DHT segment
/// defines, as far as the segment is well formed.
fn huffman_table_ids(body: &[u8]) -> Vec<(u8, u8)> {
    let mut ids = Vec::new();
    let mut i = 0;
    while let Some(counts) = body.get(i + 1..i + 17) {
        ids.push((body[i] >> 4, body[i] & 0x0F));
        i += 17 + counts.iter().map(|&n| n as usize).sum::<usize>();
    }
    ids
}

/// One quantization table of a DQT segment: its id (`Tq`), precision (`Pq`),
/// and its 64 (8-bit) or 128 (16-bit) bytes.
type QuantTable<'a> = (u8, u8, &'a [u8]);

/// The quantization tables a DQT segment defines.
fn quant_tables(body: &[u8]) -> Result<Vec<QuantTable<'_>>, CodecError> {
    let mut tables = Vec::new();
    let mut i = 0;
    while i < body.len() {
        let (pq, tq) = (body[i] >> 4, body[i] & 0x0F);
        let len = if pq == 0 { 64 } else { 128 };
        let table = body
            .get(i + 1..i + 1 + len)
            .ok_or_else(|| malformed("short quantization table"))?;
        tables.push((tq, pq, table));
        i += 1 + len;
    }
    Ok(tables)
}

/// Builds one frame whose `n`th component (id `n`) is the only component of
/// `streams[n]`, each in its own non-interleaved scan (MIL-STD-188-198A
/// §5.2.3.3.1.3, Tables IV-VII). Every input is a one-component, one-scan
/// stream of the same size and precision, with its component sampled 1x1.
///
/// Component `n` uses quantization table `n` (Table V); the first stream's
/// Huffman and restart segments precede the frame header, and a later stream's
/// are repeated before its scan wherever they differ from those in effect, the
/// previous scan's.
pub(crate) fn merge_band_streams(streams: &[Vec<u8>]) -> Result<Vec<u8>, CodecError> {
    let parsed = streams
        .iter()
        .map(|s| parse(s))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| CodecError::Encode(e.to_string()))?;
    let first = parsed
        .first()
        .ok_or_else(|| CodecError::Encode("no band streams to merge".into()))?;
    if parsed.len() > 4 {
        return Err(CodecError::Encode(format!(
            "a JPEG frame holds at most 4 components, got {}",
            parsed.len()
        )));
    }

    let mut quant = Vec::new();
    let mut other_tables: Vec<Vec<Segment>> = Vec::new();
    let mut components = Vec::new();
    for (n, stream) in parsed.iter().enumerate() {
        let [component] = stream.components[..] else {
            return Err(CodecError::Encode(
                "band stream is not one component".into(),
            ));
        };
        let [ref scan] = stream.scans[..] else {
            return Err(CodecError::Encode("band stream is not one scan".into()));
        };
        if stream.header != first.header || component.sampling != 0x11 {
            return Err(CodecError::Encode(
                "band streams differ in frame parameters".into(),
            ));
        }
        let mut tables = Vec::new();
        let mut table = None;
        for seg in stream.pre_frame.iter().chain(&scan.tables) {
            if seg.marker == DQT {
                for (tq, pq, bytes) in quant_tables(&seg.body)? {
                    if tq == component.tq {
                        table = Some((pq, bytes.to_vec()));
                    }
                }
            } else {
                tables.push(seg.clone());
            }
        }
        let (pq, bytes) = table
            .ok_or_else(|| CodecError::Encode("band stream has no quantization table".into()))?;
        quant.push((n as u8, pq, bytes));
        other_tables.push(tables);
        components.push(Component {
            id: n as u8,
            sampling: 0x11,
            tq: n as u8,
        });
    }

    let mut out = vec![0xFF, SOI];
    let mut dqt = Vec::new();
    for (tq, pq, bytes) in &quant {
        dqt.push((pq << 4) | tq);
        dqt.extend_from_slice(bytes);
    }
    Segment {
        marker: DQT,
        body: dqt,
    }
    .write(&mut out);
    for seg in &other_tables[0] {
        seg.write(&mut out);
    }
    first.header.segment(&components).write(&mut out);
    let mut in_effect = &other_tables[0];
    for (n, stream) in parsed.iter().enumerate() {
        let tables = &other_tables[n];
        if tables != in_effect {
            let has_dri = |t: &[Segment]| t.iter().any(|seg| seg.marker == DRI);
            if has_dri(in_effect) && !has_dri(tables) {
                // A restart interval stays in effect until redefined; 0 disables it.
                Segment {
                    marker: DRI,
                    body: vec![0, 0],
                }
                .write(&mut out);
            }
            for seg in tables {
                seg.write(&mut out);
            }
            in_effect = tables;
        }
        let scan = &stream.scans[0];
        let mut header = scan.header.body.clone();
        // Ns = 1, then the component selector and its entropy table selectors.
        header[1] = n as u8;
        Segment {
            marker: SOS,
            body: header,
        }
        .write(&mut out);
        out.extend_from_slice(&scan.data);
    }
    out.extend_from_slice(&[0xFF, EOI]);
    Ok(out)
}

/// Splits a frame of one-component scans whose components are all sampled 1x1
/// into one stream per component, in frame-header order, each decodable as a
/// one-component image of the frame's size. Returns `None` when the frame has
/// one component, interleaves components in a scan, subsamples a component,
/// or does not give each component exactly one scan.
pub(crate) fn split_component_scans(data: &[u8]) -> Result<Option<Vec<Vec<u8>>>, CodecError> {
    let stream = parse(data)?;
    if stream.components.len() < 2
        || stream.components.iter().any(|c| c.sampling != 0x11)
        || stream.scans.len() != stream.components.len()
    {
        return Ok(None);
    }
    let mut by_component: Vec<Option<Vec<u8>>> = vec![None; stream.components.len()];
    let mut tables: Vec<Segment> = stream.pre_frame.clone();
    for scan in &stream.scans {
        tables.extend(scan.tables.iter().cloned());
        let [selector] = scan.components()[..] else {
            return Ok(None);
        };
        let Some(index) = stream.components.iter().position(|c| c.id == selector) else {
            return Err(malformed(format!(
                "scan selects component {selector}, which the frame does not have"
            )));
        };
        if by_component[index].is_some() {
            return Ok(None);
        }
        let mut out = vec![0xFF, SOI];
        for seg in &tables {
            seg.write(&mut out);
        }
        stream
            .header
            .segment(&[stream.components[index]])
            .write(&mut out);
        Segment {
            marker: SOS,
            body: scan.header.body.clone(),
        }
        .write(&mut out);
        out.extend_from_slice(&scan.data);
        out.extend_from_slice(&[0xFF, EOI]);
        by_component[index] = Some(out);
    }
    Ok(by_component.into_iter().collect())
}

/// The stream without its DQT and DHT segments, for tests: a stream that
/// relies on default tables.
#[cfg(test)]
pub(crate) fn without_tables(stream: &[u8]) -> Vec<u8> {
    let mut parsed = parse(stream).unwrap();
    parsed.remove_tables();
    let mut out = vec![0xFF, SOI];
    parsed.write_after_soi(&mut out);
    out
}

/// The marker sequence of one stream, for tests: every marker in order with its
/// segment body (empty for SOI and EOI), and the RSTn markers in each scan's
/// entropy-coded data.
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct MarkerLayout {
    pub segments: Vec<(u8, Vec<u8>)>,
    pub restarts_per_scan: Vec<usize>,
}

#[cfg(test)]
impl MarkerLayout {
    pub(crate) fn of(data: &[u8]) -> Self {
        let mut layout = Self::default();
        let (marker, mut pos) = next_marker(data, 0).unwrap();
        assert_eq!(marker, SOI, "stream does not start with SOI");
        layout.segments.push((SOI, Vec::new()));
        loop {
            let (marker, after) = next_marker(data, pos).unwrap();
            if marker == EOI {
                layout.segments.push((EOI, Vec::new()));
                return layout;
            }
            let (body, end) = segment_body(data, after).unwrap();
            layout.segments.push((marker, body.to_vec()));
            pos = end;
            if marker == SOS {
                let len = entropy_len(&data[pos..]);
                let scan = &data[pos..pos + len];
                let restarts = scan
                    .windows(2)
                    .filter(|w| w[0] == 0xFF && (0xD0..=0xD7).contains(&w[1]))
                    .count();
                layout.restarts_per_scan.push(restarts);
                pos += len;
            }
        }
    }

    /// The markers, in order.
    pub(crate) fn markers(&self) -> Vec<u8> {
        self.segments.iter().map(|(m, _)| *m).collect()
    }

    /// The body of the first segment with `marker`.
    pub(crate) fn body(&self, marker: u8) -> Option<&[u8]> {
        self.segments
            .iter()
            .find(|(m, _)| *m == marker)
            .map(|(_, b)| b.as_slice())
    }

    /// The restart interval Ri of the stream's DRI segment.
    pub(crate) fn restart_interval(&self) -> Option<u16> {
        self.body(DRI).map(|b| u16::from_be_bytes([b[0], b[1]]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jpeg::ffi::compress_8bit_with_restarts;
    use crate::jpeg::ffi::{compress_8bit, decompress_8bit};

    fn plane(seed: u8, w: usize, h: usize) -> Vec<u8> {
        (0..w * h)
            .map(|i| ((i % w) as u8).wrapping_mul(3).wrapping_add(seed) ^ ((i / w) as u8))
            .collect()
    }

    fn band_streams(w: usize, h: usize) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
        let planes: Vec<_> = (0..3).map(|b| plane(b * 70, w, h)).collect();
        let streams = planes
            .iter()
            .map(|p| compress_8bit(p, w, h, 1, 90).unwrap())
            .collect();
        (planes, streams)
    }

    #[test]
    fn merged_frame_has_one_scan_per_component() {
        let (_, streams) = band_streams(24, 16);
        let merged = merge_band_streams(&streams).unwrap();
        let parsed = parse(&merged).unwrap();
        assert_eq!(parsed.header.marker, SOF0);
        assert_eq!((parsed.header.samples, parsed.header.lines), (24, 16));
        assert_eq!(
            parsed.components,
            (0..3)
                .map(|n| Component {
                    id: n,
                    sampling: 0x11,
                    tq: n
                })
                .collect::<Vec<_>>()
        );
        assert_eq!(parsed.scans.len(), 3);
        for (n, scan) in parsed.scans.iter().enumerate() {
            assert_eq!(scan.components(), vec![n as u8]);
        }
        // No application segments (MIL-STD-188-198A §5.2.3.3.5.5.1 permits APP6 only).
        assert!(!merged.windows(2).any(|w| w[0] == 0xFF && w[1] == 0xE0));
    }

    #[test]
    fn split_recovers_each_band_exactly() {
        let (w, h) = (24, 16);
        let (_, streams) = band_streams(w, h);
        let merged = merge_band_streams(&streams).unwrap();
        let split = split_component_scans(&merged).unwrap().unwrap();
        assert_eq!(split.len(), 3);
        for (part, original) in split.iter().zip(&streams) {
            let a = decompress_8bit(part, w, h, 1).unwrap().pixels;
            let b = decompress_8bit(original, w, h, 1).unwrap().pixels;
            assert_eq!(a, b);
        }
    }

    #[test]
    fn split_ignores_interleaved_and_single_component_frames() {
        let (w, h) = (16, 16);
        let rgb: Vec<u8> = (0..w * h * 3).map(|i| i as u8).collect();
        let interleaved = compress_8bit(&rgb, w, h, 3, 90).unwrap();
        assert!(split_component_scans(&interleaved).unwrap().is_none());
        let gray = compress_8bit(&rgb[..w * h], w, h, 1, 90).unwrap();
        assert!(split_component_scans(&gray).unwrap().is_none());
        assert_eq!(parse(&interleaved).unwrap().components.len(), 3);
        assert_eq!(parse(&gray).unwrap().components.len(), 1);
    }

    #[test]
    fn split_orders_scans_by_frame_component() {
        // Scans may come in any order; components keep frame-header order.
        let (w, h) = (16, 8);
        let (_, streams) = band_streams(w, h);
        let mut parsed = parse(&merge_band_streams(&streams).unwrap()).unwrap();
        parsed.scans.swap(0, 2);
        let mut data = vec![0xFF, SOI];
        for seg in &parsed.pre_frame {
            seg.write(&mut data);
        }
        parsed.header.segment(&parsed.components).write(&mut data);
        for scan in &parsed.scans {
            scan.header.write(&mut data);
            data.extend_from_slice(&scan.data);
        }
        data.extend_from_slice(&[0xFF, EOI]);
        let split = split_component_scans(&data).unwrap().unwrap();
        for (part, original) in split.iter().zip(&streams) {
            let a = decompress_8bit(part, w, h, 1).unwrap().pixels;
            let b = decompress_8bit(original, w, h, 1).unwrap().pixels;
            assert_eq!(a, b);
        }
    }

    /// The Huffman tables of a DHT segment: (`Tc`, `Th`, counts and symbols).
    fn huffman_tables(body: &[u8]) -> Vec<(u8, u8, Vec<u8>)> {
        let mut tables = Vec::new();
        let mut i = 0;
        while i < body.len() {
            let n: usize = body[i + 1..i + 17].iter().map(|&c| c as usize).sum();
            tables.push((
                body[i] >> 4,
                body[i] & 0x0F,
                body[i + 1..i + 17 + n].to_vec(),
            ));
            i += 17 + n;
        }
        tables
    }

    fn dht(tables: &[(u8, u8, Vec<u8>)]) -> Segment {
        let mut body = Vec::new();
        for (tc, th, bytes) in tables {
            body.push((tc << 4) | th);
            body.extend_from_slice(bytes);
        }
        Segment { marker: DHT, body }
    }

    #[test]
    fn merge_restores_the_tables_each_scan_was_coded_with() {
        // Bands with Huffman tables A, B, A: band 1 codes with tables 1 but
        // redefines tables 0, so band 2's tables 0 must be defined again.
        let (w, h) = (16, 16);
        let (_, streams) = band_streams(w, h);
        let tables_of = |stream: &Stream| {
            stream
                .pre_frame
                .iter()
                .chain(&stream.scans[0].tables)
                .filter(|seg| seg.marker == DHT)
                .flat_map(|seg| huffman_tables(&seg.body))
                .collect::<Vec<_>>()
        };
        let mut b = parse(&streams[1]).unwrap();
        let own: Vec<_> = tables_of(&b)
            .into_iter()
            .map(|(tc, _, bytes)| (tc, 1, bytes))
            .collect();
        // Other valid tables for id 0: the chroma tables of a 3-band stream.
        let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i * 7) as u8).collect();
        let chroma: Vec<_> = tables_of(&parse(&compress_8bit(&rgb, w, h, 3, 90).unwrap()).unwrap())
            .into_iter()
            .filter(|&(_, th, _)| th == 1)
            .map(|(tc, _, bytes)| (tc, 0, bytes))
            .collect();
        assert_eq!(chroma.len(), 2);
        let keep = |seg: &Segment| seg.marker != DHT;
        b.pre_frame.retain(keep);
        b.scans[0].tables.retain(keep);
        b.pre_frame.push(dht(&[chroma, own].concat()));
        b.scans[0].header.body[2] = 0x11;
        let mut b_bytes = vec![0xFF, SOI];
        for seg in &b.pre_frame {
            seg.write(&mut b_bytes);
        }
        b.header.segment(&b.components).write(&mut b_bytes);
        for seg in &b.scans[0].tables {
            seg.write(&mut b_bytes);
        }
        b.scans[0].header.write(&mut b_bytes);
        b_bytes.extend_from_slice(&b.scans[0].data);
        b_bytes.extend_from_slice(&[0xFF, EOI]);
        assert_eq!(
            decompress_8bit(&b_bytes, w, h, 1).unwrap().pixels,
            decompress_8bit(&streams[1], w, h, 1).unwrap().pixels
        );

        let inputs = [streams[0].clone(), b_bytes, streams[2].clone()];
        let merged = merge_band_streams(&inputs).unwrap();
        let split = split_component_scans(&merged).unwrap().unwrap();
        for (part, original) in split.iter().zip(&inputs) {
            assert_eq!(
                decompress_8bit(part, w, h, 1).unwrap().pixels,
                decompress_8bit(original, w, h, 1).unwrap().pixels
            );
        }
    }

    #[test]
    fn merge_rejects_mismatched_sizes() {
        let a = compress_8bit(&plane(0, 16, 16), 16, 16, 1, 90).unwrap();
        let b = compress_8bit(&plane(0, 8, 16), 8, 16, 1, 90).unwrap();
        assert!(merge_band_streams(&[a, b]).is_err());
    }

    #[test]
    fn parse_rejects_truncated_streams() {
        let (_, streams) = band_streams(16, 16);
        let s = &streams[0];
        assert!(parse(&s[..20]).is_err());
        assert!(parse(&[0x00, 0x01]).is_err());
    }

    fn app6() -> NitfApp6 {
        NitfApp6 {
            imode: b'P',
            blocks_per_row: 300,
            blocks_per_column: 2,
            image_color: 1,
            image_bits: 7,
            stream_color: 2,
            stream_bits: 8,
            quality: 0,
        }
    }

    #[test]
    fn app6_segment_has_the_table_xv_layout() {
        // MIL-STD-188-198A Table XV: Lp = 25, then 23 bytes of fields.
        let mut seg = Vec::new();
        app6().segment().write(&mut seg);
        assert_eq!(
            seg,
            [
                0xFF, 0xE6, 0, 25, // APP6, Lp
                b'N', b'I', b'T', b'F', 0, // Identifier
                0x02, 0x00, // Version 2.00
                b'P', // IMODE
                0x01, 0x2C, // H = 300 blocks per row
                0x00, 0x02, // V = 2 blocks per column
                1,    // Image colour: RGB
                7,    // Image bits
                0,    // Image class: general purpose
                1,    // JPEG process: baseline sequential DCT, 8-bit
                0,    // Quality: no default tables
                2,    // Stream colour: YCbCr601
                8,    // Stream bits
                1, 1, // Horizontal and vertical filtering
                0, 0, // Flags
            ]
        );
        let twelve = NitfApp6 {
            stream_bits: 12,
            ..app6()
        };
        let body = twelve.segment().body;
        assert_eq!((body[15], body[18]), (4, 12), "extended process, 12 bits");
        let defaults = NitfApp6 {
            quality: 3,
            ..app6()
        };
        assert_eq!(defaults.segment().body[16], 3, "default tables Q3");
    }

    #[test]
    fn with_nitf_app6_replaces_every_application_segment() {
        let (w, h) = (16, 16);
        let jfif = compress_8bit(&plane(3, w, h), w, h, 1, 90).unwrap();
        assert_eq!(MarkerLayout::of(&jfif).markers()[1], APP0);
        // Add an APP1 and a COM before the frame header; only the APPn go.
        let mut extra = jfif[..2].to_vec();
        Segment {
            marker: 0xE1,
            body: b"Exif\0\0".to_vec(),
        }
        .write(&mut extra);
        Segment {
            marker: 0xFE,
            body: b"note".to_vec(),
        }
        .write(&mut extra);
        extra.extend_from_slice(&jfif[2..]);

        let out = with_nitf_app6(&extra, &app6()).unwrap();
        let layout = MarkerLayout::of(&out);
        let markers = layout.markers();
        assert_eq!(&markers[..2], &[SOI, APP6]);
        assert_eq!(
            markers
                .iter()
                .filter(|m| (APP0..=APP15).contains(m))
                .count(),
            1
        );
        assert!(markers.contains(&0xFE), "comments are kept");
        assert_eq!(layout.body(APP6).unwrap().len(), 23);
        assert_eq!(
            decompress_8bit(&out, w, h, 1).unwrap().pixels,
            decompress_8bit(&jfif, w, h, 1).unwrap().pixels
        );
        // Fill bytes before SOI are dropped; no SOI is an error.
        let mut filled = vec![0xFF, 0xFF];
        filled.extend_from_slice(&jfif);
        assert_eq!(
            with_nitf_app6(&filled, &app6()).unwrap(),
            with_nitf_app6(&jfif, &app6()).unwrap()
        );
        assert!(with_nitf_app6(&jfif[2..], &app6()).is_err());
    }

    #[test]
    fn with_nitf_app6_numbers_components_and_tables_as_table_v() {
        use crate::jpeg::ffi::compress_8bit_rgb_with_restarts;
        let (w, h) = (16, 16);
        let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i * 5) as u8).collect();
        let components = |stream: &[u8]| parse(stream).unwrap().components;
        let ids = |stream: &[u8]| -> Vec<u8> { components(stream).iter().map(|c| c.id).collect() };
        // libjpeg numbers gray 1, YCbCr 1, 2, 3, and RGB 'R', 'G', 'B'.
        let gray = compress_8bit(&rgb[..w * h], w, h, 1, 90).unwrap();
        let ycc = compress_8bit(&rgb, w, h, 3, 90).unwrap();
        let direct = compress_8bit_rgb_with_restarts(&rgb, w, h, 90, 1).unwrap();
        assert_eq!(ids(&gray), [1]);
        assert_eq!(ids(&ycc), [1, 2, 3]);
        assert_eq!(ids(&direct), *b"RGB");
        assert!(components(&direct)
            .iter()
            .all(|c| c.tq == 0 && c.sampling == 0x11));

        let out = |stream: &[u8], stream_color| {
            with_nitf_app6(
                stream,
                &NitfApp6 {
                    stream_color,
                    ..app6()
                },
            )
            .unwrap()
        };
        assert_eq!(ids(&out(&gray, 0)), [0]);
        let ycc_out = out(&ycc, 2);
        let tqs = |stream: &[u8]| -> Vec<u8> { components(stream).iter().map(|c| c.tq).collect() };
        assert_eq!(
            (ids(&ycc_out), tqs(&ycc_out)),
            (vec![0, 1, 2], vec![0, 1, 1])
        );
        let rgb_out = out(&direct, 1);
        assert_eq!(
            (ids(&rgb_out), tqs(&rgb_out)),
            (vec![0, 1, 2], vec![0, 1, 2])
        );
        let layout = MarkerLayout::of(&rgb_out);
        assert!(!layout.markers().contains(&APP14), "no Adobe segment");
        let sos = layout.body(SOS).unwrap();
        assert_eq!([sos[1], sos[3], sos[5]], [0, 1, 2]);
        // Each table is the one the component was coded with.
        let dqt = quant_tables(layout.body(DQT).unwrap()).unwrap();
        assert_eq!(dqt.len(), 3);
        assert!(dqt.iter().all(|t| t.2 == dqt[0].2));

        // Decoded with the colour space IREP records, the pixels are those of
        // the stream libjpeg wrote; left to guess, libjpeg takes ids 0, 1, 2
        // for YCbCr and transforms the RGB components.
        let decode = |stream: &[u8]| decompress_8bit(stream, w, h, 3).unwrap().pixels;
        assert_eq!(
            decode(&with_colour_transform(&rgb_out, false)),
            decode(&direct)
        );
        assert_ne!(decode(&rgb_out), decode(&direct));
        assert_eq!(decode(&with_colour_transform(&ycc_out, true)), decode(&ycc));
        // The JFIF marker of the YCbCr stream is replaced, not overruled.
        let forced = with_colour_transform(&ycc, false);
        assert!(!MarkerLayout::of(&forced).markers().contains(&APP0));
        assert_ne!(decode(&forced), decode(&ycc));
    }

    #[test]
    fn with_colour_transform_passes_damaged_streams_through() {
        let (w, h) = (16, 16);
        let ycc = compress_8bit(&plane(9, w * 3, h), w, h, 3, 90).unwrap();
        let truncated = &ycc[..ycc.len() - 40];
        let out = with_colour_transform(truncated, true);
        assert!(out.ends_with(&truncated[truncated.len() - 20..]));
        assert_eq!(with_colour_transform(&[1, 2, 3], true), [1, 2, 3]);
    }

    #[test]
    fn merge_and_split_keep_restart_intervals() {
        // Band streams with a restart interval of one MCU row merge into one
        // frame whose DRI applies to every scan, and split back exactly.
        let (w, h) = (40, 32);
        let planes: Vec<_> = (0..3).map(|b| plane(b * 70, w, h)).collect();
        let streams: Vec<_> = planes
            .iter()
            .map(|p| compress_8bit_with_restarts(p, w, h, 1, 90, 1).unwrap())
            .collect();
        let merged = merge_band_streams(&streams).unwrap();
        let layout = MarkerLayout::of(&merged);
        assert_eq!(layout.restart_interval(), Some(5)); // 40 / 8 MCUs per row
        assert_eq!(layout.markers().iter().filter(|&&m| m == DRI).count(), 1);
        assert_eq!(layout.restarts_per_scan, vec![3, 3, 3]); // 4 rows, 3 RSTn
        let split = split_component_scans(&merged).unwrap().unwrap();
        for (part, p) in split.iter().zip(&planes) {
            let a = decompress_8bit(part, w, h, 1).unwrap().pixels;
            let b = decompress_8bit(&compress_8bit(p, w, h, 1, 90).unwrap(), w, h, 1)
                .unwrap()
                .pixels;
            assert_eq!(a, b);
        }
        // An APP6 segment ahead of the frame does not get in the way.
        let with_app6 = with_nitf_app6(&merged, &app6()).unwrap();
        let split_app6 = split_component_scans(&with_app6).unwrap().unwrap();
        assert_eq!(split, split_app6);
    }

    fn gray_defaults(level: usize) -> DefaultTables<'static> {
        DefaultTables::gray8(level as u8)
    }

    fn gray_stream_with_tables(level: usize, w: usize, h: usize) -> (Vec<u8>, Vec<u8>) {
        use crate::jpeg::ffi::{compress_gray_8bit_with_tables, GrayTables};
        let t = gray_defaults(level);
        let p = plane(9, w, h);
        let stream = compress_gray_8bit_with_tables(
            &p,
            w,
            h,
            &GrayTables {
                quant_zigzag: t.quant_zigzag,
                dc: t.dc,
                ac: t.ac,
            },
            1,
        )
        .unwrap();
        (p, stream)
    }

    #[test]
    fn default_tables_are_supplied_to_a_stream_without_them() {
        // MIL-STD-188-198A §5.2.5.1, §5.2.5.2: a stream that leaves its tables
        // out is decoded with the defaults; it then decodes as it was coded.
        let (w, h) = (24, 16);
        let (_, stream) = gray_stream_with_tables(2, w, h);
        let bare = without_tables(&stream);
        let layout = MarkerLayout::of(&bare);
        assert!(!layout.markers().contains(&DQT) && !layout.markers().contains(&DHT));
        assert!(
            decompress_8bit(&bare, w, h, 1).is_err(),
            "libjpeg cannot decode without the quantization table"
        );

        let supplied = with_default_tables(&bare, &gray_defaults(2));
        let layout = MarkerLayout::of(&supplied);
        assert_eq!(&layout.markers()[..3], &[SOI, DQT, DHT]);
        let dqt = layout.body(DQT).unwrap();
        assert_eq!(dqt[0], 0x00, "8-bit table 0");
        assert_eq!(&dqt[1..], &crate::jpeg::comrat::GRAY8_QUANT_TABLES[1][..]);
        let want = decompress_8bit(&stream, w, h, 1).unwrap().pixels;
        let got = decompress_8bit(&supplied, w, h, 1).unwrap().pixels;
        assert_eq!(got, want);
    }

    #[test]
    fn tables_a_stream_defines_take_precedence() {
        // A stream with its own tables is passed through unchanged; one that
        // lacks only some gets only those.
        let (w, h) = (16, 16);
        let (_, stream) = gray_stream_with_tables(4, w, h);
        assert_eq!(with_default_tables(&stream, &gray_defaults(1)), stream);

        let mut parsed = parse(&stream).unwrap();
        parsed.pre_frame.retain(|seg| seg.marker != DHT);
        let mut no_huffman = vec![0xFF, SOI];
        parsed.write_after_soi(&mut no_huffman);
        let supplied = with_default_tables(&no_huffman, &gray_defaults(1));
        let layout = MarkerLayout::of(&supplied);
        assert_eq!(layout.markers().iter().filter(|&&m| m == DQT).count(), 1);
        assert_eq!(
            &layout.body(DQT).unwrap()[1..],
            &crate::jpeg::comrat::GRAY8_QUANT_TABLES[3][..],
            "the stream's own table, not Q1"
        );
        assert_eq!(
            decompress_8bit(&supplied, w, h, 1).unwrap().pixels,
            decompress_8bit(&stream, w, h, 1).unwrap().pixels
        );

        // A stream that does not parse is left for libjpeg to report.
        assert_eq!(
            with_default_tables(&[0xFF, 0xD8, 0x00], &gray_defaults(1)),
            [0xFF, 0xD8, 0x00]
        );
    }
}
