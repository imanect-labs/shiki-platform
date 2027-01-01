"""scripts/deny-advisories-report.py の検査（quality ジョブの `python3 -m unittest discover -s scripts -p 'test_*.py'`）。

定期実行（deps-advisories.yml）が落ちたときの Issue に、advisory の ID・crate・版が載ることを固定する。
入力は cargo-deny 0.22 の `--format json check advisories` の出力を縮めたもの。
"""

import importlib.util
import json
import tempfile
import unittest
from pathlib import Path

_spec = importlib.util.spec_from_file_location(
    "deny_report", Path(__file__).with_name("deny-advisories-report.py"))
report = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(report)


def diag(fields: dict) -> str:
    return json.dumps({"type": "diagnostic", "fields": fields})


VULN = diag({
    "severity": "error", "code": "vulnerability", "message": "security vulnerability detected",
    "advisory": {"id": "RUSTSEC-2026-0628", "package": "calamine", "title": "calamine: crafted files cause panics",
                 "url": "https://example.invalid/issue"},
    "graphs": [{"Krate": {"name": "calamine", "version": "0.38.0"}, "parents": []}],
    "labels": [{"span": "calamine 0.38.0 registry+https://github.com/rust-lang/crates.io-index"}],
    "notes": ["ID: RUSTSEC-2026-0628", "Advisory: https://rustsec.org/advisories/RUSTSEC-2026-0628",
              "x" * 400, "Solution: Upgrade to >=0.38.1 (try `cargo update -p calamine`)"],
})
YANKED = diag({
    "severity": "error", "code": "yanked", "message": "detected yanked crate (try `cargo update -p pin-project-lite`)",
    "labels": [{"span": "pin-project-lite 0.2.17 registry+https://github.com/rust-lang/crates.io-index"}],
    "notes": [],
})
IGNORED_WARNING = diag({
    "severity": "warning", "code": "advisory-not-detected", "message": "advisory was not encountered",
    "labels": [{"span": "RUSTSEC-2024-0449"}],
})
SUMMARY = json.dumps({"type": "summary", "fields": {"advisories": {"errors": 2}}})


def write(directory: Path, name: str, manifest: str, code: int, lines: list[str]) -> None:
    (directory / f"{name}.jsonl").write_text("\n".join(lines) + "\n")
    (directory / f"{name}.manifest").write_text(manifest + "\n")
    (directory / f"{name}.code").write_text(f"{code}\n")


class ReportTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self._tmp.name)
        self.addCleanup(self._tmp.cleanup)

    def test_failed_advisories_are_listed_with_id_crate_and_version(self):
        write(self.dir, "workspace", "Cargo.toml", 1, [IGNORED_WARNING, YANKED, SUMMARY])
        write(self.dir, "tabular-runner", "crates/tabular/runner/Cargo.toml", 1, [VULN, SUMMARY])
        write(self.dir, "guest", "crates/script-runtime/guest/Cargo.toml", 0, [IGNORED_WARNING, SUMMARY])
        body = report.render_markdown(report.load(self.dir), run_url="https://example.invalid/run/1", sha="abc")
        self.assertIn("https://example.invalid/run/1", body)
        self.assertIn("`crates/tabular/runner/Cargo.lock`, `Cargo.lock`", body)  # 落ちた lock だけ
        self.assertNotIn("guest/Cargo.lock`", body.split("## 直し方")[0])
        self.assertIn("[RUSTSEC-2026-0628](https://rustsec.org/advisories/RUSTSEC-2026-0628)", body)
        self.assertIn("| calamine 0.38.0 |", body)
        self.assertIn("Solution: Upgrade to >=0.38.1", body)
        self.assertNotIn("x" * 400, body)  # advisory の長い説明は載せない（リンク先で読む）
        self.assertIn("| yanked | - | pin-project-lite 0.2.17 |", body)
        self.assertNotIn("advisory-not-detected", body)  # warning は載せない

    def test_fix_steps_name_the_job_that_checks_the_failed_lock(self):
        write(self.dir, "workspace", "Cargo.toml", 0, [SUMMARY])
        write(self.dir, "desktop", "desktop/Cargo.toml", 1, [VULN, SUMMARY])
        steps = report.render_markdown(report.load(self.dir)).split("## 直し方")[1]
        self.assertIn("Cargo.lock は 2 つある", steps)
        self.assertIn("`desktop/Cargo.lock`: `Desktop / fmt / cargo-deny`", steps)
        self.assertNotIn("cargo-deny (advisories・依存を変えた PR)", steps)  # desktop だけの変更では回らない
        write(self.dir, "workspace", "Cargo.toml", 1, [YANKED, SUMMARY])
        steps = report.render_markdown(report.load(self.dir)).split("## 直し方")[1]
        self.assertIn("cargo-deny (advisories・依存を変えた PR)", steps)
        self.assertIn("Desktop / fmt / cargo-deny", steps)

    def test_failure_without_diagnostics_shows_raw_output(self):
        # advisory DB を取れない等。診断が無くても、落ちたこととその理由が Issue に載る。
        write(self.dir, "workspace", "Cargo.toml", 2, ["error: failed to fetch advisory database", "caused by: timeout"])
        body = report.render_markdown(report.load(self.dir))
        self.assertIn("`Cargo.lock` の出力の末尾（advisory の診断なし・exit 2）", body)
        self.assertIn("caused by: timeout", body)

    def test_text_lists_each_lock(self):
        write(self.dir, "workspace", "Cargo.toml", 1, [YANKED])
        write(self.dir, "guest", "crates/script-runtime/guest/Cargo.toml", 0, [])
        text = report.render_text(report.load(self.dir))
        self.assertIn("crates/script-runtime/guest/Cargo.lock: OK・error 0 件", text)
        self.assertIn("Cargo.lock: FAILED（exit 1）・error 1 件", text)
        self.assertIn("[yanked] - pin-project-lite 0.2.17", text)
        self.assertEqual(len(report.load(self.dir, only="guest")), 1)

    def test_table_cells_escape_pipes(self):
        fields = json.loads(VULN)["fields"]
        fields["advisory"]["title"] = "a | b\nc"
        write(self.dir, "workspace", "Cargo.toml", 1, [diag(fields)])
        self.assertIn("a \\| b c", report.render_markdown(report.load(self.dir)))

    def test_body_fits_github_limit(self):
        # 診断が多くても、Issue の本文の上限（65536 文字）を超えない。
        fields = json.loads(VULN)["fields"]
        fields["notes"] = [f"Solution: {'y' * 250} {i}" for i in range(500)]
        write(self.dir, "workspace", "Cargo.toml", 1, [diag(fields)] * 300)
        write(self.dir, "guest", "crates/script-runtime/guest/Cargo.toml", 2, ["z" * 290] * 500)
        body = report.render_markdown(report.load(self.dir), run_url="https://example.invalid/run/1")
        self.assertLessEqual(len(body), report.BODY_LIMIT)
        self.assertIn("https://example.invalid/run/1", body)
        self.assertIn("途中で切った", body)

    def test_cli_writes_body(self):
        write(self.dir, "workspace", "Cargo.toml", 1, [YANKED])
        out = self.dir / "body.md"
        self.assertEqual(report.main(["--dir", str(self.dir), "--output", str(out)]), 0)
        self.assertIn("pin-project-lite 0.2.17", out.read_text())
        self.assertEqual(report.main(["--dir", str(self.dir / "none")]), 1)


if __name__ == "__main__":
    unittest.main()
