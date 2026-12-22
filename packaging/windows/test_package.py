"""Tests for package.py: PAM parsing, PNG/ICO encoding, README, and zip output."""

from __future__ import annotations

import struct
import tempfile
import unittest
import zipfile
import zlib
from pathlib import Path
from unittest import mock

import package


def _make_pam(
    width: int,
    height: int,
    rgba: bytes,
    *,
    depth: int = 4,
    maxval: int = 255,
    tupltype: str = "RGB_ALPHA",
    comment: str | None = None,
    crlf: bool = False,
) -> bytes:
    nl = "\r\n" if crlf else "\n"
    lines = ["P7"]
    if comment is not None:
        lines.append(f"# {comment}")
    lines.extend(
        [
            f"WIDTH {width}",
            f"HEIGHT {height}",
            f"DEPTH {depth}",
            f"MAXVAL {maxval}",
            f"TUPLTYPE {tupltype}",
            "ENDHDR",
        ]
    )
    return (nl.join(lines) + nl).encode("ascii") + rgba


def _iter_png_chunks(png: bytes) -> list[tuple[bytes, bytes]]:
    assert png.startswith(package.PNG_SIGNATURE)
    pos = len(package.PNG_SIGNATURE)
    chunks: list[tuple[bytes, bytes]] = []
    while pos < len(png):
        (length,) = struct.unpack(">I", png[pos : pos + 4])
        chunk_type = png[pos + 4 : pos + 8]
        data = png[pos + 8 : pos + 8 + length]
        (crc,) = struct.unpack(">I", png[pos + 8 + length : pos + 12 + length])
        expected_crc = zlib.crc32(data, zlib.crc32(chunk_type)) & 0xFFFFFFFF
        assert crc == expected_crc
        chunks.append((chunk_type, data))
        pos += 12 + length
    assert pos == len(png)
    return chunks


class TempDirCase(unittest.TestCase):
    tmp: Path

    def setUp(self) -> None:
        holder = tempfile.TemporaryDirectory()
        self.addCleanup(holder.cleanup)
        self.tmp = Path(holder.name)

    def repo(self) -> Path:
        root = self.tmp / "repo"
        root.mkdir()
        (root / "LICENSE").write_text("Apache-2.0", encoding="utf-8")
        (root / "NOTICE").write_text("Notice text", encoding="utf-8")
        (root / "Cargo.toml").write_text(
            '[package]\nname = "my-ai-buddy"\nversion = "1.2.3"\n',
            encoding="utf-8",
        )
        return root


class ParsePamTest(unittest.TestCase):
    def test_parses_valid_pam_with_comments_and_crlf(self) -> None:
        rgba = bytes([10, 20, 30, 255, 40, 50, 60, 128])
        pam = _make_pam(2, 1, rgba, comment="generated icon", crlf=True)
        width, height, parsed = package.parse_pam(pam)
        self.assertEqual((width, height, parsed), (2, 1, rgba))

    def test_rejects_invalid_pam_inputs(self) -> None:
        rgba = bytes([1, 2, 3, 4])
        cases = [
            ("wrong magic", b"P6\nWIDTH 1\nHEIGHT 1\nENDHDR\n" + rgba),
            ("missing endhdr", b"P7\nWIDTH 1\nHEIGHT 1\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\n"),
            ("wrong depth", _make_pam(1, 1, rgba, depth=3)),
            ("wrong maxval", _make_pam(1, 1, rgba, maxval=65535)),
            ("wrong tupltype", _make_pam(1, 1, rgba, tupltype="RGB")),
            ("zero width", _make_pam(0, 1, b"")),
            ("truncated payload", _make_pam(1, 1, rgba[:3])),
            ("extra payload", _make_pam(1, 1, rgba + b"\x00")),
        ]
        for label, raw in cases:
            with self.subTest(label=label), self.assertRaises(package.PackagingError):
                package.parse_pam(raw)


class EncodePngTest(unittest.TestCase):
    def test_encodes_valid_png_signature_chunks_and_pixels(self) -> None:
        rgba = bytes(
            [
                255,
                0,
                0,
                255,
                0,
                255,
                0,
                128,
                0,
                0,
                255,
                255,
                10,
                20,
                30,
                0,
            ]
        )
        png = package.encode_png(2, 2, rgba)
        self.assertTrue(png.startswith(package.PNG_SIGNATURE))
        chunks = _iter_png_chunks(png)
        self.assertEqual([t for t, _ in chunks], [b"IHDR", b"IDAT", b"IEND"])

        ihdr = struct.unpack(">IIBBBBB", chunks[0][1])
        self.assertEqual(ihdr, (2, 2, 8, 6, 0, 0, 0))
        self.assertEqual(chunks[2][1], b"")

        raw = zlib.decompress(chunks[1][1])
        expected = b"\x00" + rgba[:8] + b"\x00" + rgba[8:]
        self.assertEqual(raw, expected)

    def test_rejects_bad_dimensions_or_buffer_length(self) -> None:
        with self.assertRaises(package.PackagingError):
            package.encode_png(0, 2, b"")
        with self.assertRaises(package.PackagingError):
            package.encode_png(2, 2, b"\x00" * 4)


