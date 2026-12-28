#!/usr/bin/env python3
"""outpost-fs のテストが、その OS で本当に走ったかを `cargo test` のログから確かめる（ci.yml の outpost-fs ジョブ）。

`cfg` の書き間違いなどで OS 固有のテストが消えても、cargo test は成功する。スキップ（ignored）や
絞り込み（filtered out）も成功になる。どれも「通った」と数えない。

件数ではなく**名前**で確かめる。必要な名前は、次の 2 つを合わせたもの。
- 固定の表（MUST_*）: 受け入れ条件を担うテスト。テストそのものを消しても気づける
- ソースの `#[test]` から `cfg` を見ずに集めたもの: 足したテストが自動で必須になり、`cfg` が誤って外れても気づける
  （ある OS で走らないのが正しいものは、NOT_ON と LINUX_ONLY に書く）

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
    ("tests/unix_it.rs", "unverified_filesystem_is_refused_as_root"),
    ("src/sys/unix.rs", "ext2_と_ext3_は_ext4_と見分けて断る"),
}

# 受け入れ条件を担うテスト。ソースから集めるだけだと、テストそのものを消したときに気づけないので、ここにも名前を
# 持つ。改名・削除するときは、受け入れ条件を担うものが残るかを確かめてから、この表を直す。
# 足したテストは、載せなくてもソースから集めた分として必須になる。大事なものは、ここにも足す。
MUST_BOTH = {
    "src/lib.rs": (
        "path::tests::windows_でだけ断る形",
        "path::tests::どの_os_でも断る形",
        "path::tests::普通の名前は通す",
        "path::tests::要素に分かれる",
        "policy::tests::リンク数はファイルだけで見る",
        "policy::tests::安全側の既定",
        "root::tests::busy_neighbours_and_growing_file_do_not_fail",
        "root::tests::moved_out_and_back_while_reading_is_discarded",
        "root::tests::moving_changes_the_stamp_of_both_the_item_and_its_parent",
        "root::tests::one_time_move_is_retried_with_a_fresh_result",
        "root::tests::root_moved_out_and_back_is_discarded",
        "root::tests::work_that_cannot_repeat_fails_at_once",
        "trail::tests::変わったばかりの時刻は使わない",
        "trail::tests::番号が違えば同じ道筋ではない",
        "trail::tests::秒単位の時刻は次の秒まで使わない",
        "trail::tests::親か子のどちらかが変わっていなければ動いていない",
    ),
    "tests/boundary_it.rs": (
        "errors_and_debug_do_not_reveal_paths",
        "hard_link_to_outside_is_refused",
        "hostile_path_syntax_never_reads_outside",
        "limits_are_enforced",
        "links_are_listed_but_never_followed",
        "reads_lists_and_stats_inside_with_various_names",
        "replaced_or_moved_after_open_returns_nothing",
        "root_removed_moved_or_replaced_is_an_error",
        "unusable_roots_are_refused",
        "wrong_kind_and_missing_are_distinguished",
    ),
    "tests/memory_it.rs": (
        "memory_does_not_grow_with_file_size_or_entry_count",
    ),
    "tests/race_it.rs": (
        "directory_moved_out_and_back",
        "file_swapped_with_hard_link",
        "file_swapped_with_symlink",
        "metadata_and_listing_during_swap",
        "middle_directory_swapped_with_link",
        "root_itself_swapped",
    ),
}
MUST_WINDOWS = {
    "src/lib.rs": (
        "sys::windows::tests::os_のエラーを理由に分ける",
        "sys::windows::tests::壊れた一覧は読まない",
        "sys::windows::tests::見分けられない_reparse_tag_は断る",
    ),
    "tests/windows_cloud_it.rs": (
        "cloud_placeholder_is_not_downloaded_and_not_read",
    ),
    "tests/windows_it.rs": (
        "ancestors_cannot_move_while_root_is_open",
        "dacl_denied_file_is_permission_denied",
        "exclusively_opened_or_locked_file_is_in_use",
        "held_oplock_does_not_block",
        "junction_is_refused_at_every_level",
        "offline_attribute_is_not_downloaded",
        "paths_longer_than_260_characters_are_read",
        "short_names_and_case_stay_inside",
        "unreadable_parent_is_refused_at_open",
        "windows_only_syntax_is_refused",
    ),
}
MUST_MACOS = {
    "src/lib.rs": (
        "sys::macos::tests::マウントの一覧を読める",
        "sys::macos::tests::中にあるかもしれないマウントを断る",
        "sys::macos::tests::呼び出し元が許していても取りに行かず終わったら元に戻す",
        "sys::unix::tests::os_のエラーを理由に分ける",
        "sys::unix::tests::デバイスは扱わない種類になる",
        "sys::unix::tests::未取得の印を見分ける",
    ),
    "tests/macos_it.rs": (
        "case_insensitive_volume_stays_inside",
        "nfc_and_nfd_names_reach_the_same_file",
        "package_is_a_plain_directory",
        "resource_fork_path_and_icloud_stub_are_refused",
    ),
    "tests/unix_it.rs": (
        "fifo_socket_and_device_are_not_opened",
        "path_deeper_than_the_open_file_limit_is_read",
        "unreadable_file_and_directory_are_permission_denied",
    ),
}
MUST = {"windows": (MUST_BOTH, MUST_WINDOWS), "macos": (MUST_BOTH, MUST_MACOS)}

ANSI = re.compile(r"\x1b\[[0-9;]*m")
TEST_FN = re.compile(r"#\[test\]\s*(?:#\[[^\n]*\]\s*)*fn\s+(\w+)\s*\(")
RUNNING = re.compile(r"^\s*Running (?:unittests )?(\S+\.rs) \(")
# --nocapture では、ほかのテストの出力が行の途中に混ざることがあるので、結果（ok）までは 1 行で求めない。
# 落ちたテストが無いことは、バイナリごとの結果の行で確かめる。
STARTED = re.compile(r"^test (\S+) \.\.\.")
RESULT = re.compile(r"^test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored; \d+ measured; (\d+) filtered out")


def required(os_name: str, crate: Path = CRATE) -> set[tuple[str, str]]:
    """その OS で走るべきテストの（テストバイナリ, テスト名）。固定の表と、ソースにあるものの両方。"""
    out = {(binary, name) for table in MUST[os_name] for binary, names in table.items() for name in names}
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
