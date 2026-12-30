"""Build Tauri's static update feed from the signed release artifacts."""
import base64
import json
from pathlib import Path
import re
import sys


def write_manifest(directory, version):
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise ValueError("Expected a numeric StarBox release")
    platforms = {}
    for suffix, targets in [
        ("universal.app.tar.gz", ["darwin-aarch64", "darwin-x86_64"]),
        ("x64-setup.exe", ["windows-x86_64"]),
        ("amd64.AppImage", ["linux-x86_64-appimage"]),
        ("arm64.AppImage", ["linux-aarch64-appimage"]),
        ("amd64.deb", ["linux-x86_64-deb"]),
        ("arm64.deb", ["linux-aarch64-deb"]),
    ]:
        name = f"StarBox_{version}_{suffix}"
        if not (directory / name).stat().st_size:
            raise ValueError(f"Empty package: {name}")
        signature = (directory / (name + ".sig")).read_text().strip()
        comment = base64.b64decode(signature, validate=True).decode().splitlines()[2]
        if not comment.startswith("trusted comment:") or f"version:{version}" not in comment.split():
            raise ValueError(f"Missing signed version: {name}")
        for target in targets:
            platforms[target] = {
                "url": f"https://github.com/Rxngo/starbox/releases/download/v{version}/{name}",
                "signature": signature,
            }
    (directory / "latest.json").write_text(json.dumps(
        {"version": version, "platforms": platforms}, indent=2) + "\n")


if __name__ == "__main__":
    write_manifest(Path("release"), sys.argv[1])
