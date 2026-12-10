#!/usr/bin/env python3
"""Audit the reference-materials index for broken links and stale claims.

Two classes of check:

  Structural (offline)  Every file path, page count, relative link, and TRE/DES
                        lookup row in the index is checked against what is
                        actually on disk. Needs the PDF corpus present locally;
                        checks that need it are reported SKIP when it is absent.

  Link (--online)       Every external URL is fetched. For NGA Standards
                        Registry citations the fetched page must also mention a
                        standard number that appears alongside the link, which
                        catches the failure mode a plain 200-check misses: a
                        live URL pointing at the wrong document.

Usage:
    scripts/check-reference-links.py              # structural checks only
    scripts/check-reference-links.py --online     # also verify every URL
    scripts/check-reference-links.py --online --only-nga
    scripts/check-reference-links.py --json report.json

Exits non-zero if any ERROR-level finding is reported.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import ssl
import subprocess
import sys
import urllib.error
import urllib.request
from collections import defaultdict
from dataclasses import dataclass, field
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
REFDIR = REPO / "reference-materials"

# Files that make claims about the corpus. Each is scanned by every check.
SCANNED = [
    REFDIR / "README.md",
    REFDIR / "CATALOG.md",
    REPO / ".claude" / "rules" / "reference-specs.md",
]

FILE_EXTS = (".pdf", ".xlsx", ".xsd", ".ksy")

# Standard-number shapes used to confirm a citation page is the right document.
STANDARD_NUMBER = re.compile(
    r"""(
        MIL-STD-\d+[A-Z]?(?:-CN\d)?      # MIL-STD-2500C, MIL-STD-188-199
      | MIL-PRF-\d+[A-Z]?                # MIL-PRF-89020B
      | NGA\.STND\.\d+(?:-\d+)?          # NGA.STND.0024-2
      | NGA\.IP\.\d+                     # NGA.IP.0002
      | STDI-\d+                         # STDI-0002, STDI-0006
      | \d{2}-\d{3}r?\d*                 # OGC 19-008r4, 21-026
      | BPJ2K\d*(?:\.\d+)?               # BPJ2K01.20
    )""",
    re.VERBOSE,
)

MD_LINK = re.compile(r"\[([^\]]*)\]\(([^)\s]+)(?:\s+\"[^\"]*\")?\)")
BARE_URL = re.compile(r"(?<![(\[])\bhttps?://[^\s)\]<>\"`]+")
BACKTICKED = re.compile(r"`([^`\n]+?)`")
NGA_ID = re.compile(r"https://nsgreg\.nga\.mil/doc/view\?i=(\d+)")

SEV_ERROR, SEV_WARN, SEV_INFO = "ERROR", "WARN", "INFO"


@dataclass
class Check:
    name: str
    status: str = "PASS"  # PASS | FAIL | SKIP
    detail: str = ""
    findings: list[dict] = field(default_factory=list)

    def add(self, severity: str, message: str, where: str = "") -> None:
        self.findings.append({"severity": severity, "message": message, "where": where})
        if severity == SEV_ERROR:
            self.status = "FAIL"

    def skip(self, why: str) -> "Check":
        self.status, self.detail = "SKIP", why
        return self


def read(path: Path) -> str:
    try:
        return path.read_text(encoding="utf-8")
    except OSError:
        return ""


def scanned_files() -> list[Path]:
    return [p for p in SCANNED if p.exists()]


def corpus_present() -> bool:
    return REFDIR.exists() and any(REFDIR.rglob("*.pdf"))


def stdi_dir() -> Path | None:
    return next(iter(sorted((REFDIR / "JBP").glob("STDI-0002-v*"))), None)


def line_of(text: str, index: int) -> int:
    return text.count("\n", 0, index) + 1


# --------------------------------------------------------------------------- #
# Structural checks
# --------------------------------------------------------------------------- #


def check_local_files() -> Check:
    """Every backticked file path in the index resolves to a real file."""
    c = Check("Local file references resolve")
    if not corpus_present():
        return c.skip("PDF corpus not present; see reference-materials/CATALOG.md")

    by_name: dict[str, list[Path]] = defaultdict(list)
    for root in (REFDIR, REPO / "crates" / "osml-imagery-io" / "structures"):
        if root.exists():
            for p in root.rglob("*"):
                if p.is_file():
                    by_name[p.name].append(p)

    search_roots = [REFDIR, REFDIR / "JBP", REPO / "crates" / "osml-imagery-io" / "structures", REPO]
    if (sd := stdi_dir()):
        search_roots.append(sd)

    checked = 0
    for path in scanned_files():
        txt = read(path)
        seen: set[str] = set()
        for m in BACKTICKED.finditer(txt):
            ref = m.group(1).strip()
            if not ref.lower().endswith(FILE_EXTS) or ref in seen:
                continue
            # A bare suffix such as `.ksy` is prose about a file *type*, not a path.
            if os.path.basename(ref).startswith("."):
                continue
            seen.add(ref)
            checked += 1
            if any((root / ref).exists() for root in search_roots):
                continue
            if by_name.get(os.path.basename(ref)):
                continue
            c.add(
                SEV_ERROR,
                f"referenced file not found anywhere on disk: {ref}",
                f"{path.relative_to(REPO)}:{line_of(txt, m.start())}",
            )
    c.detail = f"{checked} file references checked"
    return c


def check_page_counts() -> Check:
    """A '(N pp)' claim next to a PDF matches that PDF's real page count."""
    c = Check("PDF page counts match")
    if not corpus_present():
        return c.skip("PDF corpus not present")
    if not shutil.which("pdfinfo"):
        return c.skip("pdfinfo not installed (brew install poppler)")

    pdfs = {p.name: p for p in REFDIR.rglob("*.pdf")}
    cache: dict[str, int | None] = {}

    def pages(p: Path) -> int | None:
        if p.name not in cache:
            try:
                out = subprocess.run(
                    ["pdfinfo", str(p)], capture_output=True, text=True, timeout=60
                ).stdout
                m = re.search(r"^Pages:\s+(\d+)", out, re.M)
                cache[p.name] = int(m.group(1)) if m else None
            except (OSError, subprocess.SubprocessError):
                cache[p.name] = None
        return cache[p.name]

    pat = re.compile(r"`([^`\n]+\.pdf)`[^\n]{0,240}?\((\d+)\s*pp?\)", re.I)
    checked = 0
    for path in scanned_files():
        txt = read(path)
        for m in pat.finditer(txt):
            name, claimed = os.path.basename(m.group(1)), int(m.group(2))
            pdf = pdfs.get(name)
            if pdf is None:
                continue  # covered by check_local_files
            actual = pages(pdf)
            checked += 1
            if actual is None:
                c.add(SEV_WARN, f"could not read page count for {name}")
            elif actual != claimed:
                c.add(
                    SEV_ERROR,
                    f"{name}: index claims {claimed} pp, file has {actual} pp",
                    f"{path.relative_to(REPO)}:{line_of(txt, m.start())}",
                )
    c.detail = f"{checked} page-count claims checked"
    return c


