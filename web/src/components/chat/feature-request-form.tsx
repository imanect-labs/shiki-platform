"use client";

/// 会話の中の要望フォーム。形は Shiki が決め（AI の文は使わない）、入力欄は Yui の `app` の図で描く。
/// 押したら報告の API を呼ぶ。送るのは本人だけで、確かめる画面を必ず挟む。

import Link from "next/link";
import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import type { AppField, AppFigure } from "@imanect/yui";
import { YuiFigure, type AppActionEvent, type AppActionResult } from "@imanect/yui/react";

import type { components } from "@/generated/api";
import { fieldsFor, type Content } from "@/components/bug-reports/report-fields";
import { message, request, RequestError, statuses } from "@/components/bug-reports/report-views";
import { Button } from "@/components/ui/button";

type Schema = components["schemas"];
type Report = Schema["BugReport"];
type Detail = Schema["ReportDetail"];
type Policy = Schema["ReporterPolicy"];
type FieldKey = Schema["ReportField"];

const FIELDS = fieldsFor("feature_request");
const REQUIRED: ReadonlySet<FieldKey> = new Set(["title", "symptom"]);
const CONSENT = "consent";
const CHANGED_ELSEWHERE =
  "別の画面で内容が変わりました。この画面の内容で送るときは、もう一度「内容を確認する」を押してください。";

/// 書きかけの内容。会話の描き直しや別の会話への移動で消さない（画面を閉じるまで・端末には保存しない）。
///
/// 書き始めたときの版も持ち、その後に別の画面で保存されていたら、黙って上書きせずに知らせる。
const typed = new Map<string, { rev: number; content: Content }>();

function buildFigure(
  content: Content,
  policy: Policy,
  problem: { field: FieldKey; reason: string } | null,
): AppFigure {
  const fields: AppField[] = FIELDS.map(({ key, preview }) => ({
    key,
    // 断られた理由は欄の見出しに添える（Yui は外から欄ごとの誤りを受け取らない）。
    label: problem?.field === key ? `${preview}　※${problem.reason}` : preview,
    type: key === "title" ? "text" : "textarea",
    required: REQUIRED.has(key),
    initial: content[key],
  }));
  fields.push({
    key: CONSENT,
    label: "書いた内容を、組織の管理者と送信先に共有することに同意する",
    type: "toggle",
    required: false,
    initial: false,
  });
  return {
    kind: "app",
    title: "",
    refs: [],
    sections: [
      {
        title: "機能の要望を送る",
        desc: `まだ送っていません。会話や添付は送りません。個人情報や社内文書の内容は書かないでください。\n${destination(policy)}${approval(policy)}`,
        fields,
        // 行き先（target）は使わない。確認の文が「会話に送ります」に固定されるので、確認は Shiki が描く。
        actions: [{ id: "a1", label: "内容を確認する", target: { kind: "chat" }, confirm: false }],
      },
    ],
  };
}
function destination(policy: Policy) {
  return policy.destination_available
    ? "送信先は imanect の開発です。送った後に取り下げても、送信先の記録は消えません。"
    : "送信先はまだ決まっていません。組織の中で保留にし、外部には送りません。";
}
function approval(policy: Policy) {
  if (!policy.destination_available) return "";
  return policy.policy.require_approval
    ? "組織の管理者が承認すると送られます。"
    : "管理者の承認なしで送られます。";
}

export function FeatureRequestForm({ reportId }: { reportId: string }) {
  const [report, setReport] = useState<Report | null>(null);
  const [policy, setPolicy] = useState<Policy | null>(null);
  const [hidden, setHidden] = useState(false);
  const [loadError, setLoadError] = useState("");
  const load = useCallback(async () => {
    try {
      const [detail, latest] = await Promise.all([
        request<Detail>(`/bug-reports/${reportId}`),
        request<Policy>("/bug-reports/policy"),
      ]);
      setPolicy(latest);
      setReport(detail.report);
      setLoadError("");
      return detail.report;
    } catch (e) {
      if (e instanceof RequestError && (e.status === 403 || e.status === 404)) setHidden(true);
      else setLoadError(message(e));
      return null;
    }
  }, [reportId]);
  useEffect(() => {
    void load();
  }, [load]);
  // 送った後の状態は、ほかの画面から戻ったときに取り直す。書いている間は取り直さない。
  const settled = report !== null && report.status !== "draft";
  useEffect(() => {
    if (!settled) return;
    const refresh = () => void load();
    window.addEventListener("focus", refresh);
    return () => window.removeEventListener("focus", refresh);
  }, [settled, load]);

  if (hidden)
    return <p className="my-3 text-xs text-muted-foreground">要望のフォームは、頼んだ本人にだけ表示されます（保存期間が過ぎると、本人にも表示されません）。</p>;
  if (!report || !policy)
    return loadError ? (
      <p role="alert" className="my-3 text-sm text-destructive">
        {loadError}{" "}
        <button type="button" className="underline" onClick={() => void load()}>
          もう一度読み込む
        </button>
      </p>
    ) : (
      <p role="status" className="my-3 text-sm text-muted-foreground">
        要望のフォームを読み込んでいます…
      </p>
    );
  if (report.status !== "draft") return <Settled report={report} />;
  // 別の画面で種別を変えた下書きを、要望として見せたまま送らない。
  if (report.content.category !== "feature_request")
    return (
      <p className="my-3 text-sm">
        この下書きは、別の画面で種別が変わりました。{" "}
        <Link className="underline" href={`/bug-reports/${report.id}`}>
          下書きを開く
        </Link>
      </p>
    );
  if (!policy.policy.enabled || !policy.policy.allow_content_sharing)
    return (
      <p className="my-3 text-sm text-muted-foreground">
        組織の設定が変わったため、いまは要望を送れません。
      </p>
    );
  return <Draft report={report} policy={policy} setReport={setReport} reload={load} />;
}

