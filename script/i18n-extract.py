#!/usr/bin/env python3
"""
Extract translatable UI strings from Zed crates and manage assets/locales/zh-CN.json.

Usage:
  python3 script/i18n-extract.py stats
  python3 script/i18n-extract.py missing [--limit N] [--output missing.json]
  python3 script/i18n-extract.py merge <translated.json>
"""

import argparse
import json
import pathlib
import re
import sys

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
LOCALE_FILE = REPO_ROOT / "assets" / "locales" / "zh-CN.json"

TARGET_CRATES = [
    "crates/settings_ui/src",
    "crates/zed/src/zed",
    "crates/workspace/src",
    "crates/title_bar/src",
    "crates/recent_projects/src",
    "crates/project_panel/src",
    "crates/search/src",
    "crates/git_ui/src",
    "crates/terminal_view/src",
    "crates/diagnostics/src",
    "crates/outline_panel/src",
    "crates/sidebar/src",
    "crates/agent_ui/src",
    "crates/extensions_ui/src",
    "crates/command_palette/src",
    "crates/file_finder/src",
    "crates/keymap_editor/src",
    "crates/onboarding/src",
]

PATTERNS = [
    re.compile(r'Label::new\(\s*"((?:[^"\\]|\\.)+)"\s*\)'),
    re.compile(r'Button::new\(\s*[^,]+,\s*"((?:[^"\\]|\\.)+)"\s*\)'),
    re.compile(r'Headline::new\(\s*"((?:[^"\\]|\\.)+)"\s*\)'),
    re.compile(r'Tooltip::text\(\s*"((?:[^"\\]|\\.)+)"\s*\)'),
    re.compile(r'Tooltip::for_action(?:_title)?(?:_in)?\(\s*"((?:[^"\\]|\\.)+)"'),
    re.compile(r'ContextMenuEntry::new\(\s*"((?:[^"\\]|\\.)+)"\s*\)'),
    re.compile(r'\.entry\(\s*"((?:[^"\\]|\\.)+)"'),
    re.compile(r'\.action\(\s*"((?:[^"\\]|\\.)+)"'),
    re.compile(r'set_placeholder_text\(\s*"((?:[^"\\]|\\.)+)"'),
    re.compile(r'SectionHeader\(\s*"((?:[^"\\]|\\.)+)"\s*\)'),
    re.compile(r'title:\s*"((?:[^"\\]|\\.)+)"'),
    re.compile(r'description:\s*"((?:[^"\\]|\\.)+)"'),
]


def is_translatable_ui_text(text: str) -> bool:
    if len(text) < 2 or len(text) > 300:
        return False
    if not any(ch.isalpha() for ch in text):
        return False
    if text.startswith(("http://", "https://", "zed://", "file://", "/", "./")):
        return False
    if "{" in text and "}" in text:
        return False
    if re.fullmatch(r"[a-z0-9_.\-/]+", text):
        return False
    return True


def extract_strings() -> set[str]:
    found: set[str] = set()
    for rel_dir in TARGET_CRATES:
        directory = REPO_ROOT / rel_dir
        if not directory.exists():
            continue
        for rs_file in directory.rglob("*.rs"):
            if rs_file.name.endswith("_tests.rs") or "test" in rs_file.parts:
                continue
            try:
                content = rs_file.read_text(encoding="utf-8")
            except OSError:
                continue
            for pattern in PATTERNS:
                for match in pattern.findall(content):
                    unescaped = match.replace('\\"', '"').replace("\\n", "\n")
                    if is_translatable_ui_text(unescaped):
                        found.add(unescaped)
    return found


def load_locale() -> dict[str, str]:
    if not LOCALE_FILE.exists():
        return {}
    return json.loads(LOCALE_FILE.read_text(encoding="utf-8"))


def save_locale(data: dict[str, str]) -> None:
    LOCALE_FILE.parent.mkdir(parents=True, exist_ok=True)
    sorted_data = dict(sorted(data.items(), key=lambda item: item[0]))
    LOCALE_FILE.write_text(
        json.dumps(sorted_data, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )


def main() -> int:
    parser = argparse.ArgumentParser(description="Zed i18n extraction & locale manager")
    sub = parser.add_subparsers(dest="command", required=True)

    sub.add_parser("stats", help="Show translation coverage statistics")

    missing_cmd = sub.add_parser("missing", help="Export untranslated strings")
    missing_cmd.add_argument("--limit", type=int, default=0, help="Limit number of entries")
    missing_cmd.add_argument("--output", type=str, default="", help="Output JSON file path")

    merge_cmd = sub.add_parser("merge", help="Merge translated JSON into zh-CN.json")
    merge_cmd.add_argument("input", type=str, help="Path to translated JSON object")

    args = parser.parse_args()
    locale_data = load_locale()

    if args.command == "stats":
        extracted = extract_strings()
        translated = [s for s in extracted if s in locale_data]
        missing = sorted(s for s in extracted if s not in locale_data)
        pct = (len(translated) / len(extracted) * 100.0) if extracted else 100.0
        print(f"Locale entries in zh-CN.json : {len(locale_data)}")
        print(f"Extracted UI strings         : {len(extracted)}")
        print(f"Covered                      : {len(translated)} ({pct:.1f}%)")
        print(f"Untranslated                 : {len(missing)}")
        return 0

    if args.command == "missing":
        extracted = extract_strings()
        missing = sorted(s for s in extracted if s not in locale_data)
        if args.limit > 0:
            missing = missing[: args.limit]
        out_obj = {text: "" for text in missing}
        serialized = json.dumps(out_obj, ensure_ascii=False, indent=2) + "\n"
        if args.output:
            pathlib.Path(args.output).write_text(serialized, encoding="utf-8")
            print(f"Wrote {len(out_obj)} untranslated keys to {args.output}")
        else:
            sys.stdout.write(serialized)
        return 0

    if args.command == "merge":
        incoming = json.loads(pathlib.Path(args.input).read_text(encoding="utf-8"))
        if not isinstance(incoming, dict):
            print("Error: input JSON must be an object mapping English -> Chinese", file=sys.stderr)
            return 1
        added = 0
        updated = 0
        for key, value in incoming.items():
            if not isinstance(key, str) or not isinstance(value, str):
                continue
            if not key.strip() or not value.strip():
                continue
            if key not in locale_data:
                added += 1
            elif locale_data[key] != value:
                updated += 1
            locale_data[key] = value
        save_locale(locale_data)
        print(f"Merged into {LOCALE_FILE}: +{added} added, ~{updated} updated (total: {len(locale_data)})")
        return 0

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
