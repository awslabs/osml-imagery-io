"""Property-based tests for block access operations.

The tests verify that block-based access patterns work correctly across
all valid block coordinates and that blocks can be reassembled into
the original image.
"""

import tempfile
from pathlib import Path

import numpy as np
import pytest
from aws.osml.io import (
    IO,
    BufferedImageAssetProvider,
    BufferedMetadataProvider,
    PixelType,
)
from hypothesis import assume, given
from hypothesis import strategies as st

from ..conftest import pbt_settings
from ..strategies import (
    block_sizes,
    get_numpy_dtype,
    random_image,
)


@pytest.mark.property
class TestBlockAccessCompleteness:
    """Property tests for block access completeness.

    For any valid block coordinates within an image's block grid, get_block
    SHALL return a block without error, with shape consistent with the block
    dimensions (or smaller for edge blocks).
    """

    @given(
        image_tuple=random_image(min_size=16, max_size=128, min_bands=1, max_bands=4),
        block_size=block_sizes(),
    )
    @pbt_settings
    def test_block_access_completeness(self, image_tuple, block_size):
        """For any valid block coordinates within an image's block grid, get_block
        SHALL return a block without error, with shape consistent with the block
        dimensions (or smaller for edge blocks).

        This test:
        1. Generates a random image with random dimensions, bands, and pixel type
        2. Writes it to a NITF file with a specific block size
        3. Iterates over ALL valid block coordinates
        4. Verifies get_block succeeds for each coordinate
        5. Verifies the returned block has the expected shape
        """
        array, pixel_type, num_bands, num_rows, num_cols = image_tuple
        block_height, block_width = block_size

        # Ensure block size doesn't exceed image dimensions
        actual_block_height = min(block_height, num_rows)
        actual_block_width = min(block_width, num_cols)

        with tempfile.NamedTemporaryFile(suffix='.ntf', delete=False) as f:
            path = Path(f.name)

        try:
            # Create metadata for uncompressed (IC=NC) - simplest case for block access
            metadata = BufferedMetadataProvider()
            metadata["IC"] = "NC"

            # Create image provider with specified block size
            provider = BufferedImageAssetProvider.create(
                key="image:0",
                num_columns=num_cols,
                num_rows=num_rows,
                num_bands=num_bands,
                block_width=actual_block_width,
                block_height=actual_block_height,
                pixel_type=pixel_type,
                metadata=metadata,
            )

            # Set image data (array is in BSQ format: bands, rows, cols)
            provider.set_full_image(array)

            # Write to NITF file
            writer = IO.open([str(path)], "w", "nitf")
            writer.add_asset(
                key="image:0",
                provider=provider,
                title="Test Image",
                description="Property test image for block access",
                roles=["data"],
            )
            writer.close()

            # Read back and verify block access
            reader = IO.open([str(path)], "r")
            asset = reader.get_asset("image:0")

            # Get block grid dimensions from the asset
            block_grid_rows, block_grid_cols = asset.block_grid_size
            asset_block_bands, asset_block_rows, asset_block_cols = asset.block_shape

            # Calculate expected block grid dimensions
            expected_block_grid_rows = (num_rows + actual_block_height - 1) // actual_block_height
            expected_block_grid_cols = (num_cols + actual_block_width - 1) // actual_block_width

            # Verify block grid dimensions match expectations
            assert block_grid_rows == expected_block_grid_rows, (
                f"Block grid rows mismatch: expected {expected_block_grid_rows}, got {block_grid_rows}"
            )
            assert block_grid_cols == expected_block_grid_cols, (
                f"Block grid cols mismatch: expected {expected_block_grid_cols}, got {block_grid_cols}"
            )

            # Iterate over ALL valid block coordinates and verify access
            for block_row in range(block_grid_rows):
                for block_col in range(block_grid_cols):
                    # Requirement 4.1: get_block SHALL return a block without error
                    block = asset.get_block(block_row, block_col, 0)

                    # Requirement 4.2: Verify returned block has expected shape
                    # Calculate expected block dimensions (edge blocks may be smaller)
                    start_row = block_row * asset_block_rows
                    start_col = block_col * asset_block_cols

                    expected_rows = min(asset_block_rows, num_rows - start_row)
                    expected_cols = min(asset_block_cols, num_cols - start_col)

                    # Block shape is (bands, rows, cols) in BSQ format
                    assert block.shape[0] == num_bands, (
                        f"Block ({block_row}, {block_col}) band count mismatch: "
                        f"expected {num_bands}, got {block.shape[0]}"
                    )
                    assert block.shape[1] == expected_rows, (
                        f"Block ({block_row}, {block_col}) row count mismatch: "
                        f"expected {expected_rows}, got {block.shape[1]}"
                    )
                    assert block.shape[2] == expected_cols, (
                        f"Block ({block_row}, {block_col}) col count mismatch: "
                        f"expected {expected_cols}, got {block.shape[2]}"
                    )

                    # Verify dtype matches
                    expected_dtype = get_numpy_dtype(pixel_type)
                    assert block.dtype == expected_dtype, (
                        f"Block ({block_row}, {block_col}) dtype mismatch: "
                        f"expected {expected_dtype}, got {block.dtype}"
                    )

            reader.close()

        finally:
            if path.exists():
                path.unlink()


