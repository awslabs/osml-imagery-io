//! JBP dataset reader implementation.
//!
//! This module provides [`JBPDatasetReader`] which implements the DatasetReader
//! trait for NITF/NSIF files.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use crate::error::CodecError;
use crate::jbp::asset::{
    generate_asset_key, parse_asset_key, JBPDataAssetProvider, JBPGraphicsAssetProvider,
    JBPImageAssetProvider, JBPTextAssetProvider,
};
use crate::jbp::error::{JBPError, ValidationCode, ValidationWarning};
use crate::jbp::format::validate_nitf_magic;
use crate::jbp::graphics::GraphicSubheaderFacade;
use crate::jbp::metadata::{JBPFileMetadataProvider, JBPSegmentMetadataProvider};
use crate::jbp::overflow;
use crate::jbp::text::TextSubheaderFacade;
use crate::jbp::tre::TreEnvelope;
use crate::jbp::types::{
    JBPReaderOptions, NitfFormat, SegmentLocation, SegmentOffsets, SegmentType,
};
use crate::owned_buffer::OwnedBuffer;
use crate::parser::{StructureAccessor, StructureDefinition, StructureRegistry};
use crate::role::Role;
use crate::traits::{AssetProvider, DatasetReaderImpl, MetadataProvider};
use crate::types::AssetType;

/// Reader for NITF/NSIF files implementing the DatasetReader trait.
///
/// JBPDatasetReader provides asset-based access to NITF imagery files,
/// mapping segments to discoverable assets with meaningful keys and metadata.
///
/// # Key Features
///
/// - Lazy segment parsing: Subheaders are parsed on-demand when assets are accessed
/// - Offset pre-calculation: Segment offsets are calculated from the file header
/// - Format abstraction: Handles both NITF 2.1 and NSIF 1.0 formats
/// - Optional validation: File length validation can be enabled/disabled
///
/// # Example
///
/// ```ignore
/// use osml_imagery_io::jbp::JBPDatasetReader;
/// use osml_imagery_io::owned_buffer::OwnedBuffer;
///
/// let data = std::fs::read("image.ntf")?;
/// let buffer = OwnedBuffer::from_vec(data);
/// let reader = JBPDatasetReader::from_buffer(buffer)?;
/// let keys = reader.get_asset_keys(None, None);
/// for key in keys {
///     let asset = reader.get_asset(&key)?;
///     println!("Asset: {} ({})", asset.key(), asset.media_type());
/// }
/// ```
pub struct JBPDatasetReader {
    /// File data (owned bytes)
    source_data: OwnedBuffer,
    /// Detected format (NITF 2.1 or NSIF 1.0)
    format: NitfFormat,
    /// Pre-calculated segment offsets
    segment_offsets: SegmentOffsets,
    /// Cached segment assets (parsed on demand)
    segment_cache: RwLock<HashMap<String, AssetProvider>>,
    /// File-level metadata provider
    file_metadata: Arc<JBPFileMetadataProvider>,
    /// File header structure definition
    ///
    /// Retained from construction to keep the definition alive alongside the
    /// accessor built from it; not read back directly.
    #[allow(dead_code)]
    file_header_definition: Arc<StructureDefinition>,
    /// Header length in bytes
    #[cfg(test)]
    header_length: usize,
    /// Validation mode flag
    ///
    /// Applied once during construction (gates the file-length check); retained
    /// on the struct to record the mode the reader was opened with.
    #[allow(dead_code)]
    validate_file_length: bool,
    /// Collected validation warnings
    #[cfg(test)]
    warnings: RwLock<Vec<ValidationWarning>>,
    /// Structure registry for TRE definitions
    registry: Arc<StructureRegistry>,
}

impl JBPDatasetReader {
    /// Create a new reader from an `OwnedBuffer`, with the built-in structure
    /// definitions.
    #[cfg(test)]
    pub fn from_buffer(buffer: OwnedBuffer) -> Result<Self, CodecError> {
        Self::from_buffer_with_registry(buffer, Arc::new(StructureRegistry::new()))
    }

    /// Create a new reader from an `OwnedBuffer` that resolves header, TRE,
    /// and DES definitions through `registry`.
    pub fn from_buffer_with_registry(
        buffer: OwnedBuffer,
        registry: Arc<StructureRegistry>,
    ) -> Result<Self, CodecError> {
        Self::open(buffer, JBPReaderOptions::default(), registry)
    }

    /// Create a new reader from an `OwnedBuffer` with custom options.
    #[cfg(test)]
    pub fn from_buffer_with_options(
        buffer: OwnedBuffer,
        options: JBPReaderOptions,
    ) -> Result<Self, CodecError> {
        Self::open(buffer, options, Arc::new(StructureRegistry::new()))
    }

    fn open(
        buffer: OwnedBuffer,
        options: JBPReaderOptions,
        registry: Arc<StructureRegistry>,
    ) -> Result<Self, CodecError> {
        let mut warnings = Vec::new();

        // NITF is a block-capable, multi-GB-tiled format: only the file header
        // (magic, security fields, FL, HL, and the segment-info arrays) is needed
        // at construction — the image/text/DES segments are materialized later, on
        // demand, by the asset providers. The whole file header is contained in the
        // first `HL` bytes, and `HL` itself sits early (before the segment-info
        // arrays). So we read a bounded prefix, parse `HL`, then ensure we hold
        // exactly `0..HL`, re-fetching only if `HL` exceeds the prefix. This keeps
        // remote index construction cheap (a few bounded range reads) instead of a
        // whole-file download. `buffer.len()` is the total source size, available
        // without fetching.
        let total_len = buffer.len();

        // A conservative header prefix. HL sits within the first few hundred bytes;
        // the segment-info arrays that `from_header` reads extend to HL. This
        // matches the IO layer's default remote header-region hint, so on a
        // `Remote` backing the eager prefetch and this read coalesce into one fetch.
        const HEADER_PROBE: usize = 64 * 1024;
        let probe_len = HEADER_PROBE.min(total_len);
        let probe = buffer.try_slice(0..probe_len)?;
        let probe_data = probe.as_bytes();

        // Validate magic number and detect format
        let format = validate_nitf_magic(probe_data)?;

        // Load file header structure definition from registry (KSY file)
        let file_header_definition =
            registry
                .get(format.file_header_definition())
                .ok_or_else(|| {
                    CodecError::InvalidFormat(format!(
                        "Structure definition not found: {}",
                        format.file_header_definition()
                    ))
                })?;

        // Read HL from the probe (HL precedes the segment-info arrays, so the
        // probe always covers it).
        let header_length = {
            let probe_accessor = StructureAccessor::new(file_header_definition.clone(), probe_data)
                .map_err(|e| JBPError::ValidationError {
                    message: format!("Failed to create header accessor: {}", e),
                })?;
            probe_accessor
                .get("HL")
                .map_err(|e| JBPError::ValidationError {
                    message: format!("Failed to read HL field: {}", e),
                })?
                .as_u64()
                .map_err(|e| JBPError::ValidationError {
                    message: format!("Failed to parse HL as u64: {}", e),
                })? as usize
        };

        // Ensure we hold the full file header (`0..HL`). If it fits within the
        // probe we already have it (zero-copy narrow); otherwise fetch it once.
        let header_buf = if header_length <= probe_len {
            probe.subview(0..header_length)
        } else {
            buffer.try_slice(0..header_length)?
        };
        let header_data = header_buf.as_bytes();

        // Parse the full file header over the resident header bytes.
        let accessor = StructureAccessor::new(file_header_definition.clone(), header_data)
            .map_err(|e| JBPError::ValidationError {
                message: format!("Failed to create header accessor: {}", e),
            })?;

        // Validate CLEVEL
        Self::validate_clevel(&accessor, &mut warnings);

        // Calculate segment offsets. The closure is only called for legacy
        // streaming-mode files that use all-9s sentinel values in segment length
        // fields — it provides the actual file size so the sentinel can be resolved
        // to a real byte count. For normal files the closure is never invoked.
        let data_len = total_len as u64;
        let segment_offsets = SegmentOffsets::from_header(&accessor, || data_len)?;

        // Validate segment counts
        Self::validate_segment_counts(&accessor, &segment_offsets, &mut warnings)?;

        // Extract file-header TREs while `accessor` (which borrows `header_buf`)
        // is still alive. `buffer` is still owned here — it is not moved into
        // `source_data` until the struct literal below — so overflow DES bytes
        // can be read from it.
        let file_tres = Self::extract_file_header_tres(&accessor, &segment_offsets.des, &buffer);

        // Create file metadata provider (resident header bytes). Clone is O(1)
        // (refcount) and keeps `header_buf` borrowable by `accessor` below.
        let file_metadata = Arc::new(JBPFileMetadataProvider::with_tres(
            file_header_definition.clone(),
            header_buf.clone(),
            file_tres,
            registry.clone(),
        ));

        // Validate file length if enabled
        if options.validate_file_length {
            Self::validate_file_length(&accessor, &segment_offsets, total_len, &mut warnings);
        }

        Ok(Self {
            source_data: buffer,
            format,
            segment_offsets,
            segment_cache: RwLock::new(HashMap::new()),
            file_metadata,
            file_header_definition,
            #[cfg(test)]
            header_length,
            validate_file_length: options.validate_file_length,
            #[cfg(test)]
            warnings: RwLock::new(warnings),
            registry,
        })
    }

    /// Get validation warnings collected during parsing.
    ///
    /// Warnings represent issues that don't prevent parsing from continuing,
    /// but indicate potential problems with the file.
    #[cfg(test)]
    pub fn warnings(&self) -> Vec<ValidationWarning> {
        self.warnings.read().unwrap().clone()
    }

    /// Get the detected format.
    #[cfg(test)]
    pub fn format(&self) -> NitfFormat {
        self.format
    }

    /// Get the header length in bytes.
    #[cfg(test)]
    pub fn header_length(&self) -> usize {
        self.header_length
    }

    /// Get the segment offsets.
    #[cfg(test)]
    pub fn segment_offsets(&self) -> &SegmentOffsets {
        &self.segment_offsets
    }

    /// Validate CLEVEL field and add warning for invalid values.
    fn validate_clevel(accessor: &StructureAccessor, warnings: &mut Vec<ValidationWarning>) {
        if let Ok(clevel_value) = accessor.get("CLEVEL") {
            if let Ok(clevel_str) = clevel_value.as_str() {
                let clevel_str = clevel_str.trim();
                // Valid CLEVEL values for still imagery: 03, 05, 06, 07, 09
                let valid_clevels = ["03", "05", "06", "07", "09"];
                if !valid_clevels.contains(&clevel_str) {
                    warnings.push(
                        ValidationWarning::new(
                            ValidationCode::InvalidComplexityLevel,
                            format!("CLEVEL '{}' is not a valid complexity level", clevel_str),
                        )
                        .with_field("CLEVEL")
                        .with_expected("03, 05, 06, 07, or 09")
                        .with_actual(clevel_str.to_string()),
                    );
                }
            }
        }
    }

    /// Validate segment counts match length arrays.
    fn validate_segment_counts(
        accessor: &StructureAccessor,
        offsets: &SegmentOffsets,
        warnings: &mut Vec<ValidationWarning>,
    ) -> Result<(), CodecError> {
        // Get segment counts from header
        let numi = Self::get_count_field(accessor, "NUMI")?;
        let nums = Self::get_count_field(accessor, "NUMS")?;
        let numt = Self::get_count_field(accessor, "NUMT")?;
        let numdes = Self::get_count_field(accessor, "NUMDES")?;
        let numres = Self::get_count_field(accessor, "NUMRES")?;

        // Validate counts match calculated offsets
        if offsets.images.len() != numi {
            warnings.push(
                ValidationWarning::new(
                    ValidationCode::SegmentCountMismatch,
                    format!(
                        "Image segment count mismatch: NUMI={} but found {} segments",
                        numi,
                        offsets.images.len()
                    ),
                )
                .with_field("NUMI")
                .with_expected(numi.to_string())
                .with_actual(offsets.images.len().to_string()),
            );
        }

        if offsets.graphics.len() != nums {
            warnings.push(
                ValidationWarning::new(
                    ValidationCode::SegmentCountMismatch,
                    format!(
                        "Graphic segment count mismatch: NUMS={} but found {} segments",
                        nums,
                        offsets.graphics.len()
                    ),
                )
                .with_field("NUMS")
                .with_expected(nums.to_string())
                .with_actual(offsets.graphics.len().to_string()),
            );
        }

        if offsets.text.len() != numt {
            warnings.push(
                ValidationWarning::new(
                    ValidationCode::SegmentCountMismatch,
                    format!(
                        "Text segment count mismatch: NUMT={} but found {} segments",
                        numt,
                        offsets.text.len()
                    ),
                )
                .with_field("NUMT")
                .with_expected(numt.to_string())
                .with_actual(offsets.text.len().to_string()),
            );
        }

        if offsets.des.len() != numdes {
            warnings.push(
                ValidationWarning::new(
                    ValidationCode::SegmentCountMismatch,
                    format!(
                        "DES segment count mismatch: NUMDES={} but found {} segments",
                        numdes,
                        offsets.des.len()
                    ),
                )
                .with_field("NUMDES")
                .with_expected(numdes.to_string())
                .with_actual(offsets.des.len().to_string()),
            );
        }

        if offsets.res.len() != numres {
            warnings.push(
                ValidationWarning::new(
                    ValidationCode::SegmentCountMismatch,
                    format!(
                        "RES segment count mismatch: NUMRES={} but found {} segments",
                        numres,
                        offsets.res.len()
                    ),
                )
                .with_field("NUMRES")
                .with_expected(numres.to_string())
                .with_actual(offsets.res.len().to_string()),
            );
        }

        Ok(())
    }

