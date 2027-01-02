"""scripts/ci-it-services.sh の検査（quality ジョブの `python3 -m unittest discover -s scripts -p 'test_*.py'`）。

docker と sleep を偽物に差し替え、写しの上で動かす（実際の compose は coverage・mutants ジョブが動かす）。
"""

import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("ci-it-services.sh")
# 呼ばれ方を記録し、ps には UNHEALTHY のサービス以外 healthy と答える。
DOCKER = r"""#!/usr/bin/env bash
echo "COMPOSE_FILE=${COMPOSE_FILE-未設定} $*" >> "$CALLS"
if [ "$2" = ps ]; then [ "$3" = "${UNHEALTHY:-}" ] && echo starting || echo healthy; fi
if [ "$2" = up ]; then exit "${UP_STATUS:-0}"; fi
"""
SERVICES = ["postgres", "rustfs", "openfga", "redis", "qdrant", "keycloak"]


class ServicesTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        for d in ("scripts", "deploy/compose", "bin"):
            (self.root / d).mkdir(parents=True)
        shutil.copy(SCRIPT, self.root / "scripts")
        (self.root / "deploy/compose/.env.example").write_text("A=1")
        for name, body in (("docker", DOCKER), ("sleep", "#!/bin/sh\n")):
            (self.root / "bin" / name).write_text(body)
            (self.root / "bin" / name).chmod(0o755)

    def run_script(self, *args: str, **env: str) -> subprocess.CompletedProcess:
        return subprocess.run(
            ["bash", str(self.root / "scripts" / SCRIPT.name), *args], capture_output=True, text=True, check=False,
            env={**os.environ, "PATH": f"{self.root}/bin:{os.environ['PATH']}", "CALLS": str(self.root / "calls"), **env})

    def calls(self) -> list[str]:
        return (self.root / "calls").read_text().splitlines()

    def compose_file(self) -> str:
        return (self.root / "deploy/compose/.env").read_text().splitlines()[-1]

    def test_starts_every_service_and_waits_for_each(self):
        done = self.run_script(COMPOSE_FILE="外から渡した値は使わない")
        self.assertEqual(done.returncode, 0, done.stderr)
        calls = self.calls()
        self.assertEqual(calls[0], f"COMPOSE_FILE=未設定 compose up -d {' '.join(SERVICES)}")
        self.assertEqual([c.split()[3] for c in calls[1:]], SERVICES)

    def test_fast_postgres_is_only_added_last_when_asked(self):
        self.run_script()
        self.assertEqual(self.compose_file(), "COMPOSE_FILE=docker-compose.yml:docker-compose.ci.yml")
        self.run_script("--fast-postgres")
        self.assertEqual(self.compose_file(), "COMPOSE_FILE=docker-compose.yml:docker-compose.ci.yml:docker-compose.ci-test.yml")

    def test_fails_when_a_service_never_becomes_healthy(self):
        for svc in SERVICES:
            with self.subTest(svc=svc):
                done = self.run_script(UNHEALTHY=svc)
                self.assertEqual(done.returncode, 1)
                self.assertIn(f"{svc} が healthy になりませんでした", done.stdout)

    def test_fails_when_compose_up_fails(self):
        self.assertNotEqual(self.run_script(UP_STATUS="1").returncode, 0)

    def test_unknown_option_is_an_error(self):
        self.assertEqual(self.run_script("--fast").returncode, 2)


if __name__ == "__main__":
    unittest.main()
