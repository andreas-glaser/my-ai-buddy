#!/usr/bin/env python3
"""Builds the macOS .app bundle and .dmg disk image, and installs the .app.

    dmg.py build [--target T] [--app-only] [--sign IDENTITY]
    dmg.py install [APP_BUNDLE] [--dest DIR] [--no-relaunch]

The bundle holds the native binary, Info.plist (LSUIElement menu-bar accessory,
microphone and AppleEvents usage descriptions, App Nap disabled), AppIcon.icns
rendered from assets/logo/logo-dark.svg using macOS built-in sips and iconutil,
and LICENSE, NOTICE, and THIRD-PARTY-LICENSES.txt. It is signed with codesign
(ad-hoc '-' by default, or --sign / MAB_CODESIGN_IDENTITY) and packed into a
compressed UDZO .dmg with an /Applications link.

Standard library only; uses macOS built-in sips, iconutil, codesign, and hdiutil.
"""

from __future__ import annotations

import argparse
import contextlib
import os
import platform
import plistlib
import re
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

_PACKAGING_ROOT = Path(__file__).resolve().parents[1]
if str(_PACKAGING_ROOT) not in sys.path:
    sys.path.insert(0, str(_PACKAGING_ROOT))

from common import (  # noqa: E402
    APP_ID,
    DISPLAY_NAME,
    LOGO,
    PackagingError,
    collect_notices,
    run,
    version,
)

__all__ = [
    "APP_ID",
    "BUNDLE_ID",
    "DISPLAY_NAME",
    "LOGO",
    "PackagingError",
    "version",
]

BUNDLE_ID = "io.github.andreas-glaser.MyAIBuddy"
MIN_MACOS_VERSION = "11.0"
CODESIGN_IDENTITY_ENV = "MAB_CODESIGN_IDENTITY"
# Rust target triple -> the .dmg architecture name.
TARGETS = {
    "aarch64-apple-darwin": "arm64",
    "x86_64-apple-darwin": "x86_64",
}
ICONSET_SIZES: tuple[tuple[str, int], ...] = (
    ("icon_16x16.png", 16),
    ("icon_16x16@2x.png", 32),
    ("icon_32x32.png", 32),
    ("icon_32x32@2x.png", 64),
    ("icon_128x128.png", 128),
    ("icon_128x128@2x.png", 256),
    ("icon_256x256.png", 256),
    ("icon_256x256@2x.png", 512),
    ("icon_512x512.png", 512),
    ("icon_512x512@2x.png", 1024),
)
ROOT = Path(__file__).resolve().parents[2]


def host_target() -> str:
    machine = platform.machine()
    if machine in ("arm64", "aarch64"):
        return "aarch64-apple-darwin"
    if machine == "x86_64":
        return "x86_64-apple-darwin"
    raise PackagingError(f"unsupported macOS architecture {machine}; use arm64 or x86_64")


def output_path(root: Path, release: str, arch: str) -> Path:
    return root / "dist" / f"{DISPLAY_NAME}-{release}-{arch}.dmg"


def app_bundle_path(root: Path) -> Path:
    return root / ".cache" / "macos" / f"{DISPLAY_NAME}.app"


def info_plist_dict(release: str) -> dict[str, Any]:
    return {
        "CFBundleDevelopmentRegion": "en",
        "CFBundleDisplayName": DISPLAY_NAME,
        "CFBundleExecutable": APP_ID,
        "CFBundleIconFile": "AppIcon",
        "CFBundleIdentifier": BUNDLE_ID,
        "CFBundleInfoDictionaryVersion": "6.0",
        "CFBundleName": DISPLAY_NAME,
        "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": release,
        "CFBundleVersion": release,
        "LSApplicationCategoryType": "public.app-category.utilities",
        "LSMinimumSystemVersion": MIN_MACOS_VERSION,
        # Menu-bar accessory app: no Dock icon.
        "LSUIElement": True,
        "NSHighResolutionCapable": True,
        # Prevent App Nap from throttling the hidden event-loop root window.
        "NSAppSleepDisabled": True,
        "NSMicrophoneUsageDescription": (
            "MyAIBuddy uses the microphone to record your speech for voice typing, "
            "Ask, Translate, and voice cloning. Audio stays in memory and is sent "
            "only to the speech server you configure."
        ),
        "NSAppleEventsUsageDescription": (
            "MyAIBuddy checks open Finder windows when saving screenshots so it can "
            "avoid opening duplicate folder windows."
        ),
    }


def info_plist_bytes(release: str) -> bytes:
    return plistlib.dumps(info_plist_dict(release), fmt=plistlib.FMT_XML, sort_keys=True)


def padded_icon_svg(svg_text: str) -> str:
    """Adds Apple HIG ~10% transparent padding around the 512x512 logo tile."""
    updated = re.sub(
        r'viewBox="0 0 512 512"',
        'viewBox="-56 -56 624 624"',
        svg_text,
        count=1,
    )
    updated = re.sub(r'width="512"', 'width="1024"', updated, count=1)
    updated = re.sub(r'height="512"', 'height="1024"', updated, count=1)
    return updated


