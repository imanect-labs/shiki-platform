"""scripts/ci-select.py の検査（quality ジョブで `python3 -m unittest discover -s scripts -p 'test_*.py'`）。

選択を誤ると必要なテストが黙って回らなくなるので、全量に倒す条件と依存の辿り方をここで固定する。
"""

import importlib.util
import json
import os
import re
import subprocess
import sys
import tempfile
import textwrap
import tomllib
import unittest
from pathlib import Path
from unittest import mock

_spec = importlib.util.spec_from_file_location("ci_select", Path(__file__).with_name("ci-select.py"))
ci = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(ci)

REPO = Path(__file__).resolve().parent.parent


def fake_workspace(tmp: Path) -> Path:
    """authz ← storage ← data ← api の小さな workspace（data は dev-dependency でも authz を使う）。"""
    (tmp / "Cargo.toml").write_text(
        textwrap.dedent(
            """
            [workspace]
            members = ["crates/*"]
            [workspace.dependencies]
            shiki-authz = { path = "crates/authz" }
            shiki-storage = { path = "crates/storage" }
            """
        )
    )
    crates = {
        "authz": ("shiki-authz", ""),
        "storage": ("shiki-storage", "shiki-authz.workspace = true\n"),
        "data": ("shiki-data", "shiki-storage = { workspace = true }\n[dev-dependencies]\nshiki-authz.workspace = true\n"),
        "api": ("shiki-api", 'shiki-data = { path = "../data" }\n'),
        "yui": ("shiki-yui", ""),
    }
    for d, (name, deps) in crates.items():
        p = tmp / "crates" / d
        p.mkdir(parents=True)
        (p / "Cargo.toml").write_text(f'[package]\nname = "{name}"\n[dependencies]\n{deps}')
    return tmp


class SelectTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.members = ci.workspace_packages(fake_workspace(Path(self._tmp.name)))

    def tearDown(self):
        self._tmp.cleanup()

    def test_dependents_are_selected_transitively(self):
        sel = ci.select(self.members, ["crates/storage/src/lib.rs"])
        self.assertFalse(sel["full"])
        self.assertEqual(sel["packages"], ["shiki-api", "shiki-data", "shiki-storage"])
        self.assertTrue(sel["rust"] and sel["web"] and sel["compose"])
        self.assertFalse(sel["python"])

    def test_leaf_crate_selects_only_itself(self):
        sel = ci.select(self.members, ["crates/yui/src/lib.rs"])
        self.assertEqual(sel["packages"], ["shiki-yui"])

    def test_nested_path_belongs_to_enclosing_crate(self):
        # 除外クレート（crates/tabular/runner 等）の中身は、それを含むクレートの変更として扱う。
        sel = ci.select(self.members, ["crates/data/runner/src/main.rs"])
        self.assertIn("shiki-data", sel["packages"])

    def test_web_only_skips_rust(self):
        sel = ci.select(self.members, ["web/src/app/page.tsx"])
        self.assertFalse(sel["full"] or sel["rust"] or sel["python"])
        self.assertTrue(sel["web"] and sel["compose"])
        self.assertEqual(sel["packages"], [])

    def test_web_file_read_by_a_crate_selects_that_crate(self):
        # crates の外でもクレートが include_str! で読むファイル（スライドのテーマ定義）は、そのクレートを回す。
        with mock.patch.object(ci, "CROSS_TREE_INPUTS", (("web/src/lib/slides/", "shiki-yui"),)):
            sel = ci.select(self.members, ["web/src/lib/slides/themes.json"])
        self.assertFalse(sel["full"])
        self.assertTrue(sel["rust"] and sel["web"])
        self.assertEqual(sel["packages"], ["shiki-yui"])

    def test_python_only(self):
        sel = ci.select(self.members, ["ingestion-worker/app/main.py"])
        self.assertEqual((sel["rust"], sel["web"], sel["python"], sel["compose"]), (False, False, True, False))

    def test_full_triggers(self):
        for f in ["Cargo.toml", "crates/data/Cargo.toml", "migrations/0105_x.sql", ".github/workflows/ci.yml", "deploy/compose/docker-compose.yml",
                  "vendor/secure-exec/src/lib.rs", "rust-toolchain.toml", "scripts/ci-select.py"]:
            with self.subTest(f=f):
                sel = ci.select(self.members, [f])
                self.assertTrue(sel["full"])
                self.assertEqual(sel["nextest_filter"], "all()")
                self.assertEqual(len(sel["packages"]), len(self.members))

    LOCK_BASE = textwrap.dedent(
        """
        [[package]]
        name = "itoa"
        version = "1.0.0"
        source = "registry+https://github.com/rust-lang/crates.io-index"
        checksum = "aaa"

        [[package]]
        name = "serde_json"
        version = "1.0.0"
        source = "registry+https://github.com/rust-lang/crates.io-index"
        checksum = "bbb"
        dependencies = ["itoa"]

        [[package]]
        name = "shiki-storage"
        version = "0.0.0"
        dependencies = ["serde_json", "shiki-authz"]

        [[package]]
        name = "shiki-yui"
        version = "0.0.0"

        [[package]]
        name = "shiki-authz"
        version = "0.0.0"
        """
    )

    def test_cargo_lock_selects_only_users_of_changed_dependencies(self):
        # itoa だけ上がった: itoa → serde_json → shiki-storage と、その依存元（data・api）を選ぶ。
        head = self.LOCK_BASE.replace('version = "1.0.0"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\nchecksum = "aaa"',
                                      'version = "1.0.1"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\nchecksum = "ccc"')
        self.assertNotEqual(head, self.LOCK_BASE)
        sel = ci.select(self.members, ["Cargo.lock"], lock=(self.LOCK_BASE, head))
        self.assertFalse(sel["full"])
        self.assertEqual(sel["packages"], ["shiki-api", "shiki-data", "shiki-storage"])

    def test_cargo_lock_dependency_list_change_is_detected(self):
        # shiki-yui の依存だけが増えた（版は 0.0.0 のまま）: yui とその依存元を選ぶ。
        head = self.LOCK_BASE.replace('name = "shiki-yui"\nversion = "0.0.0"\n',
                                      'name = "shiki-yui"\nversion = "0.0.0"\ndependencies = ["itoa"]\n')
        self.assertNotEqual(head, self.LOCK_BASE)
        sel = ci.select(self.members, ["Cargo.lock"], lock=(self.LOCK_BASE, head))
        self.assertEqual(sel["packages"], ["shiki-yui"])

    def test_cargo_lock_unreadable_or_missing_is_full(self):
        self.assertTrue(ci.select(self.members, ["Cargo.lock"])["full"])
        self.assertTrue(ci.select(self.members, ["Cargo.lock"], lock=(self.LOCK_BASE, "not = [toml"))["full"])

    def test_cargo_lock_without_dependency_change_selects_nothing(self):
        sel = ci.select(self.members, ["Cargo.lock"], lock=(self.LOCK_BASE, self.LOCK_BASE + "\n"))
        self.assertEqual((sel["full"], sel["rust"], sel["packages"]), (False, False, []))

    def test_unknown_path_is_full(self):
        for f in ["scripts/gen-api.sh", "deploy/keycloak/realm.json", "crates/README-unowned.txt"]:
            with self.subTest(f=f):
                self.assertTrue(ci.select(self.members, [f])["full"])

    def test_docs_are_ignored(self):
        sel = ci.select(self.members, ["docs/design.md", "README.md", ".claude/skills/pr/SKILL.md"])
        self.assertFalse(sel["full"] or sel["rust"] or sel["web"] or sel["python"] or sel["compose"])

    def test_merge_queue_runs_everything_unless_docs_only(self):
        self.assertEqual(ci.full_if_changed(["docs/design.md", "README.md"]), (False, ["docs/design.md", "README.md"]))
        self.assertEqual(ci.full_if_changed(["docs/design.md", "web/src/app/page.tsx"]), (True, []))
        self.assertEqual(ci.full_if_changed([]), (False, []))

    def test_markdown_inside_a_crate_is_that_crates_change(self):
        # include_str! でコンパイルに入る .md がある（crates/chat/src/worker/yui_guide.md）。
        sel = ci.select(self.members, ["crates/data/src/guide.md"])
        self.assertIn("shiki-data", sel["packages"])

    def test_unexpected_package_name_is_rejected(self):
        bad = Path(self._tmp.name) / "crates" / "bad"
        bad.mkdir()
        (bad / "Cargo.toml").write_text('[package]\nname = "x\\ny"\n')
        with self.assertRaises(ValueError):
            ci.workspace_packages(Path(self._tmp.name))

    def test_nested_member_is_its_own_package(self):
        # workspace.members に足した入れ子のクレート（crates/tabular/protocol）は、外のクレートの変更として扱わず、
        # そのクレートと依存元を選ぶ。Cargo.toml の変更は全量。workspace.exclude のクレート（runner）は外のクレートの中身。
        root = Path(self._tmp.name)
        (root / "Cargo.toml").write_text(
            '[workspace]\nmembers = ["crates/*", "crates/tabular/protocol"]\nexclude = ["crates/tabular/runner"]\n'
        )
        for d, name, deps in [
            ("tabular", "shiki-tabular", 'shiki-tabular-protocol = { path = "protocol" }\n'),
            ("tabular/protocol", "shiki-tabular-protocol", ""),
            ("tabular/runner", "shiki-tabular-runner", 'shiki-tabular-protocol = { path = "../protocol" }\n'),
        ]:
            p = root / "crates" / d
            p.mkdir(parents=True)
            (p / "Cargo.toml").write_text(f'[package]\nname = "{name}"\n[dependencies]\n{deps}')
        members = ci.workspace_packages(root)
        self.assertIn("shiki-tabular-protocol", members)
        self.assertNotIn("shiki-tabular-runner", members)
        self.assertEqual(members["shiki-tabular"]["deps"], {"shiki-tabular-protocol"})
        sel = ci.select(members, ["crates/tabular/protocol/src/sql_guard.rs"])
        self.assertEqual(sel["packages"], ["shiki-tabular", "shiki-tabular-protocol"])
        self.assertIn("package(=shiki-tabular-protocol)", sel["nextest_filter"])
        self.assertTrue(ci.select(members, ["crates/tabular/protocol/Cargo.toml"])["full"])
        self.assertEqual(ci.select(members, ["crates/tabular/runner/src/main.rs"])["packages"], ["shiki-tabular"])

    def test_always_run_is_in_the_filter(self):
        f = ci.select(self.members, ["crates/yui/src/lib.rs"])["nextest_filter"]
        self.assertIn("package(=shiki-yui)", f)
        self.assertIn("binary_id(=shiki-data::policy_threat_it)", f)
        self.assertIn("binary_id(=shiki-authz::check)", f)

    def test_always_run_tests_are_one_invocation(self):
        tests = ci.select(self.members, ["crates/yui/src/lib.rs"])["always_run_tests"].split()
        self.assertEqual(tests[0::2], ["--test"] * len(ci.ALWAYS_RUN))
        self.assertEqual(len(set(tests[1::2])), len(ci.ALWAYS_RUN), "テスト名は workspace 内で一意であること")

    def test_full_run_flag(self):
        sel = ci.select(self.members, [], full_run=True)
        self.assertTrue(sel["full"] and sel["rust"] and sel["python"])
        self.assertTrue(sel["e2e_all"])

    def test_e2e_without_compose_or_table(self):
        sel = ci.select(self.members, ["ingestion-worker/app.py"])
        self.assertEqual((sel["compose"], sel["e2e_all"], sel["e2e"], sel["e2e_args"]), (False, False, [], ""))
        # 対応表が渡されなければ E2E は全部（e2e_args が空 = playwright test に引数を渡さない）。
        sel = ci.select(self.members, ["web/src/app/page.tsx"])
        self.assertEqual((sel["e2e_all"], sel["e2e_args"]), (True, ""))

    def test_table_only_change_does_not_start_jobs(self):
        sel = ci.select(self.members, ["ci/scenarios.toml"])
        self.assertFalse(sel["full"] or sel["rust"] or sel["compose"])

    def test_querylint_config_is_its_own_job(self):
        # querylint の設定とベースラインは専用ジョブが回すので、workspace のテストを選ばない。
        sel = ci.select(self.members, ["ci/querylint.toml", "ci/querylint-baseline.json"])
        self.assertFalse(sel["full"] or sel["rust"] or sel["compose"], sel["reasons"])
        # ci/ の別ファイルは従来どおり全量に倒す。
        self.assertTrue(ci.select(self.members, ["ci/other.toml"])["full"])

    def test_always_run_errors(self):
        root = Path(self._tmp.name)
        tests = root / "crates" / "data" / "tests"
        tests.mkdir()
        (tests / "cross_tenant_it.rs").write_text("")
        (tests / "plain_it.rs").write_text("")
        errors = "\n".join(ci.always_run_errors(root, self.members))
        self.assertIn("crates/data/tests/cross_tenant_it.rs", errors)  # 脅威テストらしい名前
        self.assertNotIn("plain_it", errors)
        self.assertIn("policy_threat_it", errors)  # ALWAYS_RUN にあるのに実在しない


