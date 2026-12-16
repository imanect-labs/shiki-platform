# 並行 / 将来トラック

> フェーズの直線（Phase 0→8）に乗らない作業を、トラックごとにまとめる。
> 各トラックは独立した起動タイミングを持ち、対応する基盤フェーズが安定してから着手する。
> タスク粒度は各 Phase ファイルと同じ**イシュー粒度**（1タスク=1 GitHub Issue）。
> task ID はトラック接頭辞（SK / V2 / SAAS / GUI2 / BR / ASR / JTD / AB）を使う。
> 関連: [要件定義書](../requirements.md)（6. スコープ外/将来, FR-1.1 skillex 連携）/ [設計書](../design.md) / [ROADMAP](../roadmap.md)

---

## トラックWF — ワークフロー基盤エンジン核心の前倒し（task ID は 10.x のまま）

> **2026-07-07 決定（#121）**: Phase 10 の **Stage A（エンジン核心）を Phase 5〜9 と並走で前倒し**する。
> 本トラックは原則として新規タスクを定義せず——**タスク定義・Stage 分割（A/B）・実行順・DoD の正本は
> [phase-10.md](./phase-10.md) 冒頭の「部分前倒し」節**であり、task ID は 10.x（＋前提の 6.1）をそのまま使う
> （接頭辞トラックの例外。同一タスクに二重 ID を与えない）。
> **唯一の新規タスクは `P10-A0`（outbox の per-consumer fan-out 化・10.3 の前提）**で、これも定義の正本は
> phase-10.md（Task P10-A0）に置く（この節ではタスクを定義しない方針の明示的な例外）。
> 詳細設計は [docs/workflow/](../workflow/README.md)（#119）が正本。

- **Stage A 対象**: P10-A0（outbox fan-out・新設）・10.0（durable 切り出し・新設）・10.1a・10.2・10.3・10.4a・10.5・10.6a・10.7・10.8・10.9・10.10。
  前提は **6.1（artifact 共通枠）の先行実施＋P10-A0（outbox の per-consumer fan-out 化）**。
- **Stage B（Phase 6/9 合流後）**: 10.1b・10.4b・10.6b・10.11〜10.15（skill・dnd・AI 編集・実行履歴 UI・data 系ノード）。

---

## トラックSK — llm-gateway 外部クライアント連携（skillex）（接頭辞 SK.x）

> **2026-09-29 決定（human）**: 旧「SaaS 共有コントロールプレーン＆skillex 統合」（User 統一・サービスアクセス権・
> 統一請求・統一シェル＋マイクロフロントエンド）は**廃止**（運用負荷／shiki と skillex の顧客が重ならない）。
> 実装済みは realm の `skillex` client と CI の疎通 smoke のみ（`contracts/` は未作成・SK.3〜SK.7 は未着手）。
> 詳細境界は `docs/requirements.md` FR-1.1 / `docs/design.md` §4.1.1・§4.5、契約は `docs/auth/skillex-identity.md`。

- **目的**: llm-gateway を**全社共通 LLM ゲートウェイ**とし、社内他製品（最初の外部クライアント＝skillex）が
  **machine-to-machine** で呼べるようにする。shiki-server が同一バイナリで外部クライアント向け LLM API を公開し、
  会計・監査・Langfuse・認可のチョークポイントは内部利用と同じ経路を通す（llm-gateway は in-process のまま）。
- **範囲外**: ユーザー認証の共有（skillex は SaaS/オンプレとも自前の専用 Keycloak）、サービスアクセス権、統一請求、統一管理画面。
  shiki 自身の SaaS コントロールプレーン（Keycloak・テナント・ベンダーコンソール・課金）は **トラック SAAS / Phase 12** の範囲。
  **オンプレは対象外**（skillex オンプレはローカル vLLM を使う）。
- **契約の正本**: skillex は**別リポ**。**shiki repo `contracts/`**（未作成）に外部 LLM API 仕様＋m2m トークン契約
  （issuer・`aud`・`azp`・scope）＋後方互換ポリシのみを置く（SK.8 で作成）。
- **タイミング**: skillex 側の必要時期に合わせて並行。skillex を**ブロックしないこと**を優先。
  llm-gateway の別サービス化は 3 つ目の消費者が現れるまで保留。

### タスク一覧

| ID | タイトル | area | 依存 |
|----|---------|------|------|
| SK.1 | llm-gateway 外部クライアント登録（realm `shiki` の `skillex` client・`aud=shiki-llm`）〔縮小〕 | auth | 0.2 |
| SK.2 | 外部クライアント用 m2m トークン（client_credentials, `aud=shiki-llm`）の検証〔一般化〕 | auth | SK.1 |
| ~~SK.3~~ | ~~サービスアクセス権モデル（統一）×サービス内認可（分離）の境界実装~~ **廃止（2026-09-29）** | – | – |
| ~~SK.4~~ | ~~skillex web app 向け認証認可エンドポイント連携~~ **廃止（2026-09-29）** | – | – |
| SK.5 | 外部クライアントトークンの監査・失効・ローテーション | auth | SK.2, SK.8 |
| ~~SK.6~~ | ~~共有コントロールプレーン：Org・メンバー招待・サービスアクセス権＋管理ダッシュボード~~ **skillex 部分廃止・残りは SAAS.6 / Phase 12 へ移管** | – | – |
| ~~SK.7~~ | ~~統一請求：Org単位1請求・サービス別内訳＋利用量集約イベント受信~~ **廃止（2026-09-29）** | – | – |
| SK.8 | 外部クライアント向け LLM API エンドポイント＋クライアント別会計＋`contracts/` | api | SK.2, 3.2 |

---

### Task SK.1: llm-gateway 外部クライアント登録（縮小）
- **area**: auth / **path**: `deploy/keycloak/`, `docs/auth/skillex-identity.md`
- **依存**: 0.2（Keycloak/OIDCログイン配線）
- **2026-09-29**: 旧「共有 realm 設計＋skillex を同一 realm へフェデレート」から、**外部クライアントの client 登録のみ**に縮小。
- **仕様**:
  - realm `shiki` に外部クライアント用の confidential client（service account）を登録する（最初は `skillex`）。
  - service account は**テナント属性（`tenant` claim）を持たない**。外部クライアント API は通常のテナント解決を使わない（SK.8）。
  - `aud=shiki-llm` を audience mapper で付与する。ユーザーフェデレーションは行わない。
- **受け入れ条件**:
  - [x] `skillex` client が realm に登録され、client_credentials で `aud=shiki-llm` のトークンを取得できる（CI compose smoke）
  - [ ] service account がテナント属性を持たないことが確認・文書化される

### Task SK.2: 外部クライアント用 m2m トークン（一般化）
- **area**: auth / **path**: `crates/api`, `crates/auth`
- **依存**: SK.1
- **2026-09-29**: 旧「skillex DLC/LLM 用トークン発行（client credentials / token exchange）」を外部クライアント全般へ一般化。
  token exchange（ユーザー文脈）は範囲外。
- **仕様**:
  - OAuth2 client_credentials・`aud=shiki-llm` のトークンを、外部クライアント LLM API の入口で検証する
    （`iss`/`aud`/`azp` の**厳密検証**、登録済み `azp` のみ受理）。
  - **shiki の通常ユーザー API は m2m トークンを拒否**する（confused-deputy 防御・PIT-27）。
  - 検証手順（JWKS・`iss`/`aud`/`azp`）を契約として文書化する。
- **受け入れ条件**:
  - [ ] `aud`/`iss`/`azp` のいずれかが不一致のトークンが拒否される
  - [ ] m2m トークンで shiki の通常ユーザー API を叩くと拒否される（テストで担保）
  - [ ] 検証手順が文書化され、サンプルで検証成功する

### ~~Task SK.3: サービスアクセス権モデル（統一）×サービス内認可（分離）の境界実装~~
- **廃止（2026-09-29）**: User・サービスアクセス権を skillex と共有しないため不要。

### ~~Task SK.4: skillex web app 向け認証認可エンドポイント連携~~
- **廃止（2026-09-29）**: skillex web app は自前の IdP（専用 Keycloak）へログインし、shiki の realm を使わない。