def build_icns(root: Path, work: Path, output_icns: Path) -> None:
    """Renders assets/logo/logo-dark.svg into a multi-size macOS .icns icon."""
    iconset = work / "AppIcon.iconset"
    if iconset.exists():
        shutil.rmtree(iconset)
    iconset.mkdir(parents=True)
    padded_svg = work / "logo-padded.svg"
    padded_svg.write_text(
        padded_icon_svg((root / LOGO).read_text(encoding="utf-8")),
        encoding="utf-8",
    )
    base_png = work / "icon_1024.png"
    run(
        [
            "/usr/bin/sips",
            "-s",
            "format",
            "png",
            "-z",
            "1024",
            "1024",
            str(padded_svg),
            "--out",
            str(base_png),
        ],
        root,
        capture=True,
    )
    for filename, size in ICONSET_SIZES:
        dest = iconset / filename
        if size == 1024:
            shutil.copy2(base_png, dest)
        else:
            run(
                [
                    "/usr/bin/sips",
                    "-z",
                    str(size),
                    str(size),
                    str(base_png),
                    "--out",
                    str(dest),
                ],
                root,
                capture=True,
            )
    output_icns.parent.mkdir(parents=True, exist_ok=True)
    run(["/usr/bin/iconutil", "-c", "icns", str(iconset), "-o", str(output_icns)], root)


def stage_app(
    root: Path,
    app_dir: Path,
    binary: Path,
    release: str,
    notices: str,
    icns: Path | None,
) -> None:
    """Lays out MyAIBuddy.app/Contents/{MacOS,Resources,Info.plist}."""
    if app_dir.exists():
        shutil.rmtree(app_dir)
    contents = app_dir / "Contents"
    macos_dir = contents / "MacOS"
    resources = contents / "Resources"
    macos_dir.mkdir(parents=True)
    resources.mkdir(parents=True)

    exe = macos_dir / APP_ID
    shutil.copy2(binary, exe)
    exe.chmod(0o755)
    (contents / "Info.plist").write_bytes(info_plist_bytes(release))

    if icns is not None and icns.is_file():
        shutil.copy2(icns, resources / "AppIcon.icns")
    for name in ("LICENSE", "NOTICE"):
        shutil.copy2(root / name, resources / name)
    (resources / "THIRD-PARTY-LICENSES.txt").write_text(notices, encoding="utf-8")


def signing_identity(explicit: str | None = None) -> str:
    """Code-signing identity: explicit flag, MAB_CODESIGN_IDENTITY, else ad-hoc ('-')."""
    if explicit is not None and explicit.strip():
        return explicit.strip()
    env = os.environ.get(CODESIGN_IDENTITY_ENV, "").strip()
    return env or "-"


def sign_app(app_dir: Path, root: Path, identity: str = "-") -> None:
    """Signs the bundle (ad-hoc '-' by default, or a stable local certificate)."""
    run(["/usr/bin/codesign", "--force", "--deep", "--sign", identity, str(app_dir)], root)


def pack_dmg(app_dir: Path, staging: Path, output: Path, root: Path) -> None:
    """Creates a compressed UDZO .dmg containing MyAIBuddy.app and /Applications."""
    if staging.exists():
        shutil.rmtree(staging)
    staging.mkdir(parents=True)
    shutil.copytree(app_dir, staging / f"{DISPLAY_NAME}.app", symlinks=True)
    (staging / "Applications").symlink_to("/Applications")
    output.parent.mkdir(parents=True, exist_ok=True)
    output.unlink(missing_ok=True)
    run(
        [
            "/usr/bin/hdiutil",
            "create",
            "-volname",
            DISPLAY_NAME,
            "-srcfolder",
            str(staging),
            "-ov",
            "-format",
            "UDZO",
            str(output),
        ],
        root,
    )


def build(
    root: Path,
    target: str,
    *,
    app_only: bool = False,
    sign: str | None = None,
) -> Path:
    """Builds the release binary, stages and signs MyAIBuddy.app, and packs the .dmg."""
    arch = TARGETS.get(target)
    if arch is None:
        raise PackagingError(f"unsupported target {target}; use one of {', '.join(TARGETS)}")
    run(["cargo", "build", "--release", "--locked", "--target", target], root)
    release = version(root)
    notices = collect_notices(root, target)
    work = root / ".cache" / "macos"
    icns = work / "AppIcon.icns"
    build_icns(root, work, icns)
    app_dir = app_bundle_path(root)
    binary = root / "target" / target / "release" / APP_ID
    stage_app(root, app_dir, binary, release, notices, icns)
    sign_app(app_dir, root, signing_identity(sign))
    if app_only:
        return app_dir
    output = output_path(root, release, arch)
    pack_dmg(app_dir, work / "dmg-stage", output, root)
    return output


def default_install_dir(home: Path | None = None) -> Path:
    apps = Path("/Applications")
    if apps.is_dir() and os.access(apps, os.W_OK):
        return apps
    return (home or Path.home()) / "Applications"