class SelectionGapTest(unittest.TestCase):
    JUNIT = textwrap.dedent(
        """\
        <testsuites><testsuite name="shiki-data::record_stream_it">
          <testcase name="slow" classname="shiki-data::record_stream_it"><failure message="x"/></testcase>
          <testcase name="ok" classname="shiki-data::record_stream_it"/>
          <testcase name="retried" classname="shiki-yui"><flakyFailure message="y"/></testcase>
        </testsuite></testsuites>
        """
    )
    LOG = "error: test failed, to rerun pass `-p shiki-chat --test threads_it`\n" \
          "error: test failed, to rerun pass `-p shiki-yui --lib`\n"
    REPORT = (
        '{"suites": [{"title": "notes.spec.ts", "file": "notes.spec.ts", "specs": [], "suites": ['
        '{"title": "x", "file": "notes.spec.ts", "specs": [{"file": "notes.spec.ts", "tests": [{"status": "unexpected"}]}]}]},'
        '{"title": "data.spec.ts", "file": "data.spec.ts", "specs": [{"file": "data.spec.ts", "tests": [{"status": "flaky"}]}]}]}'
    )

    def test_failed_tests_are_parsed(self):
        self.assertEqual(
            ci.failed_rust_tests([self.JUNIT], [self.LOG]),
            {("shiki-data", "record_stream_it"), ("shiki-chat", "threads_it"), ("shiki-yui", "")},
        )
        self.assertEqual(ci.failed_e2e_specs([self.REPORT]), {"notes.spec.ts"})

    def test_gap_lists_only_tests_the_pr_would_not_select(self):
        sel = {"full": False, "packages": ["shiki-chat"], "e2e_all": False, "e2e": ["auth.spec.ts"]}
        failed = {("shiki-data", "record_stream_it"), ("shiki-chat", "threads_it"), ("shiki-data", "policy_threat_it")}
        r = ci.selection_gap(sel, failed, {"notes.spec.ts", "auth.spec.ts"})
        self.assertEqual(r["missed"], ["shiki-data::record_stream_it", "E2E notes.spec.ts"])
        # 常に回す脅威テストと、選ばれていたものは「PR でも選ばれる」側。
        self.assertEqual(r["caught"], ["shiki-chat::threads_it", "shiki-data::policy_threat_it", "E2E auth.spec.ts"])

    def test_unit_tests_are_selected_when_the_pr_coverage_is_split(self):
        # coverage を shard に分けた選択実行は shard 1 が workspace 全体の `--lib --bins` を回すので、選んでいない
        # クレートの lib・bin のテストでも coverage で落ちたものは PR で回る。結合テストは選んだパッケージのものだけ。
        log = "\n".join([
            "error: test failed, to rerun pass `-p shiki-jobq --lib`",
            "error: test failed, to rerun pass `-p shiki-jobq --bin jobq-worker`",
            "error: test failed, to rerun pass `-p shiki-jobq --test jobq_trace_it`",
        ])
        failed = ci.failed_rust_tests([], [log])
        units = ci.coverage_only_unit_failures([], [log])
        self.assertEqual(units, {("shiki-jobq", "")})
        one = {"full": False, "packages": ["shiki-chat"], "e2e_all": False, "e2e": [],
               "coverage_matrix": [{"shard": 1, "total": 1, "args": ""}]}
        split = {**one, "coverage_matrix": [{"shard": i, "total": 3, "args": ""} for i in (1, 2, 3)]}
        self.assertEqual(ci.selection_gap(one, failed, set(), [], units)["missed"],
                         ["shiki-jobq（lib）", "shiki-jobq::jobq_trace_it"])
        self.assertEqual(ci.selection_gap(split, failed, set(), [], units)["missed"], ["shiki-jobq::jobq_trace_it"])

    def test_unit_tests_failed_only_in_nextest_are_still_a_gap_when_split(self):
        # nextest（rust ジョブ）は選んだパッケージだけを回し、実行の条件も coverage と違うので、nextest だけで落ちた
        # 選外のクレートのユニットテストは、coverage を分けた選択でも漏れとして残す。
        junit = ('<testsuites><testsuite><testcase name="a" classname="shiki-jobq"><failure/></testcase>'
                 '<testcase name="b" classname="shiki-jobq::bin/jobq-worker"><failure/></testcase>'
                 '</testsuite></testsuites>')
        failed = ci.failed_rust_tests([junit], [])
        split = {"full": False, "packages": ["shiki-chat"], "e2e_all": False, "e2e": [],
                 "coverage_matrix": [{"shard": i, "total": 3, "args": ""} for i in (1, 2, 3)]}
        self.assertEqual(ci.selection_gap(split, failed, set(), [], ci.coverage_only_unit_failures([junit], []))["missed"],
                         ["shiki-jobq（lib）", "shiki-jobq::bin/jobq-worker"])

    def test_coverage_bin_failure_does_not_hide_a_nextest_lib_failure_in_the_same_crate(self):
        # 選外の同じクレートで nextest の lib と coverage の別の bin が落ちた: lib・bin は同じキーに畳まれるが、
        # nextest で落ちたものは coverage の補正で隠さない。
        junit = ('<testsuites><testsuite><testcase name="a" classname="shiki-jobq"><failure/></testcase>'
                 '</testsuite></testsuites>')
        log = "error: test failed, to rerun pass `-p shiki-jobq --bin jobq-worker`"
        failed = ci.failed_rust_tests([junit], [log])
        units = ci.coverage_only_unit_failures([junit], [log])
        self.assertEqual(units, set())
        split = {"full": False, "packages": ["shiki-chat"], "e2e_all": False, "e2e": [],
                 "coverage_matrix": [{"shard": i, "total": 3, "args": ""} for i in (1, 2, 3)]}
        self.assertEqual(ci.selection_gap(split, failed, set(), [], units)["missed"], ["shiki-jobq（lib）"])

    def test_failed_job_the_pr_would_skip_is_a_gap(self):
        sel = {"full": False, "rust": False, "web": True, "compose": True, "python": False,
               "packages": [], "e2e_all": False, "e2e": []}
        r = ci.selection_gap(sel, set(), set(), ["python", "compose-smoke", "tabular-runner", "changes"])
        self.assertEqual(r["missed"], ["ジョブ python（PR では回らない）"])

    def test_flaky_tests_are_parsed(self):
        junit = self.JUNIT.replace(
            "</testsuite>",
            '<testcase name="both" classname="shiki-x::y"><flakyFailure/><failure message="z"/></testcase></testsuite>',
        )
        # 最後まで落ちたもの（failure）は flaky に数えない。
        self.assertEqual(ci.flaky_rust_tests([junit]), ["shiki-yui retried"])
        report = (
            '{"suites": [{"title": "data.spec.ts", "file": "data.spec.ts", "specs": [], "suites": ['
            '{"title": "grid", "file": "data.spec.ts", "specs": ['
            '{"title": "edits a cell", "file": "data.spec.ts", "tests": [{"status": "flaky"}]},'
            '{"title": "sorts", "file": "data.spec.ts", "tests": [{"status": "expected"}]}]}]}]}'
        )
        self.assertEqual(ci.flaky_e2e_tests([report]), ["E2E data.spec.ts › grid › edits a cell"])

    def test_flaky_issue_candidates_are_limited(self):
        with tempfile.TemporaryDirectory() as tmp:
            cases = "".join(f'<testcase name="t{i}" classname="shiki-a::b"><flakyFailure/></testcase>' for i in range(3))
            Path(tmp, "junit.xml").write_text(f"<testsuites><testsuite>{cases}</testsuite></testsuites>")
            out = Path(tmp, "flaky.json")
            ci.main(["flaky", "--dir", tmp, "--output", str(out), "--limit", "2"])
            issues = json.loads(out.read_text())
        self.assertEqual([i["title"] for i in issues], ["flaky: shiki-a::b t0", "flaky: shiki-a::b t1"])
        self.assertIn("`shiki-a::b t0`", issues[0]["body"])

    COVERAGE_LOG = textwrap.dedent(
        """
             Running tests/storage_it.rs (target/llvm-cov-target/debug/deps/storage_it-36eedf5ee346a777)
        test share_link_ok ... ok
        test upload_gc_sweeps_across_batch_boundary ... FAILED
        failures:
            upload_gc_sweeps_across_batch_boundary
        test result: FAILED. 51 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 21.48s
        error: test failed, to rerun pass `-p shiki-storage --test storage_it`
             Running unittests src/lib.rs (target/llvm-cov-target/debug/deps/shiki_yui-1)
        test render::a ... FAILED
        test render::b - should panic ... FAILED
        error: test failed, to rerun pass `-p shiki-yui --lib`
        error: 2 targets failed:
            `-p shiki-storage --test storage_it`
            `-p shiki-yui --lib`
        """
    )

    def test_cargo_failures_are_grouped_by_binary(self):
        self.assertEqual(
            ci.cargo_failures(self.COVERAGE_LOG),
            [
                {"package": "shiki-storage", "kind": "test", "name": "storage_it",
                 "tests": ["upload_gc_sweeps_across_batch_boundary"]},
                {"package": "shiki-yui", "kind": "lib", "name": "", "tests": ["render::a", "render::b"]},
            ],
        )

    def test_retry_args_keep_workspace_features_on_full_runs(self):
        it = {"package": "shiki-storage", "kind": "test", "name": "storage_it", "tests": []}
        lib = {"package": "shiki-yui", "kind": "lib", "name": "", "tests": []}
        self.assertEqual(ci.retry_args(it, True), "--workspace --test storage_it")
        self.assertEqual(ci.retry_args(it, False), "-p shiki-storage --test storage_it")
        self.assertEqual(ci.retry_args(lib, True), "-p shiki-yui --lib")
        binary = {"package": "shiki-api", "kind": "bin", "name": "shiki-server", "tests": []}
        self.assertEqual(ci.retry_args(binary, True), "--workspace --bin shiki-server")
        self.assertEqual(ci.retry_args(binary, False), "-p shiki-api --bin shiki-server")

    def test_coverage_retry_writes_targets_and_flaky_names(self):
        with tempfile.TemporaryDirectory() as tmp:
            log, targets = Path(tmp, "log"), Path(tmp, "t")
            log.write_text(self.COVERAGE_LOG)
            argv = ["coverage-retry", "--log", str(log), "--full", "--targets", str(targets)]
            self.assertEqual(ci.main(argv), 0)
            # nextest の JUnit と同じ名前にして、flaky-report の Issue を同じテストでまとめる。
            # `- should panic` は表示の注記なので名前に入れない。
            self.assertEqual(
                [line.split("\t") for line in targets.read_text().splitlines()],
                [["--workspace --test storage_it", "shiki-storage::storage_it upload_gc_sweeps_across_batch_boundary"],
                 ["-p shiki-yui --lib", "shiki-yui render::a", "shiki-yui render::b"]],
            )

    def test_coverage_retry_refuses_build_failures_and_mass_failures(self):
        with tempfile.TemporaryDirectory() as tmp:
            log, targets = Path(tmp, "log"), Path(tmp, "t")
            argv = ["coverage-retry", "--log", str(log), "--targets", str(targets)]
            log.write_text("error[E0308]: mismatched types\nerror: could not compile `shiki-x`\n")
            self.assertEqual(ci.main(argv), 1)
            # 片方の呼出しがビルド失敗なら、もう片方に回し直せる失敗があっても回し直さない。
            ok = Path(tmp, "ok")
            ok.write_text(self.COVERAGE_LOG)
            self.assertEqual(ci.main(argv[:2] + [str(ok), "--log"] + argv[2:]), 1)
            log.write_text("".join(f"error: test failed, to rerun pass `-p shiki-{i} --lib`\n" for i in range(4)))
            self.assertEqual(ci.main(argv), 1)
            self.assertEqual(targets.read_text(), "")

    def test_coverage_retry_never_hides_an_outpost_fs_failure(self):
        # 差し替えとの競争のテスト。1 回でも落ちたら漏れなので、ほかの失敗と一緒でも回し直さない。
        with tempfile.TemporaryDirectory() as tmp:
            log, targets = Path(tmp, "log"), Path(tmp, "t")
            log.write_text("test a ... FAILED\nerror: test failed, to rerun pass `-p shiki-outpost-fs --test race_it`\n"
                           "test b ... FAILED\nerror: test failed, to rerun pass `-p shiki-data --test authz_memo_it`\n")
            self.assertEqual(ci.main(["coverage-retry", "--log", str(log), "--targets", str(targets)]), 1)
            self.assertEqual(targets.read_text(), "")

    def test_same_binary_from_both_runs_counts_once(self):
        # 選択したパッケージと常に回す脅威テストの両方で同じバイナリが落ちても、1 個と数える。
        twice = "".join(
            f"test {t} ... FAILED\nerror: test failed, to rerun pass `-p shiki-data --test {b}`\n"
            for b, t in [("policy_threat_it", "a"), ("authz_memo_it", "b"), ("policy_threat_it", "a"), ("policy_threat_it", "c")]
        )
        with tempfile.TemporaryDirectory() as tmp:
            first, second = Path(tmp, "1"), Path(tmp, "2")
            first.write_text(twice)
            second.write_text("test b ... FAILED\nerror: test failed, to rerun pass `-p shiki-data --test authz_memo_it`\n")
            targets = Path(tmp, "t")
            argv = ["coverage-retry", "--log", str(first), "--log", str(second), "--targets", str(targets)]
            self.assertEqual(ci.main(argv), 0)
            self.assertEqual(
                [line.split("\t") for line in targets.read_text().splitlines()],
                [["-p shiki-data --test policy_threat_it", "shiki-data::policy_threat_it a", "shiki-data::policy_threat_it c"],
                 ["-p shiki-data --test authz_memo_it", "shiki-data::authz_memo_it b"]],
            )

    def test_coverage_flaky_is_reported_with_nextest_flaky(self):
        with tempfile.TemporaryDirectory() as tmp:
            Path(tmp, "junit.xml").write_text(
                '<testsuites><testsuite><testcase name="t" classname="shiki-a::b"><flakyFailure/></testcase>'
                "</testsuite></testsuites>"
            )
            Path(tmp, "coverage").mkdir()
            Path(tmp, "coverage", "coverage-flaky.txt").write_text("shiki-a::b t\nshiki-storage::storage_it x\n")
            out = Path(tmp, "flaky.json")
            ci.main(["flaky", "--dir", tmp, "--output", str(out)])
            titles = [i["title"] for i in json.loads(out.read_text())]
        self.assertEqual(titles, ["flaky: shiki-a::b t", "flaky: shiki-storage::storage_it x"])

    def test_truncated_junit_is_skipped(self):
        self.assertEqual(ci.failed_rust_tests(["<testsuites><testsuite>"], []), set())

    def test_full_selection_has_no_gap(self):
        sel = {"full": True, "packages": [], "e2e_all": True, "e2e": []}
        self.assertEqual(ci.selection_gap(sel, {("x", "y")}, {"z.spec.ts"})["missed"], [])