class BuildIcoTest(unittest.TestCase):
    def test_builds_png_in_ico_with_256_encoded_as_zero(self) -> None:
        png16 = package.encode_png(1, 1, b"\x11\x22\x33\xff")
        png256 = package.encode_png(1, 1, b"\xaa\xbb\xcc\x80")
        ico = package.build_ico([(16, png16), (256, png256)])

        reserved, ico_type, count = struct.unpack("<HHH", ico[:6])
        self.assertEqual((reserved, ico_type, count), (0, 1, 2))

        e0 = struct.unpack("<BBBBHHII", ico[6:22])
        e1 = struct.unpack("<BBBBHHII", ico[22:38])
        self.assertEqual(e0, (16, 16, 0, 0, 1, 32, len(png16), 38))
        self.assertEqual(e1, (0, 0, 0, 0, 1, 32, len(png256), 38 + len(png16)))
        self.assertEqual(ico[e0[7] : e0[7] + e0[6]], png16)
        self.assertEqual(ico[e1[7] : e1[7] + e1[6]], png256)

    def test_rejects_empty_or_invalid_entries(self) -> None:
        with self.assertRaises(package.PackagingError):
            package.build_ico([])
        with self.assertRaises(package.PackagingError):
            package.build_ico([(0, b"png")])
        with self.assertRaises(package.PackagingError):
            package.build_ico([(512, b"png")])
        with self.assertRaises(package.PackagingError):
            package.build_ico([(16, b"")])


class PackageOutputTest(TempDirCase):
    def test_output_path_format(self) -> None:
        root = self.repo()
        path = package.output_path(root, package.version(root), "x86_64")
        self.assertEqual(path, root / "dist" / "MyAIBuddy-1.2.3-x86_64-windows.zip")

    def test_write_zip_places_entries_under_top_level_folder_deterministically(self) -> None:
        entries = {
            "README.txt": b"hello",
            "MyAIBuddy.exe": b"mz-stub",
            "MyAIBuddy.ico": b"ico-stub",
            "LICENSE": b"Apache-2.0",
            "NOTICE": b"Notice",
            "THIRD-PARTY-LICENSES.txt": b"crates",
        }
        out_a = self.tmp / "a.zip"
        out_b = self.tmp / "b.zip"
        package.write_zip(out_a, entries)
        package.write_zip(out_b, dict(reversed(list(entries.items()))))

        self.assertEqual(out_a.read_bytes(), out_b.read_bytes())
        with zipfile.ZipFile(out_a) as zf:
            expected_names = sorted(f"MyAIBuddy/{name}" for name in entries)
            self.assertEqual(zf.namelist(), expected_names)
            for name, content in entries.items():
                self.assertEqual(zf.read(f"MyAIBuddy/{name}"), content)
                info = zf.getinfo(f"MyAIBuddy/{name}")
                self.assertEqual(info.date_time, package.ARCHIVE_TIMESTAMP)

    def test_write_zip_rejects_traversal_names(self) -> None:
        out = self.tmp / "bad.zip"
        for bad in ("", "sub/file.txt", "sub\\file.txt", "..", "."):
            with self.subTest(bad=bad), self.assertRaises(package.PackagingError):
                package.write_zip(out, {bad: b"x"})

    def test_readme_text_covers_tester_notes_without_internal_terms(self) -> None:
        text = package.readme_text("0.5.0")
        lower = text.lower()
        for expected in (
            "0.5.0",
            "unzip",
            "myaibuddy.exe",
            "smartscreen",
            "more info",
            "run anyway",
            "system tray",
            "%appdata%\\my-ai-buddy",
            "windows credential manager",
            "global hotkeys",
            "paste",
            "screen capture",
            "launcher",
        ):
            self.assertIn(expected, lower)

    def test_unsupported_target_fails_before_running_cargo(self) -> None:
        root = self.repo()
        with (
            mock.patch.object(package, "run") as run_mock,
            self.assertRaisesRegex(package.PackagingError, "unsupported target"),
        ):
            package.build(root, "x86_64-unknown-linux-gnu")
        run_mock.assert_not_called()

    def test_build_packs_expected_zip_entries(self) -> None:
        root = self.repo()
        target = package.DEFAULT_TARGET
        exe = root / "target" / target / "release" / "my-ai-buddy.exe"
        exe.parent.mkdir(parents=True)
        exe.write_bytes(b"fake-pe")

        icons_dir = root / package.ICONS_REL_DIR
        icons_dir.mkdir(parents=True)
        for size in package.ICON_SIZES:
            rgba = bytes([1, 2, 3, 255]) * (size * size)
            (icons_dir / f"app_{size}.pam").write_bytes(_make_pam(size, size, rgba))

        with (
            mock.patch.object(package, "run") as run_mock,
            mock.patch.object(package, "collect_notices", return_value="third-party notices\n"),
        ):
            out = package.build(root, target)

        self.assertEqual(out, root / "dist" / "MyAIBuddy-1.2.3-x86_64-windows.zip")
        self.assertEqual(run_mock.call_count, 2)
        with zipfile.ZipFile(out) as zf:
            self.assertEqual(
                set(zf.namelist()),
                {
                    "MyAIBuddy/MyAIBuddy.exe",
                    "MyAIBuddy/MyAIBuddy.ico",
                    "MyAIBuddy/LICENSE",
                    "MyAIBuddy/NOTICE",
                    "MyAIBuddy/THIRD-PARTY-LICENSES.txt",
                    "MyAIBuddy/README.txt",
                },
            )
            self.assertEqual(zf.read("MyAIBuddy/MyAIBuddy.exe"), b"fake-pe")
            ico = zf.read("MyAIBuddy/MyAIBuddy.ico")
            self.assertEqual(struct.unpack("<HHH", ico[:6]), (0, 1, len(package.ICON_SIZES)))


if __name__ == "__main__":
    unittest.main()