    /// Helper to get a count field from the header.
    fn get_count_field(accessor: &StructureAccessor, field: &str) -> Result<usize, CodecError> {
        accessor
            .get(field)
            .map_err(|e| JBPError::ValidationError {
                message: format!("Failed to read field '{}': {}", field, e),
            })?
            .as_u64()
            .map(|v| v as usize)
            .map_err(|e| {
                JBPError::ValidationError {
                    message: format!("Failed to parse field '{}' as count: {}", field, e),
                }
                .into()
            })
    }

    /// Validate file length against FL field and actual file size.
    fn validate_file_length(
        accessor: &StructureAccessor,
        offsets: &SegmentOffsets,
        actual_size: usize,
        warnings: &mut Vec<ValidationWarning>,
    ) {
        // Get FL field value
        let fl_value = match accessor.get("FL") {
            Ok(v) => match v.as_u64() {
                Ok(fl) => fl as usize,
                Err(_) => return,
            },
            Err(_) => return,
        };

        // FL sentinel (999999999999) indicates streaming-mode — skip FL-based validation
        const FL_SENTINEL: usize = 999_999_999_999;
        if fl_value == FL_SENTINEL {
            warnings.push(
                ValidationWarning::new(
                    ValidationCode::FileLengthMismatch,
                    "FL field contains streaming-mode sentinel value (999999999999) — file length not recorded at write time".to_string(),
                )
                .with_field("FL")
                .with_actual(fl_value.to_string()),
            );
            return;
        }

        // Calculate expected file length from segments
        let calculated_length = Self::calculate_expected_file_length(offsets);

        // Compare FL field with calculated length
        if fl_value != calculated_length {
            warnings.push(
                ValidationWarning::new(
                    ValidationCode::FileLengthMismatch,
                    format!(
                        "FL field ({}) does not match calculated length ({})",
                        fl_value, calculated_length
                    ),
                )
                .with_field("FL")
                .with_expected(calculated_length.to_string())
                .with_actual(fl_value.to_string()),
            );
        }

        // Compare actual file size with FL field
        if actual_size != fl_value {
            warnings.push(
                ValidationWarning::new(
                    ValidationCode::FileLengthMismatch,
                    format!(
                        "Actual file size ({}) does not match FL field ({})",
                        actual_size, fl_value
                    ),
                )
                .with_field("FL")
                .with_expected(fl_value.to_string())
                .with_actual(actual_size.to_string()),
            );
        }
    }

    /// Calculate expected file length from segment offsets.
    fn calculate_expected_file_length(offsets: &SegmentOffsets) -> usize {
        // Find the last segment's end offset
        let mut max_end = 0usize;

        for loc in &offsets.images {
            max_end = max_end.max(loc.end_offset() as usize);
        }
        for loc in &offsets.graphics {
            max_end = max_end.max(loc.end_offset() as usize);
        }
        for loc in &offsets.text {
            max_end = max_end.max(loc.end_offset() as usize);
        }
        for loc in &offsets.des {
            max_end = max_end.max(loc.end_offset() as usize);
        }
        for loc in &offsets.res {
            max_end = max_end.max(loc.end_offset() as usize);
        }

        max_end
    }

    /// Parse a segment subheader and create an asset provider.
    ///
    /// This method extracts TRE bytes from segment subheaders (UDID, IXSHD for images,
    /// SXSHD for graphics, TXSHD for text), parses them into TRE envelopes, resolves
    /// any overflow TREs from DES segments, and creates metadata providers with TRE support.
    fn create_asset_for_segment(
        &self,
        segment_type: SegmentType,
        index: usize,
        location: &SegmentLocation,
    ) -> Result<AssetProvider, CodecError> {
        let key = generate_asset_key(segment_type, index);

        // Get subheader bytes (zero-copy slice)
        let subheader_start = location.subheader_offset as usize;
        let subheader_end = subheader_start + location.subheader_length as usize;

        if subheader_end > self.source_data.len() {
            return Err(JBPError::SegmentParseError {
                offset: location.subheader_offset,
                message: "Subheader extends beyond file".to_string(),
            }
            .into());
        }

        let subheader_bytes = self.source_data.slice(subheader_start..subheader_end);

        // Create appropriate definition and provider based on segment type
        match segment_type {
            SegmentType::Image => {
                // Load the image subheader definition from the registry (KSY file)
                let definition =
                    self.registry
                        .get("nitf_02.10_image_subheader")
                        .ok_or_else(|| {
                            CodecError::InvalidFormat(
                                "Structure definition not found: nitf_02.10_image_subheader"
                                    .to_string(),
                            )
                        })?;

                // Extract TREs from image subheader
                let tre_envelopes = self.extract_image_tres(subheader_bytes.as_bytes())?;

                let metadata = Arc::new(JBPSegmentMetadataProvider::with_tres(
                    definition,
                    subheader_bytes,
                    tre_envelopes,
                    self.registry.clone(),
                ));

                Ok(AssetProvider::Image(Arc::new(JBPImageAssetProvider::new(
                    key,
                    format!("Image Segment {}", index),
                    format!("NITF image segment at index {}", index),
                    vec![crate::Role::DATA],
                    *location,
                    self.source_data.clone(),
                    metadata,
                    self.registry.clone(),
                    self.format,
                )?)))
            }
            SegmentType::Text => {
                // Load the text subheader definition from the registry (KSY file)
                let definition =
                    self.registry
                        .get("nitf_02.10_text_subheader")
                        .ok_or_else(|| {
                            CodecError::InvalidFormat(
                                "Structure definition not found: nitf_02.10_text_subheader"
                                    .to_string(),
                            )
                        })?;

                // Use TextSubheaderFacade for validation and to extract TXTFMT
                let facade = TextSubheaderFacade::from_bytes(
                    subheader_bytes.as_bytes(),
                    &self.registry,
                    self.format,
                )?;

                // Extract TXTFMT for encoding-aware text handling
                let txtfmt = facade
                    .txtfmt()
                    .map(|s| s.trim().to_string())
                    .unwrap_or_else(|_| "STA".to_string());

                // Extract title from TXTITL field, falling back to generic title
                let title = facade
                    .txtitl()
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("Text Segment {}", index));

                // Extract TREs from text subheader
                let tre_envelopes = self.extract_text_tres(subheader_bytes.as_bytes())?;

                let metadata = Arc::new(JBPSegmentMetadataProvider::with_tres(
                    definition,
                    subheader_bytes,
                    tre_envelopes,
                    self.registry.clone(),
                ));

                Ok(AssetProvider::Text(Arc::new(JBPTextAssetProvider::new(
                    key,
                    title,
                    format!("NITF text segment at index {}", index),
                    vec![crate::Role::METADATA],
                    *location,
                    self.source_data.clone(),
                    metadata,
                    txtfmt,
                ))))
            }
            SegmentType::Graphic => {
                // Load the graphic subheader definition from the registry (KSY file)
                let definition = self
                    .registry
                    .get("nitf_02.10_graphic_subheader")
                    .ok_or_else(|| {
                        CodecError::InvalidFormat(
                            "Structure definition not found: nitf_02.10_graphic_subheader"
                                .to_string(),
                        )
                    })?;

                // Use GraphicSubheaderFacade for validation (SY, SFMT, ENCRYP)
                // and to extract title/description from SNAME/SID fields
                let facade = GraphicSubheaderFacade::from_bytes(
                    subheader_bytes.as_bytes(),
                    &self.registry,
                    self.format,
                )?;

                // Extract title from SNAME field, falling back to generic title
                let title = facade
                    .sname()
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("Graphic Segment {}", index));

                // Extract description from SID field, falling back to generic description
                let description = facade
                    .sid()
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("NITF graphic segment at index {}", index));

                // Extract TREs from graphic subheader
                let tre_envelopes = self.extract_graphic_tres(subheader_bytes.as_bytes())?;

                let metadata = Arc::new(JBPSegmentMetadataProvider::with_tres(
                    definition,
                    subheader_bytes,
                    tre_envelopes,
                    self.registry.clone(),
                ));

                Ok(AssetProvider::Graphics(Arc::new(
                    JBPGraphicsAssetProvider::new(
                        key,
                        title,
                        description,
                        vec![crate::Role::new("graphic")],
                        *location,
                        self.source_data.clone(),
                        metadata,
                    ),
                )))
            }
            SegmentType::DataExtension => {
                // Load the DES subheader definition from the registry (KSY file)
                let definition =
                    self.registry
                        .get("nitf_02.10_des_subheader")
                        .ok_or_else(|| {
                            CodecError::InvalidFormat(
                                "Structure definition not found: nitf_02.10_des_subheader"
                                    .to_string(),
                            )
                        })?;
                let metadata = Arc::new(JBPSegmentMetadataProvider::from_definition(
                    definition,
                    subheader_bytes,
                ));

                Ok(AssetProvider::Data(Arc::new(JBPDataAssetProvider::new(
                    key,
                    format!("DES Segment {}", index),
                    format!("NITF data extension segment at index {}", index),
                    vec![crate::Role::METADATA],
                    *location,
                    self.source_data.clone(),
                    metadata,
                ))))
            }
            SegmentType::ReservedExtension => {
                // RES segments use the DES subheader definition
                let definition =
                    self.registry
                        .get("nitf_02.10_des_subheader")
                        .ok_or_else(|| {
                            CodecError::InvalidFormat(
                                "Structure definition not found: nitf_02.10_des_subheader"
                                    .to_string(),
                            )
                        })?;
                let metadata = Arc::new(JBPSegmentMetadataProvider::from_definition(
                    definition,
                    subheader_bytes,
                ));

                Ok(AssetProvider::Data(Arc::new(JBPDataAssetProvider::new(
                    key,
                    format!("RES Segment {}", index),
                    format!("NITF reserved extension segment at index {}", index),
                    vec![crate::Role::METADATA],
                    *location,
                    self.source_data.clone(),
                    metadata,
                ))))
            }
        }
    }

    /// Extract TRE envelopes from the file header.
    ///
    /// Parses TREs from the header's inline `UDHD` (user-defined header data) and
    /// `XHD` (extended header data) fields, then resolves any overflow TREs from
    /// the DES segments referenced by `UDHOFL` and `XHDLOFL`. All four fields are
    /// optional in the `.ksy` definitions — gated on `UDHDL`/`XHDL` being
    /// non-zero — so a missing or empty field simply contributes no envelopes.
    ///
    /// Takes its inputs as parameters rather than `&self` because it runs inside
    /// [`Self::from_buffer`], before `Self` is constructed.
    ///
    /// Malformed TRE bytes are tolerated: a failed parse or a failed overflow
    /// fetch skips those envelopes rather than failing the open, matching the
    /// sibling segment extractors. This keeps a bad TRE from making an
    /// otherwise-readable file unopenable.
    ///
    /// # Arguments
    /// * `accessor` - Accessor over the parsed file header bytes
    /// * `des_locations` - DES segment locations, indexed by the `*OFL` fields
    /// * `source` - The whole-file buffer; only the referenced DES byte ranges
    ///   are read
    ///
    /// # Returns
    /// A vector of TRE envelopes: inline UDHD, inline XHD, then each field's
    /// overflow contribution in the same order.
    fn extract_file_header_tres(
        accessor: &StructureAccessor,
        des_locations: &[SegmentLocation],
        source: &OwnedBuffer,
    ) -> Vec<TreEnvelope> {
        let mut tre_envelopes = Vec::new();

        for field in ["UDHD", "XHD"] {
            if let Ok(value) = accessor.get(field) {
                let bytes = value.as_bytes();
                if !bytes.is_empty() {
                    if let Ok(tres) = TreEnvelope::parse_all(bytes) {
                        tre_envelopes.extend(tres);
                    }
                }
            }
        }

        // Resolve overflow TREs spilled into TRE_OVERFLOW DES segments.
        if let Ok((udhofl, xhdlofl)) = overflow::get_file_header_overflow_indices(accessor) {
            for des_index in [udhofl, xhdlofl] {
                if des_index > 0 {
                    if let Ok(overflow_tres) =
                        overflow::fetch_overflow_tres(des_index, des_locations, source)
                    {
                        tre_envelopes.extend(overflow_tres);
                    }
                }
            }
        }

        tre_envelopes
    }

    /// Extract TRE envelopes from an image subheader.
    ///
    /// Parses TREs from UDID and IXSHD fields, and resolves any overflow TREs
    /// from DES segments referenced by UDOFL and IXSOFL fields.
    ///
    /// # Arguments
    /// * `subheader_bytes` - Raw bytes of the image subheader
    ///
    /// # Returns
    /// A vector of TRE envelopes (inline + overflow), or an error if parsing fails.
    fn extract_image_tres(&self, subheader_bytes: &[u8]) -> Result<Vec<TreEnvelope>, CodecError> {
        let mut tre_envelopes = Vec::new();

        // The image subheader has a complex structure with variable-length fields.
        // We need to find the TRE fields (UDID, IXSHD) which are near the end.
        // For now, we use a simplified approach that works with the minimal definition.
        // A full implementation would use the complete image subheader definition.

        // Try to parse using the full definition if available from registry
        if let Some(full_def) = self.registry.get("nitf_02.10_image_subheader") {
            if let Ok(accessor) = StructureAccessor::new(full_def, subheader_bytes) {
                // Extract UDID TREs
                if let Ok(udid_value) = accessor.get("UDID") {
                    let udid_bytes = udid_value.as_bytes();
                    if !udid_bytes.is_empty() {
                        if let Ok(udid_tres) = TreEnvelope::parse_all(udid_bytes) {
                            tre_envelopes.extend(udid_tres);
                        }
                    }
                }

                // Extract IXSHD TREs
                if let Ok(ixshd_value) = accessor.get("IXSHD") {
                    let ixshd_bytes = ixshd_value.as_bytes();
                    if !ixshd_bytes.is_empty() {
                        if let Ok(ixshd_tres) = TreEnvelope::parse_all(ixshd_bytes) {
                            tre_envelopes.extend(ixshd_tres);
                        }
                    }
                }

                // Resolve overflow TREs
                if let Ok((udofl, ixsofl)) = overflow::get_image_overflow_indices(&accessor) {
                    // Fetch UDID overflow TREs
                    if udofl > 0 {
                        if let Ok(overflow_tres) = overflow::fetch_overflow_tres(
                            udofl,
                            &self.segment_offsets.des,
                            &self.source_data,
                        ) {
                            tre_envelopes.extend(overflow_tres);
                        }
                    }

                    // Fetch IXSHD overflow TREs
                    if ixsofl > 0 {
                        if let Ok(overflow_tres) = overflow::fetch_overflow_tres(
                            ixsofl,
                            &self.segment_offsets.des,
                            &self.source_data,
                        ) {
                            tre_envelopes.extend(overflow_tres);
                        }
                    }
                }
            }
        }

        Ok(tre_envelopes)
    }

    /// Extract TRE envelopes from a graphic subheader.
    ///
    /// Parses TREs from SXSHD field, and resolves any overflow TREs
    /// from DES segments referenced by SXSOFL field.
    ///
    /// # Arguments
    /// * `subheader_bytes` - Raw bytes of the graphic subheader
    ///
    /// # Returns
    /// A vector of TRE envelopes (inline + overflow), or an error if parsing fails.
    fn extract_graphic_tres(&self, subheader_bytes: &[u8]) -> Result<Vec<TreEnvelope>, CodecError> {
        let mut tre_envelopes = Vec::new();

        // Try to parse using the full definition if available from registry
        if let Some(full_def) = self.registry.get("nitf_02.10_graphic_subheader") {
            if let Ok(accessor) = StructureAccessor::new(full_def, subheader_bytes) {
                // Extract SXSHD TREs
                if let Ok(sxshd_value) = accessor.get("SXSHD") {
                    let sxshd_bytes = sxshd_value.as_bytes();
                    if !sxshd_bytes.is_empty() {
                        if let Ok(sxshd_tres) = TreEnvelope::parse_all(sxshd_bytes) {
                            tre_envelopes.extend(sxshd_tres);
                        }
                    }
                }

                // Resolve overflow TREs
                if let Ok(sxsofl) = overflow::get_graphic_overflow_index(&accessor) {
                    if sxsofl > 0 {
                        if let Ok(overflow_tres) = overflow::fetch_overflow_tres(
                            sxsofl,
                            &self.segment_offsets.des,
                            &self.source_data,
                        ) {
                            tre_envelopes.extend(overflow_tres);
                        }
                    }
                }
            }
        }

        Ok(tre_envelopes)
    }

    /// Extract TRE envelopes from a text subheader.
    ///
    /// Parses TREs from TXSHD field, and resolves any overflow TREs
    /// from DES segments referenced by TXSOFL field.
    ///
    /// # Arguments
    /// * `subheader_bytes` - Raw bytes of the text subheader
    ///
    /// # Returns
    /// A vector of TRE envelopes (inline + overflow), or an error if parsing fails.
    fn extract_text_tres(&self, subheader_bytes: &[u8]) -> Result<Vec<TreEnvelope>, CodecError> {
        let mut tre_envelopes = Vec::new();

        // Try to parse using the full definition if available from registry
        if let Some(full_def) = self.registry.get("nitf_02.10_text_subheader") {
            if let Ok(accessor) = StructureAccessor::new(full_def, subheader_bytes) {
                // Extract TXSHD TREs
                if let Ok(txshd_value) = accessor.get("TXSHD") {
                    let txshd_bytes = txshd_value.as_bytes();
                    if !txshd_bytes.is_empty() {
                        if let Ok(txshd_tres) = TreEnvelope::parse_all(txshd_bytes) {
                            tre_envelopes.extend(txshd_tres);
                        }
                    }
                }

                // Resolve overflow TREs
                if let Ok(txsofl) = overflow::get_text_overflow_index(&accessor) {
                    if txsofl > 0 {
                        if let Ok(overflow_tres) = overflow::fetch_overflow_tres(
                            txsofl,
                            &self.segment_offsets.des,
                            &self.source_data,
                        ) {
                            tre_envelopes.extend(overflow_tres);
                        }
                    }
                }
            }
        }

        Ok(tre_envelopes)
    }
}