class DesktopTest(unittest.TestCase):
    """desktop ジョブ（Windows・macOS のランナー）は、desktop/ かそのワークフローを変えたときだけ回す。"""

    def test_desktop_changes_run_only_the_desktop_job(self):
        members = ci.workspace_packages(REPO)
        for f in ["desktop/app/src/main.rs", "desktop/Cargo.lock", "desktop/app/Cargo.toml", "desktop/deny.toml",
                  ".github/workflows/desktop.yml"]:
            with self.subTest(f=f):
                self.assertTrue(ci.desktop_changed([f]))
                self.assertFalse(ci.deps_changed([f]))
                sel = ci.select(members, [f])
                self.assertFalse(sel["full"] or sel["rust"] or sel["web"] or sel["python"] or sel["compose"])

    def test_other_changes_do_not_run_it(self):
        for files in [[], ["crates/yui/src/lib.rs", "Cargo.lock"], [".github/workflows/ci.yml", "scripts/ci-select.py"],
                      ["web/src/desktop/x.ts"], ["docs/desktop/webview-poc.md", "desktop/README.md"]]:
            with self.subTest(files=files):
                self.assertFalse(ci.desktop_changed(files))

    def test_desktop_job_is_a_required_check(self):
        ci_yml = (REPO / ".github/workflows/ci.yml").read_text()
        needs = re.search(r"^  ci-ok:\n.*?needs: \[(.*?)\]", ci_yml, re.S | re.M).group(1)
        self.assertIn("desktop", re.split(r"[,\s]+", needs))

    def test_gui_dependencies_stay_out_of_the_root_lock(self):
        names = {p["name"] for p in tomllib.loads((REPO / "Cargo.lock").read_text())["package"]}
        self.assertFalse(names & {"tauri", "wry", "tao", "shiki-desktop"})


