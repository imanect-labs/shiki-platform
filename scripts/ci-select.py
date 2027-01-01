#!/usr/bin/env python3
"""CI で回すジョブ・テストを、PR の変更ファイルから選ぶ（#921）。

関係ない変更で全テストを回さないための選択器。安全側に倒すのが原則で、判定できないものは全量にする。

  select         変更ファイル → 回すジョブ（rust / web / python / compose）と、Rust テストの対象パッケージ
                 （変更したクレート＋それに依存する全クレート）と、常に回す脅威テストを出す。
                 E2E は担当シナリオ対応表（ci/scenarios.toml・scripts/ci_scenarios.py）で spec を選ぶ（#922）。
  check          選択に使う表（対応表・ALWAYS_RUN）の更新忘れ・空振りを検査する（quality ジョブ）。
  diff-coverage  lcov と PR の差分から、変更した行のカバレッジを出して閾値で判定する
                 （PR は変更行で判定し、全体 80% のゲートは main で判定する・#921 の human 決定）。
  selection-gap  main の全量 run で落ちたテストが、その変更を PR として選んだときに選ばれていたかを突き合わせる
                 （選ばれていなければ選択漏れか flaky。ci.yml の selection-gap ジョブが Issue にする・#922）。
  coverage-retry coverage ジョブ（cargo test）で落ちたテストバイナリを 1 回回し直す準備（#1355）。
  flaky          再試行で通ったテストを Issue 候補にする（main の flaky-report ジョブ）。
  timings        main の全量 run の結果から、shard の割り当てに使う所要時間の表（ci/test-timings.json）を作り直す。

select は、E2E と coverage を shard に分ける matrix（e2e_matrix・coverage_matrix）も出す（scripts/ci_shards.py）。

依存は標準ライブラリのみ（changes ジョブに Rust ツールチェーンを入れない）。Cargo.toml は tomllib で読む。
ロジックの検査は scripts/test_ci_select.py（quality ジョブで回す）。
"""

from __future__ import annotations

import argparse
import functools
import json
import os
import re
import subprocess
import sys
import tomllib
import xml.etree.ElementTree as ET
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import ci_scenarios  # noqa: E402  (scripts/ 直下の兄弟モジュール)
import ci_shards  # noqa: E402
import fuzz_targets  # noqa: E402

# 変更されたら全量にするパス。依存グラフ・ツールチェーン・CI 自体・全テストが共有する入力
# （migrations は Postgres を使う全テストが流す）・compose（結合テストの実行環境）。
# Cargo.lock は含めない: 差分から実際に変わったパッケージを求め、それに依存するクレートだけを選ぶ
# （lock_changed_packages）。読めなければ全量。
FULL_TRIGGERS = (
    "Cargo.toml",
    "rust-toolchain.toml",
    "deny.toml",
    ".config/",
    ".cargo/",
    ".github/workflows/ci.yml",
    "scripts/ci-select.py",
    "scripts/ci_scenarios.py",
    "scripts/ci_shards.py",
    "vendor/",
    "migrations/",
    "deploy/compose/",
    # compose を使う全ジョブが前置きで呼ぶ（Docker Hub のミラー設定）。
    "scripts/ci-docker-hub-mirror.sh",
)

# crates/ の外にあって、クレートが include_str! でコンパイル・テストに取り込むファイル（パス接頭辞 → パッケージ）。
# web と Rust が同じ定義を読むもの（スライドのテーマカタログ・描画 CSS・web の依存の版）は、変えたら Rust 側も回す。
# 新しく include_str! で crates/ の外を読んだら、ここに足す（足さないと web だけの PR でその Rust テストが選ばれない）。
CROSS_TREE_INPUTS = (
    ("web/src/lib/slides/", "shiki-chat"),
    ("web/package.json", "shiki-chat"),
)

# 依存の定義。これを変えた PR では cargo-deny の advisories（脆弱性・yanked）も回してゲートにする。
# advisories は advisory DB・crates.io の yank という日々変わる外の情報で判定するので、依存を変えない PR と
# main の push では回さない（関係ない変更でマージの列を止めないため）。main は定期実行
# （.github/workflows/deps-advisories.yml）が見る。名前で当てるので、ワークスペース外の lock
# （crates/script-runtime/guest・crates/tabular/runner）・vendor/ のマニフェストも含む。
# Cargo の設定（.cargo/config.toml の [patch]・[source] の差し替え・paths）も、依存の解決を変えるので含める。
DEPS_FILE_NAMES = ("Cargo.lock", "Cargo.toml")
# ゲストの deny-advisories.toml は、ゲストの Cargo.lock の advisories だけに使う設定（除外をほかの lock に効かせない）。
GUEST_ADVISORIES_CONFIG = "crates/script-runtime/guest/deny-advisories.toml"
DEPS_FILES = ("deny.toml", GUEST_ADVISORIES_CONFIG)
DEPS_PREFIXES = (".cargo/",)

# CI の起動条件（ci.yml の paths-ignore）と同じ。選択の判断に使わない。最上位の *.md だけを外し、
# crates/ の下の .md はそのクレートの変更として扱う（include_str! でコンパイルに入るものがある・
# 例 crates/chat/src/worker/yui_guide.md）。
IGNORED_PREFIXES = ("docs/", ".claude/")

# Shiki Desktop（ルートの workspace の外・自分の Cargo.lock を持つ）と、その検査・ビルドのワークフロー。専用の desktop
# ジョブだけが見る。サーバーと Web のテストは読まないので選ばない。
DESKTOP_PREFIX = "desktop/"
DESKTOP_WORKFLOW = ".github/workflows/desktop.yml"

# fuzz（crates/*/fuzz・ルートの workspace の外）と、その一覧・実行スクリプト・ワークフロー。専用の fuzz ジョブだけが
# 見るので、workspace のテストは選ばない。一覧に無いクレートの fuzz/ は fuzz ジョブが見ないので、この扱いにしない。FUZZ_SHARED を変えたら、一覧のすべての対象を確かめる。
FUZZ_SHARED = (fuzz_targets.TABLE, "scripts/fuzz_targets.py", ".github/workflows/fuzz.yml")
FUZZ_TEST = "scripts/test_fuzz_targets.py"
# fuzz のビルドは、クレートのディレクトリから起動した cargo が親を辿って読む設定も使う。
FUZZ_CARGO_CONFIG = (".cargo/", "crates/.cargo/")
# libfuzzer-sys はルートの Cargo.lock に無く、そこからは依存を辿れない。版は fuzz の Cargo.toml が固定しているので、
# その直接の依存をここに書く（版を上げたら見直す）。
LIBFUZZER_DEPS = {"arbitrary", "cc"}

# querylint（SQL の構文木検査・#1418）の設定とベースライン。ci.yml の querylint ジョブが変更の選択に依らず
# 毎回回すので、ここが変わっても workspace のテストは選ばない。
QUERYLINT_FILES = ("ci/querylint.toml", "ci/querylint-baseline.json")

# パッケージ名は nextest の式・cargo の引数・GITHUB_OUTPUT に流すので、想定外の文字は通さない。
PACKAGE_NAME = re.compile(r"^[A-Za-z0-9_-]+$")

# 選択に関係なく毎回回す脅威テスト（パッケージ, テストバイナリ）。認可バイパス・テナント越境を
# 守る結合テストで、変更したクレートから依存を辿って届かない変更（設定・実行時の入力）でも落としたくない。
ALWAYS_RUN = (
    ("shiki-authz", "check"),
    ("shiki-authz", "retenant"),
    ("shiki-data", "policy_threat_it"),
    ("shiki-data", "authz_memo_it"),
    ("shiki-rag", "search_authz_it"),
    ("shiki-rag", "search_scope_it"),
    ("shiki-chat", "workspace_containment_it"),
    ("shiki-storage", "tenant_it"),
    ("shiki-sandbox-orchestrator", "tenant_isolation"),
    ("shiki-llm-gateway", "tenant_usage_it"),
)

