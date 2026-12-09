"""Tests for dmg.py: Info.plist, icon padding, .app staging, and install, no cargo needed."""

from __future__ import annotations

import os
import plistlib
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import dmg


class TempDirCase(unittest.TestCase):
    tmp: Path

    def setUp(self) -> None:
        holder = tempfile.TemporaryDirectory()
        self.addCleanup(holder.cleanup)
        self.tmp = Path(holder.name)

    def repo(self) -> Path:
        root = self.tmp / "repo"
        (root / "assets" / "logo").mkdir(parents=True)
        (root / "assets" / "logo" / "logo-dark.svg").write_text(
            '<svg viewBox="0 0 512 512" width="512" height="512"></svg>',
            encoding="utf-8",
        )
        (root / "LICENSE").write_text("Apache", encoding="utf-8")
        (root / "NOTICE").write_text("Notice", encoding="utf-8")
        (root / "Cargo.toml").write_text(
            '[package]\nname = "x"\nversion = "1.2.3"\n', encoding="utf-8"
        )
        return root


class InfoPlistTest(unittest.TestCase):
    def test_plist_sets_accessory_mode_usage_strings_and_version(self) -> None:
        raw = dmg.info_plist_bytes("0.2.0")
        data = plistlib.loads(raw)
        self.assertEqual(data["CFBundleIdentifier"], dmg.BUNDLE_ID)
        self.assertEqual(data["CFBundleName"], "MyAIBuddy")
        self.assertEqual(data["CFBundleDisplayName"], "MyAIBuddy")
        self.assertEqual(data["CFBundleExecutable"], "my-ai-buddy")
        self.assertEqual(data["CFBundleShortVersionString"], "0.2.0")
        self.assertEqual(data["CFBundleVersion"], "0.2.0")
        self.assertIs(data["LSUIElement"], True)
        self.assertIs(data["NSHighResolutionCapable"], True)
        self.assertIs(data["NSAppSleepDisabled"], True)
        self.assertIn("microphone", data["NSMicrophoneUsageDescription"].lower())
        self.assertIn("finder", data["NSAppleEventsUsageDescription"].lower())


class IconPaddingTest(unittest.TestCase):
    def test_pads_the_512_svg_canvas_for_macos_icon_proportions(self) -> None:
        src = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512">'
        padded = dmg.padded_icon_svg(src)
        self.assertIn('viewBox="-56 -56 624 624"', padded)
        self.assertIn('width="1024"', padded)
        self.assertIn('height="1024"', padded)