def check_relative_links() -> Check:
    """Markdown links to local paths resolve (README <-> CATALOG, docs, source)."""
    c = Check("Relative markdown links resolve")
    checked = 0
    for path in scanned_files():
        txt = read(path)
        for m in MD_LINK.finditer(txt):
            target = m.group(2)
            if target.startswith(("http://", "https://", "mailto:", "#")):
                continue
            checked += 1
            rel = target.split("#", 1)[0]
            if not rel:
                continue
            if not ((path.parent / rel).exists() or (REPO / rel).exists()):
                c.add(
                    SEV_ERROR,
                    f"relative link target does not exist: {target}",
                    f"{path.relative_to(REPO)}:{line_of(txt, m.start())}",
                )
    c.detail = f"{checked} relative links checked"
    return c


def _lookup_tags(readme: str, start: str, end: str | None) -> set[str]:
    """First-column extension tags from a lookup table in README.md."""
    try:
        i = readme.index(start)
    except ValueError:
        return set()
    j = readme.index(end) if end and end in readme else len(readme)
    tags: set[str] = set()
    for line in readme[i:j].splitlines():
        if not line.startswith("|") or set(line) <= set("|- "):
            continue
        cell = line.strip("|").split("|")[0]
        cell = re.sub(r"\*+", "", cell).split("(")[0]
        for part in cell.split(","):
            tok = part.strip()
            if re.fullmatch(r"[A-Za-z][A-Za-z0-9_]{3,19}", tok):
                tags.add(tok.upper())
    return tags