class DepsTest(unittest.TestCase):
    """cargo-deny の advisories を回すか（依存の定義を変えた PR だけ）。外の情報で落ちる検査を関係ない PR に出さない。"""

    def test_dependency_definitions_turn_on_advisories(self):
        for f in ["Cargo.lock", "Cargo.toml", "deny.toml", "crates/data/Cargo.toml",
                  "crates/script-runtime/guest/deny-advisories.toml",
                  "crates/tabular/runner/Cargo.lock", "crates/script-runtime/guest/Cargo.lock",
                  "vendor/secure-exec/Cargo.toml", ".cargo/config.toml", ".cargo/config"]:
            with self.subTest(f=f):
                self.assertTrue(ci.deps_changed(["crates/yui/src/lib.rs", f]))

    def test_dependency_changes_also_run_licenses_bans_sources(self):
        # licenses / bans / sources（cargo-deny ジョブ）は rust のときに回る。依存の定義の変更で結果が変わり得るので、
        # deps になる変更は必ず rust も立てる（依存を変えない PR では結果が変わらないので回らなくてよい）。
        members = ci.workspace_packages(REPO)
        for f in ["Cargo.toml", "deny.toml", "crates/data/Cargo.toml", "crates/script-runtime/guest/Cargo.lock",
                  "crates/script-runtime/guest/deny-advisories.toml", "crates/tabular/runner/Cargo.lock", "vendor/secure-exec/Cargo.toml", ".cargo/config.toml"]:
            with self.subTest(f=f):
                self.assertTrue(ci.deps_changed([f]))
                self.assertTrue(ci.select(members, [f])["rust"])

    def test_other_changes_do_not(self):
        for files in [[], ["crates/yui/src/lib.rs"], [".github/workflows/ci.yml", "scripts/ci-select.py"],
                      ["web/package.json", "web/pnpm-lock.yaml"], ["crates/data/deny.toml.md"], ["docs/Cargo.toml.md"]]:
            with self.subTest(files=files):
                self.assertFalse(ci.deps_changed(files))

    def test_ci_yml_runs_advisories_only_on_deps(self):
        # licenses / bans / sources は常に回すゲート、advisories は deps のときだけ回すゲート（ci-ok に入る）。
        text = (REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        jobs = dict(re.findall(r"(?ms)^  ([a-z0-9-]+):\n(.*?)(?=^  [a-z0-9-]+:\n|\Z)", text))
        self.assertIn("deps: ${{ steps.select.outputs.deps }}", jobs["changes"])
        advisories = jobs["cargo-deny-advisories"]
        self.assertIn("if: needs.changes.outputs.deps == 'true'", advisories)
        for manifest in ["", "--manifest-path crates/script-runtime/guest/Cargo.toml "
                         "--config crates/script-runtime/guest/deny-advisories.toml ",
                         "--manifest-path crates/tabular/runner/Cargo.toml "]:
            with self.subTest(manifest=manifest):
                self.assertIn(f"cargo deny {manifest}--all-features check advisories", advisories)
        # ゲスト専用の設定は、ゲストの検査だけに渡す（ほかの lock はルートの deny.toml）。
        self.assertEqual(advisories.count("--config "), 1)
        for job in ["cargo-deny", "tabular-runner"]:
            with self.subTest(job=job):
                checks = re.findall(r"run: (cargo deny [^\n]*)", jobs[job])
                self.assertTrue(checks)
                for c in checks:
                    self.assertTrue(c.endswith("check licenses bans sources"), c)
        # マージキューで base を取れないときの全量は advisories も回す（main の push の全量は回さない）。
        self.assertIn("select --full --deps", jobs["changes"])
        ci_ok_needs = re.search(r"needs: \[([^\]]*)\]", jobs["ci-ok"]).group(1)
        self.assertIn("cargo-deny-advisories", ci_ok_needs)
        self.assertIn("cargo-deny-advisories", ci.JOB_FLAGS)

    def test_scheduled_run_passes_guest_config_only_to_guest(self):
        # 定期実行の検査の段を、引数を記録するだけの偽の cargo で実際に走らせ、マニフェストごとに渡る設定を確かめる
        # （文字列の照合だと、変数への代入だけ残って --config が外れても気づけない）。
        text = (REPO / ".github/workflows/deps-advisories.yml").read_text(encoding="utf-8")
        steps = re.findall(r"(?ms)^      - name: cargo deny check advisories\n.*?^        run: \|\n((?:^ {10}[^\n]*\n|^\n)+)", text)
        self.assertEqual(len(steps), 1)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "scripts").symlink_to(REPO / "scripts")
            fake = root / "bin" / "cargo"
            fake.parent.mkdir()
            # 1 回の呼び出しを JSON の配列 1 行で残す（空白でつなぐと、引用符の誤りで引数の区切りが変わっても気づけない）。
            fake.write_text(f"#!{sys.executable}\nimport json, os, sys\n"
                            "with open(os.environ['CARGO_ARGS_LOG'], 'a') as f:\n"
                            "    f.write(json.dumps(sys.argv[1:]) + '\\n')\n")
            fake.chmod(0o755)
            log = root / "args.log"
            env = {**os.environ, "PATH": f"{fake.parent}{os.pathsep}{os.environ['PATH']}", "CARGO_ARGS_LOG": str(log)}
            done = subprocess.run(["bash", "-e", "-c", textwrap.dedent(steps[0])], cwd=root, env=env,
                                  capture_output=True, text=True)
            self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
            calls = [json.loads(line) for line in log.read_text().splitlines()]
        expected = [
            ("Cargo.toml", "deny.toml"),
            ("crates/script-runtime/guest/Cargo.toml", ci.GUEST_ADVISORIES_CONFIG),
            ("crates/tabular/runner/Cargo.toml", "deny.toml"),
            ("desktop/Cargo.toml", "desktop/deny.toml"),
        ]
        self.assertEqual(calls, [
            ["deny", "--manifest-path", manifest, "--config", config,
             "--format", "json", "--all-features", "check", "advisories"]
            for manifest, config in expected
        ])

    def test_guest_only_ignores_are_not_in_root_config(self):
        # ルートの ignore は全部の Cargo.lock に効く。wasm の中で動くことを前提にした除外がルートに入ったら落とす。
        def ignored(path: str) -> set[str]:
            entries = tomllib.loads((REPO / path).read_text(encoding="utf-8"))["advisories"]["ignore"]
            return {e if isinstance(e, str) else e.get("id", "") for e in entries}

        guest_only = ignored(ci.GUEST_ADVISORIES_CONFIG) | {"RUSTSEC-2026-0709"}
        self.assertEqual(ignored("deny.toml") & guest_only, set(),
                         f"ゲスト専用の除外は {ci.GUEST_ADVISORIES_CONFIG} にだけ書く")


