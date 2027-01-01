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
# coverage は background で起動して wait で待つ形、mutants は失敗を無視してテストの if で確かめる形。
FIXTURE = yaml.safe_load("""
jobs:
  coverage:
    env: {IS_PR: "true", DB_TEST_URL: db}
    steps:
      - id: up
        background: true
        env: {COMPOSE_FILE: "docker-compose.yml:docker-compose.ci.yml:docker-compose.ci-test.yml"}
        run: |
          docker compose up -d db keycloak
          for svc in db keycloak; do check; done
      - wait: up
      - env: {SHIKI_REQUIRE_IT: "1", KEYCLOAK_TEST_URL: kc}
        run: test
  mutants:
    steps:
      - id: services
        if: steps.mirror.outcome == 'success'
        continue-on-error: true
        env: {COMPOSE_FILE: "docker-compose.yml:docker-compose.ci.yml"}
        run: |
          docker compose up -d db keycloak
          for svc in db keycloak; do check; done
      - if: steps.services.outcome == 'success'
        env: {SHIKI_REQUIRE_IT: "1", DB_TEST_URL: db, KEYCLOAK_TEST_URL: kc}
        run: test
""")
UP, WAIT = 0, 1  # FIXTURE の coverage のステップの位置（mutants の起動も 0）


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
        for job, other in (parity.JOBS, parity.JOBS[::-1]):
            for name in ("DB_TEST_URL", "KEYCLOAK_TEST_URL"):
                with self.subTest(job=job, name=name):
                    self.setUp()
                    drop_env(self.ci, job, name)
                    self.assert_problem(f"環境変数 {name} が {other} にあって {job} に無い")

    def test_unknown_variable_in_one_job_is_reported(self):
        self.coverage[-1]["env"]["NEW_BACKEND"] = "http://localhost:1"
        self.assert_problem("環境変数 NEW_BACKEND が coverage にあって mutants に無い")

    def test_different_value_is_reported(self):
        self.mutants[-1]["env"]["DB_TEST_URL"] = "other"
        self.assert_problem("環境変数 DB_TEST_URL の値が違う")

    def test_service_started_in_one_job_only_is_reported(self):
        self.mutants[UP]["run"] = self.mutants[UP]["run"].replace(" keycloak", "")
        self.assert_problem("compose のサービス keycloak が coverage にあって mutants に無い")

    def test_line_continuations_and_options_are_understood(self):
        for form in ("up -d --quiet-pull db \\\n  keycloak", "up -d \\\n  db keycloak"):
            with self.subTest(form=form):
                self.setUp()
                for steps in (self.coverage, self.mutants):
                    steps[UP]["run"] = steps[UP]["run"].replace("up -d db keycloak", form)
                self.assert_in_sync()
                self.mutants[UP]["run"] = self.mutants[UP]["run"].replace(" keycloak", "")
                self.assert_problem("compose のサービス keycloak が")

    def test_compose_files_and_their_order_must_match(self):
        base, ci, fast = "docker-compose.yml", "docker-compose.ci.yml", "docker-compose.ci-test.yml"
        for coverage, mutants in (
            ([base, fast], [base, ci]),        # CI 用の上書きが片方に無い
            ([base, ci, fast], [base]),
            ([fast, base, ci], [base, ci]),    # 後に置いた基底が上書きを打ち消す
            ([base, fast, ci], [base, ci]),
            ([ci, base, fast], [base, ci]),
            ([base, ci, fast], [base, ci, fast]),  # mutants には重ねない
            ([base, ci], [base, ci, fast]),
        ):
            with self.subTest(coverage=coverage, mutants=mutants):
                self.coverage[UP]["env"]["COMPOSE_FILE"] = ":".join(coverage)
                self.mutants[UP]["env"]["COMPOSE_FILE"] = ":".join(mutants)
                self.assert_problem("COMPOSE_FILE が違う")
        self.coverage[UP]["env"]["COMPOSE_FILE"] = f"{base}:{fast}"
        del self.mutants[UP]["env"]  # 指定が無ければ既定の docker-compose.yml
        self.assert_in_sync()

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

    def test_health_check_must_be_in_the_start_step(self):
        for job in parity.JOBS:
            with self.subTest(job=job):
                self.setUp()
                steps = self.ci["jobs"][job]["steps"]
                up, loop = steps[UP]["run"].splitlines()
                steps[UP]["run"] = up
                steps.append({"run": loop})
                self.assert_error(f"{job} .*healthy を待つ.*db, keycloak")

    def test_service_missing_from_the_health_check_is_an_error(self):
        self.mutants[UP]["run"] = self.mutants[UP]["run"].replace("in db keycloak", "in db")
        self.assert_error("healthy を待つ.*keycloak")

    def test_tests_must_not_start_after_a_failed_start(self):
        del self.mutants[-1]["if"]
        self.assert_error("起動に失敗しても")

    def test_unreadable_job_is_an_error(self):
        del self.mutants[-1]["env"]["SHIKI_REQUIRE_IT"]
        self.assert_error("SHIKI_REQUIRE_IT")


class CurrentWorkflowTest(unittest.TestCase):
    def test_is_in_sync(self):
        self.assertEqual(parity.compare(CI), [])

    def test_removing_any_endpoint_from_one_job_is_reported(self):
        names = parity.read_job(CI, "coverage")[0].keys() - {"SHIKI_REQUIRE_IT"}
        self.assertIn("KEYCLOAK_TEST_URL", names)
        for job, other in (parity.JOBS, parity.JOBS[::-1]):
            for name in names:
                with self.subTest(job=job, name=name):
                    ci = copy.deepcopy(CI)
                    drop_env(ci, job, name)
                    self.assertEqual(parity.compare(ci), [f"環境変数 {name} が {other} にあって {job} に無い"])

    def test_mutants_dumps_logs_with_the_same_compose_files(self):
        steps = CI["jobs"]["mutants"]["steps"]
        up = next(s for s in steps if parity.COMPOSE_UP.search(parity.script(s)))
        dump = next(s for s in steps if "docker compose logs" in s.get("run", ""))
        self.assertEqual(dump["env"]["COMPOSE_FILE"], up["env"]["COMPOSE_FILE"])
        self.assertIn(f"steps.{up['id']}.outcome == 'failure'", dump["if"])

    def test_mutants_does_not_block_the_pr(self):
        self.assertNotIn("mutants", CI["jobs"]["ci-ok"]["needs"])


if __name__ == "__main__":
    unittest.main()
