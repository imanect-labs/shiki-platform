#!/usr/bin/env python3
"""outpost-fs のテストが、その OS で本当に走ったかを `cargo test` のログから確かめる（ci.yml の outpost-fs ジョブ）。

`cfg` の書き間違いなどで OS 固有のテストが 0 件になっても、cargo test は成功する。スキップ（ignored）や
絞り込み（filtered out）も成功になる。どちらも「通った」と数えない。

    python3 scripts/check_outpost_fs_ran.py --os windows test.log
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

# テストバイナリ → 通るべき最低の件数。テストを足したときは直さなくてよい。減らしたときは、ここも直す。
COMMON = {"src/lib.rs": 14, "tests/boundary_it.rs": 10, "tests/race_it.rs": 6, "tests/memory_it.rs": 1}
REQUIRED = {
    "windows": {**COMMON, "tests/windows_it.rs": 8, "tests/windows_cloud_it.rs": 1},
    "macos": {**COMMON, "tests/macos_it.rs": 4, "tests/unix_it.rs": 2},
}

ANSI = re.compile(r"\x1b\[[0-9;]*m")
RUNNING = re.compile(r"^\s*Running (?:unittests )?(\S+\.rs) \(")
RESULT = re.compile(r"^test result: \S+ (\d+) passed; (\d+) failed; (\d+) ignored; \d+ measured; (\d+) filtered out")


def results(log: str) -> dict[str, tuple[int, int, int, int]]:
    """テストバイナリ → （passed, failed, ignored, filtered out）。"""
    out: dict[str, tuple[int, int, int, int]] = {}
    current = None
    for raw in log.splitlines():
        line = ANSI.sub("", raw)
        if m := RUNNING.match(line):
            current = m.group(1).replace("\\", "/")
        elif (m := RESULT.match(line)) and current:
            out[current] = tuple(int(n) for n in m.groups())
            current = None
    return out


def problems(log: str, os_name: str) -> list[str]:
    found = results(log)
    errors = []
    for binary, least in REQUIRED[os_name].items():
        passed = found.get(binary, (0, 0, 0, 0))[0]
        if passed < least:
            errors.append(f"{binary}: 通ったテストが {passed} 件しか無い（{least} 件以上のはず）")
    for binary, (_, failed, ignored, filtered) in found.items():
        if failed:
            errors.append(f"{binary}: {failed} 件が落ちた")
        if ignored or filtered:
            errors.append(f"{binary}: 飛ばしたテストがある（ignored {ignored}・filtered out {filtered}）")
    return errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--os", required=True, choices=sorted(REQUIRED))
    parser.add_argument("log")
    args = parser.parse_args(argv)
    sys.stdout.reconfigure(encoding="utf-8")  # Windows の既定の文字コードでは日本語を出せない
    errors = problems(Path(args.log).read_text(encoding="utf-8", errors="replace"), args.os)
    for e in errors:
        print(f"::error title=outpost-fs のテストが走っていない::{e}")
    if not errors:
        print(f"必要なテストはすべて走った（{args.os}）")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
