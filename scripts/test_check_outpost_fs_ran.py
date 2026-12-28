"""scripts/check_outpost_fs_ran.py の検査（quality ジョブ）。"""

import re
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import check_outpost_fs_ran as ran

REPO = Path(__file__).resolve().parent.parent


def log(tests, sep: str = "/", result: str = "ok. {n} passed; 0 failed; 0 ignored; 0 measured; 0 filtered out") -> str:
    """tests（（バイナリ, テスト名）の集まり）がすべて通ったログ。"""
    out = []
    for binary in sorted({b for b, _ in tests}):
        names = sorted(n for b, n in tests if b == binary)
        kind = "unittests " if binary.startswith("src/") else ""
        out.append(f"\x1b[1m\x1b[92m     Running\x1b[0m {kind}{binary.replace('/', sep)} (target{sep}debug{sep}x-0a.exe)")
        out += [f"test {n} ... ok" for n in names]
        out.append(f"test result: {result.format(n=len(names))}; finished in 0.1s")
    return "\n".join(out)


class OutpostFsRanTest(unittest.TestCase):
    def test_complete_run_passes(self):
        self.assertEqual(ran.problems(log(ran.required("windows"), sep="\\"), "windows"), [])
        self.assertEqual(ran.problems(log(ran.required("macos")), "macos"), [])

    def test_each_required_test_is_checked_by_name(self):
        # 1 件だけが消え、代わりに別の 1 件が増えて件数が同じでも、名前で気づく。
        for os_name in ran.NOT_ON:
            want = ran.required(os_name)
            for binary, name in want:
                with self.subTest(os=os_name, test=name):
                    swapped = (want - {(binary, name)}) | {(binary, "代わりのテスト")}
                    self.assertEqual(ran.problems(log(swapped), os_name), [f"{binary}: {name} が走っていない"])

    def test_os_specific_tests_are_required(self):
        # ソースから集める仕組みが空振りしていないこと。
        self.assertIn(("src/lib.rs", "sys::macos::tests::呼び出し元が許していても取りに行かず終わったら元に戻す"),
                      ran.required("macos"))
        self.assertIn(("src/lib.rs", "root::tests::moved_out_and_back_while_reading_is_discarded"), ran.required("macos"))
        self.assertIn(("tests/windows_cloud_it.rs", "cloud_placeholder_is_not_downloaded_and_not_read"),
                      ran.required("windows"))
        self.assertFalse(any("macos" in b or "macos" in n for b, n in ran.required("windows")))
        self.assertFalse(any("windows_it" in b or "sys::windows" in n for b, n in ran.required("macos")))

    def test_deleting_a_test_from_source_is_noticed(self):
        # ソースからも、ログからも消えた場合。空のクレートを見せて、ソースから 1 件も集まらない状態にする。
        with tempfile.TemporaryDirectory() as empty:
            for os_name, tables in ran.MUST.items():
                fixed = ran.required(os_name, Path(empty))
                self.assertEqual(len(fixed), sum(len(names) for t in tables for names in t.values()))
                for binary, name in fixed:
                    with self.subTest(os=os_name, test=name):
                        errors = ran.problems(log(fixed - {(binary, name)}), os_name, fixed)
                        self.assertEqual(errors, [f"{binary}: {name} が走っていない"])

    def test_fixed_names_exist_in_source(self):
        # Windows / macOS のジョブが回らない PR でも、消した・改名したことに quality ジョブで気づく。
        for os_name in ran.MUST:
            with mock.patch.object(ran, "MUST", {os_name: ()}):
                source = ran.required(os_name)
            with self.subTest(os=os_name):
                self.assertEqual(ran.required(os_name) - source, set())

    def test_exceptions_exist(self):
        for files in ran.NOT_ON.values():
            for f in files:
                with self.subTest(file=f):
                    self.assertTrue((ran.CRATE / f).exists())
        for f, name in ran.LINUX_ONLY:
            with self.subTest(test=name):
                self.assertRegex((ran.CRATE / f).read_text(encoding="utf-8"),
                                 rf'#\[cfg\(target_os = "linux"\)\]\n *#\[test\]\n *fn {name}\(')

    def test_skipped_failed_or_unfinished_runs_fail(self):
        want = ran.required("macos")
        for result in ["ok. {n} passed; 0 failed; 1 ignored; 0 measured; 0 filtered out",
                       "ok. {n} passed; 0 failed; 0 ignored; 0 measured; 1 filtered out",
                       "FAILED. {n} passed; 1 failed; 0 ignored; 0 measured; 0 filtered out"]:
            with self.subTest(result=result):
                self.assertTrue(ran.problems(log(want, result=result), "macos"))
        # 途中で落ちて、結果の行が無い。
        cut = "\n".join(line for line in log(want).splitlines() if not line.startswith("test result"))
        self.assertEqual(len(ran.problems(cut, "macos")), len(want))
        self.assertTrue(ran.problems("", "macos"))

    def test_ci_runs_the_check(self):
        text = (REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        job = re.search(r"(?ms)^  outpost-fs:\n(.*?)(?=^  [a-z0-9-]+:\n)", text).group(1)
        self.assertIn('check_outpost_fs_ran.py --os "$OS" test.log', job)


if __name__ == "__main__":
    unittest.main()
