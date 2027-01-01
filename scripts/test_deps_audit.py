"""scripts/deps-audit.py の検査（quality ジョブの `python3 -m unittest discover -s scripts -p 'test_*.py'`）。

OSV-Scanner は、入力のファイルに書いた JSON をそのまま結果にする偽物で置き換える（通信しない）。
"""

import contextlib
import datetime
import importlib.util
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parent.parent
_spec = importlib.util.spec_from_file_location("deps_audit", Path(__file__).with_name("deps-audit.py"))
audit = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(audit)

TODAY = datetime.date(2027, 1, 10)
OUTAGE = 'Error running vulnmatch/osvdev enricher: max retries exceeded: server error: status="503" body='

# 偽の OSV-Scanner。MODE で、通信の失敗（部品の一覧だけ出して 127）・4xx・異常終了を真似る。
FAKE = f"""#!{sys.executable}
import json, os, sys
mode = os.environ.get("MODE", "")
results, high = [], False
for i, a in enumerate(sys.argv):
    if a != "-L":
        continue
    path = sys.argv[i + 1]
    text = open(path).read()
    if text == "broken":
        print("could not extract: " + path, file=sys.stderr)
        mode = "unreadable"
        continue
    packages = json.loads(text)
    if mode:
        packages = [{{"package": p["package"]}} for p in packages]
    if packages:
        results.append({{"source": {{"path": path, "type": "lockfile"}}, "packages": packages}})
print(json.dumps({{"results": results}}))
if mode == "outage":
    print({OUTAGE!r}, file=sys.stderr)
if mode == "client":
    print('Error running vulnmatch/osvdev enricher: client error: status="400" body=', file=sys.stderr)
sys.exit(127 if mode else 1)
"""


def vuln(vuln_id, severity="HIGH", fixed="2.0.0", name="left", **extra):
    out = {"id": vuln_id, "affected": [{"package": {"name": name}, "ranges": [
        {"type": "SEMVER", "events": [{"introduced": "0"}, *([{"fixed": fixed}] if fixed else [])]}]}], **extra}
    if severity:
        out["database_specific"] = {"severity": severity}
    return out


def package(name, version, *vulns, groups=None, score="7.5", dev=False):
    return {"package": {"name": name, "version": version},
            **({"dependency_groups": ["dev"]} if dev else {}),
            "vulnerabilities": list(vulns),
            "groups": groups or [{"ids": [v["id"]], "aliases": [v["id"]], "max_severity": score} for v in vulns]}


SAFE = package("safe", "1.0.0")
OLD = package("left", "1.0.0", vuln("GHSA-old"))
CONFIG = """
[[lock]]
path = "a/pnpm-lock.yaml"
kind = "pnpm"
usage = "本番"
[[lock]]
path = "b/pnpm-lock.yaml"
kind = "pnpm"
usage = "道具"
"""
IGNORE = """
[[ignore]]
id = "GHSA-new"
package = "right"
locks = ["a/pnpm-lock.yaml"]
reason = "直った版が無い"
review_by = 2027-01-10
"""


