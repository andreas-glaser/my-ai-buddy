#!/usr/bin/env python3
"""Builds the portable Windows 64-bit zip package.

    package.py build [--target TRIPLE]

Builds the release executable, renders MyAIBuddy.ico from the project logo via
the icon export test, collects THIRD-PARTY-LICENSES.txt for the shipped crates,
writes a short tester README.txt, and packs everything inside a top-level
MyAIBuddy/ folder in dist/MyAIBuddy-<version>-x86_64-windows.zip.

Standard library only.
"""

from __future__ import annotations

import argparse
import os
import struct
import sys
import tempfile
import zipfile
import zlib
from collections.abc import Mapping
from pathlib import Path

_PACKAGING_ROOT = Path(__file__).resolve().parents[1]
if str(_PACKAGING_ROOT) not in sys.path:
    sys.path.insert(0, str(_PACKAGING_ROOT))

from common import (  # noqa: E402
    APP_ID,
    DISPLAY_NAME,
    PackagingError,
    collect_notices,
    run,
    version,
)

__all__ = [
    "APP_ID",
    "DEFAULT_TARGET",
    "DISPLAY_NAME",
    "ICON_SIZES",
    "TARGETS",
    "PackagingError",
    "build",
    "build_ico",
    "build_ico_from_pams",
    "encode_png",
    "output_path",
    "parse_pam",
    "readme_text",
    "version",
    "write_zip",
]

DEFAULT_TARGET = "x86_64-pc-windows-msvc"
# Rust target triple -> archive architecture name.
TARGETS = {
    "x86_64-pc-windows-msvc": "x86_64",
}
ICON_SIZES: tuple[int, ...] = (16, 32, 48, 64, 256)
ICONS_REL_DIR = Path(".cache/shots/icons")
ARCHIVE_TIMESTAMP = (1980, 1, 1, 0, 0, 0)
PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"
ROOT = Path(__file__).resolve().parents[2]


def output_path(root: Path, release: str, arch: str) -> Path:
    return root / "dist" / f"{DISPLAY_NAME}-{release}-{arch}-windows.zip"


def parse_pam(data: bytes) -> tuple[int, int, bytes]:
    """Parses a binary P7 PAM image with RGB_ALPHA tuples and MAXVAL 255."""
    header_end_marker = b"ENDHDR\n"
    crlf_marker = b"ENDHDR\r\n"

    idx = data.find(b"\n")
    if idx == -1 or data[:idx].rstrip(b"\r") != b"P7":
        raise PackagingError("invalid PAM image: expected P7 header")

    pos = idx + 1
    fields: dict[str, str] = {}
    pixel_offset: int | None = None
    while pos < len(data):
        if data.startswith(header_end_marker, pos):
            pixel_offset = pos + len(header_end_marker)
            break
        if data.startswith(crlf_marker, pos):
            pixel_offset = pos + len(crlf_marker)
            break
        line_end = data.find(b"\n", pos)
        if line_end == -1:
            break
        line = data[pos:line_end].rstrip(b"\r")
        pos = line_end + 1
        if not line or line.startswith(b"#"):
            continue
        try:
            text = line.decode("ascii")
        except UnicodeDecodeError as error:
            raise PackagingError("invalid PAM image: non-ASCII header line") from error
        key, _, value = text.partition(" ")
        fields[key] = value.strip()

    if pixel_offset is None:
        raise PackagingError("invalid PAM image: missing ENDHDR")

    try:
        width = int(fields["WIDTH"])
        height = int(fields["HEIGHT"])
        depth = int(fields["DEPTH"])
        maxval = int(fields["MAXVAL"])
    except (KeyError, ValueError) as error:
        raise PackagingError("invalid PAM image: missing or non-integer header field") from error

    tupltype = fields.get("TUPLTYPE")
    if width <= 0 or height <= 0:
        raise PackagingError(f"invalid PAM image dimensions: {width}x{height}")
    if depth != 4 or maxval != 255 or tupltype != "RGB_ALPHA":
        raise PackagingError(
            f"unsupported PAM format: depth={depth}, maxval={maxval}, tupltype={tupltype!r}"
        )

    rgba = data[pixel_offset:]
    expected = width * height * 4
    if len(rgba) != expected:
        raise PackagingError(
            f"invalid PAM image payload length: expected {expected} bytes, got {len(rgba)}"
        )
    return width, height, rgba