# 名前が脅威テストらしい結合テスト（tests/*.rs）は、ALWAYS_RUN に載せるか、回さなくてよい理由を
# ALWAYS_RUN_EXEMPT に書く（check が落とす）。足したテストを ALWAYS_RUN に載せ忘れて、選択から黙って外れるのを防ぐ。
THREAT_TEST = re.compile(r"threat|tenant|authz|isolation|scope|containment|adversarial|egress")
ALWAYS_RUN_EXEMPT = {
    ("shiki-jtd", "adversarial_it"): "細工した入力への耐性。jtd を変えたときに依存から選ばれれば足りる",
    ("shiki-tabular", "runner_adversarial_it"): "tabular-runner ジョブが Rust・compose の変更で毎回回す",
    ("shiki-sandbox-orchestrator", "egress_it"): "SANDBOX_NETNS_IT のときだけ走る gated テスト（CI ではスキップ）",
}

DEP_TABLES = ("dependencies", "dev-dependencies", "build-dependencies")


def member_manifests(root: Path, workspace: dict) -> list[Path]:
    """ルートの Cargo.toml の workspace.members（glob）に当たり、workspace.exclude に無いクレートの Cargo.toml。

    `crates/*` だけを見ると、members に足した入れ子のクレート（crates/tabular/protocol）が外のクレートの変更として
    扱われ、選択からも検査からも外れる。"""
    excluded = {e.rstrip("/") for e in workspace.get("exclude", [])}
    found: set[Path] = set()
    for pattern in workspace.get("members", []):
        for manifest in root.glob(f"{pattern.rstrip('/')}/Cargo.toml"):
            if manifest.parent.relative_to(root).as_posix() not in excluded:
                found.add(manifest)
    return sorted(found)


def workspace_packages(root: Path) -> dict[str, dict]:
    """workspace の各パッケージ名 → {dir, deps}。deps は workspace 内の依存先パッケージ名（dev / build を含む）。"""
    root_manifest = tomllib.loads((root / "Cargo.toml").read_text())
    workspace = root_manifest.get("workspace", {})
    ws_deps = workspace.get("dependencies", {})
    members: dict[str, dict] = {}
    raw: dict[str, dict] = {}
    for manifest in member_manifests(root, workspace):
        data = tomllib.loads(manifest.read_text())
        name = data.get("package", {}).get("name")
        if not name:
            continue
        if not PACKAGE_NAME.match(name):
            raise ValueError(f"想定外のパッケージ名: {name!r}（{manifest}）")
        raw[name] = data
        members[name] = {"dir": manifest.parent.relative_to(root).as_posix(), "deps": set()}

    def resolve(key: str, spec) -> str:
        if isinstance(spec, dict):
            if spec.get("workspace"):
                ws = ws_deps.get(key, {})
                return ws.get("package", key) if isinstance(ws, dict) else key
            return spec.get("package", key)
        return key

    for name, data in raw.items():
        tables = [data.get(t, {}) for t in DEP_TABLES]
        for target in data.get("target", {}).values():
            tables += [target.get(t, {}) for t in DEP_TABLES]
        for table in tables:
            for key, spec in table.items():
                dep = resolve(key, spec)
                if dep in members and dep != name:
                    members[name]["deps"].add(dep)
    return members


def member_manifest_paths(members: dict[str, dict]) -> set[str]:
    """workspace のクレートの Cargo.toml（入れ子のクレート crates/tabular/protocol も含む）。"""
    return {f"{info['dir']}/Cargo.toml" for info in members.values()}


def reverse_closure(members: dict[str, dict], seeds: set[str]) -> set[str]:
    """seeds とそれに（推移的に）依存する全パッケージ。"""
    selected = set(seeds)
    changed = True
    while changed:
        changed = False
        for name, info in members.items():
            if name not in selected and info["deps"] & selected:
                selected.add(name)
                changed = True
    return selected


def owner(members: dict[str, dict], path: str) -> str | None:
    """path を含む最も深いパッケージ（crates/tabular/runner/… → shiki-tabular）。"""
    best = None
    for name, info in members.items():
        d = info["dir"] + "/"
        if path.startswith(d) and (best is None or len(d) > len(members[best]["dir"]) + 1):
            best = name
    return best


def is_ignored(path: str) -> bool:
    if path.startswith(IGNORED_PREFIXES):
        return True
    return "/" not in path and path.endswith(".md")


def is_desktop(path: str) -> bool:
    return path.startswith(DESKTOP_PREFIX) or path == DESKTOP_WORKFLOW


@functools.cache
def fuzz_dirs() -> tuple[str, ...]:
    """一覧に載っている対象のディレクトリ（crates/<名前>/fuzz/）。"""
    return tuple({f"{t.crate}/fuzz/" for t in fuzz_targets.load()})


def is_fuzz(path: str) -> bool:
    return path.startswith(fuzz_dirs()) or path in (*FUZZ_SHARED, FUZZ_TEST)


def parse_lock(text: str) -> dict[str, dict]:
    """Cargo.lock → {"名前 版": {"name", "id"（版・出所・checksum）, "deps"（依存先の名前）}}。"""
    data = tomllib.loads(text)
    out: dict[str, dict] = {}
    for pkg in data.get("package", []):
        key = f"{pkg['name']} {pkg['version']}"
        out[key] = {
            "name": pkg["name"],
            # 依存の一覧も比べる（workspace のクレートは版が 0.0.0 のまま依存だけが変わる）。
            "id": (pkg.get("version"), pkg.get("source"), pkg.get("checksum"),
                   tuple(sorted(pkg.get("dependencies", [])))),
            # 依存は "name" / "name version" / "name version (source)"。名前で辿る（同名の版違いは
            # まとめて扱うので選び過ぎるだけで、漏れはしない）。
            "deps": {d.split(" ")[0] for d in pkg.get("dependencies", [])},
        }
    return out


def lock_changed_users(old: str, new: str) -> set[str]:
    """Cargo.lock の差分で変わったパッケージと、それを（推移的に）使うパッケージの名前（外部のものも含む）。"""
    before, after = parse_lock(old), parse_lock(new)
    changed = {after[k]["name"] for k in after if k not in before or before[k]["id"] != after[k]["id"]}
    changed |= {before[k]["name"] for k in before if k not in after}
    users = set(changed)
    grew = True
    while grew:
        grew = False
        for pkg in after.values():
            if pkg["name"] not in users and pkg["deps"] & users:
                users.add(pkg["name"])
                grew = True
    return users


def lock_changed_packages(old: str, new: str, members: dict[str, dict]) -> set[str]:
    """Cargo.lock の差分で変わった依存を（推移的に）使う workspace クレート。"""
    return lock_changed_users(old, new) & set(members)


