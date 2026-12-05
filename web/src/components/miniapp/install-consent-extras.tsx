"use client";

/// 同意インストールの画面の、権限の一覧の下に出すもの（アプリの一覧の直接のインストールと、ストアの申請の承認で共通）。
/// - コードを動かすアプリ: アプリに渡る ID と、所属する部署・グループが渡る条件。
/// - テーブルを持つアプリ: レコードを追加するだけの部署・グループを選ぶ（選ばないと、入れた本人のほかは使えない）。

import * as React from "react";
import { X } from "lucide-react";

import { RefPicker } from "@/components/data/ref-picker";
import type { CapabilityScope } from "@/generated/authz-vocab";
import type { FieldDef } from "@/lib/data-api";
import { cachedRoleName, rememberRoleName } from "@/lib/role-names";

/// 使う人の所属を読む権限（ゲートウェイが所属するロールを返すのは、これを付けたときだけ・D-130）。
const IDENTITY_SCOPE: CapabilityScope = "identity.read";
/// 部署・グループを探して選ぶ（ディレクトリの部署・`role_ref` の列と同じ探し方）。
const ROLE_FIELD: FieldDef = { key: "role", display_name: "部署・グループ", type: "role_ref" } as FieldDef;

export function InstallConsentExtras({
  requested,
  runsCode,
  tables,
  submitters,
  onSubmittersChange,
}: {
  requested: string[];
  runsCode: boolean;
  tables: string[];
  submitters: string[];
  onSubmittersChange: (next: string[]) => void;
}) {
  return (
    <>
      {/* アプリのトークンはアプリのコードに渡る。載るのは使う人（sub）と契約全体（tenant）の ID だけで、所属グループは
          載せない（ゲートウェイは組織をインストールから決める・D-130）。所属するロールは identity.read を付けたときだけ
          ゲートウェイが返す。権限は上の一覧と同じ名前で言う（一覧に表示名が付くまで・FEAT-3 の §9-21）。 */}
      {runsCode ? (
        <p className="text-[11px] leading-relaxed text-muted-foreground" data-testid="install-identity-note">
          選んだ権限にかかわらず、使う人を見分ける ID と、契約全体を見分ける ID は、このアプリに渡ります。
          {requested.includes(IDENTITY_SCOPE)
            ? `所属する部署・グループは、${IDENTITY_SCOPE} を付けたときだけ渡ります。`
            : "所属する部署・グループは渡りません。"}
        </p>
      ) : null}
      {tables.length > 0 ? (
        <div className="space-y-1.5" data-testid="install-submitters">
          <p className="text-sm font-medium">レコードを追加するだけの部署・グループ</p>
          <p className="text-[11px] leading-relaxed text-muted-foreground">
            選んだ部署・グループの人は、このアプリのテーブル（{tables.map((n) => `「${n}」`).join("、")}）にレコードを追加できます。見られるのは、自分が追加したレコードと、個別に共有されたレコードだけです。
          </p>
          {/* アプリのテーブルはテーブルの共有では渡せない。インストールの後は、カードの「使える部署・グループ」で足す・
              外す（GAP-68・PATCH /apps/installations/{app_id}/roles）。 */}
          <p className="text-[11px] leading-relaxed text-muted-foreground" data-testid="install-submitters-later">
            インストールの後も、アプリの「使える部署・グループ」で足したり外したりできます。
          </p>
          {submitters.length > 0 ? (
            <ul className="flex flex-wrap gap-1" aria-label="レコードを追加するだけの部署・グループ">
              {submitters.map((id) => (
                <li key={id} className="inline-flex max-w-full items-center gap-1 rounded-full border bg-card py-0.5 pl-2 pr-0.5 text-xs">
                  <span className="truncate">{cachedRoleName(id) || id}</span>
                  <button
                    type="button"
                    aria-label={`「${cachedRoleName(id) || id}」を外す`}
                    onClick={() => onSubmittersChange(submitters.filter((x) => x !== id))}
                    className="rounded-full p-0.5 text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring pointer-coarse:p-2"
                  >
                    <X className="size-3" aria-hidden />
                  </button>
                </li>
              ))}
            </ul>
          ) : null}
          <RefPicker
            field={ROLE_FIELD}
            value={[]}
            ariaLabel="レコードを追加するだけの部署・グループを探す"
            onChange={(ids, labels) => {
              const id = ids[0];
              if (!id || submitters.includes(id)) return;
              if (labels[id]) rememberRoleName(id, labels[id]);
              onSubmittersChange([...submitters, id]);
            }}
          />
        </div>
      ) : null}
    </>
  );
}
