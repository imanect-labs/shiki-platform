#!/usr/bin/env python3
"""outpost-fs のテストが、その OS で本当に走ったかを `cargo test` のログから確かめる（ci.yml の outpost-fs ジョブ）。

`cfg` の書き間違いなどで OS 固有のテストが消えても、cargo test は成功する。スキップ（ignored）や
絞り込み（filtered out）も成功になる。どれも「通った」と数えない。

件数ではなく**名前**で確かめる。必要な名前は、ソースの `#[test]` から `cfg` を見ずに集める。だから、テストを
足せば自動で必須になり、`cfg` が誤って外れれば「ソースにあるのに走っていない」として落ちる。
ある OS で走らないのが正しいものだけを、下の表に書く。

    python3 scripts/check_outpost_fs_ran.py --os windows test.log
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

CRATE = Path(__file__).resolve().parent.parent / "crates" / "outpost-fs"

# その OS では走らないファイル（クレートの下の相対パス）。
NOT_ON = {
    "windows": {"src/sys/unix.rs", "src/sys/macos.rs", "tests/unix_it.rs", "tests/macos_it.rs"},
    "macos": {"src/sys/windows.rs", "tests/windows_it.rs", "tests/windows_cloud_it.rs"},
}
# Linux だけで走るテスト（Linux の rust・coverage ジョブが回す）。
LINUX_ONLY = {
    ("tests/unix_it.rs", "non_utf8_name_is_listed_as_lossy"),
    ("tests/unix_it.rs", "mount_point_is_refused_without_crossing"),
}

ANSI = re.compile(r"\x1b\[[0-9;]*m")
TEST_FN = re.compile(r"#\[test\]\s*(?:#\[[^\n]*\]\s*)*fn\s+(\w+)\s*\(")
RUNNING = re.compile(r"^\s*Running (?:unittests )?(\S+\.rs) \(")
# --nocapture では、ほかのテストの出力が行の途中に混ざることがあるので、結果（ok）までは 1 行で求めない。
# 落ちたテストが無いことは、バイナリごとの結果の行で確かめる。
STARTED = re.compile(r"^test (\S+) \.\.\.")
RESULT = re.compile(r"^test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored; \d+ measured; (\d+) filtered out")


def required(os_name: str, crate: Path = CRATE) -> set[tuple[str, str]]:
    """その OS で走るべきテストの（テストバイナリ, テスト名）。"""
    out = set()
    for path in sorted([*crate.glob("src/**/*.rs"), *crate.glob("tests/*.rs")]):
        rel = path.relative_to(crate).as_posix()
        if rel in NOT_ON[os_name]:
            continue
        for name in TEST_FN.findall(path.read_text(encoding="utf-8")):
            if (rel, name) in LINUX_ONLY:
                continue
            if rel.startswith("tests/"):
                out.add((rel, name))
            else:
                # src/sys/macos.rs → sys::macos::tests、src/root/tests.rs → root::tests
                module = rel.removeprefix("src/").removesuffix(".rs").split("/")
                if module[-1] != "tests":
                    module.append("tests")
                out.add(("src/lib.rs", "::".join([*module, name])))
    return out


def problems(log: str, os_name: str, want: set[tuple[str, str]] | None = None) -> list[str]:
    want = required(os_name) if want is None else want
    errors = [] if want else ["必要なテストの一覧が空（ソースから集められていない）"]
    started: set[tuple[str, str]] = set()
    finished: set[str] = set()
    current = None
    for raw in log.splitlines():
        line = ANSI.sub("", raw)
        if m := RUNNING.match(line):
            current = m.group(1).replace("\\", "/")
        elif current and (m := STARTED.match(line)):
            started.add((current, m.group(1)))
        elif current and (m := RESULT.match(line)):
            status, _, failed, ignored, filtered = m.groups()
            finished.add(current)
            if status != "ok" or failed != "0":
                errors.append(f"{current}: {failed} 件が落ちた")
            if ignored != "0" or filtered != "0":
                errors.append(f"{current}: 飛ばしたテストがある（ignored {ignored}・filtered out {filtered}）")
            current = None
    for binary, name in sorted(want):
        if binary not in finished or (binary, name) not in started:
            errors.append(f"{binary}: {name} が走っていない")
    return errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--os", required=True, choices=sorted(NOT_ON))
    parser.add_argument("log")
    args = parser.parse_args(argv)
    sys.stdout.reconfigure(encoding="utf-8")  # Windows の既定の文字コードでは日本語を出せない
    want = required(args.os)
    errors = problems(Path(args.log).read_text(encoding="utf-8", errors="replace"), args.os, want)
    for e in errors:
        print(f"::error title=outpost-fs のテストが走っていない::{e}")
    if not errors:
        print(f"必要な {len(want)} 件のテストはすべて走った（{args.os}）")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
