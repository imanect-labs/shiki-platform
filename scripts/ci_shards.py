"""重いテストを実測の所要時間で shard に割り当てる（scripts/ci-select.py の兄弟モジュール・CI の 1 周を短くする）。

Playwright の `--shard` はファイル名の順にテストの数で区切るので、長く待つ spec が 1 つの shard に固まり、その shard
だけが 2〜3 倍長くなっていた。ここでは所要時間の表（ci/test-timings.json）を使い、長いものから順に、いま最も
空いている shard へ入れる（LPT）。表は main の全量 run の結果から `ci-select.py timings` で作り直す。表に無いもの
（足したばかりの spec・テスト）は既定の見積もりで入れるので、表が古くても**回すものの集合は変わらない**（偏るだけ）。

  E2E       選んだ spec を shard に分け、shard ごとの Playwright の引数（spec のパスの正規表現）を出す。
            shard の数は見積もりの合計から決める（1 shard の目安 E2E_SHARD_TARGET 秒・上限 E2E_MAX_SHARDS。上限は同時に動くジョブの数（組織の上限で待たされる）との釣り合い）。
  coverage  全量は COVERAGE_SHARDS に分ける（選択実行は下のとおり見積もりが大きいときだけ）。全 shard が同じ `--workspace` で計装ビルドし（フィーチャの
            集合を揃えて関数の識別子を一致させ、profdata を合算できるようにする）、`--test` で自分の結合テストだけを
            回す。lib / bin のユニットテストは `-p` でしか絞れないので shard 1 がまとめて持つ。shard 1 は合算と
            report も担うので、その分を見積もりに足してから割り当てる。
            選択実行（PR）は、選んだ target の見積もりの合計が COVERAGE_SPLIT_AT 以下なら今までどおり 1 ジョブ
            （`-p` で選んだパッケージだけをビルドする軽い経路）。超えたら（storage・data など多くのクレートに
            依存される所を変えた PR）全量と同じ形で、選んだ target だけを shard に分ける（1 shard の目安
            COVERAGE_SHARD_TARGET 秒・上限 COVERAGE_SHARDS）。1 ジョブのままだと 45 分の上限で打ち切られていた。
            分けたときの shard 1 は workspace 全体のユニットテストを回す（`-p` で絞るとフィーチャ集合が変わり
            計装ビルドがやり直しになる）。`--test <名前>` は workspace の同名の target を全部回すので、結合テストの
            target 名は workspace 内で一意にする（`ci-select.py check` が検査する）。

依存は標準ライブラリのみ。検査は scripts/test_ci_shards.py。
"""

from __future__ import annotations

import json
import math
import re
import tomllib
from pathlib import Path

TIMINGS = "ci/test-timings.json"

E2E_DIR = "web/e2e/"
# Playwright の既定の testMatch（`**/*.@(spec|test).?(c|m)[jt]s?(x)`）。testDir（web/e2e）の下を深さに関係なく拾う。
E2E_TEST_FILE = re.compile(r"\.(spec|test)\.[cm]?[jt]sx?$")
E2E_SHARD_TARGET = 420.0
E2E_MAX_SHARDS = 8
# 表に無い spec の見積もり（秒）。表の中央値に近い値。
E2E_DEFAULT = 15.0

COVERAGE_SHARDS = 4
# ユニットテスト（lib / bin）の見積もりのキー。
COVERAGE_UNIT = "__unit__"
# 表に無い結合テストの見積もり（秒）。
COVERAGE_DEFAULT = 5.0
# 選択実行で shard に分け始める見積もり（秒・ユニットテストを含む）。直近の PR の実測で、見積もりが 700 秒前後
# （選んだパッケージ 1〜3 個）の 1 ジョブは 14〜29 分、1200 秒以上（9 個以上）は 29〜44 分で 45 分の上限に当たっていた。
COVERAGE_SPLIT_AT = 900.0
# 選択実行で分けるときの 1 shard の目安（秒）。main の全量の 1 shard（約 380 秒・12〜21 分）に近い重さにする。
COVERAGE_SHARD_TARGET = 450.0
# shard 1 が担う、全 target のビルド・他 shard の待ち合わせ・合算・report の見積もり（秒）。
COVERAGE_REPORT_OVERHEAD = 120.0