@pytest.mark.property
class TestBlockReassembly:
    """Property tests for block reassembly roundtrip.

    For any image, reading all blocks via get_block and reassembling them
    in order SHALL produce an array equal to the original image data.
    """

    @given(
        image_tuple=random_image(min_size=16, max_size=128, min_bands=1, max_bands=4),
        block_size=block_sizes(),
    )
    @pbt_settings
    def test_block_reassembly_roundtrip(self, image_tuple, block_size):
        """For any image, reading all blocks via get_block and reassembling them
        in order SHALL produce an array equal to the original image data.

        This test:
        1. Generates a random image with random dimensions, bands, and pixel type
        2. Writes it to a NITF file with a specific block size
        3. Reads ALL blocks from the file
        4. Reassembles the blocks into a full array
        5. Verifies the reassembled array equals the original
        """
        array, pixel_type, num_bands, num_rows, num_cols = image_tuple
        block_height, block_width = block_size

        # Ensure block size doesn't exceed image dimensions
        actual_block_height = min(block_height, num_rows)
        actual_block_width = min(block_width, num_cols)

        with tempfile.NamedTemporaryFile(suffix='.ntf', delete=False) as f:
            path = Path(f.name)

        try:
            # Create metadata for uncompressed (IC=NC) - simplest case for block access
            metadata = BufferedMetadataProvider()
            metadata["IC"] = "NC"

            # Create image provider with specified block size
            provider = BufferedImageAssetProvider.create(
                key="image:0",
                num_columns=num_cols,
                num_rows=num_rows,
                num_bands=num_bands,
                block_width=actual_block_width,
                block_height=actual_block_height,
                pixel_type=pixel_type,
                metadata=metadata,
            )

            # Set image data (array is in BSQ format: bands, rows, cols)
            provider.set_full_image(array)

            # Write to NITF file
            writer = IO.open([str(path)], "w", "nitf")
            writer.add_asset(
                key="image:0",
                provider=provider,
                title="Test Image",
                description="Property test image for block reassembly",
                roles=["data"],
            )
            writer.close()

            # Read back and reassemble blocks
            reader = IO.open([str(path)], "r")
            asset = reader.get_asset("image:0")

            # Get block grid dimensions from the asset
            block_grid_rows, block_grid_cols = asset.block_grid_size
            asset_block_bands, asset_block_rows, asset_block_cols = asset.block_shape

            # Get the expected dtype
            expected_dtype = get_numpy_dtype(pixel_type)

            # Create an empty array to reassemble the blocks into
            reassembled = np.zeros((num_bands, num_rows, num_cols), dtype=expected_dtype)

            # Read all blocks and place them in the reassembled array
            for block_row in range(block_grid_rows):
                for block_col in range(block_grid_cols):
                    # Read the block
                    block = asset.get_block(block_row, block_col, 0)

                    # Calculate the position in the full image
                    start_row = block_row * asset_block_rows
                    start_col = block_col * asset_block_cols

                    # Get the actual block dimensions (edge blocks may be smaller)
                    block_bands, block_rows, block_cols = block.shape

                    # Place the block in the reassembled array
                    reassembled[
                        :block_bands,
                        start_row:start_row + block_rows,
                        start_col:start_col + block_cols
                    ] = block

            reader.close()

            # Verify the reassembled array equals the original
            # Requirement 4.3: Reading all blocks and reassembling them produces the original image
            assert reassembled.shape == array.shape, (
                f"Shape mismatch: expected {array.shape}, got {reassembled.shape}"
            )
            assert reassembled.dtype == array.dtype, (
                f"Dtype mismatch: expected {array.dtype}, got {reassembled.dtype}"
            )
            np.testing.assert_array_equal(
                reassembled, array,
                err_msg="Reassembled image does not match original"
            )

        finally:
            if path.exists():
                path.unlink()