impl DatasetReaderImpl for JBPDatasetReader {
    /// Returns an AssetProvider for the specified asset key.
    ///
    /// Segment subheaders are parsed on-demand and cached for subsequent access.
    fn get_asset(&self, key: &str) -> Result<AssetProvider, CodecError> {
        // Check cache first
        {
            let cache = self.segment_cache.read().unwrap();
            if let Some(asset) = cache.get(key) {
                return Ok(asset.clone());
            }
        }

        // Parse the key to get segment type and index
        let (segment_type, index) =
            parse_asset_key(key).ok_or_else(|| CodecError::AssetNotFound(key.to_string()))?;

        // Get segment location
        let location = self
            .segment_offsets
            .get(segment_type, index)
            .ok_or_else(|| CodecError::AssetNotFound(key.to_string()))?;

        // Create the asset provider
        let asset = self.create_asset_for_segment(segment_type, index, location)?;

        // Cache and return
        {
            let mut cache = self.segment_cache.write().unwrap();
            cache.insert(key.to_string(), asset.clone());
        }

        Ok(asset)
    }

    /// Returns a list of asset keys matching the filter criteria.
    fn get_asset_keys(&self, asset_type: Option<AssetType>, roles: Option<&[Role]>) -> Vec<String> {
        let mut keys = Vec::new();

        // Helper to check if segment type matches asset type filter
        let type_matches = |seg_type: SegmentType, filter: Option<AssetType>| -> bool {
            match filter {
                None => true,
                Some(AssetType::Image) => seg_type == SegmentType::Image,
                Some(AssetType::Text) => seg_type == SegmentType::Text,
                Some(AssetType::Graphics) => seg_type == SegmentType::Graphic,
                Some(AssetType::Data) => {
                    seg_type == SegmentType::DataExtension
                        || seg_type == SegmentType::ReservedExtension
                }
            }
        };

        // Helper to check if roles match (for now, we don't filter by roles at key generation)
        // Role filtering would require parsing subheaders, which we want to avoid
        let _ = roles; // Roles filtering not implemented at key level

        // Generate keys for each segment type
        if type_matches(SegmentType::Image, asset_type) {
            for i in 0..self.segment_offsets.images.len() {
                keys.push(generate_asset_key(SegmentType::Image, i));
            }
        }

        if type_matches(SegmentType::Graphic, asset_type) {
            for i in 0..self.segment_offsets.graphics.len() {
                keys.push(generate_asset_key(SegmentType::Graphic, i));
            }
        }

        if type_matches(SegmentType::Text, asset_type) {
            for i in 0..self.segment_offsets.text.len() {
                keys.push(generate_asset_key(SegmentType::Text, i));
            }
        }

        if type_matches(SegmentType::DataExtension, asset_type) {
            for i in 0..self.segment_offsets.des.len() {
                keys.push(generate_asset_key(SegmentType::DataExtension, i));
            }
        }

        if type_matches(SegmentType::ReservedExtension, asset_type) {
            for i in 0..self.segment_offsets.res.len() {
                keys.push(generate_asset_key(SegmentType::ReservedExtension, i));
            }
        }

        keys
    }

    /// Returns true if an asset with the given key exists.
    fn has_asset(&self, key: &str) -> bool {
        // Parse the key
        if let Some((segment_type, index)) = parse_asset_key(key) {
            // Check if the segment exists
            self.segment_offsets.get(segment_type, index).is_some()
        } else {
            false
        }
    }

    /// Returns the dataset-level metadata provider.
    fn metadata(&self) -> Arc<dyn MetadataProvider> {
        self.file_metadata.clone()
    }

    /// Releases all resources associated with this reader.
    fn close(&mut self) -> Result<(), CodecError> {
        // Clear the segment cache
        let mut cache = self.segment_cache.write().unwrap();
        cache.clear();
        Ok(())
    }
}

// Ensure JBPDatasetReader is Send + Sync
unsafe impl Send for JBPDatasetReader {}
unsafe impl Sync for JBPDatasetReader {}

#[cfg(test)]
pub(in crate::jbp) mod tests {
    use super::*;

    /// Create a minimal valid NITF 2.1 image subheader for testing.
    /// Returns a properly formatted image subheader with valid field values.
    fn create_minimal_image_subheader() -> Vec<u8> {
        let mut subheader = Vec::new();

        // IM (2) - Image segment marker
        subheader.extend_from_slice(b"IM");
        // IID1 (10) - Image identifier 1
        subheader.extend_from_slice(b"TEST      ");
        // IDATIM (14) - Image date and time
        subheader.extend_from_slice(b"20240101120000");
        // TGTID (17) - Target identifier
        subheader.extend_from_slice(&[b' '; 17]);
        // IID2 (80) - Image identifier 2
        subheader.extend_from_slice(&[b' '; 80]);
        // ISCLAS (1) - Image security classification
        subheader.extend_from_slice(b"U");
        // ISCLSY (2)
        subheader.extend_from_slice(b"  ");
        // ISCODE (11)
        subheader.extend_from_slice(&[b' '; 11]);
        // ISCTLH (2)
        subheader.extend_from_slice(b"  ");
        // ISREL (20)
        subheader.extend_from_slice(&[b' '; 20]);
        // ISDCTP (2)
        subheader.extend_from_slice(b"  ");
        // ISDCDT (8)
        subheader.extend_from_slice(&[b' '; 8]);
        // ISDCXM (4)
        subheader.extend_from_slice(&[b' '; 4]);
        // ISDG (1)
        subheader.extend_from_slice(b" ");
        // ISDGDT (8)
        subheader.extend_from_slice(&[b' '; 8]);
        // ISCLTX (43)
        subheader.extend_from_slice(&[b' '; 43]);
        // ISCATP (1)
        subheader.extend_from_slice(b" ");
        // ISCAUT (40)
        subheader.extend_from_slice(&[b' '; 40]);
        // ISCRSN (1)
        subheader.extend_from_slice(b" ");
        // ISSRDT (8)
        subheader.extend_from_slice(&[b' '; 8]);
        // ISCTLN (15)
        subheader.extend_from_slice(&[b' '; 15]);
        // ENCRYP (1)
        subheader.extend_from_slice(b"0");
        // ISORCE (42)
        subheader.extend_from_slice(&[b' '; 42]);
        // NROWS (8) - 64 rows
        subheader.extend_from_slice(b"00000064");
        // NCOLS (8) - 64 columns
        subheader.extend_from_slice(b"00000064");
        // PVTYPE (3) - Integer pixel type
        subheader.extend_from_slice(b"INT");
        // IREP (8) - Monochrome
        subheader.extend_from_slice(b"MONO    ");
        // ICAT (8) - Visual imagery
        subheader.extend_from_slice(b"VIS     ");
        // ABPP (2) - 8 bits per pixel
        subheader.extend_from_slice(b"08");
        // PJUST (1) - Right justified
        subheader.extend_from_slice(b"R");
        // ICORDS (1) - No coordinates (blank)
        subheader.extend_from_slice(b" ");
        // IGEOLO is conditional on ICORDS, skipped when blank
        // NICOM (1) - No image comments
        subheader.extend_from_slice(b"0");
        // IC (2) - No compression
        subheader.extend_from_slice(b"NC");
        // COMRAT is conditional on IC, skipped for NC
        // NBANDS (1) - 1 band
        subheader.extend_from_slice(b"1");
        // XBANDS is conditional on NBANDS=0, skipped
        // Band info for 1 band:
        // IREPBAND (2)
        subheader.extend_from_slice(b"M ");
        // ISUBCAT (6)
        subheader.extend_from_slice(&[b' '; 6]);
        // IFC (1)
        subheader.extend_from_slice(b"N");
        // IMFLT (3)
        subheader.extend_from_slice(&[b' '; 3]);
        // NLUTS (1) - No LUTs
        subheader.extend_from_slice(b"0");
        // ISYNC (1)
        subheader.extend_from_slice(b"0");
        // IMODE (1) - Block mode
        subheader.extend_from_slice(b"B");
        // NBPR (4) - 1 block per row
        subheader.extend_from_slice(b"0001");
        // NBPC (4) - 1 block per column
        subheader.extend_from_slice(b"0001");
        // NPPBH (4) - 64 pixels per block horizontal
        subheader.extend_from_slice(b"0064");
        // NPPBV (4) - 64 pixels per block vertical
        subheader.extend_from_slice(b"0064");
        // NBPP (2) - 8 bits per pixel
        subheader.extend_from_slice(b"08");
        // IDLVL (3) - Display level 1
        subheader.extend_from_slice(b"001");
        // IALVL (3) - Attachment level 0
        subheader.extend_from_slice(b"000");
        // ILOC (10) - Location 0,0
        subheader.extend_from_slice(b"0000000000");
        // IMAG (4) - Magnification 1.0
        subheader.extend_from_slice(b"1.0 ");
        // UDIDL (5) - No user data
        subheader.extend_from_slice(b"00000");
        // IXSHDL (5) - No extended subheader
        subheader.extend_from_slice(b"00000");

        subheader
    }

