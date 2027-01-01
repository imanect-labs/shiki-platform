"""scripts/deps-audit.py の検査（quality ジョブの `python3 -m unittest discover -s scripts -p 'test_*.py'`）。

OSV-Scanner は、ロックファイルのコメントに書いた JSON をそのまま結果にする偽物で置き換える（通信しない）。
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
    packages = json.loads(text.split("JSON ", 1)[1].split(" END", 1)[0])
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


def render(path, packages, omit=()):
    """部品の一覧 → その部品を書いたロックファイル。スキャナーに返させる JSON はコメントに入れ、omit の名前は抜く。"""
    data = f"JSON {json.dumps([p for p in packages if p['package']['name'] not in omit])} END"
    names = [(p["package"]["name"], p["package"].get("version", "")) for p in packages]
    if path.endswith("pom.xml"):
        deps = "".join(f"<dependency><groupId>{n.split(':')[0]}</groupId><artifactId>{n.split(':')[1]}</artifactId>"
                       f"<version>{v}</version></dependency>" for n, v in names)
        return f'<project xmlns="http://maven.apache.org/POM/4.0.0"><dependencies>{deps}</dependencies></project><!-- {data} -->'
    return "packages:\n\n" + "".join(f"  '{n}@{v}':\n    resolution: {{}}\n\n" for n, v in names if n and v) + f"snapshots:\n# {data}\n"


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
        f.write_text(content if isinstance(content, str) else render(path, content))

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
        self.put("a/pnpm-lock.yaml", "broken")
        self.git("-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qam", "壊れた base")
        self.put("a/pnpm-lock.yaml", [SAFE, OLD])
        code, summary, _ = self.run_audit("pr")
        self.assertEqual(code, audit.OK)
        self.assertIn("base 側を読めず", summary)
        self.put("b/pnpm-lock.yaml", [SAFE, OLD])  # ほかのロックファイルは比べ続ける
        self.assertEqual(self.run_audit("pr")[0], audit.FOUND)

    def test_base_that_cannot_be_matched_is_still_compared(self):
        old, new = (package(n, "1.0.0", vuln(i, name=n)) for n, i in [("g:left", "GHSA-old"), ("g:right", "GHSA-new")])
        self.put("ci/deps-audit.toml", CONFIG.replace("a/pnpm-lock.yaml", "a/pom.xml").replace('"pnpm"', '"maven"', 1))
        self.put("a/pom.xml", render("a/pom.xml", [old]).replace("</project>", "<profiles/></project>"))
        self.git("add", "-A")
        self.git("-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qm", "profile のある base")
        self.put("a/pom.xml", [old])
        self.assertEqual(self.run_audit("pr")[0], audit.OK)
        self.put("a/pom.xml", [old, new])
        self.assertEqual(self.run_audit("pr")[0], audit.FOUND)

    def test_everything_is_added_when_base_has_no_packages(self):
        self.put("a/pnpm-lock.yaml", [])
        self.git("-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qam", "部品の無い base")
        self.put("a/pnpm-lock.yaml", [SAFE, OLD])
        self.assertEqual(self.run_audit("pr")[0], audit.FOUND)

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

    def test_package_missing_from_the_scanner_output_is_an_error(self):
        for path, name in [("b/pnpm-lock.yaml", "right"), ("b/pom.xml", "g:right")]:
            self.put("ci/deps-audit.toml", CONFIG.replace("b/pnpm-lock.yaml", path)
                     .replace('"pnpm"\nusage = "道具"', f'"{"maven" if path.endswith("xml") else "pnpm"}"\nusage = "道具"'))
            self.put(path, render(path, [package("g:safe", "1"), package(name, "1")], omit=[name]))
            for command in ("pr", "daily"):
                with self.subTest(path=path, command=command):
                    code, summary, _ = self.run_audit(command)
                    self.assertEqual(code, audit.BROKEN)
                    self.assertIn(name, summary)

    def test_only_the_unknown_package_in_base_is_left_uncompared(self):
        for base in [[SAFE, {"package": {"name": "right", "version": ""}}], None]:
            with self.subTest(base=base):
                text = render("x", base) if base else render("x", [SAFE, package("right", "1.0.0")], omit=["right"])
                self.put("a/pnpm-lock.yaml", text)
                self.git("-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qam", "版が分からない base")
                self.put("a/pnpm-lock.yaml", [SAFE, package("right", "1.0.0", vuln("GHSA-new"))])
                code, summary, _ = self.run_audit("pr")
                self.assertEqual(code, audit.OK)
                self.assertIn("`right` は base 側の版が分からず", summary)
                self.put("a/pnpm-lock.yaml", [SAFE, package("right", "1.0.0", vuln("GHSA-new")), OLD])
                code, summary, _ = self.run_audit("pr")
                self.assertEqual(code, audit.FOUND)
                self.assertIn("| `a/pnpm-lock.yaml` | 3 | 2 | 1 |", summary)

    def test_locks_in_the_same_directory_are_compared(self):
        old, new = (package(n, "1.0.0", vuln(i, name=n)) for n, i in [("g:left", "GHSA-old"), ("g:right", "GHSA-new")])
        self.put("a/pom.xml", [old])
        self.put("ci/deps-audit.toml", CONFIG + '[[lock]]\npath = "a/pom.xml"\nkind = "maven"\nusage = "x"\n')
        self.git("add", "-A")
        self.git("-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qm", "同じディレクトリ")
        self.assertEqual(self.run_audit("pr")[0], audit.OK)
        self.put("a/pom.xml", [old, new])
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

    def examine(self, lock, text, *packages):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "lock"
            path.write_text(text)
            queried, unknown = audit.examine(lock, [{"package": p} for p in packages], path)
            return [p["package"] for p in queried], unknown

    def test_local_uv_packages_are_left_out_but_registry_ones_with_the_same_name_stay(self):
        def entry(name, version, source):
            return f'[[package]]\nname = "{name}"\n' + (f'version = "{version}"\n' if version else "") + f"source = {source}\n"
        app, here, there = ({"name": "app", "version": ""}, {"name": "left", "version": "9"}, {"name": "left", "version": "1"})
        text = entry("app", "", '{ editable = "." }') + entry("left", "9", '{ directory = "left" }')
        self.assertEqual(self.examine(self.LOCK, text, app, here), ([], []))
        text += entry("left", "1", '{ registry = "x" }')
        self.assertEqual(self.examine(self.LOCK, text, app, here, there), ([there], []))
        # 版まで同じなら見分けられないので残す。
        same = entry("left", "1", '{ directory = "left" }') + entry("left", "1", '{ registry = "x" }')
        self.assertEqual(self.examine(self.LOCK, same, there, there), ([there, there], []))
        self.assertEqual(self.examine(self.LOCK, text, app, here), ([], ["left"]))  # 外から取るほうが結果に無い
        self.assertEqual(self.examine(self.LOCK, entry("left", "", '{ registry = "x" }'), {"name": "left"})[1], ["left"])

    def test_direct_maven_dependencies_must_be_in_the_output(self):
        def dep(group, artifact):
            return f"<dependency><groupId>{group}</groupId><artifactId>{artifact}</artifactId><version>${{v}}</version></dependency>"
        def pom(body):
            return ('<project xmlns="http://maven.apache.org/POM/4.0.0"><groupId>me</groupId><properties><g>org.x</g><v>1</v></properties>'
                    f'<dependencyManagement><dependencies>{dep("no", "managed")}</dependencies></dependencyManagement>{body}</project>')
        lock = {"path": "pom.xml", "kind": "maven", "usage": "本番"}
        two = pom(f'<dependencies>{dep("${g}", "a")}{dep("${project.groupId}", "b")}</dependencies>')
        a, b = ({"name": n, "version": "1"} for n in ("org.x:a", "me:b"))
        self.assertEqual(self.examine(lock, two, a, b), ([a, b], []))
        self.assertEqual(self.examine(lock, two, b), ([b], ["org.x:a"]))
        self.assertEqual(self.examine(lock, two, {**a, "version": "2"}, b)[1], ["org.x:a"])  # 照会した版が違う
        # スキャナーが見ない書き方は、0 件にせず落とす。
        one = f"<dependencies>{dep('org.x', 'a')}</dependencies>"
        for body in [f"<parent><groupId>p</groupId></parent>{one}", f"{one}<profiles><profile>{one}</profile></profiles>",
                     f"<dependencies>{dep('org.x', 'a')}{dep('org.x', 'a').replace('${v}', '2')}</dependencies>",
                     one.replace("${v}", "[1,2]"), one.replace("${v}", "LATEST")]:
            with self.subTest(body=body), self.assertRaises(audit.Broken):
                self.examine(lock, pom(body), a)

    def test_pnpm_keys(self):
        text = ("lockfileVersion: '9.0'\n\npackages:\n\n  '@s/a@1.0.0':\n    resolution: {}\n\n  b@2.0.0-rc.1:\n    resolution: {}\n\n"
                "  c@https://x.invalid/c@3.tgz:\n    version: 3.0.0\n\n  'd@file:d': {}\n\n  e@file:e-1.0.0.tgz:\n    version: 1.0.0\n\n"
                "  f@https://codeload.x.invalid/o/f/tar.gz/" + "ab" * 20 + ":\n    version: 1.0.0\n\nsnapshots:\n\n  z@1.0.0: {}\n")
        lock = {"path": "pnpm-lock.yaml", "kind": "pnpm", "usage": "本番"}
        a, b, c = {"name": "@s/a", "version": "1.0.0"}, {"name": "b", "version": "2.0.0-rc.1"}, {"name": "c", "version": "3.0.0"}
        f = {"name": "https://x.invalid/o/f", "version": "", "commit": "ab" * 20}
        # リポジトリの中の d は数えない。手元の tarball の e はスキャナーが出さないので、照会できない部品になる。
        self.assertEqual(self.examine(lock, text, a, b, c, f), ([a, b, c, f], ["e"]))
        self.assertEqual(self.examine(lock, text, a, {**b, "version": "1"})[1], ["b", "c", "e", "f"])

    def test_pnpm_archive_is_not_covered_by_another_version_of_the_same_name(self):
        text = ("packages:\n\n  left@2.0.0:\n    resolution: {}\n\n  left@file:left-1.0.0.tgz:\n"
                "    resolution: {tarball: file:left-1.0.0.tgz}\n    version: 1.0.0\n\nsnapshots: {}\n")
        lock = {"path": "pnpm-lock.yaml", "kind": "pnpm", "usage": "本番"}
        new, old = {"name": "left", "version": "2.0.0"}, {"name": "left", "version": "1.0.0"}
        self.assertEqual(self.examine(lock, text, new), ([new], ["left"]))
        self.assertEqual(self.examine(lock, text, new, old), ([new, old], []))

    def test_uv_archive_from_a_path_is_checked(self):
        text = '[[package]]\nname = "left"\nversion = "1"\nsource = { path = "left-1-py3-none-any.whl" }\n'
        left = {"name": "left", "version": "1"}
        self.assertEqual(self.examine(self.LOCK, text, left), ([left], []))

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
