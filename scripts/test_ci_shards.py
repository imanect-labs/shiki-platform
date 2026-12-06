"""scripts/ci_shards.py の検査（quality ジョブで `python3 -m unittest discover -s scripts -p 'test_*.py'`）。

shard の割り当てを誤ると、テストが黙ってどの shard でも回らなくなる。割り当ての和が元の集合と一致すること
（落ちも重複も無いこと）を、小さな入力と実リポジトリの両方で固定する。
"""

import importlib.util
import json
import math
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import ci_shards  # noqa: E402

_spec = importlib.util.spec_from_file_location("ci_select", Path(__file__).with_name("ci-select.py"))
ci = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(ci)

REPO = Path(__file__).resolve().parent.parent


def specs_of(matrix: list[dict]) -> list[str]:
    """e2e_matrix の引数を spec のパスに戻す。"""
    out = []
    for m in matrix:
        for arg in m["args"].split():
            assert arg.startswith("/e2e/") and arg.endswith("$"), arg
            out.append(arg[len("/e2e/"):-1].replace(r"\.", "."))
    return out


def tests_of(matrix: list[dict]) -> list[str]:
    return [t for m in matrix for t in re.findall(r"--test (\S+)", m["args"])]


class LptTest(unittest.TestCase):
    def test_every_item_lands_in_exactly_one_shard(self):
        items = {f"t{i}": float(i % 7 + 1) for i in range(40)}
        groups = ci_shards.lpt(items, 4)
        flat = [n for g in groups for n in g]
        self.assertEqual(sorted(flat), sorted(items))
        self.assertEqual(len(flat), len(set(flat)))

    def test_balances_long_items_apart(self):
        groups = ci_shards.lpt({"a": 100, "b": 100, "c": 1, "d": 1}, 2)
        self.assertEqual(sorted(groups), [["a", "c"], ["b", "d"]])

    def test_preload_keeps_the_loaded_shard_light(self):
        groups = ci_shards.lpt({"a": 10, "b": 10}, 2, preload=[100.0, 0.0])
        self.assertEqual(groups, [[], ["a", "b"]])

    def test_is_deterministic(self):
        items = {f"t{i}": 5.0 for i in range(10)}
        self.assertEqual(ci_shards.lpt(items, 3), ci_shards.lpt(dict(reversed(list(items.items()))), 3))


class E2eTest(unittest.TestCase):
    def test_spec_discovery_follows_playwright_test_match(self):
        tracked = ["web/e2e/a.spec.ts", "web/e2e/x.manual.spec.ts", "web/e2e/sub/b.spec.ts", "web/e2e/helpers.ts",
                   "web/e2e/global-setup.ts", "web/src/a.spec.ts", "web/e2e/c.test.tsx"]
        self.assertEqual(ci_shards.e2e_specs(tracked), ["a.spec.ts", "c.test.tsx", "sub/b.spec.ts", "x.manual.spec.ts"])

    def test_spec_arg_matches_only_its_own_file(self):
        arg = re.compile(ci_shards.spec_arg("a-b.spec.ts"), re.I)
        self.assertTrue(arg.search("/home/runner/work/s/s/web/e2e/a-b.spec.ts"))
        self.assertFalse(arg.search("/home/runner/work/s/s/web/e2e/xa-b.spec.ts"))
        self.assertFalse(arg.search("/home/runner/work/s/s/web/e2e/a-bXspec.ts"))
        self.assertFalse(arg.search("/home/runner/work/s/s/web/e2e/a-b.spec.ts.bak"))
        with self.assertRaises(ValueError):
            ci_shards.spec_arg("a b.spec.ts")

    def test_matrix_covers_every_spec_once(self):
        specs = [f"s{i}.spec.ts" for i in range(50)]
        timings = {s: float(30 + i * 5) for i, s in enumerate(specs)}
        matrix = ci_shards.e2e_matrix(specs, timings)
        self.assertEqual(sorted(specs_of(matrix)), sorted(specs))
        self.assertEqual([m["shard"] for m in matrix], list(range(1, len(matrix) + 1)))
        self.assertTrue(all(m["total"] == len(matrix) for m in matrix))
        self.assertTrue(all(m["args"] for m in matrix))

    def test_shard_count_follows_the_estimate(self):
        self.assertEqual(len(ci_shards.e2e_matrix(["a.spec.ts"], {"a.spec.ts": 10})), 1)
        # 3 本で上限を超える見積もりでも、spec の数より多くはしない
        self.assertEqual(len(ci_shards.e2e_matrix(["a.spec.ts", "b.spec.ts"], {"a.spec.ts": 9999})), 2)
        many = {f"s{i}.spec.ts": 600.0 for i in range(40)}
        self.assertEqual(len(ci_shards.e2e_matrix(list(many), many)), ci_shards.E2E_MAX_SHARDS)

    def test_unknown_specs_are_still_assigned(self):
        matrix = ci_shards.e2e_matrix(["new.spec.ts", "old.spec.ts"], {"old.spec.ts": 30})
        self.assertEqual(sorted(specs_of(matrix)), ["new.spec.ts", "old.spec.ts"])

    def test_no_specs_gives_one_placeholder_shard(self):
        self.assertEqual(ci_shards.e2e_matrix([], {}), [{"shard": 1, "total": 1, "args": ""}])