### Task SK.5: 外部クライアントトークンの監査・失効・ローテーション
- **area**: auth / **path**: `crates/api`, `crates/auth`, `deploy/keycloak/`
- **依存**: SK.2, SK.8（監査・失効の対象となる外部クライアント LLM API が SK.8 で実装されるため。外部クライアントへの本番公開は SK.5 完了後）
- **2026-09-29**: 対象を skillex から**外部クライアント全般**へ。
- **仕様**:
  - 外部クライアントによる LLM API 呼び出しを `azp` 付きで監査ログに記録し、shiki の監査と突合可能にする。
  - client secret / 署名鍵のローテーション手順、失効（client 無効化・secret 再発行）を整備する。
  - Keycloak の client 無効化だけでは発行済み JWT が exp まで有効（realm 既定 `accessTokenLifespan` 1800 秒）なため、
    ゲートウェイ側に**取り消し可能な登録 `azp` 許可リスト**をリクエスト毎に照合し、m2m トークンの TTL を短くする。
  - **失効の正は許可リスト**。失効は単一の管理操作で「許可リストから削除 → Keycloak の client 無効化」の順に行い、
    許可リスト削除の時点で発行済みトークンも拒否されるようにする（Keycloak だけを操作する経路を作らない）。
- **受け入れ条件**:
  - [ ] 外部クライアントの呼び出しが `azp` 付きで監査ログに残る
  - [ ] client secret/鍵のローテーション手順が文書化・実行できる
  - [ ] 失効操作（許可リスト削除＋client 無効化）の直後から、発行済みトークンが外部クライアント LLM API で拒否される

### ~~Task SK.6: 共有コントロールプレーン（Org・メンバー招待・サービスアクセス権＋管理ダッシュボード）~~
- **skillex 部分は廃止（2026-09-29）**: サービスアクセス権・統一「アカウント管理画面」（統一シェル＋マイクロフロントエンド合成・
  「シェル埋め込み／単独」両対応）は不要。shiki の管理画面は通常ページとして作る。
- **残り（shiki 自身の SaaS 機能）は移管**: メンバー招待・本番のグループ完全同期（SCIM）→ **SAAS.6**、
  管理ダッシュボード → **Phase 12**（12.2 顧客管理者ダッシュボード／12.4 ベンダーコンソール）。

### ~~Task SK.7: 統一請求（Org単位1請求・サービス別内訳＋利用量集約イベント受信）~~
- **廃止（2026-09-29）**: 統一請求はしない。shiki の顧客請求は SAAS.3、skillex の LLM 利用は SK.8 のクライアント別会計による
  製品間の内部原価精算。

### Task SK.8: 外部クライアント向け LLM API エンドポイント＋クライアント別会計（新設・2026-09-29）
- **area**: api / **path**: `crates/api`, `crates/llm-gateway`, `contracts/`
- **依存**: SK.2, 3.2（llm-gateway）
- **現状**: `aud=shiki-llm` のトークンを受け付けるエンドポイントは `crates/` に**未実装**。
- **仕様**:
  - shiki-server が**同一バイナリで**外部クライアント向け LLM API を公開する（OpenAI 互換を想定。パス・形は本タスクで確定。
    例: chat completions 相当）。llm-gateway は in-process のまま（design §4.5「別プロセス化しない」）。
  - **配置**: 現行 SaaS のプール型データプレーン（SAAS.1 フルプール）で提供する。顧客ごとの cell（将来オプション）を
    導入する場合は、外部クライアント用の ingress・配置先（共通 cell 等）を顧客 cell と分けて別途決める（要 human 判断）。
    任意の顧客 cell へ外部クライアントの要求を流さない。
  - 会計・監査・Langfuse・認可のチョークポイントは**内部利用と同じ経路**を通す（外部用の別経路を作らない）。
  - 会計は `azp` をキーにした**外部クライアント別名前空間**。消費側が渡す自社 org id は**会計ラベルのみ**（認可根拠にしない）。
    会計ラベルは `AuthContext.org` には入れず、会計レコードの別フィールドで運ぶ（`AuthContext` は認可スコープであり、
    未信頼の入力で切り替わってはならない）。
  - `contracts/` を作成し、外部 LLM API 仕様＋m2m トークン契約（issuer・`aud`・`azp`・scope）＋後方互換ポリシを置く。
  - **要 human 判断（着手前）**: m2m 呼び出しの `AuthContext { principal, org, tenant_id }` の作り方。llm-gateway の会計は
    `tenant_id`＋`org` を必須カラムとし（§4.5）、`tenant_id` が落ちる経路は作らない不変条件がある。案: 予約名前空間
    `tenant_id = "ext-<azp>"`（`validate_tenant_id` の禁止文字 `| : # @ /` を含まない形。`azp` 自体も同じ規則で検証し、
    顧客テナント ID と衝突しないよう `ext-` 接頭辞を顧客側で予約する）・`org` = サーバ側の固定値（例: `azp`）。
    外部クライアントに適用するモデルカタログ（許可モデル・単価）も併せて決める。
- **受け入れ条件**:
  - [ ] skillex の m2m トークンで外部クライアント LLM API から推論できる
  - [ ] 呼び出しが `azp` 別に会計され、テナントの会計（SAAS.3）と混ざらない
  - [ ] 消費側 org id を変えても認可結果が変わらない（会計ラベルのみ）
  - [ ] `contracts/` に API 仕様・トークン契約・後方互換ポリシが置かれる

---

## トラックV2 — 資料作成v2（ブラウザ内編集）（接頭辞 V2.x）

> 📝 **本トラックは [Phase 11](./phase-11.md) に昇格・統合（2026-07-05・#97）**。エディタは **Collabora Online に確定**
> （`OfficeSuite` トレイトで OnlyOffice への退路を確保・V2.1 の選定は完了扱い）。V2.2〜V2.5 は Phase 11 の
> Task 11.5〜11.8 が置き換える。以下は経緯記録として残す。

- **目的**: 資料作成 v1（ライブラリ生成）の上に、**ブラウザ内での Office 文書編集**を載せる。
  OnlyOffice Docs / Collabora Online を組み込み、AI 生成 → ユーザー手直し → 保存の一連フローを実現する。
  保存は StorageService 経由でバージョニングし、RAG へ再索引する。**自作エディタは最終手段**。
- **タイミング**: ~~Phase 7（資料作成 v1）の後~~ → **Phase 11 として実施**。

### タスク一覧

| ID | タイトル | area | 依存 |
|----|---------|------|------|
| V2.1 | エディタ選定（OnlyOffice Docs / Collabora 比較・PoC） | docgen | – |
| V2.2 | エディタ iframe 組込＋文書ロード | docgen | V2.1 |
| V2.3 | 保存コールバック（WOPI類似）→ StorageService 保存 | docgen | V2.2 |
| V2.4 | 保存後の RAG 再索引トリガ | docgen | V2.3 |
| V2.5 | AI生成→手直し→保存の一連フロー結線 | docgen | V2.3 |

---

### Task V2.1: エディタ選定（OnlyOffice Docs / Collabora 比較・PoC）
- **area**: docgen / **path**: `docs/design.md`, `deploy/`
- **依存**: なし（Phase 7 完了後に開始）
- **仕様**:
  - OnlyOffice Docs と Collabora Online を、docx/pptx/xlsx の編集互換性・ライセンス・
    オンプレ/エアギャップ適合・保存コールバック方式（WOPI 互換性）で比較し PoC する。
  - **自作は最終手段**。既製品で要件を満たせるかを先に確定する。
- **受け入れ条件**:
  - [ ] 両候補で docx/pptx/xlsx を開いて編集できる PoC が動く
  - [ ] 採用候補と決定根拠（互換性・ライセンス・オンプレ適合）が文書化される
  - [ ] エアギャップ環境での自己ホスト可否が確認される

### Task V2.2: エディタ iframe 組込＋文書ロード
- **area**: docgen / **path**: `web/`, `crates/api`
- **依存**: V2.1
- **仕様**:
  - 選定エディタを **iframe** で web app に組み込み、StorageService 上の文書 node を開く。
  - エディタ起動トークン/権限を発行し、閲覧者の ReBAC 権限を反映して開く（編集権限のチェック）。
- **受け入れ条件**:
  - [ ] StorageService 上の文書を iframe エディタで開ける
  - [ ] 編集権限のないユーザーは編集モードで開けない
  - [ ] 文書のバージョンを指定して開ける