def _png_chunk(chunk_type: bytes, data: bytes) -> bytes:
    crc = zlib.crc32(chunk_type)
    crc = zlib.crc32(data, crc) & 0xFFFFFFFF
    return struct.pack(">I", len(data)) + chunk_type + data + struct.pack(">I", crc)


def encode_png(width: int, height: int, rgba: bytes) -> bytes:
    """Encodes straight or premultiplied 8-bit RGBA pixels into a PNG byte stream."""
    if width <= 0 or height <= 0:
        raise PackagingError(f"invalid PNG dimensions: {width}x{height}")
    expected = width * height * 4
    if len(rgba) != expected:
        raise PackagingError(
            f"invalid PNG RGBA buffer length: expected {expected} bytes, got {len(rgba)}"
        )
    stride = width * 4
    raw = bytearray()
    for row in range(height):
        raw.append(0)  # Filter type 0 (None)
        start = row * stride
        raw.extend(rgba[start : start + stride])
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    idat = zlib.compress(bytes(raw), level=9)
    return (
        PNG_SIGNATURE
        + _png_chunk(b"IHDR", ihdr)
        + _png_chunk(b"IDAT", idat)
        + _png_chunk(b"IEND", b"")
    )


def build_ico(png_entries: list[tuple[int, bytes]]) -> bytes:
    """Packs square PNG images into a modern PNG-in-ICO container."""
    if not png_entries:
        raise PackagingError("cannot build ICO without at least one image")
    header = struct.pack("<HHH", 0, 1, len(png_entries))
    offset = 6 + 16 * len(png_entries)
    directory = bytearray()
    payloads = bytearray()
    for size, png_bytes in png_entries:
        if not 1 <= size <= 256:
            raise PackagingError(f"ICO image size must be in 1..=256, got {size}")
        if not png_bytes:
            raise PackagingError(f"ICO image payload for size {size} is empty")
        dim = 0 if size == 256 else size
        directory.extend(
            struct.pack(
                "<BBBBHHII",
                dim,
                dim,
                0,
                0,
                1,
                32,
                len(png_bytes),
                offset,
            )
        )
        payloads.extend(png_bytes)
        offset += len(png_bytes)
    return header + bytes(directory) + bytes(payloads)


def build_ico_from_pams(icons_dir: Path, output_ico: Path) -> bytes:
    """Converts exported app_<size>.pam files into a multi-size .ico file."""
    entries: list[tuple[int, bytes]] = []
    for size in ICON_SIZES:
        pam_path = icons_dir / f"app_{size}.pam"
        if not pam_path.is_file():
            raise PackagingError(f"missing exported icon file: {pam_path}")
        width, height, rgba = parse_pam(pam_path.read_bytes())
        if width != size or height != size:
            raise PackagingError(
                f"exported icon {pam_path.name} has size {width}x{height}, expected {size}x{size}"
            )
        entries.append((size, encode_png(width, height, rgba)))
    ico_bytes = build_ico(entries)
    output_ico.parent.mkdir(parents=True, exist_ok=True)
    output_ico.write_bytes(ico_bytes)
    return ico_bytes


