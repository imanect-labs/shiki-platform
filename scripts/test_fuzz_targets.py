"""scripts/fuzz_targets.py と、fuzz ジョブの選択（scripts/ci-select.py の fuzz_crates）の検査。"""

import contextlib
import gzip
import importlib.util
import io
import os
import re
import shutil
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import fuzz_targets as ft  # noqa: E402

_spec = importlib.util.spec_from_file_location("ci_select", Path(__file__).with_name("ci-select.py"))
ci = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(ci)

REPO = ft.REPO
ROW = "| fuzz_a | crates/a | 説明 | 10 | 2 | 100 |"


def table(*rows: str) -> str:
    return "\n".join([ft.BEGIN, "| 見出し |", "|---|", *rows, ft.END])


class TableTest(unittest.TestCase):
    def test_reads_rows(self):
        self.assertEqual(ft.parse(table(ROW)), [ft.Target("fuzz_a", "crates/a", 10, 2, 100)])

    def test_broken_tables_are_rejected(self):
        for text in ["", table(), table(ROW, ROW), table(ROW + " 余分 |"), table(ROW.replace("crates/a", "crates/../a")),
                     table(ROW.replace("fuzz_a", "-runs")), table(ROW.replace("| 2 |", "| 0 |"))]:
            with self.subTest(text=text), self.assertRaises(ValueError):
                ft.parse(text)

    def test_repository_table_matches_crates_and_seeds(self):
        self.assertEqual(ft.errors(REPO, ft.load()), [])

    def test_mismatches_are_reported(self):
        with tempfile.TemporaryDirectory() as tmp:
            fuzz = Path(tmp) / "crates/a/fuzz"
            fuzz.mkdir(parents=True)
            (fuzz / "Cargo.toml").write_text('[[bin]]\nname = "fuzz_b"\n')
            found = "\n".join(ft.errors(Path(tmp), ft.parse(table(ROW))))
            for part in ["一覧に無い: crates/a の fuzz_b", "[[bin]] が無い: crates/a の fuzz_a", "見本が無い"]:
                self.assertIn(part, found)
            seeds = fuzz / "seeds/fuzz_a"
            seeds.mkdir(parents=True)
            (seeds / "big").write_bytes(b"x" * (ft.SEED_TOTAL_BYTES + 1))
            found = "\n".join(ft.errors(Path(tmp), ft.parse(table(ROW))))
            self.assertIn("超えている", found)
            self.assertIn("探索に使える見本（10 バイト以下）が無い", found)
            (seeds / "big").unlink()
            (seeds / "bomb.gz").write_bytes(gzip.compress(b"\0" * (ft.SEED_UNPACKED_BYTES + 1)))
            self.assertIn("大きすぎる", "\n".join(ft.errors(Path(tmp), ft.parse(table(ROW)))))
            with self.assertRaises(ValueError):
                ft.unpack_seeds(seeds, seeds)

    def test_limit_seeds_have_exactly_the_product_limit(self):
        def constant(path: str, name: str) -> int:
            source = (REPO / path).read_text(encoding="utf-8")
            factors = re.search(rf"{name}: (?:usize = )?([0-9A-Z* ]+)[;,]", source).group(1)
            value = 1
            for factor in factors.split("*"):
                value *= {"MIB": 1024 * 1024}.get(factor.strip()) or int(factor)
            return value

        def seed(path: str) -> bytes:
            return gzip.decompress((REPO / "crates" / path).read_bytes())

        self.assertEqual(len(seed("jtd/fuzz/seeds/fuzz_open/input-limit.jtd.gz")),
                         constant("crates/jtd/src/limits.rs", "max_input_bytes"))
        self.assertEqual(len(seed("script-runtime/fuzz/seeds/fuzz_compile/source-limit.ts.gz")),
                         constant("crates/script-runtime/src/compile.rs", "MAX_SOURCE_BYTES"))
        self.assertEqual(len(seed("script-runtime/fuzz/seeds/fuzz_frames/args-limit.gz").split(b"\n", 1)[1]),
                         constant("crates/script-runtime/src/frames.rs", "MAX_ARGS_BYTES"))