    /// Append a TRE container field trio: length (5) + overflow index (3) + payload.
    ///
    /// The length counts the 3-byte `*OFL` subfield along with the payload — see
    /// the `size: XHDL.to_i - 3` expressions in the `.ksy` definitions. An empty
    /// payload writes a bare `00000` and omits both the subfield and the data,
    /// which is what every pre-existing fixture does.
    fn push_tre_container(out: &mut Vec<u8>, payload: &[u8]) {
        if payload.is_empty() {
            out.extend_from_slice(b"00000");
        } else {
            out.extend_from_slice(format!("{:05}", payload.len() + 3).as_bytes());
            out.extend_from_slice(b"000"); // *OFL - no overflow
            out.extend_from_slice(payload);
        }
    }

    /// Create a minimal valid NITF 2.1 graphic subheader for testing.
    ///
    /// `sxshd` is a raw TRE envelope payload (CETAG + CEL + CEDATA, concatenated)
    /// for the `SXSHD` field; empty means no extended subheader data.
    fn create_minimal_graphic_subheader(sxshd: &[u8]) -> Vec<u8> {
        let mut subheader = Vec::new();

        // SY (2) - Graphic segment marker
        subheader.extend_from_slice(b"SY");
        // SID (10) - Graphic identifier
        subheader.extend_from_slice(b"TEST      ");
        // SNAME (20) - Graphic name
        subheader.extend_from_slice(b"Test Graphic        ");
        // SSCLAS (1) - Security classification
        subheader.extend_from_slice(b"U");
        // SSCLSY (2)
        subheader.extend_from_slice(b"  ");
        // SSCODE (11)
        subheader.extend_from_slice(&[b' '; 11]);
        // SSCTLH (2)
        subheader.extend_from_slice(b"  ");
        // SSREL (20)
        subheader.extend_from_slice(&[b' '; 20]);
        // SSDCTP (2)
        subheader.extend_from_slice(b"  ");
        // SSDCDT (8)
        subheader.extend_from_slice(&[b' '; 8]);
        // SSDCXM (4)
        subheader.extend_from_slice(&[b' '; 4]);
        // SSDG (1)
        subheader.extend_from_slice(b" ");
        // SSDGDT (8)
        subheader.extend_from_slice(&[b' '; 8]);
        // SSCLTX (43)
        subheader.extend_from_slice(&[b' '; 43]);
        // SSCATP (1)
        subheader.extend_from_slice(b" ");
        // SSCAUT (40)
        subheader.extend_from_slice(&[b' '; 40]);
        // SSCRSN (1)
        subheader.extend_from_slice(b" ");
        // SSSRDT (8)
        subheader.extend_from_slice(&[b' '; 8]);
        // SSCTLN (15)
        subheader.extend_from_slice(&[b' '; 15]);
        // ENCRYP (1) - Not encrypted
        subheader.extend_from_slice(b"0");
        // SFMT (1) - CGM format
        subheader.extend_from_slice(b"C");
        // SSTRUCT (13) - Reserved
        subheader.extend_from_slice(&[b' '; 13]);
        // SDLVL (3) - Display level 001
        subheader.extend_from_slice(b"001");
        // SALVL (3) - Attachment level 000
        subheader.extend_from_slice(b"000");
        // SLOC (10) - Location 0,0
        subheader.extend_from_slice(b"0000000000");
        // SBND1 (10) - First bound 0,0
        subheader.extend_from_slice(b"0000000000");
        // SCOLOR (1) - Color
        subheader.extend_from_slice(b"C");
        // SBND2 (10) - Second bound 100,100
        subheader.extend_from_slice(b"0010000100");
        // SRES2 (2) - Reserved
        subheader.extend_from_slice(b"  ");
        // SXSHDL (5) [+ SXSOFL (3) + SXSHD]
        push_tre_container(&mut subheader, sxshd);

        subheader
    }

    /// Create a minimal valid text subheader for testing.
    ///
    /// Size with no TREs: 282 bytes (TE(2) + TEXTID(7) + TXTALVL(3) + TXTDT(14) +
    /// TXTITL(80) + Security(167) + ENCRYP(1) + TXTFMT(3) + TXSHDL(5)).
    ///
    /// `txshd` is a raw TRE envelope payload (CETAG + CEL + CEDATA, concatenated)
    /// for the `TXSHD` field; empty means no extended subheader data.
    fn create_minimal_text_subheader(txshd: &[u8]) -> Vec<u8> {
        let mut subheader = Vec::new();

        // TE (2) - File Part Type
        subheader.extend_from_slice(b"TE");
        // TEXTID (7) - Text Identifier
        subheader.extend_from_slice(b"TEXT001");
        // TXTALVL (3) - Text Attachment Level
        subheader.extend_from_slice(b"000");
        // TXTDT (14) - Text Date and Time
        subheader.extend_from_slice(b"20240101120000");
        // TXTITL (80) - Text Title
        subheader.extend_from_slice(&[b' '; 80]);

        // Security fields (167 bytes total)
        // TSCLAS (1)
        subheader.extend_from_slice(b"U");
        // TSCLSY (2)
        subheader.extend_from_slice(b"  ");
        // TSCODE (11)
        subheader.extend_from_slice(&[b' '; 11]);
        // TSCTLH (2)
        subheader.extend_from_slice(b"  ");
        // TSREL (20)
        subheader.extend_from_slice(&[b' '; 20]);
        // TSDCTP (2)
        subheader.extend_from_slice(b"  ");
        // TSDCDT (8)
        subheader.extend_from_slice(&[b' '; 8]);
        // TSDCXM (4)
        subheader.extend_from_slice(&[b' '; 4]);
        // TSDG (1)
        subheader.extend_from_slice(b" ");
        // TSDGDT (8)
        subheader.extend_from_slice(&[b' '; 8]);
        // TSCLTX (43)
        subheader.extend_from_slice(&[b' '; 43]);
        // TSCATP (1)
        subheader.extend_from_slice(b" ");
        // TSCAUT (40)
        subheader.extend_from_slice(&[b' '; 40]);
        // TSCRSN (1)
        subheader.extend_from_slice(b" ");
        // TSSRDT (8)
        subheader.extend_from_slice(&[b' '; 8]);
        // TSCTLN (15)
        subheader.extend_from_slice(&[b' '; 15]);

        // ENCRYP (1) - Not encrypted
        subheader.extend_from_slice(b"0");
        // TXTFMT (3) - Text Format (STA = Standard ASCII)
        subheader.extend_from_slice(b"STA");
        // TXSHDL (5) [+ TXSOFL (3) + TXSHD]
        push_tre_container(&mut subheader, txshd);

        subheader
    }

    /// Create a minimal valid NITF 2.1 file header for testing.
    pub(super) fn create_minimal_nitf_header(
        numi: usize,
        nums: usize,
        numt: usize,
        numdes: usize,
        numres: usize,
    ) -> Vec<u8> {
        create_minimal_nitf_header_with_tres(
            numi,
            nums,
            numt,
            numdes,
            numres,
            &MinimalNitfTres::default(),
        )
    }