class CoverageTest(unittest.TestCase):
    def test_selected_run_is_one_shard_without_filters(self):
        self.assertEqual(ci_shards.coverage_matrix(False, ["a", "b"], {}), [{"shard": 1, "total": 1, "args": ""}])

    def test_full_run_splits_integration_tests_and_keeps_unit_tests_in_shard_1(self):
        tests = [f"t{i}_it" for i in range(30)]
        matrix = ci_shards.coverage_matrix(True, tests, {t: float(i) for i, t in enumerate(tests)}, shards=4)
        self.assertEqual(len(matrix), 4)
        self.assertTrue(matrix[0]["args"].startswith("--lib --bins"))
        self.assertTrue(all("--lib" not in m["args"] and "--bins" not in m["args"] for m in matrix[1:]))
        self.assertEqual(sorted(tests_of(matrix)), sorted(tests))
        self.assertEqual(len(tests_of(matrix)), len(set(tests_of(matrix))))

    def test_small_selected_run_stays_one_shard(self):
        timings = {ci_shards.COVERAGE_UNIT: 140.0, "a_it": 200.0, "b_it": 300.0}
        self.assertEqual(ci_shards.coverage_matrix(False, ["a_it", "b_it"], timings),
                         [{"shard": 1, "total": 1, "args": ""}])

    def test_large_selected_run_is_split_like_a_full_run(self):
        tests = [f"t{i}_it" for i in range(40)]
        timings = {ci_shards.COVERAGE_UNIT: 140.0, **{t: 30.0 for t in tests}}  # 合計 1340 秒
        matrix = ci_shards.coverage_matrix(False, tests, timings)
        self.assertEqual(len(matrix), math.ceil(1340 / ci_shards.COVERAGE_SHARD_TARGET))
        self.assertTrue(all(m["total"] == len(matrix) for m in matrix))
        self.assertTrue(matrix[0]["args"].startswith("--lib --bins"))
        self.assertTrue(all("--lib" not in m["args"] for m in matrix[1:]))
        self.assertEqual(sorted(tests_of(matrix)), sorted(tests))
        self.assertEqual(len(tests_of(matrix)), len(set(tests_of(matrix))))

    def test_selected_split_is_capped(self):
        tests = [f"t{i}_it" for i in range(100)]
        matrix = ci_shards.coverage_matrix(False, tests, {t: 100.0 for t in tests})
        self.assertEqual(len(matrix), ci_shards.COVERAGE_SHARDS)
        self.assertEqual(sorted(tests_of(matrix)), sorted(tests))

    def test_duplicate_test_target_names_are_reported(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            for f in ("crates/a/tests/x_it.rs", "crates/b/tests/x_it.rs", "crates/b/tests/y_it.rs"):
                (root / f).parent.mkdir(parents=True, exist_ok=True)
                (root / f).write_text("")
            members = {"a": {"dir": "crates/a"}, "b": {"dir": "crates/b"}}
            errors = ci.duplicate_test_target_errors(root, members)
        self.assertEqual(len(errors), 1)
        self.assertIn("x_it（a, b）", errors[0])

    def test_explicit_test_targets_are_listed_and_checked_for_duplicates(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            (root / "crates/a/tests").mkdir(parents=True)
            (root / "crates/b/tests").mkdir(parents=True)
            (root / "crates/a/tests/x_it.rs").write_text("")
            (root / "crates/b/tests/other.rs").write_text("")
            (root / "crates/a/Cargo.toml").write_text('[package]\nname = "a"\n')
            (root / "crates/b/Cargo.toml").write_text(
                '[package]\nname = "b"\nautotests = false\n\n[[test]]\nname = "x_it"\npath = "tests/other.rs"\n')
            members = {"a": {"dir": "crates/a"}, "b": {"dir": "crates/b"}}
            # b は autotests = false なので tests/other.rs は名前にならず、[[test]] の x_it が入る。
            self.assertEqual(ci_shards.crate_test_targets(root, "crates/b"), ["x_it"])
            self.assertEqual(ci_shards.integration_tests(root, members), ["x_it"])
            errors = ci.duplicate_test_target_errors(root, members)
        self.assertEqual(len(errors), 1)
        self.assertIn("x_it（a, b）", errors[0])

    def test_files_of_explicit_targets_are_not_auto_discovered_again(self):
        # 自動検出が有効なまま `[[test]]` で別名を付けたファイル（tests/*.rs・tests/<名前>/main.rs）は、
        # Cargo では明示名の target だけになる。旧名を列挙すると `--test 旧名` で Cargo が落ちる。
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            (root / "crates/a/tests/nested").mkdir(parents=True)
            for f in ("original.rs", "nested/main.rs", "plain_it.rs", "named.rs"):
                (root / "crates/a/tests" / f).write_text("")
            (root / "crates/a/Cargo.toml").write_text(
                '[package]\nname = "a"\n\n'
                '[[test]]\nname = "renamed"\npath = "tests/original.rs"\n\n'
                '[[test]]\nname = "other"\npath = "tests/nested/main.rs"\n\n'
                '[[test]]\nname = "named"\n')
            self.assertEqual(ci_shards.crate_test_targets(root, "crates/a"), ["named", "other", "plain_it", "renamed"])
            # 別のクレートに実在する original があっても重複にはならない。
            (root / "crates/b/tests").mkdir(parents=True)
            (root / "crates/b/tests/original.rs").write_text("")
            members = {"a": {"dir": "crates/a"}, "b": {"dir": "crates/b"}}
            self.assertEqual(ci.duplicate_test_target_errors(root, members), [])

    def test_integration_tests_follow_cargo_auto_discovery(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            (root / "crates/a/tests/worker_it").mkdir(parents=True)
            (root / "crates/a/tests/common").mkdir(parents=True)
            (root / "crates/b/tests").mkdir(parents=True)
            for f in ("crates/a/tests/x_it.rs", "crates/a/tests/worker_it/main.rs", "crates/a/tests/common/mod.rs",
                      "crates/b/tests/x_it.rs", "crates/b/tests/y.rs"):
                (root / f).write_text("")
            members = {"a": {"dir": "crates/a"}, "b": {"dir": "crates/b"}, "c": {"dir": "crates/c"}}
            self.assertEqual(ci_shards.integration_tests(root, members), ["worker_it", "x_it", "y"])


class TimingsTest(unittest.TestCase):
    def test_coverage_timings_from_cargo_test_log(self):
        log = "\n".join([
            "2026-12-03T03:45:43Z      Running unittests src/lib.rs (target/llvm-cov-target/debug/deps/agent_core-6fcb146f980c201d)",
            "test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.50s",
            "     Running tests/agent_it.rs (target/llvm-cov-target/debug/deps/agent_it-380d80dc03bfe0f9)",
            "test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 10.25s",
            "     Running tests/worker_it/main.rs (target/llvm-cov-target/debug/deps/worker_it-0123456789abcdef)",
            "test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.00s",
            "     Running unittests src/main.rs (target/llvm-cov-target/debug/deps/shiki_server-0123456789abcdef)",
            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.50s",
        ])
        self.assertEqual(ci_shards.coverage_timings(log),
                         {ci_shards.COVERAGE_UNIT: 2.0, "agent_it": 10.2, "worker_it": 2.0})

    def test_e2e_timings_sum_retries_per_spec(self):
        report = {"suites": [{"file": "a.spec.ts", "specs": [], "suites": [
            {"title": "x", "specs": [{"file": "a.spec.ts", "tests": [{"results": [{"duration": 1000}, {"duration": 500}]}]}]},
        ]}, {"file": "b.spec.ts", "specs": [{"tests": [{"results": [{"duration": 2000}]}]}]}]}
        self.assertEqual(ci_shards.e2e_timings(report), {"a.spec.ts": 1.5, "b.spec.ts": 2.0})


class ShardArtifactsTest(unittest.TestCase):
    """flaky-report・selection-gap は shard ごとの artifact（ci-results-rust-1/ …）をまとめて落として読む。"""

    JUNIT = ('<testsuites><testsuite><testcase classname="{c}" name="{n}">{body}</testcase></testsuite></testsuites>')

    def test_flaky_reads_every_shard(self):
        with tempfile.TemporaryDirectory() as d:
            base = Path(d)
            for i, body in ((1, "<flakyFailure/>"), (2, "<flakyFailure/>"), (3, "")):
                (base / f"ci-results-rust-{i}").mkdir()
                (base / f"ci-results-rust-{i}/junit.xml").write_text(self.JUNIT.format(c=f"shiki-a::b{i}", n="t", body=body))
            (base / "ci-results-coverage-2").mkdir()
            (base / "ci-results-coverage-2/coverage-flaky.txt").write_text("shiki-c::d_it x\n")
            # timings 用に一緒に上げる cargo test のログは flaky の集計に混ざらない
            (base / "ci-results-coverage-2/cargo-test.log").write_text("test x ... FAILED\n")
            out = base / "flaky.json"
            ci.main(["flaky", "--dir", str(base), "--output", str(out)])
            titles = [i["title"] for i in json.loads(out.read_text())]
        self.assertEqual(titles, ["flaky: shiki-a::b1 t", "flaky: shiki-a::b2 t", "flaky: shiki-c::d_it x"])

    def test_selection_gap_reads_failures_of_every_shard(self):
        junit = [self.JUNIT.format(c="shiki-a::b", n="t", body="<failure/>")]
        logs = ["error: test failed, to rerun pass `-p shiki-c --test d_it`",
                "error: test failed, to rerun pass `-p shiki-e --lib`"]
        self.assertEqual(ci.failed_rust_tests(junit, logs), {("shiki-a", "b"), ("shiki-c", "d_it"), ("shiki-e", "")})


class RepoTest(unittest.TestCase):
    """実リポジトリでの割り当て。表（ci/test-timings.json）が読めて、全量の割り当てが全部を 1 回ずつ含む。"""

    @classmethod
    def setUpClass(cls):
        cls.members = ci.workspace_packages(REPO)
        cls.tracked = ci.tracked_files(REPO)
        cls.timings = ci_shards.load_timings(REPO)

    def test_timings_table_is_present_and_has_both_sections(self):
        self.assertTrue((REPO / ci_shards.TIMINGS).exists())
        self.assertTrue(self.timings["e2e"])
        self.assertIn(ci_shards.COVERAGE_UNIT, self.timings["coverage"])

    def test_full_e2e_assignment_covers_every_spec(self):
        specs = ci_shards.e2e_specs(self.tracked)
        matrix = ci_shards.e2e_matrix(specs, self.timings["e2e"])
        self.assertEqual(sorted(specs_of(matrix)), specs)
        self.assertLessEqual(len(matrix), ci_shards.E2E_MAX_SHARDS)

    def test_full_coverage_assignment_covers_every_integration_test(self):
        tests = ci_shards.integration_tests(REPO, self.members)
        matrix = ci_shards.coverage_matrix(True, tests, self.timings["coverage"])
        self.assertEqual(sorted(tests_of(matrix)), tests)
        self.assertEqual(len(matrix), ci_shards.COVERAGE_SHARDS)

    def test_select_emits_matrices_for_a_full_run(self):
        sel = ci.select(self.members, [], full_run=True)
        sel["deps"] = False
        mats = ci.shard_matrices(REPO, self.members, self.tracked, sel)
        self.assertEqual(sorted(specs_of(mats["e2e_matrix"])), ci_shards.e2e_specs(self.tracked))
        self.assertEqual(len(mats["coverage_matrix"]), ci_shards.COVERAGE_SHARDS)
        json.dumps(mats)

    def test_selected_coverage_targets_follow_the_selected_packages(self):
        # storage を変えた PR: 依存するクレートが多く選ばれ、coverage は shard に分かれる（1 ジョブだと 45 分に当たっていた）。
        storage = self.members["shiki-storage"]["dir"]
        sel = ci.select(self.members, [f"{storage}/src/lib.rs"])
        targets = ci.coverage_targets(REPO, self.members, sel)
        self.assertIn("storage_it", targets)
        self.assertTrue({t for _, t in ci.ALWAYS_RUN} <= set(targets))
        # changes ジョブが ci.yml へ渡す matrix（shard_matrices の出力）で確かめる。
        matrix = ci.shard_matrices(REPO, self.members, self.tracked, {**sel, "compose": False})["coverage_matrix"]
        self.assertGreater(len(matrix), 1)
        self.assertTrue(all(m["total"] == len(matrix) for m in matrix))
        self.assertTrue(matrix[0]["args"].startswith("--lib --bins"))
        self.assertLessEqual(len(matrix), ci_shards.COVERAGE_SHARDS)
        self.assertEqual(sorted(tests_of(matrix)), targets)
        # 葉に近いクレート 1 つの PR は今までどおり 1 shard（`-p` の軽い経路）。
        jtd = self.members["shiki-jtd"]["dir"]
        sel = ci.select(self.members, [f"{jtd}/src/lib.rs"])
        mats = ci.shard_matrices(REPO, self.members, self.tracked, {**sel, "compose": False})
        self.assertEqual(mats["coverage_matrix"], [{"shard": 1, "total": 1, "args": ""}])

    def test_integration_test_target_names_are_unique_in_the_workspace(self):
        # coverage の `--workspace --test <名前>` が選んでいないクレートの同名 target まで回さないように。
        self.assertEqual(ci.duplicate_test_target_errors(REPO, self.members), [])

    def test_selected_specs_are_split_and_empty_selection_runs_everything(self):
        sel = {"compose": True, "e2e_all": False, "e2e": ["a.spec.ts", "b.spec.ts"], "full": False}
        mats = ci.shard_matrices(REPO, self.members, self.tracked, sel)
        self.assertEqual(sorted(specs_of(mats["e2e_matrix"])), ["a.spec.ts", "b.spec.ts"])
        self.assertEqual(mats["coverage_matrix"], [{"shard": 1, "total": 1, "args": ""}])
        sel["e2e"] = []
        mats = ci.shard_matrices(REPO, self.members, self.tracked, sel)
        self.assertEqual(sorted(specs_of(mats["e2e_matrix"])), ci_shards.e2e_specs(self.tracked))

    def test_no_compose_gives_a_placeholder_matrix(self):
        sel = {"compose": False, "e2e_all": False, "e2e": [], "full": False}
        mats = ci.shard_matrices(REPO, self.members, self.tracked, sel)
        self.assertEqual(mats["e2e_matrix"], [{"shard": 1, "total": 1, "args": ""}])

    def test_select_command_writes_json_matrices_to_github_output(self):
        with tempfile.TemporaryDirectory() as d:
            out = Path(d) / "out"
            subprocess.run([sys.executable, str(REPO / "scripts/ci-select.py"), "select", "--full", "--root", str(REPO),
                            "--github-output", str(out), "--summary", ""], check=True, capture_output=True, cwd=REPO)
            values = dict(line.split("=", 1) for line in out.read_text().splitlines())
        self.assertEqual(len(json.loads(values["coverage_matrix"])), ci_shards.COVERAGE_SHARDS)
        self.assertTrue(json.loads(values["e2e_matrix"]))


if __name__ == "__main__":
    unittest.main()