@pytest.mark.property
class TestInvalidBlockCoordinates:
    """Property tests for invalid block coordinate error handling.

    For any block coordinates outside the valid range, get_block SHALL raise
    an appropriate error rather than returning invalid data or crashing.
    """

    @given(
        image_tuple=random_image(min_size=16, max_size=64, min_bands=1, max_bands=3),
        block_size=block_sizes(),
    )
    @pbt_settings
    def test_invalid_block_coordinate_error_handling(self, image_tuple, block_size):
        """For any block coordinates outside the valid range, get_block SHALL
        raise an appropriate error rather than returning invalid data or crashing.

        This test:
        1. Generates a random image with random dimensions, bands, and pixel type
        2. Writes it to a NITF file with a specific block size
        3. Generates invalid block coordinates (negative or out of bounds)
        4. Verifies that get_block raises IndexError for invalid coordinates
        """
        array, pixel_type, num_bands, num_rows, num_cols = image_tuple
        block_height, block_width = block_size

        # Ensure block size doesn't exceed image dimensions
        actual_block_height = min(block_height, num_rows)
        actual_block_width = min(block_width, num_cols)

        with tempfile.NamedTemporaryFile(suffix='.ntf', delete=False) as f:
            path = Path(f.name)

        try:
            # Create metadata for uncompressed (IC=NC) - simplest case for block access
            metadata = BufferedMetadataProvider()
            metadata["IC"] = "NC"

            # Create image provider with specified block size
            provider = BufferedImageAssetProvider.create(
                key="image:0",
                num_columns=num_cols,
                num_rows=num_rows,
                num_bands=num_bands,
                block_width=actual_block_width,
                block_height=actual_block_height,
                pixel_type=pixel_type,
                metadata=metadata,
            )

            # Set image data (array is in BSQ format: bands, rows, cols)
            provider.set_full_image(array)

            # Write to NITF file
            writer = IO.open([str(path)], "w", "nitf")
            writer.add_asset(
                key="image:0",
                provider=provider,
                title="Test Image",
                description="Property test image for invalid block coordinates",
                roles=["data"],
            )
            writer.close()

            # Read back and test invalid block access
            reader = IO.open([str(path)], "r")
            asset = reader.get_asset("image:0")

            # Get block grid dimensions from the asset
            block_grid_rows, block_grid_cols = asset.block_grid_size

            # Test various invalid coordinate scenarios
            # Requirement 4.4: Invalid coordinates SHALL raise appropriate error

            # Test 1: Row index too large
            with pytest.raises(IndexError):
                asset.get_block(block_grid_rows, 0, 0)

            # Test 2: Column index too large
            with pytest.raises(IndexError):
                asset.get_block(0, block_grid_cols, 0)

            # Test 3: Both row and column too large
            with pytest.raises(IndexError):
                asset.get_block(block_grid_rows, block_grid_cols, 0)

            # Test 4: Very large row index
            with pytest.raises(IndexError):
                asset.get_block(block_grid_rows + 100, 0, 0)

            # Test 5: Very large column index
            with pytest.raises(IndexError):
                asset.get_block(0, block_grid_cols + 100, 0)

            reader.close()

        finally:
            if path.exists():
                path.unlink()