def readme_text(release: str) -> str:
    """Short tester guide included inside the portable Windows zip."""
    return (
        f"{DISPLAY_NAME} {release} for Windows (x86_64)\n" + "=" * 42 + "\n\n"
        "Getting started\n"
        "---------------\n"
        f"1. Unzip the {DISPLAY_NAME} folder anywhere you like (for example, your Desktop or\n"
        "   a Programs folder).\n"
        f"2. Run {DISPLAY_NAME}.exe.\n"
        "3. Because this build is not code-signed yet, Windows SmartScreen may show a\n"
        '   warning. Click "More info" and then "Run anyway" to launch it.\n'
        f"4. {DISPLAY_NAME} lives in the system tray (notification area near the clock).\n"
        "   Open the tray icon menu to open Settings, view history, or quit.\n\n"
        "Files and secrets\n"
        "-----------------\n"
        f"- Settings and app data are stored in: %APPDATA%\\{APP_ID}\n"
        "- API keys are stored securely in Windows Credential Manager.\n\n"
        "Notes for Windows v1 testers\n"
        "----------------------------\n"
        "This is an early Windows build. Please report any rough edges you hit with:\n"
        "- Global hotkeys (conflicts, modifier keys, or wake-from-sleep behavior)\n"
        "- Paste / text insertion into your target apps\n"
        "- Screen capture (multi-monitor layouts and DPI scaling)\n"
        "- Launcher (finding installed apps and Start Menu shortcuts)\n\n"
        "Licenses\n"
        "--------\n"
        "See LICENSE, NOTICE, and THIRD-PARTY-LICENSES.txt in this folder.\n"
    )


def write_zip(output: Path, entries: Mapping[str, bytes]) -> None:
    """Writes a clean, deterministic zip with all entries under MyAIBuddy/."""
    for name in entries:
        if not name or "/" in name or "\\" in name or name in (".", ".."):
            raise PackagingError(f"invalid archive entry name: {name!r}")

    output.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{output.name}.", dir=output.parent)
    tmp_path = Path(tmp_name)
    try:
        os.close(fd)
        with zipfile.ZipFile(tmp_path, mode="w") as archive:
            for name in sorted(entries):
                info = zipfile.ZipInfo(
                    filename=f"{DISPLAY_NAME}/{name}",
                    date_time=ARCHIVE_TIMESTAMP,
                )
                info.compress_type = zipfile.ZIP_DEFLATED
                info.create_system = 0
                info.external_attr = 0o644 << 16
                archive.writestr(info, entries[name], compresslevel=9)
        os.replace(tmp_path, output)
    except Exception:
        tmp_path.unlink(missing_ok=True)
        raise


def build(root: Path, target: str) -> Path:
    """Builds the Windows release binary and packs the portable zip archive."""
    arch = TARGETS.get(target)
    if arch is None:
        raise PackagingError(f"unsupported target {target}; use one of {', '.join(TARGETS)}")

    run(["cargo", "build", "--release", "--locked", "--target", target], root)
    binary = root / "target" / target / "release" / f"{APP_ID}.exe"
    if not binary.is_file():
        raise PackagingError(f"expected built executable not found at {binary}")

    release = version(root)
    run(["cargo", "test", "--locked", "--", "--ignored", "export_icons"], root)
    work = root / ".cache" / "windows"
    ico_bytes = build_ico_from_pams(root / ICONS_REL_DIR, work / f"{DISPLAY_NAME}.ico")

    notices = collect_notices(root, target)
    notices_path = work / "THIRD-PARTY-LICENSES.txt"
    notices_path.parent.mkdir(parents=True, exist_ok=True)
    notices_path.write_text(notices, encoding="utf-8")

    readme = readme_text(release)
    (work / "README.txt").write_text(readme, encoding="utf-8")

    entries = {
        f"{DISPLAY_NAME}.exe": binary.read_bytes(),
        f"{DISPLAY_NAME}.ico": ico_bytes,
        "LICENSE": (root / "LICENSE").read_bytes(),
        "NOTICE": (root / "NOTICE").read_bytes(),
        "THIRD-PARTY-LICENSES.txt": notices.encode("utf-8"),
        "README.txt": readme.encode("utf-8"),
    }
    output = output_path(root, release, arch)
    write_zip(output, entries)
    return output


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Build the MyAIBuddy Windows zip package.")
    commands = parser.add_subparsers(dest="command", required=True)
    build_parser = commands.add_parser(
        "build",
        help="build dist/MyAIBuddy-<version>-x86_64-windows.zip",
    )
    build_parser.add_argument(
        "--target",
        default=DEFAULT_TARGET,
        choices=sorted(TARGETS),
        help=f"Rust target triple (default: {DEFAULT_TARGET})",
    )
    args = parser.parse_args(argv)
    try:
        print(build(ROOT, args.target))
    except PackagingError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
