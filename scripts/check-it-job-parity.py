#!/usr/bin/env python3
"""coverage ジョブと mutants ジョブの、結合テストの接続先が揃っているかを見る CI ゲート。

どちらも SHIKI_REQUIRE_IT=1 で同じ結合テストを流すので、接続先の環境変数か compose のサービスが片方に
足りないと、そのジョブのテストが落ちる（crates/testenv）。coverage は赤くなるので気づけるが、mutants は
PR を止めないジョブなので、1 つも変異を試さない（baseline_failed）まま気づけない。

比べるもの:
- SHIKI_REQUIRE_IT を立てたステップの env（ジョブの env も含む）の名前と値。CONTROL の変数は除く
- `docker compose up -d` に並べたサービス
- 起動に重ねる compose ファイル（COMPOSE_FILE）と、その順序（後のファイルが前を上書きする）。
  coverage の末尾の COVERAGE_ONLY_COMPOSE だけは違ってよい

ジョブごとに見るもの（起動が終わる前にテストへ進まないこと）:
- 起動と同じステップで、起動したサービスのすべてが healthy になるのを待つ（`for svc in …`）
- 起動を background にしたら、テストの前に条件なしの `wait`・`wait-all` で完了を待つ
- 起動に条件や continue-on-error を付けたら、テストの側で起動の成功を条件にする

接続先らしい名前だけを選ぶのではなく、制御用の変数を名指しで除く。命名の違う接続先を足しても見逃さない。

使い方: python3 scripts/check-it-job-parity.py [<ci.yml>]（PyYAML が要る: `apt-get install python3-yaml` など）
"""

import re
import sys
from pathlib import Path

JOBS = ("coverage", "mutants")
# テストの選び方・分け方・計測の設定。接続先ではないので、片方にだけあってよい。
CONTROL = frozenset({
    "COV_IGNORE", "IS_PR", "FULL", "CARGO_PACKAGES", "ALWAYS_RUN_TESTS",
    "SHARD", "SHARD_TOTAL", "SHARD_ARGS", "MUTANTS_BUDGET",
})
# postgres を速くするだけの上書き。mutants は重ねない（理由は ci.yml の mutants の compose up）。
COVERAGE_ONLY_COMPOSE = "docker-compose.ci-test.yml"
COMPOSE_UP = re.compile(r"^\s*docker compose up -d[ \t]+(.+)$", re.MULTILINE)
HEALTH_WAIT = re.compile(r"^\s*for svc in[ \t]+([^;\n]+)", re.MULTILINE)


def script(step: dict) -> str:
    """ステップの run。行の継続（行末の `\\`）はつなぐ。"""
    return re.sub(r"\\\n[ \t]*", " ", step.get("run", ""))


def names(args: str) -> set[str]:
    """コマンドの引数のうちサービス名（オプションは除く）。"""
    return {w for w in args.split() if not w.startswith("-")}


def waits_for(step: dict, step_id: str | None) -> bool:
    """background のステップの完了を、必ず待つステップか（条件付き・失敗を無視するものは数えない）。"""
    if "if" in step or step.get("continue-on-error"):
        return False
    targets = step.get("wait", [])
    return "wait-all" in step or step_id in ([targets] if isinstance(targets, str) else targets)


def started_services(steps: list[dict], at: int, test_at: int, name: str) -> set[str]:
    """steps[at] が起動するサービスを返す。healthy になる前にテスト（steps[test_at]）へ進み得るなら ValueError。"""
    up, run = steps[at], script(steps[at])
    started = COMPOSE_UP.search(run)
    services = names(started[1])
    waited = HEALTH_WAIT.search(run, started.end())
    unmatched = services ^ (names(waited[1]) if waited else set())
    if unmatched:
        raise ValueError(f"{name} ジョブの起動するサービスと、同じステップで healthy を待つサービスが違います: "
                         f"{', '.join(sorted(unmatched))}")
    step_id = up.get("id")
    if at > test_at or (up.get("background") and not any(waits_for(s, step_id) for s in steps[at + 1:test_at])):
        raise ValueError(f"{name} ジョブがサービスの起動の完了を待たずにテストを始めます（テストの前に、条件なしの `wait: {step_id}` が要る）")
    guard = f"steps.{step_id}.outcome == 'success'"
    if ("if" in up or up.get("continue-on-error")) and guard not in str(steps[test_at].get("if", "")):
        raise ValueError(f"{name} ジョブがサービスの起動に失敗してもテストを始めます（テストの if に `{guard}` が要る）")
    return services


def read_job(workflow: dict, name: str) -> tuple[dict[str, str], set[str], list[str]]:
    """ジョブが結合テストに渡す接続先、compose で起動するサービス、起動に重ねる compose ファイル（順序つき）を返す。

    読み取れないときは ValueError（書き方が変わって何も比べないまま通るのを防ぐ）。
    """
    job = workflow.get("jobs", {}).get(name)
    if job is None:
        raise ValueError(f"{name} ジョブが見つかりません")
    steps, job_env = job.get("steps", []), job.get("env", {})
    found = {}
    for what, at in (("SHIKI_REQUIRE_IT を渡す", [i for i, s in enumerate(steps) if "SHIKI_REQUIRE_IT" in s.get("env", {})]),
                     ("`docker compose up -d <サービス…>` の", [i for i, s in enumerate(steps) if COMPOSE_UP.search(script(s))])):
        if len(at) != 1:
            raise ValueError(f"{name} ジョブに{what}ステップが {len(at)} 個あります（1 個のはず）")
        found[what] = at[0]
    test_at, up_at = found.values()
    env = {k: str(v) for k, v in {**job_env, **steps[test_at]["env"]}.items() if k not in CONTROL | {"COMPOSE_FILE"}}
    files = {**job_env, **steps[up_at].get("env", {})}.get("COMPOSE_FILE", "docker-compose.yml").split(":")
    return env, started_services(steps, up_at, test_at, name), files


def compare(workflow: dict) -> list[str]:
    """2 つのジョブの違いを、直す人に見せる文の一覧で返す（揃っていれば空）。"""
    (env_a, svc_a, files_a), (env_b, svc_b, files_b) = (read_job(workflow, name) for name in JOBS)
    a, b = JOBS
    problems = []
    for what, left, right in (("環境変数", set(env_a), set(env_b)), ("compose のサービス", svc_a, svc_b)):
        problems += [f"{what} {n} が {a} にあって {b} に無い" for n in sorted(left - right)]
        problems += [f"{what} {n} が {b} にあって {a} に無い" for n in sorted(right - left)]
    problems += [f"環境変数 {n} の値が違う（{a}: {env_a[n]} / {b}: {env_b[n]}）"
                 for n in sorted(env_a.keys() & env_b.keys()) if env_a[n] != env_b[n]]
    shared = files_a[:-1] if files_a[-1] == COVERAGE_ONLY_COMPOSE else files_a
    if shared != files_b:
        problems.append(f"COMPOSE_FILE が違う（{a}: {':'.join(files_a)} / {b}: {':'.join(files_b)}）。"
                        f"違ってよいのは {a} の末尾の {COVERAGE_ONLY_COMPOSE} だけ")
    return problems


def main(argv: list[str]) -> int:
    try:
        import yaml
    except ImportError:
        print("❌ it-job-parity gate: PyYAML が要ります（`apt-get install python3-yaml` か `pip install pyyaml`）", file=sys.stderr)
        return 2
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