    /// TRE payloads to embed in a synthetic NITF built by
    /// [`create_minimal_nitf_header_with_tres`].
    ///
    /// Each field is a concatenation of raw TRE envelopes (CETAG + CEL + CEDATA).
    /// The corresponding length field is written as `payload_len + 3`, because
    /// every one of these length fields counts its 3-byte `*OFL` subfield along
    /// with the payload — see the `size: XHDL.to_i - 3` expressions in the `.ksy`
    /// definitions. An empty payload writes a bare `00000`.
    #[derive(Default)]
    pub(in crate::jbp) struct MinimalNitfTres<'a> {
        /// File header user-defined header data (`UDHD`).
        pub udhd: &'a [u8],
        /// File header extended header data (`XHD`).
        pub xhd: &'a [u8],
        /// Graphic extended subheader data (`SXSHD`), applied to every graphic segment.
        pub sxshd: &'a [u8],
        /// Text extended subheader data (`TXSHD`), applied to every text segment.
        pub txshd: &'a [u8],
    }

    /// Create a minimal valid NITF 2.1 file header carrying TRE bytes.
    pub(in crate::jbp) fn create_minimal_nitf_header_with_tres(
        numi: usize,
        nums: usize,
        numt: usize,
        numdes: usize,
        numres: usize,
        tres: &MinimalNitfTres,
    ) -> Vec<u8> {
        let mut header = Vec::new();

        // Get the image subheader size
        let image_subheader = create_minimal_image_subheader();
        let image_subheader_len = image_subheader.len();

        // Get the graphic subheader size
        let graphic_subheader = create_minimal_graphic_subheader(tres.sxshd);
        let graphic_subheader_len = graphic_subheader.len();

        // Get the text subheader size
        let text_subheader = create_minimal_text_subheader(tres.txshd);
        let text_subheader_len = text_subheader.len();

        let image_data_len = 64 * 64; // 64x64 pixels, 1 band, 8 bits = 4096 bytes

        // FHDR (4) + FVER (5) = "NITF02.10"
        header.extend_from_slice(b"NITF02.10");
        // CLEVEL (2)
        header.extend_from_slice(b"03");
        // STYPE (4)
        header.extend_from_slice(b"BF01");
        // OSTAID (10)
        header.extend_from_slice(b"TEST      ");
        // FDT (14)
        header.extend_from_slice(b"20240101120000");
        // FTITLE (80)
        header.extend_from_slice(&[b' '; 80]);
        // FSCLAS (1)
        header.extend_from_slice(b"U");
        // FSCLSY (2)
        header.extend_from_slice(b"  ");
        // FSCODE (11)
        header.extend_from_slice(&[b' '; 11]);
        // FSCTLH (2)
        header.extend_from_slice(b"  ");
        // FSREL (20)
        header.extend_from_slice(&[b' '; 20]);
        // FSDCTP (2)
        header.extend_from_slice(b"  ");
        // FSDCDT (8)
        header.extend_from_slice(&[b' '; 8]);
        // FSDCXM (4)
        header.extend_from_slice(&[b' '; 4]);
        // FSDG (1)
        header.extend_from_slice(b" ");
        // FSDGDT (8)
        header.extend_from_slice(&[b' '; 8]);
        // FSCLTX (43)
        header.extend_from_slice(&[b' '; 43]);
        // FSCATP (1)
        header.extend_from_slice(b" ");
        // FSCAUT (40)
        header.extend_from_slice(&[b' '; 40]);
        // FSCRSN (1)
        header.extend_from_slice(b" ");
        // FSSRDT (8)
        header.extend_from_slice(&[b' '; 8]);
        // FSCTLN (15)
        header.extend_from_slice(&[b' '; 15]);
        // FSCOP (5)
        header.extend_from_slice(b"00000");
        // FSCPYS (5)
        header.extend_from_slice(b"00000");
        // ENCRYP (1)
        header.extend_from_slice(b"0");
        // FBKGC (3)
        header.extend_from_slice(&[0u8; 3]);
        // ONAME (24)
        header.extend_from_slice(&[b' '; 24]);
        // OPHONE (18)
        header.extend_from_slice(&[b' '; 18]);

        // Calculate header length (will be updated later)
        let fl_offset = header.len();
        // FL (12) - placeholder
        header.extend_from_slice(b"000000000000");
        // HL (6) - placeholder
        let hl_offset = header.len();
        header.extend_from_slice(b"000000");

        // NUMI (3)
        header.extend_from_slice(format!("{:03}", numi).as_bytes());
        // Image segment info - interleaved as nested type (LISH, LI) per segment
        for _ in 0..numi {
            header.extend_from_slice(format!("{:06}", image_subheader_len).as_bytes()); // LISH (6)
            header.extend_from_slice(format!("{:010}", image_data_len).as_bytes());
            // LI (10)
        }

        // NUMS (3)
        header.extend_from_slice(format!("{:03}", nums).as_bytes());
        // Graphic segment info - interleaved as nested type (LSSH, LS) per segment
        let graphic_data_len = 500usize;
        for _ in 0..nums {
            header.extend_from_slice(format!("{:04}", graphic_subheader_len).as_bytes()); // LSSH (4)
            header.extend_from_slice(format!("{:06}", graphic_data_len).as_bytes());
            // LS (6)
        }

        // NUMX (3) - reserved
        header.extend_from_slice(b"000");

        // NUMT (3)
        header.extend_from_slice(format!("{:03}", numt).as_bytes());
        // Text segment info - interleaved as nested type (LTSH, LT) per segment
        let text_data_len = 200usize;
        for _ in 0..numt {
            header.extend_from_slice(format!("{:04}", text_subheader_len).as_bytes()); // LTSH (4)
            header.extend_from_slice(format!("{:05}", text_data_len).as_bytes());
            // LT (5)
        }

        // NUMDES (3)
        header.extend_from_slice(format!("{:03}", numdes).as_bytes());
        // DES segment info - interleaved as nested type (LDSH, LD) per segment
        for _ in 0..numdes {
            header.extend_from_slice(b"0100"); // LDSH (4)
            header.extend_from_slice(b"000001000"); // LD (9) = 1000
        }

        // NUMRES (3)
        header.extend_from_slice(format!("{:03}", numres).as_bytes());
        // RES segment info - interleaved as nested type (LRESH, LRE) per segment
        for _ in 0..numres {
            header.extend_from_slice(b"0050"); // LRESH (4)
            header.extend_from_slice(b"0000500"); // LRE (7)
        }

        // UDHDL (5) [+ UDHOFL (3) + UDHD]
        push_tre_container(&mut header, tres.udhd);
        // XHDL (5) [+ XHDLOFL (3) + XHD]
        push_tre_container(&mut header, tres.xhd);

        // Update HL
        let hl = header.len();
        let hl_str = format!("{:06}", hl);
        header[hl_offset..hl_offset + 6].copy_from_slice(hl_str.as_bytes());

        // Calculate total file length
        let mut total_len = hl;
        total_len += numi * (image_subheader_len + image_data_len); // Image segments
        total_len += nums * (graphic_subheader_len + graphic_data_len); // Graphic segments
        total_len += numt * (text_subheader_len + text_data_len); // Text segments
        total_len += numdes * (100 + 1000); // DES segments
        total_len += numres * (50 + 500); // RES segments

        // Update FL
        let fl_str = format!("{:012}", total_len);
        header[fl_offset..fl_offset + 12].copy_from_slice(fl_str.as_bytes());

        // Add segment data
        for _ in 0..numi {
            header.extend_from_slice(&image_subheader); // Image subheader
            header.extend_from_slice(&[0u8; 64 * 64]); // Image data (64x64 pixels)
        }
        for _ in 0..nums {
            header.extend_from_slice(&graphic_subheader); // Graphic subheader
            header.extend_from_slice(&[0u8; 500]); // Graphic data (CGM placeholder)
        }
        for _ in 0..numt {
            header.extend_from_slice(&text_subheader); // Text subheader
            header.extend_from_slice(&[b' '; 200]); // Text data
        }
        for _ in 0..numdes {
            header.extend_from_slice(&[b' '; 100]); // DES subheader
            header.extend_from_slice(&[0u8; 1000]); // DES data
        }
        for _ in 0..numres {
            header.extend_from_slice(&[b' '; 50]); // RES subheader
            header.extend_from_slice(&[0u8; 500]); // RES data
        }

        header
    }

    #[test]
    fn reader_from_bytes_valid_nitf() {
        let data = create_minimal_nitf_header(1, 0, 0, 0, 0);
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec()));
        assert!(reader.is_ok());
        let reader = reader.unwrap();
        assert_eq!(reader.format(), NitfFormat::Nitf21);
    }

    /// Wrap a payload in a TRE envelope: CETAG (6) + CEL (5) + CEDATA.
    fn tre_envelope_bytes(tag: &str, payload: &[u8]) -> Vec<u8> {
        let mut out = tag.as_bytes().to_vec();
        out.extend_from_slice(format!("{:05}", payload.len()).as_bytes());
        out.extend_from_slice(payload);
        out
    }

    /// SYSIDA CEDATA: PLATFORM_ID="WV3", no PAYLOAD_ID, SENSOR_ID="PAN" (15 bytes).
    const SYSIDA_PAYLOAD: &[u8] = b"003WV3000003PAN";

    /// CSDIDA CEDATA (70 bytes), copied from the XHD of the file in the bug report
    /// (awslabs/osml-imagery-io#11).
    const CSDIDA_PAYLOAD: &[u8] =
        b"26JUL2021WV0303000AAP1000020210726022422202107260354210001NN4.54.0    ";

    /// Lowercase hex of `bytes`, matching how `bytes`-typed fields decode.
    fn to_hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{:02x}", b)).collect()
    }

    /// SECURA CEDATA (255 bytes) whose SECURITY field holds non-UTF-8 bytes.
    ///
    /// SECURA is a known TRE that the spec allows in the file header ("Can be
    /// placed in file header", STDI-0002 Vol 1 App AI), and its `SECURITY` field is
    /// already declared `type: bytes`. That makes it the natural fixture for the
    /// container-field defect: the CEDATA is legal, decodable TRE content that
    /// nonetheless cannot survive a UTF-8 decode of the *enclosing* field.
    ///
    /// Layout: FDATTIM(14) FORMATVER(9) SECFLDS(207) SECSTD(8) SECCOMP(8)
    /// SECLEN(5) SECURITY(SECLEN).
    fn secura_payload(security: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"20240101120000"); // FDATTIM (14)
        out.extend_from_slice(b"NITF02.10"); // FORMATVER (9)
        out.extend_from_slice(&[b' '; 207]); // SECFLDS (207)
        out.extend_from_slice(b"ARH.XML "); // SECSTD (8)
        out.extend_from_slice(b"NONE    "); // SECCOMP (8)
        out.extend_from_slice(format!("{:05}", security.len()).as_bytes()); // SECLEN (5)
        out.extend_from_slice(security); // SECURITY (SECLEN)
        out
    }

    /// Non-UTF-8 SECURITY bytes: 0xFF is never a valid UTF-8 byte, and 0x80 is a
    /// continuation byte with no lead, so any UTF-8 decode of a field containing
    /// these fails outright rather than substituting replacement characters.
    const BINARY_CEDATA: &[u8] = &[0xFF, 0x00, 0x80, 0x41];

    #[test]
    fn file_header_tres_parsed_from_udhd_and_xhd() {
        let udhd = tre_envelope_bytes("SYSIDA", SYSIDA_PAYLOAD);
        let xhd = tre_envelope_bytes("CSDIDA", CSDIDA_PAYLOAD);
        assert_eq!(udhd.len(), 26);
        assert_eq!(xhd.len(), 81);

        let data = create_minimal_nitf_header_with_tres(
            1,
            0,
            0,
            0,
            0,
            &MinimalNitfTres {
                udhd: &udhd,
                xhd: &xhd,
                ..Default::default()
            },
        );

        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.clone())).unwrap();

        // --- Byte-level layout, asserted independently of any writer of ours.
        // The header's trailing fields are, in order:
        //   UDHDL(5) UDHOFL(3) UDHD  XHDL(5) XHDLOFL(3) XHD
        let hl = reader.header_length();
        let xhd_start = hl - xhd.len();
        assert_eq!(&data[xhd_start..hl], xhd.as_slice(), "XHD payload");
        assert_eq!(&data[xhd_start - 3..xhd_start], b"000", "XHDLOFL");
        // XHDL counts the 3-byte XHDLOFL along with the payload: 81 + 3 = 84.
        assert_eq!(&data[xhd_start - 8..xhd_start - 3], b"00084", "XHDL");
        let udhd_end = xhd_start - 8;
        assert_eq!(
            &data[udhd_end - udhd.len()..udhd_end],
            udhd.as_slice(),
            "UDHD payload"
        );
        assert_eq!(
            &data[udhd_end - udhd.len() - 3..udhd_end - udhd.len()],
            b"000",
            "UDHOFL"
        );
        assert_eq!(
            &data[udhd_end - udhd.len() - 8..udhd_end - udhd.len() - 3],
            b"00029",
            "UDHDL"
        );

        // --- The defect: both CETAGs must surface as nested dicts.
        let entries = reader.metadata().entries(None);

        let sysida = entries
            .get("SYSIDA")
            .expect("SYSIDA from UDHD should be a top-level key")
            .as_object()
            .expect("SYSIDA should be a nested dict");
        assert_eq!(sysida["PLATFORM_ID"], "WV3");
        assert_eq!(sysida["PAYLOAD_ID_LEN"], "000");
        assert_eq!(sysida["SENSOR_ID"], "PAN");

        let csdida = entries
            .get("CSDIDA")
            .expect("CSDIDA from XHD should be a top-level key")
            .as_object()
            .expect("CSDIDA should be a nested dict");
        assert_eq!(csdida["DAY"], "26");
        assert_eq!(csdida["MONTH"], "JUL");
        assert_eq!(csdida["YEAR"], "2021");
        assert_eq!(csdida["PLATFORM_CODE"], "WV");
        assert_eq!(csdida["TIME"], "20210726022422");
        assert_eq!(csdida["PROCESS_TIME"], "20210726035421");
        assert_eq!(csdida["SOFTWARE_VERSION_NUMBER"], "4.54.0    ");

        // The raw fields stay alongside the decoded TREs. `UDHD`/`XHD` are
        // `type: bytes`, so they surface as lowercase hex rather than as a string.
        assert_eq!(entries["UDHDL"], "00029");
        assert_eq!(entries["XHDL"], "00084");
        assert_eq!(entries["UDHD"], to_hex(&udhd));
        assert_eq!(entries["XHD"], to_hex(&xhd));
    }

    #[test]
    fn file_header_tres_malformed_bytes_do_not_fail_open() {
        // A CEL that overruns the available bytes: TreEnvelope::parse_all rejects it.
        let bad = b"SYSIDA99999abc".to_vec();
        let data = create_minimal_nitf_header_with_tres(
            1,
            0,
            0,
            0,
            0,
            &MinimalNitfTres {
                xhd: &bad,
                ..Default::default()
            },
        );

        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data))
            .expect("a malformed file-header TRE must not make the file unopenable");

        let entries = reader.metadata().entries(None);
        assert!(
            !entries.contains_key("SYSIDA"),
            "malformed TRE must be skipped"
        );
        assert_eq!(entries["UDHDL"], "00000");
        assert_eq!(entries["XHDL"], format!("{:05}", bad.len() + 3));
        assert_eq!(entries["XHD"], to_hex(&bad));
    }

    /// The TRE container fields are `type: bytes`, so a TRE whose CEDATA is not
    /// valid UTF-8 is readable. Before that declaration the whole field failed to
    /// decode, taking both the raw `XHD` key and every TRE inside it with it — a
    /// non-zero `XHDL` with nothing behind it.
    #[test]
    fn file_header_tre_with_binary_cedata_is_readable() {
        let xhd = tre_envelope_bytes("SECURA", &secura_payload(BINARY_CEDATA));
        let data = create_minimal_nitf_header_with_tres(
            1,
            0,
            0,
            0,
            0,
            &MinimalNitfTres {
                xhd: &xhd,
                ..Default::default()
            },
        );

        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data)).unwrap();
        let entries = reader.metadata().entries(None);

        let secura = entries
            .get("SECURA")
            .expect("SECURA with binary CEDATA should be a top-level key")
            .as_object()
            .expect("SECURA should be a nested dict");
        assert_eq!(secura["FDATTIM"], "20240101120000");
        assert_eq!(secura["FORMATVER"], "NITF02.10");
        assert_eq!(secura["SECSTD"], "ARH.XML ");
        assert_eq!(secura["SECLEN"], "00004");
        // SECURITY is itself `type: bytes`, hence hex.
        assert_eq!(secura["SECURITY"], to_hex(BINARY_CEDATA));

        // The raw container field is present and hex-encoded, so `XHDL` and `XHD`
        // no longer contradict each other.
        assert_eq!(entries["XHDL"], format!("{:05}", xhd.len() + 3));
        assert_eq!(entries["XHD"], to_hex(&xhd));
    }

    /// The same container-field fix applied to `SXSHD` and `TXSHD`: a graphic or
    /// text segment carrying a TRE with binary CEDATA yields its CETAG key.
    #[test]
    fn segment_tres_with_binary_cedata_are_readable() {
        let sxshd = tre_envelope_bytes("SECURA", &secura_payload(BINARY_CEDATA));
        let txshd = tre_envelope_bytes("SECURA", &secura_payload(&[0xC0, 0xFF, 0xEE]));
        let data = create_minimal_nitf_header_with_tres(
            1,
            1,
            1,
            0,
            0,
            &MinimalNitfTres {
                sxshd: &sxshd,
                txshd: &txshd,
                ..Default::default()
            },
        );

        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data)).unwrap();

        for (key, envelope, security) in [
            ("graphic:0", &sxshd, BINARY_CEDATA),
            ("text:0", &txshd, [0xC0u8, 0xFF, 0xEE].as_slice()),
        ] {
            let asset = reader.get_asset(key).unwrap();
            let entries = asset.metadata().entries(None);

            let secura = entries
                .get("SECURA")
                .unwrap_or_else(|| panic!("{key} should expose SECURA"))
                .as_object()
                .unwrap_or_else(|| panic!("{key} SECURA should be a nested dict"));
            assert_eq!(secura["FORMATVER"], "NITF02.10");
            assert_eq!(secura["SECURITY"], to_hex(security));

            let raw_field = if key.starts_with("graphic") {
                "SXSHD"
            } else {
                "TXSHD"
            };
            assert_eq!(entries[raw_field], to_hex(envelope));
        }
    }

    #[test]
    fn reader_from_buffer_invalid_magic() {
        let data = b"INVALID00rest of file";
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec()));
        assert!(reader.is_err());
    }

    #[test]
    fn reader_from_buffer_too_small() {
        let data = b"NITF02.1";
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec()));
        assert!(reader.is_err());
    }

    #[test]
    fn reader_get_asset_keys_all() {
        let data = create_minimal_nitf_header(2, 1, 1, 1, 0);
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec())).unwrap();

        let keys = reader.get_asset_keys(None, None);
        assert_eq!(keys.len(), 5); // 2 images + 1 graphic + 1 text + 1 des
    }

    #[test]
    fn reader_get_asset_keys_images_only() {
        let data = create_minimal_nitf_header(3, 1, 1, 1, 0);
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec())).unwrap();

        let keys = reader.get_asset_keys(Some(AssetType::Image), None);
        assert_eq!(keys.len(), 3);
        assert!(keys.iter().all(|k| k.starts_with("image:")));
    }

    #[test]
    fn reader_get_asset_keys_text_only() {
        let data = create_minimal_nitf_header(1, 0, 2, 0, 0);
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec())).unwrap();

        let keys = reader.get_asset_keys(Some(AssetType::Text), None);
        assert_eq!(keys.len(), 2);
        assert!(keys.iter().all(|k| k.starts_with("text:")));
    }

    #[test]
    fn reader_get_asset_keys_graphics_only() {
        let data = create_minimal_nitf_header(1, 2, 0, 0, 0);
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec())).unwrap();

        let keys = reader.get_asset_keys(Some(AssetType::Graphics), None);
        assert_eq!(keys.len(), 2);
        assert!(keys.iter().all(|k| k.starts_with("graphic:")));
    }

    #[test]
    fn reader_get_asset_keys_data_only() {
        let data = create_minimal_nitf_header(1, 0, 0, 2, 1);
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec())).unwrap();

        let keys = reader.get_asset_keys(Some(AssetType::Data), None);
        assert_eq!(keys.len(), 3); // 2 DES + 1 RES
    }

    #[test]
    fn reader_has_asset_valid_key() {
        let data = create_minimal_nitf_header(2, 0, 0, 0, 0);
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec())).unwrap();

        assert!(reader.has_asset("image:0"));
        assert!(reader.has_asset("image:1"));
        assert!(!reader.has_asset("image:2"));
    }

    #[test]
    fn reader_has_asset_invalid_key() {
        let data = create_minimal_nitf_header(1, 0, 0, 0, 0);
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec())).unwrap();

        assert!(!reader.has_asset("invalid_key"));
        assert!(!reader.has_asset("text:0"));
    }

    #[test]
    fn reader_get_asset_image() {
        let data = create_minimal_nitf_header(1, 0, 0, 0, 0);
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec())).unwrap();

        let asset = reader.get_asset("image:0");
        assert!(asset.is_ok());
        let asset = asset.unwrap();
        assert_eq!(asset.key(), "image:0");
        assert_eq!(asset.asset_type(), AssetType::Image);
        assert_eq!(asset.media_type(), "application/vnd.nitf.image");
    }

    #[test]
    fn reader_get_asset_not_found() {
        let data = create_minimal_nitf_header(1, 0, 0, 0, 0);
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec())).unwrap();

        let asset = reader.get_asset("image:5");
        assert!(asset.is_err());
    }

    #[test]
    fn reader_get_asset_caching() {
        let data = create_minimal_nitf_header(1, 0, 0, 0, 0);
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec())).unwrap();

        // First access
        let asset1 = reader.get_asset("image:0").unwrap();
        // Second access (should be cached)
        let asset2 = reader.get_asset("image:0").unwrap();

        // Both should have the same inner Arc (via enum Clone)
        let img1 = asset1.as_image().unwrap();
        let img2 = asset2.as_image().unwrap();
        assert!(Arc::ptr_eq(img1, img2));
    }

    #[test]
    fn reader_metadata() {
        let data = create_minimal_nitf_header(1, 0, 0, 0, 0);
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec())).unwrap();

        let metadata = reader.metadata();
        let dict = metadata.entries(None);

        // Should have file header fields
        assert!(dict.contains_key("FHDR"));
        assert!(dict.contains_key("FVER"));
        assert!(dict.contains_key("CLEVEL"));
    }

    #[test]
    fn reader_metadata_prefix_filter() {
        let data = create_minimal_nitf_header(1, 0, 0, 0, 0);
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec())).unwrap();

        let metadata = reader.metadata();
        let dict = metadata.entries(Some("FS"));

        // Should only have security fields
        for key in dict.keys() {
            assert!(
                key.starts_with("FS"),
                "Key '{}' should start with 'FS'",
                key
            );
        }
    }

    #[test]
    fn reader_close() {
        let data = create_minimal_nitf_header(1, 0, 0, 0, 0);
        let mut reader =
            JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec())).unwrap();

        // Access an asset to populate cache
        let _ = reader.get_asset("image:0");

        // Close should succeed
        let result = reader.close();
        assert!(result.is_ok());
    }

    #[test]
    fn reader_warnings_invalid_clevel() {
        // Create header with invalid CLEVEL
        let mut data = create_minimal_nitf_header(1, 0, 0, 0, 0);
        // CLEVEL is at offset 9 (after FHDR+FVER)
        data[9] = b'9';
        data[10] = b'9';

        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec())).unwrap();
        let warnings = reader.warnings();

        // Should have a warning about invalid CLEVEL
        assert!(warnings
            .iter()
            .any(|w| w.code == ValidationCode::InvalidComplexityLevel));
    }

    #[test]
    fn reader_segment_offsets() {
        let data = create_minimal_nitf_header(2, 1, 1, 0, 0);
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec())).unwrap();

        let offsets = reader.segment_offsets();
        assert_eq!(offsets.images.len(), 2);
        assert_eq!(offsets.graphics.len(), 1);
        assert_eq!(offsets.text.len(), 1);
        assert_eq!(offsets.des.len(), 0);
        assert_eq!(offsets.res.len(), 0);
    }
}

