"""Tests for the integration manifest's known-failure (``xfail``) marker."""

import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

from tests.integration import IntegrationManifest, entry_param

REPO_ROOT = Path(__file__).resolve().parents[2]
VALID_NITF = REPO_ROOT / "data" / "unit" / "nitf21-8x8-1band-8bit-nc.ntf"


def _load(tmp_path: Path, body: str) -> IntegrationManifest:
    manifest_path = tmp_path / "manifest.yaml"
    manifest_path.write_text(body)
    return IntegrationManifest.load(manifest_path, tmp_path)


def test_load_reads_xfail_reason(tmp_path):
    manifest = _load(
        tmp_path,
        """
entries:
  - path: known.ntf
    xfail: "needs NITF 2.0 support"
  - path: plain.ntf
  - path: empty.ntf
    xfail: "  "
  - path: off.ntf
    xfail: false
  - path: numeric.ntf
    xfail: 47
""",
    )
    reasons = {entry.path: entry.xfail for entry in manifest.entries}
    assert reasons == {
        "known.ntf": "needs NITF 2.0 support",
        "plain.ntf": None,
        "empty.ntf": None,
        "off.ntf": None,
        "numeric.ntf": "47",
    }
    # A known failure is still a positive test: it expects the file to work.
    assert manifest.get_entry("known.ntf").expected_valid


def test_load_warns_when_xfail_has_an_expected_exception(tmp_path, caplog):
    with caplog.at_level("WARNING", logger="tests.integration"):
        _load(
            tmp_path,
            """
entries:
  - path: both.ntf
    xfail: "reason"
    expected_exception: Exception
""",
        )
    assert "both.ntf" in caplog.text
    assert "expected_exception" in caplog.text


def test_entry_param_marks_only_known_failures(tmp_path):
    manifest = _load(
        tmp_path,
        """
entries:
  - path: dir/known.ntf
    label: KNOWN
    xfail: "reason text"
  - path: dir/plain.ntf
""",
    )
    known, plain = (entry_param(entry) for entry in manifest.entries)

    assert known.id == "known.ntf-KNOWN"
    assert [mark.name for mark in known.marks] == ["xfail"]
    assert known.marks[0].kwargs == {"reason": "reason text", "strict": False}

    assert plain.id == "plain.ntf"
    assert list(plain.marks) == []


def test_integration_run_reports_xfail_and_xpass(tmp_path):
    """Run the real integration test over a synthetic manifest.

    A working file marked ``xfail`` must report ``xpassed`` (not an error), a
    broken one ``xfailed``, and an unmarked working file a plain pass.
    """
    if not VALID_NITF.exists():
        pytest.skip(f"Unit data missing: {VALID_NITF}")
    shutil.copy(VALID_NITF, tmp_path / "works.ntf")
    (tmp_path / "broken.ntf").write_bytes(b"NOT A NITF FILE" * 4)
    (tmp_path / "manifest.yaml").write_text(
        """
entries:
  - path: works.ntf
    label: NOW-FIXED
    xfail: "reason for the fixed file"
  - path: broken.ntf
    label: STILL-BROKEN
    xfail: "reason for the broken file"
  - path: works.ntf
    label: PLAIN
"""
    )

    env = {**os.environ, "OSML_IO_INTEGRATION_DATA": str(tmp_path)}
    result = subprocess.run(
        [
            sys.executable,
            "-m",
            "pytest",
            "tests/integration/test_integration.py",
            "-m",
            "integration",
            "-rxX",
            "-p",
            "no:cacheprovider",
        ],
        cwd=REPO_ROOT,
        env=env,
        capture_output=True,
        text=True,
        timeout=300,
    )
    output = result.stdout + result.stderr

    assert result.returncode == 0, output
    assert re.search(r"\b1 passed\b", output), output
    assert re.search(r"\b1 xfailed\b", output), output
    assert re.search(r"\b1 xpassed\b", output), output
    assert re.search(r"XFAIL .*STILL-BROKEN.*(?: - |\n\s+)reason for the broken file", output), output
    assert re.search(r"XPASS .*NOW-FIXED.* reason for the fixed file", output), output