class StageAndInstallTest(TempDirCase):
    def test_stages_app_bundle_and_names_dmg_with_version_and_arch(self) -> None:
        root = self.repo()
        binary = self.tmp / "bin"
        binary.write_text("macho", encoding="utf-8")
        icns = self.tmp / "AppIcon.icns"
        icns.write_bytes(b"icns")
        app_dir = self.tmp / "MyAIBuddy.app"
        dmg.stage_app(root, app_dir, binary, "1.2.3", "notices", icns)

        exe = app_dir / "Contents" / "MacOS" / "my-ai-buddy"
        self.assertTrue(exe.is_file())
        self.assertTrue(exe.stat().st_mode & 0o111)
        plist = plistlib.loads((app_dir / "Contents" / "Info.plist").read_bytes())
        self.assertEqual(plist["CFBundleShortVersionString"], "1.2.3")
        resources = app_dir / "Contents" / "Resources"
        self.assertEqual(
            {p.name for p in resources.iterdir()},
            {"AppIcon.icns", "LICENSE", "NOTICE", "THIRD-PARTY-LICENSES.txt"},
        )
        for arch in ("arm64", "x86_64"):
            path = dmg.output_path(root, dmg.version(root), arch)
            self.assertEqual(path.name, f"MyAIBuddy-1.2.3-{arch}.dmg")

    def test_unsupported_target_fails_before_building(self) -> None:
        root = self.repo()
        with self.assertRaisesRegex(dmg.PackagingError, "unsupported target"):
            dmg.build(root, "x86_64-unknown-linux-gnu")

    def test_install_replaces_existing_bundle_cleanly(self) -> None:
        root = self.repo()
        dest = self.tmp / "Applications"
        src = self.tmp / "MyAIBuddy.app"
        binary = self.tmp / "bin"
        binary.write_text("v1", encoding="utf-8")
        dmg.stage_app(root, src, binary, "1.0.0", "notices", None)

        installed = dmg.install(src, dest)
        self.assertEqual(installed, dest / "MyAIBuddy.app")
        self.assertEqual((installed / "Contents/MacOS/my-ai-buddy").read_text("utf-8"), "v1")

        binary.write_text("v2", encoding="utf-8")
        dmg.stage_app(root, src, binary, "2.0.0", "notices", None)
        dmg.install(src, dest)
        self.assertEqual((installed / "Contents/MacOS/my-ai-buddy").read_text("utf-8"), "v2")
        self.assertEqual(list(dest.glob(".*.new")), [])
        self.assertEqual(list(dest.glob(".*.old")), [])

    def test_install_without_a_bundle_fails_loudly(self) -> None:
        with self.assertRaisesRegex(dmg.PackagingError, "no app bundle at"):
            dmg.install(self.tmp / "missing.app", self.tmp / "Applications")

    def test_signing_identity_prefers_explicit_then_env_then_adhoc(self) -> None:
        with mock.patch.dict(os.environ, {}, clear=True):
            self.assertEqual(dmg.signing_identity(), "-")
            self.assertEqual(dmg.signing_identity("Dev Cert"), "Dev Cert")
        with mock.patch.dict(os.environ, {dmg.CODESIGN_IDENTITY_ENV: "Env Cert"}, clear=True):
            self.assertEqual(dmg.signing_identity(), "Env Cert")
            self.assertEqual(dmg.signing_identity("Explicit Cert"), "Explicit Cert")

    def test_running_pids_matches_only_exact_bundle_executable(self) -> None:
        exe = Path("/Applications/MyAIBuddy.app/Contents/MacOS/my-ai-buddy")
        ps = "\n".join(
            [
                "  101 /Applications/MyAIBuddy.app/Contents/MacOS/my-ai-buddy",
                "  102 /Applications/MyAIBuddy.app/Contents/MacOS/my-ai-buddy --hidden",
                "  103 /Applications/MyAIBuddy.app/Contents/MacOS/my-ai-buddy-helper",
                "  104 /Users/me/repo/target/debug/my-ai-buddy",
                f"  {os.getpid()} /Applications/MyAIBuddy.app/Contents/MacOS/my-ai-buddy",
            ]
        )
        self.assertEqual(dmg._running_pids(exe, ps_output=ps), [101, 102])

    def test_install_reopens_only_when_it_stopped_a_running_copy(self) -> None:
        root = self.repo()
        dest = self.tmp / "Applications"
        src = self.tmp / "MyAIBuddy.app"
        binary = self.tmp / "bin"
        binary.write_text("v1", encoding="utf-8")
        dmg.stage_app(root, src, binary, "1.0.0", "notices", None)

        with (
            mock.patch.object(dmg, "stop_running_app", return_value=True) as stop,
            mock.patch.object(dmg, "run") as run_mock,
        ):
            installed = dmg.install(src, dest, relaunch=True)
        stop.assert_called_once_with(dest / "MyAIBuddy.app")
        run_mock.assert_called_once_with(["/usr/bin/open", str(installed)], dest)

        with (
            mock.patch.object(dmg, "stop_running_app", return_value=False),
            mock.patch.object(dmg, "run") as run_mock,
        ):
            dmg.install(src, dest, relaunch=True)
        run_mock.assert_not_called()


if __name__ == "__main__":
    unittest.main()
