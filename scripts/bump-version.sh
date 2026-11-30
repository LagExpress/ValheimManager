#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="${1:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"

python3 - "$ROOT_DIR" <<'PY'
import pathlib
import re
import sys

root = pathlib.Path(sys.argv[1])
cargo_toml = root / "Cargo.toml"
cargo_lock = root / "Cargo.lock"

toml_text = cargo_toml.read_text(encoding="utf-8")
match = re.search(r'(?ms)^\[package\]\s+.*?^version\s*=\s*"(\d+)\.(\d+)\.(\d+)"', toml_text)
if not match:
    print("Could not find [package] version in Cargo.toml", file=sys.stderr)
    sys.exit(1)

major, minor, patch = int(match.group(1)), int(match.group(2)), int(match.group(3))
old_ver = f"{major}.{minor}.{patch}"
new_ver = f"{major}.{minor}.{patch + 1}"

new_toml = toml_text[:match.start(1)] + new_ver + toml_text[match.end(3):]
cargo_toml.write_text(new_toml, encoding="utf-8")

lock_text = cargo_lock.read_text(encoding="utf-8")
lock_pattern = re.compile(
    r'(\[\[package\]\]\s*\nname\s*=\s*"valheim-manager"\s*\nversion\s*=\s*")'
    + re.escape(old_ver)
    + r'(")'
)
new_lock, count = lock_pattern.subn(rf'\g<1>{new_ver}\2', lock_text, count=1)
if count != 1:
    print(f"Could not update valheim-manager version in Cargo.lock (matched {count} times)", file=sys.stderr)
    sys.exit(1)
cargo_lock.write_text(new_lock, encoding="utf-8")

print(new_ver)
PY
