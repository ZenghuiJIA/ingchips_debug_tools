#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
Auto-sync src/locales/zh-TW.json from src/locales/zh.json using OpenCC (s2twp).
Run whenever you add or update Simplified Chinese strings in src/locales/zh.json.
"""

import json
import re
import sys
from pathlib import Path

try:
    import opencc
except ImportError:
    print(
        "Error: 'opencc' Python package is required (pip install opencc or pacman -S python-opencc).",
        file=sys.stderr,
    )
    sys.exit(1)

ROOT = Path(__file__).resolve().parent.parent
ZH_PATH = ROOT / "src" / "locales" / "zh.json"
TW_PATH = ROOT / "src" / "locales" / "zh-TW.json"


def convert_value(converter: "opencc.OpenCC", val: str) -> str:
    placeholders = []

    def save_ph(match):
        placeholders.append(match.group(0))
        return f"__PH_{len(placeholders) - 1}__"

    protected = re.sub(r"\{[a-zA-Z0-9_]+\}", save_ph, val)
    converted = converter.convert(protected)
    for idx, ph in enumerate(placeholders):
        converted = converted.replace(f"__PH_{idx}__", ph)
    return converted


def main():
    zh_data = json.loads(ZH_PATH.read_text(encoding="utf-8"))
    converter = opencc.OpenCC("s2twp.json")
    tw_data = {k: convert_value(converter, str(v)) for k, v in zh_data.items()}
    TW_PATH.write_text(json.dumps(tw_data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"[sync_i18n_tw] Synced {len(tw_data)} keys to {TW_PATH.relative_to(ROOT)}")


if __name__ == "__main__":
    main()