def load_timings(root: Path) -> dict:
    path = root / TIMINGS
    if not path.exists():
        return {"e2e": {}, "coverage": {}}
    data = json.loads(path.read_text(encoding="utf-8"))
    return {"e2e": data.get("e2e", {}), "coverage": data.get("coverage", {})}


def lpt(items: dict[str, float], shards: int, preload: list[float] | None = None) -> list[list[str]]:
    """長いものから順に、いま最も空いている shard へ入れる。同じ入力なら同じ割り当て（名前で順を固定する）。"""
    loads = list(preload) if preload else [0.0] * shards
    out: list[list[str]] = [[] for _ in range(shards)]
    for name in sorted(items, key=lambda n: (-items[n], n)):
        i = min(range(shards), key=lambda k: (loads[k], k))
        out[i].append(name)
        loads[i] += items[name]
    return [sorted(names) for names in out]


def e2e_specs(tracked: list[str]) -> list[str]:
    """Playwright が拾う spec（web/e2e からの相対パス）。引数なしの `playwright test` が回すものと同じ集合。"""
    return sorted(f[len(E2E_DIR):] for f in tracked if f.startswith(E2E_DIR) and E2E_TEST_FILE.search(f))


SPEC_PATH = re.compile(r"^[A-Za-z0-9_./-]+$")


def spec_arg(spec: str) -> str:
    """Playwright の引数（ファイルの絶対パスに対する正規表現）。前後を区切って、名前の一部が重なる別の spec に当てない。

    Playwright は引数を u フラグなしの RegExp にするので、意味を持つ `.` だけを逃がす（`-` を `\\-` にしない）。
    引数は語分割して渡すので、空白などを含む名前は通さない。"""
    if not SPEC_PATH.match(spec):
        raise ValueError(f"想定外の spec のパス: {spec!r}")
    return "/e2e/" + spec.replace(".", r"\.") + "$"


def e2e_matrix(specs: list[str], timings: dict[str, float]) -> list[dict]:
    """E2E の shard ごとの {shard, total, args}。specs が空なら 1 shard（回さないときも matrix は要る）。"""
    if not specs:
        return [{"shard": 1, "total": 1, "args": ""}]
    est = {s: float(timings.get(s, E2E_DEFAULT)) for s in specs}
    n = max(1, min(E2E_MAX_SHARDS, len(specs), math.ceil(sum(est.values()) / E2E_SHARD_TARGET)))
    groups = lpt(est, n)
    return [{"shard": i + 1, "total": n, "args": " ".join(spec_arg(s) for s in g)} for i, g in enumerate(groups)]


def integration_tests(root: Path, members: dict[str, dict]) -> list[str]:
    """workspace の結合テストの target 名。Cargo の自動検出（tests/*.rs と tests/<名前>/main.rs・`autotests = false`
    なら無し）と、Cargo.toml の `[[test]]` で明示した名前。

    同じ名前の target が複数のクレートにあれば 1 つにまとめる（`--workspace --test X` は両方を回す）。"""
    names: set[str] = set()
    for info in members.values():
        names |= set(crate_test_targets(root, info["dir"]))
    return sorted(names)