class RunTest(unittest.TestCase):
    """cargo を起動せずに、渡す引数と、落ちたときの扱いを確かめる。"""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.root = Path(self._tmp.name)
        (self.root / "Cargo.lock").write_text("root lock")
        self.targets = ft.parse(table(ROW, ROW.replace("fuzz_a", "fuzz_b")))
        for t in self.targets:
            ft.seed_dir(self.root, t).mkdir(parents=True)
            (ft.seed_dir(self.root, t) / "s.bin.gz").write_bytes(gzip.compress(b"seed"))
        self.calls = []

    def run_with(self, fails, action):
        def fake(root, crate, *args):
            self.calls.append(args)
            for a in args:
                if a.endswith("s.bin"):
                    self.assertEqual(Path(a).read_bytes(), b"seed")
            return not fails(args)
        with mock.patch.object(ft, "cargo_fuzz", fake):
            return action()

    def test_smoke_builds_once_and_never_searches(self):
        self.assertEqual(self.run_with(lambda a: False, lambda: ft.smoke(self.root, self.targets)), [])
        self.assertEqual([c[0] for c in self.calls], ["build", "run", "run"])
        for call in self.calls[1:]:
            self.assertTrue(any(a.endswith("s.bin") for a in call))
            self.assertIn("-timeout=12", call)
            # ディレクトリを渡すか時間を渡すと探索になる。
            self.assertFalse([a for a in call if a.startswith("-max_total_time") or Path(a).is_dir()])
        self.assertEqual((self.root / "crates/a/fuzz/Cargo.lock").read_text(), "root lock")

    def test_seeds_with_the_same_unpacked_name_are_kept_apart(self):
        source, dest = self.root / "same", self.root / "out"
        source.mkdir()
        dest.mkdir()
        (source / "a").write_bytes(b"plain")
        (source / "a.gz").write_bytes(gzip.compress(b"packed"))
        self.assertEqual([p.read_bytes() for p in ft.unpack_seeds(source, dest)], [b"plain", b"packed"])

    def test_smoke_does_not_start_without_seed_files(self):
        # ファイルを渡さない `cargo fuzz run` は探索になる。見本がサブディレクトリにしか無いとき・ディレクトリごと無いとき。
        empty = ft.seed_dir(self.root, self.targets[0])
        (empty / "archive").mkdir()
        (empty / "s.bin.gz").rename(empty / "archive/s.bin.gz")
        for _ in range(2):
            self.calls.clear()
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                self.assertEqual(self.run_with(lambda a: False, lambda: ft.smoke(self.root, self.targets)), ["fuzz_a"])
            self.assertEqual([c[0:3:2] for c in self.calls if c[0] == "run"], [("run", "fuzz_b")])
            self.assertIn("crates/a/fuzz/seeds/fuzz_a", out.getvalue())
            shutil.rmtree(empty, ignore_errors=True)

    def test_failures_are_named_and_do_not_stop_the_rest(self):
        self.assertEqual(self.run_with(lambda a: a[0] == "build", lambda: ft.smoke(self.root, self.targets)),
                         ["fuzz_a", "fuzz_b"])
        for action in (lambda: ft.smoke(self.root, self.targets), lambda: ft.search(self.root, self.targets, 5)):
            self.calls.clear()
            self.assertEqual(self.run_with(lambda a: "fuzz_a" in a, action), ["fuzz_a"])
            self.assertTrue(any("fuzz_b" in c for c in self.calls))

    def test_search_passes_every_limit(self):
        self.run_with(lambda a: False, lambda: ft.search(self.root, self.targets[:1], 5))
        for arg in ["-timeout=2", "-rss_limit_mb=100", "-max_len=10", "-max_total_time=5"]:
            self.assertIn(arg, self.calls[0])

    def test_search_skips_seeds_longer_than_the_limit(self):
        (ft.seed_dir(self.root, self.targets[0]) / "long").write_bytes(b"x" * 11)
        given = []

        def fake(root, crate, *args):
            given.extend(p.read_bytes() for p in Path(args[3]).iterdir())
            return True
        with mock.patch.object(ft, "cargo_fuzz", fake):
            ft.search(self.root, self.targets[:1], 5)
        self.assertEqual(given, [b"seed"])

    def test_command_line(self):
        def call(*argv):
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                return ft.main(list(argv))
        with mock.patch.object(ft, "search", return_value=["fuzz_open"]) as search:
            self.assertEqual(call("run", "fuzz_open", "--seconds", "3"), 1)
            self.assertEqual([t.name for t in search.call_args.args[1]], ["fuzz_open"])
            self.assertEqual(search.call_args.args[2], 3)
        with mock.patch.object(ft, "smoke", return_value=[]) as smoke:
            self.assertEqual(call("smoke", "--crate", "crates/script-runtime"), 0)
            self.assertEqual({t.crate for t in smoke.call_args.args[1]}, {"crates/script-runtime"})
        for bad in (["run", "nope"], ["run", "--seconds", "0"], ["run", "--seconds", "-1"], ["smoke", "--crate", "crates/nope"]):
            with self.assertRaises(SystemExit):
                call(*bad)


