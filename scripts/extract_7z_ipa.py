#!/usr/bin/env python3
"""Safely extract `.ipa` member(s) from the downloaded `.7z` without trusting archive paths.

Uses `7z` if installed, otherwise `py7zr` (`python3 -m pip install --user py7zr`).
Never writes outside `--out-dir`, rejects symlinks/traversal, enforces size/file caps,
and optionally checks SHA-256 of the extracted IPA. Afterward use `rbx-tool export-data`
(Rust, CRC32 + BLAKE3 + canonical-path verified) to materialize the game-data tree.
"""

from __future__ import annotations

import argparse
import hashlib
import os
from pathlib import Path, PurePosixPath
import shutil
import stat
import subprocess
import sys
import tempfile

MAX_IPA_BYTES = 512 * 1024 * 1024
MAX_ARCHIVE_FILES = 64


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def safe_member_name(name: str) -> str:
    p = PurePosixPath(name.replace("\\", "/"))
    if p.is_absolute() or any(part in ("..", "") for part in p.parts):
        raise ValueError(f"unsafe archive member path: {name!r}")
    if len(p.parts) != 1 or not p.name.lower().endswith(".ipa"):
        raise ValueError(f"expected a top-level .ipa member, got {name!r}")
    if any(ord(c) < 32 for c in p.name):
        raise ValueError(f"control characters in member name: {name!r}")
    return p.name


def assert_regular_output(path: Path, expected_size: int | None = None) -> None:
    st = path.lstat()
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        raise ValueError(f"refusing non-regular extracted file: {path}")
    if st.st_size > MAX_IPA_BYTES:
        raise ValueError(f"IPA exceeds {MAX_IPA_BYTES} B cap: {st.st_size}")
    if expected_size is not None and st.st_size != expected_size:
        raise ValueError(f"size mismatch for {path.name}: {st.st_size} != {expected_size}")


def extract_with_py7zr(archive: Path, out_dir: Path) -> list[Path]:
    try:
        import py7zr  # type: ignore
    except ImportError as exc:
        raise SystemExit(
            "Neither `7z` nor Python `py7zr` is available. Install one, e.g.: "
            "python3 -m pip install --user py7zr"
        ) from exc

    outputs: list[Path] = []
    with py7zr.SevenZipFile(archive, mode="r") as zf:
        infos = [i for i in zf.list() if not i.is_directory]
        if not infos or len(infos) > MAX_ARCHIVE_FILES:
            raise ValueError(f"unexpected file count in .7z: {len(infos)}")
        selected = []
        for info in infos:
            name = safe_member_name(info.filename)
            if info.uncompressed > MAX_IPA_BYTES:
                raise ValueError(f"{name} exceeds {MAX_IPA_BYTES} B cap")
            selected.append(name)
        # Extract into a fresh private staging directory, then move regular files into place.
        with tempfile.TemporaryDirectory(prefix="rbx-7z-stage-", dir=out_dir) as stage:
            zf.extract(path=stage, targets=selected)
            for name in selected:
                src = Path(stage) / name
                assert_regular_output(src)
                dst = out_dir / name
                if dst.exists() or dst.is_symlink():
                    raise FileExistsError(f"destination already exists: {dst}")
                os.replace(src, dst)
                os.chmod(dst, 0o644)
                outputs.append(dst)
    return outputs


def extract_with_7z_cli(archive: Path, out_dir: Path, seven_zip: str) -> list[Path]:
    listing = subprocess.run(
        [seven_zip, "l", "-slt", str(archive)],
        check=True, capture_output=True, text=True,
    ).stdout
    names: list[str] = []
    sizes: dict[str, int] = {}
    cur_path: str | None = None
    cur_dir = False
    for line in listing.splitlines():
        if line.startswith("Path = ") and not line.endswith(f"Path = {archive}"):
            if cur_path and not cur_dir:
                names.append(safe_member_name(cur_path))
            cur_path = line[len("Path = "):]
            cur_dir = False
        elif line.startswith("Size = ") and cur_path:
            try:
                sizes[cur_path] = int(line[len("Size = "):].strip())
            except ValueError:
                pass
        elif line.startswith("Folder = ") and cur_path:
            cur_dir = line.endswith("+")
        elif line.startswith("Attributes = ") and cur_path and "L" in line:
            raise ValueError(f"symlink entry refused: {cur_path!r}")
    if cur_path and not cur_dir:
        names.append(safe_member_name(cur_path))
    if not names or len(names) > MAX_ARCHIVE_FILES:
        raise ValueError(f"unexpected file count in .7z: {len(names)}")
    for n in names:
        if n in sizes and sizes[n] > MAX_IPA_BYTES:
            raise ValueError(f"{n} exceeds cap")

    outputs: list[Path] = []
    with tempfile.TemporaryDirectory(prefix="rbx-7z-stage-", dir=out_dir) as stage:
        subprocess.run(
            [seven_zip, "x", "-y", f"-o{stage}", "--", str(archive), *names],
            check=True, stdout=subprocess.DEVNULL,
        )
        for name in names:
            src = Path(stage) / name
            raw_size = next((sizes[k] for k in sizes if PurePosixPath(k).name == name), None)
            assert_regular_output(src, raw_size)
            dst = out_dir / name
            if dst.exists() or dst.is_symlink():
                raise FileExistsError(f"destination already exists: {dst}")
            os.replace(src, dst)
            os.chmod(dst, 0o644)
            outputs.append(dst)
    return outputs


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("archive_7z", type=Path)
    ap.add_argument("--out-dir", type=Path, required=True)
    ap.add_argument("--ipa-sha256", help="optional expected hex SHA-256 of the extracted .ipa")
    args = ap.parse_args()

    out_dir: Path = args.out_dir.resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    archive = args.archive_7z.resolve()
    if not archive.is_file():
        raise SystemExit(f"archive not found: {archive}")
    print(f"archive .7z sha256: {sha256_file(archive)}")

    seven_zip = shutil.which("7z") or shutil.which("7zz") or shutil.which("7za")
    outputs = (
        extract_with_7z_cli(archive, out_dir, seven_zip)
        if seven_zip
        else extract_with_py7zr(archive, out_dir)
    )
    for p in outputs:
        digest = sha256_file(p)
        if args.ipa_sha256 and digest.lower() != args.ipa_sha256.strip().lower():
            p.unlink(missing_ok=True)
            raise SystemExit(f"SHA-256 mismatch for {p.name}: got {digest}")
        print(f"extracted: {p} ({p.stat().st_size} B) sha256={digest}")
        print("next: rbx-tool audit-ipa", p, "--machine iPhone8,4 --out-dir reports")
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (ValueError, FileExistsError, subprocess.CalledProcessError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        raise SystemExit(1)
