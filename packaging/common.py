"""Shared packaging helpers for Linux AppImage and macOS .dmg builds.

Standard library only.
"""

from __future__ import annotations

import json
import shutil
import subprocess
import sys
import tomllib
from collections.abc import Callable
from pathlib import Path
from typing import Any

APP_ID = "my-ai-buddy"
DISPLAY_NAME = "MyAIBuddy"
LOGO = Path("assets/logo/logo-dark.svg")
LICENSE_FILE_PREFIXES = ("license", "licence", "copying", "notice", "copyright")


class PackagingError(Exception):
    """A failure the user can fix; reported without a traceback."""


def version(root: Path) -> str:
    with (root / "Cargo.toml").open("rb") as file:
        return str(tomllib.load(file)["package"]["version"])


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


def collect_notices(root: Path, target: str) -> str:
    """Collects THIRD-PARTY-LICENSES.txt for all normal crates linked for `target`."""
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
    return third_party_notices(shipped_packages(json.loads(raw)), lambda manifest: Path(manifest))
