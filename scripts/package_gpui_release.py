#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
Cross-platform build & package script for AI-HIL Debugger (GPUI Native Edition):
- Windows: builds release exe, portable ZIP, NSIS (.exe) and WiX (.msi) installers
- Linux:   builds release binary, portable tar.gz (+sha256), .deb and .AppImage packages
"""

import datetime
import hashlib
import json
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
GITHUB_REPO = "ZenghuiJIA/ingchips_debug_tools"


def resolve_version() -> str:
    for arg in sys.argv[1:]:
        if not arg.startswith("-") and arg.strip():
            v = arg.strip()
            return v if v.startswith("v") else f"v{v}"
    return "v1.5.3-rc.2"


def run(cmd: list[str], cwd: Path):
    print(f"[RUN] {' '.join(cmd)} (cwd={cwd})")
    subprocess.run(cmd, cwd=str(cwd), check=True)


def sha256_file(file_path: Path) -> str:
    h = hashlib.sha256()
    with open(file_path, "rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def write_sha256(file_path: Path) -> tuple[Path, str]:
    digest = sha256_file(file_path)
    sha_file = file_path.with_name(f"{file_path.name}.sha256")
    sha_file.write_text(f"{digest}  {file_path.name}\n", encoding="utf-8")
    return sha_file, digest


def load_release_notes_excerpt(tag: str, max_chars: int = 800) -> str:
    candidates = [
        ROOT_DIR / "docs" / f"RELEASE_NOTES_{tag}.md",
        ROOT_DIR / "RELEASE_NOTES.md",
    ]
    raw = ""
    for path in candidates:
        if path.is_file():
            raw = path.read_text(encoding="utf-8", errors="ignore").strip()
            break
    if not raw:
        return ""
    lines = []
    total = 0
    for line in raw.splitlines():
        stripped = line.rstrip()
        if total + len(stripped) + 1 > max_chars:
            lines.append("...")
            break
        lines.append(stripped)
        total += len(stripped) + 1
    return "\n".join(lines).strip()


def generate_windows_update_manifest(
    version_tag: str,
    portable_zip: Path,
    installers_dir: Path,
    out_path: Path | None = None,
) -> Path:
    """Generate Windows-only zero-rate-limit updater manifest (`latest-windows.json`)
    and `.sha256` checksum files for NSIS and MSI installers."""
    tag = version_tag if version_tag.startswith("v") else f"v{version_tag}"
    ver_num = tag.lstrip("vV")
    base_ver = ver_num.split("-", 1)[0]
    base_dl = f"https://github.com/{GITHUB_REPO}/releases/download/{tag}"

    def make_asset_entry(path: Path) -> dict:
        _, digest = write_sha256(path)
        return {
            "name": path.name,
            "url": f"{base_dl}/{path.name}",
            "sha256": digest,
            "size": path.stat().st_size,
        }

    nsis_candidates = sorted(
        installers_dir.glob(f"*{base_ver}*-setup.exe"),
        key=lambda p: p.stat().st_mtime,
        reverse=True,
    ) or sorted(
        installers_dir.glob("*-setup.exe"),
        key=lambda p: p.stat().st_mtime,
        reverse=True,
    )
    msi_candidates = sorted(
        installers_dir.glob(f"*{base_ver}*.msi"),
        key=lambda p: p.stat().st_mtime,
        reverse=True,
    ) or sorted(
        installers_dir.glob("*.msi"),
        key=lambda p: p.stat().st_mtime,
        reverse=True,
    )

    assets: dict[str, dict | None] = {
        "nsis": make_asset_entry(nsis_candidates[0]) if nsis_candidates else None,
        "msi": make_asset_entry(msi_candidates[0]) if msi_candidates else None,
        "portable_zip": make_asset_entry(portable_zip) if portable_zip.is_file() else None,
    }

    manifest = {
        "schema_version": 1,
        "version": ver_num,
        "tag": tag,
        "published_at": datetime.datetime.now(datetime.timezone.utc)
        .replace(microsecond=0)
        .isoformat()
        .replace("+00:00", "Z"),
        "release_url": f"https://github.com/{GITHUB_REPO}/releases/tag/{tag}",
        "notes": load_release_notes_excerpt(tag),
        "assets": assets,
    }

    target = out_path or (RELEASE_DIR / "latest-windows.json")
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return target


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

    # Bundle zero-Python 1-click AI Skills & MCP installer helper scripts
    installer_script = "install-skills.cmd" if IS_WINDOWS else "install-skills.sh"
    src_installer = ROOT_DIR / "scripts" / installer_script
    if src_installer.is_file():
        dst_installer = target_dir / installer_script
        shutil.copy2(src_installer, dst_installer)
        if not IS_WINDOWS:
            dst_installer.chmod(0o755)

    # Copy sidecar binaries (native runtime, protocol codec, python worker & MCP tool catalogs)
    bin_dst = target_dir / "bin"
    sidecars = (
        [
            "hil-native.exe",
            "hil-daemon-x86_64-pc-windows-msvc.exe",
            "hil-python-worker.exe",
            "hil-protocol.exe",
            "mcp-tools.json",
            "mcp-tools-compact.json",
        ]
        if IS_WINDOWS
        else [
            "hil-native",
            "hil-daemon-x86_64-unknown-linux-gnu",
            "hil-python-worker",
            "hil-protocol",
            "mcp-tools.json",
            "mcp-tools-compact.json",
        ]
    )
    release_target_dir = SRC_TAURI / "target" / "release"
    missing_required = []
    for name in sidecars:
        # Prefer freshly compiled Rust binaries in target/release before pre-staged binaries/
        # so a release build is NEVER overwritten by a stale sidecar in src-tauri/binaries/.
        if name.endswith(".json"):
            candidates = [
                SRC_TAURI / "daemon" / name,
                SRC_TAURI / "binaries" / name,
                release_target_dir / name,
            ]
        else:
            candidates = [
                release_target_dir / name,
                SRC_TAURI / "binaries" / name,
                SRC_TAURI / "daemon" / name,
            ]
        found = next((p for p in candidates if p.is_file()), None)
        if found is not None:
            bin_dst.mkdir(exist_ok=True)
            dst_file = bin_dst / name
            shutil.copy2(found, dst_file)
            if not IS_WINDOWS and not name.endswith(".json"):
                dst_file.chmod(0o755)
            # Also stage into target/release so cargo-packager bundles them into installers
            stage_dst = release_target_dir / name
            if found.resolve() != stage_dst.resolve():
                shutil.copy2(found, stage_dst)
                if not IS_WINDOWS and not name.endswith(".json"):
                    stage_dst.chmod(0o755)
        elif "--require-sidecars" in sys.argv:
            missing_required.append(name)
    if missing_required:
        raise FileNotFoundError(
            f"Missing required release sidecar binaries/catalogs: {', '.join(missing_required)}"
        )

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
            [
                "cargo",
                "build",
                "--release",
                "-p",
                "ai-hil-debugger-gpui",
                "--bin",
                "ai-hil-debugger-gpui",
                "-p",
                "hil-runtime",
                "--bin",
                "hil-native",
                "-p",
                "hil-debug-core",
                "--bin",
                "hil-protocol",
            ],
            cwd=SRC_TAURI,
        )

    if not exe_path.is_file():
        raise FileNotFoundError(f"Release binary not found: {exe_path}")

    portable_dir, archive_path = assemble_portable(exe_path, version)
    print(f"[OK] Portable directory: {portable_dir}")
    print(f"[OK] Portable archive  : {archive_path}")

    if IS_WINDOWS:
        run(["cargo", "packager", "--release", "--formats", "nsis,wix"], cwd=GPUI_DIR)
        manifest_path = generate_windows_update_manifest(
            version, archive_path, RELEASE_DIR / "installers"
        )
        print(f"[OK] Windows update manifest: {manifest_path}")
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