class SelectionTest(unittest.TestCase):
    """fuzz ジョブは、対象のビルドに入るものが変わったときだけ、そのクレートの分を回す。"""

    JTD, SCRIPT = "crates/jtd", "crates/script-runtime"

    @classmethod
    def setUpClass(cls):
        cls.members = ci.workspace_packages(REPO)
        cls.targets = ft.load()

    def pick(self, *files, **kw):
        return ci.fuzz_crates(REPO, self.members, self.targets, list(files), **kw)

    def test_related_changes(self):
        for f, want in [("crates/jtd/src/lib.rs", [self.JTD]), ("crates/jtd/fuzz/Cargo.toml", [self.JTD]),
                        ("vendor/openjtd/rjtd/crates/rjtd-core/src/lha.rs", [self.JTD]),
                        ("crates/script-runtime/src/frames.rs", [self.SCRIPT]),
                        *((f, [self.SCRIPT, self.JTD]) for f in ci.FUZZ_SHARED)]:
            with self.subTest(f=f):
                self.assertEqual(self.pick(f), want)

    def test_root_spelling_does_not_matter(self):
        for root in [REPO, REPO / "crates/..", Path(os.path.relpath(REPO)), Path(os.path.relpath(REPO)) / "crates/.."]:
            for f, want in [("vendor/openjtd/rjtd/Cargo.toml", [self.JTD]), ("crates/yui/src/lib.rs", [])]:
                with self.subTest(root=root, f=f):
                    self.assertEqual(ci.fuzz_crates(root, ci.workspace_packages(root), self.targets, [f]), want)

    def test_unrelated_changes(self):
        self.assertEqual(self.pick("crates/chat/src/lib.rs", "vendor/secure-exec/Cargo.toml", "web/package.json",
                                   ".github/workflows/ci.yml", "scripts/ci-select.py", "docs/workflow/script.md"), [])

    def test_root_lock_and_manifest(self):
        def lock(version):
            return (f'[[package]]\nname = "cfb"\nversion = "{version}"\n'
                    '[[package]]\nname = "shiki-jtd"\nversion = "0.0.0"\ndependencies = ["cfb"]\n')
        self.assertEqual(self.pick("Cargo.lock", lock=(lock("1.0.0"), lock("1.0.1"))), [self.JTD])
        self.assertEqual(self.pick("Cargo.lock", lock=(lock("1.0.0"), lock("1.0.0"))), [])

        def manifest(deps, edition="2021"):
            return f'[workspace.package]\nedition = "{edition}"\n[workspace.dependencies]\n{deps}'
        before = manifest('tonic = "1"\nsqlx = "1"')
        for after, want in [(manifest('tonic = "2"\nsqlx = "1"'), [self.SCRIPT]),
                            (manifest('tonic = "1"\nsqlx = "2"'), []),
                            (manifest('tonic = "1"\nsqlx = "1"', "2024"), [self.SCRIPT, self.JTD])]:
            with self.subTest(after=after):
                self.assertEqual(self.pick("Cargo.toml", manifest=(before, after)), want)
        # 読めないときは回す。
        self.assertEqual(self.pick("Cargo.lock"), [self.SCRIPT, self.JTD])
        self.assertEqual(self.pick("Cargo.toml"), [self.SCRIPT, self.JTD])

    def test_harness_dependencies_in_root_lock(self):
        # libfuzzer-sys はルートの lock に無いので、その依存の変更を取りこぼさない。
        def lock(**versions):
            return "".join(f'[[package]]\nname = "{n}"\nversion = "{v}"\n' + (f'dependencies = ["{d}"]\n' if d else "")
                           for n, (v, d) in versions.items())
        base = {"arbitrary": ("1.0.0", ""), "cc": ("1.0.0", "shlex"), "shlex": ("1.0.0", ""), "other": ("1.0.0", "")}
        for name, want in [("arbitrary", [self.SCRIPT, self.JTD]), ("shlex", [self.SCRIPT, self.JTD]), ("other", [])]:
            with self.subTest(name=name):
                after = {**base, name: ("1.0.1", base[name][1])}
                self.assertEqual(self.pick("Cargo.lock", lock=(lock(**base), lock(**after))), want)
        for crate in (self.SCRIPT, self.JTD):
            manifest = tomllib.loads((REPO / crate / "fuzz/Cargo.toml").read_text(encoding="utf-8"))
            self.assertRegex(manifest["dependencies"]["libfuzzer-sys"], r"^=", "版を固定しないと LIBFUZZER_DEPS がずれる")

    def test_every_kind_of_harness_dependency(self):
        # 改名・build・target ごとの依存と、クレートの外へのパス依存。
        lock = tuple(f'[[package]]\nname = "csv"\nversion = "{v}"\n' for v in ("1.0.0", "1.0.1"))
        real = ci.tomllib.loads
        extra = {}
        def loads(text):
            data = real(text)
            if 'name = "shiki-jtd-fuzz"' in text:
                for table, deps in extra.items():
                    data[table] = {**data.get(table, {}), **deps}
            return data
        with mock.patch.object(ci.tomllib, "loads", loads):
            self.assertEqual(self.pick("Cargo.lock", lock=lock), [])
            for extra in [{"dependencies": {"csv": "1"}}, {"dependencies": {"table": {"package": "csv", "version": "1"}}},
                          {"build-dependencies": {"csv": "1"}}, {"target": {"cfg(unix)": {"dependencies": {"csv": "1"}}}}]:
                with self.subTest(extra=extra):
                    self.assertEqual(self.pick("Cargo.lock", lock=lock), [self.JTD])
            for path, changed in [("../../yui", "crates/yui/src/lib.rs"), ("../../tabular/runner", "crates/tabular/runner/src/main.rs"),
                                  ("../../../vendor/secure-exec/crates/x", "vendor/secure-exec/Cargo.toml")]:
                extra = {"dependencies": {"outside": {"path": path}}}
                with self.subTest(path=path):
                    self.assertEqual(self.pick(changed), [self.JTD])
                    extra = {}
                    self.assertEqual(self.pick(changed), [])

    def test_cargo_config_and_inherited_lints(self):
        for f in [".cargo/config.toml", "crates/.cargo/config.toml"]:
            self.assertEqual(self.pick(f), [self.SCRIPT, self.JTD])
        before, after = "[workspace.lints.rust]\n", '[workspace.lints.rust]\nunused = "deny"\n'
        self.assertEqual(self.pick("Cargo.toml", manifest=(before, after)), [self.SCRIPT, self.JTD])

    def test_merge_queue_is_full_only_with_other_changes(self):
        seed = "crates/jtd/fuzz/seeds/fuzz_open/embedded.jtd"
        for files in [[seed], [seed, "docs/workflow/script.md"], [*ci.FUZZ_SHARED, ci.FUZZ_TEST]]:
            with self.subTest(files=files):
                full, rest = ci.full_if_changed(files)
                sel = ci.select(self.members, rest, full_run=full)
                self.assertFalse(sel["full"] or sel["rust"] or sel["web"] or sel["python"] or sel["compose"])
        for other in ["crates/jtd/src/lib.rs", "web/package.json", "ci/scenarios.toml"]:
            with self.subTest(other=other):
                self.assertEqual(ci.full_if_changed([seed, other]), (True, []))

    def test_fuzz_only_changes_do_not_run_the_other_jobs(self):
        for f in ["crates/jtd/fuzz/Cargo.toml", "crates/jtd/fuzz/seeds/fuzz_open/embedded.jtd", *ci.FUZZ_SHARED, ci.FUZZ_TEST]:
            with self.subTest(f=f):
                sel = ci.select(self.members, [f])
                self.assertFalse(sel["full"] or sel["rust"] or sel["web"] or sel["python"] or sel["compose"])
                self.assertFalse(ci.deps_changed([f]))

    def test_unlisted_fuzz_directories_are_not_exempt(self):
        for f in ["crates/chat/fuzz/Cargo.toml", "crates/chat/fuzz/src/lib.rs"]:
            with self.subTest(f=f):
                self.assertTrue(ci.select(self.members, [f])["rust"])
                self.assertEqual(ci.full_if_changed([f]), (True, []))
        self.assertTrue(ci.deps_changed(["crates/chat/fuzz/Cargo.toml"]))

    def test_workflow_wiring(self):
        text = (REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        jobs = dict(re.findall(r"(?ms)^  ([a-z0-9-]+):\n(.*?)(?=^  [a-z0-9-]+:\n|\Z)", text))
        self.assertIn("fuzz: ${{ steps.select.outputs.fuzz }}", jobs["changes"])
        self.assertIn("if: needs.changes.outputs.fuzz != '[]'", jobs["fuzz"])
        self.assertIn("fuzz", re.split(r"[,\s]+", re.search(r"needs: \[([^\]]*)\]", jobs["ci-ok"]).group(1)))
        self.assertIn("fuzz", ci.JOB_FLAGS)
        # 公開のログに再現入力を出さないよう、CI からは smoke だけを呼ぶ。
        workflow = (REPO / ".github/workflows/fuzz.yml").read_text(encoding="utf-8")
        self.assertEqual(re.findall(r"fuzz_targets\.py (\w+)", workflow), ["toolchain", "smoke"])


if __name__ == "__main__":
    unittest.main()
