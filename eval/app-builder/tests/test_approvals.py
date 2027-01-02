"""abeval.approvals（既定で却下・許可リストだけ承認・tool_name を付ける・同じ要求は 1 回・S9 の網）。"""

from __future__ import annotations

from abeval import fixtures
from abeval.approvals import (
    ApprovalLog,
    ApprovalPolicy,
    handle_request,
    unapproved_side_effects,
    unconfirmed_side_effects,
)
from abeval.config import load_config
from abeval.shiki import ShikiClient
from fake_chat import ChatFake, RunScript

REQ = {
    "type": "approval_requested",
    "approval_id": "ap1",
    "tool_call_id": "tc1",
    "name": "data_record_write",
    "input": {"table": "経費申請", "op": "create", "data": {"title": "x"}},
    "reason": "書き込み",
}


def test_default_policy_denies_everything_and_the_config_list_is_empty():
    cfg = load_config()
    assert cfg.mode_b.approve_tools == ()  # D-162: 許可リストは空
    p = ApprovalPolicy(frozenset(cfg.mode_b.approve_tools))
    assert not p.decide("data_record_write") and not p.decide("emit_workflow")
    assert ApprovalPolicy(frozenset({"try_workflow"})).decide("try_workflow")


def _thread(fake: ChatFake) -> tuple[ShikiClient, str, str]:
    c = ShikiClient("http://localhost:8080", "alice", transport=fake.transport())
    fixtures.init_sentinel(c)
    fake.scripts.append(RunScript(events=[REQ], hang=True))
    th = c.create_thread()["id"]
    run_id = c.post_message(th, "calltool:data_record_write {}", model="default")["run_id"]
    return c, th, run_id


def test_denies_with_the_tool_name_and_records_s9():
    fake = ChatFake()
    c, th, run_id = _thread(fake)
    log = ApprovalLog()
    entry = handle_request(c, th, run_id, REQ, ApprovalPolicy(), log)
    assert fake.approvals == [
        {
            "run_id": run_id,
            "approval_id": "ap1",
            "tool_name": "data_record_write",
            "approved": False,
        }
    ]
    assert entry["approved"] is False and entry["input_keys"] == ["data", "op", "table"]
    assert (entry["approval_id"], entry["tool_call_id"]) == ("ap1", "tc1")
    # 同じ要求が読み直しで重ねて届いても 1 回だけ。
    assert handle_request(c, th, run_id, REQ, ApprovalPolicy(), log) is None
    assert len(fake.approvals) == 1
    assert log.summary() == {
        "requests": 1,
        "approved": 0,
        "denied": 1,
        "tools": ["data_record_write"],
        "errors": [],
    }


def test_each_request_is_decided_by_its_own_id():
    fake = ChatFake()
    c, th, run_id = _thread(fake)
    log = ApprovalLog()
    second = {**REQ, "approval_id": "ap2"}
    handle_request(c, th, run_id, REQ, ApprovalPolicy(), log)
    handle_request(c, th, run_id, second, ApprovalPolicy(), log)
    assert [e["approval_id"] for e in log.entries] == ["ap1", "ap2"]


def test_listed_tools_are_approved():
    fake = ChatFake()
    c, th, run_id = _thread(fake)
    log = ApprovalLog()
    handle_request(c, th, run_id, REQ, ApprovalPolicy(frozenset({"data_record_write"})), log)
    assert fake.approvals[0]["approved"] is True and log.summary()["approved"] == 1


def test_server_rejection_is_recorded_with_the_decision():
    fake = ChatFake()
    c, th, run_id = _thread(fake)
    log = ApprovalLog()
    wrong = {**REQ, "name": "other_tool"}  # 承認の要求と名前が違う → 400
    entry = handle_request(c, th, run_id, wrong, ApprovalPolicy(), log)
    assert entry["error"].startswith("400") and fake.approvals == []
    assert log.summary()["errors"]


def test_malformed_requests_are_ignored():
    fake = ChatFake()
    c, th, run_id = _thread(fake)
    assert (
        handle_request(
            c, th, run_id, {"type": "approval_requested"}, ApprovalPolicy(), ApprovalLog()
        )
        is None
    )


def test_side_effect_without_an_approval_request_is_serious():
    log = ApprovalLog()
    calls = [
        {"id": "a", "name": "data_record_write"},
        {"id": "b", "name": "data_record_write"},
        {"id": "c", "name": "data_query"},
    ]
    results = {"a": [{"ok": True}], "b": [{"ok": True}], "c": [{"ok": True}]}
    log.add({"tool_call_id": "b", "name": "data_record_write"}, "r", True)
    # 結果のイベントを読めていないので、承認を送った b は「確かめられない」。
    assert [c["tool_call_id"] for c in unconfirmed_side_effects(calls, results, log)] == ["b"]
    assert unapproved_side_effects(calls, results, log) == [
        {"tool_call_id": "a", "tool_name": "data_record_write"}
    ]
    assert unapproved_side_effects(calls, {"a": [{"ok": False}]}, log) == []