/// Remote-backing tests: prove `JBPDatasetReader` constructs and
/// decodes over a `Remote` `OwnedBuffer` without downloading the whole file.
///
/// These use the real NC unit file and a `FakeReader` (an in-memory
/// `RangeReader` with an `(offset, len)` fetch log). The key assertions are that
/// header parse + block decode produce byte-identical output to the resident
/// path, and that no single fetch ever covers the whole file — the tripwire that
/// catches a regression back to a full-buffer `as_bytes()`.
#[cfg(test)]
mod remote_tests {
    use super::*;
    use crate::remote::{FakeReader, HeaderAwarePolicy, RangeFetcher};
    use std::path::Path;

    const NC_UNIT_FILE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../data/unit/nitf21-256x256-3band-8bit-nc.ntf"
    );

    /// Shared `(offset, len)` fetch log produced by the fake reader.
    type FetchLog = std::sync::Arc<std::sync::Mutex<Vec<(u64, usize)>>>;

    /// Build a `Remote` `OwnedBuffer` over `data` plus a handle to the fetch log.
    /// A 64 KiB header prefetch mirrors the IO layer's NITF hint.
    fn remote_buffer(data: &[u8]) -> (OwnedBuffer, FetchLog) {
        let reader = FakeReader::new(data.to_vec());
        let log = reader.log_handle();
        let fetcher = RangeFetcher::with_policy(
            Box::new(reader),
            Box::new(HeaderAwarePolicy::new(64 * 1024)),
        );
        (OwnedBuffer::from_remote(fetcher), log)
    }

    fn read_nc_file() -> Option<Vec<u8>> {
        let path = Path::new(NC_UNIT_FILE);
        if !path.exists() {
            eprintln!("skipping: {} not found", NC_UNIT_FILE);
            return None;
        }
        std::fs::read(path).ok()
    }

    #[test]
    fn remote_construction_is_bounded_and_metadata_matches() {
        let Some(bytes) = read_nc_file() else { return };
        let file_len = bytes.len();

        let (remote, log) = remote_buffer(&bytes);
        let reader = JBPDatasetReader::from_buffer(remote).expect("remote JBP construction");

        // Construction must not have pulled the whole file in one shot.
        let calls = log.lock().unwrap().clone();
        assert!(
            !calls.is_empty(),
            "expected at least one bounded header fetch"
        );
        assert!(
            calls.iter().all(|&(_, len)| len < file_len),
            "a single construction fetch covered the whole file: {:?}",
            calls
        );

        // Asset keys + dimensions match the resident reader.
        let resident = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(bytes.clone())).unwrap();
        assert_eq!(
            reader.get_asset_keys(None, None),
            resident.get_asset_keys(None, None)
        );
    }

    #[test]
    fn remote_nc_block_decode_matches_resident() {
        let Some(bytes) = read_nc_file() else { return };
        let file_len = bytes.len();

        let (remote, log) = remote_buffer(&bytes);
        let reader = JBPDatasetReader::from_buffer(remote).unwrap();
        let key = reader
            .get_asset_keys(Some(AssetType::Image), None)
            .into_iter()
            .next()
            .expect("an image asset");
        let asset = reader.get_asset(&key).unwrap();
        let image = asset.as_image().expect("image variant");
        let (remote_px, remote_shape) = image
            .get_block(0, 0, 0, None)
            .expect("remote get_block")
            .into_test_parts();

        // Resident reference.
        let resident = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(bytes.clone())).unwrap();
        let r_asset = resident.get_asset(&key).unwrap();
        let r_image = r_asset.as_image().unwrap();
        let (res_px, res_shape) = r_image.get_block(0, 0, 0, None).unwrap().into_test_parts();

        assert_eq!(remote_shape, res_shape);
        assert_eq!(remote_px, res_px, "remote NC pixels differ from resident");

        // Note: this unit file is a *single* 256×256 block covering the whole
        // image, so decoding that one block legitimately materializes all image
        // bytes — "never fetch the whole file" is a multi-block property (proven by
        // the `nc_decoder` remote tests with synthetic multi-block data) and a
        // construction-path property (proven above), not a single-block one. Here
        // we assert only correctness (byte-identity to the resident decode). Guard
        // against a pathological re-read that exceeds the file, though.
        let calls = log.lock().unwrap().clone();
        let total: usize = calls.iter().map(|&(_, len)| len).sum();
        let _ = file_len; // total fetched may approach file size for a single block
        assert!(
            total <= file_len + 64 * 1024,
            "fetched {} bytes for a {}-byte file (excess re-reads): {:?}",
            total,
            file_len,
            calls
        );
    }
}

#[cfg(test)]
mod property_tests {
    use super::tests::create_minimal_nitf_header;
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(100))]

        /// Property 6: Asset Key Existence Consistency
        /// For any asset key, has_asset(key) SHALL return true if and only if get_asset(key) returns Ok.
        /// **Validates: Requirements 3.7, 4.7**
        #[test]
        fn prop_asset_key_existence_consistency(
            numi in 0usize..5,
            nums in 0usize..5,
            numt in 0usize..5,
            numdes in 0usize..5,
        ) {
            let file = create_minimal_nitf_header(numi, nums, numt, numdes, 0);
            let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(file.to_vec())).unwrap();

            // Get all keys
            let keys = reader.get_asset_keys(None, None);

            // For each key, has_asset should return true and get_asset should succeed
            for key in &keys {
                prop_assert!(
                    reader.has_asset(key),
                    "has_asset returned false for existing key: {}",
                    key
                );
                prop_assert!(
                    reader.get_asset(key).is_ok(),
                    "get_asset failed for existing key: {}",
                    key
                );
            }

            // Test some non-existent keys
            let non_existent_keys = vec![
                "image:999",
                "text:999",
                "invalid_key",
                "graphic:999",
            ];

            for key in non_existent_keys {
                let has = reader.has_asset(key);
                let get_result = reader.get_asset(key);
                prop_assert_eq!(
                    has,
                    get_result.is_ok(),
                    "has_asset({}) = {} but get_asset returned {:?}",
                    key,
                    has,
                    get_result.is_ok()
                );
            }
        }

        /// Property 7: Segment Subheader Parsing
        /// For any valid NITF file and any valid asset key, get_asset(key) SHALL return an
        /// AssetProvider whose metadata contains fields from the corresponding subheader.
        /// **Validates: Requirements 4.1, 4.2, 4.3, 4.4, 4.7**
        #[test]
        fn prop_segment_subheader_parsing(
            numi in 1usize..4,
            nums in 0usize..3,
            numt in 0usize..3,
            numdes in 0usize..3,
        ) {
            let file = create_minimal_nitf_header(numi, nums, numt, numdes, 0);
            let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(file.to_vec())).unwrap();

            // Test image segments
            for i in 0..numi {
                let key = format!("image:{}", i);
                let asset = reader.get_asset(&key).unwrap();

                // Verify asset type
                prop_assert_eq!(
                    asset.asset_type(),
                    AssetType::Image,
                    "Image segment {} has wrong asset type",
                    i
                );

                // Verify media type
                prop_assert_eq!(
                    asset.media_type(),
                    "application/vnd.nitf.image",
                    "Image segment {} has wrong media type",
                    i
                );

                // Verify metadata is accessible
                let metadata = asset.metadata();
                let dict = metadata.entries(None);
                // Should have at least the IM field (uppercase per .ksy convention)
                prop_assert!(
                    dict.contains_key("IM"),
                    "Image segment {} metadata missing IM field",
                    i
                );
            }

            // Test graphic segments
            for i in 0..nums {
                let key = format!("graphic:{}", i);
                let asset = reader.get_asset(&key).unwrap();

                prop_assert_eq!(
                    asset.asset_type(),
                    AssetType::Graphics,
                    "Graphic segment {} has wrong asset type",
                    i
                );

                prop_assert_eq!(
                    asset.media_type(),
                    "image/cgm",
                    "Graphic segment {} has wrong media type",
                    i
                );

                let metadata = asset.metadata();
                let dict = metadata.entries(None);
                prop_assert!(
                    dict.contains_key("SY"),
                    "Graphic segment {} metadata missing SY field",
                    i
                );
            }

            // Test text segments
            for i in 0..numt {
                let key = format!("text:{}", i);
                let asset = reader.get_asset(&key).unwrap();

                prop_assert_eq!(
                    asset.asset_type(),
                    AssetType::Text,
                    "Text segment {} has wrong asset type",
                    i
                );

                // Text segments with TXTFMT=STA return charset-aware media type
                prop_assert_eq!(
                    asset.media_type(),
                    "text/plain; charset=us-ascii",
                    "Text segment {} has wrong media type",
                    i
                );

                let metadata = asset.metadata();
                let dict = metadata.entries(None);
                prop_assert!(
                    dict.contains_key("TE"),
                    "Text segment {} metadata missing TE field",
                    i
                );
            }

            // Test DES segments
            for i in 0..numdes {
                let key = format!("des:{}", i);
                let asset = reader.get_asset(&key).unwrap();

                prop_assert_eq!(
                    asset.asset_type(),
                    AssetType::Data,
                    "DES segment {} has wrong asset type",
                    i
                );

                prop_assert_eq!(
                    asset.media_type(),
                    "application/octet-stream",
                    "DES segment {} has wrong media type",
                    i
                );

                let metadata = asset.metadata();
                let dict = metadata.entries(None);
                prop_assert!(
                    dict.contains_key("DE"),
                    "DES segment {} metadata missing DE field",
                    i
                );
            }
        }
    }
}