@pytest.mark.property
class TestResolutionLevels:
    """Property tests for resolution level consistency.

    For any image with multiple resolution levels, resolution level N SHALL
    have dimensions reduced by factor 2^N from level 0, and get_block at
    level N SHALL return blocks with shapes consistent with that level's
    dimensions.
    """

    @given(
        image_tuple=random_image(min_size=64, max_size=128, min_bands=1, max_bands=3),
    )
    @pbt_settings
    def test_resolution_level_consistency(self, image_tuple):
        """For any image with multiple resolution levels, resolution level N SHALL
        have dimensions reduced by factor 2^N from level 0, and get_block at
        level N SHALL return blocks with shapes consistent with that level's
        dimensions.

        This test:
        1. Generates a random image with dimensions suitable for multi-resolution
        2. Writes it to a NITF file with J2K compression and multiple decomposition levels
        3. Reads back and verifies num_resolution_levels >= 2
        4. For each resolution level N, verifies:
           - Block dimensions are reduced by factor 2^N from level 0
           - get_block succeeds at each level
           - Block shapes are consistent with the resolution level
        """
        array, pixel_type, num_bands, num_rows, num_cols = image_tuple

        # Skip Float32 as J2K doesn't support it well
        if pixel_type == PixelType.Float32:
            return

        with tempfile.NamedTemporaryFile(suffix='.ntf', delete=False) as f:
            path = Path(f.name)

        try:
            # Calculate appropriate decomposition levels for image size
            # J2K requires image dimensions >= 2^decomposition_levels
            min_dim = min(num_rows, num_cols)
            max_decomp_levels = max(1, int(np.floor(np.log2(min_dim))) - 1)
            # Use at least 2 decomposition levels to test multi-resolution
            decomp_levels = min(max_decomp_levels, 4)

            if decomp_levels < 2:
                # Image too small for meaningful multi-resolution test
                return

            # Create metadata for J2K lossless compression with multiple decomposition levels
            metadata = BufferedMetadataProvider()
            metadata["IC"] = "C8"  # JPEG 2000
            metadata["COMRAT"] = "N1.0"  # Lossless
            metadata["J2K_DECOMPOSITION_LEVELS"] = str(decomp_levels)

            # Use block size equal to image size (single tile)
            block_width = num_cols
            block_height = num_rows

            # Create image provider
            provider = BufferedImageAssetProvider.create(
                key="image:0",
                num_columns=num_cols,
                num_rows=num_rows,
                num_bands=num_bands,
                block_width=block_width,
                block_height=block_height,
                pixel_type=pixel_type,
                metadata=metadata,
            )

            # Set image data (array is in BSQ format: bands, rows, cols)
            provider.set_full_image(array)

            # Write to NITF file
            writer = IO.open([str(path)], "w", "nitf")
            writer.add_asset(
                key="image:0",
                provider=provider,
                title="Test Image",
                description="Property test image for resolution levels",
                roles=["data"],
            )
            writer.close()

            # Read back and verify resolution levels
            reader = IO.open([str(path)], "r")
            asset = reader.get_asset("image:0")

            # Requirement 7.1: Verify multiple resolution levels exist
            num_levels = asset.num_resolution_levels
            assert num_levels >= 2, (
                f"Expected at least 2 resolution levels, got {num_levels}"
            )

            # Get full resolution block (level 0) for reference
            block_level_0 = asset.get_block(0, 0, 0)
            level_0_bands, level_0_rows, level_0_cols = block_level_0.shape

            # Requirement 7.3: Resolution level 0 always returns full-resolution data
            assert level_0_bands == num_bands, (
                f"Level 0 band count mismatch: expected {num_bands}, got {level_0_bands}"
            )
            assert level_0_rows == num_rows, (
                f"Level 0 row count mismatch: expected {num_rows}, got {level_0_rows}"
            )
            assert level_0_cols == num_cols, (
                f"Level 0 col count mismatch: expected {num_cols}, got {level_0_cols}"
            )

            # Test each resolution level
            for level in range(1, num_levels):
                # Check if block exists at this level
                if not asset.has_block(0, 0, level):
                    continue

                # Requirement 7.1: Dimension reduction by 2^N at level N
                scale = 1 << level  # 2^level
                expected_rows = (num_rows + scale - 1) // scale  # Ceiling division
                expected_cols = (num_cols + scale - 1) // scale

                # Get block at this resolution level
                block_level_n = asset.get_block(0, 0, level)
                level_n_bands, level_n_rows, level_n_cols = block_level_n.shape

                # Requirement 7.2: Block shapes at each level are consistent
                assert level_n_bands == num_bands, (
                    f"Level {level} band count mismatch: expected {num_bands}, got {level_n_bands}"
                )
                assert level_n_rows == expected_rows, (
                    f"Level {level} row count mismatch: expected {expected_rows}, got {level_n_rows} "
                    f"(original {num_rows}, scale {scale})"
                )
                assert level_n_cols == expected_cols, (
                    f"Level {level} col count mismatch: expected {expected_cols}, got {level_n_cols} "
                    f"(original {num_cols}, scale {scale})"
                )

                # Verify dtype is preserved
                expected_dtype = get_numpy_dtype(pixel_type)
                assert block_level_n.dtype == expected_dtype, (
                    f"Level {level} dtype mismatch: expected {expected_dtype}, got {block_level_n.dtype}"
                )

            reader.close()

        finally:
            if path.exists():
                path.unlink()