### Task V2.3: 保存コールバック（WOPI類似）→ StorageService 保存
- **area**: docgen / **path**: `crates/api`, `crates/storage`
- **依存**: V2.2
- **仕様**:
  - エディタからの**保存コールバック（WOPI 類似）**を受ける API を実装し、編集結果を
    **StorageService 経由**で保存する（直バケット禁止・権限/監査/バージョニング適用）。
  - コンテンツアドレッシングで重複排除し、編集を新バージョンとして積む。
- **受け入れ条件**:
  - [ ] エディタでの保存が StorageService に新バージョンとして反映される
  - [ ] 保存が監査ログに記録される
  - [ ] バケット直アクセスを経由しない

### Task V2.4: 保存後の RAG 再索引トリガ
- **area**: docgen / **path**: `crates/storage`, `crates/rag`
- **依存**: V2.3
- **仕様**:
  - 保存による StorageService の**書込イベント**を契機に、編集後文書の RAG 増分再索引をトリガする
    （Phase 2 のインジェスト経路を再利用）。
  - 旧バージョンのチャンク失効と新バージョンの索引追加を整合させる。
- **受け入れ条件**:
  - [ ] ブラウザ内編集の保存後に検索が新内容を反映する
  - [ ] 旧バージョンのチャンクが検索に混入しない
  - [ ] 再索引が書込イベント経由で自動発火する

### Task V2.5: AI生成→手直し→保存の一連フロー結線
- **area**: docgen / **path**: `web/`, `crates/api`
- **依存**: V2.3
- **仕様**:
  - 資料作成 v1 の AI 生成物をエディタで開き、ユーザーが**手直し**して保存する
    一連の UX フローを結線する（生成 → 編集 → 保存 → 再索引）。
- **受け入れ条件**:
  - [ ] AI 生成した資料をそのままエディタで開いて編集できる
  - [ ] 手直し後の保存が v1 生成物と同じ node に新バージョンで載る
  - [ ] 生成→編集→保存がUIから連続して完結する

---

## トラックSAAS — マルチテナントSaaS 拡充（接頭辞 SAAS.x）

- **目的**: **SaaS は優先ターゲット**（requirements §1.1）。shiki の SaaS コントロールプレーン＋**フルプールのデータプレーン**（design §4.1）と
  認可コンテキストの `tenant_id` は **Phase 0 で day-1 導入済み**。本トラックはその上に
  **テナント分離の強制・オンボーディング自動化・課金/メータリング・プラン制限**を載せる。
  データプレーン完全相乗り（フルプール）は **SAAS.5 で達成済み・既定トポロジ**。
- **タイミング**: 課金/オンボーディング/プラン制限は SaaS 提供に向けて随時。専用ストア（cell）への昇格と
  テナント単位プール分割は、専用環境契約 or 数千社規模になったら。

### タスク一覧

| ID | タイトル | area | 依存 |
|----|---------|------|------|
| SAAS.1 | テナント分離の強制（データ/authz/ストレージ境界） | infra | Phase 0（day-1 tenant_id） |
| SAAS.2 | テナント・オンボーディング（プロビジョニング自動化） | infra | SAAS.1 |
| SAAS.3 | 課金・使用量メータリング | infra | SAAS.1 |
| SAAS.4 | プラン制限・クォータ enforcement | infra | SAAS.3 |
| SAAS.5 | データプレーン完全相乗り（フルプール）— ✅ 達成済み・**既定トポロジ** | infra | SAAS.1 |
| SAAS.6 | メンバー招待・グループ完全同期（SCIM）（旧 SK.6 の shiki 部分を移管） | auth | SAAS.2, 8.4 |

> ⚠️ 旧 SAAS.1「認可コンテキストへ `tenant_id` 追加」は **Phase 0 Task 0.5 に前倒し（day-1 で `AuthContext { principal, org, tenant_id }`）**。本トラックは tenant_id 継ぎ目の*実装*ではなく、その上の分離強制・運用・課金を扱う。

---

### Task SAAS.1: テナント分離の強制（データ/authz/ストレージ境界）
- **area**: infra / **path**: `crates/storage`, `crates/authz`, migrations
- **依存**: Phase 0（day-1 の `tenant_id` 付き認可コンテキスト）
- **決定（#84 / human）**: authz のテナント分離は **共有ストア＋識別子名前空間化**（フルプール）で実装する。
  FGA 識別子を `<type>:<tenant_id>|<local_id>` へ名前空間化し（区切り `|` = `authz::TENANT_SEP`）、
  生の識別子構築を `AuthContext::ns()`（[`authz::Namespace`]）のチョークポイントへ一本化して越境タプルを
  **型レベルで不能化**する。cell（顧客ごと専用ストア）は将来オプションとして残す（SAAS.5 と対）。
  → 旧 design.md「shiki データプレーン = 顧客ごと隔離セル」は authz については pool 採用へ更新（design.md §4.1）。
- **仕様**:
  - DB（行レベル/スキーマ）、authz store（識別子の tenant 名前空間化＝越境タプル不能化）、
    ストレージ（プレフィクス/バケット）、セッション（Redis キーの tenant_id スコープ）の各層でテナント境界を強制する。
  - cell 型では `tenant_id` 単一固定（`default`）でも動く後方互換（オンプレ＝シングルテナント）を保つ。
  - permission-aware RAG の検索/引用がテナント境界を越えないことを保証する。
  - 監査ハッシュチェーンも `tenant_id`＋org でスコープ（共用プール Postgres で越境連結しない）。
  - **オブジェクトストレージも tenant スコープ**: blob キー/PK を `{tenant_id}/{org}/{sha256}` へ（migration 0005・
    `content_address`）。同一 org slug を複数テナントが共有しても dedup 共有・hash 存在オラクル・refcount 破壊を防ぐ。
  - **`auth.tenancy=multi` の dev-only ゲート（`SHIKI_DEV_ALLOW_MULTI_TENANT`）を撤去**（全隔離層が tenant_id
    スコープになったため設定だけで運用可）。オンボーディング/課金/クォータ（SAAS.2〜4）は隔離とは独立の運用トラック。
- **受け入れ条件**:
  - [x] 全データアクセス・セッションが `tenant_id` 付きコンテキスト/キーを通る
  - [x] cell 型（単一テナント）・オンプレ構成が無変更で動作する（`tenant_id="default"` 名前空間で一様動作）
  - [x] あるテナントのデータが他テナントの検索/取得に一切現れない（authz タプルも境界を越えない）
  - [x] `tenant_id` 欠落／禁止文字／越境アクセスが fail-closed で拒否される
  - 注: SAAS.1 は #84（PR）で実装。role/部署共有（#76）はこの上に載る（PR-2）。

### Task SAAS.2: テナント・オンボーディング（プロビジョニング自動化）
- **area**: infra / **path**: `deploy/`, `crates/api`
- **依存**: SAAS.1
- **実装（#87 / #89）**: admin プレーン `POST/DELETE /admin/tenants`（provisioner service account の
  Bearer JWT ＋ azp 照合・設定なしなら fail-closed でルート不在）。tenant レジストリ
  （active→deleting→deleted・tombstone）・Keycloak admin REST（group/初期 admin・一時パスワード）・
  `StorageService::purge_tenant`（FGA タプル/オブジェクト/DB の整合撤去・audit は削除証跡として保持）。
  role メンバーシップはログイン時に IdP claims と **diff 同期**（reconciliation・離脱は次ログインで剥奪）。
  運用手順は `docs/guides/tenant-ops.md`。
- **受け入れ条件**:
  - [x] 新テナントを 1 操作で作成し初期 admin がログインできる
  - [x] テナント削除でデータ/authz/ストレージが整合的に撤去される
  - [x] プロビジョニングが冪等で再実行可能

### Task SAAS.3: 課金・使用量メータリング
- **area**: infra / **path**: `crates/api`, `crates/obs`
- **依存**: SAAS.1
- **仕様**:
  - テナント単位で使用量（トークン/ストレージ/ユーザー数/実行時間）を計測し、課金システムへ連携する。
  - llm-gateway のトークン会計（Phase 3）と監査を集計元に再利用する。
- **受け入れ条件**:
  - [ ] テナント別の使用量が正確に集計される
  - [ ] 集計が llm-gateway のトークン会計と一致する
  - [ ] 課金期間ごとの明細を出力できる