class RunTest(unittest.TestCase):
    """小さなリポジトリで daily / pr を最後まで動かす。"""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name) / "repo"
        self.out = Path(tmp.name) / "out"
        self.out.mkdir()
        self.scanner = Path(tmp.name) / "osv-scanner"
        self.scanner.write_text(FAKE)
        self.scanner.chmod(0o755)
        self.put("ci/deps-audit.toml", CONFIG)
        self.put("a/pnpm-lock.yaml", [SAFE, OLD])
        self.put("b/pnpm-lock.yaml", [SAFE])
        self.git("init", "-q")
        self.git("add", "-A")
        self.git("-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qm", "base")
        patcher = mock.patch.object(audit, "RETRY_WAIT", 0)
        patcher.start()
        self.addCleanup(patcher.stop)

    def git(self, *args):
        subprocess.run(["git", *args], cwd=self.root, check=True)

    def put(self, path, content):
        f = self.root / path
        f.parent.mkdir(parents=True, exist_ok=True)
        f.write_text(content if isinstance(content, str) else json.dumps(content))

    def run_audit(self, command, mode="", today=TODAY):
        for f in self.out.iterdir():
            f.unlink()
        args = [command, "--root", str(self.root), "--scanner", str(self.scanner), "--today", str(today),
                "--summary", str(self.out / "summary.md")]
        args += ["--base", "HEAD"] if command == "pr" else ["--body", str(self.out / "body.md"),
                                                            "--state", str(self.out / "state.json")]
        log = io.StringIO()
        with mock.patch.dict(os.environ, {"MODE": mode}), contextlib.redirect_stdout(log):
            code = audit.main(args)
        return code, (self.out / "summary.md").read_text(), log.getvalue()

    def state(self):
        return json.loads((self.out / "state.json").read_text())

    # ---- PR ----

    def test_pr_passes_on_vulnerabilities_already_in_base(self):
        code, summary, _ = self.run_audit("pr")
        self.assertEqual(code, audit.OK)
        self.assertIn("| `a/pnpm-lock.yaml` | 2 | 1 | 0 | 0 | 0 | 0 |", summary)
        self.assertIn("| `b/pnpm-lock.yaml` | 1 | 0 | 0 | 0 | 0 | 0 |", summary)

    def test_pr_stops_only_when_high_or_worse_is_added(self):
        for severity, want in [("LOW", audit.OK), ("MODERATE", audit.OK), ("HIGH", audit.FOUND), ("CRITICAL", audit.FOUND)]:
            with self.subTest(severity=severity):
                self.put("a/pnpm-lock.yaml", [SAFE, OLD, package("right", "1.0.0", vuln("GHSA-new", severity))])
                code, summary, _ = self.run_audit("pr")
                self.assertEqual(code, want)
                self.assertEqual("増えた high 以上の脆弱性" in summary, want == audit.FOUND)

    def test_pr_upgrade_that_keeps_the_same_vulnerability_passes(self):
        self.put("a/pnpm-lock.yaml", [SAFE, package("left", "1.5.0", vuln("GHSA-old"))])
        self.assertEqual(self.run_audit("pr")[0], audit.OK)

    def test_pr_stops_when_a_known_vulnerability_reaches_another_lock(self):
        self.put("b/pnpm-lock.yaml", [SAFE, OLD])
        self.assertEqual(self.run_audit("pr")[0], audit.FOUND)

    def test_pr_treats_a_new_lock_as_all_added(self):
        self.put("c/pnpm-lock.yaml", [OLD])
        self.put("ci/deps-audit.toml", CONFIG + '[[lock]]\npath = "c/pnpm-lock.yaml"\nkind = "pnpm"\nusage = "x"\n')
        self.assertEqual(self.run_audit("pr")[0], audit.FOUND)

    def test_pr_ignore_works_until_the_review_date(self):
        self.put("a/pnpm-lock.yaml", [SAFE, OLD, package("right", "1.0.0", vuln("GHSA-new"))])
        self.put("ci/deps-audit.toml", CONFIG + IGNORE)
        self.assertEqual(self.run_audit("pr")[0], audit.OK)
        self.assertEqual(self.run_audit("pr", today=TODAY + datetime.timedelta(days=1))[0], audit.FOUND)

    def test_pr_unrated_vulnerability_warns(self):
        self.put("a/pnpm-lock.yaml", [SAFE, OLD, package("right", "1.0.0", vuln("GHSA-new", None), score="")])
        code, summary, log = self.run_audit("pr")
        self.assertEqual(code, audit.OK)
        self.assertIn("重大度がまだ付いていない", summary)
        self.assertIn("::warning::", log)

    # ---- 読めない・届かない ----

    def test_unreadable_lock_fails(self):
        for content in ["broken", []]:  # 壊れている・部品が 1 件も無い（空のファイルはエラーにならず結果から抜ける）
            self.put("b/pnpm-lock.yaml", content)
            for command in ("pr", "daily"):
                with self.subTest(content=content, command=command):
                    code, summary, _ = self.run_audit(command)
                    self.assertEqual(code, audit.BROKEN)
                    self.assertIn("b/pnpm-lock.yaml", summary)
        self.assertFalse(self.state()["complete"])
        (self.root / "b/pnpm-lock.yaml").unlink()
        self.assertEqual(self.run_audit("pr", mode="outage")[0], audit.BROKEN)

    def test_outage_does_not_stop_the_pr_nor_claim_there_is_none(self):
        self.put("a/pnpm-lock.yaml", [SAFE, OLD, package("right", "1.0.0", vuln("GHSA-new"))])
        code, summary, log = self.run_audit("pr", mode="outage")
        self.assertEqual(code, audit.OK)
        self.assertIn("| `a/pnpm-lock.yaml` | 3 | 未確認 | 未確認 | 未確認 | 未確認 |", summary)
        self.assertIn("確かめられなかった", summary)
        self.assertIn("::warning::", log)

    def test_outage_on_the_daily_run_fails_without_an_issue(self):
        code, summary, _ = self.run_audit("daily", mode="outage")
        self.assertEqual(code, audit.UNAVAILABLE)
        self.assertIn("確かめられなかった", summary)
        self.assertFalse((self.out / "state.json").exists())

    def test_other_scanner_failures_are_not_an_outage(self):
        for mode in ("client", "crash"):
            with self.subTest(mode=mode):
                self.assertEqual(self.run_audit("pr", mode=mode)[0], audit.BROKEN)

    def test_pr_that_repairs_a_lock_broken_in_base_passes(self):
        for content in ["broken", []]:
            with self.subTest(content=content):
                self.put("a/pnpm-lock.yaml", content)
                self.git("-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qam", "壊れた base")
                self.put("a/pnpm-lock.yaml", [SAFE, OLD])
                code, summary, _ = self.run_audit("pr")
                self.assertEqual(code, audit.OK)
                self.assertIn("base 側を読めず", summary)
                self.put("b/pnpm-lock.yaml", [SAFE, OLD])  # ほかのロックファイルは比べ続ける
                self.assertEqual(self.run_audit("pr")[0], audit.FOUND)
                self.put("b/pnpm-lock.yaml", [SAFE])

    def test_unexpected_exception_is_broken_not_found(self):
        with mock.patch.object(audit, "collect", side_effect=KeyError("x")):
            for command in ("pr", "daily"):
                with self.subTest(command=command):
                    self.assertEqual(self.run_audit(command)[0], audit.BROKEN)
        self.assertFalse(self.state()["complete"])

    def test_package_that_cannot_be_queried_is_an_error(self):
        for bad in [{"name": "right", "version": ""}, {"name": "right"}, {"name": "", "version": "1"},
                    {"name": "right", "version": "${right.version}"}]:
            self.put("b/pnpm-lock.yaml", [SAFE, {"package": bad}])
            for command, mode in [("pr", ""), ("daily", ""), ("pr", "outage")]:
                with self.subTest(bad=bad, command=command, mode=mode):
                    code, summary, _ = self.run_audit(command, mode=mode)
                    self.assertEqual(code, audit.BROKEN)
                    self.assertIn("照会できない部品がある", summary)

    def test_locks_in_the_same_directory_are_compared(self):
        self.put("a/pom.xml", [OLD])
        self.put("ci/deps-audit.toml", CONFIG + '[[lock]]\npath = "a/pom.xml"\nkind = "maven"\nusage = "x"\n')
        self.git("add", "-A")
        self.git("-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qm", "同じディレクトリ")
        self.assertEqual(self.run_audit("pr")[0], audit.OK)
        self.put("a/pom.xml", [OLD, package("right", "1.0.0", vuln("GHSA-new"))])
        self.assertEqual(self.run_audit("pr")[0], audit.FOUND)

    def test_keycloak_version_must_match_the_image(self):
        lock = {"path": "k/pom.xml", "kind": "maven", "usage": "x", "keycloak_dockerfile": "k/Dockerfile"}
        self.put("k/pom.xml", "<keycloak.version>26.2.5</keycloak.version>")
        self.put("k/Dockerfile", "ARG KEYCLOAK_VERSION=26.2.5\nFROM x AS y\nARG KEYCLOAK_VERSION\n")
        audit.check_keycloak_version(self.root, [lock])
        for dockerfile in ["ARG KEYCLOAK_VERSION=26.5.5\n", "FROM x\n"]:
            with self.subTest(dockerfile=dockerfile):
                self.put("k/Dockerfile", dockerfile)
                with self.assertRaises(audit.Broken):
                    audit.check_keycloak_version(self.root, [lock])

    # ---- 毎日 ----

    def test_daily_body_has_what_is_needed_to_fix(self):
        self.put("b/pnpm-lock.yaml", [SAFE, package("@s/right", "1.0.0", vuln("GHSA-new", "CRITICAL", "1.2.3", "@s/right"), dev=True)])
        self.assertEqual(self.run_audit("daily")[0], audit.FOUND)
        body = (self.out / "body.md").read_text()
        self.assertIn("| `left` | `1.0.0` | `2.0.0` | `a/pnpm-lock.yaml` | 本番 | 高 1 |", body)
        self.assertIn("| `@s/right` | `1.0.0` | `1.2.3` | `b/pnpm-lock.yaml` | 開発・テストだけ | 重大 1 |", body)
        self.assertIn("### pnpm", body)
        self.assertNotIn("### uv", body)
        self.assertEqual(len(self.state()["items"]), 2)

    def test_daily_is_quiet_when_clean(self):
        self.put("a/pnpm-lock.yaml", [SAFE])
        self.assertEqual(self.run_audit("daily")[0], audit.OK)
        self.assertEqual(self.state(), {"complete": True, "items": []})

    def test_daily_fails_after_the_review_date_even_if_fixed(self):
        self.put("a/pnpm-lock.yaml", [SAFE])
        self.put("ci/deps-audit.toml", CONFIG + IGNORE)
        self.assertEqual(self.run_audit("daily")[0], audit.OK)
        self.assertEqual(self.run_audit("daily", today=TODAY + datetime.timedelta(days=1))[0], audit.FOUND)
        self.assertIn("見直す日を過ぎた除外", (self.out / "body.md").read_text())

    def test_bad_config_fails(self):
        for bad in [IGNORE.replace('reason = "直った版が無い"\n', ""), IGNORE.replace("review_by = 2027-01-10\n", ""),
                    IGNORE.replace("2027-01-10", '"2027-01-10"'), IGNORE.replace("直った版が無い", " "),
                    IGNORE.replace("a/pnpm", "z/pnpm"), "[[ignored]]\n", "x = [", "[ignore]\nid = 1\n"]:
            with self.subTest(bad=bad):
                self.put("ci/deps-audit.toml", CONFIG + bad)
                self.assertEqual(self.run_audit("pr")[0], audit.BROKEN)
        for value in ["[]", "false", '""', '" "']:
            with self.subTest(usage=value):
                self.put("ci/deps-audit.toml", CONFIG.replace('"道具"', value))
                code, summary, _ = self.run_audit("pr")
                self.assertEqual(code, audit.BROKEN)
                self.assertIn("b/pnpm-lock.yaml", summary)


