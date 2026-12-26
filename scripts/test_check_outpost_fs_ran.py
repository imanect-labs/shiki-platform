"""scripts/check_outpost_fs_ran.py の検査（quality ジョブ）。"""

import re
import unittest
from pathlib import Path

import check_outpost_fs_ran as ran

REPO = Path(__file__).resolve().parent.parent


def log(os_name: str, sep: str = "/", **changed: str) -> str:
    """必要な件数がちょうど通ったログ。changed はバイナリの名前（拡張子なし）→ 差し替える結果の行。"""
    out = []
    for binary, n in ran.REQUIRED[os_name].items():
        stem = Path(binary).stem
        kind = "unittests " if binary.startswith("src/") else ""
        out.append(f"\x1b[1m\x1b[92m     Running\x1b[0m {kind}{binary.replace('/', sep)} (target{sep}debug{sep}{stem}-0a.exe)")
        out.append(changed.get(stem, f"test result: ok. {n} passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.1s"))
    return "\n".join(out)


class OutpostFsRanTest(unittest.TestCase):
    def test_complete_run_passes(self):
        self.assertEqual(ran.problems(log("windows", sep="\\"), "windows"), [])
        self.assertEqual(ran.problems(log("macos"), "macos"), [])

    def test_empty_or_missing_binary_fails(self):
        none = "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.0s"
        self.assertEqual(len(ran.problems(log("windows", windows_cloud_it=none), "windows")), 1)
        # 別の OS のログでは、その OS だけのバイナリが無い。
        self.assertEqual(len(ran.problems(log("macos"), "windows")), 2)
        self.assertEqual(len(ran.problems("", "macos")), len(ran.REQUIRED["macos"]))

    def test_skipped_or_failed_tests_fail(self):
        for line in ["test result: ok. 9 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.0s",
                     "test result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out; finished in 0.0s",
                     "test result: FAILED. 9 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.0s"]:
            with self.subTest(line=line):
                self.assertEqual(len(ran.problems(log("windows", windows_it=line), "windows")), 1)

    def test_required_binaries_exist_and_ci_runs_the_check(self):
        for binaries in ran.REQUIRED.values():
            for binary in binaries:
                with self.subTest(binary=binary):
                    self.assertTrue((REPO / "crates/outpost-fs" / binary).exists())
        text = (REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        job = re.search(r"(?ms)^  outpost-fs:\n(.*?)(?=^  [a-z0-9-]+:\n)", text).group(1)
        self.assertIn('check_outpost_fs_ran.py --os "$OS" test.log', job)


if __name__ == "__main__":
    unittest.main()