def check_extension_coverage() -> Check:
    """Every .ksy has a lookup row, and every lookup row has a .ksy."""
    c = Check("TRE/DES lookup tables cover crates/osml-imagery-io/structures")
    ds = REPO / "crates" / "osml-imagery-io" / "structures"
    readme = read(REFDIR / "README.md")
    if not ds.exists() or not readme:
        return c.skip("crates/osml-imagery-io/structures or reference-materials/README.md missing")

    groups = {
        "TRE": (ds / "tre", "tre_", "## TRE Lookup", "## DES Lookup"),
        "DES": (ds / "des", "des_", "## DES Lookup", None),
    }
    total = 0
    for kind, (dirpath, prefix, start, end) in groups.items():
        if not dirpath.exists():
            continue
        on_disk = {p.stem[len(prefix):].upper() for p in dirpath.glob(f"{prefix}*.ksy")}
        listed = _lookup_tags(readme, start, end)
        total += len(on_disk)
        for tag in sorted(on_disk - listed):
            c.add(SEV_ERROR, f"{kind} {tag} has a .ksy but no row in the {kind} lookup table")
        # Only flag listed-but-absent for tags that look like real extension tags,
        # to avoid tripping on prose entries such as placeholder notes.
        for tag in sorted(listed - on_disk):
            if re.fullmatch(r"[A-Z][A-Z0-9]{5}", tag):
                c.add(SEV_WARN, f"{kind} lookup table lists {tag} but no {prefix}{tag.lower()}.ksy exists")
    c.detail = f"{total} .ksy definitions cross-checked"
    return c


def check_appendix_mentions() -> Check:
    """Every STDI-0002 appendix on disk is mentioned somewhere in the index."""
    c = Check("STDI-0002 appendices are all accounted for")
    sd = stdi_dir()
    if sd is None:
        return c.skip("STDI-0002 package not present")
    blob = "\n".join(read(p) for p in scanned_files())
    appendices = sorted(
        p.name for p in sd.iterdir() if p.name.startswith("Vol") and p.suffix == ".pdf"
    )
    for name in appendices:
        if name not in blob:
            c.add(SEV_WARN, f"appendix on disk is never mentioned in the index: {name}")
    c.detail = f"{len(appendices)} appendices checked"
    return c


def _canonical_standards(tokens: set[str]) -> set[str]:
    """Drop tokens that are a proper prefix of another, so that a line naming both
    `MIL-STD-2500C-CN1.pdf` and "MIL-STD-2500C Change Notice 1" resolves to the
    single most specific identifier rather than looking like two documents."""
    return {t for t in tokens if not any(o != t and o.startswith(t) for o in tokens)}


def _nga_citations() -> dict[str, list[dict]]:
    """Map NGA doc id -> list of {file, line, label, standards} citation sites."""
    sites: dict[str, list[dict]] = defaultdict(list)
    for path in scanned_files():
        txt = read(path)
        for m in NGA_ID.finditer(txt):
            doc_id = m.group(1)
            ln = line_of(txt, m.start())
            line = txt.splitlines()[ln - 1]
            label = ""
            for lm in MD_LINK.finditer(line):
                if doc_id in lm.group(2):
                    label = lm.group(1).strip()
            sites[doc_id].append(
                {
                    "file": str(path.relative_to(REPO)),
                    "line": ln,
                    "label": label,
                    "context": line.strip(),
                    "standards": sorted(_canonical_standards(set(STANDARD_NUMBER.findall(line)))),
                    "files": sorted(
                        os.path.basename(f)
                        for f in BACKTICKED.findall(line)
                        if f.strip().lower().endswith(FILE_EXTS)
                        and not os.path.basename(f.strip()).startswith(".")
                    ),
                }
            )
    return sites


