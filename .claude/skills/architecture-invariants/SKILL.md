---
name: architecture-invariants
description: shiki-platform のアーキテクチャ/セキュリティ不変条件の詳細チェックリスト。api・authz・storage・rag・chat・agent-core・sandbox・app-gateway・data 等のコードを書く/レビューする際、または認可・監査・公開API・構造化データに触れる際に使う。機能の設計・種類の一覧（enum・CHECK 制約・選択肢）・AI への説明（プロンプト・ツールの説明）・ひな形や見本を書く際にも、特定の顧客に寄っていないかを確かめるために使う。
---

# アーキテクチャ不変条件チェックリスト

docs/design.md を正本とする実装時の遵守事項。ここはチェックリストであり、設計の根拠・全体像は design.md を読むこと。

## 単一チョークポイント（design §1, §4.2, §4.5）

- ファイル I/O は StorageService を経由したか。実体（オブジェクトストア）に直接権限を持たせていないか。
- 認可判定は OpenFGA クライアント経由の単一の問いに帰着しているか。個別ハンドラに権限ロジックを散らしていないか。
- LLM 呼び出しは llm-gateway 経由か（フォールバック/トークン会計/Langfuse 計装/権限注入をそこで通す）。
- 「エンドポイント → 必要スコープ」は宣言的マップで一律強制し、ハンドラ個別チェックにしていないか。

## 認可コンテキスト（design §4.1）

- 全データアクセスは AuthContext { principal, org, tenant_id } を受け取っているか。アンビエント権限（暗黙のグローバル権限）に依存していないか。
- tenant_id を day-1 から保持しているか（SaaS マルチテナント前提）。tenant_id スコープの隔離境界を壊していないか。
  テナント表を読み書きする SQL は tenant 条件を持つこと（`scripts/check-tenant-sql.py` が quality ジョブで落とす）。
  条件は `tenant_id = <パラメータ>` を `AND` の等式で書く（`OR` の下・サブクエリだけ・`IS NOT NULL`・列側のキャストは
  条件にならない）。JOIN 先にも `AND o.tenant_id = u.tenant_id` を明示する（外部キーを根拠にしない）。org 列を持つ表
  （`tenant` 台帳を除く）は `org = <パラメータ>` も同じく必須（PIT-45）。これは querylint（`imanect-labs/querylint`）が
  構文木で検査する（既存分は `ci/querylint-baseline.json`・直し方は `pr` スキルの `references/gates.md`）。
  全テナント横断の保守処理など正当な例外は `// querylint: allow(<規則>) <理由>`（tenant・org なら `// tenant-sql: allow(<理由>)`・
  `// org-sql: allow(<理由>)` も可）で呼び出しの直前に明示し、理由を書けないなら条件を足す。
  新しいテナント表には migration で RLS（`ENABLE`・`FORCE`・`shiki_tenant_isolation`・0114 と同じ式）を付ける。テナントの行を
  触る新しい経路は `storage::db_tenant::begin_tenant_tx`、横断は `begin_cross_tenant_tx` を使う（docs/guides/db-maintenance.md §5）。

## 二段 authz（design §4.3, §4.10）

- RAG 検索は pre-filter（可読タグ）＋ post-filter（OpenFGA 検証）の両方を通すか。片方が壊れても権限が守られるか。
- 構造化データ（crates/data）は テーブル ReBAC ＋ クエリ時述語(ABAC, WHERE 強制付与) を通すか。集計・ビューでも述語が適用されバイパス不可か。
- 公開 API（app-gateway）は 二重ゲート = アプリスコープ ∩ ユーザー ReBAC を満たすか。B2 は token-exchange でユーザー代理を維持しているか（confused-deputy 防御）。

## トレイト差し替え点（design §3.1）

- cloud/onprem の差は ObjectStore / VectorStore / LlmProvider / Sandbox / DocumentParser / EmbeddingProvider のトレイト実装に閉じているか。アプリ本体に分岐を持ち込んでいないか。

## codegen を正とする（design §4.1, §5）

- 型は Rust → OpenAPI(utoipa) → openapi-typescript、SSE イベント型は ts-rs/typeshare で生成し、手書き型を作っていないか。
- 認可語彙（OpenFGA relation／能力スコープ <能力>.<操作>／許可ツール名／宣言的アクション ID）を単一定義から Rust enum ＋ TS 型へ生成しているか。実在しない relation/スコープ/ツール名を閉じた集合で弾けるか（LLM ハルシネーション境界）。

## 監査・可観測性（design §4.9）

- 認可・引用 chunk の監査ログと Langfuse を trace_id で突合できるよう種を蒔いているか。
- 新しく足す span 属性と span 内のログのフィールドは design §4.9 の allowlist（ID・システム定義の名前・列挙値・数値）だけか。ユーザーやミニアプリが付けた名前を載せていないか（ツールは ID）。本文・検索語・SQL の値・エラー文言・メール等を載せていないか（エラーは種別だけ）。外部プロバイダ・公開 Web への HTTP に `traceparent` を注入も（受け取ったものの）転送もしていないか。外部のリクエスト ID は形式（英数字と `-_.`・128 文字以内）を確かめてから載せているか。

## 特定の顧客に寄せない

本体（コード・migration・AI への説明・ひな形・テスト・docs）は、どの会社でも使える形にする。確かめること:

1. **業種の違う 3 社で試す。** 製造、小売、学校の普通のデータや業務を 1 つずつ当てはめる。断られる、「その他」ばかりになる、言葉の意味が通らない、のどれかがあれば寄っている。
2. **本体の外で受けられないか。** 設定、スキル、テンプレート、利用者が作る表や列で足りるなら、本体に入れない。
3. **閉じた一覧（enum・CHECK 制約・JSON スキーマの選択肢）は、どの会社でも数え切れるか。** 数え切れないなら、自由な文か、利用者が足せる形にする。
4. **例が偏っていないか。** AI への説明、画面の文言、テスト、見本の列名が、1 つの業種や 1 つの公開データのものになっていないか。

| 寄っている | 直し方 |
| --- | --- |
| 線の意味を 16 種類に固定し、合わない線を断る | 向きと自由な文にする。1 社の分類はスキルかテンプレートに書く |
| ある公開データだけの値の書き方を、全員が使う道具で変換する | 本体は標準の形だけを読む。読めない値は、読めないことと件数を伝える |
| AI への説明の列名の例が、1 つの業種の表のもの | 「売上日」「数量」「区分」のような、どの会社にもある例にする |
| 特定の組織の役職や部署の名前で分岐する | 権限・ロール・設定で表す |

寄りではないもの（止めない）: 標準規格と国の制度（和暦、郵便番号、都道府県の一覧、消費税など）、多くの会社が使うファイル形式や認証の方式、
顧客の要望がきっかけでも 3 社の確かめに通る機能。

見つけたときの書き方: 場所（ファイルと行）／何が寄っているか／ほかの会社で何が起きるか／直し方（外す、一般の例に替える、
設定・スキル・データに移す）。今の変更の範囲なら直し、範囲の外なら提案だけにする。顧客が分かる言葉は書かない。

## 正しさ・セキュリティクリティカル領域

sandbox-orchestrator / fuse / agent-core ループ / RAG 二段authz / app-gateway(OAuth2・token-exchange・二重ゲート) / data 行レベル述語エンジン は正しさ・セキュリティクリティカル。境界を明確にし、人がレビューする。OpenFGA relation schema の決定は人が握る。