### Task SAAS.4: プラン制限・クォータ enforcement
- **area**: infra / **path**: `crates/api`, `crates/authz`
- **依存**: SAAS.3
- **仕様**:
  - プラン（Free/Pro/Enterprise 等）ごとの上限（ユーザー数・ストレージ・レート・機能フラグ）を定義し、
    認可コンテキスト評価時に enforcement する。
- **受け入れ条件**:
  - [ ] プラン上限を超える操作が拒否/抑制される
  - [ ] 機能フラグでプランごとに機能を出し分けられる
  - [ ] 上限到達がユーザーと管理者に通知される

### Task SAAS.5: データプレーン完全相乗り（フルプール）— ✅ 達成済み・**既定トポロジ**
- **area**: infra / **path**: `crates/storage`, `crates/authz`
- **依存**: SAAS.1
- **仕様**:
  - cell 隔離（顧客ごと隔離データプレーン）をやめ、**全テナント共有プール**へ寄せる。`tenant_id` 行分離を全層に全面適用しリソース効率を最大化する。
  - 強い隔離が要件の顧客向けには **cell（専用）を選べる二択**を残す（既定はプール）。
- 📌 **2026-07 正本化**: 本タスクの達成をもって**フルプールが SaaS の既定トポロジ**となった（cell は専用環境契約の
  オプションへ降格）。requirements/roadmap/phase-0/phase-8 側に残っていた「cell 隔離が正」の記述は実装と乖離して
  いたため一斉に修正済み。**この前提は「テナント数に比例して物理オブジェクト（索引・テーブル）が増える設計を
  禁じる」という制約を全フェーズへ課す**（→ Phase 15・[data-platform.md](../data-platform.md)）。
- **受け入れ条件**:
  - [x] 共有プールでテナント間データ漏れがゼロ（行/タプル/オブジェクト/セッション全層）— SAAS.1（#84）で達成
  - [x] cell（専用）とプール（相乗り）を構成で選択できる — `auth.tenancy=single/multi`
  - [x] 移行（cell→プール）がデータ整合を保って実行できる — `shiki-admin retenant`（#89・
    LEGACY→名前空間形式 / cell→pool の tenant リネーム。DB/FGA/オブジェクト/セッション一括・
    dry-run 既定・冪等。手順は `docs/guides/tenant-ops.md`）

### Task SAAS.6: メンバー招待・グループ完全同期（SCIM）（旧 SK.6 から移管・2026-09-29）
- **area**: auth / **path**: `crates/api`, `crates/authz`, `web/`
- **依存**: SAAS.2, 8.4（招待時の Keycloak ユーザー作成と FGA タプル付与は 8.4 の単一管理経路を拡張して行う）
- **経緯**: 旧 SK.6（共有コントロールプレーン）のうち、skillex と無関係な **shiki 自身の SaaS 機能**を移管。
  サービスアクセス権・統一シェル／マイクロフロントエンド合成は廃止（管理画面は Phase 12 の通常ページ）。
- **仕様**:
  - テナント管理者によるメンバー招待（メール招待→テナント参加）。招待 UI は 8.3、Keycloak/OpenFGA の整合 CRUD は 8.4 の経路を拡張し、
    別の管理経路を作らない。realm `shiki`（単一 realm・テナント=ユーザー属性 `tenant`／org=group）の上で行う。
  - 本番のグループ完全同期（SCIM 等）。現状はログイン時の diff 同期（#89・次ログインで剥奪）のみ。
  - オンプレ（シングルテナント）でも同じ経路で動く（本体を分岐させない）。
- **受け入れ条件**:
  - [ ] テナント管理者がメンバーを招待し、招待されたユーザーがそのテナントにのみ参加できる
  - [ ] IdP 側のグループ変更がログインを待たずに FGA の role タプルへ反映される
  - [ ] 招待・同期の操作が監査ログに残る

---

## トラックGUI2 — 任意コード生成UI（iframe隔離）（接頭辞 GUI2.x）

- **目的**: Phase 6 の**宣言的コンポーネント・カタログが窮屈**と判明したとき、
  **任意の React/TSX をサンドボックス iframe 内で実行**できるようにする。
  厳格 CSP・親アクセス禁止・ネット遮断・postMessage ブローカーで隔離し、
  **全データアクセスは認可済みバックエンド経由**に限定する（アンビエント権限なし）。
- **タイミング**: **宣言的カタログ（Phase 6）が窮屈と判明したら**。安全な宣言的方式を先に尽くした後の手段。

### タスク一覧

| ID | タイトル | area | 依存 |
|----|---------|------|------|
| GUI2.1 | サンドボックス iframe 実行環境＋厳格CSP | gui | – |
| GUI2.2 | 親アクセス禁止＋ネット遮断の隔離強制 | gui | GUI2.1 |
| GUI2.3 | postMessage ブローカー（認可済みバックエンド束縛） | gui | GUI2.2 |
| GUI2.4 | 任意 React/TSX ビルド＆ロードパイプライン | gui | GUI2.1 |
| GUI2.5 | 生成UIのアーティファクト化＆ReBAC共有 | gui | GUI2.3, GUI2.4 |

---

### Task GUI2.1: サンドボックス iframe 実行環境＋厳格CSP
- **area**: gui / **path**: `web/`
- **依存**: なし（Phase 6 の窮屈さが判明後に開始）
- **仕様**:
  - 生成 UI を **sandboxed iframe**（`sandbox` 属性最小化）で隔離実行する基盤を作る。
  - **厳格な CSP**（インラインスクリプト制限・許可 origin 限定・eval 方針）を適用する。
- **受け入れ条件**:
  - [ ] 生成 UI が sandboxed iframe 内でのみ描画される
  - [ ] CSP 違反のスクリプト/リソースがブロックされる
  - [ ] iframe が親と異なる origin/権限境界で動く

### Task GUI2.2: 親アクセス禁止＋ネット遮断の隔離強制
- **area**: gui / **path**: `web/`
- **依存**: GUI2.1
- **仕様**:
  - iframe 内コードから**親フレーム/親 DOM へのアクセスを禁止**し、
    **直接のネットワークアクセスを遮断**する（fetch/XHR/WebSocket を許可しない）。
  - 唯一の外部通路を後続の postMessage ブローカーに限定する。
- **受け入れ条件**:
  - [ ] iframe から親 window/DOM/Cookie にアクセスできない
  - [ ] iframe からの直接ネットワーク要求が遮断される
  - [ ] 隔離回避の試行がコンソール/監査で検出できる

### Task GUI2.3: postMessage ブローカー（認可済みバックエンド束縛）
- **area**: gui / **path**: `web/`, `crates/api`
- **依存**: GUI2.2
- **仕様**:
  - iframe ↔ ホスト間を **postMessage ブローカー**で仲介し、許可された**宣言済み・認可済み
    バックエンドアクションのみ**を呼べるようにする。**生成 UI にアンビエント権限を与えない**。
  - 全データアクセスは呼び出しユーザーの ReBAC 権限でバックエンド側が再評価する。
- **受け入れ条件**:
  - [ ] iframe は許可リストのバックエンドアクションのみ呼べる
  - [ ] データアクセスが呼び出しユーザーの権限で再評価される
  - [ ] 未宣言のアクション要求が拒否され監査に残る

### Task GUI2.4: 任意 React/TSX ビルド＆ロードパイプライン
- **area**: gui / **path**: `web/`, `crates/api`
- **依存**: GUI2.1
- **仕様**:
  - LLM 生成の **任意 React/TSX** を安全にビルド/バンドルし、iframe にロードするパイプラインを作る
    （依存固定・許可モジュールのみ・サイズ/時間上限）。
- **受け入れ条件**:
  - [ ] 生成 TSX が安全にビルドされ iframe で描画される
  - [ ] 許可外の依存/モジュールがビルド時に弾かれる
  - [ ] ビルド失敗時にユーザーへ安全にフォールバックする

### Task GUI2.5: 生成UIのアーティファクト化＆ReBAC共有
- **area**: gui / **path**: `web/`, `crates/api`, `crates/authz`
- **依存**: GUI2.3, GUI2.4
- **仕様**:
  - 任意コード生成 UI を**バージョン付きアーティファクト**化し（許可バックエンドアクション込み）、
    ミニアプリと同様に **ReBAC でロール共有**できるようにする。
- **受け入れ条件**:
  - [ ] 任意コード UI をアーティファクトとして保存/バージョン管理できる
  - [ ] ReBAC でロール/個人に共有・解除できる
  - [ ] 共有された UI も許可済みバックエンド経由でのみデータにアクセスする

