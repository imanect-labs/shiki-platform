"""scripts/check-it-job-parity.py の検査（quality ジョブの `python3 -m unittest discover -s scripts -p 'test_*.py'`）。

規則の検査は、ここに書いた小さな見本（FIXTURE）で行い、ci.yml の書き方に左右されないようにする。
実際の ci.yml は、いま揃っていることと、接続先を片方から消すと落ちることを確かめる。
PyYAML が無い手元の環境では飛ばす（CI では quality ジョブが用意し、検査本体も PyYAML が無ければ失敗する）。
"""

import copy
import importlib.util
import unittest
from pathlib import Path

try:
    import yaml
except ImportError as e:
    raise unittest.SkipTest("PyYAML が無い（apt-get install python3-yaml）") from e

_spec = importlib.util.spec_from_file_location("it_job_parity", Path(__file__).with_name("check-it-job-parity.py"))
parity = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(parity)

CI = yaml.safe_load((Path(__file__).resolve().parent.parent / ".github/workflows/ci.yml").read_text(encoding="utf-8"))
JOB_PAIRS = (("coverage", "mutants"), ("mutants", "coverage"))
# coverage は background で起動して wait で待つ形、mutants は失敗を無視してテストの if で確かめる形。
FIXTURE = yaml.safe_load("""
jobs:
  coverage:
    env: {IS_PR: "true", DB_TEST_URL: db}
    steps:
      - {id: up, background: true, run: bash scripts/ci-it-services.sh --fast-postgres}
      - wait: up
      - env: {SHIKI_REQUIRE_IT: "1", KEYCLOAK_TEST_URL: kc}
        run: test
      - {if: failure(), run: docker compose logs}
  mutants:
    steps:
      - {id: services, if: steps.mirror.outcome == 'success', continue-on-error: true, run: bash scripts/ci-it-services.sh}
      - if: steps.mirror.outcome == 'success' && steps.services.outcome == 'success'
        env: {SHIKI_REQUIRE_IT: "1", DB_TEST_URL: db, KEYCLOAK_TEST_URL: kc}
        run: test
""")
START, WAIT = 0, 1  # FIXTURE のステップの位置（起動はどちらのジョブも先頭）


def drop_env(workflow: dict, job: str, name: str) -> None:
    """接続先を、定義しているところ（ジョブの env・ステップの env）から消す。"""
    spec = workflow["jobs"][job]
    found = [env for env in (spec.get("env", {}), *(s.get("env", {}) for s in spec["steps"])) if name in env]
    assert found, f"{job} に {name} が無い"
    for env in found:
        del env[name]


