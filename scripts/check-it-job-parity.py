#!/usr/bin/env python3
"""coverage ジョブと mutants ジョブの、結合テストの接続先が揃っているかを見る CI ゲート。

どちらも SHIKI_REQUIRE_IT=1 で同じ結合テストを流すので、接続先の環境変数か依存サービスが片方に足りないと、
そのジョブのテストが落ちる（crates/testenv）。coverage は赤くなるので気づけるが、mutants は PR を止めない
ジョブなので、1 つも変異を試さない（baseline_failed）まま気づけない。

サービスの一覧・compose ファイル・healthy 待ちは、2 つのジョブが同じスクリプト（SERVICES_SCRIPT）を呼んで共有する。
ここでは、共有できない残りを見る:
- SHIKI_REQUIRE_IT を立てたステップの env（ジョブの env も含む）の名前と値が同じ。CONTROL の変数は除く
- サービスの起動は SERVICES_SCRIPT の呼び出し 1 回だけで、ジョブごとに決めた引数のまま
- 起動が成功してからテストへ進む（background なら無条件の wait、失敗を無視するならテストの if で確かめる）

接続先らしい名前だけを選ぶのではなく、制御用の変数を名指しで除く。命名の違う接続先を足しても見逃さない。

使い方: python3 scripts/check-it-job-parity.py [<ci.yml>]（PyYAML が要る: `apt-get install python3-yaml` など）
"""

import re
import sys
from pathlib import Path

SERVICES_SCRIPT = "scripts/ci-it-services.sh"
# ジョブと、依存サービスの起動のしかた（引数の違いの理由は SERVICES_SCRIPT の頭）。
JOBS = {
    "coverage": f"bash {SERVICES_SCRIPT} --fast-postgres",
    "mutants": f"bash {SERVICES_SCRIPT}",
}
# 起動ステップに書いてよいキー。env・shell・working-directory などで、共通のスクリプトの動きを変えさせない。
START_KEYS = frozenset({"id", "name", "if", "run", "background", "continue-on-error", "timeout-minutes"})
# テストの選び方・分け方・計測の設定。接続先ではないので、片方にだけあってよい。
CONTROL = frozenset({
    "COV_IGNORE", "IS_PR", "FULL", "CARGO_PACKAGES", "ALWAYS_RUN_TESTS",
    "SHARD", "SHARD_TOTAL", "SHARD_ARGS", "MUTANTS_BUDGET",
})
# 共通のスクリプトの外で使ってよい docker は、状態を読むだけのこの形に限る（起動・作り直し・停止をさせない）。
# 禁じる形を並べると書き方の違いで漏れるので、許す形を除いた残りに docker があれば落とす。
READ_ONLY_DOCKER = re.compile(r"(?<![\w./-])docker compose (?:ps|logs)(?![\w-])")
DOCKER = re.compile(r"(?<![\w-])docker(?:-compose)?(?![\w-])")


def uses_docker(step: dict) -> bool:
    """状態を読むだけの形のほかに docker を使うか。行の継続と空白の数の違いは、そろえてから見る。"""
    run = re.sub(r"\s+", " ", step.get("run", "").replace("\\\n", ""))
    return bool(DOCKER.search(READ_ONLY_DOCKER.sub("", run)))


def waits_for(step: dict, step_id: str) -> bool:
    """background のステップの完了を、必ず待つステップか（条件付き・失敗を無視するものは数えない）。"""
    if "if" in step or step.get("continue-on-error"):
        return False
    targets = step.get("wait", [])
    return "wait-all" in step or step_id in ([targets] if isinstance(targets, str) else targets)


def requires_success(condition: str, step_id: str) -> bool:
    """if の式が、起動の成功を必ず求めるか。&& で並べただけの式に限る（`||`・否定・括弧があれば認めない）。"""
    terms = [t.strip() for t in condition.split("&&")]
    simple = all(re.fullmatch(r"steps\.[\w-]+\.outcome == '\w+'", t) for t in terms)
    return simple and f"steps.{step_id}.outcome == 'success'" in terms