---

## トラックBR — 会話ブランチUI（接頭辞 BR.x）

- **目的**: メッセージ編集/再生成による会話の**枝分かれ**と、ブランチ切替 UI を提供する。
  データ構造（`message.parent_id`）は **Phase 3 で用意済み**のため、主にバックエンドの分岐取得 API と
  フロントの可視化を実装する。
- **タイミング**: **任意**（需要に応じていつでも）。Phase 3 のスキーマがあれば独立着手できる。
- **状況**: BR.1（兄弟の id を active path に載せる形）・BR.2・BR.4（編集の枝の切り替え）と、回答から
  「新しいチャットに分岐」（BR.5）を #1166 で実装。再生成（BR.3）と、その枝の切り替え・ツリー全体の
  可視化は未着手。

### タスク一覧

| ID | タイトル | area | 依存 |
|----|---------|------|------|
| BR.1 | ブランチ取得API（parent_id ツリー走査） | chat | 3.1 |
| BR.2 | メッセージ編集→新ブランチ生成 | chat | BR.1, 3.5 |
| BR.3 | 再生成→兄弟ブランチ生成 | chat | BR.1, 3.5 |
| BR.4 | ブランチ切替・ツリー可視化UI | frontend | BR.2, BR.3 |
| BR.5 | 回答から新しいチャットに分岐 | chat / frontend | BR.1 |

---

### Task BR.1: ブランチ取得API（parent_id ツリー走査）
- **area**: chat / **path**: `crates/chat`, `crates/api`
- **依存**: 3.1（チャットドメイン: `message.parent_id`）
- **仕様**:
  - Phase 3 の `message(parent_id)` 構造を使い、スレッドの**分岐ツリー**を取得する API を実装する
    （現在の active path、各ノードの兄弟ブランチ一覧）。
  - 実装（#1166）: user 発話の親は「送ったときの枝の葉（直前の assistant）」。既存行は migration 0116 で
    補完した。表示中の枝の葉は `thread.active_message_id`（無ければ最も新しいメッセージ）。
    `GET /threads/{id}/messages` は葉から根への経路を返し、各メッセージに兄弟（`sibling_ids`）を載せる。
    ツリー全体を返す API は作っていない（切り替えに要るのは経路上の兄弟だけのため）。
    生成ワーカーの履歴は生成対象の祖先だけにする。
- **受け入れ条件**:
  - [ ] スレッドのブランチツリーを API で取得できる（経路上の兄弟のみ・ツリー全体は未実装）
  - [x] 任意ノードの兄弟ブランチを列挙できる（経路上のノード）
  - [x] 既存の線形取得（active path）が引き続き動く

### Task BR.2: メッセージ編集→新ブランチ生成
- **area**: chat / **path**: `crates/chat`, `crates/api`
- **依存**: BR.1, 3.5
- **仕様**:
  - 過去のユーザーメッセージを**編集**すると、その親の下に**新しいブランチ**を生成し、
    編集後メッセージから応答を再実行する（元ブランチは保持）。
  - 実装（#1166）: `POST /threads/{id}/messages` の `edit_of`、切り替えは `PUT /threads/{id}/branch`
    （editor）。未完了の run がある間は編集・切り替えを受けない（400）。通常の発話は `after`
    （画面に出ている枝の末尾）に続ける。
- **受け入れ条件**:
  - [x] メッセージ編集が元を破壊せず新ブランチを作る
  - [x] 新ブランチで agent-core が応答を生成する
  - [x] 編集前ブランチに切り戻せる

### Task BR.3: 再生成→兄弟ブランチ生成
- **area**: chat / **path**: `crates/chat`, `crates/api`
- **依存**: BR.1, 3.5
- **仕様**:
  - アシスタント応答の**再生成**で、同じ親の下に**兄弟ブランチ**として別応答を追加する。
- **受け入れ条件**:
  - [ ] 再生成が既存応答を消さず兄弟ブランチを追加する
  - [ ] 複数回の再生成が並列ブランチとして残る
  - [ ] 各ブランチが個別に永続化される

### Task BR.4: ブランチ切替・ツリー可視化UI
- **area**: frontend / **path**: `web/`
- **依存**: BR.2, BR.3
- **仕様**:
  - 各分岐点で**ブランチ切替**（◁ 2/3 ▷ 等）を表示し、編集/再生成からの枝を辿れる UI を実装する。
  - 既定表示は線形（active path）、切替で兄弟ブランチに移動できる。
- **受け入れ条件**:
  - [x] 分岐点でブランチを前後に切り替えられる（発話の下の「< 1/2 >」・#1166）
  - [ ] 編集/再生成で生まれた枝が UI から辿れる（編集の枝のみ・再生成は BR.3 待ち）
  - [x] 既定は線形表示でブランチが邪魔をしない

### Task BR.5: 回答から新しいチャットに分岐
- **area**: chat / frontend / **path**: `crates/chat`, `crates/api`, `web/`
- **依存**: BR.1
- **仕様**:
  - 回答の下の「…」から、その回答までの経路を新しいスレッドへ複製する（`POST /threads/{id}/fork`）。
  - 元のスレッドの **editor** を要求する（閲覧だけの共有先が内容を持ち出して再共有しないように・
    human 判断 2026-11）。複製するのは呼び出し者が見えるとおりの内容（引用の再評価・ツール結果の
    伏せ字の後）で、新しいスレッドの owner は呼び出し者。図のボタンの束縛・実行の記録・評価は複製しない。
- **受け入れ条件**:
  - [x] その回答までが新しいスレッドに複製され、他の枝・後の会話は含まない（#1166）
  - [x] 確定した回答からだけ分岐でき、失敗したら新しいスレッドを残さない

---

## トラックASR — 音声入力（接頭辞 ASR.x）

> 目的: **マイクの発話を文字にしてチャットの入力欄へ入れる**（requirements FR-4 の音声入力）。
> 認識は `SpeechToText` トレイト裏に置き、オンプレ版は自環境の GPU 上で完結させて音声を外へ出さない。
> Phase 3（チャット UI・SSE）の後ならいつでも着手できる独立トラック。
>
> **スコープ外**: 会議の逐次書き起こしと議事録生成（別スコープ・requirements §6）。
> 音声合成（`ai.speech`）も本トラックには含めない。
>
> **目安**: 認識結果の表示まで 10 秒以内・同時利用者数と同数の同時入力。
> **単一 GPU のオンプレ構成でも GPU を追加せず、対話用 GPU に CUDA MPS で同居させて成立させる**
> （実機計測で見込みを確認済み）。

### タスク一覧

| ID | タイトル | area | 依存 |
|----|---------|------|------|
| ASR.1 | `SpeechToText` トレイト＋オンプレ実装（ReazonSpeech / NeMo） | ai | 3.5 |
| ASR.2 | GPU 同居の配備（CUDA MPS の SM 配分・起動順序と再起動時の復帰）＋オフライン更新手順 | infra | ASR.1 |
| ASR.3 | 音声入力 UI（マイク取得 → ストリーミング → 逐次表示 → 送信前の編集） | frontend | ASR.1, 3.10 |
| ASR.4 | 用語辞書（テナント単位の登録と認識への反映） | ai/frontend | ASR.1 |
| ASR.5 | 音声データの保存可否設定（テナント設定・保存する場合は ReBAC と監査の対象） | api | ASR.3 |
| ASR.6 | 受入試験（同時本数ごとの遅延・認識精度・対話との同居劣化） | qa | ASR.3, ASR.5 |

### Task ASR.1: `SpeechToText` トレイト＋オンプレ実装
- **area**: ai / **path**: `crates/llm-gateway` もしくは新規 `crates/asr`
- **仕様**: 差し替えはトレイト裏で（不変条件）。オンプレは自環境の GPU 上で動く実装、クラウドは
  プロバイダ実装を後から足せる形にする。**エアギャップ環境では音声も認識結果も外へ出さない。**
  モデル・依存物の持ち込みは可搬媒体経由（オフラインリポジトリ）。
- **受け入れ条件**:
  - [ ] トレイト境界がアプリ本体を分岐させない
  - [ ] エアギャップ構成で外向き通信が発生しない（negative）

