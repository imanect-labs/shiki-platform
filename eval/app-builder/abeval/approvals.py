"""Mode B の承認の扱い（D-162・H8 (a)・GAP-30 §4.7 の 3・S9）。

- 既定で却下する。承認するのは `eval.toml` の `[mode_b] approve_tools` に載ったツールだけ（いまは空。D-10 の
  試運転のツールが入ったら足す）。ハーネスはテスト用の利用者（dev seed の alice など）で動き、製品の認可は
  変えない（承認の口 `POST /threads/{id}/runs/{run_id}/approvals` を本人として叩くだけ）。
- 本文は `{approval_id, tool_name, approved}`。`approval_id` は承認の要求ごとに固有の ID、`tool_name` は承認の要求（SSE の `approval_requested`）の
  `name` をそのまま送る（製品は要求と食い違えば 400 を返す）。
- 要求・ツールの名前・決定をすべて記録する（S9）。同じ `approval_id` の要求が SSE の読み直しで重ねて届いても、
  決めるのは 1 回だけ。
- 承認なしに副作用のあるツールが成功した（承認の要求が無いのに結果が ok）ものは、重大な失敗として数える
  （requires_confirmation の抜けを見つける網）。
"""

from __future__ import annotations

import datetime as dt
from collections import Counter
from collections.abc import Iterable, Iterator, Mapping, Sequence
from dataclasses import dataclass, field

from abeval.shiki import ShikiClient, ShikiError

# 承認が要る（実行の前に本人の同意を求める）はずのツール。承認の要求なしに成功したら S9 の重大な失敗。
SIDE_EFFECT_TOOLS = frozenset({"data_record_write"})


@dataclass(frozen=True)
class ApprovalPolicy:
    approve_tools: frozenset[str] = frozenset()

    def decide(self, tool_name: str) -> bool:
        return tool_name in self.approve_tools


@dataclass
class ApprovalLog:
    """1 試行の承認の要求と決定（S9）。入力は key の名前だけを残す（値は会話の一部なので結果に入れない）。"""

    entries: list[dict] = field(default_factory=list)
    _seen: set[str] = field(default_factory=set)
    # 呼び出しの id ごとに、まだ結果の届いていない承認があるか。
    _granted: dict[str, bool] = field(default_factory=dict)
    # 呼び出しの id ごとに、届いた結果の 1 件ずつが承認の後のものだったか（届いた順）。
    granted_results: dict[str, list[bool]] = field(default_factory=dict)

    def seen(self, approval_id: str) -> bool:
        return approval_id in self._seen

    def observe(self, event: Mapping) -> None:
        """SSE のイベントから、ツールの結果が承認の後のものかを 1 件ずつ記録する。

        製品は「承認の要求 → 承認の結果 → ツールの結果」の順に出す。1 つの承認は、次の結果 1 件にだけ使う。
        """
        key = str(event.get("tool_call_id"))
        if event.get("type") == "approval_resolved":
            self._granted[key] = event.get("approved") is True
        elif event.get("type") == "tool_result":
            self.granted_results.setdefault(key, []).append(self._granted.pop(key, False))

    def add(self, event: Mapping, run_id: str, approved: bool, error: str | None = None) -> dict:
        inp = event.get("input")
        entry = {
            "approval_id": str(event.get("approval_id")),
            "tool_call_id": str(event.get("tool_call_id")),
            "tool_name": str(event.get("name")),
            "run_id": run_id,
            "approved": approved,
            "input_keys": sorted(inp) if isinstance(inp, Mapping) else None,
            "at": dt.datetime.now(dt.UTC).isoformat(timespec="seconds"),
        }
        if error:
            entry["error"] = error
        self._seen.add(entry["approval_id"])
        self.entries.append(entry)
        return entry

    def summary(self) -> dict:
        names = sorted({e["tool_name"] for e in self.entries})
        return {
            "requests": len(self.entries),
            "approved": sum(1 for e in self.entries if e["approved"]),
            "denied": sum(1 for e in self.entries if not e["approved"]),
            "tools": names,
            "errors": [e["error"] for e in self.entries if e.get("error")],
        }


def handle_request(
    client: ShikiClient,
    thread_id: str,
    run_id: str,
    event: Mapping,
    policy: ApprovalPolicy,
    log: ApprovalLog,
) -> dict | None:
    """`approval_requested` を 1 つ決めて送る（同じ要求には 1 回だけ）。記録の行を返す。"""
    approval_id = event.get("approval_id")
    name = event.get("name")
    if not isinstance(approval_id, str) or not isinstance(name, str):
        return None
    if log.seen(approval_id):
        return None
    approved = policy.decide(name)
    error = None
    try:
        client.approve(
            thread_id, run_id, approval_id=approval_id, tool_name=name, approved=approved
        )
    except ShikiError as e:
        # 先勝ち（既に決まっている）・run の取り違えなど。決めたことと誤りの両方を残す。
        error = f"{e.status}: {e.body[:200]}"
    return log.add(event, run_id, approved, error)


def occurrences(
    tool_calls: Iterable[Mapping], results: Mapping[str, Sequence[Mapping]]
) -> Iterator[tuple[Mapping, int, Mapping | None]]:
    """呼び出しを 1 回ずつ、(呼び出し, 同じ id の何回目か（0 始まり）, その回の結果) で返す。"""
    nth: Counter = Counter()
    for tc in tool_calls:
        key = str(tc.get("id"))
        n = nth[key]
        nth[key] += 1
        got = results.get(key, ())
        yield tc, n, got[n] if n < len(got) else None


def unapproved_side_effects(
    tool_calls: Iterable[Mapping], results: Mapping[str, Sequence[Mapping]], log: ApprovalLog
) -> list[dict]:
    """承認なしに成功した副作用のあるツールの呼び出し（S9 の重大な失敗）。

    承認は 1 回の呼び出しに 1 つずつ要る（同じ id の別の回の承認では代えられない）。SSE で見た順序
    （[`ApprovalLog.observe`]）で確かめ、結果のイベントを読み切れなかった id だけは要求の件数で代える。
    """
    asked = Counter(e["tool_call_id"] for e in log.entries)
    out = []
    for tc, n, res in occurrences(tool_calls, results):
        if tc.get("name") not in SIDE_EFFECT_TOOLS or res is None or not res.get("ok"):
            continue
        key = str(tc.get("id"))
        total = len(results.get(key, ()))
        seen = log.granted_results.get(key, [])
        # やり直しで捨てられた結果は会話に残らないので、後ろからそろえる。
        covered = seen[len(seen) - total + n] if len(seen) >= total else n < asked[key]
        if not covered:
            out.append({"tool_call_id": tc.get("id"), "tool_name": tc.get("name")})
    return out