def crate_test_targets(root: Path, crate_dir: str) -> list[str]:
    """1 つのクレートの結合テストの target 名（重複なし・順は名前）。

    `[[test]]` の名前を取り、自動検出（`autotests = false` なら無し）からは `[[test]]` が使うファイルを除く
    （Cargo も明示した target のファイルを自動検出で別の target にしない）。`path` を省いた `[[test]]` は
    tests/<名前>.rs か tests/<名前>/main.rs を使う。"""
    crate = root / crate_dir
    manifest = crate / "Cargo.toml"
    data = tomllib.loads(manifest.read_text(encoding="utf-8")) if manifest.exists() else {}
    explicit = [t for t in data.get("test", []) if "name" in t]
    names = {t["name"] for t in explicit}
    used: set[Path] = set()
    for t in explicit:
        if "path" in t:
            used.add((crate / t["path"]).resolve())
        else:
            used |= {(crate / "tests" / f"{t['name']}.rs").resolve(), (crate / "tests" / t["name"] / "main.rs").resolve()}
    if data.get("package", {}).get("autotests", True):
        tests = crate / "tests"
        names |= {p.stem for p in tests.glob("*.rs") if p.resolve() not in used}
        names |= {p.parent.name for p in tests.glob("*/main.rs") if p.resolve() not in used}
    return sorted(names)


def coverage_matrix(full: bool, tests: list[str], timings: dict[str, float],
                    shards: int = COVERAGE_SHARDS) -> list[dict]:
    """coverage の shard ごとの {shard, total, args}。args は `cargo llvm-cov --workspace` に足す target の絞り込み。

    full なら tests（workspace の全結合テスト）を shards に分ける。選択実行では tests は選んだ target（選んだ
    パッケージの結合テスト＋常に回す脅威テスト）で、ユニットテストと合わせた見積もりが COVERAGE_SPLIT_AT 以下なら
    1 shard で args は空（ci.yml が今までどおり選んだパッケージを `-p` で回す）。超えたら見積もりから shard の数を
    決め、全量と同じ形（shard 1 が `--lib --bins`）で分ける。"""
    est = {t: float(timings.get(t, COVERAGE_DEFAULT)) for t in tests}
    unit = float(timings.get(COVERAGE_UNIT, 0.0))
    if not full:
        total = unit + sum(est.values())
        if total <= COVERAGE_SPLIT_AT:
            return [{"shard": 1, "total": 1, "args": ""}]
        shards = max(2, min(shards, math.ceil(total / COVERAGE_SHARD_TARGET)))
    preload = [unit + COVERAGE_REPORT_OVERHEAD] + [0.0] * (shards - 1)
    groups = lpt(est, shards, preload)
    out = []
    for i, g in enumerate(groups):
        args = (["--lib", "--bins"] if i == 0 else []) + [f"--test {t}" for t in g]
        out.append({"shard": i + 1, "total": shards, "args": " ".join(args)})
    return out


# --- 所要時間の表を作る（main の全量 run の結果から） ---

RUNNING = re.compile(r"Running (unittests \S+|tests/\S+) \(\S*/deps/([^)\s]+)-[0-9a-f]+\)")
FINISHED = re.compile(r"test result: .*finished in ([0-9.]+)s")


def coverage_timings(log: str) -> dict[str, float]:
    """cargo test のログから、結合テストの target ごとの所要（秒）と、ユニットテストの合計（COVERAGE_UNIT）。"""
    out: dict[str, float] = {}
    current: str | None = None
    for line in log.splitlines():
        m = RUNNING.search(line)
        if m:
            current = COVERAGE_UNIT if m.group(1).startswith("unittests") else m.group(2)
            continue
        m = FINISHED.search(line)
        if m and current:
            out[current] = round(out.get(current, 0.0) + float(m.group(1)), 1)
            current = None
    return out


def e2e_timings(report: dict) -> dict[str, float]:
    """Playwright の JSON レポートから、spec ごとの所要（秒・再試行を含む）。"""
    out: dict[str, float] = {}

    def walk(suite: dict, file: str | None) -> None:
        file = suite.get("file") or file
        for spec in suite.get("specs", []):
            name = (spec.get("file") or file or "").replace("\\", "/")
            for test in spec.get("tests", []):
                for result in test.get("results", []):
                    out[name] = out.get(name, 0.0) + result.get("duration", 0) / 1000
        for child in suite.get("suites", []):
            walk(child, file)

    for suite in report.get("suites", []):
        walk(suite, None)
    return {k: round(v, 1) for k, v in out.items() if k}