def check_id_collisions() -> Check:
    """One NGA doc id must not be cited as two different documents."""
    c = Check("NGA citation ids are used consistently")
    sites = _nga_citations()
    for doc_id, uses in sorted(sites.items(), key=lambda kv: int(kv[0])):
        where = "; ".join(f"{u['file']}:{u['line']}" for u in uses)
        standards = _canonical_standards({s for u in uses for s in u["standards"]})
        if len(standards) > 1:
            c.add(
                SEV_ERROR,
                f"i={doc_id} is cited for more than one standard: {', '.join(sorted(standards))}",
                where,
            )
        # One registry entry legitimately hosts a spec plus its change notice, so
        # differing filenames need a human eye rather than an automatic failure.
        docfiles = {f for u in uses for f in u["files"]}
        if len(docfiles) > 1:
            c.add(
                SEV_WARN,
                f"i={doc_id} is cited as the source for {len(docfiles)} different files "
                f"({', '.join(sorted(docfiles))}) — confirm one registry entry really "
                f"hosts them all",
                where,
            )
    # The inverse: one standard cited with two different ids.
    by_standard: dict[str, set[str]] = defaultdict(set)
    for doc_id, uses in sites.items():
        for s in _canonical_standards({s for u in uses for s in u["standards"]}):
            by_standard[s].add(doc_id)
    for standard, ids in sorted(by_standard.items()):
        if len(ids) > 1:
            c.add(
                SEV_ERROR,
                f"{standard} is cited with conflicting ids: {', '.join(sorted(ids, key=int))}",
            )
    c.detail = f"{len(sites)} distinct NGA citation ids checked"
    return c


# --------------------------------------------------------------------------- #
# Link checks (--online)
# --------------------------------------------------------------------------- #