function Settled({ report }: { report: Report }) {
  const cancelled = report.status === "cancelled";
  return (
    <section
      className="my-3 max-w-[720px] space-y-1 rounded-xl border p-4 text-sm"
      aria-label="機能の要望"
      role="status"
    >
      <p className="font-medium">
        {cancelled ? "この要望は送りませんでした" : "要望を受け付けました"}
      </p>
      <p className="break-words text-muted-foreground">{report.content.title}</p>
      {cancelled ? null : (
        <p>
          状態：{statuses[report.status]}　
          <Link className="underline" href={`/bug-reports/${report.id}`}>
            詳しく見る
          </Link>
        </p>
      )}
    </section>
  );
}

function Draft({
  report,
  policy,
  setReport,
  reload,
}: {
  report: Report;
  policy: Policy;
  setReport: (report: Report) => void;
  reload: () => Promise<Report | null>;
}) {
  // 欄の初期値。打つたびに変えると Yui の図を作り直すので、入れ直すときだけ変える。
  const [seed, setSeed] = useState(() => ({
    key: 0,
    content: typed.get(report.id)?.content ?? report.content,
  }));
  const [problem, setProblem] = useState<{ field: FieldKey; reason: string } | null>(null);
  const [elsewhere, setElsewhere] = useState<Content | null>(() => {
    const mine = typed.get(report.id);
    return mine && mine.rev !== report.rev ? report.content : null;
  });
  const [confirming, setConfirming] = useState<Content | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const inFlight = useRef(false);
  const root = useRef<HTMLElement>(null);
  const heading = useRef<HTMLParagraphElement>(null);
  const submitKey = useRef<{ rev: number; key: string } | null>(null);
  const figure = useMemo(
    () => buildFigure(seed.content, policy, problem),
    [seed, policy, problem],
  );

  useEffect(() => {
    if (confirming) heading.current?.focus();
  }, [confirming]);
  /// 欄へカーソルを移す。押した直後の欄は Yui が止めているので、使えるようになるまで数フレーム待つ。
  function focusField(key: string, frames = 30) {
    requestAnimationFrame(() => {
      const field = root.current?.querySelector<HTMLInputElement>(
        `[id*="-${key}-"]:is(input, textarea), [aria-labelledby*="-${key}-"][role=switch]`,
      );
      if (field && !field.disabled) field.focus();
      else if (frames > 0) focusField(key, frames - 1);
    });
  }

  /// 打った内容を控える。Yui は途中の値を知らせないので、欄の id（`…-<key>-<番号>`）から読む。
  function remember(e: FormEvent<HTMLElement>) {
    const el = e.target as HTMLInputElement | HTMLTextAreaElement;
    const key = FIELDS.find((f) => el.id?.includes(`-${f.key}-`))?.key;
    if (!key) return;
    const mine = typed.get(report.id) ?? { rev: report.rev, content: seed.content };
    typed.set(report.id, { ...mine, content: { ...mine.content, [key]: el.value } });
  }

  /// 競合したときに最新の状態を読む。もう下書きでなければ、画面は受付済みの表示に変わる。
  async function resync(mine: Content): Promise<string> {
    const latest = await reload();
    if (!latest) return "最新の状態を読み込めませんでした。もう一度お試しください。";
    const changed = FIELDS.some(({ key }) => latest.content[key] !== mine[key]);
    // 知らせたので、次に確かめるときは最新の版を元にする。
    typed.set(report.id, { rev: latest.rev, content: mine });
    setElsewhere(changed ? latest.content : null);
    return CHANGED_ELSEWHERE;
  }

  async function check(e: AppActionEvent): Promise<AppActionResult> {
    const content: Content = { ...report.content, category: "feature_request" };
    for (const { key } of FIELDS) content[key] = String(e.values[key] ?? "").trim();
    setProblem(null);
    setElsewhere(null);
    setError("");
    if (e.values[CONSENT] !== true) {
      focusField(CONSENT);
      return { ok: false, message: "送るには、共有への同意が必要です。" };
    }
    try {
      if (FIELDS.some(({ key }) => content[key] !== report.content[key])) {
        const saved = await request<Report>(`/bug-reports/${report.id}`, "PATCH", {
          expected_rev: report.rev,
          content,
        });
        typed.set(report.id, { rev: saved.rev, content });
        setReport(saved);
      }
      setConfirming(content);
      return { ok: true, message: "内容を保存しました。" };
    } catch (err) {
      if (err instanceof RequestError && err.status === 409)
        return { ok: false, message: await resync(content) };
      if (err instanceof RequestError && err.field) {
        const label = FIELDS.find((f) => f.key === err.field)?.preview ?? "";
        setProblem({ field: err.field, reason: err.message });
        focusField(err.field);
        return { ok: false, message: `「${label}」を直してください。${err.message}` };
      }
      return { ok: false, message: message(err) };
    }
  }

  async function act(run: () => Promise<Report>, retry: string) {
    if (inFlight.current) return;
    inFlight.current = true;
    setBusy(true);
    setError("");
    try {
      const next = await run();
      typed.delete(report.id);
      setReport(next);
    } catch (e) {
      // 通信が切れると、受け付けられたかが分からない。状態を読み直し、受付済みならそちらを出す。
      const conflict = e instanceof RequestError && e.status === 409;
      const latest = await reload();
      if (latest?.status === "draft" || !latest) {
        setError(
          conflict
            ? "別の画面で内容か受付の設定が変わりました。戻って、内容と送信先を確かめてください。"
            : e instanceof RequestError
              ? message(e)
              : latest
                ? retry
                : "通信が切れ、結果を確かめられませんでした。もう一度押しても、二重には送られません。",
        );
        if (conflict && latest) setElsewhere(latest.content);
      } else {
        typed.delete(report.id);
      }
    } finally {
      inFlight.current = false;
      setBusy(false);
    }
  }
  const submit = () =>
    act(() => {
      if (submitKey.current?.rev !== report.rev)
        submitKey.current = { rev: report.rev, key: crypto.randomUUID() };
      return request<Report>(
        `/bug-reports/${report.id}/submit`,
        "POST",
        {
          expected_rev: report.rev,
          policy_rev: policy.policy.rev,
          destination_version: policy.destination_version,
          consent: true,
          notice_version: "bug-report-v1",
        },
        submitKey.current.key,
      );
    }, "通信が切れました。まだ受け付けられていないので、もう一度送ってください。");
  const dismiss = () =>
    act(
      () =>
        request<Report>(`/bug-reports/${report.id}/cancel`, "POST", { expected_rev: report.rev }),
      "通信が切れました。もう一度お試しください。",
    );
  const conflicted =
    confirming !== null && FIELDS.some(({ key }) => confirming[key] !== report.content[key]);
  function back() {
    setConfirming(null);
    setError("");
    focusField("title");
  }

  return (
    <section
      ref={root}
      className="my-3 max-w-[720px] space-y-3"
      aria-label="機能の要望のフォーム"
      onInput={remember}
    >
      {/* 確かめている間も外さない（Yui の欄の値は部品の中にあり、外すと消える）。 */}
      <div
        hidden={confirming !== null}
        className="[&_[data-field=text]]:col-span-full [&_[data-field=toggle]]:col-span-full"
      >
        <YuiFigure key={seed.key} figure={figure} onAction={check} />
      </div>
      {confirming ? (
        <div className="space-y-3 rounded-[14px] border p-4 text-sm" aria-busy={busy}>
          <p ref={heading} tabIndex={-1} className="text-[15px] font-semibold outline-none">
            この内容で送りますか
          </p>
          <dl className="space-y-2">
            {FIELDS.map(({ key, preview }) => (
              <div key={key}>
                <dt className="text-muted-foreground">{preview}</dt>
                <dd className="whitespace-pre-wrap break-words">
                  {confirming[key] || "（書いていません）"}
                </dd>
              </div>
            ))}
          </dl>
          <p className="text-muted-foreground">
            送るのは上の内容だけです。書いた内容の共有に同意しています。{destination(policy)}
            {approval(policy)}
          </p>
          <div className="flex flex-wrap gap-2">
            <Button disabled={busy || conflicted} onClick={() => void submit()}>
              {busy ? "送っています…" : "この内容で送る"}
            </Button>
            <Button variant="outline" disabled={busy} onClick={back}>
              戻って直す
            </Button>
          </div>
        </div>
      ) : (
        <Button variant="ghost" size="sm" disabled={busy} onClick={() => void dismiss()}>
          送らない
        </Button>
      )}
      {error ? (
        <p role="alert" className="text-sm text-destructive">
          {error}
        </p>
      ) : null}
      {elsewhere && !confirming ? (
        <div className="space-y-2 text-sm">
          <p>別の画面で保存した内容があります。上は、この画面で書いた内容です。</p>
          <Button
            variant="outline"
            size="sm"
            onClick={() => {
              typed.delete(report.id);
              setSeed({ key: seed.key + 1, content: elsewhere });
              setElsewhere(null);
            }}
          >
            別の画面の内容を読み込む
          </Button>
        </div>
      ) : null}
    </section>
  );
}
