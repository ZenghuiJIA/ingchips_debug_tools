#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
Cross-platform build & package script for AI-HIL Debugger (GPUI Native Edition):
- Windows: builds release exe, portable ZIP, NSIS (.exe) and WiX (.msi) installers
- Linux:   builds release binary, portable tar.gz (+sha256), .deb and .AppImage packages
"""

import hashlib
import platform
import shutil
import subprocess
import sys
import tarfile
import zipfile
from pathlib import Path

ROOT_DIR = Path(__file__).resolve().parent.parent
SRC_TAURI = ROOT_DIR / "src-tauri"
GPUI_DIR = SRC_TAURI / "gpui-app"
RELEASE_DIR = ROOT_DIR / "release"
IS_WINDOWS = platform.system() == "Windows"


def resolve_version() -> str:
    for arg in sys.argv[1:]:
        if not arg.startswith("-") and arg.strip():
            v = arg.strip()
            return v if v.startswith("v") else f"v{v}"
    return "v1.4.0"


def run(cmd: list[str], cwd: Path):
    print(f"[RUN] {' '.join(cmd)} (cwd={cwd})")
    subprocess.run(cmd, cwd=str(cwd), check=True)


def write_sha256(file_path: Path):
    h = hashlib.sha256()
    with open(file_path, "rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    sha_file = file_path.with_name(f"{file_path.name}.sha256")
    sha_file.write_text(f"{h.hexdigest()}  {file_path.name}\n", encoding="utf-8")
    return sha_file


def assemble_portable(exe_path: Path, version: str) -> tuple[Path, Path]:
    arch_tag = "windows-x64" if IS_WINDOWS else "linux-x86_64"
    pkg_name = f"AI-HIL-Debugger-GPUI-{version}-{arch_tag}"
    target_dir = RELEASE_DIR / pkg_name

    if target_dir.exists():
        shutil.rmtree(target_dir)
    target_dir.mkdir(parents=True, exist_ok=True)

    main_name = "AI-HIL-Debugger.exe" if IS_WINDOWS else "ai-hil-debugger"
    dst_exe = target_dir / main_name
    shutil.copy2(exe_path, dst_exe)
    if not IS_WINDOWS:
        dst_exe.chmod(0o755)

    for rel in [
        "LICENSE",
        "README.md",
        "packs/INGChips.INGCHIPS_DeviceFamilyPack.1.0.1.pack",
    ]:
        src = ROOT_DIR / rel
        if src.is_file():
            dst = target_dir / rel
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, dst)

    for folder in ["mcp", "skills"]:
        src_dir = ROOT_DIR / folder
        if src_dir.is_dir():
            shutil.copytree(src_dir, target_dir / folder, dirs_exist_ok=True)

    # Copy optional sidecar binaries if already built
    bin_dst = target_dir / "bin"
    sidecars = (
        [
            "hil-daemon-x86_64-pc-windows-msvc.exe",
            "hil-python-worker.exe",
            "hil-protocol.exe",
            "mcp-tools.json",
        ]
        if IS_WINDOWS
        else [
            "hil-daemon-x86_64-unknown-linux-gnu",
            "hil-python-worker",
            "hil-protocol",
            "mcp-tools.json",
        ]
    )
    for name in sidecars:
        sidecar = SRC_TAURI / "binaries" / name
        if sidecar.is_file():
            bin_dst.mkdir(exist_ok=True)
            shutil.copy2(sidecar, bin_dst / sidecar.name)

    if IS_WINDOWS:
        archive_path = RELEASE_DIR / f"{pkg_name}.zip"
        if archive_path.exists():
            archive_path.unlink()
        with zipfile.ZipFile(archive_path, "w", zipfile.ZIP_DEFLATED) as zf:
            for file_path in target_dir.rglob("*"):
                if file_path.is_file():
                    zf.write(file_path, file_path.relative_to(RELEASE_DIR))
    else:
        archive_path = RELEASE_DIR / f"{pkg_name}.tar.gz"
        if archive_path.exists():
            archive_path.unlink()
        with tarfile.open(archive_path, "w:gz") as tf:
            tf.add(target_dir, arcname=pkg_name)

    write_sha256(archive_path)
    return target_dir, archive_path


def main():
    version = resolve_version()
    skip_build = "--skip-build" in sys.argv
    bin_name = "ai-hil-debugger-gpui.exe" if IS_WINDOWS else "ai-hil-debugger-gpui"
    exe_path = SRC_TAURI / "target" / "release" / bin_name

    if not skip_build or not exe_path.is_file():
        run(
            ["cargo", "build", "--release", "-p", "ai-hil-debugger-gpui", "--bin", "ai-hil-debugger-gpui"],
            cwd=SRC_TAURI,
        )

    if not exe_path.is_file():
        raise FileNotFoundError(f"Release binary not found: {exe_path}")

    portable_dir, archive_path = assemble_portable(exe_path, version)
    print(f"[OK] Portable directory: {portable_dir}")
    print(f"[OK] Portable archive  : {archive_path}")

    if IS_WINDOWS:
        run(["cargo", "packager", "--release", "--formats", "nsis,wix"], cwd=GPUI_DIR)
    else:
        # 1. Build .deb first
        run(["cargo", "packager", "--release", "--formats", "deb"], cwd=GPUI_DIR)
        # 2. Build .AppImage; newer appimagetool enforces 0755 on AppRun (cargo-packager caches it as 0744)
        cache_apprun = Path.home() / ".cache" / ".cargo-packager" / "AppImage" / "AppRun-x86_64"
        if cache_apprun.is_file():
            cache_apprun.chmod(0o755)
        try:
            run(["cargo", "packager", "--release", "--formats", "appimage"], cwd=GPUI_DIR)
        except subprocess.CalledProcessError:
            if cache_apprun.is_file():
                cache_apprun.chmod(0o755)
            appdir_apprun = RELEASE_DIR / "installers" / ".cargo-packager" / "appimage" / "ai-hil-debugger-gpui.AppDir" / "AppRun"
            if appdir_apprun.is_file():
                appdir_apprun.chmod(0o755)
            print("[FIX] Fixed AppRun permissions (0755), retrying AppImage packaging...")
            run(["cargo", "packager", "--release", "--formats", "appimage"], cwd=GPUI_DIR)
    print(f"[OK] Installers output : {RELEASE_DIR / 'installers'}")


if __name__ == "__main__":
    main()