def select(members: dict[str, dict], files: list[str], full_run: bool = False,
           lock: tuple[str, str] | None = None, scenarios: "ci_scenarios.Scenarios | None" = None) -> dict:
    """lock は Cargo.lock の（base, head）の中身。Cargo.lock が変わったときだけ渡す。
    scenarios は E2E の担当シナリオ対応表。無ければ E2E は全部回す。"""
    files = [f for f in files if f and not is_ignored(f)]
    reasons: list[str] = []
    full = full_run
    if full_run:
        reasons.append("全量（main への push・マージキュー）")
    seeds: set[str] = set()
    lock_crates: set[str] = set()
    web = python = False
    for f in files:
        if any(f == t or (t.endswith("/") and f.startswith(t)) for t in FULL_TRIGGERS):
            full = True
            reasons.append(f"全量: {f}")
        elif is_fuzz(f):
            pass  # 専用の fuzz ジョブが回す（fuzz_crates）
        elif f == "Cargo.lock":
            try:
                if lock is None:
                    raise ValueError("Cargo.lock の中身が渡されていない")
                used = lock_changed_packages(lock[0], lock[1], members)
            except (ValueError, KeyError, tomllib.TOMLDecodeError) as e:
                full = True
                reasons.append(f"全量（Cargo.lock を読めない: {e}）")
            else:
                seeds |= used
                lock_crates |= used
                reasons.append(f"Cargo.lock: 変わった依存を使うクレート {len(used)} 件")
        elif re.fullmatch(r"crates/[^/]+/Cargo\.toml", f) or f in member_manifest_paths(members):
            # 依存・フィーチャの変更は、フィーチャ統合で依存を共有する他のクレートのビルドも変える。
            full = True
            reasons.append(f"全量（クレートの依存定義）: {f}")
        elif f.startswith("crates/"):
            pkg = owner(members, f)
            if pkg is None:
                full = True
                reasons.append(f"全量（どのクレートにも属さない）: {f}")
            else:
                seeds.add(pkg)
        elif f.startswith("web/"):
            web = True
            seeds |= {pkg for prefix, pkg in CROSS_TREE_INPUTS if f.startswith(prefix) and pkg in members}
        elif f.startswith("ingestion-worker/"):
            python = True
        elif f == ci_scenarios.TABLE:
            pass  # E2E の選び方だけが変わる（回すかどうかは他の変更で決まり、決まれば E2E を全部回す）
        elif f in QUERYLINT_FILES:
            pass  # querylint の設定とベースライン。専用の querylint ジョブが毎回回す（#1418）
        elif is_desktop(f):
            pass  # 専用の desktop ジョブが回す（desktop_changed）
        else:
            full = True
            reasons.append(f"全量（選択規則に無いパス）: {f}")

    rust = full or bool(seeds)
    packages = sorted(members) if full else sorted(reverse_closure(members, seeds))
    out = {
        "full": full,
        "rust": rust,
        # web の型は Rust 定義から生成する（gen:api）ので、Rust の変更でも web を回す。
        "web": full or web or rust,
        "python": full or python,
        # compose（smoke / E2E）は shiki-server と web の両方を載せる。
        "compose": full or web or rust,
        "packages": packages,
        "reasons": reasons,
    }
    out.update(select_e2e(members, files, out, lock_crates, scenarios))
    out["nextest_filter"] = nextest_filter(out)
    out["cargo_packages"] = " ".join(f"-p {p}" for p in packages)
    # 脅威テストは 1 回の `cargo llvm-cov --workspace --test …` で回す（パッケージごとに起動すると
    # 依存のフィーチャ集合が変わって計装ビルドがやり直しになる）。テスト名は workspace 内で一意。
    out["always_run_tests"] = " ".join(f"--test {t}" for _, t in ALWAYS_RUN)
    return out


def select_e2e(members: dict[str, dict], files: list[str], sel: dict, lock_crates: set[str],
               scenarios: "ci_scenarios.Scenarios | None") -> dict:
    """回す Playwright spec。e2e_args は playwright test の引数（空なら全部）。"""
    if not sel["compose"]:
        return {"e2e_all": False, "e2e": [], "e2e_args": "", "e2e_reasons": [], "unmapped": []}
    if sel["full"] or scenarios is None:
        why = "全量" if sel["full"] else "対応表なし"
        return {"e2e_all": True, "e2e": [], "e2e_args": "", "e2e_reasons": [f"E2E 全部（{why}）"], "unmapped": []}
    picked = scenarios.select(
        files,
        lock_crates,
        lambda path: owner(members, path),
        lambda crate: reverse_closure(members, {crate}),
    )
    # Playwright の引数はファイルパスに対する正規表現。名前は SPEC_NAME で検めてあり（英数字・`_`・`-`・`.`）、
    # 正規表現として意味を持つのは `.` だけ。
    args = "" if picked["all"] else " ".join("e2e/" + s.replace(".", r"\.") + "$" for s in picked["specs"])
    return {"e2e_all": picked["all"], "e2e": picked["specs"], "e2e_args": args,
            "e2e_reasons": picked["reasons"], "unmapped": picked["unmapped"]}


def nextest_filter(sel: dict) -> str:
    if sel["full"]:
        return "all()"
    # `=` は完全一致（式を組み立てるときは matcher の種類を明示する・nextest の filterset reference）。
    terms = [f"package(={p})" for p in sel["packages"]]
    terms += [f"binary_id(={p}::{t})" for p, t in ALWAYS_RUN]
    return " | ".join(terms)


# 利用者の git 設定（diff.noprefix・quotePath・外部 diff）に左右されない出力にする。
GIT_DIFF = ["git", "-c", "core.quotePath=false", "diff", "--no-ext-diff", "--no-textconv"]


