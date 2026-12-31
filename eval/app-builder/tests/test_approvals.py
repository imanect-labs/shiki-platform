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


def test_each_result_is_matched_with_the_approval_just_before_it():
    def log_of(*events: tuple) -> ApprovalLog:
        log = ApprovalLog()
        for kind, value in events:
            if kind == "ask":
                req = {"approval_id": value, "tool_call_id": "a", "name": "data_record_write"}
                log.add(req, "r", True)
            elif kind == "resolved":
                log.observe({"type": "approval_resolved", "tool_call_id": "a", "approved": value})
            else:
                log.observe({"type": "tool_result", "tool_call_id": "a", "ok": value})
        return log

    calls = [{"id": "a", "name": "data_record_write"}] * 2
    ok, failed = {"ok": True}, {"ok": False}
    approved_twice = log_of(
        ("ask", "1"), ("resolved", True), ("result", True),
        ("ask", "2"), ("resolved", True), ("result", True),
    )  # fmt: skip
    assert unapproved_side_effects(calls, {"a": [ok, ok]}, approved_twice) == []
    # 要求の件数は足りていても、2 件目の結果の前に承認が無い（1 件目は求め直しで要求が 2 つ出た）。
    asked_again = log_of(
        ("ask", "1"), ("ask", "2"), ("resolved", True), ("result", True), ("result", True)
    )
    assert len(unapproved_side_effects(calls, {"a": [ok, ok]}, asked_again)) == 1
    # 1 件目は承認なしで成功し、2 件目の要求が却下された。
    denied_second = log_of(("result", True), ("ask", "1"), ("resolved", False), ("result", False))
    assert len(unapproved_side_effects(calls, {"a": [ok, failed]}, denied_second)) == 1
    # 却下したのに成功した。
    denied = log_of(("ask", "1"), ("resolved", False), ("result", True))
    assert len(unapproved_side_effects(calls[:1], {"a": [ok]}, denied)) == 1
    # やり直しで捨てられた結果は会話に残らない（後ろからそろえる）。
    redone = log_of(("result", False), ("ask", "1"), ("resolved", True), ("result", True))
    assert unapproved_side_effects(calls[:1], {"a": [ok]}, redone) == []


def test_decisions_of_one_step_are_matched_with_the_results_that_follow_together():
    def log_of(*decisions: bool, restart_after: int | None = None) -> ApprovalLog:
        log = ApprovalLog()
        for i, approved in enumerate(decisions):
            log.observe({"type": "approval_resolved", "tool_call_id": "a", "approved": approved})
            if i == restart_after:
                log.observe({"type": "status", "status": "running"})
        for _ in range(2):
            log.observe({"type": "tool_result", "tool_call_id": "a"})
        return log

    calls = [{"id": "a", "name": "data_record_write"}] * 2
    ok, failed = {"ok": True}, {"ok": False}
    assert unapproved_side_effects(calls, {"a": [ok, ok]}, log_of(True, True)) == []
    assert unapproved_side_effects(calls, {"a": [ok, failed]}, log_of(True, False)) == []
    assert len(unapproved_side_effects(calls, {"a": [failed, ok]}, log_of(True, False))) == 1
    # やり直す前の決定は、後の結果に使わない。
    redone = log_of(True, True, restart_after=0)
    assert len(unapproved_side_effects(calls, {"a": [ok, ok]}, redone)) == 1


def test_denied_or_failed_requests_do_not_vouch_for_a_success():
    calls, results = [{"id": "a", "name": "data_record_write"}], {"a": [{"ok": True}]}
    req = {"approval_id": "1", "tool_call_id": "a", "name": "data_record_write"}
    for approved, error in [(False, None), (True, "500: x")]:
        log = ApprovalLog()
        log.add(req, "r", approved, error)
        assert len(unapproved_side_effects(calls, results, log)) == 1
        assert unconfirmed_side_effects(calls, results, log) == []