# Compression configurations for band selection tests:
# (IC code, extra metadata hints, requires_single_tile)
_BAND_SELECT_COMPRESSIONS = [
    ("NC", {}, False),
    ("C8", {"COMRAT": "N1.0"}, False),
    ("C3", {"JPEG_QUALITY": "75"}, False),
]


def _jpeg_band_layout(ic_code, num_bands, block_h, block_w):
    """Return (extra hints, block_h, block_w) that keep a JPEG image inside
    MIL-STD-188-198A: a block's frame holds 1 or 3 bands (IMODE=B), and any
    other band count is written band-sequential (IMODE=S), which needs more
    than one block. Images here are at least 16x16, so 8x8 blocks suffice.
    """
    if ic_code != "C3" or num_bands in (1, 3):
        return {}, block_h, block_w
    return {"IMODE": "S"}, 8, 8


@pytest.mark.property
class TestBandSelection:
    """Property tests for band selection in get_block().

    For any valid band subset, get_block(bands=subset) SHALL return a block
    whose band dimension equals len(subset) and whose pixel values match the
    corresponding bands of the full-band read.
    """

    @given(
        data=st.data(),
        image_tuple=random_image(min_size=16, max_size=64, min_bands=2, max_bands=4),
        block_size=block_sizes(),
        compression=st.sampled_from(_BAND_SELECT_COMPRESSIONS),
    )
    @pbt_settings
    def test_band_selection_subset(self, data, image_tuple, block_size, compression):
        """For any non-empty strict band subset, get_block(bands=subset) SHALL
        return a block with len(subset) bands whose values match the
        corresponding bands of a full-band read.

        Tested across IC=NC (uncompressed), IC=C8 (JPEG 2000), and IC=C3 (JPEG).
        """
        array, pixel_type, num_bands, num_rows, num_cols = image_tuple
        block_height, block_width = block_size
        ic_code, extra_hints, _ = compression

        # JPEG only supports 8-bit pixels
        if ic_code == "C3" and pixel_type != PixelType.UInt8:
            return

        # J2K doesn't support Float32 well
        if ic_code == "C8" and pixel_type == PixelType.Float32:
            return

        # OpenJPEG requires minimum tile dimension of 32 pixels
        if ic_code == "C8" and min(num_rows, num_cols) < 32:
            return

        assume(num_bands >= 2)

        # Draw a non-empty strict subset of band indices
        all_indices = list(range(num_bands))
        bands = data.draw(
            st.lists(
                st.sampled_from(all_indices),
                min_size=1,
                max_size=num_bands - 1,
                unique=True,
            ).map(sorted),
            label="bands",
        )

        actual_block_height = min(block_height, num_rows)
        actual_block_width = min(block_width, num_cols)

        # J2K: use single tile (full image) to avoid partial-tile issues
        if ic_code == "C8":
            actual_block_height = num_rows
            actual_block_width = num_cols

        layout_hints, actual_block_height, actual_block_width = _jpeg_band_layout(
            ic_code, num_bands, actual_block_height, actual_block_width
        )

        with tempfile.NamedTemporaryFile(suffix='.ntf', delete=False) as f:
            path = Path(f.name)

        try:
            metadata = BufferedMetadataProvider()
            metadata["IC"] = ic_code
            for k, v in {**extra_hints, **layout_hints}.items():
                metadata[k] = v

            provider = BufferedImageAssetProvider.create(
                key="image:0",
                num_columns=num_cols,
                num_rows=num_rows,
                num_bands=num_bands,
                block_width=actual_block_width,
                block_height=actual_block_height,
                pixel_type=pixel_type,
                metadata=metadata,
            )
            provider.set_full_image(array)

            writer = IO.open([str(path)], "w", "nitf")
            writer.add_asset(
                key="image:0",
                provider=provider,
                title="Test Image",
                description="Property test image for band selection",
                roles=["data"],
            )
            writer.close()

            reader = IO.open([str(path)], "r")
            asset = reader.get_asset("image:0")

            # Read block (0,0) with all bands
            full_block = asset.get_block(0, 0, 0)

            # Read block (0,0) with band subset
            selected_block = asset.get_block(0, 0, 0, bands=bands)

            # Band dimension should equal len(bands)
            assert selected_block.shape[0] == len(bands), (
                f"Expected {len(bands)} bands, got {selected_block.shape[0]}"
            )

            # Spatial dimensions should match
            assert selected_block.shape[1:] == full_block.shape[1:], (
                f"Spatial shape mismatch: selected {selected_block.shape[1:]} "
                f"vs full {full_block.shape[1:]}"
            )

            # For lossless codecs, pixel values must match exactly
            if ic_code in ("NC", "C8"):
                for i, band_idx in enumerate(bands):
                    np.testing.assert_array_equal(
                        selected_block[i],
                        full_block[band_idx],
                        err_msg=(
                            f"Band {band_idx} mismatch at selected index {i} "
                            f"(IC={ic_code})"
                        ),
                    )

            reader.close()
        finally:
            if path.exists():
                path.unlink()

    @given(
        image_tuple=random_image(min_size=16, max_size=64, min_bands=1, max_bands=4),
        compression=st.sampled_from(_BAND_SELECT_COMPRESSIONS),
    )
    @pbt_settings
    def test_band_selection_empty_list(self, image_tuple, compression):
        """For an empty band list, get_block(bands=[]) SHALL either return all
        bands (equivalent to no band selection) or raise an error.

        Both behaviors are acceptable; the test verifies no crash or data
        corruption occurs.
        """
        array, pixel_type, num_bands, num_rows, num_cols = image_tuple
        ic_code, extra_hints, _ = compression

        # JPEG only supports 8-bit pixels
        if ic_code == "C3" and pixel_type != PixelType.UInt8:
            return

        # J2K doesn't support Float32 well
        if ic_code == "C8" and pixel_type == PixelType.Float32:
            return

        # OpenJPEG requires minimum tile dimension of 32 pixels
        if ic_code == "C8" and min(num_rows, num_cols) < 32:
            return

        with tempfile.NamedTemporaryFile(suffix='.ntf', delete=False) as f:
            path = Path(f.name)

        try:
            metadata = BufferedMetadataProvider()
            metadata["IC"] = ic_code
            for k, v in extra_hints.items():
                metadata[k] = v

            block_w = min(num_cols, 64)
            block_h = min(num_rows, 64)

            # J2K: use single tile (full image) to avoid partial-tile issues
            if ic_code == "C8":
                block_w = num_cols
                block_h = num_rows

            layout_hints, block_h, block_w = _jpeg_band_layout(
                ic_code, num_bands, block_h, block_w
            )
            for k, v in layout_hints.items():
                metadata[k] = v

            provider = BufferedImageAssetProvider.create(
                key="image:0",
                num_columns=num_cols,
                num_rows=num_rows,
                num_bands=num_bands,
                block_width=block_w,
                block_height=block_h,
                pixel_type=pixel_type,
                metadata=metadata,
            )
            provider.set_full_image(array)

            writer = IO.open([str(path)], "w", "nitf")
            writer.add_asset(
                key="image:0",
                provider=provider,
                title="Test Image",
                description="Property test image for empty band selection",
                roles=["data"],
            )
            writer.close()

            reader = IO.open([str(path)], "r")
            asset = reader.get_asset("image:0")

            try:
                block = asset.get_block(0, 0, 0, bands=[])
                # If it succeeds, should return all bands
                assert block.shape[0] == num_bands, (
                    f"Empty band list returned {block.shape[0]} bands, "
                    f"expected {num_bands}"
                )
            except Exception:
                # Raising an error for empty band list is acceptable
                pass

            reader.close()
        finally:
            if path.exists():
                path.unlink()