class OutpostFsTest(unittest.TestCase):
    """Windows / macOS の outpost-fs ジョブ。関係する変更のときだけ回し、落ちたら ci-ok で止める。"""

    def setUp(self):
        self.members = ci.workspace_packages(REPO)

    def test_related_changes_turn_it_on(self):
        for f in ["crates/outpost-fs/src/sys/windows.rs", "crates/outpost-fs/tests/race_it.rs",
                  "crates/outpost-fs/Cargo.toml", ".github/workflows/ci.yml", "scripts/ci-select.py",
                  "scripts/check_outpost_fs_ran.py", "rust-toolchain.toml", "Cargo.toml", "clippy.toml", ".cargo/config.toml"]:
            with self.subTest(f=f):
                self.assertTrue(ci.outpost_fs_changed(self.members, ["web/src/app/page.tsx", f], None))

    def test_unrelated_changes_do_not(self):
        for files in [[], ["crates/storage/src/lib.rs"], ["web/src/app/page.tsx"], ["ingestion-worker/pyproject.toml"],
                      ["migrations/0001_init.sql"], ["docs/outpost-fs-evidence.md"], ["crates/data/Cargo.toml"],
                      [".github/workflows/images.yml"]]:
            with self.subTest(files=files):
                self.assertFalse(ci.outpost_fs_changed(self.members, files, None))

    def test_workspace_crates_it_uses_turn_it_on(self):
        members = {"shiki-outpost-fs": {"dir": "crates/outpost-fs", "deps": {"shiki-a"}},
                   "shiki-a": {"dir": "crates/a", "deps": {"shiki-b"}},
                   "shiki-b": {"dir": "crates/b", "deps": set()},
                   "shiki-user": {"dir": "crates/user", "deps": {"shiki-outpost-fs"}}}
        self.assertTrue(ci.outpost_fs_changed(members, ["crates/b/src/lib.rs"], None))
        # 使う側の変更では回さない。
        self.assertFalse(ci.outpost_fs_changed(members, ["crates/user/src/lib.rs"], None))

    def test_lock_change_matters_only_for_its_dependencies(self):
        lock = (REPO / "Cargo.lock").read_text(encoding="utf-8")

        def bumped(name):
            return re.sub(rf'(name = "{name}"\nversion = )"[^"]+"', r'\1"999.0.0"', lock, count=1)

        self.assertTrue(ci.outpost_fs_changed(self.members, ["Cargo.lock"], (lock, bumped("rustix"))))
        self.assertFalse(ci.outpost_fs_changed(self.members, ["Cargo.lock"], (lock, bumped("tantivy"))))
        # 中身を読めなければ、判断できないので回す。
        self.assertTrue(ci.outpost_fs_changed(self.members, ["Cargo.lock"], None))
        self.assertTrue(ci.outpost_fs_changed(self.members, ["Cargo.lock"], (lock, "壊れた [")))

    def test_full_runs_still_look_at_the_diff(self):
        cases = [
            (["--full"], ["crates/storage/src/lib.rs"], False),  # main の push
            (["--full"], ["crates/outpost-fs/src/lib.rs"], True),
            (["--full-if-changed"], ["crates/storage/src/lib.rs"], False),  # マージキュー
            (["--full-if-changed"], ["crates/outpost-fs/src/lib.rs"], True),
            # base を取れない（マージキュー・多くのコミットをまとめた main の push）。
            (["--full", "--deps", "--unknown-base"], ["crates/storage/src/lib.rs"], True),
            (["--full", "--unknown-base"], ["crates/storage/src/lib.rs"], True),
        ]
        for flags, files, want in cases:
            with self.subTest(flags=flags, files=files), tempfile.TemporaryDirectory() as tmp:
                out = Path(tmp) / "out"
                with mock.patch.object(ci, "changed_files", return_value=files), \
                        mock.patch("sys.stdout"), mock.patch("sys.stderr"):
                    ci.main(["select", *flags, "--root", str(REPO), "--github-output", str(out), "--summary", ""])
                text = out.read_text(encoding="utf-8")
                self.assertIn("full=true", text)
                self.assertIn(f"outpost_fs={str(want).lower()}", text)

    def test_unreadable_diff_turns_it_on(self):
        args = mock.Mock(unknown_base=False, base="x", head="HEAD")
        with mock.patch.object(ci, "changed_files", side_effect=subprocess.CalledProcessError(128, "git")):
            self.assertTrue(ci.select_outpost_fs(args, self.members))

    def test_ci_yml_wires_the_job(self):
        text = (REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        jobs = dict(re.findall(r"(?ms)^  ([a-z0-9-]+):\n(.*?)(?=^  [a-z0-9-]+:\n|\Z)", text))
        self.assertIn("outpost_fs: ${{ steps.select.outputs.outpost_fs }}", jobs["changes"])
        # main の push の全量も、push 前の先端からの差分を渡す。
        self.assertIn('select --full --base "$base" --head HEAD', jobs["changes"])
        # base を取れないときは、最後の 1 コミットの差分で「関係ない」と決めずに回す。
        self.assertEqual(jobs["changes"].count("select --full --unknown-base"), 1)
        self.assertIn("select --full --deps --unknown-base", jobs["changes"])
        self.assertIn("if: needs.changes.outputs.outpost_fs == 'true'", jobs["outpost-fs"])
        for name in ["ci-ok", "selection-gap"]:
            with self.subTest(job=name):
                self.assertIn("outpost-fs", re.search(r"needs: \[([^\]]*)\]", jobs[name]).group(1))
        self.assertIn("outpost-fs", ci.JOB_FLAGS)


class RealWorkspaceTest(unittest.TestCase):
    """実際の workspace で、常に回す脅威テストが実在すること（改名で黙って外れないように）。"""

    def test_always_run_targets_exist(self):
        members = ci.workspace_packages(REPO)
        for pkg, test in ci.ALWAYS_RUN:
            with self.subTest(pkg=pkg, test=test):
                self.assertIn(pkg, members)
                self.assertTrue((REPO / members[pkg]["dir"] / "tests" / f"{test}.rs").exists())

    def test_always_run_and_exemptions_are_consistent(self):
        self.assertEqual(ci.always_run_errors(REPO, ci.workspace_packages(REPO)), [])

    def test_e2e_args_select_only_the_mapped_specs(self):
        members = ci.workspace_packages(REPO)
        tracked = subprocess.run(["git", "ls-files"], cwd=REPO, capture_output=True, text=True, check=True).stdout
        scenarios = ci.ci_scenarios.Scenarios.from_repo(REPO, [f for f in tracked.splitlines() if f])
        sel = ci.select(members, ["web/src/app/(auth)/workflows/page.tsx"], scenarios=scenarios)
        self.assertFalse(sel["e2e_all"])
        args = sel["e2e_args"].split()
        self.assertIn(r"e2e/workflows-editor\.spec\.ts$", args)
        self.assertIn(r"e2e/auth\.spec\.ts$", args)
        self.assertNotIn(r"e2e/data-grid\.spec\.ts$", args)
        # API ルートは使う spec を import から辿れないので全部回す（shiki-api が [all]）。
        self.assertTrue(ci.select(members, ["crates/api/src/routes/data.rs"], scenarios=scenarios)["e2e_all"])

    def test_nested_members_are_read_from_the_root_manifest(self):
        self.assertIn("shiki-tabular-protocol", ci.workspace_packages(REPO))

    def test_authz_change_reaches_most_of_the_workspace(self):
        members = ci.workspace_packages(REPO)
        sel = ci.select(members, ["crates/authz/src/lib.rs"])
        self.assertIn("shiki-api", sel["packages"])
        self.assertIn("shiki-data", sel["packages"])


class DiffCoverageTest(unittest.TestCase):
    DIFF = textwrap.dedent(
        """\
        diff --git a/crates/a/src/lib.rs b/crates/a/src/lib.rs
        --- a/crates/a/src/lib.rs
        +++ b/crates/a/src/lib.rs
        @@ -10,0 +11,3 @@ fn x() {
        +a
        +b
        +c
        @@ -20 +23 @@
        +d
        diff --git a/crates/b/src/main.rs b/crates/b/src/main.rs
        deleted file mode 100644
        --- a/crates/b/src/main.rs
        +++ /dev/null
        @@ -1,2 +0,0 @@
        -x
        """
    )

    def test_parse_changed_lines(self):
        self.assertEqual(ci.parse_changed_lines(self.DIFF), {"crates/a/src/lib.rs": {11, 12, 13, 23}})

    def test_path_with_space_has_trailing_tab_removed(self):
        diff = "+++ b/crates/a/src/my file.rs\t\n@@ -0,0 +1 @@\n+x\n"
        self.assertEqual(ci.parse_changed_lines(diff), {"crates/a/src/my file.rs": {1}})

    def test_unmatched_sources_detects_path_mismatch(self):
        members = {"shiki-a": {"dir": "crates/a", "deps": set()}, "shiki-b": {"dir": "crates/b", "deps": set()}}
        lines = {"crates/a/src/lib.rs": {1}, "crates/a/tests/it.rs": {1}}
        # lcov のパスが別の root のまま（正規化に失敗）: 変更行が 1 行も数えられず 100% に倒れるのを検出する。
        lcov = ci.parse_lcov("SF:/elsewhere/crates/a/src/lib.rs\nDA:1,0\nend_of_record\n", "/repo")
        self.assertEqual(ci.unmatched_sources(lines, lcov, None, members), ["crates/a/src/lib.rs"])
        ok = ci.parse_lcov("SF:/repo/crates/a/src/lib.rs\nDA:1,0\nend_of_record\n", "/repo")
        self.assertEqual(ci.unmatched_sources(lines, ok, None, members), [])
        # 除外パターンに当たるファイルだけの変更・src 以外だけの変更は対象外。
        self.assertEqual(ci.unmatched_sources({"crates/a/src/main.rs": {1}}, {}, r"src/main\.rs", members), [])
        self.assertEqual(ci.unmatched_sources({"crates/a/tests/it.rs": {1}}, {}, None, members), [])
        # 計測されていないクレート（選択漏れ）のファイルは検出する。
        self.assertEqual(ci.unmatched_sources({"crates/b/src/lib.rs": {1}}, ok, None, members), ["crates/b/src/lib.rs"])

    def test_file_without_executable_lines_is_not_a_mismatch(self):
        # 文字列定数だけのファイルは計測しても lcov に現れない。同じクレートの他のファイルがあれば正常。
        members = {"shiki-a": {"dir": "crates/a", "deps": set()}}
        lcov = ci.parse_lcov("SF:/repo/crates/a/src/lib.rs\nDA:1,1\nend_of_record\n", "/repo")
        self.assertEqual(ci.unmatched_sources({"crates/a/src/prompts.rs": {3, 4}}, lcov, None, members), [])

    def test_md_code_escapes_table_breakers(self):
        self.assertEqual(ci.md_code("a|b`c.rs"), "`a\\|b'c.rs`")

    def test_diff_coverage_counts_only_executable_lines(self):
        lcov = ci.parse_lcov(
            "SF:/repo/crates/a/src/lib.rs\nDA:11,1\nDA:12,0\nDA:23,4\nend_of_record\n"
            "SF:/repo/crates/c/src/bin/x.rs\nDA:1,0\nend_of_record\n",
            "/repo",
        )
        lines = {"crates/a/src/lib.rs": {11, 12, 13, 23}, "crates/c/src/bin/x.rs": {1}}
        r = ci.diff_coverage(lines, lcov, r"src/bin/")
        self.assertEqual((r["total"], r["covered"]), (3, 2))
        self.assertAlmostEqual(r["percent"], 200 / 3)
        self.assertEqual(r["files"][0]["missed"], [12])

    def test_no_executable_change_passes(self):
        r = ci.diff_coverage({"crates/a/src/lib.rs": {1}}, {}, None)
        self.assertEqual(r["percent"], 100.0)

    def test_format_ranges(self):
        self.assertEqual(ci.format_ranges([1, 2, 3, 7, 9, 10]), "1-3, 7, 9-10")


if __name__ == "__main__":
    unittest.main()