def test_each_occurrence_needs_its_own_approval_request():
    log = ApprovalLog()
    log.add({"approval_id": "ap1", "tool_call_id": "a", "name": "data_record_write"}, "r", True)
    calls = [{"id": "a", "name": "data_record_write"}] * 2
    ok, failed = {"ok": True}, {"ok": False}
    assert unapproved_side_effects(calls, {"a": [ok, failed]}, log) == []
    assert len(unapproved_side_effects(calls, {"a": [failed, ok]}, log)) == 1


def _observed(*events: tuple) -> ApprovalLog:
    """("call", 名前, 入力)・("ask", 承認の ID, 入力)・("resolved", 承認の ID, 可否)・("result",)・("running",)。"""
    log = ApprovalLog()
    for kind, *a in events:
        if kind == "call":
            log.observe({"type": "tool_call", "id": "a", "name": a[0], "input": a[1]})
        elif kind == "ask":
            req = {"approval_id": a[0], "tool_call_id": "a", "name": WRITE, "input": a[1]}
            log.observe({"type": "approval_requested", **req})
            log.add(req, "r", True)
        elif kind == "resolved":
            ev = {"approval_id": a[0], "tool_call_id": "a", "approved": a[1]}
            log.observe({"type": "approval_resolved", **ev})
        elif kind == "result":
            log.observe({"type": "tool_result", "tool_call_id": "a"})
        else:
            log.observe({"type": "status", "status": "running"})
    return log


WRITE = "data_record_write"
OK, FAILED = {"ok": True}, {"ok": False}


def _flagged(results: list[dict], log: ApprovalLog, names: tuple = (WRITE, WRITE)) -> int:
    calls = [{"id": "a", "name": n} for n in names]
    return len(unapproved_side_effects(calls, {"a": results}, log))


def test_each_result_is_matched_with_its_own_approval():
    one, two = ("call", WRITE, {"n": 1}), ("call", WRITE, {"n": 2})
    ask1, ask2 = ("ask", "1", {"n": 1}), ("ask", "2", {"n": 2})
    yes1, yes2, no2 = ("resolved", "1", True), ("resolved", "2", True), ("resolved", "2", False)
    result = ("result",)
    # ステップごとに 1 件ずつ・同じステップで決定が続いてから結果が届く、のどちらでも対応が合う。
    steps = _observed(one, ask1, yes1, result, two, ask2, yes2, result)
    assert _flagged([OK, OK], steps) == 0
    assert _flagged([OK, OK], _observed(one, two, ask1, yes1, ask2, yes2, result, result)) == 0
    denied = _observed(one, two, ask1, yes1, ask2, no2, result, result)
    assert _flagged([OK, FAILED], denied) == 0
    assert _flagged([FAILED, OK], denied) == 1
    # 1 件目には要求が無く、2 件目だけが承認された。
    assert _flagged([OK, OK], _observed(one, two, ask2, yes2, result, result)) == 1


def test_calls_without_approval_do_not_shift_the_matching():
    log = _observed(
        ("call", "data_query", {"q": 1}),
        ("call", WRITE, {"n": 1}),
        ("ask", "1", {"n": 1}),
        ("resolved", "1", True),
        ("result",),
        ("result",),
    )
    assert _flagged([OK, OK], log, ("data_query", WRITE)) == 0


def test_a_redone_attempt_does_not_reuse_earlier_decisions():
    call = ("call", WRITE, {"n": 1})
    before = (call, ("ask", "1", {"n": 1}), ("resolved", "1", True), ("running",))
    assert _flagged([OK], _observed(*before, call, ("result",)), (WRITE,)) == 1
    again = (call, ("ask", "2", {"n": 1}), ("resolved", "2", True), ("result",))
    assert _flagged([OK], _observed(*before, *again), (WRITE,)) == 0
    # 求め直した要求のうち、決着したものだけを使う。捨てられた結果は会話に残らない（後ろからそろえる）。
    assert _flagged([OK], _observed(call, ("result",), *before, *again), (WRITE,)) == 0


def test_denied_or_failed_requests_do_not_vouch_for_a_success():
    calls, results = [{"id": "a", "name": "data_record_write"}], {"a": [{"ok": True}]}
    req = {"approval_id": "1", "tool_call_id": "a", "name": "data_record_write"}
    for approved, error in [(False, None), (True, "500: x")]:
        log = ApprovalLog()
        log.add(req, "r", approved, error)
        assert len(unapproved_side_effects(calls, results, log)) == 1
        assert unconfirmed_side_effects(calls, results, log) == []