def _running_pids(executable: Path, ps_output: str | None = None) -> list[int]:
    """PIDs currently running `executable` (matched by exact command path)."""
    if ps_output is None:
        if sys.platform != "darwin":
            return []
        try:
            result = subprocess.run(
                ["/bin/ps", "-axo", "pid=,command="],
                capture_output=True,
                text=True,
                check=False,
            )
        except OSError:
            return []
        if result.returncode != 0:
            return []
        ps_output = result.stdout
    targets = {str(executable)}
    with contextlib.suppress(OSError):
        targets.add(str(executable.resolve()))
    me = os.getpid()
    pids: list[int] = []
    for line in ps_output.splitlines():
        stripped = line.strip()
        if not stripped:
            continue
        pid_text, _, command = stripped.partition(" ")
        command = command.lstrip()
        try:
            pid = int(pid_text)
        except ValueError:
            continue
        if pid == me:
            continue
        if any(command == path or command.startswith(f"{path} ") for path in targets):
            pids.append(pid)
    return pids


def _pid_alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True


def stop_running_app(target: Path, *, timeout: float = 3.0) -> bool:
    """Stops any running copy launched from `target` before replacing its bundle.

    Replacing a running .app unlinks its executable vnode, which breaks macOS TCC
    path verification (proc_pidpath_audittoken ENOENT) for that process.
    """
    pids = _running_pids(target / "Contents" / "MacOS" / APP_ID)
    if not pids:
        return False
    for pid in pids:
        with contextlib.suppress(ProcessLookupError):
            os.kill(pid, signal.SIGTERM)
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline and any(_pid_alive(pid) for pid in pids):
        time.sleep(0.1)
    for pid in pids:
        if _pid_alive(pid):
            with contextlib.suppress(ProcessLookupError):
                os.kill(pid, signal.SIGKILL)
    kill_deadline = time.monotonic() + 0.5
    while time.monotonic() < kill_deadline and any(_pid_alive(pid) for pid in pids):
        time.sleep(0.05)
    return True


def install(app_bundle: Path, dest_dir: Path, *, relaunch: bool = False) -> Path:
    """Installs MyAIBuddy.app into `dest_dir`, replacing an older copy cleanly."""
    if not app_bundle.is_dir() or not (app_bundle / "Contents" / "Info.plist").is_file():
        raise PackagingError(f"no app bundle at {app_bundle}; run the build command first")
    dest_dir.mkdir(parents=True, exist_ok=True)
    target = dest_dir / f"{DISPLAY_NAME}.app"
    was_running = stop_running_app(target)
    staging = dest_dir / f".{DISPLAY_NAME}.app.new"
    backup = dest_dir / f".{DISPLAY_NAME}.app.old"
    if staging.exists():
        shutil.rmtree(staging)
    if backup.exists():
        shutil.rmtree(backup)
    shutil.copytree(app_bundle, staging, symlinks=True)
    try:
        if target.exists():
            os.replace(target, backup)
        os.replace(staging, target)
    except Exception:
        if backup.exists() and not target.exists():
            os.replace(backup, target)
        raise
    finally:
        if backup.exists():
            shutil.rmtree(backup, ignore_errors=True)
        if staging.exists():
            shutil.rmtree(staging, ignore_errors=True)
    if was_running and relaunch:
        run(["/usr/bin/open", str(target)], target.parent)
    return target


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Build or install the MyAIBuddy macOS app / .dmg.")
    commands = parser.add_subparsers(dest="command", required=True)
    build_parser = commands.add_parser(
        "build", help="build dist/MyAIBuddy-<version>-<arch>.dmg (and .cache/macos/MyAIBuddy.app)"
    )
    build_parser.add_argument("--target", choices=sorted(TARGETS), help="default: the host arch")
    build_parser.add_argument(
        "--app-only",
        action="store_true",
        help="stop after building and signing .cache/macos/MyAIBuddy.app (skip .dmg)",
    )
    build_parser.add_argument(
        "--sign",
        help=f"codesign identity (default: ${CODESIGN_IDENTITY_ENV} or ad-hoc '-')",
    )
    install_parser = commands.add_parser(
        "install", help="install MyAIBuddy.app into /Applications (or --dest)"
    )
    install_parser.add_argument(
        "app_bundle",
        nargs="?",
        type=Path,
        help="default: .cache/macos/MyAIBuddy.app",
    )
    install_parser.add_argument(
        "--dest",
        type=Path,
        help="destination folder (default: /Applications if writable, else ~/Applications)",
    )
    install_parser.add_argument(
        "--no-relaunch",
        action="store_true",
        help="do not reopen the installed app after stopping a running copy",
    )
    args = parser.parse_args(argv)
    try:
        if args.command == "build":
            print(
                build(
                    ROOT,
                    args.target or host_target(),
                    app_only=args.app_only,
                    sign=args.sign,
                )
            )
        else:
            source = args.app_bundle or app_bundle_path(ROOT)
            dest = args.dest or default_install_dir()
            print(install(source, dest, relaunch=not args.no_relaunch))
    except PackagingError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