def changed_files(base: str, head: str) -> list[str]:
    out = subprocess.run(
        [*GIT_DIFF, "--name-only", "--no-renames", base, head],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    return [line for line in out.splitlines() if line]


def git_show(rev: str, path: str) -> str:
    return subprocess.run(["git", "show", f"{rev}:{path}"], check=True, capture_output=True, text=True).stdout


def changed_lines(base: str, head: str) -> dict[str, set[int]]:
    """*.rs の追加・変更行（新しい側の行番号）。移動・改名は検出し、動かしただけの行は数えない。"""
    out = subprocess.run(
        [*GIT_DIFF, "--unified=0", "-M", "--src-prefix=a/", "--dst-prefix=b/", base, head, "--", "*.rs"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    return parse_changed_lines(out)


HUNK = re.compile(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@")


def parse_changed_lines(diff: str) -> dict[str, set[int]]:
    result: dict[str, set[int]] = {}
    current: str | None = None
    for line in diff.splitlines():
        if line.startswith("+++ "):
            # 空白を含むパスでは git が末尾にタブを付ける。
            target = line[4:].rstrip("\t")
            current = target[2:] if target.startswith("b/") else None
            continue
        m = HUNK.match(line)
        if m and current:
            start, count = int(m.group(1)), int(m.group(2) or "1")
            result.setdefault(current, set()).update(range(start, start + count))
    return result


def parse_lcov(text: str, root: str) -> dict[str, dict[int, int]]:
    """lcov → {リポジトリ相対パス: {行: 実行回数}}。"""
    result: dict[str, dict[int, int]] = {}
    current: dict[int, int] | None = None
    prefix = root.rstrip("/") + "/"
    for line in text.splitlines():
        if line.startswith("SF:"):
            path = line[3:]
            if path.startswith(prefix):
                path = path[len(prefix):]
            current = result.setdefault(path, {})
        elif line.startswith("DA:") and current is not None:
            no, hits = line[3:].split(",")[:2]
            current[int(no)] = current.get(int(no), 0) + int(hits)
        elif line == "end_of_record":
            current = None
    return result


def diff_coverage(lines: dict[str, set[int]], lcov: dict[str, dict[int, int]], ignore: str | None) -> dict:
    """変更行のうち実行可能な行（lcov に DA がある行）の何割が実行されたか。"""
    pattern = re.compile(ignore) if ignore else None
    files = []
    total = covered = 0
    for path in sorted(lines):
        if pattern and pattern.search(path):
            continue
        da = lcov.get(path)
        if not da:
            continue
        executable = sorted(n for n in lines[path] if n in da)
        if not executable:
            continue
        missed = [n for n in executable if da[n] == 0]
        total += len(executable)
        covered += len(executable) - len(missed)
        files.append({"path": path, "executable": len(executable), "missed": missed})
    percent = 100.0 if total == 0 else covered * 100.0 / total
    return {"total": total, "covered": covered, "percent": percent, "files": files}


def unmatched_sources(lines: dict[str, set[int]], lcov: dict[str, dict[int, int]], ignore: str | None,
                      members: dict[str, dict]) -> list[str]:
    """変更した src/*.rs のうち、属するクレートが lcov に 1 件も無いもの（無ければ空）。

    lcov と diff のパスが食い違う・選んだクレートが計測されていない、のどちらでも変更行が 1 行も数えられず
    「100% で合格」に倒れる。黙って通さないよう検出して落とす。ファイル単位では判定しない: 文字列定数だけの
    ファイルは実行可能な行が無く、正しく計測しても lcov に現れない（例 agent-core/src/tools/subagent_prompts.rs）。
    """
    pattern = re.compile(ignore) if ignore else None
    measured = {name for name, info in members.items()
                if any(path.startswith(info["dir"] + "/src/") for path in lcov)}
    missing = []
    for path in sorted(lines):
        if pattern and pattern.search(path):
            continue
        crate = next((name for name, info in members.items() if path.startswith(info["dir"] + "/src/")), None)
        if crate is not None and crate not in measured:
            missing.append(path)
    return missing


def md_code(text: str) -> str:
    """ファイル名を Markdown の表に安全に埋め込む（バッククォート・縦棒で表やコメントを崩さない）。"""
    return "`" + text.replace("`", "'").replace("|", "\\|") + "`"


def format_ranges(numbers: list[int]) -> str:
    ranges, start, prev = [], None, None
    for n in numbers:
        if start is None:
            start = prev = n
        elif n == prev + 1:
            prev = n
        else:
            ranges.append(f"{start}" if start == prev else f"{start}-{prev}")
            start = prev = n
    if start is not None:
        ranges.append(f"{start}" if start == prev else f"{start}-{prev}")
    return ", ".join(ranges)


def write_outputs(path: str | None, values: dict) -> None:
    lines = []
    for key, value in values.items():
        if isinstance(value, bool):
            value = "true" if value else "false"
        elif isinstance(value, list):
            value = " ".join(value)
        lines.append(f"{key}={value}")
    if path:
        with open(path, "a", encoding="utf-8") as fh:
            fh.write("\n".join(lines) + "\n")
    print("\n".join(lines))


def tracked_files(root: Path) -> list[str]:
    out = subprocess.run(["git", "-c", "core.quotePath=false", "ls-files", "-z"], cwd=root, check=True,
                         capture_output=True, text=True).stdout
    return [f for f in out.split("\0") if f]


def deps_changed(files: list[str]) -> bool:
    """依存の定義（Cargo.lock・Cargo.toml・deny.toml・.cargo/ の設定）を変えたか。cargo-deny の advisories を回すかの判定。

    desktop/ の依存は desktop ジョブが自分の設定で検査するので、ここでは数えない。fuzz クレートは配らず、自分の lock も
    持たない（ルートの Cargo.lock に合わせる）ので数えない。"""
    return any(f in DEPS_FILES or f.startswith(DEPS_PREFIXES) or f.rsplit("/", 1)[-1] in DEPS_FILE_NAMES
               for f in files if not is_desktop(f) and not is_fuzz(f))


def desktop_changed(files: list[str]) -> bool:
    """Windows・macOS のランナーでアプリを検査・ビルドする desktop ジョブを回すか。時間がかかるので、全量のときも
    差分だけで決める。"""
    return any(is_desktop(f) and not f.endswith(".md") for f in files)


def manifest_deps(data: dict) -> list[tuple[str, object]]:
    """Cargo.toml の依存（通常・dev・build と、target ごとのもの）の（書いてある名前, 指定）。"""
    return [item for table in [data, *data.get("target", {}).values()] for t in DEP_TABLES for item in table.get(t, {}).items()]


def path_dep(root: Path, base: str, spec) -> str | None:
    """パス依存のディレクトリ（リポジトリの根から）。base は path の起点。パス依存でなければ None。"""
    if not isinstance(spec, dict) or "path" not in spec:
        return None
    # relpath は両方を正規化するので、root の書き方（`.`・`crates/..`・絶対パス）で結果が変わらない。
    return Path(os.path.relpath(root / base / spec["path"], root)).as_posix()


def fuzz_crates(root: Path, members: dict[str, dict], targets: list, files: list[str],
                lock: tuple[str, str] | None = None, manifest: tuple[str, str] | None = None) -> list[str]:
    """fuzz ジョブが確かめるクレート（一覧の「クレート」）。対象のビルドに入るものが変わったときだけ選ぶ。

    desktop と同じく、時間がかかるので全量のときも差分だけで決める。lock・manifest はルートの Cargo.lock・Cargo.toml の
    （base, head）の中身で、変わったのに読めなければ None（そのときは選ぶ）。"""
    crates = list(dict.fromkeys(t.crate for t in targets))
    if any(f in FUZZ_SHARED or f.startswith(FUZZ_CARGO_CONFIG) for f in files):
        return crates
    by_dir = {info["dir"]: name for name, info in members.items()}
    locked = lock_changed_users(*lock) if lock else set()
    root_before, root_after = (tomllib.loads(t).get("workspace", {}) for t in manifest or ("", ""))
    workspace_deps = tomllib.loads((root / "Cargo.toml").read_text())["workspace"].get("dependencies", {})
    picked = []
    for crate in crates:
        harness = manifest_deps(tomllib.loads((root / crate / "fuzz/Cargo.toml").read_text()))
        paths = {path_dep(root, f"{crate}/fuzz", spec) for _, spec in harness} - {None}
        closure = {by_dir[crate]} | {by_dir[p] for p in paths if p in by_dir}
        inputs, inherited, sections = set(), set(), {"package"}
        while (grown := closure.union(*(members[n]["deps"] for n in closure))) != closure:
            closure = grown
        for name in closure:
            folder = members[name]["dir"]
            inputs.add(folder + "/")
            data = tomllib.loads((root / folder / "Cargo.toml").read_text())
            if data.get("lints", {}).get("workspace"):
                sections.add("lints")
            for key, spec in manifest_deps(data):
                if isinstance(spec, dict) and spec.get("workspace"):
                    inherited.add(key)
                    paths.add(path_dep(root, "", workspace_deps[key]))
                else:
                    paths.add(path_dep(root, folder, spec))
        for path in paths - {None}:
            # 所有フォークの中の依存は辿らず、フォーク（vendor/<名前>/）ごと入力とみなす。
            inputs.add("/".join(path.split("/")[:2] if path.startswith("vendor/") else [path]) + "/")
        names = {spec.get("package", key) if isinstance(spec, dict) else key for key, spec in harness}
        packages = closure | names | (LIBFUZZER_DEPS if "libfuzzer-sys" in names else set())
        if (
            any(f.startswith(tuple(inputs)) for f in files)
            or ("Cargo.lock" in files and (lock is None or packages & locked))
            or ("Cargo.toml" in files and (manifest is None or any(
                root_before.get(s) != root_after.get(s) for s in sections) or any(
                root_before.get("dependencies", {}).get(k) != root_after.get("dependencies", {}).get(k) for k in inherited)))
        ):
            picked.append(crate)
    return picked


def full_if_changed(files: list[str]) -> tuple[bool, list[str]]:
    """マージキュー用: 選択規則の対象になる変更が 1 つでもあれば全量、docs と fuzz だけなら全量にしない。

    PR では変更から選んで速く回し、取りこぼしはマージ前（マージキュー）の全量で止める。docs だけの変更まで
    全量にすると、キューの待ち時間が CI 1 回分（約 30 分）伸びるだけなので、選択と同じ無視規則で外す。fuzz だけの変更も、
    workspace のテストの結果を変えないので全量にしない（fuzz ジョブは差分から選ぶ）。
    """
    if any(not is_ignored(f) and not is_fuzz(f) for f in files):
        return True, []
    return False, files


def both_sides(args: argparse.Namespace, files: list[str], path: str) -> tuple[str, str] | None:
    """変わったファイルの（base, head）の中身。変わっていない・片側に無いときは None。"""
    if path not in files:
        return None
    try:
        return git_show(args.base, path), git_show(args.head, path)
    except subprocess.CalledProcessError:
        return None


def cmd_select(args: argparse.Namespace) -> int:
    root = Path(args.root)
    members = workspace_packages(root)
    files = [] if args.full else changed_files(args.base, args.head)
    # main の push（--full）は差分を見ないので false。マージキューは全量に倒す前の差分で判定し、base を取れずに
    # 差分を見られないとき（--full --deps）は、依存を変えたかを判断できないので回す。
    deps = args.deps or deps_changed(files)
    # deps と同じく、main の push では回さず（マージキューで済んでいる）、差分を見られないときは回す。
    desktop = args.deps or desktop_changed(files)
    lock = both_sides(args, files, "Cargo.lock")  # 片側に無い（追加・削除）なら None で、select が全量に倒す
    targets = fuzz_targets.load(root)
    fuzz = (list(dict.fromkeys(t.crate for t in targets)) if args.deps
            else fuzz_crates(root, members, targets, files, lock, both_sides(args, files, "Cargo.toml")))
    if args.full_if_changed and not args.full:
        args.full, files = full_if_changed(files)
    tracked = tracked_files(root)
    scenarios = ci_scenarios.Scenarios.from_repo(root, tracked)
    sel = select(members, files, full_run=args.full, lock=lock, scenarios=scenarios)
    sel["files"] = [f for f in files if not is_ignored(f)]
    sel["deps"] = deps
    sel["desktop"] = desktop
    sel["fuzz"] = fuzz
    sel.update(shard_matrices(root, members, tracked, sel))
    for reason in sel["reasons"] + sel["e2e_reasons"]:
        print(f"# {reason}", file=sys.stderr)
    write_outputs(
        args.github_output,
        {k: sel[k] for k in ("full", "rust", "web", "python", "compose", "deps", "desktop", "nextest_filter", "cargo_packages",
                             "always_run_tests", "e2e_args")},
    )
    # matrix は JSON 1 行で出す（ci.yml が fromJSON で strategy.matrix.include に渡す）。
    write_outputs(args.github_output, {k: json.dumps(sel[k], ensure_ascii=False, separators=(",", ":"))
                                       for k in ("e2e_matrix", "coverage_matrix", "fuzz")})
    if args.json:
        Path(args.json).write_text(json.dumps(sel, ensure_ascii=False, indent=1), encoding="utf-8")
    if args.github_output:
        # 対応表に無いため E2E を全部回した変更は、PR の画面に警告で出す（更新忘れに気づけるように）。
        for hole in sel["unmapped"]:
            print(f"::warning title=E2E の担当シナリオ対応表に無い::{hole} の変更で E2E を全部回した。"
                  f"{ci_scenarios.TABLE} に載せると必要な spec だけになる")
    if args.summary:
        with open(args.summary, "a", encoding="utf-8") as fh:
            fh.write("### テストの選択（scripts/ci-select.py）\n\n")
            fh.write(f"- 全量: {sel['full']}\n")
            for key in ("rust", "web", "python", "compose", "deps", "desktop", "fuzz"):
                fh.write(f"- {key}: {sel[key]}\n")
            if not sel["full"]:
                fh.write(f"- Rust の対象パッケージ（{len(sel['packages'])}）: {', '.join(sel['packages']) or 'なし'}\n")
            for reason in sel["reasons"][:20]:
                fh.write(f"- {reason}\n")
            fh.write(f"- coverage の shard: {len(sel['coverage_matrix'])}\n")
            if sel["compose"]:
                spec_list = "全部" if sel["e2e_all"] else f"{len(sel['e2e'])} 本: {', '.join(sel['e2e'])}"
                fh.write(f"\n#### E2E（{ci_scenarios.TABLE}）\n\n- 回す spec: {spec_list}\n")
                fh.write(f"- shard: {len(sel['e2e_matrix'])}（{ci_shards.TIMINGS} の所要で割り当て）\n")
                for reason in sel["e2e_reasons"][:20]:
                    fh.write(f"- {reason}\n")
                if sel["unmapped"]:
                    fh.write("\n**対応表に無いため E2E を全部回した**（載せると必要な spec だけになる）:\n\n")
                    fh.write("".join(f"- {md_code(h)}\n" for h in sel["unmapped"][:20]))
    return 0


def shard_matrices(root: Path, members: dict[str, dict], tracked: list[str], sel: dict) -> dict:
    """E2E と coverage を shard に分ける matrix（scripts/ci_shards.py）。回さないジョブにも 1 shard を出す
    （ジョブの if より先に strategy の fromJSON が評価されても壊れないように）。"""
    timings = ci_shards.load_timings(root)
    specs: list[str] = []
    if sel["compose"]:
        # 選んだ spec が無い（e2e_args が空）ときは、今までどおり全部回す（空の引数の playwright test と同じ）。
        specs = list(sel["e2e"]) if not sel["e2e_all"] and sel["e2e"] else ci_shards.e2e_specs(tracked)
    return {
        "e2e_matrix": ci_shards.e2e_matrix(specs, timings["e2e"]),
        "coverage_matrix": ci_shards.coverage_matrix(sel["full"], coverage_targets(root, members, sel),
                                                     timings["coverage"]),
    }


def coverage_targets(root: Path, members: dict[str, dict], sel: dict) -> list[str]:
    """coverage ジョブが回す結合テストの target。全量は workspace の全部、選択実行は選んだパッケージの結合テストと
    常に回す脅威テスト（ci.yml の 1 shard の経路が `-p …` と `--workspace --test …` で回すものと同じ集合）。"""
    if sel["full"]:
        return ci_shards.integration_tests(root, members)
    packages = [p for p in sel.get("packages", []) if p in members]
    if not packages:
        return []
    picked = set(ci_shards.integration_tests(root, {p: members[p] for p in packages}))
    return sorted(picked | {t for _, t in ALWAYS_RUN})


def always_run_errors(root: Path, members: dict[str, dict]) -> list[str]:
    """ALWAYS_RUN・ALWAYS_RUN_EXEMPT の空振りと、脅威テストらしい名前のテストの載せ忘れ。"""
    errors = []
    tests = {(name, t) for name, info in members.items() for t in ci_shards.crate_test_targets(root, info["dir"])}
    for key in ALWAYS_RUN:
        if key not in tests:
            errors.append(f"ALWAYS_RUN のテストが無い: {key[0]} の tests/{key[1]}.rs（改名・削除したら ALWAYS_RUN も直す）")
    for key in ALWAYS_RUN_EXEMPT:
        if key not in tests:
            errors.append(f"ALWAYS_RUN_EXEMPT のテストが無い: {key[0]} の tests/{key[1]}.rs")
    for key in sorted(tests):
        if THREAT_TEST.search(key[1]) and key not in ALWAYS_RUN and key not in ALWAYS_RUN_EXEMPT:
            errors.append(
                f"脅威テストらしい名前の結合テストが ALWAYS_RUN に無い: {members[key[0]]['dir']}/tests/{key[1]}.rs"
                "（scripts/ci-select.py の ALWAYS_RUN に足すか、回さなくてよい理由を ALWAYS_RUN_EXEMPT に書く）"
            )
    return errors


def cmd_check(args: argparse.Namespace) -> int:
    root = Path(args.root)
    members = workspace_packages(root)
    scenarios = ci_scenarios.Scenarios.from_repo(root, tracked_files(root))
    errors = scenarios.check(members, lambda crate: reverse_closure(members, {crate}))
    errors += always_run_errors(root, members)
    errors += duplicate_test_target_errors(root, members)
    for e in errors:
        print(f"::error title=テスト選択の表の更新漏れ::{e}")
    print(f"{len(errors)} 件の問題" if errors else "対応表・ALWAYS_RUN: 問題なし")
    return 1 if errors else 0


def duplicate_test_target_errors(root: Path, members: dict[str, dict]) -> list[str]:
    """結合テストの target 名の重複。coverage は `--workspace --test <名前>` で絞るので、同じ名前が 2 つのクレートに
    あると、選んでいないクレートのテストまで回る（shard に分けた選択実行・回し直し）。"""
    owners: dict[str, list[str]] = {}
    for name, info in sorted(members.items()):
        for test in ci_shards.crate_test_targets(root, info["dir"]):
            owners.setdefault(test, []).append(name)
    return [f"結合テストの target 名が workspace 内で重複している: {test}（{', '.join(pkgs)}）。"
            "coverage の `--workspace --test` が選んでいないクレートの分まで回すので、どちらかを改名する"
            for test, pkgs in sorted(owners.items()) if len(pkgs) > 1]


RERUN = re.compile(r"to rerun pass `-p (\S+)(?: --(test|lib|bin|doc|bench|example)(?: (\S+))?)?`")


def failed_rust_tests(junit_texts: list[str], cargo_logs: list[str]) -> set[tuple[str, str]]:
    """落ちた Rust テストの（パッケージ, テストバイナリ）。lib・doc はバイナリ名を空にする。

    nextest の JUnit（rust ジョブ）は failure を持つ testcase を数える（再試行で通った flaky は数えない）。
    cargo test のログ（coverage ジョブ）は「to rerun pass `-p X --test Y`」の行から取る。
    """
    failed = set()
    for text in junit_texts:
        try:
            root = ET.fromstring(text)
        except ET.ParseError as e:  # タイムアウトで途中まで書かれた JUnit など
            print(f"::warning::JUnit を読めない（突き合わせから外す）: {e}")
            continue
        for case in root.iter("testcase"):
            if case.find("failure") is not None or case.find("error") is not None:
                binary_id = case.get("classname", "")
                pkg, _, binary = binary_id.partition("::")
                failed.add((pkg, binary))
    for text in cargo_logs:
        for pkg, kind, name in RERUN.findall(text):
            failed.add((pkg, name if kind == "test" else ""))
    return failed


def coverage_only_unit_failures(junit_texts: list[str], cargo_logs: list[str]) -> set[tuple[str, str]]:
    """coverage ジョブ（cargo test のログ）でだけ落ちた lib・bin のテストの（パッケージ, ""）。

    failed_rust_tests は lib・bin を同じキー（パッケージ, ""）に畳むので、nextest（JUnit）で同じキーが落ちていれば
    除く（nextest の失敗を coverage の失敗で隠さない）。"""
    coverage = {(pkg, "") for text in cargo_logs for pkg, kind, _ in RERUN.findall(text) if kind in ("lib", "bin")}
    return coverage - failed_rust_tests(junit_texts, [])


def failed_e2e_specs(reports: list[str]) -> set[str]:
    """Playwright の JSON レポートで、再試行しても落ちた（unexpected）テストの spec。"""
    failed = set()

    def walk(suite: dict) -> None:
        for spec in suite.get("specs", []):
            if any(t.get("status") == "unexpected" for t in spec.get("tests", [])):
                # file は testDir（web/e2e）からの相対パス。
                failed.add((spec.get("file") or suite.get("file", "")).replace("\\", "/").rsplit("/", 1)[-1])
        for child in suite.get("suites", []):
            walk(child)

    for text in reports:
        for suite in json.loads(text).get("suites", []):
            walk(suite)
    return failed


def flaky_rust_tests(junit_texts: list[str]) -> list[str]:
    """nextest の JUnit で、落ちてから再試行で通った（flaky な）テスト。「<パッケージ>::<バイナリ> <テスト名>」。

    nextest は再試行で通ったテストに flakyFailure / flakyError を付ける。最後まで落ちたもの（failure）は
    selection-gap と通常の失敗が扱うので、ここでは数えない。
    """
    flaky = set()
    for text in junit_texts:
        try:
            root = ET.fromstring(text)
        except ET.ParseError as e:
            print(f"::warning::JUnit を読めない（flaky の集計から外す）: {e}")
            continue
        for case in root.iter("testcase"):
            if case.find("failure") is not None or case.find("error") is not None:
                continue
            if case.find("flakyFailure") is not None or case.find("flakyError") is not None:
                flaky.add(f"{case.get('classname', '')} {case.get('name', '')}".strip())
    return sorted(flaky)


def flaky_e2e_tests(reports: list[str]) -> list[str]:
    """Playwright の JSON レポートで、再試行で通った（status が flaky の）テスト。「E2E <spec> › <タイトル>」。"""
    flaky = set()

    def walk(suite: dict, titles: list[str]) -> None:
        here = titles + ([suite["title"]] if suite.get("title") and not suite["title"].endswith(".ts") else [])
        for spec in suite.get("specs", []):
            if any(t.get("status") == "flaky" for t in spec.get("tests", [])):
                file = (spec.get("file") or suite.get("file", "")).replace("\\", "/").rsplit("/", 1)[-1]
                flaky.add(" › ".join([f"E2E {file}", *here, spec.get("title", "")]))
        for child in suite.get("suites", []):
            walk(child, here)

    for text in reports:
        for suite in json.loads(text).get("suites", []):
            walk(suite, [])
    return sorted(flaky)


# `#[should_panic]` のテストは「test 名前 - should panic ... FAILED」と出る（注記は名前に含めない）。
FAILED_TEST = re.compile(r"^test (.+?)(?: - should panic)? \.\.\. FAILED$")
# coverage ジョブで再試行するテストバイナリの上限。これより多く落ちたら、たまたまではなく本物の故障とみて再試行しない。
RETRY_TARGET_LIMIT = 3


def cargo_failures(log: str) -> list[dict]:
    """cargo test のログから、落ちたテストバイナリごとの {package, kind, name, tests} を出す。

    cargo は落ちたバイナリの結果のすぐ後に「to rerun pass `-p X --test Y`」を出すので、
    それまでに見た「test 名前 ... FAILED」をそのバイナリの落ちたテストとする。
    """
    out: list[dict] = []
    pending: list[str] = []
    for raw in log.splitlines():
        line = raw.strip()
        m = FAILED_TEST.match(line)
        if m:
            pending.append(m.group(1))
            continue
        r = RERUN.search(line)
        if r:
            pkg, kind, name = r.groups()
            out.append({"package": pkg, "kind": kind or "", "name": name or "", "tests": pending})
            pending = []
    return out


def retry_args(failure: dict, full: bool) -> str:
    """落ちたバイナリだけを回し直す cargo の引数。

    full は `--workspace` で計装ビルドした run（全量と、coverage を shard に分けた選択実行）。その run では
    結合テスト（--test）とバイナリ（--bin）を `--workspace` のまま名前で絞る（`-p` にするとフィーチャ集合が変わって計装ビルドがやり直しになり、coverage の shard 1 で 4 分かかった）。
    lib・doc は名前で絞れないので `-p` にする。
    """
    if failure["kind"] in ("test", "bin") and full and failure["name"]:
        return f"--workspace --{failure['kind']} {failure['name']}"
    args = f"-p {failure['package']}"
    if failure["kind"]:
        args += f" --{failure['kind']}"
    if failure["name"]:
        args += f" {failure['name']}"
    return args


def merge_failures(failures: list[dict]) -> list[dict]:
    """同じバイナリ（パッケージ・種類・名前）の記録を 1 つにまとめる。落ちたテストの名前も重複なくまとめる。

    選択実行では、選んだパッケージのテストと常に回す脅威テストの両方に同じバイナリが入りうる。
    """
    merged: dict[tuple[str, str, str], dict] = {}
    for f in failures:
        key = (f["package"], f["kind"], f["name"])
        if key not in merged:
            merged[key] = {**f, "tests": []}
        merged[key]["tests"] += [t for t in f["tests"] if t not in merged[key]["tests"]]
    return list(merged.values())


def cmd_coverage_retry(args: argparse.Namespace) -> int:
    """coverage ジョブ（cargo test・再試行なし）で落ちたテストバイナリを、1 回だけ回し直すための準備（#1355）。

    rust ジョブの nextest（retries = 2）と同じ扱いにする。--log には落ちた cargo 呼出しのログを 1 つずつ渡す。
    --targets には 1 行 1 バイナリで「回し直す cargo の引数<TAB>通ったら flaky とするテスト<TAB>…」を書く
    （テストの名前は nextest の JUnit と同じ「<パッケージ>::<バイナリ> <テスト>」）。バイナリごとに持つのは、
    ほかのバイナリが回し直しでも落ちたときに、通ったものだけを flaky として記録するため。
    どれか 1 つのログから落ちたテストを読み取れない（ビルド失敗など）か、落ちたバイナリが多すぎるときは
    1 を返し、回し直させない（ほかの回し直しが通っても、読み取れなかった失敗が残るため）。
    """
    Path(args.targets).write_text("", encoding="utf-8")
    failures: list[dict] = []
    for log in args.log:
        found = cargo_failures(Path(log).read_text(encoding="utf-8", errors="replace"))
        if not found:
            print(f"{log}: 落ちたテストを読み取れない（ビルド失敗など）ので回し直さない")
            return 1
        failures += found
    failures = merge_failures(failures)
    if len(failures) > RETRY_TARGET_LIMIT:
        print(f"落ちたテストバイナリが {len(failures)} 個あり、上限 {RETRY_TARGET_LIMIT} を超えるので回し直さない")
        return 1
    lines = []
    for f in failures:
        binary = f"{f['package']}::{f['name']}" if f["kind"] == "test" and f["name"] else f["package"]
        names = [f"{binary} {t}" for t in f["tests"]] or [f"{binary} （テスト名を読み取れない）"]
        lines.append("\t".join([retry_args(f, args.full), *names]))
        print(f"回し直す: {retry_args(f, args.full)}")
    Path(args.targets).write_text("".join(f"{line}\n" for line in lines), encoding="utf-8")
    return 0


def cmd_flaky(args: argparse.Namespace) -> int:
    """main の run で再試行により通ったテストを、1 テスト 1 件の Issue 候補（JSON）にする。"""
    base = Path(args.dir)
    junit = [p.read_text(encoding="utf-8") for p in sorted(base.rglob("*.xml"))]
    reports = [p.read_text(encoding="utf-8") for p in sorted(base.rglob("e2e-results.json"))]
    # coverage ジョブが回し直しで通したテスト（ci.yml が cmd_coverage_retry の --targets から書く）。
    coverage = {line.strip() for p in sorted(base.rglob("coverage-flaky.txt"))
                for line in p.read_text(encoding="utf-8").splitlines() if line.strip()}
    tests = sorted(set(flaky_rust_tests(junit)) | coverage) + flaky_e2e_tests(reports)
    run = "{}/{}/actions/runs/{}".format(os.environ.get("GITHUB_SERVER_URL", ""), os.environ.get("GITHUB_REPOSITORY", ""),
                                         os.environ.get("GITHUB_RUN_ID", ""))
    issues = []
    for t in tests[: args.limit]:
        body = "\n".join([
            "main の run で、このテストは**一度落ちてから再試行で通りました**（CI は緑のまま）。"
            "nextest（retries = 2）・coverage ジョブ（落ちたバイナリを 1 回回し直す）・"
            "Playwright（CI で retries: 1）の再試行が吸収した flaky を、"
            "`scripts/ci-select.py flaky` が自動で記録しています。",
            "",
            f"- テスト: {md_code(t)}",
            f"- コミット: {os.environ.get('GITHUB_SHA', '?')}",
            f"- run: {run}",
            "",
            "同じテストが再び flaky になると、この Issue にコメントが足されます（回数が頻度の目安）。",
            "直すまでの間に隔離が要るなら、nextest は `.config/nextest.toml` の overrides、Playwright は `test.fixme` で理由を書いて外す。",
        ])
        issues.append({"title": f"flaky: {t}", "body": body + "\n"})
    if len(tests) > args.limit:
        print(f"::warning::flaky が {len(tests)} 件あり、先頭 {args.limit} 件だけ記録する")
    Path(args.output).write_text(json.dumps(issues, ensure_ascii=False, indent=1), encoding="utf-8")
    for t in tests:
        print(f"flaky: {t}")
    return 0


# ジョブ → それを回すかを決める選択結果のキー（ci.yml の各ジョブの if: と同じ）。
JOB_FLAGS = {
    "rust": "rust", "coverage": "rust", "data-strategies": "rust", "cargo-deny": "rust",
    "cargo-deny-advisories": "deps", "desktop": "desktop", "fuzz": "fuzz",
    "build-server": "compose", "compose-smoke": "compose", "web-e2e": "compose",
    "tabular-runner": ("rust", "compose"), "gen-api": ("web", "compose"),
    "web": "web", "python": "python",
}


def skipped_jobs(sel: dict, failed_jobs: list[str]) -> list[str]:
    """落ちたジョブのうち、sel ではジョブごと回らないもの（テスト単位の突き合わせができない分）。"""
    out = []
    for job in failed_jobs:
        keys = JOB_FLAGS.get(job)
        if keys is None:
            continue
        keys = (keys,) if isinstance(keys, str) else keys
        if not any(sel.get(k, False) for k in keys):
            out.append(job)
    return out


def selection_gap(sel: dict, rust_failed: set[tuple[str, str]], e2e_failed: set[str],
                  failed_jobs: list[str] = (), coverage_units: set[tuple[str, str]] = frozenset()) -> dict:
    """落ちたテスト・ジョブのうち、sel（その変更を PR として選んだ結果）で選ばれていなかったもの。

    coverage_units は coverage ジョブでだけ落ちた lib・bin のテストのキー（coverage_only_unit_failures）。"""

    # coverage を shard に分けた選択実行では、shard 1 が workspace 全体のユニットテスト（`--workspace --lib --bins`）を
    # 回す（scripts/ci_shards.py の coverage_matrix）。選んでいないクレートの lib・bin も PR の coverage では回るので、
    # coverage で落ちたものに限って選ばれていたとみなす。nextest（rust ジョブ）だけで落ちたものは、実行の条件
    # （`--all-features`・テストごとのプロセス）が違い PR の coverage で落ちるとは限らないので、そのまま突き合わせる。
    split = len(sel.get("coverage_matrix", [])) > 1

    def rust_selected(pkg: str, binary: str) -> bool:
        unit_in_coverage = split and (pkg, binary) in coverage_units
        return sel["full"] or pkg in sel["packages"] or (pkg, binary) in ALWAYS_RUN or unit_in_coverage

    def e2e_selected(spec: str) -> bool:
        return sel["full"] or sel.get("e2e_all", False) or spec in sel.get("e2e", [])

    def label(pkg: str, binary: str) -> str:
        return f"{pkg}::{binary}" if binary else f"{pkg}（lib）"

    missed = [f"ジョブ {j}（PR では回らない）" for j in skipped_jobs(sel, list(failed_jobs))]
    missed += [label(*t) for t in sorted(rust_failed) if not rust_selected(*t)]
    missed += [f"E2E {s}" for s in sorted(e2e_failed) if not e2e_selected(s)]
    caught = [label(*t) for t in sorted(rust_failed) if rust_selected(*t)]
    caught += [f"E2E {s}" for s in sorted(e2e_failed) if e2e_selected(s)]
    return {"missed": missed, "caught": caught}


def cmd_selection_gap(args: argparse.Namespace) -> int:
    sel = json.loads(Path(args.selection).read_text(encoding="utf-8"))
    base = Path(args.dir)
    junit = [p.read_text(encoding="utf-8") for p in sorted(base.rglob("*.xml"))]
    logs = [p.read_text(encoding="utf-8", errors="replace") for p in sorted(base.rglob("*.log"))]
    reports = [p.read_text(encoding="utf-8") for p in sorted(base.rglob("e2e-results.json"))]
    # ci.yml は toJSON(needs) を渡す（{ジョブ: {result, outputs}}）。
    needs = json.loads(args.needs) if args.needs else {}
    failed_jobs = sorted(j for j, v in needs.items() if v.get("result") == "failure")
    result = selection_gap(sel, failed_rust_tests(junit, logs), failed_e2e_specs(reports), failed_jobs,
                           coverage_only_unit_failures(junit, logs))
    print(json.dumps(result, ensure_ascii=False))
    if not result["missed"]:
        return 0
    run = "{}/{}/actions/runs/{}".format(os.environ.get("GITHUB_SERVER_URL", ""), os.environ.get("GITHUB_REPOSITORY", ""),
                                         os.environ.get("GITHUB_RUN_ID", ""))
    files = sel.get("files", [])
    body = [
        "main の全量 run で落ちたテストのうち、**この変更を PR として選んだときには選ばれないもの**がありました"
        "（scripts/ci-select.py の selection-gap が自動で起票）。",
        "",
        f"- コミット: {os.environ.get('GITHUB_SHA', '?')}",
        f"- run: {run}",
        "",
        "### PR では選ばれない（main で初めて落ちた）",
        "",
        *[f"- {md_code(m)}" for m in result["missed"]],
        "",
        "### PR でも選ばれる（参考）",
        "",
        *([f"- {md_code(c)}" for c in result["caught"]] or ["- なし"]),
        "",
        f"### 変更ファイル（{len(files)} 件）",
        "",
        *[f"- {md_code(f)}" for f in files[:50]],
        "",
        "### 直し方",
        "",
        "まず run を開き直して再現するか確かめる（再実行で通るなら flaky。テストを直す Issue にする）。"
        "再現するなら選択規則の漏れなので、変更とテストの結びつきを足す:",
        "",
        "- Rust: 依存（Cargo.toml）に現れない結びつき（`include_str!`・実行時に読むファイル・設定）なら、"
        "`scripts/ci-select.py` の FULL_TRIGGERS か ALWAYS_RUN に足す",
        f"- E2E: `{ci_scenarios.TABLE}` の pages・paths・crates・e2e を足す",
    ]
    Path(args.output).write_text("\n".join(body) + "\n", encoding="utf-8")
    title = f"ci: PR では選ばれないテストが main で落ちた（{result['missed'][0]}）"
    write_outputs(args.github_output, {"found": True, "title": title})
    return 0


def cmd_diff_coverage(args: argparse.Namespace) -> int:
    lines = changed_lines(args.base, args.head)
    lcov = parse_lcov(Path(args.lcov).read_text(), args.root)
    missing = unmatched_sources(lines, lcov, args.ignore, workspace_packages(Path(args.root)))
    if missing:
        text = (
            "変更行カバレッジを計測できません: 変更したファイルのクレートが lcov に 1 件もありません"
            "（lcov と diff のパスの食い違い、またはそのクレートのテストが回っていない）。\n\n"
            + "\n".join(f"- {md_code(p)}" for p in missing[:20]) + "\n"
        )
        print(text)
        if args.output:
            Path(args.output).write_text(text, encoding="utf-8")
        return 2
    result = diff_coverage(lines, lcov, args.ignore)
    report = [
        f"変更行カバレッジ: **{result['percent']:.1f}%**（実行可能な変更行 {result['total']} 行中 {result['covered']} 行・閾値 {args.min:g}%）",
        "",
    ]
    uncovered = [f for f in result["files"] if f["missed"]]
    if uncovered:
        report.append("| ファイル | 実行されていない変更行 |")
        report.append("| --- | --- |")
        for f in uncovered:
            report.append(f"| {md_code(f['path'])} | {format_ranges(f['missed'])} |")
    text = "\n".join(report) + "\n"
    print(text)
    if args.output:
        Path(args.output).write_text(text, encoding="utf-8")
    if args.json:
        Path(args.json).write_text(json.dumps(result, ensure_ascii=False), encoding="utf-8")
    return 0 if result["percent"] >= args.min else 1


def cmd_timings(args: argparse.Namespace) -> int:
    """main の全量 run の結果（coverage の cargo test のログ・E2E の e2e-results.json）から所要時間の表を作り直す。

    渡した結果に無い区分（coverage か e2e）は今の表の値を残す。"""
    base = Path(args.dir)
    path = Path(args.output)
    current = json.loads(path.read_text(encoding="utf-8")) if path.exists() else {}
    coverage: dict[str, float] = {}
    for log in sorted(base.rglob("*.log")):
        for name, sec in ci_shards.coverage_timings(log.read_text(encoding="utf-8", errors="replace")).items():
            coverage[name] = round(coverage.get(name, 0.0) + sec, 1)
    e2e: dict[str, float] = {}
    for report in sorted(base.rglob("e2e-results.json")):
        for name, sec in ci_shards.e2e_timings(json.loads(report.read_text(encoding="utf-8"))).items():
            e2e[name] = round(e2e.get(name, 0.0) + sec, 1)
    out = {
        "_comment": "shard の割り当てに使う所要時間（秒）。scripts/ci-select.py timings で main の全量 run の結果から作り直す",
        "coverage": dict(sorted((coverage or current.get("coverage", {})).items())),
        "e2e": dict(sorted((e2e or current.get("e2e", {})).items())),
    }
    path.write_text(json.dumps(out, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
    print(f"coverage: {len(out['coverage'])} 件・e2e: {len(out['e2e'])} 件 → {path}")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="cmd", required=True)

    f = sub.add_parser("flaky", help="再試行で通ったテストを Issue 候補（JSON）にする（main）")
    f.add_argument("--dir", required=True, help="テスト結果（nextest の JUnit・Playwright の e2e-results.json）")
    f.add_argument("--output", required=True, help="Issue 候補 [{title, body}] の書き出し先")
    f.add_argument("--limit", type=int, default=20, help="1 回の run で記録する上限")
    f.set_defaults(func=cmd_flaky)

    t = sub.add_parser("timings", help="main の全量 run の結果から shard の所要時間の表を作り直す")
    t.add_argument("--dir", required=True,
                   help="結果（coverage の cargo-test*.log・E2E の e2e-results.json。gh run download で落としたもの）")
    t.add_argument("--output", default=ci_shards.TIMINGS)
    t.set_defaults(func=cmd_timings)

    r = sub.add_parser("coverage-retry", help="coverage ジョブで落ちたテストバイナリを 1 回回し直す準備")
    r.add_argument("--log", required=True, action="append",
                   help="落ちた cargo test（cargo llvm-cov）呼出しのログ（呼出しごとに 1 つ・複数可）")
    r.add_argument("--full", action="store_true",
                   help="--workspace で計装ビルドした run（全量・coverage を shard に分けた選択実行）")
    r.add_argument("--targets", required=True,
                   help="1 行 1 バイナリで「回し直す cargo の引数<TAB>通ったら flaky とするテスト<TAB>…」の書き出し先")
    r.set_defaults(func=cmd_coverage_retry)

    p = sub.add_parser("select")
    p.add_argument("--base", default="HEAD^1")
    p.add_argument("--head", default="HEAD")
    p.add_argument("--full", action="store_true", help="変更に関係なく全量（main への push）")
    p.add_argument("--deps", action="store_true",
                   help="差分に関係なく cargo-deny の advisories も回す（差分を取れないマージキューの全量）")
    p.add_argument("--full-if-changed", action="store_true",
                   help="docs と fuzz 以外の変更があれば全量、それだけなら全量にしない（マージキュー）")
    p.add_argument("--root", default=".")
    p.add_argument("--github-output", default=os.environ.get("GITHUB_OUTPUT"))
    p.add_argument("--summary", default=os.environ.get("GITHUB_STEP_SUMMARY"))
    p.add_argument("--json", help="選択結果を JSON で書き出す先（main で selection-gap に渡す）")
    p.set_defaults(func=cmd_select)

    c = sub.add_parser("check")
    c.add_argument("--root", default=".")
    c.set_defaults(func=cmd_check)

    g = sub.add_parser("selection-gap")
    g.add_argument("--selection", required=True, help="select --json の出力（その変更を PR として選んだ結果）")
    g.add_argument("--dir", required=True, help="落ちたジョブの記録（JUnit・cargo test のログ・Playwright の JSON）")
    g.add_argument("--output", required=True, help="Issue 本文（Markdown）の書き出し先")
    g.add_argument("--github-output", default=os.environ.get("GITHUB_OUTPUT"))
    g.add_argument("--needs", default=os.environ.get("NEEDS"), help="ジョブの結果（toJSON(needs)）")
    g.set_defaults(func=cmd_selection_gap)

    d = sub.add_parser("diff-coverage")
    d.add_argument("--lcov", required=True)
    d.add_argument("--base", default="HEAD^1")
    d.add_argument("--head", default="HEAD")
    d.add_argument("--root", default=os.getcwd())
    d.add_argument("--ignore", help="除外するファイルの正規表現（llvm-cov の --ignore-filename-regex と同じもの）")
    d.add_argument("--min", type=float, default=80.0)
    d.add_argument("--output", help="結果の Markdown を書き出す先")
    d.add_argument("--json")
    d.set_defaults(func=cmd_diff_coverage)

    args = parser.parse_args(argv)
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