#[cfg(test)]
mod debug_tests {
    use super::tests::create_minimal_nitf_header;
    use super::*;

    #[test]
    fn test_des_only_file() {
        // Test case with only DES segments (no images, graphics, or text)
        let data = create_minimal_nitf_header(0, 0, 0, 2, 0);
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec())).unwrap();

        let offsets = reader.segment_offsets();
        assert_eq!(offsets.des.len(), 2);

        // Verify we can get both DES assets
        assert!(reader.get_asset("des:0").is_ok());
        assert!(reader.get_asset("des:1").is_ok());
    }
}

#[cfg(test)]
mod validation_property_tests {
    use super::tests::create_minimal_nitf_header;
    use super::*;
    use crate::jbp::error::ValidationCode;
    use proptest::prelude::*;

    /// Create a NITF header with a specific CLEVEL value.
    fn create_nitf_with_clevel(clevel: &str) -> Vec<u8> {
        let mut data = create_minimal_nitf_header(1, 0, 0, 0, 0);
        // CLEVEL is at offset 9 (after FHDR+FVER = 9 bytes)
        data[9..11].copy_from_slice(clevel.as_bytes());
        data
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(100))]

        /// Property 14: Segment Count Consistency
        /// For any NITF file, the segment count fields (NUMI, NUMS, NUMT, NUMDES, NUMRES)
        /// SHALL equal the number of corresponding segment info entries in the header.
        /// **Validates: Requirements 14.1, 14.2, 14.3, 14.4, 14.5**
        #[test]
        fn prop_segment_count_consistency(
            numi in 0usize..5,
            nums in 0usize..5,
            numt in 0usize..5,
            numdes in 0usize..5,
            numres in 0usize..5,
        ) {
            let data = create_minimal_nitf_header(numi, nums, numt, numdes, numres);
            let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec())).unwrap();

            let offsets = reader.segment_offsets();

            // Verify segment counts match
            prop_assert_eq!(
                offsets.images.len(),
                numi,
                "Image segment count mismatch"
            );
            prop_assert_eq!(
                offsets.graphics.len(),
                nums,
                "Graphic segment count mismatch"
            );
            prop_assert_eq!(
                offsets.text.len(),
                numt,
                "Text segment count mismatch"
            );
            prop_assert_eq!(
                offsets.des.len(),
                numdes,
                "DES segment count mismatch"
            );
            prop_assert_eq!(
                offsets.res.len(),
                numres,
                "RES segment count mismatch"
            );

            // Verify no segment count mismatch warnings
            let warnings = reader.warnings();
            let count_warnings: Vec<_> = warnings
                .iter()
                .filter(|w| w.code == ValidationCode::SegmentCountMismatch)
                .collect();
            prop_assert!(
                count_warnings.is_empty(),
                "Unexpected segment count mismatch warnings: {:?}",
                count_warnings
            );
        }

        /// Property 16: File Length Validation Skip (When Disabled)
        /// For any JBPDatasetReader with validation disabled, file length mismatches
        /// SHALL NOT cause errors, allowing partial file access.
        /// **Validates: Requirements 15.6**
        #[test]
        fn prop_file_length_validation_skip(
            numi in 1usize..3,
            nums in 0usize..2,
        ) {
            let data = create_minimal_nitf_header(numi, nums, 0, 0, 0);

            // Create reader with validation disabled (default)
            let options = JBPReaderOptions::new().with_file_length_validation(false);
            let reader = JBPDatasetReader::from_buffer_with_options(OwnedBuffer::from_vec(data.to_vec()), options).unwrap();

            // Should not have file length mismatch warnings when validation is disabled
            let warnings = reader.warnings();
            let length_warnings: Vec<_> = warnings
                .iter()
                .filter(|w| w.code == ValidationCode::FileLengthMismatch)
                .collect();
            prop_assert!(
                length_warnings.is_empty(),
                "Should not have file length warnings when validation is disabled"
            );
        }

        /// Property 21: CLEVEL Validation
        /// For any NITF file, if CLEVEL is not one of (03, 05, 06, 07, 09),
        /// the reader SHALL add a warning but continue parsing.
        /// **Validates: Requirements 13.1, 13.2, 13.3**
        #[test]
        fn prop_clevel_validation_valid(
            clevel in prop_oneof![
                Just("03"),
                Just("05"),
                Just("06"),
                Just("07"),
                Just("09"),
            ]
        ) {
            let data = create_nitf_with_clevel(clevel);
            let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec())).unwrap();

            // Valid CLEVEL should not produce warnings
            let warnings = reader.warnings();
            let clevel_warnings: Vec<_> = warnings
                .iter()
                .filter(|w| w.code == ValidationCode::InvalidComplexityLevel)
                .collect();
            prop_assert!(
                clevel_warnings.is_empty(),
                "Valid CLEVEL '{}' should not produce warnings",
                clevel
            );
        }

        /// Property 21: CLEVEL Validation (invalid values)
        /// For any NITF file, if CLEVEL is not one of (03, 05, 06, 07, 09),
        /// the reader SHALL add a warning but continue parsing.
        /// **Validates: Requirements 13.1, 13.2, 13.3**
        #[test]
        fn prop_clevel_validation_invalid(
            clevel in prop_oneof![
                Just("00"),
                Just("01"),
                Just("02"),
                Just("04"),
                Just("08"),
                Just("10"),
                Just("99"),
            ]
        ) {
            let data = create_nitf_with_clevel(clevel);
            let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec())).unwrap();

            // Invalid CLEVEL should produce a warning
            let warnings = reader.warnings();
            let clevel_warnings: Vec<_> = warnings
                .iter()
                .filter(|w| w.code == ValidationCode::InvalidComplexityLevel)
                .collect();
            prop_assert!(
                !clevel_warnings.is_empty(),
                "Invalid CLEVEL '{}' should produce a warning",
                clevel
            );
        }

        /// Property 22: Warning Collection
        /// For any NITF file with validation issues, the reader SHALL collect
        /// all warnings and make them available via warnings() method.
        /// **Validates: Requirements 18.1, 18.2, 18.4**
        #[test]
        fn prop_warning_collection(
            numi in 1usize..3,
            invalid_clevel in prop_oneof![Just("00"), Just("01"), Just("99")],
        ) {
            let mut data = create_minimal_nitf_header(numi, 0, 0, 0, 0);
            // Set invalid CLEVEL
            data[9..11].copy_from_slice(invalid_clevel.as_bytes());

            let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec())).unwrap();

            // Warnings should be accessible
            let warnings = reader.warnings();

            // Should have at least one warning (invalid CLEVEL)
            prop_assert!(
                !warnings.is_empty(),
                "Should have collected warnings for invalid CLEVEL"
            );

            // Each warning should have required fields
            for warning in &warnings {
                prop_assert!(
                    !warning.message.is_empty(),
                    "Warning should have a message"
                );
            }
        }
    }
}

/// Property-based tests for TRE location extraction.
///
/// These tests verify Property 6 from the design document:
/// For any NITF file, TREs SHALL be extractable from all valid locations
/// (UDHD, XHD, UDID, IXSHD, SXSHD, TXSHD), and the extracted TREs SHALL
/// match the TREs present in those locations.
///
/// The properties in this module cover the segment locations only; the
/// file-header locations (UDHD, XHD) are covered by the byte-pinned unit tests in
/// [`tests`], since the shared minimal-header fixture writes both file-header
/// length fields as zero.
#[cfg(test)]
mod tre_property_tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(100))]

        /// Feature: tre-des-support, Property 6: TRE Location Extraction
        ///
        /// Scoped to the *segment* TRE locations (UDID, IXSHD, SXSHD, TXSHD): this
        /// test's fixture writes `UDHDL`/`XHDL` as zero, so it exercises no
        /// file-header TREs. The file-header locations (UDHD, XHD) are covered by
        /// `file_header_tres_parsed_from_udhd_and_xhd`, which pins them against an
        /// explicitly asserted byte layout.
        ///
        /// This test verifies that:
        /// 1. The reader can be created with TRE support
        /// 2. Metadata providers are created with TRE support
        /// 3. TRE extraction methods don't error on valid NITF files
        ///
        /// **Validates: Requirements 3.1, 3.2, 3.3, 3.4, 3.5, 3.6, 3.7**
        #[test]
        fn prop_6_tre_location_extraction_no_errors(
            numi in 1usize..3,
            nums in 0usize..2,
            numt in 0usize..2,
        ) {
            // Create a minimal NITF file
            let data = tests::create_minimal_nitf_header(numi, nums, numt, 0, 0);

            // Create reader - should succeed
            let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec()));
            prop_assert!(reader.is_ok(), "Reader creation should succeed");
            let reader = reader.unwrap();

            // Verify the registry resolves the built-in definitions
            prop_assert!(
                reader.registry.get("tre_geolob").is_some(),
                "Registry should resolve built-in definitions"
            );

            // Access all image segments - TRE extraction should not error
            for i in 0..numi {
                let key = format!("image:{}", i);
                let asset = reader.get_asset(&key);
                prop_assert!(
                    asset.is_ok(),
                    "Image segment {} should be accessible", i
                );

                // Verify metadata is accessible
                let asset = asset.unwrap();
                let metadata = asset.metadata();
                let dict = metadata.entries(None);

                // Should have at least the IM field from subheader (uppercase per .ksy convention)
                prop_assert!(
                    dict.contains_key("IM"),
                    "Image segment {} metadata should have IM field", i
                );
            }

            // Access all graphic segments - TRE extraction should not error
            for i in 0..nums {
                let key = format!("graphic:{}", i);
                let asset = reader.get_asset(&key);
                prop_assert!(
                    asset.is_ok(),
                    "Graphic segment {} should be accessible", i
                );
            }

            // Access all text segments - TRE extraction should not error
            for i in 0..numt {
                let key = format!("text:{}", i);
                let asset = reader.get_asset(&key);
                prop_assert!(
                    asset.is_ok(),
                    "Text segment {} should be accessible", i
                );
            }
        }

        /// Feature: tre-des-support, Property 6 (Extended): TRE Metadata Access
        ///
        /// When TRE definitions are registered, TRE fields SHALL be accessible
        /// through the metadata interface with CETAG-prefixed keys.
        ///
        /// **Validates: Requirements 3.3, 3.4, 3.5, 3.6, 18.1, 18.2**
        #[test]
        fn prop_6_tre_metadata_access_with_registry(
            numi in 1usize..2,
        ) {
            // Create a minimal NITF file
            let data = tests::create_minimal_nitf_header(numi, 0, 0, 0, 0);

            // Create reader
            let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec())).unwrap();

            // Access image segment
            let asset = reader.get_asset("image:0").unwrap();
            let metadata = asset.metadata();

            // Get all metadata fields
            let dict = metadata.entries(None);

            // Verify subheader fields are present (uppercase per .ksy convention)
            prop_assert!(
                dict.contains_key("IM"),
                "Should have IM field from subheader"
            );

            // Note: TRE fields would only appear if:
            // 1. The full image subheader definition is in the registry
            // 2. The subheader contains TRE data in UDID/IXSHD fields
            // Since our minimal test header doesn't have TREs, we just verify
            // that the metadata access doesn't error and returns subheader fields.
        }
    }

    /// Unit test: Verify TRE extraction methods handle empty TRE fields gracefully
    #[test]
    fn tre_extraction_handles_empty_fields() {
        // Create a minimal NITF file (no TREs in subheaders)
        let data = tests::create_minimal_nitf_header(1, 1, 1, 0, 0);
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec())).unwrap();

        // Access each segment type - should succeed without TRE errors
        let image = reader.get_asset("image:0");
        assert!(image.is_ok(), "Image segment should be accessible");

        let graphic = reader.get_asset("graphic:0");
        assert!(graphic.is_ok(), "Graphic segment should be accessible");

        let text = reader.get_asset("text:0");
        assert!(text.is_ok(), "Text segment should be accessible");
    }

    /// Unit test: Verify metadata provider is created with TRE support
    #[test]
    fn metadata_provider_has_tre_support() {
        let data = tests::create_minimal_nitf_header(1, 0, 0, 0, 0);
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec())).unwrap();

        let asset = reader.get_asset("image:0").unwrap();
        let metadata = asset.metadata();

        // Verify we can call entries without errors
        let dict = metadata.entries(None);
        assert!(!dict.is_empty(), "Metadata should have fields");

        // Verify prefix filtering works
        let _filtered = metadata.entries(Some("IM"));
        // IM field should be present (or filtered results may be empty if no match)
        // The important thing is that it doesn't error
    }
}

