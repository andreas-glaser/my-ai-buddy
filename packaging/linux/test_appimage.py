"""Tests for appimage.py: packaging pieces and the per-user install, no cargo needed."""

from __future__ import annotations

import os
import tempfile
import unittest
from pathlib import Path
from typing import Any

import appimage


def _metadata() -> dict[str, Any]:
    def node(pid: str, deps: list[tuple[str, str | None]]) -> dict[str, Any]:
        return {
            "id": pid,
            "deps": [{"pkg": d, "dep_kinds": [{"kind": kind}]} for d, kind in deps],
        }

    packages = [
        {
            "id": i,
            "name": i,
            "version": "1.0.0",
            "license": "MIT",
            "manifest_path": f"/work/r/{i}/Cargo.toml",
        }
        for i in ("app", "gtk", "glib", "tempdir", "cc")
    ]
    return {
        "packages": packages,
        "resolve": {
            "root": "app",
            "nodes": [
                node("app", [("gtk", None), ("tempdir", "dev"), ("cc", "build")]),
                node("gtk", [("glib", None)]),
                node("glib", []),
                node("tempdir", []),
                node("cc", []),
            ],
        },
    }


class TempDirCase(unittest.TestCase):
    tmp: Path

    def setUp(self) -> None:
        holder = tempfile.TemporaryDirectory()
        self.addCleanup(holder.cleanup)
        self.tmp = Path(holder.name)

    def repo(self) -> Path:
        root = self.tmp / "repo"
        (root / "assets" / "logo").mkdir(parents=True)
        (root / "assets" / "logo" / "logo-dark.svg").write_text("<svg/>", encoding="utf-8")
        (root / "LICENSE").write_text("Apache", encoding="utf-8")
        (root / "NOTICE").write_text("Notice", encoding="utf-8")
        (root / "Cargo.toml").write_text(
            '[package]\nname = "x"\nversion = "1.2.3"\n', encoding="utf-8"
        )
        return root


class DesktopEntryTest(unittest.TestCase):
    def test_names_the_app_and_quotes_odd_paths(self) -> None:
        entry = appimage.desktop_entry("/home/a/Applications/MyAIBuddy.AppImage")
        self.assertIn("Name=MyAIBuddy\n", entry)
        self.assertIn("Exec=/home/a/Applications/MyAIBuddy.AppImage\n", entry)
        self.assertIn("Icon=my-ai-buddy\n", entry)
        self.assertIn("StartupWMClass=my-ai-buddy\n", entry)
        self.assertEqual(appimage.exec_quote("/home/a b/x$y"), '"/home/a b/x\\$y"')
        self.assertEqual(appimage.exec_quote("/opt/100%"), "/opt/100%%")


class NoticesTest(TempDirCase):
    def test_only_linked_crates_are_listed(self) -> None:
        names = [p["name"] for p in appimage.shipped_packages(_metadata())]
        self.assertEqual(names, ["glib", "gtk"], "dev and build-only crates are not shipped")

    def test_notices_carry_each_crates_license_files(self) -> None:
        (self.tmp / "r" / "gtk").mkdir(parents=True)
        (self.tmp / "r" / "gtk" / "LICENSE-MIT").write_text("MIT text for gtk", encoding="utf-8")
        (self.tmp / "r" / "gtk" / "README.md").write_text("not a license", encoding="utf-8")
        (self.tmp / "r" / "glib").mkdir(parents=True)
        packages = appimage.shipped_packages(_metadata())
        text = appimage.third_party_notices(
            packages, lambda p: self.tmp / Path(p).relative_to("/work")
        )
        self.assertIn("gtk 1.0.0 (MIT)", text)
        self.assertIn("MIT text for gtk", text)
        self.assertNotIn("not a license", text)
        self.assertIn("glib 1.0.0 (MIT)", text)
        self.assertIn("no license file in the crate", text)


class StageTest(TempDirCase):
    def test_lays_out_the_appdir(self) -> None:
        root = self.repo()
        binary = self.tmp / "bin"
        binary.write_text("elf", encoding="utf-8")
        appdir = self.tmp / "AppDir"
        appimage.stage(root, appdir, binary, "notices")
        self.assertEqual(os.readlink(appdir / "AppRun"), "usr/bin/my-ai-buddy")
        self.assertTrue((appdir / "usr/bin/my-ai-buddy").stat().st_mode & 0o111)
        entry = (appdir / "my-ai-buddy.desktop").read_text(encoding="utf-8")
        self.assertIn("Exec=my-ai-buddy\n", entry)
        docs = appdir / "usr/share/doc/my-ai-buddy"
        self.assertEqual(
            {p.name for p in docs.iterdir()},
            {"LICENSE", "NOTICE", "THIRD-PARTY-LICENSES.txt"},
        )

    def test_output_name_carries_version_and_arch(self) -> None:
        root = self.repo()
        for arch in ("x86_64", "aarch64"):
            path = appimage.output_path(root, appimage.version(root), arch)
            self.assertEqual(path.name, f"MyAIBuddy-1.2.3-{arch}.AppImage")


class TargetTest(TempDirCase):
    def test_unsupported_target_and_missing_runtime_fail_before_building(self) -> None:
        root = self.repo()
        with self.assertRaisesRegex(appimage.PackagingError, "unsupported target"):
            appimage.build(root, "riscv64-unknown-linux-gnu", None)
        with self.assertRaisesRegex(appimage.PackagingError, "runtime not found"):
            appimage.build(root, "aarch64-unknown-linux-gnu", self.tmp / "nope")


class InstallTest(TempDirCase):
    def test_places_the_app_entry_and_icons_and_replaces_by_rename(self) -> None:
        root = self.repo()
        home = self.tmp / "home"
        built = self.tmp / "MyAIBuddy.AppImage"
        built.write_text("v1", encoding="utf-8")
        paths = appimage.install(root, built, home)
        self.assertEqual(paths["appimage"].read_text(encoding="utf-8"), "v1")
        self.assertEqual(paths["appimage"].stat().st_mode & 0o777, 0o755)
        entry = paths["desktop"].read_text(encoding="utf-8")
        self.assertIn(f"Exec={paths['appimage']}\n", entry)
        self.assertTrue(paths["icon_svg"].is_file())

        # A running copy keeps its file: the new build arrives under a new inode.
        before = paths["appimage"].stat().st_ino
        built.write_text("v2", encoding="utf-8")
        appimage.install(root, built, home)
        self.assertEqual(paths["appimage"].read_text(encoding="utf-8"), "v2")
        self.assertNotEqual(paths["appimage"].stat().st_ino, before)
        self.assertEqual(list(paths["appimage"].parent.glob(".*.new")), [])

    def test_without_a_build_fails_loudly(self) -> None:
        with self.assertRaisesRegex(appimage.PackagingError, "no AppImage at"):
            appimage.install(self.repo(), self.tmp / "missing.AppImage", self.tmp / "home")


if __name__ == "__main__":
    unittest.main()