class RulesTest(unittest.TestCase):
    def setUp(self):
        self.ci = copy.deepcopy(FIXTURE)
        self.coverage, self.mutants = (self.ci["jobs"][j]["steps"] for j in parity.JOBS)

    def assert_in_sync(self):
        self.assertEqual(parity.compare(self.ci), [])

    def assert_problem(self, text: str):
        problems = parity.compare(self.ci)
        self.assertEqual(len(problems), 1, problems)
        self.assertIn(text, problems[0])

    def assert_error(self, text: str):
        with self.assertRaisesRegex(ValueError, text):
            parity.compare(self.ci)

    def test_endpoints_in_job_env_and_step_env_are_both_compared(self):
        self.assert_in_sync()
        for job, other in JOB_PAIRS:
            for name in ("DB_TEST_URL", "KEYCLOAK_TEST_URL"):
                with self.subTest(job=job, name=name):
                    self.setUp()
                    drop_env(self.ci, job, name)
                    self.assert_problem(f"環境変数 {name} が {other} にあって {job} に無い")

    def test_unknown_variable_in_one_job_is_reported(self):
        self.coverage[2]["env"]["NEW_BACKEND"] = "http://localhost:1"
        self.assert_problem("環境変数 NEW_BACKEND が coverage にあって mutants に無い")

    def test_different_value_is_reported(self):
        self.mutants[-1]["env"]["DB_TEST_URL"] = "other"
        self.assert_problem("環境変数 DB_TEST_URL の値が違う")

    def test_start_step_must_only_call_the_shared_script(self):
        script = "bash scripts/ci-it-services.sh"
        for job, run in (
            ("coverage", script),                         # postgres の設定が変わる
            ("mutants", f"{script} --fast-postgres"),     # mutants には使わない
            ("mutants", f"export COMPOSE_FILE=docker-compose.yml\n{script}"),
            ("mutants", f"{script} || true"),
            ("coverage", f"{script} --fast-postgres\ndocker compose up -d --wait extra"),
        ):
            with self.subTest(job=job, run=run):
                self.setUp()
                self.ci["jobs"][job]["steps"][START]["run"] = run
                self.assert_error(f"{job} ジョブ: サービスの起動は .* だけに")

    def test_start_step_must_not_change_how_the_script_runs(self):
        for extra in ({"env": {"COMPOSE_FILE": "docker-compose.yml"}}, {"shell": "bash {0} || true"}, {"working-directory": "x"}):
            with self.subTest(extra=extra):
                self.setUp()
                self.mutants[START].update(extra)
                self.assert_error(f"{next(iter(extra))} は書けません")

    def test_services_must_not_be_started_elsewhere(self):
        for run in ("docker compose up -d extra", "docker compose -f x.yml up -d", "docker-compose up -d", "docker compose stop keycloak",
                    "docker \\\n  compose up -d extra", "docker  compose up -d extra", "docker compose \\\n  up -d extra",
                    "doc\\\nker compose up -d extra", "docker compose ps && docker compose up -d extra",
                    "docker restart keycloak", "/usr/bin/docker compose up -d extra"):
            with self.subTest(run=run):
                self.setUp()
                self.coverage.insert(WAIT, {"name": "追加", "run": run})
                self.assert_error("「追加」が docker を直接")
        self.setUp()
        self.coverage.insert(WAIT, {"run": "bash scripts/ci-it-services.sh --fast-postgres"})
        self.assert_error("2 個")
        self.setUp()
        del self.mutants[START]
        self.assert_error("0 個")

    def test_reading_the_state_of_services_is_allowed(self):
        for run in ("docker compose ps -a\ndocker compose logs --tail 100", "docker  compose \\\n  logs | tail", "bash scripts/ci-docker-hub-mirror.sh"):
            with self.subTest(run=run):
                self.setUp()
                self.mutants.insert(1, {"run": run})
                self.assert_in_sync()

    def test_parallel_steps_are_rejected(self):
        self.mutants.insert(1, {"parallel": [{"run": "docker compose up -d --force-recreate keycloak"}]})
        self.assert_error("mutants ジョブ: `parallel`")

    def test_every_form_of_wait_is_accepted(self):
        for wait in ({"wait": "up"}, {"wait": ["other", "up"]}, {"wait-all": None}):
            with self.subTest(wait=wait):
                self.coverage[WAIT] = wait
                self.assert_in_sync()

    def test_start_must_be_waited_for_before_the_tests(self):
        for wait in ({"run": "true"}, {"wait": "other"}, {"wait": ["other"]}, {"wait": "up", "if": "matrix.shard == 1"},
                     {"wait-all": None, "if": "matrix.shard == 1"}, {"wait": "up", "continue-on-error": True}):
            with self.subTest(wait=wait):
                self.coverage[WAIT] = wait
                self.assert_error("待たずに")
        self.coverage.append({"wait": "up"})  # テストの後で待っても遅い
        self.assert_error("待たずに")

    def test_tests_must_require_a_successful_start(self):
        ok = "steps.services.outcome == 'success'"
        mirror = "steps.mirror.outcome == 'success'"
        for condition in (None, mirror, f"({ok} || {mirror})", f"{mirror} && ({ok} || {mirror})", f"{ok} || {mirror}",
                          f"!({ok})", f"{mirror} && !({ok})", f"!({mirror} && {ok} && {mirror})",
                          "steps.services.outcome != 'success'", "steps.services.outcome == 'failure'"):
            with self.subTest(condition=condition):
                self.mutants[-1]["if"] = condition
                self.assert_error("起動に失敗しても")
        for condition in (ok, f"{ok} && {mirror}", f"{mirror} &&\n{ok}"):
            with self.subTest(condition=condition):
                self.mutants[-1]["if"] = condition
                self.assert_in_sync()

    def test_unreadable_job_is_an_error(self):
        del self.mutants[-1]["env"]["SHIKI_REQUIRE_IT"]
        self.assert_error("SHIKI_REQUIRE_IT")


class CurrentWorkflowTest(unittest.TestCase):
    def test_is_in_sync(self):
        self.assertEqual(parity.compare(CI), [])

    def test_removing_any_endpoint_from_one_job_is_reported(self):
        names = parity.read_job(CI, "coverage").keys() - {"SHIKI_REQUIRE_IT"}
        self.assertIn("KEYCLOAK_TEST_URL", names)
        for job, other in JOB_PAIRS:
            for name in names:
                with self.subTest(job=job, name=name):
                    ci = copy.deepcopy(CI)
                    drop_env(ci, job, name)
                    self.assertEqual(parity.compare(ci), [f"環境変数 {name} が {other} にあって {job} に無い"])

    def test_mutants_dumps_logs_when_the_start_fails(self):
        steps = CI["jobs"]["mutants"]["steps"]
        start = next(s for s in steps if parity.SERVICES_SCRIPT in s.get("run", ""))
        dump = next(s for s in steps if "docker compose logs" in s.get("run", ""))
        self.assertEqual(dump["if"], f"steps.{start['id']}.outcome == 'failure'")
        # docker が応答しないときも、結果を報告する時間を残す。
        self.assertLessEqual(dump["timeout-minutes"], 5)

    def test_mutants_does_not_block_the_pr(self):
        self.assertNotIn("mutants", CI["jobs"]["ci-ok"]["needs"])


if __name__ == "__main__":
    unittest.main()