class CollectTest(unittest.TestCase):
    LOCK = {"path": "x/uv.lock", "kind": "uv", "usage": "本番"}

    def collect(self, *packages, **kw):
        return audit.collect(self.LOCK, list(packages), **kw)

    def test_severity(self):
        def of(v, **kw):
            return self.collect(package("left", "1.0.0", v, **kw))[0]["severity"]
        self.assertEqual(of(vuln("GHSA-a", "MODERATE"), score="8.8"), "MODERATE")  # GitHub の評価を先に使う
        self.assertEqual(of(vuln("PYSEC-1", None), score="9.1"), "CRITICAL")
        self.assertEqual(of(vuln("PYSEC-1", None), score="7.0"), "HIGH")
        self.assertEqual(of(vuln("PYSEC-1", None), score="6.9"), "MODERATE")
        self.assertEqual(of(vuln("MAL-1", None), score=""), "CRITICAL")

    def test_aliases_are_one_finding_and_withdrawn_is_dropped(self):
        both = [{"ids": ["PYSEC-1", "GHSA-a"], "aliases": ["CVE-1", "GHSA-a", "PYSEC-1"], "max_severity": "7.5"}]
        found = self.collect(package("left", "1.0.0", vuln("PYSEC-1", None, None), vuln("GHSA-a"), groups=both))
        self.assertEqual([(f["id"], f["severity"], f["fixed"]) for f in found], [("GHSA-a", "HIGH", "2.0.0")])
        self.assertEqual(self.collect(package("left", "1.0.0", vuln("GHSA-a", withdrawn="2027-01-01T00:00:00Z"))), [])

    def test_fixed_version_is_the_one_for_the_current_range(self):
        v = {"id": "GHSA-a", "affected": [{"package": {"name": "left_pad"}, "ranges": [{"type": "ECOSYSTEM", "events": [
            {"introduced": "3.0.0"}, {"fixed": "3.15.2"}, {"introduced": "4.0"}, {"fixed": "4.10.0"}]}]}]}
        for version, want in [("3.9.1", "3.15.2"), ("4.9.0", "4.10.0"), ("4.10.0rc1", "4.10.0"), ("4.10.0", None), ("5.0", None)]:
            with self.subTest(version=version):
                self.assertEqual(audit.fixed_version("uv", "Left-Pad", version, [v]), want)

    def test_uv_dev_dependencies_are_told_apart(self):
        text = """
[[package]]
name = "app"
source = { virtual = "." }
dependencies = [{ name = "web", extra = ["fast"] }]
[package.dev-dependencies]
dev = [{ name = "lint" }]
[[package]]
name = "web"
source = { registry = "x" }
[package.optional-dependencies]
fast = [{ name = "loop" }]
slow = [{ name = "never" }]
[[package]]
name = "loop"
[[package]]
name = "lint"
dependencies = [{ name = "lint-core" }]
[[package]]
name = "lint-core"
"""
        self.assertEqual(audit.uv_production(text), {"app", "web", "loop"})
        used = {f["package"]: f["usage"] for f in self.collect(
            package("loop", "1", vuln("GHSA-a")), package("lint-core", "1", vuln("GHSA-b")), uv_text=text)}
        self.assertEqual(used, {"loop": "本番", "lint-core": "開発・テストだけ"})

    def test_local_uv_packages_are_not_counted(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "uv.lock"
            path.write_text('[[package]]\nname = "app"\nsource = { editable = "." }\n'
                            '[[package]]\nname = "left"\nversion = "1"\nsource = { registry = "x" }\n')
            app, left = {"package": {"name": "app", "version": ""}}, {"package": {"name": "left", "version": "1"}}
            self.assertEqual(audit.checked(self.LOCK, [app, left], path), [left])
            with self.assertRaises(audit.Broken):
                audit.checked(self.LOCK, [app], path)

    def test_table_is_cut_before_the_issue_limit(self):
        found = [f for n in range(3000) for f in self.collect(package(f"p{n}", "1.0.0", vuln(f"GHSA-{n}")))]
        keys = {k for f in found for k in audit.finding_digests(f)}
        body = audit.with_state(audit.issue_body(found, [], "", ""), keys)
        self.assertLess(len(body), 65536)
        self.assertIn("長いので切った", body)
        self.assertIn("## 直し方", body)


class IssueTest(unittest.TestCase):
    """コメントするのは、新しい分が出た日だけ。"""

    A, B, C = ["aa", "a1"], ["bb"], ["cc"]

    def state(self, *items, complete=True):
        return {"complete": complete, "items": list(items)}

    def test_first_run_creates_one_issue_and_the_next_is_silent(self):
        made = audit.plan_issue(None, "本文", self.state(self.A, self.B))["create"]
        self.assertEqual(audit.read_state(made), {"aa", "a1", "bb"})
        self.assertEqual(audit.plan_issue(made, "本文", self.state(self.A, self.B)),
                         {"create": None, "comment": None, "edit": None})

    def test_comment_only_on_increase_since_the_last_run(self):
        issue = audit.with_state("人が書き足した文", {"aa", "a1", "bb"})
        less = audit.plan_issue(issue, "x", self.state(self.A))
        self.assertIsNone(less["comment"])
        self.assertIn("人が書き足した文", less["edit"])
        self.assertIsNotNone(audit.plan_issue(less["edit"], "x", self.state(self.A, self.B))["comment"])  # 戻ったら増えた
        more = audit.plan_issue(issue, "x", self.state(self.A, self.C))
        self.assertIn("前回から 1 件増えた", more["comment"])
        self.assertEqual(audit.read_state(more["edit"]), {"aa", "a1", "cc"})

    def test_clean_day_clears_the_state_of_an_open_issue(self):
        self.assertEqual(audit.plan_issue(None, "", self.state()), {"create": None, "comment": None, "edit": None})
        clean = audit.plan_issue(audit.with_state("x", {"bb"}), "", self.state())
        self.assertIsNone(clean["comment"])
        self.assertIsNotNone(audit.plan_issue(clean["edit"], "x", self.state(self.B))["comment"])

    def test_new_alias_of_a_known_vulnerability_is_not_an_increase(self):
        issue = audit.with_state("x", {"aa"})
        self.assertIsNone(audit.plan_issue(issue, "x", self.state(self.A))["comment"])

    def test_broken_run_keeps_what_was_known(self):
        issue = audit.with_state("x", {"bb"})
        broken = audit.plan_issue(issue, "壊れた", self.state(self.C, complete=False))
        self.assertIsNotNone(broken["comment"])
        self.assertEqual(audit.read_state(broken["edit"]), {"bb", "cc"})

    def test_only_the_issue_opened_by_the_bot_is_used(self):
        calls = []

        def api(*args, payload=None):
            calls.append((args, payload))
            if "--slurp" in args:
                return [[{"number": 1, "title": audit.TITLE, "user": {"login": "someone"}, "body": "x"},
                         {"number": 2, "title": "別の題", "user": {"login": audit.BOT}, "body": "x"}]]
            return {"number": 3}

        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(audit, "gh_api", api), \
                contextlib.redirect_stdout(io.StringIO()):
            (Path(tmp) / "b").write_text("本文")
            (Path(tmp) / "s").write_text(json.dumps(self.state(self.A)))
            audit.main(["issue", "--body", f"{tmp}/b", "--state", f"{tmp}/s", "--repo", "o/r"])
        args, payload = calls[-1]
        self.assertEqual(args, ("-X", "POST", "repos/o/r/issues"))
        self.assertEqual((payload["title"], payload["labels"]), (audit.TITLE, ["area:deps"]))


class RepoTest(unittest.TestCase):
    def test_every_lock_in_the_repo_is_listed(self):
        names = ("pnpm-lock.yaml", "uv.lock", "pom.xml", "package-lock.json", "yarn.lock", "poetry.lock", "build.gradle",
                 "build.gradle.kts")
        tracked = subprocess.run(["git", "ls-files"], cwd=REPO, check=True, capture_output=True, text=True).stdout.splitlines()
        found = {f for f in tracked if f.rsplit("/", 1)[-1] in names and not f.startswith("vendor/")}
        locks, _ = audit.load_config(REPO / audit.CONFIG)
        self.assertEqual({lock["path"] for lock in locks}, found)
        audit.check_keycloak_version(REPO, locks)
        self.assertIn("keycloak_dockerfile", next(lock for lock in locks if lock["kind"] == "maven"))

    def test_runs_that_write_the_issue_share_one_group(self):
        text = (REPO / ".github/workflows/deps-audit.yml").read_text(encoding="utf-8")
        group = " ".join(text.split("group: >-", 1)[1].split("}}", 1)[0].split()) + " }}"
        self.assertEqual(group, "deps-audit-${{ github.event_name == 'pull_request' && github.ref "
                                "|| (inputs.dry_run && github.run_id) || 'issue' }}")

    def test_title_starts_like_the_rust_one_but_differs(self):
        rust = (REPO / ".github/workflows/deps-advisories.yml").read_text(encoding="utf-8")
        self.assertTrue(audit.TITLE.startswith("deps: "))
        self.assertNotIn(audit.TITLE, rust)


if __name__ == "__main__":
    unittest.main()