def _fetch(url: str, timeout: int, insecure: bool) -> tuple[int | None, str, str]:
    """Return (status, final_url, body_text). status None means transport failure."""
    ctx = ssl._create_unverified_context() if insecure else None
    req = urllib.request.Request(
        url,
        headers={
            "User-Agent": "osml-imagery-io reference-link-audit (+scripts/check-reference-links.py)",
            "Accept": "text/html,application/xhtml+xml,application/pdf,*/*",
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout, context=ctx) as resp:
            raw = resp.read(600_000)
            charset = resp.headers.get_content_charset() or "utf-8"
            body = raw.decode(charset, errors="replace")
            return resp.status, resp.geturl(), body
    except urllib.error.HTTPError as e:
        return e.code, url, ""
    except Exception as e:  # noqa: BLE001 - transport errors are reported, not raised
        return None, url, f"{type(e).__name__}: {e}"


def _strip_html(html: str) -> str:
    text = re.sub(r"(?is)<(script|style)\b.*?</\1>", " ", html)
    text = re.sub(r"(?s)<[^>]+>", " ", text)
    return re.sub(r"\s+", " ", text)


def check_urls(timeout: int, insecure: bool, only_nga: bool) -> list[Check]:
    """Fetch every external URL; for NGA citations also confirm the document."""
    reach = Check("External URLs are reachable")
    ident = Check("NGA citations point at the expected document")

    urls: dict[str, list[dict]] = defaultdict(list)
    for path in scanned_files():
        txt = read(path)
        for m in MD_LINK.finditer(txt):
            if m.group(2).startswith(("http://", "https://")):
                urls[m.group(2)].append({"file": str(path.relative_to(REPO)), "line": line_of(txt, m.start())})
        for m in BARE_URL.finditer(txt):
            urls[m.group(0).rstrip(".,;")].append(
                {"file": str(path.relative_to(REPO)), "line": line_of(txt, m.start())}
            )

    citations = _nga_citations()
    targets = sorted(u for u in urls if not only_nga or "nsgreg.nga.mil/doc/view" in u)
    if only_nga:
        reach.detail = f"{len(targets)} NGA URLs fetched (--only-nga)"
    else:
        reach.detail = f"{len(targets)} URLs fetched"

    for url in targets:
        where = "; ".join(f"{u['file']}:{u['line']}" for u in urls[url])
        status, final, body = _fetch(url, timeout, insecure)
        if status is None:
            reach.add(SEV_ERROR, f"{url} -> unreachable ({body})", where)
            continue
        if status >= 400:
            reach.add(SEV_ERROR, f"{url} -> HTTP {status}", where)
            continue
        if final != url:
            reach.add(SEV_INFO, f"{url} -> redirected to {final}", where)

        m = NGA_ID.match(url)
        if not m:
            continue
        doc_id = m.group(1)
        expected = sorted({s for site in citations.get(doc_id, []) for s in site["standards"]})
        text = _strip_html(body)
        if not expected:
            ident.add(
                SEV_WARN,
                f"i={doc_id}: no standard number next to the link, so the target cannot be "
                f"verified automatically. Registry page says: {text[:160].strip()!r}",
                where,
            )
            continue
        hit = [s for s in expected if s.lower() in text.lower()]
        if hit:
            ident.findings.append(
                {
                    "severity": SEV_INFO,
                    "message": f"i={doc_id}: confirmed {', '.join(hit)}",
                    "where": where,
                }
            )
        else:
            ident.add(
                SEV_ERROR,
                f"i={doc_id} is cited as {', '.join(expected)} but the registry page does not "
                f"mention it. Page begins: {text[:200].strip()!r}",
                where,
            )

    if only_nga:
        ident.detail = "checked for every fetched NGA citation"
    return [reach, ident]


# --------------------------------------------------------------------------- #


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--online", action="store_true", help="also fetch and verify every external URL")
    ap.add_argument("--only-nga", action="store_true", help="with --online, fetch only NGA registry citations")
    ap.add_argument("--timeout", type=int, default=30, help="per-request timeout in seconds (default 30)")
    ap.add_argument("--insecure", action="store_true", help="skip TLS verification (some .mil hosts)")
    ap.add_argument("--json", metavar="PATH", help="also write the full report as JSON")
    ap.add_argument("--strict", action="store_true", help="treat WARN as failure")
    args = ap.parse_args()

    checks = [
        check_local_files(),
        check_page_counts(),
        check_relative_links(),
        check_extension_coverage(),
        check_appendix_mentions(),
        check_id_collisions(),
    ]
    if args.online:
        checks += check_urls(args.timeout, args.insecure, args.only_nga)

    files = [str(p.relative_to(REPO)) for p in scanned_files()]
    print(f"Auditing: {', '.join(files) or '(none found)'}\n")

    width = max(len(c.name) for c in checks)
    errors = warns = 0
    for c in checks:
        mark = {"PASS": "PASS", "FAIL": "FAIL", "SKIP": "SKIP"}[c.status]
        print(f"[{mark}] {c.name.ljust(width)}  {c.detail}")
        for f in c.findings:
            if f["severity"] == SEV_ERROR:
                errors += 1
            elif f["severity"] == SEV_WARN:
                warns += 1
            if f["severity"] == SEV_INFO and not os.environ.get("REFAUDIT_VERBOSE"):
                continue
            loc = f"  ({f['where']})" if f["where"] else ""
            print(f"         {f['severity']}: {f['message']}{loc}")
    skipped = [c for c in checks if c.status == "SKIP"]
    print(f"\n{errors} error(s), {warns} warning(s), {len(skipped)} check(s) skipped")
    for c in skipped:
        print(f"  skipped: {c.name} — {c.detail}")
    if not args.online:
        print("\nURLs were not fetched. Re-run with --online to verify every link.")

    if args.json:
        Path(args.json).write_text(
            json.dumps(
                {
                    "files": files,
                    "checks": [
                        {"name": c.name, "status": c.status, "detail": c.detail, "findings": c.findings}
                        for c in checks
                    ],
                    "errors": errors,
                    "warnings": warns,
                },
                indent=2,
            ),
            encoding="utf-8",
        )
        print(f"\nJSON report written to {args.json}")

    return 1 if errors or (args.strict and warns) else 0


if __name__ == "__main__":
    sys.exit(main())
