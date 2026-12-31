#!/usr/bin/env python3
"""coverage ジョブと mutants ジョブの、結合テストの接続先が揃っているかを見る CI ゲート。

どちらも SHIKI_REQUIRE_IT=1 で同じ結合テストを流すので、接続先の環境変数か compose のサービスが片方に
足りないと、そのジョブのテストが落ちる（crates/testenv）。coverage は赤くなるので気づけるが、mutants は
PR を止めないジョブなので、1 つも変異を試さない（baseline_failed）まま気づけない。

比べるもの:
- SHIKI_REQUIRE_IT を立てたステップの env（ジョブの env も含む）の名前と値。CONTROL の変数は除く
- `docker compose up -d` に並べたサービス。同じジョブの healthy 待ちの一覧（`for svc in …`）とも比べる

接続先らしい名前だけを選ぶのではなく、制御用の変数を名指しで除く。命名の違う接続先を足しても見逃さない。

使い方: python3 scripts/check-it-job-parity.py [<ci.yml>]
"""

import re
import sys
from pathlib import Path

import yaml

JOBS = ("coverage", "mutants")
# テストの選び方・分け方・計測の設定。接続先ではないので、片方にだけあってよい。
CONTROL = frozenset({
    "COV_IGNORE", "IS_PR", "FULL", "CARGO_PACKAGES", "ALWAYS_RUN_TESTS",
    "SHARD", "SHARD_TOTAL", "SHARD_ARGS", "MUTANTS_BUDGET",
})
COMPOSE_UP = re.compile(r"^\s*docker compose up -d[ \t]+(.+)$", re.MULTILINE)
HEALTH_WAIT = re.compile(r"^\s*for svc in[ \t]+([^;\n]+)", re.MULTILINE)


def listed_services(pattern: re.Pattern, steps: list[dict]) -> set[str]:
    """run の中で pattern に当たる行に並んだサービス名（行の継続はつなぎ、オプションは除く）。"""
    runs = [s.get("run", "").replace("\\\n", " ") for s in steps]
    return {w for run in runs for args in pattern.findall(run) for w in args.split() if not w.startswith("-")}


def read_job(workflow: dict, name: str) -> tuple[dict[str, str], set[str]]:
    """ジョブが結合テストに渡す接続先と、compose で起動するサービスを返す。

    読み取れないときは ValueError（書き方が変わって何も比べないまま通るのを防ぐ）。
    """
    job = workflow.get("jobs", {}).get(name)
    if job is None:
        raise ValueError(f"{name} ジョブが見つかりません")
    steps = job.get("steps", [])
    tests = [s["env"] for s in steps if "SHIKI_REQUIRE_IT" in s.get("env", {})]
    if len(tests) != 1:
        raise ValueError(f"{name} ジョブに SHIKI_REQUIRE_IT を渡すステップが {len(tests)} 個あります（1 個のはず）")
    env = {k: str(v) for k, v in {**job.get("env", {}), **tests[0]}.items() if k not in CONTROL}
    services = listed_services(COMPOSE_UP, steps)
    if not services:
        raise ValueError(f"{name} ジョブに `docker compose up -d <サービス…>` が見つかりません")
    unmatched = services ^ listed_services(HEALTH_WAIT, steps)
    if unmatched:
        raise ValueError(f"{name} ジョブの起動するサービスと healthy を待つサービスが違います: {', '.join(sorted(unmatched))}")
    return env, services


def compare(workflow: dict) -> list[str]:
    """2 つのジョブの違いを、直す人に見せる文の一覧で返す（揃っていれば空）。"""
    (env_a, svc_a), (env_b, svc_b) = (read_job(workflow, name) for name in JOBS)
    a, b = JOBS
    problems = []
    for what, left, right in (("環境変数", set(env_a), set(env_b)), ("compose のサービス", svc_a, svc_b)):
        problems += [f"{what} {n} が {a} にあって {b} に無い" for n in sorted(left - right)]
        problems += [f"{what} {n} が {b} にあって {a} に無い" for n in sorted(right - left)]
    problems += [f"環境変数 {n} の値が違う（{a}: {env_a[n]} / {b}: {env_b[n]}）"
                 for n in sorted(env_a.keys() & env_b.keys()) if env_a[n] != env_b[n]]
    return problems


def main(argv: list[str]) -> int:
    path = Path(argv[1]) if len(argv) > 1 else Path(__file__).resolve().parent.parent / ".github/workflows/ci.yml"
    try:
        problems = compare(yaml.safe_load(path.read_text(encoding="utf-8")))
    except ValueError as e:
        print(f"❌ it-job-parity gate: {e}。ci.yml を直すか、"
              "書き方を変えたなら scripts/check-it-job-parity.py の読み方を合わせてください。", file=sys.stderr)
        return 1
    if problems:
        print(f"❌ {' と '.join(JOBS)} の結合テストの接続先が揃っていません:", file=sys.stderr)
        for p in problems:
            print(f"  - {p}", file=sys.stderr)
        print("接続先なら ci.yml の両方のジョブに足してください（サービスの起動と環境変数の両方）。\n"
              "接続先ではない制御用の変数なら、scripts/check-it-job-parity.py の CONTROL に足してください。",
              file=sys.stderr)
        return 1
    print(f"✅ it-job-parity gate: {' と '.join(JOBS)} の接続先は揃っている")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