### Task ASR.2: GPU 同居の配備
- **area**: infra / **path**: `deploy/`
- **仕様**: 対話（LLM 推論）と同一 GPU に CUDA MPS で同居させる。**SM 配分は 1 点しか計測しておらず、
  対話側の余裕が薄い**（実測で TTFT が 4.11 → 4.96 秒）。配分比を振って決める。
  MPS はメモリ保護を持たないため、**デーモンの起動順序と異常終了時の復帰を運用手順として定める**。
- **受け入れ条件**:
  - [ ] MPS デーモンの停止・再起動から自動復帰する
  - [ ] 音声側の異常終了が対話側を巻き込まない運用手順が文書化されている

### Task ASR.5: 音声データの保存可否設定
- **area**: api / **path**: `crates/api`
- **仕様**: 保存するか否かを管理者が設定できる。**保存する場合は文書と同じ ReBAC と監査の対象**にし、
  音声のためだけの権限判定を作らない（不変条件「単一チョークポイント」）。
- **受け入れ条件**:
  - [ ] 保存 OFF のとき、認識後に音声が残らない
  - [ ] 保存 ON のとき、閲覧が ReBAC で制御され監査に残る

---

## トラックJTD — 一太郎（JTD）→ docx 変換（接頭辞 JTD.x）

