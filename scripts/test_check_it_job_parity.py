"""scripts/check-it-job-parity.py の検査（quality ジョブの `python3 -m unittest discover -s scripts -p 'test_*.py'`）。

実際の ci.yml を読み、接続先やサービスを片方のジョブだけから消す・足すと違いとして出ることを確かめる。
"""

import copy
import importlib.util
import unittest
from pathlib import Path

import yaml

_spec = importlib.util.spec_from_file_location("it_job_parity", Path(__file__).with_name("check-it-job-parity.py"))
parity = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(parity)

CI = yaml.safe_load((Path(__file__).resolve().parent.parent / ".github/workflows/ci.yml").read_text(encoding="utf-8"))


def it_env(workflow: dict, job: str) -> dict:
    return next(s["env"] for s in workflow["jobs"][job]["steps"] if "SHIKI_REQUIRE_IT" in s.get("env", {}))


class ParityTest(unittest.TestCase):
    def setUp(self):
        self.ci = copy.deepcopy(CI)

    def test_current_workflow_is_in_sync(self):
        self.assertEqual(parity.compare(self.ci), [])

    def test_removing_any_endpoint_from_one_job_is_reported(self):
        names = parity.read_job(CI, "coverage")[0].keys() - {"SHIKI_REQUIRE_IT"}
        self.assertIn("KEYCLOAK_TEST_URL", names)
        for job, other in (parity.JOBS, parity.JOBS[::-1]):
            for name in names:
                with self.subTest(job=job, name=name):
                    ci = copy.deepcopy(CI)
                    del it_env(ci, job)[name]
                    self.assertEqual(parity.compare(ci), [f"環境変数 {name} が {other} にあって {job} に無い"])

    def test_unknown_variable_in_one_job_is_reported(self):
        it_env(self.ci, "coverage")["NEW_BACKEND"] = "http://localhost:1"
        self.assertEqual(parity.compare(self.ci), ["環境変数 NEW_BACKEND が coverage にあって mutants に無い"])

    def test_different_value_is_reported(self):
        it_env(self.ci, "mutants")["REDIS_TEST_URL"] = "redis://localhost:1"
        self.assertEqual(len(parity.compare(self.ci)), 1)

    def edit_runs(self, job: str, old: str, new: str) -> None:
        steps = [s for s in self.ci["jobs"][job]["steps"] if old in s.get("run", "")]
        self.assertTrue(steps, f"{job} に {old!r} が無い")
        for step in steps:
            step["run"] = step["run"].replace(old, new)

    def test_service_started_in_one_job_only_is_reported(self):
        self.edit_runs("mutants", "qdrant keycloak", "qdrant")
        self.assertEqual(parity.compare(self.ci), ["compose のサービス keycloak が coverage にあって mutants に無い"])

    def test_service_not_waited_for_is_an_error(self):
        self.edit_runs("mutants", "qdrant keycloak;", "qdrant;")
        with self.assertRaisesRegex(ValueError, "keycloak"):
            parity.compare(self.ci)

    def test_line_continuation_and_options_are_understood(self):
        for job in parity.JOBS:
            self.edit_runs(job, "up -d postgres rustfs", "up -d --quiet-pull postgres \\\n  rustfs")
        self.assertEqual(parity.compare(self.ci), [])
        self.edit_runs("mutants", "qdrant keycloak", "qdrant")
        self.assertEqual(parity.compare(self.ci), ["compose のサービス keycloak が coverage にあって mutants に無い"])

    def test_unreadable_job_is_an_error(self):
        del it_env(self.ci, "mutants")["SHIKI_REQUIRE_IT"]
        with self.assertRaises(ValueError):
            parity.compare(self.ci)

    def test_mutants_does_not_block_the_pr(self):
        self.assertNotIn("mutants", CI["jobs"]["ci-ok"]["needs"])


if __name__ == "__main__":
    unittest.main()