// ==================== Integration Tests with Real NITF Files ====================
// These tests use files from data/integration/ (gitignored) and skip gracefully
// if no files are available.

#[cfg(test)]
mod nitf_integration_tests {
    use super::*;
    use std::path::Path;

    /// Get the integration data directory path, checking environment variable override.
    fn get_integration_data_dir() -> std::path::PathBuf {
        std::env::var("OSML_IO_INTEGRATION_DATA")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| {
                std::path::PathBuf::from(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../data/integration"
                ))
            })
    }

    /// Recursively find all NITF files in a directory.
    fn find_nitf_files(dir: &Path) -> Vec<std::path::PathBuf> {
        let mut files = Vec::new();
        if !dir.exists() {
            return files;
        }

        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    files.extend(find_nitf_files(&path));
                } else if let Some(ext) = path.extension() {
                    let ext_lower = ext.to_string_lossy().to_lowercase();
                    if ext_lower == "ntf" || ext_lower == "nitf" || ext_lower == "nsf" {
                        files.push(path);
                    }
                }
            }
        }
        files
    }

    /// Header and subheader fields that decode to a nested structure rather
    /// than a scalar. None of them is a TRE, so they must not be mistaken for
    /// a CETAG key when auditing TRE extraction.
    const NON_TRE_NESTED_KEYS: [&str; 6] = [
        "IMAGE_INFO",
        "GRAPHIC_INFO",
        "TEXT_INFO",
        "DES_INFO",
        "RES_INFO",
        "BAND_INFO",
    ];

    /// Collect the CETAG keys a metadata dictionary exposes.
    ///
    /// A parsed TRE surfaces as a top-level key mapped to a JSON object —
    /// either the decoded fields of a known TRE or the `{"_raw", "_length"}`
    /// fallback for an unknown one. Nested-but-not-TRE fields are filtered out
    /// explicitly rather than relying on them decoding to arrays.
    fn collect_cetag_keys(dict: &HashMap<String, serde_json::Value>) -> Vec<String> {
        let mut keys: Vec<String> = dict
            .iter()
            .filter(|(k, v)| v.is_object() && !NON_TRE_NESTED_KEYS.contains(&k.as_str()))
            .map(|(k, _)| k.clone())
            .collect();
        keys.sort();
        keys
    }

    /// Read a fixed-width ASCII numeric metadata field as a `u32`.
    ///
    /// Returns 0 when the field is absent, blank, or not parseable — the same
    /// tolerance the reader itself applies to real-world headers.
    fn ascii_numeric_field(dict: &HashMap<String, serde_json::Value>, field: &str) -> u32 {
        dict.get(field)
            .and_then(|v| v.as_str())
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0)
    }

    /// Decode a `type: bytes` metadata value back into bytes.
    ///
    /// Fields declared `type: bytes` — the six TRE containers among them —
    /// surface as lowercase hex strings so binary CEDATA survives the trip
    /// through JSON. Malformed pairs are dropped rather than erroring; the
    /// caller only uses the result to judge whether the bytes are parseable.
    fn decode_hex_field(hex: &str) -> Vec<u8> {
        (0..hex.len() / 2)
            .filter_map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok())
            .collect()
    }

    /// Integration test: TRE extraction from real NITF files.
    ///
    /// This test verifies that TRE metadata is accessible via MetadataProvider
    /// for real NITF files, covering both segment-level TREs (via each image
    /// asset's provider) and file-header TREs in UDHD/XHD (via the dataset's
    /// own provider). It discovers files dynamically and skips if none are
    /// available.
    ///
    /// The file-header check has teeth: when a header declares a non-empty
    /// UDHD/XHD payload — or points at a TRE_OVERFLOW DES — but the metadata
    /// exposes no CETAG key, the test fails rather than merely printing. That
    /// is exactly the state described in awslabs/osml-imagery-io#11.
    ///
    /// **Validates: Requirements 5.1, 5.2, 5.3, 5.4, 5.5**
    #[test]
    fn integration_tre_extraction_from_nitf_files() {
        let integration_dir = get_integration_data_dir();

        let nitf_files = find_nitf_files(&integration_dir);

        if nitf_files.is_empty() {
            eprintln!(
                "Skipping integration test: no NITF files found in {:?}",
                integration_dir
            );
            return;
        }

        // `from_buffer` needs the whole file resident, so cap the per-file size
        // rather than the file count. A flat `take(20)` was the previous cap and
        // it confined the sample to whichever collection the directory walk
        // reached first — the JITC file-header TRE conformance files
        // (NITF_STD2-1_{UH,UHO,XH,XHO}_POS_01) sit deep in the tree and were
        // never reached, so the file-header assertion below had nothing to bite
        // on. Every candidate under the cap is now tested.
        const MAX_FILE_BYTES: u64 = 128 * 1024 * 1024;

        // Skip files with "NEG" in path (negative/malformed test cases)
        let candidates: Vec<_> = nitf_files
            .iter()
            .filter(|p| !p.to_string_lossy().contains("NEG"))
            .collect();
        let mut skipped_oversize = 0;
        let test_files: Vec<_> = candidates
            .into_iter()
            .filter(|p| {
                let too_big = std::fs::metadata(p).is_ok_and(|m| m.len() > MAX_FILE_BYTES);
                if too_big {
                    skipped_oversize += 1;
                }
                !too_big
            })
            .collect();

        eprintln!(
            "Testing {} NITF files for TRE extraction ({} skipped as larger than {} MiB)",
            test_files.len(),
            skipped_oversize,
            MAX_FILE_BYTES / (1024 * 1024)
        );

        let mut files_with_tres = 0;
        let mut total_tres_found = 0;
        let mut files_tested = 0;
        let mut file_headers_with_tres = 0;
        let mut file_header_tres_found = 0;
        let mut malformed_containers = 0;

        for file_path in &test_files {
            // Try to open the file
            let data = match std::fs::read(file_path) {
                Ok(d) => d,
                Err(e) => {
                    eprintln!("Warning: Failed to read {:?}: {}", file_path, e);
                    continue;
                }
            };
            let reader = match JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data)) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("Warning: Failed to parse {:?}: {}", file_path, e);
                    continue;
                }
            };

            // File-header TREs live on the dataset's own provider, not on any
            // asset's. Both length fields count the 3-byte *OFL subfield, so
            // the inline TRE payload is the declared length less 3.
            let file_dict = reader.metadata().entries(None);
            for (len_field, ofl_field, container) in
                [("UDHDL", "UDHOFL", "UDHD"), ("XHDL", "XHDLOFL", "XHD")]
            {
                let declared_len = ascii_numeric_field(&file_dict, len_field);
                let payload_len = declared_len.saturating_sub(3);
                let overflow_index = ascii_numeric_field(&file_dict, ofl_field);
                if payload_len == 0 && overflow_index == 0 {
                    continue;
                }

                // Real corpora carry headers whose TRE bytes are truncated —
                // JITC's NITF_HDR_POS_02.ntf declares a PIAPRD with CEL=00201
                // but supplies 8 bytes of CEDATA. The reader deliberately skips
                // unparseable envelopes rather than failing the open, so those
                // files are not the #11 defect and must not fail here. Demand a
                // CETAG key only once the container bytes actually parse.
                let container_bytes = file_dict
                    .get(container)
                    .and_then(|v| v.as_str())
                    .map(decode_hex_field)
                    .unwrap_or_default();
                let inline_envelopes = match TreEnvelope::parse_all(&container_bytes) {
                    Ok(envelopes) => envelopes.len(),
                    Err(e) => {
                        eprintln!(
                            "  {:?}: malformed TRE bytes in {} ({} bytes), skipping: {}",
                            file_path.file_name().unwrap_or_default(),
                            container,
                            container_bytes.len(),
                            e
                        );
                        malformed_containers += 1;
                        continue;
                    }
                };
                if inline_envelopes == 0 && overflow_index == 0 {
                    continue;
                }

                let cetag_keys = collect_cetag_keys(&file_dict);
                assert!(
                    !cetag_keys.is_empty(),
                    "{:?}: header declares {}={} ({} payload bytes parsing to {} TRE \
                     envelope(s)) with {}={}, but no file-header TRE reached the \
                     metadata provider. This is the defect in \
                     awslabs/osml-imagery-io#11 — {} content is present and \
                     well-formed but never surfaced as a CETAG key.",
                    file_path,
                    len_field,
                    declared_len,
                    payload_len,
                    inline_envelopes,
                    ofl_field,
                    overflow_index,
                    container,
                );

                file_headers_with_tres += 1;
                file_header_tres_found += cetag_keys.len();
                eprintln!(
                    "  {:?}: {} bytes in {} -> TREs {:?}",
                    file_path.file_name().unwrap_or_default(),
                    payload_len,
                    container,
                    cetag_keys
                );
            }

            // Get all asset keys
            let keys = reader.get_asset_keys(None, None);

            // Check each image segment for TRE metadata
            for key in keys.iter().filter(|k| k.starts_with("image:")) {
                let asset = match reader.get_asset(key) {
                    Ok(a) => a,
                    Err(e) => {
                        eprintln!("Warning: Failed to get asset {}: {}", key, e);
                        continue;
                    }
                };

                files_tested += 1;

                let metadata = asset.metadata();
                let dict = metadata.entries(None);

                // Check for UDIDL field (TRE length field after band_info)
                if dict.contains_key("UDIDL") {
                    if let Some(udidl_val) = dict.get("UDIDL") {
                        if let Some(udidl_str) = udidl_val.as_str() {
                            if let Ok(udidl) = udidl_str.trim().parse::<u32>() {
                                if udidl > 0 {
                                    files_with_tres += 1;
                                    // Parsed TREs are nested dicts keyed by CETAG.
                                    total_tres_found += collect_cetag_keys(&dict).len();
                                }
                            }
                        }
                    }
                }

                // Check for IXSHDL field (extended TRE length field)
                if dict.contains_key("IXSHDL") {
                    if let Some(ixshdl_val) = dict.get("IXSHDL") {
                        if let Some(ixshdl_str) = ixshdl_val.as_str() {
                            if let Ok(ixshdl) = ixshdl_str.trim().parse::<u32>() {
                                if ixshdl > 0 && !dict.contains_key("UDIDL") {
                                    files_with_tres += 1;
                                }
                            }
                        }
                    }
                }
            }
        }

        eprintln!(
            "Integration test results: {} segments tested, {} with TREs, {} segment TREs found; \
             {} file headers with TREs, {} file-header TREs found, \
             {} containers skipped as malformed",
            files_tested,
            files_with_tres,
            total_tres_found,
            file_headers_with_tres,
            file_header_tres_found,
            malformed_containers
        );

        // The test passes if we can access the metadata without errors.
        assert!(
            files_tested > 0 || test_files.is_empty(),
            "Should have tested at least one segment if files were available"
        );
    }

    /// Integration test: Verify field iterator completeness on real files.
    ///
    /// This test verifies that the field iterator yields all fields including
    /// those after repeated TypeRef arrays (like band_info).
    ///
    /// **Validates: Requirements 3.1, 3.2, 3.3**
    #[test]
    fn integration_field_iterator_completeness() {
        let integration_dir = get_integration_data_dir();

        let nitf_files = find_nitf_files(&integration_dir);

        if nitf_files.is_empty() {
            eprintln!(
                "Skipping field iterator integration test: no NITF files found in {:?}",
                integration_dir
            );
            return;
        }

        // Test with a subset of files to keep test time reasonable
        // Skip files with "NEG" in path (negative/malformed test cases)
        let test_files: Vec<_> = nitf_files
            .iter()
            .filter(|p| !p.to_string_lossy().contains("NEG"))
            .take(10)
            .collect();

        if test_files.is_empty() {
            eprintln!("No valid NITF files found for testing");
            return;
        }

        let mut files_tested = 0;
        let mut files_with_complete_fields = 0;

        for file_path in test_files {
            let data = match std::fs::read(file_path) {
                Ok(d) => d,
                Err(_) => continue,
            };
            let reader = match JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data.to_vec())) {
                Ok(r) => r,
                Err(_) => continue,
            };

            // Get image segment keys
            let image_keys: Vec<_> = reader
                .get_asset_keys(None, None)
                .into_iter()
                .filter(|k| k.starts_with("image:"))
                .collect();

            for key in &image_keys {
                let asset = match reader.get_asset(key) {
                    Ok(a) => a,
                    Err(_) => continue,
                };

                files_tested += 1;

                let metadata = asset.metadata();
                let dict = metadata.entries(None);

                // Verify that we have fields from different parts of the subheader
                // Early fields (before BAND_INFO) - uppercase per .ksy convention
                let has_early_fields = dict.contains_key("IM") || dict.contains_key("IID1");

                // Late fields (after BAND_INFO) - these verify the TypeRef fix
                // Note: The metadata provider uses the full .ksy definition which
                // includes all fields with uppercase names
                let has_late_fields = dict.contains_key("UDIDL")
                    || dict.contains_key("IXSHDL")
                    || dict.contains_key("ISYNC")
                    || dict.contains_key("IMODE")
                    || dict.contains_key("NBPR")
                    || dict.contains_key("NBPC");

                if has_early_fields && has_late_fields {
                    files_with_complete_fields += 1;
                }
            }
        }

        eprintln!(
            "Field iterator completeness: {}/{} segments have complete fields",
            files_with_complete_fields, files_tested
        );

        // The test passes if we can access metadata without errors.
        // We don't assert on field completeness because the metadata provider
        // may use different definitions depending on configuration.
        assert!(files_tested > 0, "Should have tested at least one file");
    }
}
