#!/usr/bin/env python3
"""npm・Python・Java の依存の脆弱性を OSV-Scanner で調べる。設定は ci/deps-audit.toml（Rust は cargo-deny が見る）。

  daily  main のロックファイルを調べ、Issue の本文と状態を書く（.github/workflows/deps-audit.yml）
  pr     base と比べて、high 以上の脆弱性が増えたときだけ落ちる（ci.yml の deps-audit ジョブ）
  issue  daily の結果で Issue を立てる。開いている間は、新しい分が出た日だけコメントする

終了コード（daily / pr）: 0 = 問題なし、1 = 見つかった（pr は増えた）、2 = 検査が壊れている（ロックファイルや設定を
読めない等）、3 = 調べる先のサービスに届かない（daily だけ。pr は警告を出して 0 にし、「無い」とは書かない）。

手元で PR の検査を再現する（ロックファイル・ci/deps-audit.toml・deploy/keycloak/Dockerfile を変えたとき。
base と比べて増えた分だけを見る）:
  bash scripts/install-osv-scanner.sh /tmp/osv && git fetch origin main
  python3 scripts/deps-audit.py pr --scanner /tmp/osv/osv-scanner --base "$(git merge-base origin/main HEAD)"

重大度は GitHub の Advisory（GHSA）の評価を使い、無ければ CVSS で決める。依存は標準ライブラリのみ。
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
import time
import tomllib
import traceback
import xml.etree.ElementTree as ET
from pathlib import Path

CONFIG = "ci/deps-audit.toml"
TITLE = "deps: npm・Python・Java の依存の検査が main で落ちた"
LABEL = "area:deps"
BOT = "github-actions[bot]"
KINDS = ("pnpm", "uv", "maven")

SEVERITIES = ("UNKNOWN", "LOW", "MODERATE", "HIGH", "CRITICAL")
SEVERITY_JA = {"CRITICAL": "重大", "HIGH": "高"}
SCAN_TIMEOUT = 420
RETRY_WAIT = 20
# Issue の本文・コメントの上限は 65536 文字。状態の印は切らず、表のほうを切る。
BODY_LIMIT = 60000
STATE = re.compile(r"<!-- deps-audit:state ([0-9a-f,]*) ?-->")

OK, FOUND, BROKEN, UNAVAILABLE = 0, 1, 2, 3


class Broken(Exception):
    """検査が成り立たない（ロックファイル・設定を読めない、道具が想定外に落ちた）。missing は結果に無いロックファイルで、
    empty なら読めてはいる（部品が 1 件も無い）。"""

    def __init__(self, message: str, missing: tuple[str, ...] = (), empty: bool = False):
        super().__init__(message)
        self.missing = missing
        self.empty = empty


class Unavailable(Exception):
    """ロックファイルは読めたが、脆弱性を調べるサービスに届かない。packages はロックファイルごとの部品の一覧。"""

    def __init__(self, message: str, packages: dict[str, list[dict]]):
        super().__init__(message)
        self.packages = packages


# ---- 設定 ----

def load_config(path: Path) -> tuple[list[dict], list[dict]]:
    """設定 → (locks, ignores)。欠けや誤りは Broken（黙って除外が効いたり、調べる対象が減ったりしないように）。"""
    try:
        data = tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError) as e:
        raise Broken(f"{path} を読めない: {e}") from e
    unknown = set(data) - {"lock", "ignore"}
    if unknown:
        raise Broken(f"{path}: 知らない項目がある: {', '.join(sorted(unknown))}")
    locks, ignores = data.get("lock", []), data.get("ignore", [])
    if not all(isinstance(x, list) and all(isinstance(e, dict) for e in x) for x in (locks, ignores)):
        raise Broken(f"{path}: [[lock]]・[[ignore]] は二重の角括弧で書く")
    for lock in locks:
        if set(lock) - {"keycloak_dockerfile"} != {"path", "kind", "usage"}:
            raise Broken(f"{path}: [[lock]] は path・kind・usage を書く: {lock}")
        if not all(isinstance(v, str) and v.strip() for v in lock.values()) or lock["kind"] not in KINDS:
            raise Broken(f"{path}: [[lock]] の値は空でない文字列、kind は {'/'.join(KINDS)} のどれか: {lock}")
    paths = [lock["path"] for lock in locks]
    if not paths or len(set(paths)) != len(paths):
        raise Broken(f"{path}: [[lock]] が無いか、同じ path が重複している")
    for entry in ignores:
        name = entry.get("id", "（id なし）")
        if set(entry) != {"id", "package", "locks", "reason", "review_by"}:
            raise Broken(f"{path}: [[ignore]] {name} は id・package・locks・reason・review_by を全部書く")
        if not all(isinstance(entry[k], str) and entry[k].strip() for k in ("id", "package", "reason")):
            raise Broken(f"{path}: [[ignore]] {name} の id・package・reason が空")
        if type(entry["review_by"]) is not datetime.date:
            raise Broken(f"{path}: [[ignore]] {name} の review_by は日付（引用符なしの 2027-03-31 の形）で書く")
        if not isinstance(entry["locks"], list) or not entry["locks"] or not set(entry["locks"]) <= set(paths):
            raise Broken(f"{path}: [[ignore]] {name} の locks に、[[lock]] に無いものがある")
    return locks, ignores


def check_keycloak_version(root: Path, locks: list[dict]) -> None:
    """keycloak_dockerfile を書いたロックファイル（pom.xml）の版が、ビルドと実行に使う版と同じかを確かめる。

    Dockerfile の KEYCLOAK_VERSION は、イメージの版と、Maven の keycloak.version の上書きの両方に使われる。
    ずれていると、検査は使っていない版を調べる。"""
    for lock in locks:
        if "keycloak_dockerfile" not in lock:
            continue
        found = []
        for name, pattern in ((lock["path"], r"<keycloak\.version>\s*([^<\s]+)\s*</keycloak\.version>"),
                              (lock["keycloak_dockerfile"], r"(?m)^ARG KEYCLOAK_VERSION=(\S+)\s*$")):
            try:
                values = re.findall(pattern, (root / name).read_text(encoding="utf-8"))
            except (OSError, UnicodeDecodeError) as e:
                raise Broken(f"{name} を読めない: {e}") from e
            if len(values) != 1:
                raise Broken(f"{name} から Keycloak の版を 1 つに決められない: {values}")
            found.append((name, values[0]))
        if found[0][1] != found[1][1]:
            raise Broken("Keycloak の版がそろっていない（両方を同じ版にする）: " + "、".join(f"{n} は {v}" for n, v in found))


# ---- 検査 ----

def run_scanner(scanner: str, files: list[Path]) -> tuple[int, str, str]:
    # --config /dev/null: 木の中の osv-scanner.toml の除外を効かせない（除外は ci/deps-audit.toml だけ）。
    # --no-resolve: pom.xml の推移依存を外のサービスで解かない（理由は ci/deps-audit.toml）。
    cmd = [scanner, "scan", "source", "--format", "json", "--all-packages", "--no-resolve", "--config", "/dev/null"]
    for f in files:
        cmd += ["-L", str(f)]
    try:
        done = subprocess.run(cmd, capture_output=True, text=True, timeout=SCAN_TIMEOUT)
    except subprocess.TimeoutExpired:
        return -1, "", f"{SCAN_TIMEOUT} 秒で終わらなかった"
    except OSError as e:
        raise Broken(f"OSV-Scanner を実行できない: {e}") from e
    return done.returncode, done.stdout, done.stderr


def interpret(code: int, stdout: str, stderr: str, files: dict[Path, str]) -> dict[str, list[dict]]:
    """OSV-Scanner の結果 → {ロックファイル: 部品の一覧}。

    通信に失敗しても JSON には部品の一覧だけが出る（脆弱性は 0 件に見える）ので、必ず終了コードまで見る。
    空のロックファイルはエラーにならず結果から抜けるので、全部そろっているかも見る。"""
    tail = "\n".join(stderr.strip().splitlines()[-15:])
    if code == -1:
        # 読み取りは一瞬で終わる。時間切れは問い合わせの待ち。部品の数は分からない。
        raise Unavailable(tail, {})
    try:
        results = json.loads(stdout)["results"] or []
    except (json.JSONDecodeError, KeyError, TypeError) as e:
        raise Broken(f"OSV-Scanner の結果を読めない（exit {code}）\n{tail}") from e
    found: dict[str, list[dict]] = {}
    for r in results:
        name = files.get(Path(r["source"]["path"]).resolve())
        if name is not None:
            found.setdefault(name, []).extend(r.get("packages") or [])
    missing = [name for name in files.values() if not found.get(name)]
    if missing:
        raise Broken(f"読めないロックファイルがある: {', '.join(missing)}（exit {code}）\n{tail}", tuple(missing), code in (0, 1))
    if code in (0, 1):
        return found
    # 4xx（429 を除く）は「client error」と出る。問い合わせの中身の誤りなので、サービスの不調に含めない。
    outage = [line for line in stderr.splitlines() if "vulnmatch/osvdev enricher:" in line and "client error:" not in line]
    if code == 127 and outage:
        raise Unavailable(tail, found)
    raise Broken(f"OSV-Scanner が想定外に落ちた（exit {code}）\n{tail}")


def scan(scanner: str, files: dict[Path, str]) -> dict[str, list[dict]]:
    files = {path.resolve(): name for path, name in files.items()}
    for attempt in (1, 2):
        try:
            return interpret(*run_scanner(scanner, list(files)), files)
        except Unavailable:
            if attempt == 2:
                raise
            time.sleep(RETRY_WAIT)
    raise AssertionError("ここには来ない")


# uv の source のうち、リポジトリの中のソース。path は wheel・sdist のファイルで、中身は外の部品なので含めない。
LOCAL_SOURCES = {"virtual", "editable", "directory"}
COMMIT = re.compile(r"[0-9a-f]{40}")
ARCHIVES = (".tgz", ".tar.gz", ".tar")




def declared(lock: dict, text: str) -> tuple[set[tuple[str, str | None]], set[tuple[str, str]]]:
    """ロックファイルに書かれた部品を自分で読む → (外から取る部品, リポジトリの中の部品) の (名前, 版)。

    版が None のものは名前だけ、git の URL のものはコミットで突き合わせる。"""
    outside: set[tuple[str, str | None]] = set()
    local: set[tuple[str, str]] = set()
    if lock["kind"] == "uv":
        for p in tomllib.loads(text).get("package", []):
            source, item = p.get("source", {}), (p.get("name", ""), p.get("version", ""))
            if LOCAL_SOURCES & set(source):
                local.add(item)
            else:
                outside.add((item[0], item[1] or None) if "git" in source else item)
    elif lock["kind"] == "pnpm":
        section = re.search(r"(?m)^packages:[ \t]*\n((?:[ \t].*(?:\n|\Z)|\n)*)", text)
        entries = re.findall(r"(?m)^  (\S.*?):[ \t]*(?:\{\})?$((?:\n(?:    .*)?)*)", section.group(1)) if section else []
        for key, body in entries:
            name, version = split_pnpm(key.strip("'\""))
            if version.startswith(("link:", "file:")) and not version.endswith(ARCHIVES):
                local.add((name, version))
            elif COMMIT.search(version) or not (":" in version or "/" in version):
                outside.add((name, version))
            else:
                # tarball のキーは URL・パスなので、中の版で突き合わせる（同じ名前の別の版と取り違えない）。
                inner = re.search(r"(?m)^    version: ['\"]?([^'\"\s]+)", body)
                outside.add((name, inner.group(1) if inner else version))
    else:
        outside = pom_dependencies(text)
    return outside, local


def split_pnpm(key: str) -> tuple[str, str]:
    """`@scope/name@版`（版が URL なら @ を含み得る）→ 先頭の @ を除いた最初の @ で分ける。"""
    at = key.find("@", 1)
    return (key, "") if at < 0 else (key[:at], key[at + 1:])


def pom_dependencies(text: str) -> set[tuple[str, str | None]]:
    """pom.xml に直接書かれた依存の (`groupId:artifactId`, 版)。版が dependencyManagement にも無ければ None。

    OSV-Scanner（--no-resolve）は、親から継いだ依存と profile の中を見ず、同じ名前の依存は 1 つにまとめる。
    使われていたら、調べ漏れを「0 件」にしないよう Broken にする。"""
    try:
        root = ET.fromstring(text)
    except ET.ParseError as e:
        raise Broken(f"pom.xml を読めない: {e}") from e
    for el in root.iter():
        el.tag = str(el.tag).rsplit("}", 1)[-1]
    if root.find("parent") is not None or root.find("profiles") is not None:
        raise Broken("pom.xml の <parent> と <profiles> は調べられない（依存と版をこの pom.xml に直接書く）")
    props = {el.tag: (el.text or "").strip() for el in root.iterfind("properties/*")}
    props["project.groupId"] = (root.findtext("groupId") or "").strip()

    def value(dep: ET.Element, tag: str) -> str:
        out = (dep.findtext(tag) or "").strip()
        for _ in range(5):  # プロパティがプロパティを指すことがある
            out = re.sub(r"\$\{([^}]+)\}", lambda m: props.get(m.group(1), m.group(0)), out)
        return out

    def pinned(dep: ET.Element) -> tuple[str, str]:
        name, version = f"{value(dep, 'groupId')}:{value(dep, 'artifactId')}", value(dep, "version")
        if re.search(r"[\[\](),]", version) or version in ("LATEST", "RELEASE"):
            raise Broken(f"pom.xml の {name} の版が固定されていない（{version}）。実際に使う版を調べられないので、1 つの版を書く")
        return name, version

    managed = dict(pinned(dep) for dep in root.iterfind("dependencyManagement/dependencies/dependency"))
    versions: dict[str, str] = {}
    for dep in root.iterfind("dependencies/dependency"):
        name, version = pinned(dep)
        version = version or managed.get(name, "")
        if versions.setdefault(name, version) != version:
            raise Broken(f"pom.xml に {name} が違う版で 2 回書かれている（片方しか調べられない）")
    return {(name, version or None) for name, version in versions.items()}


def examine(lock: dict, packages: list[dict], path: Path) -> tuple[list[dict], list[str]]:
    """OSV-Scanner の結果をロックファイルと突き合わせる → (照会した部品, 照会できなかった部品の名前)。

    版が無い部品は結果に並んでも照会されず、版を解決できない Maven の依存は結果にも出ない。どちらもそのまま数えると
    「調べて 0 件」に見える。リポジトリの中の部品は外すが、同じ名前・同じ版を外からも取るなら残す。"""
    outside, local = declared(lock, path.read_text(encoding="utf-8"))
    queried, unknown, seen, commits = [], [], set(), set()
    for p in packages:
        info = p["package"]
        item = (info.get("name", ""), info.get("version", ""))
        if item in local and item not in outside or item[1].startswith(("link:", "file:")):
            continue
        if not info.get("commit") and (not all(item) or "${" in item[1]):
            unknown.append(item[0] or "（名前なし）")
            continue
        queried.append(p)
        seen |= {item, (item[0], None)}
        commits |= {info["commit"]} if info.get("commit") else set()

    def found(name: str, version: str | None) -> bool:
        if version and COMMIT.search(version) and (":" in version or "/" in version):
            # git の部品は、結果では名前がリポジトリの URL になる。コミットで見分ける。
            return any(c in version for c in commits)
        return (name, version) in seen

    unknown += [name or "（名前なし）" for name, version in outside if not found(name, version)]
    return queried, sorted(set(unknown))


def checked(lock: dict, packages: list[dict], path: Path) -> list[dict]:
    """照会した部品。照会できないものが 1 つでもあれば Broken。"""
    queried, unknown = examine(lock, packages, path)
    if unknown or not queried:
        why = f"脆弱性を照会できない部品がある（版か名前が決まらない）: {', '.join(unknown[:20])}" if unknown else "照会できる部品が無い"
        raise Broken(f"{lock['path']}: {why}")
    return queried


# ---- 脆弱性の整理 ----

def normalize(kind: str, name: str) -> str:
    return re.sub(r"[-_.]+", "-", name).lower() if kind == "uv" else name


def severity(group: dict, vulns: list[dict]) -> str:
    rated = [str((v.get("database_specific") or {}).get("severity", "")).upper() for v in vulns]
    rated = [r for r in rated if r in SEVERITIES[1:]]
    if rated:
        return max(rated, key=SEVERITIES.index)
    if any(str(i).startswith("MAL-") for i in group.get("ids", [])):
        return "CRITICAL"  # 悪意のある部品。点数は付かない。
    try:
        score = float(group.get("max_severity") or 0)
    except ValueError:
        score = 0.0
    if score <= 0:
        return "UNKNOWN"
    return "CRITICAL" if score >= 9 else "HIGH" if score >= 7 else "MODERATE" if score >= 4 else "LOW"


def version_key(version: str) -> tuple:
    """版の大小（表示する「直った版」を選ぶだけなので簡易。判定には使わない）。"""
    m = re.match(r"v?(\d+(?:\.\d+)*)(.*)", version.strip())
    if not m:
        return ((), 0, version)
    release = [int(n) for n in m.group(1).split(".")]
    while release and release[-1] == 0:
        release.pop()
    pre = re.match(r"[-._]?(a|b|c|rc|alpha|beta|dev|pre|preview|canary|snapshot|m)[-._]?\d*", m.group(2), re.I)
    return (tuple(release), -1 if pre else 0, m.group(2))


def fixed_version(kind: str, name: str, version: str, vulns: list[dict]) -> str | None:
    """今の版を含む範囲の、直った版。複数の記録があれば GHSA を先に見る。分からなければ None。"""
    current = version_key(version)
    for vuln in sorted(vulns, key=lambda v: not str(v.get("id", "")).startswith("GHSA-")):
        candidates = []
        for affected in vuln.get("affected") or []:
            if normalize(kind, (affected.get("package") or {}).get("name", "")) != normalize(kind, name):
                continue
            for r in affected.get("ranges") or []:
                if r.get("type") not in ("SEMVER", "ECOSYSTEM"):
                    continue
                introduced = None
                for event in r.get("events") or []:
                    if "introduced" in event:
                        introduced = event["introduced"]
                    elif "fixed" in event and introduced is not None:
                        if version_key(introduced) <= current < version_key(event["fixed"]):
                            candidates.append(event["fixed"])
                        introduced = None
        if candidates:
            return min(candidates, key=version_key)
    return None


def uv_production(text: str) -> set[str]:
    """uv.lock で、開発用のグループを除いた依存から届く部品の名前。"""
    by_name: dict[str, list[dict]] = {}
    roots = []
    for p in tomllib.loads(text).get("package", []):
        by_name.setdefault(p["name"], []).append(p)
        if {"virtual", "editable"} & set(p.get("source", {})):
            roots.append(p["name"])
    seen: set[tuple[str, str]] = set()
    # (名前, extra)。extra が空の組は、その部品のふつうの依存を表す。
    queue = [(n, e) for n in roots for p in by_name[n] for e in ("", *p.get("optional-dependencies", {}))]
    while queue:
        item = queue.pop()
        if item in seen:
            continue
        seen.add(item)
        name, extra = item
        for p in by_name.get(name, []):
            deps = p.get("optional-dependencies", {}).get(extra, []) if extra else p.get("dependencies", [])
            for d in deps:
                queue += [(d["name"], e) for e in ("", *d.get("extra", []))]
    return {name for name, _ in seen}


def usage(lock: dict, package: dict, production: set[str] | None) -> str:
    groups = set(package.get("dependency_groups") or [])
    if lock["kind"] == "pnpm" and groups == {"dev"} or lock["kind"] == "maven" and groups == {"test"}:
        return "開発・テストだけ"
    if production is not None and package["package"]["name"] not in production:
        return "開発・テストだけ"
    if lock["kind"] == "maven" and "provided" in groups:
        return f"{lock['usage']}（Keycloak が持つ部品）"
    return lock["usage"]


def collect(lock: dict, packages: list[dict], uv_text: str | None = None) -> list[dict]:
    """1 つのロックファイルの部品 → 脆弱性の一覧（同じ脆弱性の別名は 1 件にまとめる）。"""
    production = uv_production(uv_text) if uv_text is not None else None
    out = []
    for p in packages:
        vulns = {v["id"]: v for v in p.get("vulnerabilities") or []}
        for group in p.get("groups") or []:
            members = [vulns[i] for i in group["ids"] if i in vulns]
            if members and all(v.get("withdrawn") for v in members):
                continue
            names = list(dict.fromkeys([*group["ids"], *(group.get("aliases") or [])]))
            out.append({
                "lock": lock["path"],
                "kind": lock["kind"],
                "package": p["package"]["name"],
                "version": p["package"]["version"],
                "id": next((i for i in names if i.startswith("GHSA-")), names[0]),
                "names": names,
                "severity": severity(group, members),
                "fixed": fixed_version(lock["kind"], p["package"]["name"], p["package"]["version"], members),
                "usage": usage(lock, p, production),
            })
    return out


def is_high(f: dict) -> bool:
    return SEVERITIES.index(f["severity"]) >= SEVERITIES.index("HIGH")


def is_ignored(f: dict, ignores: list[dict], today: datetime.date) -> bool:
    return any(e["id"] in f["names"] and f["lock"] in e["locks"] and today <= e["review_by"]
               and normalize(f["kind"], e["package"]) == normalize(f["kind"], f["package"]) for e in ignores)


def identities(f: dict) -> set[tuple[str, str, str]]:
    """同じ脆弱性かどうかの見分け。版は入れない（版を上げても残った脆弱性を「増えた」にしない）。"""
    return {(f["lock"], f["package"], name) for name in f["names"]}


def added(head: list[dict], base: list[dict]) -> list[dict]:
    known = set().union(*(identities(f) for f in base))
    return [f for f in head if not identities(f) & known]


# ---- 表示 ----

def md(text: str) -> str:
    """表のセルのコード表記に入れる文字列。部品の名前は外から来る（`@scope/name` が人への通知にもなる）。"""
    return "`" + " ".join(str(text).replace("`", "").replace("|", "\\|").split()) + "`"


def link(vuln_id: str) -> str:
    return f"[{vuln_id}](https://osv.dev/vulnerability/{vuln_id})" if re.fullmatch(r"[A-Za-z0-9-]+", vuln_id) else md(vuln_id)


def rows(findings: list[dict]) -> list[dict]:
    """部品・版・ロックファイルごとに 1 行へまとめる。重大が多い順。"""
    grouped: dict[tuple, list[dict]] = {}
    for f in findings:
        grouped.setdefault((f["lock"], f["package"], f["version"], f["usage"]), []).append(f)
    out = []
    for (lock, package, version, used), items in grouped.items():
        fixes = [i["fixed"] for i in items if i["fixed"]]
        unfixed = len(items) - len(fixes)
        fixed = md(max(fixes, key=version_key)) if fixes else "分からない"
        if fixes and unfixed:
            fixed += f"（{unfixed} 件は直った版が分からない）"
        counts = {s: sum(i["severity"] == s for i in items) for s in ("CRITICAL", "HIGH")}
        out.append({
            "order": (-counts["CRITICAL"], -counts["HIGH"], lock, package, version),
            "cells": [md(package), md(version), fixed, md(lock), used,
                      "・".join(f"{SEVERITY_JA[s]} {n}" for s, n in counts.items() if n),
                      " ".join(link(i) for i in sorted({i["id"] for i in items}))],
        })
    return sorted(out, key=lambda r: r["order"])


TABLE_HEAD = ["| 部品 | 今の版 | 直った版 | ロックファイル | 使う所 | 件数 | 番号 |", "|---|---|---|---|---|---|---|"]


def table(findings: list[dict], limit: int = BODY_LIMIT) -> list[str]:
    out, size = list(TABLE_HEAD), 0
    lines = ["| " + " | ".join(r["cells"]) + " |" for r in rows(findings)]
    for n, line in enumerate(lines):
        size += len(line) + 1
        if size > limit:
            return [*out, "", f"（長いので切った。ほか {len(lines) - n} 行は実行のまとめを見る）"]
        out.append(line)
    return out


def summary(locks: list[dict], packages: dict[str, int], findings: list[dict] | None, skipped: list[dict],
            new: list[dict] | None = None) -> str:
    """ロックファイルごとの件数。findings が None なら脆弱性は調べられていない（0 と書かない）。"""
    head = ["ロックファイル", "部品", "high 以上"] + (["うち増えた分"] if new is not None else []) + ["除外", "high 未満", "重大度不明"]
    out = ["### npm・Python・Java の依存の脆弱性", "", "| " + " | ".join(head) + " |", "|" + "---|" * len(head)]
    for lock in locks:
        path = lock["path"]
        cells = [md(path), str(packages.get(path, "未確認"))]
        if findings is None:
            cells += ["未確認"] * (len(head) - 2)
        else:
            mine = [f for f in findings if f["lock"] == path]
            cells.append(str(sum(map(is_high, mine))))
            if new is not None:
                cells.append(str(sum(f["lock"] == path for f in new)))
            cells += [str(sum(f["lock"] == path for f in skipped)),
                      str(sum(not is_high(f) and f["severity"] != "UNKNOWN" for f in mine)),
                      str(sum(f["severity"] == "UNKNOWN" for f in mine))]
        out.append("| " + " | ".join(cells) + " |")
    return "\n".join(out) + "\n"


HOW_TO = {
    "pnpm": ["### pnpm", "",
             "1. ロックファイルのあるディレクトリで `pnpm why <部品>` を実行し、直接の依存か、どの親が連れてくるかを見る",
             "2. 直接の依存は `pnpm update <部品>@<直った版>`。推移依存は親を上げる。届かなければ `pnpm.overrides` で版を指定する",
             "3. `pnpm install --frozen-lockfile` と、そのディレクトリの lint・テスト・ビルドを流す"],
    "uv": ["### uv", "",
           "1. ロックファイルのあるディレクトリで `uv tree --invert --package <部品>` を実行し、どの親が連れてくるかを見る",
           "2. `uv lock --upgrade-package <部品>==<直った版>` で上げる。親の制約で届かなければ親も `--upgrade-package` に足す",
           "3. `uv sync --frozen` と、そのディレクトリの lint・テストを流す"],
    "maven": ["### Maven", "",
              "1. `pom.xml` の版（Keycloak の部品は `keycloak.version`）を直った版以上にする",
              "2. Keycloak の部品は、`deploy/keycloak/Dockerfile` の `KEYCLOAK_VERSION` も同じ版にする（ずれると検査が落ちる）",
              "3. `pom.xml` のあるディレクトリで `mvn verify` を流す"],
}


def footer() -> list[str]:
    return ["", f"すぐに直せない分は、`{CONFIG}` に reason と review_by を付けて除外する。",
            "ロックファイルを変えた PR では `deps-audit` ジョブが同じ検査をする（増えた分だけで止める）。"
            "減ったかは、そのジョブのまとめの件数で確かめられる。"]


def meta(run_url: str, sha: str) -> list[str]:
    return ([f"- 実行: {run_url}"] if run_url else []) + ([f"- コミット: `{sha}`"] if sha else [])


def issue_body(findings: list[dict], expired: list[dict], run_url: str, sha: str) -> str:
    critical = sum(f["severity"] == "CRITICAL" for f in findings)
    out = [f"main の npm・Python・Java の依存に、high 以上の脆弱性が {len(findings)} 件ある（うち重大 {critical} 件）。",
           "件数は、部品・版・ロックファイルごとに数えた延べ数。「使う所」は、ロックファイルに書かれた依存の種類で分けただけ。", "", *meta(run_url, sha), ""]
    if expired:
        out += ["## 見直す日を過ぎた除外", "",
                f"除外はもう効いていない。直すか、見直して `{CONFIG}` の日付を改める（直っていれば除外を消す）。", ""]
        out += [f"- {link(e['id'])} {md(e['package'])}（見直す日 {e['review_by']}）" for e in expired] + [""]
    tail: list[str] = []
    if findings:
        tail = ["", "## 直し方", ""]
        for kind in KINDS:
            if any(f["kind"] == kind for f in findings):
                tail += [*HOW_TO[kind], ""]
    tail += footer()
    if findings:
        # 後から付ける状態の印（1 つの名前につき 9 文字）の分も空けておく。
        marks = 9 * sum(len(f["names"]) for f in findings)
        room = BODY_LIMIT - len("\n".join(out + tail)) - marks - 500
        out += ["## 見つかった脆弱性", "", *table(findings, room)]
    return "\n".join(out + tail) + "\n"


def broken_body(message: str, run_url: str, sha: str) -> str:
    return "\n".join(["main の npm・Python・Java の依存の検査が、最後まで動かなかった。脆弱性の有無は分からない。", "",
                      *meta(run_url, sha), "", "```", message.replace("```", "'''")[:4000], "```", *footer()]) + "\n"


# ---- 状態（前回から増えたか）----

def digest(*parts: str) -> str:
    return hashlib.sha256("\0".join(parts).encode()).hexdigest()[:8]


def finding_digests(f: dict) -> list[str]:
    return sorted(digest(*i) for i in identities(f))


def read_state(body: str) -> set[str]:
    m = STATE.search(body or "")
    return set(filter(None, m.group(1).split(","))) if m else set()


def with_state(body: str, keys: set[str]) -> str:
    mark = f"<!-- deps-audit:state {','.join(sorted(keys))} -->"
    return STATE.sub(mark, body) if STATE.search(body) else f"{body.rstrip()}\n\n{mark}\n"


def plan_issue(existing: str | None, body: str, state: dict) -> dict:
    """起票の判断（通信しない）。existing は開いている Issue の本文（無ければ None）。

    state["items"] は 1 件ごとの印の一覧（別名の分だけある）。complete が False なら全部は調べられていないので、
    前回の印を残す（消すと、直った次の日に全部が「増えた」に見える）。"""
    current = {k for item in state["items"] for k in item}
    if existing is None:
        return {"create": with_state(body, current) if state["items"] else None, "comment": None, "edit": None}
    known = read_state(existing)
    new = [item for item in state["items"] if not set(item) & known]
    edited = with_state(existing, current if state["complete"] else current | known)
    return {"create": None, "comment": f"前回から {len(new)} 件増えた。いまの全部を載せる。\n\n{body}" if new else None,
            "edit": edited if edited != existing else None}


# ---- コマンド ----

def write(path: str | None, text: str, mode: str = "w") -> None:
    if path:
        with open(path, mode, encoding="utf-8") as fh:
            fh.write(text)


def git(root: Path, *args: str) -> subprocess.CompletedProcess:
    return subprocess.run(["git", *args], cwd=root, capture_output=True)


def uv_text(lock: dict, path: Path) -> str | None:
    return path.read_text(encoding="utf-8") if lock["kind"] == "uv" else None


def counts(root: Path, locks: list[dict], packages: dict[str, list[dict]]) -> dict[str, int]:
    return {lock["path"]: len(checked(lock, packages[lock["path"]], root / lock["path"])) for lock in locks if lock["path"] in packages}


def report_broken(args: argparse.Namespace, e: Exception) -> str:
    """想定外の例外も「壊れている」にする（Python の既定の終了コード 1 は「見つかった」と区別できない）。"""
    message = str(e) if isinstance(e, Broken) else "".join(traceback.format_exception(e))
    write(args.summary, f"### npm・Python・Java の依存の脆弱性\n\n検査が最後まで動かなかった。\n\n```\n{message}\n```\n", "a")
    print(f"::error::検査が最後まで動かなかった\n{message}")
    return message


def cmd_daily(args: argparse.Namespace) -> int:
    try:
        return daily(args)
    except Exception as e:  # noqa: BLE001
        message = report_broken(args, e)
        write(args.body, broken_body(message, args.run_url, args.sha))
        write(args.state, json.dumps({"complete": False, "items": [[digest("broken")]]}))
        return BROKEN


def daily(args: argparse.Namespace) -> int:
    root = Path(args.root)
    today = args.today
    locks, ignores = load_config(root / CONFIG)
    check_keycloak_version(root, locks)
    try:
        result = scan(args.scanner, {root / lock["path"]: lock["path"] for lock in locks})
    except Unavailable as e:
        write(args.summary, summary(locks, counts(root, locks, e.packages), None, []) + "\n調べる先のサービスに届かず、脆弱性の有無は確かめられなかった。\n", "a")
        print(f"::error::調べる先のサービスに届かない。脆弱性の有無は確かめられなかった\n{e}")
        return UNAVAILABLE
    for lock in locks:
        result[lock["path"]] = checked(lock, result[lock["path"]], root / lock["path"])
    findings = [f for lock in locks for f in collect(lock, result[lock["path"]], uv_text(lock, root / lock["path"]))]
    skipped = [f for f in findings if is_high(f) and is_ignored(f, ignores, today)]
    kept = [f for f in findings if f not in skipped]
    high = [f for f in kept if is_high(f)]
    expired = [e for e in ignores if today > e["review_by"]]
    text = summary(locks, {name: len(p) for name, p in result.items()}, kept, skipped)
    print(text)
    write(args.summary, text, "a")
    if not high and not expired:
        # Issue が開いたままなら、印を空にする（残すと、次に同じものが出たときに「増えた」と分からない）。
        write(args.body, "")
        write(args.state, json.dumps({"complete": True, "items": []}))
        return OK
    body = issue_body(high, expired, args.run_url, args.sha)
    write(args.summary, "\n---\n\n" + body, "a")
    write(args.body, body)
    items = [finding_digests(f) for f in high]
    items += [[digest("expired", e["id"], e["package"], str(e["review_by"]))] for e in expired]
    # 同じ脆弱性が別の版にもあるときは同じ印になる。1 件に数える。
    write(args.state, json.dumps({"complete": True, "items": [list(i) for i in dict.fromkeys(map(tuple, items))]}))
    print(f"::error::high 以上の脆弱性 {len(high)} 件・見直す日を過ぎた除外 {len(expired)} 件")
    return FOUND


def cmd_pr(args: argparse.Namespace) -> int:
    try:
        return pr(args)
    except Exception as e:  # noqa: BLE001
        report_broken(args, e)
        return BROKEN


def scan_with_base(scanner: str, files: dict[Path, str]) -> tuple[dict[str, list[dict]], set[str]]:
    """結果と、base 側だけが読めなかったロックファイル（main で壊れたものを直す PR）。"""
    try:
        return scan(scanner, files), set()
    except Broken as e:
        if not e.missing or not all(name.startswith("base:") for name in e.missing):
            raise
        rest = {path: name for path, name in files.items() if name not in e.missing}
        if e.empty:
            # 部品が無い base。head の部品は全部「増えた」になる。
            return {**scan(scanner, rest), **{name: [] for name in e.missing}}, set()
        return scan(scanner, rest), {name.removeprefix("base:") for name in e.missing}


def pr(args: argparse.Namespace) -> int:
    root = Path(args.root)
    locks, ignores = load_config(root / CONFIG)
    check_keycloak_version(root, locks)
    if git(root, "cat-file", "-e", f"{args.base}^{{commit}}").returncode != 0:
        raise Broken(f"比べる先のコミットが無い: {args.base}")
    with tempfile.TemporaryDirectory() as tmp:
        files = {root / lock["path"]: lock["path"] for lock in locks}
        for lock in locks:
            # base に無いロックファイルは、中の脆弱性が全部「増えた」になる。
            shown = git(root, "show", f"{args.base}:{lock['path']}")
            if shown.returncode == 0:
                old = Path(tmp) / lock["path"]
                old.parent.mkdir(parents=True, exist_ok=True)
                old.write_bytes(shown.stdout)
                files[old] = f"base:{lock['path']}"
        # base と head を 1 回で調べる（間に脆弱性の情報が増えて、差が PR のせいに見えないように）。
        try:
            result, unreadable = scan_with_base(args.scanner, files)
        except Unavailable as e:
            text = summary(locks, counts(root, locks, e.packages), None, [])
            text += "\n調べる先のサービスに届かず、脆弱性の有無は確かめられなかった。PR は止めない（main は毎日の検査が見る）。\n"
            write(args.summary, text, "a")
            print(f"{text}\n::warning::調べる先のサービスに届かず、依存の脆弱性を確かめられなかった（PR は止めない）\n{e}")
            return OK
        # base 側で照会できなかった部品 (ロックファイル, 名前)。その部品だけは、増えたかを比べられない。
        unknown_in_base: set[tuple[str, str]] = set()
        for lock in locks:
            path = lock["path"]
            result[path] = checked(lock, result[path], root / path)
            if f"base:{path}" in result:
                try:
                    result[f"base:{path}"], names = examine(lock, result[f"base:{path}"], Path(tmp) / path)
                except Broken:
                    # 突き合わせはできないが、照会した結果はそのまま比較に使う（見えなかった分は「増えた」になる）。
                    pass
                else:
                    unknown_in_base |= {(path, name) for name in names}
    head = [f for lock in locks for f in collect(lock, result[lock["path"]], uv_text(lock, root / lock["path"]))]
    base = [f for lock in locks for f in collect(lock, result.get(f"base:{lock['path']}", []))]
    # base が読めなければ増えたかを比べられない。壊れたロックファイルを直す PR を止めないよう、警告だけにする。
    # 一部の部品だけが分からないときは、その部品に限る（同じファイルのほかの部品は比べる）。
    base += [f for f in head if f["lock"] in unreadable or (f["lock"], f["package"]) in unknown_in_base]
    skipped = [f for f in head if is_high(f) and is_ignored(f, ignores, args.today)]
    kept = [f for f in head if f not in skipped]
    new = added([f for f in kept if is_high(f)], base)
    text = summary(locks, {lock["path"]: len(result[lock["path"]]) for lock in locks}, kept, skipped, new)
    if new:
        text += "\n".join(["", "#### この PR で増えた high 以上の脆弱性", "", *table(new), "",
                           f"直った版に上げる。すぐに直せないなら、`{CONFIG}` に reason と review_by を付けて除外する。", ""])
    for path in sorted(unreadable):
        text += f"\n{md(path)} は base 側を読めず、増えたかを比べられなかった（止めない）。\n"
        print(f"::warning::{path} は base 側を読めず、増えたかを比べられなかった（止めない）")
    for path, name in sorted(unknown_in_base):
        text += f"\n{md(path)} の {md(name)} は base 側の版が分からず、増えたかを比べられなかった（止めない）。\n"
        print(f"::warning::{path} の {name} は base 側の版が分からず、増えたかを比べられなかった（止めない）")
    unknown = [f for f in added(kept, base) if f["severity"] == "UNKNOWN"]
    if unknown:
        text += "\n".join(["", "#### 重大度がまだ付いていないもの（止めない）", "",
                           *(f"- {md(f['package'])} {md(f['version'])} {link(f['id'])}" for f in unknown), ""])
        print(f"::warning::重大度がまだ付いていない脆弱性が {len(unknown)} 件増えた（止めない）")
    print(text)
    write(args.summary, text, "a")
    if new:
        print("手元での再現の手順は scripts/deps-audit.py の先頭にある")
        print(f"::error::この PR で high 以上の脆弱性が {len(new)} 件増えた")
        return FOUND
    return OK


def gh_api(*args: str, payload: dict | None = None):
    cmd = ["gh", "api", *args] + (["--input", "-"] if payload is not None else [])
    done = subprocess.run(cmd, input=json.dumps(payload) if payload is not None else None, capture_output=True, text=True)
    if done.returncode != 0:
        raise RuntimeError(f"gh api が失敗した: {' '.join(args)}\n{done.stderr}")
    return json.loads(done.stdout) if done.stdout.strip() else None


def cmd_issue(args: argparse.Namespace) -> int:
    body = Path(args.body).read_text(encoding="utf-8")
    state = json.loads(Path(args.state).read_text(encoding="utf-8"))
    repo = f"repos/{args.repo}"
    # 公開のリポジトリでは誰でも同じ題の Issue を立てられるので、この検査（bot）が立てたものだけを相手にする。
    pages = gh_api("--paginate", "--slurp", f"{repo}/issues?state=open&creator={BOT.replace('[', '%5B').replace(']', '%5D')}&per_page=100")
    same = [i for page in pages for i in page if i["title"] == TITLE and i["user"]["login"] == BOT and "pull_request" not in i]
    existing = min(same, key=lambda i: i["number"]) if same else None
    todo = plan_issue(existing["body"] or "" if existing else None, body, state)
    if existing is None and not todo["create"]:
        print("見つかったものも、開いている Issue も無い")
        return 0
    if todo["create"]:
        try:
            gh_api(f"{repo}/labels/{LABEL}")
        except RuntimeError:
            gh_api("-X", "POST", f"{repo}/labels", payload={"name": LABEL, "color": "0e8a16", "description": "依存の脆弱性"})
        made = gh_api("-X", "POST", f"{repo}/issues", payload={"title": TITLE, "body": todo["create"], "labels": [LABEL]})
        print(f"Issue を立てた: #{made['number']}")
        return 0
    # コメントを先に出す。後の更新が失敗しても、次の日に同じ分がもう一度出るだけで、抜けはしない。
    if todo["comment"]:
        gh_api("-X", "POST", f"{repo}/issues/{existing['number']}/comments", payload={"body": todo["comment"]})
        print(f"#{existing['number']} にコメントした")
    else:
        print(f"#{existing['number']} が開いていて、前回から増えていない。コメントしない")
    if todo["edit"]:
        gh_api("-X", "PATCH", f"{repo}/issues/{existing['number']}", payload={"body": todo["edit"]})
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(required=True)
    for name, func in (("daily", cmd_daily), ("pr", cmd_pr)):
        p = sub.add_parser(name)
        p.add_argument("--root", default=".")
        p.add_argument("--scanner", default="osv-scanner")
        p.add_argument("--summary", default=os.environ.get("GITHUB_STEP_SUMMARY"))
        p.add_argument("--today", type=datetime.date.fromisoformat, default=datetime.datetime.now(datetime.UTC).date())
        p.set_defaults(func=func)
        if name == "pr":
            p.add_argument("--base", required=True, help="比べる先のコミット")
        else:
            p.add_argument("--body", required=True, help="Issue の本文を書くファイル")
            p.add_argument("--state", required=True, help="issue に渡す状態（JSON）を書くファイル")
            p.add_argument("--run-url", default="")
            p.add_argument("--sha", default="")
    p = sub.add_parser("issue")
    p.add_argument("--body", required=True)
    p.add_argument("--state", required=True)
    p.add_argument("--repo", required=True)
    p.set_defaults(func=cmd_issue)
    args = parser.parse_args(argv)
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
