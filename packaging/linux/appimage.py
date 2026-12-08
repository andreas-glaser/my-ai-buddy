#!/usr/bin/env python3
"""Builds the Linux AppImage and installs it for the current user.

    appimage.py build [--target T] [--runtime PATH]
    appimage.py install [APPIMAGE]

The AppImage holds the binary, its desktop entry and icons, and the licenses
(the project's LICENSE and NOTICE plus every shipped crate's license texts). It
uses the desktop's own GTK 3, X11, OpenGL, ALSA, and AppIndicator libraries
rather than bundling them: bundled OpenGL and GTK are a known source of crashes
and theme breakage, and every desktop with a tray has them. It is built on
Ubuntu 24.04, so it needs glibc 2.39 or newer.

`build` needs cargo, rsvg-convert, and mksquashfs on PATH, plus the pinned type 2
runtime (docker/toolchain/install.sh puts it at /opt/appimage). Each architecture
is built natively; there is no cross-compiling. Standard library only.
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import shutil
import subprocess
import sys
import tomllib
from collections.abc import Callable
from pathlib import Path
from typing import Any

APP_ID = "my-ai-buddy"
DISPLAY_NAME = "MyAIBuddy"
# Rust target triple -> the AppImage architecture name.
TARGETS = {
    "x86_64-unknown-linux-gnu": "x86_64",
    "aarch64-unknown-linux-gnu": "aarch64",
}
RUNTIME_DIR = Path("/opt/appimage")
LOGO = Path("assets/logo/logo-dark.svg")
ICON_SIZE = 256
LICENSE_FILE_PREFIXES = ("license", "licence", "copying", "notice", "copyright")
ROOT = Path(__file__).resolve().parents[2]


class PackagingError(Exception):
    """A failure the user can fix; reported without a traceback."""


def host_target() -> str:
    machine = platform.machine()
    for target, arch in TARGETS.items():
        if machine == arch:
            return target
    raise PackagingError(f"unsupported architecture {machine}; use x86_64 or aarch64")


def version(root: Path) -> str:
    with (root / "Cargo.toml").open("rb") as file:
        return str(tomllib.load(file)["package"]["version"])


def output_path(root: Path, release: str, arch: str) -> Path:
    return root / "dist" / f"{DISPLAY_NAME}-{release}-{arch}.AppImage"


def exec_quote(path: str) -> str:
    """A path as a desktop entry Exec argument (quoted when it needs to be)."""
    if not any(c in path for c in " \t\n\"'\\><~|&;$*?#()`"):
        return path.replace("%", "%%")
    escaped = path.replace("\\", "\\\\").replace('"', '\\"').replace("`", "\\`")
    return '"' + escaped.replace("$", "\\$").replace("%", "%%") + '"'


def desktop_entry(exec_path: str) -> str:
    return (
        "[Desktop Entry]\n"
        "Type=Application\n"
        f"Name={DISPLAY_NAME}\n"
        "Comment=Voice typing, questions, and translation with your own AI servers\n"
        f"Exec={exec_quote(exec_path)}\n"
        f"Icon={APP_ID}\n"
        "Terminal=false\n"
        "Categories=Utility;Accessibility;\n"
        "Keywords=dictation;speech;voice;typing;transcription;AI;\n"
        f"StartupWMClass={APP_ID}\n"
    )


def shipped_packages(metadata: dict[str, Any]) -> list[dict[str, Any]]:
    """The crates linked into the binary: normal dependencies reachable from the
    root package (dev and build-only dependencies are not shipped)."""
    resolve = metadata["resolve"]
    nodes = {node["id"]: node for node in resolve["nodes"]}
    packages = {package["id"]: package for package in metadata["packages"]}
    seen: set[str] = set()
    stack = [resolve["root"]]
    while stack:
        current = stack.pop()
        for dep in nodes[current]["deps"]:
            normal = any(kind.get("kind") is None for kind in dep["dep_kinds"])
            if normal and dep["pkg"] not in seen:
                seen.add(dep["pkg"])
                stack.append(dep["pkg"])
    return sorted((packages[pid] for pid in seen), key=lambda p: (p["name"], p["version"]))


def license_texts(package_dir: Path) -> list[tuple[str, str]]:
    """(file name, text) of each license-like file at the top of a crate."""
    found = []
    for entry in sorted(package_dir.iterdir()):
        if entry.is_file() and entry.name.lower().startswith(LICENSE_FILE_PREFIXES):
            found.append((entry.name, entry.read_text(encoding="utf-8", errors="replace")))
    return found


def third_party_notices(packages: list[dict[str, Any]], locate: Callable[[str], Path]) -> str:
    sections = [
        f"{DISPLAY_NAME} includes the following third-party crates. Each is listed with "
        "its license and the license files it ships.\n"
    ]
    for package in packages:
        header = f"{package['name']} {package['version']} ({package.get('license') or 'see files'})"
        sections.append("=" * 78 + f"\n{header}\n" + "=" * 78)
        texts = license_texts(locate(package["manifest_path"]).parent)
        if not texts:
            sections.append(
                f"License: {package.get('license') or 'unknown'} (no license file in the crate)\n"
            )
        for name, text in texts:
            sections.append(f"--- {name} ---\n{text.rstrip()}\n")
    return "\n".join(sections) + "\n"


def stage(root: Path, appdir: Path, binary: Path, notices: str) -> None:
    """Lays out the AppDir; the PNG icon is rendered into it afterwards."""
    if appdir.exists():
        shutil.rmtree(appdir)
    bin_dir = appdir / "usr" / "bin"
    bin_dir.mkdir(parents=True)
    shutil.copy2(binary, bin_dir / APP_ID)
    (bin_dir / APP_ID).chmod(0o755)
    (appdir / "AppRun").symlink_to(f"usr/bin/{APP_ID}")
    entry = desktop_entry(APP_ID)
    (appdir / f"{APP_ID}.desktop").write_text(entry, encoding="utf-8")
    applications = appdir / "usr" / "share" / "applications"
    applications.mkdir(parents=True)
    (applications / f"{APP_ID}.desktop").write_text(entry, encoding="utf-8")
    scalable = appdir / "usr" / "share" / "icons" / "hicolor" / "scalable" / "apps"
    scalable.mkdir(parents=True)
    shutil.copy2(root / LOGO, scalable / f"{APP_ID}.svg")
    docs = appdir / "usr" / "share" / "doc" / APP_ID
    docs.mkdir(parents=True)
    for name in ("LICENSE", "NOTICE"):
        shutil.copy2(root / name, docs / name)
    (docs / "THIRD-PARTY-LICENSES.txt").write_text(notices, encoding="utf-8")


def run(argv: list[str], cwd: Path, *, capture: bool = False) -> str:
    """Runs a tool; its progress goes to stderr so stdout stays the result."""
    if shutil.which(argv[0]) is None:
        raise PackagingError(f"{argv[0]} not found on PATH")
    result = subprocess.run(
        argv,
        cwd=cwd,
        check=False,
        text=True,
        stdout=subprocess.PIPE if capture else sys.stderr,
    )
    if result.returncode != 0:
        raise PackagingError(f"{' '.join(argv[:2])} failed (exit {result.returncode})")
    return result.stdout or ""


def pack(appdir: Path, squashfs: Path, runtime: Path, output: Path) -> None:
    """Renders the PNG icon, squashes the AppDir, and prepends the runtime."""
    png_dir = appdir / "usr" / "share" / "icons" / "hicolor" / f"{ICON_SIZE}x{ICON_SIZE}" / "apps"
    png_dir.mkdir(parents=True)
    png = png_dir / f"{APP_ID}.png"
    size = str(ICON_SIZE)
    run(["rsvg-convert", "-w", size, "-h", size, "-o", str(png), str(ROOT / LOGO)], ROOT)
    shutil.copy2(png, appdir / f"{APP_ID}.png")
    (appdir / ".DirIcon").unlink(missing_ok=True)
    (appdir / ".DirIcon").symlink_to(f"{APP_ID}.png")
    squashfs.unlink(missing_ok=True)
    # Fixed timestamp and ownership keep the image reproducible.
    run(
        ["mksquashfs", str(appdir), str(squashfs)]
        + [
            "-root-owned",
            "-noappend",
            "-no-xattrs",
            "-comp",
            "zstd",
            "-mkfs-time",
            "0",
            "-quiet",
        ],
        ROOT,
    )
    output.parent.mkdir(parents=True, exist_ok=True)
    with output.open("wb") as out:
        out.write(runtime.read_bytes())
        out.write(squashfs.read_bytes())
    output.chmod(0o755)
    squashfs.unlink()


def build(root: Path, target: str, runtime: Path | None) -> Path:
    """Builds the release binary and packs it; returns the AppImage path."""
    arch = TARGETS.get(target)
    if arch is None:
        raise PackagingError(f"unsupported target {target}; use one of {', '.join(TARGETS)}")
    runtime = runtime or RUNTIME_DIR / f"runtime-{arch}"
    if not runtime.is_file():
        raise PackagingError(f"AppImage runtime not found at {runtime} (see --runtime)")
    run(["cargo", "build", "--release", "--locked", "--target", target], root)
    raw = run(
        [
            "cargo",
            "metadata",
            "--locked",
            "--format-version",
            "1",
            "--filter-platform",
            target,
        ],
        root,
        capture=True,
    )
    notices = third_party_notices(
        shipped_packages(json.loads(raw)), lambda manifest: Path(manifest)
    )
    work = root / ".cache" / "appimage"
    appdir = work / "AppDir"
    stage(root, appdir, root / "target" / target / "release" / APP_ID, notices)
    output = output_path(root, version(root), arch)
    pack(appdir, work / "app.squashfs", runtime, output)
    return output


def install_paths(home: Path) -> dict[str, Path]:
    share = home / ".local" / "share"
    return {
        "appimage": home / "Applications" / f"{DISPLAY_NAME}.AppImage",
        "desktop": share / "applications" / f"{APP_ID}.desktop",
        "icon_svg": share / "icons" / "hicolor" / "scalable" / "apps" / f"{APP_ID}.svg",
        "icon_png": share
        / "icons"
        / "hicolor"
        / f"{ICON_SIZE}x{ICON_SIZE}"
        / "apps"
        / f"{APP_ID}.png",
    }


def _replace(source: Path, target: Path, mode: int) -> None:
    """Copies `source` over `target` by rename, so a copy that is running keeps
    its old file and never reads a half-written one."""
    target.parent.mkdir(parents=True, exist_ok=True)
    temp = target.with_name(f".{target.name}.new")
    shutil.copyfile(source, temp)
    temp.chmod(mode)
    os.replace(temp, target)


def install(root: Path, appimage: Path, home: Path) -> dict[str, Path]:
    """Installs the AppImage for this user with a menu entry and icons."""
    if not appimage.is_file():
        raise PackagingError(f"no AppImage at {appimage}; run the build command first")
    paths = install_paths(home)
    _replace(appimage, paths["appimage"], 0o755)
    png = root / ".cache" / "appimage" / "AppDir" / f"{APP_ID}.png"
    _replace(root / LOGO, paths["icon_svg"], 0o644)
    if png.is_file():
        _replace(png, paths["icon_png"], 0o644)
    else:
        paths["icon_png"].unlink(missing_ok=True)  # never an older build's icon
    paths["desktop"].parent.mkdir(parents=True, exist_ok=True)
    temp = paths["desktop"].with_name(f".{paths['desktop'].name}.new")
    temp.write_text(desktop_entry(str(paths["appimage"])), encoding="utf-8")
    os.replace(temp, paths["desktop"])
    refresh_menus(home)
    return paths


def refresh_menus(home: Path) -> None:
    """Asks the desktop to pick up the new entry and icon. Both caches are
    optional, so a missing or slow tool never fails an install that is done."""
    share = home / ".local" / "share"
    for argv in (
        ["update-desktop-database", str(share / "applications")],
        ["gtk-update-icon-cache", "-f", "-t", str(share / "icons" / "hicolor")],
    ):
        if shutil.which(argv[0]):
            try:
                subprocess.run(argv, check=False, capture_output=True, timeout=60)
            except subprocess.TimeoutExpired:
                continue


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Build or install the MyAIBuddy AppImage.")
    commands = parser.add_subparsers(dest="command", required=True)
    build_parser = commands.add_parser(
        "build", help="build dist/MyAIBuddy-<version>-<arch>.AppImage"
    )
    build_parser.add_argument("--target", choices=sorted(TARGETS), help="default: the host arch")
    build_parser.add_argument("--runtime", type=Path, help="AppImage runtime file to prepend")
    install_parser = commands.add_parser("install", help="install an AppImage for this user")
    install_parser.add_argument("appimage", nargs="?", type=Path, help="default: the dist build")
    args = parser.parse_args(argv)
    try:
        if args.command == "build":
            print(build(ROOT, args.target or host_target(), args.runtime))
        else:
            arch = TARGETS[host_target()]
            source = args.appimage or output_path(ROOT, version(ROOT), arch)
            for name, path in install(ROOT, source, Path.home()).items():
                print(f"{name}: {path}")
    except PackagingError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