def only(items: list[int], what: str) -> int:
    if len(items) != 1:
        raise ValueError(f"{what}ステップが {len(items)} 個あります（1 個のはず）")
    return items[0]


def check_start(steps: list[dict], test_at: int, command: str) -> None:
    """依存サービスを決めたとおりに 1 回だけ起動し、成功してからテストへ進むか。違えば ValueError。"""
    at = only([i for i, s in enumerate(steps) if SERVICES_SCRIPT in s.get("run", "")], f"{SERVICES_SCRIPT} を呼ぶ")
    start = steps[at]
    if start["run"].strip() != command:
        raise ValueError(f"サービスの起動は `{command}` だけにしてください")
    if extra := sorted(start.keys() - START_KEYS):
        raise ValueError(f"サービスの起動ステップに {', '.join(extra)} は書けません（{SERVICES_SCRIPT} の側で決める）")
    for step in steps:
        if "parallel" in step:
            raise ValueError("`parallel` のステップは読めないので使えません（`background` と `wait` で書く）")
        if uses_docker(step):
            raise ValueError(f"サービスは {SERVICES_SCRIPT} で起動してください（ステップ「{step.get('name')}」が docker を直接使っている）")
    step_id = start.get("id", "")
    if at > test_at or (start.get("background") and not any(waits_for(s, step_id) for s in steps[at + 1:test_at])):
        raise ValueError(f"サービスの起動の完了を待たずにテストを始めます（テストの前に、条件なしの `wait: {step_id}` が要る）")
    if ("if" in start or start.get("continue-on-error")) and not requires_success(str(steps[test_at].get("if", "")), step_id):
        raise ValueError("サービスの起動に失敗してもテストを始めます（テストの if に、&& でつないだ "
                         f"`steps.{step_id}.outcome == 'success'` が要る。`||`・否定・括弧は使わない）")


def read_job(workflow: dict, name: str) -> dict[str, str]:
    """ジョブの起動のしかたを確かめ、結合テストに渡す接続先を返す。

    読み取れないときは ValueError（書き方が変わって何も比べないまま通るのを防ぐ）。
    """
    job = workflow.get("jobs", {}).get(name)
    if job is None:
        raise ValueError(f"{name} ジョブが見つかりません")
    steps = job.get("steps", [])
    try:
        test_at = only([i for i, s in enumerate(steps) if "SHIKI_REQUIRE_IT" in s.get("env", {})], "SHIKI_REQUIRE_IT を渡す")
        check_start(steps, test_at, JOBS[name])
    except ValueError as e:
        raise ValueError(f"{name} ジョブ: {e}") from e
    return {k: str(v) for k, v in {**job.get("env", {}), **steps[test_at]["env"]}.items() if k not in CONTROL}


def compare(workflow: dict) -> list[str]:
    """2 つのジョブの接続先の違いを、直す人に見せる文の一覧で返す（揃っていれば空）。"""
    a, b = JOBS
    env_a, env_b = read_job(workflow, a), read_job(workflow, b)
    return [
        *(f"環境変数 {n} が {a} にあって {b} に無い" for n in sorted(env_a.keys() - env_b.keys())),
        *(f"環境変数 {n} が {b} にあって {a} に無い" for n in sorted(env_b.keys() - env_a.keys())),
        *(f"環境変数 {n} の値が違う（{a}: {env_a[n]} / {b}: {env_b[n]}）"
          for n in sorted(env_a.keys() & env_b.keys()) if env_a[n] != env_b[n]),
    ]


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
        print(f"❌ it-job-parity gate: {e}", file=sys.stderr)
        return 1
    if problems:
        print(f"❌ {' と '.join(JOBS)} の結合テストの接続先が揃っていません:", file=sys.stderr)
        for p in problems:
            print(f"  - {p}", file=sys.stderr)
        print(f"接続先なら ci.yml の両方のジョブに足してください（サービスの起動は {SERVICES_SCRIPT}）。\n"
              "接続先ではない制御用の変数なら、scripts/check-it-job-parity.py の CONTROL に足してください。",
              file=sys.stderr)
        return 1
    print(f"✅ it-job-parity gate: {' と '.join(JOBS)} の接続先は揃っている")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