> 目的: **日本の官公庁・学会が現在も配布している一太郎形式（.jtd）を shiki で扱えるようにする**。
> 原本は保持したまま docx へ変換し、以後は RAG・プレビュー・共有・編集の既存 docx 経路に乗せる。
> Phase 1（ストレージ）と Phase 2（RAG）が入っていれば着手できる独立トラック。
>
> **なぜ自前で持つのか**: **Collabora / LibreOffice は JTD を読めない**。Linux 版に一太郎フィルタが無く、
> `soffice --headless --convert-to docx` は Writer 扱いにこそなるが実体はテキストフィルタへの
> フォールバックで、CFB の生バイトをそのまま吐く（実機で確認）。かつて OpenOffice.org にあった
> Ichitaro Document Filter は Windows 専用拡張で、我々のデプロイ先には存在しない。
> よって Phase 11 の Office 経路は流用できず、変換器を自前で持つ。
>
> **どこまでが自前か**: CFB コンテナの読解と `DocumentText` のトークン化は所有フォーク
> [OpenJTD](https://github.com/KimEJ/OpenJTD)（`vendor/openjtd`・Apache-2.0）に任せる。
> 上流の文書モデルは `Block = Paragraph | Unknown` で**表を持たず**、ページ幾何は上流自身が
> 未解読と明示している。**表・罫線・ページ幾何の解読と OOXML への写像が我々の担当分**。
> 運用方針は [docs/jtd/fork-policy.md](../jtd/fork-policy.md) が正本。
>
> **対象**: CFB ＋ `/DocumentText` の `.jtd`（一太郎 8 以降の保存形式）。一太郎 2004（v14）以降の版も
> この形式で保存すると見ている。根拠: 2026-12 に顧客から受け取った実サンプル 9 件（最終保存 2009〜2026 年。
> 保存した一太郎の版は記録に無く未確認）が、すべてこの形式で `crates/jtd` から読めた。
> **スコープ外**: `.jtdc` / `.jttc` 圧縮形式（認識のみ行い変換しない）と、CFB ＋ `/DocumentText` でない形式。
> JTD への書き戻しも行わない（原本は常に不変）。
>
> **到達目標**: 判定用サンプル 3 本（厚労省「研究計画書」`f1.jtd` / 厚労省「第一種使用規程」`betu.jtd` /
> 日本コンクリート工学会「和文原稿作成テンプレート」`tpwin_jp.jtd`）を、原本の配布 PDF と
> 並べて見て遜色ないレベルで docx に写せること。**PR3（表・罫線）と PR4（ページ幾何）は
> リバースエンジニアリングであり、ページ割りの完全一致は達成できない可能性がある。**
> その場合は到達水準を正直に報告して妥協点を human に判断してもらう。
>
> **配布 PDF が無い文書の原本の見た目**: ジャストシステムの無料の「一太郎ビューア」で表示して見比べられる
> （Linux では WineHQ 版の Wine と日本語ロケールで動く。2026-12 に顧客サンプル 9 件で実施）。
> 使用許諾がリバースエンジニアリング・商用サービスへの組み込み・共有可能なシステムでの使用を禁じているため、
> **開発者の目視の答え合わせに限り、製品・CI・忠実度ハーネスには組み込まない**。

### タスク一覧

| ID | タイトル | area | 依存 |
|----|---------|------|------|
| JTD.1 | OpenJTD を `vendor/openjtd` に所有フォークとして取り込む | infra | — |
| JTD.2 | `crates/jtd`: 本文・段落の中間モデル ＋ OOXML ライタ ＋ 忠実度ハーネス | api | JTD.1 |
| JTD.3 | 表と罫線の解読（セル境界 = `class=0x0030` レコード・行境界 = `0x000E`）→ `w:tbl` | api | JTD.2 |
| JTD.4 | ページ・段組・余白の解読（`PageMark` / `PaperMark` / `PageLayoutStyle`）→ `w:sectPr` | api | JTD.2 |
| JTD.5 | 文字書式・ルビ・フォント（`Font` / `TextLayoutStyle` / `DocumentEditStyles`）→ `w:rPr` / `w:ruby` | api | JTD.2 |
| JTD.6 | 画像・数式・オブジェクト（`EmbedItems` / `Equation Native` / `Frame`）→ `w:drawing` / OMML | api | JTD.2 |
| JTD.7 | プロダクト結線（rendition 生成・RAG・UI・E2E） | storage/rag/frontend | JTD.3, JTD.4, JTD.5, JTD.6 |

### Task JTD.1: OpenJTD を所有フォークとして取り込む
- **area**: infra / **path**: `vendor/openjtd/`, `crates/jtd/`, `Cargo.toml`, `scripts/update-openjtd.sh`
- **仕様**: `vendor/secure-exec` と同じ所有フォーク運用（独自 workspace・`exclude`・品質ゲート除外・
  再 vendor スクリプト・`patches/` による最小 diff）。shiki 本体が依存するのは `rjtd-core` のみとし、
  同梱の `rjtd-cli`（解読プローブ）・`rjtd-export`・`rjtd-wasm` には依存しない。
  **JTD は外部由来バイナリで、パースは worker 往復ではなく shiki-server のプロセス内で走る**ため、
  資源上限を上流既定より締め、細工入力に対して**有界な時間とメモリで返る**ことをテストで固定する。
- **受け入れ条件**:
  - [ ] `cargo deny --all-features check` が通り、増える依存が把握できている
  - [ ] カバレッジ 80% ゲートが上流コードに当たらない
  - [ ] 細工した CFB ヘッダでプロセスが落ちない（negative・時間もアサートする）

### Task JTD.2: 本文・段落 ＋ OOXML ライタ ＋ 忠実度ハーネス
- **area**: api / **path**: `crates/jtd/`
- **仕様**: `DocumentText` トークン列 → 中間モデル `JtdDocument` → docx bytes。docx 生成は
  `zip` ＋ `quick-xml` で自前に書く（既存の `DocxComposer` は Python worker の python-docx 経由で、
  セル単位の罫線・絶対配置フレーム・ルビ・段組・OMML を組むには足りない）。
  レコード構造は vendor 済みの RFC 0009 に自己記述型として文書化されているので、
  `len` と `class` のエコーを整合検査に使う（当てずっぽうの走査をしない）。
  **忠実度ハーネスを同時に入れ、以後のタスクのゲートにする**。
- **オラクルの現実**（着手時の想定と違ったので実態を書く）:
  - 原本の配布 PDF があるのは **`f1` だけ**。`betu` は PDF も text 版も配布されておらず、
    `tpwin_jp` は再配布条件が未確認でリポジトリに置けない。
  - よって独立オラクルは **`f1` の配布 text 版**（同省が同じ様式で配布しているもの）とし、
    手作りの別版なので「一致」ではなく**正規化したうえでの recall / precision** で測る。
    recall だけだと、レコードのペイロードやバイナリ領域が本文へ漏れる退行を検出できない。
  - `betu` は独立オラクルが無いのでゴールデン固定のみ。`tpwin_jp` は視覚比較のみ。
  - **②表の構造一致 ③ページ数一致 は JTD.2 では測れない**（表もページ制御もまだ生成しない）。
    JTD.3 / JTD.4 の受け入れ条件へ移した。
- **受け入れ条件**:
  - [x] レコードのエコー整合検査が効く（壊れた `len`/`class` を弾く negative テスト）
  - [x] `f1` の本文が配布 text 版に対して recall・precision とも 0.97 以上（実測 0.9815 / 0.9866）
  - [x] `f1` / `betu` の本文がゴールデンと一致する
  - [x] 生成した docx が Word / Collabora で開ける（視覚確認）
  - [x] 忠実度ハーネスが Collabora 不在の環境で**黙ってスキップせず**明示的に失敗する
  - [x] 細工入力に対して**有界な時間とメモリで返る**（経過時間もアサートする）

### Task JTD.3: 表と罫線
- **area**: api / **path**: `crates/jtd/`
- **仕様**: `0x001C` で開き `0x001F` で閉じる制御レコードのうち **`class=0x0030` が 1 セル 1 件**で、
  ペイロードの `b0`/`b1` がセルの左右座標（同一行内で非重複・隣接セル間のギャップは常に 4）。
  行の終わりは **`0x000E`**（RFC 0003 `TABLE_ROW_DELIMITER_CONTROL`・上流 `TEXT_ROW_DELIMITER`）で、
  実データでも直後は必ず `class=0x0010` の行ヘッダになる。
  **`0x000E` をセル区切りと読まないこと**（JTD.2 で一度踏んだ。セル区切りは `0x0030` レコード）。
  罫線は**セルごとに上下左右が独立**なので `w:tcBorders` に個別に写す。結合は `w:gridSpan` / `w:vMerge`。
  解読の出発点は `vendor/openjtd/openjtd-spec/rfc/0009-document-text-paragraph-record` と同 `0003`。
- **解読の実態（2026-12）**: 罫線はセルのレコードではなく**行ヘッダ（`0x0010`）の TLV タグ `0x8f`**にあり、
  1 行ぶんの縦罫の位置と横罫の続きを持つ。横罫は行の中央を通るので、1 行を上下 2 つの半行に分けた格子に
  罫線を引き、囲まれた領域を 1 セルにする（`crates/jtd/src/table.rs`）。罫線の種類（太線・破線）は未解読で、
  すべて細い実線になる。詳細は `docs/jtd/fork-policy.md`。
- **受け入れ条件**:
  - [x] `f1.jtd` の申請者テーブルが原本 PDF と同じ行数・列数・結合で出る（視覚確認済み）
  - [x] 表の構造一致（表数・行列数・結合）を忠実度ハーネスの CI ゲートに足す（`fidelity_it` の
    `f1_applicant_table_keeps_its_boxes`）

### Task JTD.4: ページ・段組・余白
- **area**: api / **path**: `crates/jtd/`
- **仕様**: `PageMark` / `PaperMark` / `PageLayoutStyle` の幾何を解読して `w:sectPr` に写す。
  **上流が `page-mark-u16-geometry-semantics-unproven` として踏み込んでいない領域**で、ここは
  我々のリバースエンジニアリングになる。出発点は同 RFC `0007-layout-mark-streams`。
- **解読の実態（2026-12）**: 用紙と向きは `DocumentViewStyles` の用紙名、文字の大きさと行送りは
  `PageMark` の 1 件目から読む（`crates/jtd/src/page.rs`）。左右の余白は最も広い表を中央に置く値、
  上下は 20 mm を既定にして 1 ページの行数が入らないときだけ詰める。行ごとの行送り（行ヘッダのタグ `0x20`）は
  未解読で、行間を詰めた表を含む文書はページ数が増えることがある。
- **受け入れ条件**:
  - [x] ページ数が原本 PDF と一致する（`f1` = 11 を一太郎ビューアの表示と照合。顧客サンプル 9 件では 7 件が一致し、
    2 件は行ごとの行送りが未解読のため 1 ページ多い）
  - [ ] ページ数一致を忠実度ハーネスの CI ゲートに足す（JTD.2 から移管。ページ数は LibreOffice の描画で数えるため、
    ハーネスに描画を足すまで保留）
  - [x] 達成できない場合、到達水準と妥協点を PR に明記して human の判断を仰いでいる

### Task JTD.7: プロダクト結線
- **area**: storage / rag / frontend / **path**: `crates/storage`, `crates/rag`, `crates/api`, `web/`, `migrations/`
- **決定（2026-12・human 判断済み）**: JTD パーサは **shiki-server のプロセス内**で、semaphore ＋
  `spawn_blocking` ＋ wall-clock timeout を必須にして走らせる（選択肢③）。結論は `docs/design.md` §4.8。
  当初の選択肢は ①`DocumentParser` の裏に入れる ②worker／別プロセスへ出す ③in-process のまま防御を必須にする、
  だった。判断材料: JTD.1 の独立レビューで、細工した 1 KiB〜1 MiB のファイルがプロセスごと落とせることを
  実測している（`vendor/openjtd/patches/000{1,2,3}`）。in-process は被害が API 全体に及ぶので、入口を
  `jtd::convert_to_docx` / `jtd::extract_text` の 1 箇所に絞り、同時実行数・時間を必ず縛る。
- **仕様（2026-12・human 判断で「変換して保存＋検索」に確定）**: 変換は **StorageService チョークポイントの内側**で
  のみ走らせる（`AuthContext` 必須）。当初案の「原本に完全従属する rendition」は採らず、ドライブの行メニュー
  「Word に変換」（`POST /files/{id}/convert-to-docx`）とチャットのツール `drive.convert_to_word`（承認ゲート対象）が、
  原本と同じフォルダーに**新しい .docx ノード**を作る（フォルダーの権限を継承する普通のファイル。以後は Collabora の
  編集・共有・RAG に既存経路で乗る）。**JTD への書き戻しはしない**。RAG は取り込みの中で docx に変換して既存の
  Docling 経路へ流し、変換結果は保存しない（索引の権限は原本ノードのまま）。
- **受け入れ条件**:
  - [x] JTD をアップロードすると RAG 検索でヒットする（取り込みが `.jtd` を docx に変換して worker へ渡す）
  - [x] 変換で作る docx の閲覧可否は、作られたフォルダーの ReBAC に従う（rendition を持たないので固有の分岐は無い）。
    原本を見られない人は変換できない（negative は `office::convert_jtd_file` のテスト）
  - [x] 原本 JTD が変換・編集のどちらでも書き換わらない

---

## トラックAB — エージェントブラウザ（接頭辞 AB.x）

- **目的**: エージェントが Web ページをたどり・フォームを送り・JS で描画されるページも扱えるようにする。
  既定は JS を実行しない自前のテキストエンジン、JS が要るページだけ隔離した Chromium に切り替える（ハイブリッド）。
  設計は [docs/agent/browser.md](../agent/browser.md)（設計 issue #1264）。
- **タイミング**: Phase 4・5 の後ならいつでも（依存は web_fetch の取得関門・サンドボックスの gVisor ティア・承認ゲート）。
  設計の決定事項は browser.md §12（2026-11・human 承認済み）。
- **状況**: PoC（2026-11）まで。評価サイトで成功率 24/24、所要時間・トークン・CPU はテキストエンジン単独並み（browser.md §10）。
- ⚠️ 落とし穴: [PIT-87〜91](../design-caveats.md)（持ち出し経路の拡大・cookie の受け渡し・リダイレクトと Chromium の通信経路・Chromium の隔離・JS 必須の判定）。

### タスク一覧

| ID | タイトル | area | 依存 |
|----|---------|------|------|
| AB.1 | `BrowserEngine` トレイト・`BrowserSession`・共通スナップショット形式（`crates/browser`）・`public_fetch` / `decode` の下位クレートへの移動 | agent | 5.x |
| AB.2 | テキストエンジン（public_fetch 経由・リダイレクト毎検証・フォーム・cookie jar） | agent | AB.1 |
| AB.3 | `browser` ツール（読む操作）＋承認・egress・出所による URL の絞り込み | agent / chat | AB.2 |
| AB.4 | Chromium エンジン（専用ランナー・egress の公開 Web モード・資源上限） | sandbox | AB.1, 4.x |
| AB.9 | 社内ホストの許可（デプロイ設定の上限＋組織の管理者が管理コンソールで追加・監査） | agent / frontend | AB.2, AB.4 |
| AB.5 | ハイブリッド切替（`needs_js`・cookie の受け渡し・主文書の受け渡し） | agent | AB.2, AB.4 |
| AB.6 | `browser_act`（出所の無い URL・別オリジン宛て・POST・JS ボタン・Chromium での入力）と承認ダイアログ | agent / frontend | AB.3, AB.5 |
| AB.7 | 評価セット `eval/agent-browser/`（評価サイト・注入ページ・実サイト測定） | agent | AB.3 |
| AB.8 | ログイン（シークレット参照の入力）とプロファイルの持ち越し（後続） | agent | AB.6, 10.x（secrets） |

### Task AB.1: `BrowserEngine` トレイト・`BrowserSession`・共通スナップショット形式
- **area**: agent / **path**: `crates/browser/`（新規）
- **仕様**: browser.md §3・§4。エンジンは cookie jar を持たず、`BrowserSession`（run 単位）が持つ。
  ref はエンジン接頭辞＋世代内連番で、古い ref は拒否する。
- **受け入れ条件**:
  - [ ] トレイトの形が browser.md §3・§12-1（承認済み）どおりである
  - [ ] 共通形式のスナップショットがテキストエンジン・Chromium の両方から作れる（フェイク実装でテスト）

### Task AB.2: テキストエンジン
- **area**: agent / **path**: `crates/browser/`
- **仕様**: browser.md §8。取得は `tools/public_fetch`、文字コードは web_fetch の `decode` を共有。
- **受け入れ条件**:
  - [ ] リダイレクトの 1 回ごとに検証し直す（私的アドレス・リンクローカルへのリダイレクトを拒否・PIT-89）
  - [ ] 巨大 DOM で他の run を止めない（`spawn_blocking`・要素数上限）

### Task AB.3: `browser` ツール（読む操作）
- **area**: agent / chat / **path**: `crates/agent-core/src/tools/`, `crates/chat/`
- **仕様**: browser.md §6。語彙追加・`is_egress`・`READ_ONLY`・`RESEARCH_TOOLS`・同一ホストの直列化。
- **受け入れ条件**:
  - [ ] 出所に無い URL の `navigate`・別オリジン宛ての GET フォームを `browser` が拒否し、承認なしに通信しない（PIT-87）
  - [ ] スナップショットが `<web_page>` 封筒に包まれ、ページ由来の値が封筒の外に出ない（PIT-56）

### Task AB.4: Chromium エンジン
- **area**: sandbox / **path**: 専用のブラウザランナー（browser.md §12-4。egress は `sandbox_orchestrator::backend::egress` を再利用）
- **仕様**: browser.md §7。1 run 1 プロセス・gVisor・egress プロキシ 1 か所・資源上限。
- **受け入れ条件**:
  - [ ] Chromium からの直接接続（WebRTC・リテラル IP）が通らない（PIT-89）
  - [ ] プロセスを run 間で共有しない・上限超過が他の run に波及しない（PIT-90）

### Task AB.5: ハイブリッド切替
- **area**: agent / **path**: `crates/browser/`
- **仕様**: browser.md §5。
- **受け入れ条件**:
  - [ ] ログイン後に JS が要るページへ切り替えて操作を続けられる
  - [ ] host-only・Secure・HttpOnly の属性が切替で失われない／往復で別ホストの cookie が消えずログアウトが復活しない／
        D のクロスサイト送信に Strict の cookie が付かない／切替と `back` で主文書の要求が 2 回届かない（PIT-88）

### Task AB.6: `browser_act`
- **area**: agent / frontend
- **仕様**: browser.md §6.1。承認ダイアログに宛先ホストと送る値（パスワードは伏せる）。
- **受け入れ条件**:
  - [ ] Auto モードでも POST 送信・JS ボタンは承認なしに通信しない（PIT-87）

### Task AB.7: 評価セット
- **area**: agent / **path**: `eval/agent-browser/`
- **仕様**: PoC の評価サイト（静的・検索・ページ送り・ログイン・SPA・JS ボタン・フォーム・注入）を移植し、
  部分 JS ページ・ログイン後の SPA・ワンタイムリンクを足す。CI では回さない（実 LLM を使うため）。
- **受け入れ条件**:
  - [ ] 成功率・手数・トークン・所要時間・ピークメモリをエンジン別に出せる

### Task AB.8: ログインとプロファイル（後続）
- **area**: agent / **path**: `crates/browser/`, `crates/secrets/`
- **仕様**: browser.md §9。パスワードは LLM に通さず、シークレット参照から入力欄へ直接入れる（宛先束縛）。
- **受け入れ条件**:
  - [ ] パスワードの値がモデルの入力・ツール結果・ログのどこにも現れない

### Task AB.9: 社内ホストの許可
- **area**: agent / frontend / **path**: `crates/browser/`, 管理コンソール（`web/`）, デプロイ設定
- **仕様**: browser.md §12-6。上限（私的 CIDR・ホスト名サフィックス）はデプロイ設定が正で既定は空。組織の管理者は上限の内側のホストを完全一致で追加・削除する。
- **受け入れ条件**:
  - [ ] 上限が空のとき（SaaS の既定）、組織の管理者はホストを追加できない
  - [ ] 解決先が上限の CIDR の外なら保存も接続も拒否する（保存後の DNS 付け替えを含む）
  - [ ] web_fetch・画像代理取得からは許可ホストに到達できない
  - [ ] 追加・削除が監査に残る


<a id="connect-ops-track"></a>

## トラックCO — Shiki Connect / Shiki Ops（接頭辞 CO.x）

状態: **設計先行・製品実装は未着手**。文書は[共通基盤](../connect-ops-foundation.md) / [Connect](../shiki-connect.md) / [Ops](../shiki-ops.md)。
[PoC #1321](https://github.com/imanect-labs/shiki-platform/issues/1321)の条件付き結果は[記録](../connect-poc-evidence.md)を参照する。
本トラックはSaaS優先や既存フェーズの順序を変更せず、実装着手/優先順位は別途決める。

| Task | 対象と依存 | 成立条件（実装時に検証） |
| --- | --- | --- |
| CO.1 境界・接続契約 | Phase 0のidentity/tenant、8.10。Connect/Ops独立のenrollment・PKI、protocol/有界配送、redb運用契約 | 製品/顧客/環境token混用・失効・再送・破損を拒否、外部通信なしの配備成立 |
| CO.2 Connect read-only縦スライス | CO.1＋Phase 1/2/3。Gateway/file daemon、既存Storage/RAG/Drive | 利用者別ACL、原本/索引の版整合、開示直前検証。Ops未導入でも顧客内で成立 |
| CO.3 Connect本番硬化・限定書込み | CO.2。対応OS/NAS、安定ID/移動、権限/リンク、単独writer、GC/復旧 | 実Windows/Linux/macOS・物理NAS等の対応matrixとfail-closed、負荷/故障の実測。読取保証未達は無効化し、読取保証充足・書込保証のみ未達ならread-only |
| CO.4 Opsローカル監視と任意export | CO.1＋8.1/8.2/8.5/8.8。ローカルagent、fleet登録、フィールドallowlist | Ops断でもコア継続、他顧客/担当外の拒否、許可撤回後のqueued送信禁止、欠測/古いfeedはunknown |
| CO.5 Ops外部LLM/Web proxy | CO.1/CO.4＋Phase 3 llm-gateway/検索provider | 顧客内認可/会計維持、送信用途/宛先/保持許可、SSRF/未許可fallback/顧客横断cache拒否、実provider検証 |
| CO.6 Ops署名更新とrollback | CO.4＋8.8/8.10/8.11/8.12。顧客承認、限定helper、poll、署名bundle | 改竄/古い指示/期限/多重writer拒否、各境界crash復旧、互換rollback、不可逆migration停止、offline搬入と実restore |
| CO.7 運用規模と配布判定 | CO.3/CO.5/CO.6。既存8.13と接続 | fleet同時復帰/長期断/容量枯渇、release署名鍵rotation、OS配布、通信量/RSS/CPUとSLO、顧客解除/削除 |

CO.1〜CO.7はこの設計PRで完了チェックを付けない。公開API・認可語彙・RBAC・trait変更、SLO、対応matrixは実装PRでレビューする。
Connectの将来DB/社内API/登録ジョブ/イベントadapterはCO.2の境界を再利用し、ソース固有の認可・承認・隔離を定める別タスクとする。
