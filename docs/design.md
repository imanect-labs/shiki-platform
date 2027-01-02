# shiki 設計書

> 本書は[要件定義書](./requirements.md)を満たすアーキテクチャを定義する。実装順は[ROADMAP](./roadmap.md)。
>
> ⚠️ **実装着手前に必ず読む**: 本設計が暗黙にしている前提のうち「このまま実装すると壊れる／詰まる／主張が嘘になる」箇所を
> [設計上の落とし穴・要注意点](./design-caveats.md) に固定した。RAG 二段 authz（PIT-1〜3）は
> Phase 2 で解決済み（§4.3 が正）。FUSE/エージェント一貫性（PIT-4〜5）は当該 Phase の成立条件であり、
> 未解決のまま着手しないこと。

## 1. 設計原則

1. **モジュラモノリス＋特権分離**: コアは単一バイナリ。権限・配置・障害境界が異なる処理は別プロセスに隔離する（サンドボックス、script-runtime、設計中のConnect/Ops/Desktop等）。
2. **差し替え点はトレイトに集約**: クラウド/オンプレ差は4〜5本のトレイト実装で吸収、アプリ本体は不変。
3. **単一チョークポイント**: ストレージ・認可・LLM呼出は各々1経路に集約し、権限/監査/イベントをそこで担保。
4. **枯れた基盤に乗る／コアを自作**: 隔離・認可・認証・パースは既製、サンドボックス制御/RAG/agent/gatewayは自作。

## 2. システム全体構成

```mermaid
flowchart TB
  subgraph Client["フロント (Next.js / TS)"]
    UI[チャットUI / Drive UI / 管理画面]
    GUI[図ブロックのレンダラ<br/>Yui]
  end

  subgraph Server["shiki-server (Rust モジュラモノリス)"]
    API[axum API / SSE]
    CHAT[chat ドメイン]
    AGENT[agent-core]
    GW[llm-gateway in-process]
    STORE[StorageService]
    RAG[RAG retrieval]
    AUTHZc[authz クライアント]
    WF[workflow-engine<br/>Durable Execution]
  end

  ORCH[sandbox-orchestrator<br/>別プロセス]
  SCRT[script-runtime<br/>wasmtime+QuickJS・非特権・別プロセス]
  INGEST[ingestion-worker<br/>Python / Docling]

  subgraph Infra["ステートフル依存 (既製)"]
    PG[(Postgres)]
    QD[(Qdrant)]
    TV[(Tantivy 全文)]
    FGA[(OpenFGA / SpiceDB)]
    KC[(Keycloak)]
    OBJ[(RustFS / GCS)]
    RD[(Redis<br/>セッション)]
  end

  subgraph Infer["推論 (ローカル or 外部)"]
    VLLM[vLLM 生成LLM]
    EMB[埋め込み Ruri]
    RR[reranker]
    EXT[外部API<br/>Anthropic/Gemini/Azure]
  end

  subgraph Obs["監視"]
    OTEL[OTel→Tempo/Loki/Prometheus]
    LF[Langfuse]
  end

  UI -->|セッションCookie / REST / SSE| API
  GUI -. 宣言的バックエンド束縛 .-> API
  API --> CHAT --> AGENT --> GW
  GW --> VLLM & EXT
  RAG --> QD & TV & RR & EMB
  CHAT --> RAG
  AGENT -->|gRPC| ORCH
  WF -->|script ノード RPC| SCRT
  ORCH -->|仮想FS/FUSE 経由| STORE
  STORE --> OBJ & PG
  STORE -->|書込イベント| INGEST
  INGEST --> QD & TV & EMB
  AUTHZc --> FGA
  API -->|認証検証| KC
  API -->|セッション復元/失効| RD
  Server --> OTEL & LF
```

## 3. デプロイ・トポロジ

```mermaid
flowchart LR
  subgraph OnPrem["オンプレ (compose / k8s) — シングルテナント"]
    S1[shiki-server]
    O1[sandbox-orchestrator]
    I1[ingestion-worker]
    DEP1[(Postgres/Qdrant/OpenFGA<br/>Keycloak/RustFS/Redis)]
    INF1[vLLM/埋め込み/reranker/OCR<br/>ローカルGPU]
  end

  subgraph Cloud["クラウド (GCP) — 全テナント共有プール (tenant_id 論理分離)"]
    S2[shiki-server]
    O2[sandbox-orchestrator]
    I2[ingestion-worker]
    DEP2[(Cloud SQL/Qdrant<br/>GCS/Keycloak/OpenFGA<br/>Redis/Memorystore)]
    INF2[Vertex / 外部API]
  end
```

- 同一バイナリ。差は下表のトレイト実装と推論バックエンドのみ。

### 3.1 差し替えトレイト

> 追加提案（#1251・境界追加は human 承認済み）:
> | 差し替え点 | cloud/preview | 本番未決・onprem |
> | --- | --- | --- |
> | `BugReportSink` (`send` / `reconcile`) | GitHub App・専用 shiki-test（PR2） | `DisabledBugReportSink`（held、成功を返さない） |
> テスト専用 Stub は production 設定から選べない。

| トレイト | オンプレ実装 | クラウド実装 |
|----------|-------------|-------------|
| `ObjectStore` | RustFS (S3 互換) | GCS |
| `VectorStore` | Qdrant（小規模は pgvector） | Qdrant / マネージド |
| `LlmProvider` | vLLM（ローカル） | Vertex / 外部API / LiteLLM アダプタ（§4.5） |
| `DecisionProvider` | llm_decider（vLLM 上の chat モデルに判定を真似させる） | llm_decider（外部 API の chat モデル）/ TypeSafe System One 互換（`typesafe_systemone`・実験的・既定は無効で組織の opt-in・国外処理・モックでだけ検証・§4.5） |
| `Sandbox` | wasm（agentos）/ Firecracker（KVM有）/ gVisor | wasm（agentos）/ gVisor / Firecracker（§4.6 3ティア） |
| `DocumentParser` | Docling（ローカル） | Docling / 商用OCR |
| `EmbeddingProvider` | Ruri / BGE-m3 | 同左 / 外部 |
| `ImageEmbeddingProvider`（決定・未実装。画像は文書と別のモデル・置き場所・検索 API で扱い、結果を混ぜない・§4.3「画像の検索」） | EmbeddingGemma 2（画像専用に起動した `ingestion-worker`） | 同左 |
| `KeyProvider` | ローカルキーファイル（将来HSM） | Cloud KMS |
| `SearchProvider` | SearXNG 自己ホスト（エアギャップは機能無効） | Brave Search API / TinyFish Search API |
| `OfficeSuite` | Collabora Online（同梱） | Collabora Online（OnlyOffice へ差し替え可能な退路） |

## 4. サブシステム設計

### 4.1 認証・認可

- **AuthN = Keycloak**: 顧客IdP（AD/Entra/Okta）をOIDC/SAML/LDAPでフェデレート＋ローカルIdP。
  **認証は BFF 方式**: OIDC Authorization Code + PKCE の code 受け／token 交換は **shiki-server（`crates/api`）がサーバ側で実施**し、
  ブラウザには `httpOnly`+`Secure`+`SameSite=Lax` の**不透明セッション Cookie のみ**を渡す（トークンはブラウザに置かない）。
  セッションは **Redis（プール型・全テナント共用＋`tenant_id` キースコープ）** に保持し、リクエストごとに Cookie→セッション→`Principal` を復元。
  セッション削除は**セッション/プリンシパル単位の即時失効**（漏洩セッションの無効化・アカウント無効化・強制ログアウト）に効く。
  IdP 側でユーザーを無効化/削除した場合の即時反映は **OIDC Back-Channel Logout**（`POST /auth/backchannel-logout`）で受け、
  `logout_token` の `sid`/`sub` から該当セッションをサーバ側で失効させる（access token 寿命を待たない・#91）。
  セッションストアは `sub`/`sid` の逆引きインデックスを持ち、logout_token がテナントを含まなくてもテナント横断で失効できる。
  ⚠️ **個別リソースの共有解除（Task 1.6）はトークン/セッション形式に依らず OpenFGA のリクエスト毎チェック（＋PIT-11 の `HIGHER_CONSISTENCY`）で担保する**（セッション削除では代替できない・混同しないこと）。
  access token の期限切れに備え、**BFF（`crates/api`）が refresh token をサーバ側で保持・更新・ローテーション**し、downstream への token-exchange を継続させる（ブラウザ上はログイン済みなのに内部呼び出しだけ 401 になるのを防ぐ）。
  CSRF は SameSite ＋ double-submit トークンで防御。Cookie を first-party にするため **web/api は同一オリジン配信**（リバースプロキシ / Next rewrites）を前提とする。
  SSE は Cookie が自動添付されヘッダ注入が不要になる。ただし **POST で発話を送るチャットストリーム（Task 3.5）は `EventSource` が GET 専用・body 不可のため**、fetch-stream を維持するか「POST で stream を作成 → GET `EventSource` で購読」に分離する。downstream/サービス間へは引き続き **JWT/token-exchange** で identity を運ぶ（内部はステートレス）。外部クライアント（skillex）→ llm-gateway の m2m 呼び出しも **JWT（client_credentials・§4.1.1）** で受け、BFF セッションは使わない。
  shiki-server の **AuthN 向き先は設定で差し替え**（SaaS=shiki の SaaS コントロールプレーンの Keycloak realm `shiki` の issuer / オンプレ=ローカルKeycloak）。
  > 経緯と比較・影響範囲は [design-caveats PIT-30](./design-caveats.md) / [docs/auth/browser-token-strategy.md](./auth/browser-token-strategy.md) を参照。
- **AuthZ = ReBAC（OpenFGA/SpiceDB）**: タプル `object#relation@subject` で表現。

```mermaid
flowchart LR
  user((user)) -->|member| role[role]
  role -->|member ⊇ 配下role| childRole[role（配下ロール）]
  folder -->|parent| folder2[folder]
  folder -->|viewer/editor| user
  folder -->|viewer| role
  file -->|parent| folder
  thread -->|viewer/commenter/editor| user
  doc_chunk -->|inherits| file
```

- フォルダは親→子へ、ロールは**配下ロール→親ロールへメンバーシップを継承**（上方向ロールアップ。
  親ロールは配下ロールのメンバーを含む。例: 営業部ロール ⊇ 営業1課ロール）。**可読性判定は単一の authz クエリ**に帰着し、
  ファイル共有も permission-aware RAG も同じ問いを使う。
- **共有リンクの有効期限は eventual（best-effort・#342/#368）**: OpenFGA にネイティブ TTL が無いため、期限は
  ① セッション開始点の遅延失効（`get_metadata`／`list_children` の親フォルダで reconcile 先行剥奪）と
  ② イベント駆動タイマ（全レプリカが各自 spawn・リーダー選出なし・指数バックオフ）で強制する。**check 時点評価ではない**ため、
  タイマ停止中や遅延失効を通していない経路（download/versions/collab WS/WOPI・list_children の子ごと判定）では
  期限直後にごく短時間アクセスが残り得る。UI の「〜まで」表示は公称であり厳密な瞬間失効ではない。
  中期的には FGA conditions / contextual tuples で check 時点評価へ寄せる（#368）。
- **共有リンクの per-user 取消は deny 台帳で durable（#375/#376）**: パスワードリンクの解錠（redeem）は
  `node_share_link_grant` に台帳行を作り、`viewer_via_link`/`editor_via_link` タプルを張る。取消は行を
  **DELETE せずソフト失効**（`revoked_at`）させ、`revoked_at IS NULL ⇔ その (link,user) の付与が live`
  を唯一の不変条件にする。台帳を読む全クエリ（参照カウント・一覧・`redeem_count`）はこの述語で絞る。
  redeem 側は条件付き upsert（`ON CONFLICT … WHERE revoked_at IS NULL`）で revoked 行を復活させないため、
  **リンクが active なままでも取り消したユーザーは同じ URL＋パスワードで再解錠できない**。
  redeem は `lock_node`（node 単位 advisory lock）配下の単一 tx で失効/期限失効と直列化する（Argon2id と
  レート制限はロック外＝誤パスワード連打で owner の共有操作を止められないようにする）。
  **deny のスコープは per-(link,user)**: 「このリンクはこの人向けではない」の表明であり、node 単位の
  否定 ACL ではない（OpenFGA に否定は無く、明示共有は別 relation なので触らない）。再度渡すなら新規発行。
  per-user 付与の回収契機は ①リンク失効/期限失効 ②owner の個別取消 ③テナント撤去 の 3 つで、
  org/テナントのメンバーシップ変化は**含まれない**（[PIT-53](design-caveats.md) の follow-up）。
- **認可コンテキスト**: 全データアクセスは `principal + org + tenant_id` を持つコンテキスト経由（SaaS マルチテナントを day-1 前提・後付けで隔離境界を壊さない）。
- **authz のテナント分離（SAAS.1 / #84）**: OpenFGA は **全テナント共有の単一ストア＋識別子名前空間化**（フルプール）で分離する。
  FGA 識別子を `<type>:<tenant_id>|<local_id>` へ名前空間化し（区切り `|` = `authz::TENANT_SEP`。AD group パスの `/` と衝突しない）、
  生の識別子構築を `AuthContext::ns()`（`authz::Namespace` チョークポイント）へ一本化して**越境タプルを型レベルで不能化**する。
  `tenant_id` は解決時に禁止文字（`| : # @`・空白）を fail-closed 検証。オンプレ/cell は `tenant_id="default"` 名前空間で一様に動く。
  → データプレーンの他層（DB 行分離・ストレージプレフィクス・セッションキー）も同じく tenant スコープ。**cell（顧客ごと専用ストア）は将来オプション**として残す（フルプールは SAAS.5 で既定トポロジとして達成済み）。

##### authz 語彙の Single Source of Truth ＋ codegen
- **認可語彙（OpenFGA relation／能力スコープ `<能力>.<操作>`／agent-core 許可ツール名／宣言的アクションID）を
  単一定義から Rust enum ＋ TS 型へ生成**（手書き定数を持たない）。型契約の codegen 思想（utoipa→openapi-typescript・ts-rs）を認可語彙へ延長。
  → タイポ・存在しないスコープ/ツール/relation 参照を**コンパイル時／検証時に閉じた集合へ照合して弾く**。
- これは **集中PEP** と対になる: app-gateway / StorageService の単一チョークポイントが
  「エンドポイント→必要スコープ」の**宣言的マップ**を一律強制（個別ハンドラでチェックさせない＝抜け漏れを構造的に不可能化）。
- **AIハルシネーション境界**: LLM／エージェント／ミニアプリ（特に開発者・LLMが書くマニフェストや画面）が
  **実在しない権限名・ツール名・スコープを参照しても、この閉じた語彙集合で拒否**される。
  Phase 6.3（UIスペック検証。#604 で撤去）・**Phase 9.1（ミニアプリ・マニフェスト検証）** はこの生成語彙に依存する。
- 注: ここで codegen するのは**粗い語彙（スコープ/relation名/ツール名）**であり、
  **インスタンス単位の実認可は依然 OpenFGA（ReBAC）＋行レベル ABAC 述語**で行う（語彙の型安全 ≠ 認可判定）。
  RBAC のロール×権限表をコアにはしない（ロール階層・個別共有で RBAC ロールが爆発するため／ReBAC維持）。
- **監査ログの操作の種類（action）も同じ扱い**: `storage::audit::AuditAction`（`crates/storage/src/audit_action.rs`）を
  単一定義とし、記録する文字列・表示名・分類を 1 か所に持つ。監査の書き込みは型でこの語彙に閉じ、TS
  （`web/src/generated/audit-actions.ts`）へ生成して監査ログ画面の絞り込み・表示名に使う（#830）。
  記録済みの行は書き換えないので、**一度記録した文字列は変えない**。

#### 4.1.1 SaaS コントロールプレーンと外部クライアント境界（skillex）

> **2026-09-29 決定（human）**: 旧「マルチサービス境界（shiki × skillex の共有コントロールプレーン）」
> ——User 統一・サービスアクセス権（入場券/管理者バッジ）統一・統一請求・統一シェル＋マイクロフロントエンドの管理画面——は**廃止**。
> 理由は運用負荷と、shiki・skillex の顧客が重ならないこと。経緯と旧リスクは [PIT-26〜29](./design-caveats.md)（各項に更新注記）。

- **shiki 自身の SaaS コントロールプレーン**（skillex とは共有しない）: Keycloak realm `shiki`（**shiki ユーザー専用**・
  単一 realm・テナントはユーザー属性 `tenant`／org は group＝SAAS.2。org group はテナントで修飾した `/tenants/<tenant>/<org>`、
  部署はその配下に置き、org/部署は解決済み tenant の配下だけから解く＝同じ org slug のテナント同士で group を共有しない・#811・
  運用は [tenant-ops](./guides/tenant-ops.md)）、テナント・プロビジョニング（SAAS.2 の admin プレーン）、
  ベンダーコンソール（§4.12）、Stripe 課金（SAAS.3）。オンプレはこれを積まず、AuthN をローカル Keycloak へ向ける（設定差し替え）。
  データプレーンは**全テナント共有のフルプール**で、テナント分離は §4.1「authz のテナント分離」（SAAS.1）を参照
  （顧客ごと専用ストア＝cell は専用環境契約向けの将来オプション・スケール戦略は [data-platform.md §12](./data-platform.md)）。
- **ユーザー認証は SaaS でも分離**: skillex は SaaS/オンプレとも**自前の専用 Keycloak（別インスタンス）**を持つ（skillex 側の関心事）。
  shiki の realm に skillex ユーザーは存在しない。
- **残る結合は skillex → llm-gateway の machine-to-machine のみ**。llm-gateway は**全社共通 LLM ゲートウェイ**と位置づけ、
  skillex はその最初の外部クライアント（外部クライアント向け API は §4.5）。

```mermaid
flowchart LR
  SKX[skillex バックエンド<br/>自前 Keycloak] -->|client_credentials<br/>aud=shiki-llm| KC[Keycloak realm shiki<br/>client skillex]
  SKX -->|Bearer m2m トークン| EXT[shiki-server<br/>外部クライアント LLM API]
  EXT --> GW[llm-gateway in-process<br/>会計・監査・Langfuse・認可]
```

- **認証**: realm `shiki` の client `skillex`（confidential・service account）で OAuth2 client_credentials。
  service account は**テナント属性（`tenant` claim）を持たない**。ただしテナント解決は claim だけで決まらない（single テナンシーでは設定値で固定される）ため、外部クライアント API は通常の `AuthContext` テナント解決を**使わず**、外部クライアント用の予約名前空間に固定する（SK.8）。
  ゲートウェイは `iss`/`aud`（`shiki-llm`）/`azp` を**厳密検証**し、**shiki の通常ユーザー API はこの m2m トークンを拒否**する
  （confused-deputy 防御・[PIT-27](./design-caveats.md)）。契約は [docs/auth/skillex-identity.md](./auth/skillex-identity.md)。
- **会計**: 外部クライアントは**クライアント別の名前空間**（`azp` をキー）で計測。消費側が渡す自社 org id は
  **会計ラベルとしてのみ**扱い、認可根拠にしない。skillex 分は製品間の内部原価精算（統一請求はしない）。
- **オンプレ**: 対象外（skillex オンプレは自前のローカル vLLM を使う）。
- **契約の正本 = shiki repo `contracts/`**（未作成）: 外部 LLM API 仕様＋m2m トークン契約（issuer・`aud`・`azp`・scope）＋
  後方互換ポリシのみ。skillex（別リポ）が取り込む。
- llm-gateway の**別サービス化は 3 つ目の消費者が現れるまで保留**（それまでは §4.5 の in-process のまま）。

### 4.2 ストレージ（3層分離 ＋ FUSE）

```mermaid
flowchart TB
  subgraph SS[StorageService — 単一チョークポイント]
    perm[権限チェック OpenFGA]
    audit[監査ログ]
    evt[書込イベント発行]
  end
  meta[(Postgres: ツリー/メタ<br/>closure table)]
  blob[(RustFS/GCS: 実体<br/>content-addressed)]
  client1[Drive UI] --> SS
  client2[RAG インデクサ] --> SS
  client3[サンドボックス FUSE] --> SS
  client4[チャット file ツール] --> SS
  SS --> meta & blob
  SS --> evt
  evt --> ingest[ingestion-worker]
```

- 実体=オブジェクトストア（コンテンツアドレッシングで重複排除＋バージョニング）。
  論理版と物理保存表現を分離し、旧版の全文圧縮・独立基準版による圧縮・断片共有を選択できる。
  署名付きURLのlease・物理参照・バックアップholdを含む詳細は [版の物理保存表現](./storage/version-storage.md)。
  論理ツリー/メタ=Postgres（closure table）。権限=OpenFGA。実体に直接権限を持たせない。
- **FUSE仮想FS**: サンドボックス内で `/workspace` としてマウント。read/write は裏で StorageService を叩き、
  権限/監査/再索引を必ず通る。**API は FUSE 前提で設計**（初版実装は sync 妥協可、後で FUSE 差し替え）。
  → ただし「必ず通る」を syscall 粒度でやると破綻する（capability 化が必要）／エージェントの read-after-write
  一貫性が無い点は [PIT-4・PIT-5](./design-caveats.md)。
- **ゴミ箱と完全削除**（GAP-108・D-201・D-202）: 削除はまずゴミ箱に入れる（論理削除・`deleted_at` を付けるだけで、
  版・本体・権限のタプルは残すので復元できる）。版ごと消して元に戻せない**完全削除**の入口は StorageService の中の
  1 つだけで、「1 件ずつ完全に削除」「ゴミ箱を空にする」「保持期間による自動の完全削除」が同じ本体を通る。
  - **消せる人**（D-201）: 削除した根の持ち主（owner）と組織の管理者。フォルダの持ち主は、その下のほかの人の
    ファイルもまとめて消せる。ワークフローが作ったファイルは管理者だけが消せる。「ゴミ箱を空にする」で消えるのは、
    呼んだ人のゴミ箱の一覧に出ているもののうち、呼んだ人が消せるものだけ（管理者を閲覧に連鎖させない・PIT-65）。
    大きなゴミ箱は続きの呼び出しで進めるが、消すのは最初の呼び出しの時点でゴミ箱にあったものまでで、確認の後に
    ゴミ箱に入れたものは消さない（上限の時刻は続きの位置に入れて渡す）。
  - **1 つのトランザクションで消す**: 根と配下を押さえ直し、押さえた後の値で「ゴミ箱の根で、中に削除されていない
    ものが無い」ことを確かめてから、ノード・closure・版・アップロードの宣言・共有リンク・Office のロックの行を消し、
    blob の参照数を減らす（0 になった行は消す）。ファイルごとに delete のイベントを出し（検索の索引はこれで消える）、
    監査はハッシュチェーンに残す。DB の外にあるもの（OpenFGA のタプルと本体）は同じトランザクションで片付け待ち
    （`storage_purge_pending`）に積み、commit の後に片付ける（データを先に閉じ、権限はその後・PIT-38）。片付けきれ
    なかった分は中断アップロードの回収タイマに相乗りする掃除がやり直す。
  - **ロックの順**は node（id の昇順）→ blob（sha256 の昇順）→ 監査のチェーンにそろえる（ファイルの
    書き込み・フォルダの作成・論理削除・移動・復元・完全削除はこの順。押さえる祖先・配下の集合は、押さえた後に
    読み直し、変わっていれば savepoint まで戻して最新の集合で取り直す。作成は親と祖先を `FOR SHARE`、移動は
    移動する部分木と移動先の祖先を `FOR UPDATE`、論理削除は配下を `FOR NO KEY UPDATE`（`only_if_empty` の論理削除はフォルダ自身の
    1 行だけを `FOR NO KEY UPDATE` で押さえ、生きた子の有無を別の文で確かめる。`base_version` 付きのファイルの
    論理削除は、内容の更新と同じ `FOR UPDATE` で押さえてから版を比べる）、復元は祖先と配下を削除の
    状態に依らず `FOR NO KEY UPDATE` で押さえ、押さえた後の値で削除のバッチと祖先の削除を確かめる）。
    書き込みと片付けは blob ごとの advisory lock を取り、完全削除は blob の**行**を sha256 の昇順に `FOR UPDATE` で押さえる（advisory lock は共有ロック表を 1 項目ずつ使うので、異なる本体が数千を超える
    根を 1 つのトランザクションで消すと表を使い切る。書き込みの upsert は完全削除の行ロックを待つ）。blob の行が
    あれば本体もある、を保つ（行を作り直した書き込みはロックの中で本体を確かめ直し、掃除は行が無いことをロックの
    中で確かめてから本体を消す・PIT-14）。
  - **保持期間**（D-202）: 既定は無効。運用者がテナントごとに日数（1〜3650）を入れたときだけ、期限を過ぎた
    削除の根を、システムの主体（`system:trash-retention`）が権限の check を通さずに同じ本体で消す（監査は
    `storage.trash_retention.purge`）。期限は「削除した時刻」と「日数を入れた・短くした時刻」の遅いほう＋日数で、
    入れた直後・縮めた直後に一斉には消えない。設定は運用者 API と shiki-admin（[tenant-ops.md](./guides/tenant-ops.md)）。

### 4.3 RAG パイプライン

```mermaid
flowchart LR
  subgraph Ingest[インジェスト 非同期]
    f[書込イベント outbox] --> q[ジョブキュー<br/>jobq 自作・vanilla Postgres]
    q --> p[Docling パース<br/>レイアウト/表/OCR]
    p --> c[レイアウト/親子チャンク化<br/>+メタdata/authz_tags]
    c --> e[埋め込み Ruri]
    e --> idx[(Qdrant)]
    c --> idxt[(Tantivy+Lindera)]
  end
  subgraph Query[検索]
    qy[クエリ+ユーザー] --> pre[可読タグで pre-filter]
    pre --> dense[Qdrant dense]
    pre --> kw[Tantivy BM25]
    dense --> rrf[RRF 融合]
    kw --> rrf
    rrf --> post[OpenFGA post-filter 検証<br/>file粒度・rerank前]
    post --> rk[reranker]
    rk --> cite[引用chunk → LLM + 監査記録]
  end
```

- **ジョブキュー = 自作 `crates/jobq`（vanilla Postgres・Phase 2 で確定）**: pgmq は採用しない。
  `FOR UPDATE SKIP LOCKED` ＋ visibility timeout ＋ attempts ＋ DLQ テーブルの汎用キューで、
  **拡張依存ゼロ**（オンプレ持込 Postgres・マネージド PG の拡張 allowlist・エアギャップの全てで動く）。
  Phase 10 workflow-engine（Postgres 上の自作 Durable Execution）と同一系譜の自前プリミティブ。
  役割分離: `storage_event_outbox` ＝ドメイン書込と同一 Tx の**耐久イベントログ兼 fan-out 点**
  （Phase 10 のイベントトリガ等、将来の複数購読者に対応）／ `job_queue` ＝ per-consumer の
  **配送機構**（vt/リトライ/DLQ・消費後 DELETE）。relay が outbox→queue を同一 Postgres 内・
  単一 Tx でコピーする（exactly-once）。チャット run（Phase 3）・資料生成ジョブ（Phase 7）も
  同じ `jobq` のキューとして実装する。
  **取り込み直し（D-126・GAP-51）**: 取り込みへ向かう記録が無いファイル（検索を有効にする前に置いた・前の版の不具合で
  取り込みを飛ばした）と、取り込みに失敗したファイルは、待っても取り込まれない。ファイルを編集できる人がファイルごとに
  （`POST /files/{id}/reindex`・ドライブのメニュー）、組織の管理者が記録の無いファイルをまとめて（`/org-admin/search/backfill`・
  管理コンソール）取り込み直せる。どちらも取り込みの状態を確かめた同じ Tx で outbox に `op = reindex`（いまの内容のバージョン・
  内容もメタも変わらない）を積み、relay → job_queue → 取り込み（`rag_ingest_job` の冪等キー）の既存の経路を通す。積むかの判定は
  取り込みの状態（`rag::IndexState`）の 1 か所で、取り込み中・取り込み済み・取り込めない種類・取り込まない場所は積まない。同じ
  ファイルの依頼はファイルごとの xact ロックで 1 件にする。取り込み直しを飛ばしたファイル（中身が見つからないなど・
  `reindex` の `skipped`）は取り込みに失敗したものとして言い、もう一度頼まれたら試し直す（`begin_job` は `reindex` の
  `skipped` だけを処理済みとしない）。まとめての取り込みは取り込みのリーダーが進め、id の順に 200 件ずつ
  確かめて、組織の待っている作業が 100 件に届かない分だけ積む（1 回で全部は積まない・進み具合は `rag_backfill`。管理コンソールの
  待っている件数も組織で数える〔同じテナントのほかの組織の量を見せず、ほかの組織の待ちで止めない〕）。
  ほかの outbox の consumer は op を許可した値で絞るので、`reindex` をきっかけにしない。
  **テナント間公平**: 取り出しは到着順ではなく `fair_seq` 順（start-time fair queuing・#816）。
  投入時に「そのテナントの末尾＋1」と「キューの仮想時刻」の大きい方を振り、1 テナントの大量投入が
  他テナントを待たせない（保証はジョブ件数の公平・テナント内は投入順）。仮想時刻はキューごとに保持し
  claim で単調に進める（`job_queue_vtime`。可視に戻った古い行で巻き戻さない）。
- **二段authz（Phase 2 で確定・実装済み）**: pre-filter（両系統に必須）＋ post-filter 検証。
  片方が壊れても権限を守る（この製品の心臓部）。
  - **pre-filter = PIT-1 (b) 権限定義オブジェクト方式**: chunk には**構造タグのみ**を焼く
    （`file:<tenant>|<id>` 自身＋祖先 `folder:<tenant>|<id>` 群）。検索時に
    `ListObjects(user, viewer, folder) ∪ ListObjects(user, viewer, file)` で**ユーザーの可読
    オブジェクト集合をクエリごとに算出**し、`authz_tags ∩ 可読集合` で dense/keyword 両系統を絞る。
    共有変更でタグ再書込は不要（**grant は次のクエリで即反映＝PIT-3 解消**）。タグが変わるのは
    move のみ（祖先再評価・Task 2.9）。
  - **カーディナリティ上限とフォールバック**: 可読集合が **上限 500**（OpenFGA ListObjects の
    応答上限 1000 未満に設定し「切り詰められた不完全集合を正として使う」under-recall 事故を
    構造的に防ぐ）を超えたら、または folder か file の応答が ListObjects の上限に届いたら（設定値によらない・BUG-190）、
    pre-filter を放棄して **tenant-only へ縮退**し、post-filter 全依存
    ＋ over-fetch 引き上げ（3×→8×）で正しさを維持する。コストモデル: 通常時は
    `fetch_k = max(top_k, rerank_pool) × 3`、縮退時は ×8・不足時バックフィル（fetch_k 倍増・
    最大 3 ラウンド・上限 256）で**最終引用件数が top_k を下回らない**（PIT-2）。
    `ListObjects` はキャッシュしない（grant 即時性優先。将来 QPS が問題になったら
    `{tenant}/{user}` キー・TTL ≦ 5s の短命キャッシュを検討する）。
  - **post-filter は reranker の前**（PIT-2）: RRF 融合後に **file 粒度**の OpenFGA check
    （`HigherConsistency`・剥奪の即時反映＝PIT-11）で deny を落としてから rerank する
    （読めない chunk に rerank 計算を浪費しない）。
  - 検索デバッグ表示（`authz_denied_files` 等）は「読めない一致文書の存在」のオラクルになり得る
    ため、`POST /search` は**組織の管理者にだけ**内訳を返す（ほかの人の `debug` は 403 にせず黙って
    無視する・画面のスイッチも管理者にだけ出す・D-80）。
- `embedding_model_version` は**インデックス単位で固定**する（Qdrant collection 名にモデル版を
  織り込み、検索・書込は alias `rag_chunks_active` 経由。worker の応答版と設定版の突合ガードで
  混在を書込前に拒否）。モデル更新は **shadow collection を背面で再構築 → alias 切替**
  （ゼロダウンタイム・[PIT-8](./design-caveats.md)）。
- 親子チャンク（small-to-big）で日本語長文の文脈を保つ。チャンク ID は
  `uuid5(node_id, version/ordinal)` の決定的生成（再インジェスト＝上書きで冪等）。
- **文章のファイルの文字コードは indexer が決める**（GAP-46・D-118）: `text/*`（.txt・.md・.csv・.html）は、
  worker へ渡す前に `crates/textenc` の判定（BOM → UTF-8 → 日本の文字コードの推定）で UTF-8 にし、
  バイト列（`ParseSource::Bytes`）で渡す（worker に判定を持たせない。Docling の CSV・Markdown は UTF-8 しか
  読まず、Shift_JIS は `parse_failed`・テキストは文字化けして索引に入っていた）。BOM は本文に残さない。HTML は
  UTF-8 にしたら先頭に BOM を付ける（HTML の読み手は BOM を `<meta charset>` の宣言より先に見る）。文字コードを
  決められない HTML は、これまでどおり原本を presigned GET で渡して宣言で読ませる。ほかの文章で決められない
  もの・文章でないものは恒久的なパースの失敗（`unknown_encoding`・`not_text`）にする。Excel を入れた Windows の
  ブラウザーが `.csv` に付ける `application/vnd.ms-excel` は、名前が `.csv` のときだけ CSV として取り込む。
- **leaf は必ず `max_leaf_chars` 以下**（[PIT-67](./design-caveats.md)）。切れ目は見出し →
  段落の順に尊重するが、パーサが段落を刻めない文書（空行を使わない議事録・字幕・ログ、
  改行を持たない PDF 抽出結果）では 1 段落が上限を超える。その場合は段落**内**も
  文末 → 改行 → 空白 → 文字数の順で強制分割する。巨大 leaf は埋め込みが文書全体の
  平均に薄まって意味検索から消え、BM25 でも長文ペナルティで沈むため、
  「上限以下」はサイズの目標ではなく検索品質の不変条件として扱う。
- 引用監査は既存 `audit_log`（storage の監査チョークポイント）に `action="rag.search"` で記録
  （引用 chunk_id 群・file 粒度の認可判定・検索語の鍵付きハッシュ・trace_id）。検索語そのものは残さず、
  サーバだけが持つ鍵での `HMAC-SHA256(鍵, tenant_id ∥ 0x00 ∥ 検索語)`（`query_hmac`）を残す。監査閲覧者でも
  検索語からハッシュを計算して照合できない（#833）。
- **引用の番号と位置（#508）**:
  - 本文の `[n]` は**応答内の通し番号**（`Citation.cite_id`）。doc_search は結果に仮の印を書くだけで、
    agent-core のループが呼び出し順に振る（同じチャンクの再ヒットは同じ番号・台帳はチェックポイント
    に載せて再開しても続く・サブエージェントの番号は親の台帳で振り直す）。共有スレッドで閲覧者が
    読めない引用は、番号だけの `withheld` 引用に置き換えて返す（番号は詰めない）。
  - web_search / web_fetch の結果も**同じ台帳**で番号を振る（#891）。Web の出典は `node_id` を持たず
    `web = {url, title}` を持つ（http/https のみ・`chunk_id = "web:" + URL` で、検索結果と取得で同じ
    ページは同じ番号）。公開 web のページなので、共有スレッドでもファイルの権限では見直さない。
  - 引用は**版ごとの正規化ブロック列（`doc_block`）の中の範囲**で位置を指す。原本（docx の XML・
    md のバイト列）の位置には戻さない。ブロック番号（ordinal）は worker の出力順、ブロック内の
    オフセットは **UTF-16**（読むのはブラウザだけ）。`rag_chunk` は最新版だけを持つが、`doc_block`
    は**直近 20 版**まで残し（古い版を引用した会話の出典パネル用・ノートの頻繁な版で増え続けない
    上限）、ノード削除・テナント撤去で消す。
  - Citation は anchor（ブロック範囲）・quote（前後の文脈 32 字。本文は snippet と同じなので持たない）・
    boxes（PDF のページ上の枠＝Docling の prov）を持つ。元エディタでは一節を本文検索して探す
    （ノート: ProseMirror の Decoration・Collabora: `.uno:ExecuteSearch`・PDF: pdf.js に枠を重ねる）。
    一節は URL に載せない（クリック時に localStorage で渡す）。
  - 出典パネルは `GET /files/{id}/versions/{version}/blocks`（StorageService の viewer 判定を通った
    `Node` を受け取って `doc_block` を窓で返す・上限 200 件）で前後の原文を描く。本文の読み出しは
    `action="file.blocks.read"` で監査に残す。
- **本文の読み出し（`doc_read`・#425）**: 検索で当たった文書を引用の外まで読むエージェントのツール。
  原本は再パースせず、索引にある**最新版**の `doc_block` を読む（#508 より前の索引でブロック列が
  無ければ `rag_chunk` の leaf / table を ordinal 順に連結する。parent はセクションの写しなので含めない）。
  認可は `StorageService::get_metadata`（viewer）を通った `Node` を受け取る形で、tenant / org でも絞る。
  skill の知識スコープは検索と同じく課す（スコープ ∩ ReBAC）。権限なしと不存在は同じ文言。
  窓（既定 8000 字）で返し、続きは単位の ordinal ＋単位内の字数で指す（巨大な表も途中から読める）。
  読み出し（見出し一覧を返す場合も）は `action="rag.doc_read"` で版・範囲つきで監査に残す。

- **テナント分離（SAAS.1 の RAG 適用・#91 で明文化）**: Qdrant/Tantivy は DB/blob/FGA/session と同じく
  `tenant_id` 境界を持つ。これは `authz_tags`（テナント**内** ReBAC 可読性・PIT-1）とは**別レイヤ**の
  独立した防壁であり、以下を不変条件とする:
  - **Qdrant**: 既定は単一 collection ＋ payload に `tenant_id` を持たせ、**全 search に
    `tenant_id = ctx.tenant_id` フィルタを無条件 AND**（authz_tags フィルタが空/バグでも効く）。
    強隔離要件の顧客向けには collection-per-tenant を選べる二択を [SAAS.5](./roadmap/parallel-tracks.md) の
    cell/pool 方針と揃える。`embedding_model_version` × `tenant_id` は直交（version 単位の shadow index）。
  - **Tantivy**: index-per-tenant を既定とする（PIT-8 の shadow 切替と相性良）。単一 index にする場合は
    `tenant_id` を term filter で必須 AND。いずれでも「tenant フィルタは authz_tags と独立に必ず適用」。
    index-per-tenant のまま、プロセス内の常駐は上限付き: IndexWriter は書込時だけ開いて同時数に上限と
    アイドル解放、索引（reader）も LRU で上限まで（`rag.fulltext_*`・#816）。辞書はプロセスで 1 部を共有。
  - **authz_tags は名前空間化形式のまま格納**する。`ListObjects` が返す `folder:<tenant>|<local>` を
    `strip_object_id` で local に**剥がして格納しない**（剥がすとタグから tenant 境界が消え、pre-filter
    バグ 1 個で越境する）。剥がす実装を採るなら「照合時に tenant フィルタが別途必ずかかる」ことをテストで担保。
  - **キャッシュキーの tenant/org prefix 規約**: 埋め込み・parse 結果・reranker 等のキャッシュキーは
    `{tenant_id}/{org}/...` prefix に閉じる。`sha256(text)` 単独キーは「他テナントが同一文書を持つか」の
    **キャッシュ存在オラクル**（blob dedup を tenant スコープ化した [PIT-14](./design-caveats.md) と同型）になる。
  - **chunk を OpenFGA オブジェクトにしない**（[PIT-7](./design-caveats.md)）。post-filter は
    `file:<tenant>|<local>` 粒度で行い、chunk→file 対応は RAG メタ側で持つ。
  - **公開トレイトは第一引数に `&AuthContext`**（`VectorStore` / `EmbeddingProvider` / `DocumentParser` /
    検索 API）。`tenant_id` を bare `String` で引き回さず、識別子は必ず `AuthContext::ns()`
    チョークポイント経由で構築する。
  - **インジェスト経路の tenant_id 必須化**: `storage_event_outbox` / `job_queue` は `tenant_id` を
    第一級カラムで持つ。jobq メッセージ・Python worker 入力の型にも `tenant_id` を**必須フィールド**
    として通し、consumer はキュー行とメッセージの tenant 不一致を fail-closed で拒否する（worker が
    Qdrant/Tantivy のどの collection/index へ書くかの唯一の根拠になる）。

#### 画像の検索（決定 2026-12-31・human 承認済み・未実装）

ドライブの静止画を、写っているものを表す言葉で探せるようにする。ここは決めたことの記録で、**製品のコードはまだ無い**。
作る順番は [トラックIMG](./roadmap/parallel-tracks.md#image-search-track)。

- **文書の検索と分ける**: 画像は文書と**別のモデル・別の置き場所（Qdrant の collection と alias）・別の取り込みの記録・
  別の検索 API** にし、**結果を 1 つの順位に混ぜない**（モデルも点数の意味も違うため）。`EmbeddingProvider` と
  文書の検索の結果は変えない。
- **`ImageEmbeddingProvider`**: 「画像 → ベクタ」と「問いの文 → ベクタ」の 2 つを持つトレイトを新しく足す（§3.1）。
  文と画像を同じ空間に入れるモデルの差し替えはここで吸収する。第一引数は他の公開トレイトと同じく `&AuthContext`。
  問いに付ける決まり文句などモデルごとの知識は worker の中に閉じる。版の名前には**次元と画像 1 枚のトークン数も
  入れ**、応答の版が設定と違えば書き込む前に断る（設定の違うベクタを混ぜると順位が壊れる・[PIT-8](./design-caveats.md)）。
- **同じものを通す**: StorageService・outbox と jobq・テナント分離・二段 authz（pre-filter ＋ post-filter）・監査は、
  文書の検索と同じ決まりに従う。画像のためだけの権限判定は作らず、縮小画像も取り出すたびに元の画像の権限で判定する。
  ベクタと縮小画像は元の画像から作った写しなので、元の画像の変更・削除とテナントの撤去に追随させる（置き場所が文書と
  別なので、文書用の撤去の経路だけでは消えない）。
- **動かし方**: `ingestion-worker` と**同じプログラムを、画像専用にもう 1 つ、低い優先度で起動する**。画像の取り込み中も
  文書の検索を遅くせず、画像の側が落ちても文書の取り込みと検索は動き続けるようにするため。**既定は切**で、切のときは
  画像用の worker を起動せず、モデルを読み込まず、画面にもツールにも出さない。
- **顔と動画**: 顔照合（同じ人を探す）と動画は入れない。画像を手がかりに**似た画像を探す機能を作るときは、顔が主体の
  画像を断って理由を画面に出し、断ったことを監査に残す**（顔写真から同じ人の写真を集める使い方を防ぐ。理由は
  「一致する画像が無かった」と区別できるように出す）。言葉から探す最初の範囲には、
  手がかりの画像を受け取る口が無い。
- **設定の選び方**: EmbeddingGemma 2 を、画像 1 枚 **70 トークン・768 次元**で使う。実装の前に、画像 366 枚・答えのある
  問い 82 問・答えの無い問い 15 問で測って決めた（2026-12-31・CPU 4 コア）。

  | 設定 | 上位 5 件に正解（%） | うちイラスト（%） | 1 位が正解（%） | 画像（枚/秒） |
  |---|---|---|---|---|
  | **70 トークン・768 次元** | 98.8 | 96.4 | 87.8 | 1.58 |
  | 70 トークン・256 次元 | 96.3 | 89.3 | 85.4 | 同じ |
  | 140 トークン・768 次元 | 96.3 | 89.3 | 91.5 | 0.71 |
  | 280 トークン・768 次元 | 97.6 | 92.9 | 92.7 | 0.34 |
  | clip-japanese-base・512 次元（比較） | 95.1 | 92.9 | 80.5 | 11.0 |

  - トークンを増やすと 1 位の正解は増えるが、結果を並べて見せるので上位 5 件を重く見た。上位 5 件は良くならず、画像の
    処理は約 2 倍（140）・約 5 倍（280）遅い。256 次元に縮めても処理の速さは変わらない。ただし設定どうしの差は数問分で、
    優劣を言い切れる数ではない。モデルや設定を変えるときは、同じ評価セット（IMG.1 で
    `eval/image-search/` に置く）で測り直して選ぶ。
  - **「近いものが無い」は一部しか言えない**: 点数に線を引くと、答えの無い 15 問のうち 14 問を断れたが、正解だけを抜いて
    似た画像を残すと断れたのは 59%。画像が増えるほど線は甘くなる。線より下は「近いものは見つからなかった」とし、
    線より上でも「近い順に並べたもの」と画面と AI に伝える。
  - **CPU だけの環境**: 画像の処理に 2 コアを使って約 1 枚/秒（1,000 枚で約 16 分の計算）。文書の問い 1 件の埋め込みは、
    取り込みの無いとき 4 ms、別プロセスでも優先度を下げないと約 0.5 秒、優先度を下げると 4 ms（中央値）だった。
    p95 は取り込みの無いとき 4 ms、優先度を下げた取り込み中で 8 ms。測ったのは問いの埋め込みだけで、検索全体の遅れは
    まだ測っていない。
  - **メモリ**: CPU で動かしたプロセスの最大は約 3.1 GB。画像用の worker のメモリの上限は、文書用の worker の設定を
    流用せず、この値に余裕を足して別に決める。
  - **この測定の限界**: 正解は AI が 1 人で付け、枚数は実際のドライブより少なく、図は自作。本番ではこれより下がると見る。
    GPU での速さとメモリは未確認。このモデルを動かすには文書用と共通の依存（`transformers` など）の更新が要り、
    Docling の解析結果が変わらないかも未確認（更新するタスクで確かめる）。

### 4.4 チャット & agent-core

- **Message content = 構造化ブロック配列（JSONB）**。添付はストレージ参照のみ。
- **agent-core（自作）**: LLM↔ツールのループ（計画→ツール→観測→継続）、ツールセット非依存、`Tool` トレイト。
  - チャット = 制約ツールセット（doc_search / code_interpreter / file_ops）＋短ホライズン。
  - 自律 = フルツール（shell/任意コマンド/CRUD）＋長ホライズン＋FUSEストレージ。
  - **ワークフローの agent.invoke** = agent-core のプリセット（無人・閉集合の読み取りの道具＝能力 API の名前・承認者なし・
    計画の道具と tool search なし・自律版の予算とループ検出・会計の利用元は workflow）。チャットのスレッドは作らず、
    step が唯一の耐久単位になる。道具の呼び出しはエンジンの能力ゲートウェイ（`AgentToolGateway`・scope 天井・宛先・
    監査）を通ってからチョークポイントへ届く（[workflow/ir.md §7.4](./workflow/ir.md)・PIT-80）。
- 共通化: llm-gateway、Langfuseトレース、監査、トークン会計、権限境界。
- **ツール選択**: デフォルト全提示・モデル自動選択。権限/破壊/コスト系のみ明示許可。
  - **tool search（#511）**: 出番の限られるツール（`ToolName::loading()` が `Deferred`）は名前だけを
    `tool_search` の説明に載せ、定義はモデルが検索（BM25F・`select:` 名指し）して読み込む。候補は
    その run に提示済みのツールだけ（検索で認可は広がらない）。読み込み状態は履歴の
    `ToolResult.tool_references` が正で、Anthropic は `defer_loading`＋`tool_reference`、OpenAI 互換は
    読み込んだ定義を `tools` 末尾へ追記して写す。遅延にできる定義が閾値未満の run・
    `SHIKI__CHAT__TOOL_SEARCH=false` では全定義を提示する。開いている文書・会話で使ったツール・
    skill の `allowed_tools`・会話の添付の種別ごとの読み取りツールは常時ロードに回す。
    - **添付の読み取り（#962）**: 対応する画像添付は投稿者の権限と枚数・サイズ上限を確認して画像ブロックとして送る（詳細は `docs/agent/image-attachments.md`）。その他の添付は履歴に名前と node_id を載せる。常時ロードの `doc_read` は
      索引の無いファイル（大きな CSV・取り込み中など）を読めない。拡張子から原本を直接読むツール
      （csv → `csv.query`・xlsx/ods/docx/odt → `office.read`・md → `document.read`・slide → `slide.read`。
      引数はどれも `node_id`）を引き、常時ロードにしたうえで、system に添付ごとの読み方を載せる。
      案内するのは**その run に提示済みのツールだけ**（配線の無い構成で無いツールを案内しない）。
      ファイル名はユーザー由来なので無害化し、node_id は UUID として解釈できるものだけ載せる。
      `doc_read` が「索引が無い」を返すときも、原本を読むツールがある形式ならその旨を添える。
    - 自然文の検索は BM25F と埋め込み（RAG と同じ `EmbeddingProvider`）の **RRF（k=10）**で順位付けする
      （#517）。文書は名前＋検索語＋説明＋引数で、ベクトルはプロセス内で使い回す。語彙に検索用の短い文
      （`ToolName::search_text`）があるツールは、説明の欄に説明文の全文ではなくその文を入れる（説明文が長い・
      run ごとに組み立てるツールが関係ない依頼で一緒に読み込まれないように・D-41）。埋め込みが未配線・失敗なら
      BM25F のみ（相対カットオフ 0.1・#518）。名前の一覧は 100 件を超えたら名前空間ごとの件数に要約する（#519）。
    - 根拠と再実行手順は `eval/tool-search/`（評価基盤・#516）。
- **自律の承認 3 モード（#350・thread 単位・実行中トグル可）**: 承認必須（既定・全破壊系が承認カードで停止）/
  オート（版管理で復元可能な書込と隔離サンドボックス内の shell を自動・fs_delete/drive.move 等の不可逆は承認維持）/ 全自動（危険・明示オプトイン・
  `tenant.allow_autonomous_bypass=false` の org キャップで禁止可・違反は明示エラー/警告でクランプ）。
  モード→`ApprovalPolicy` の写像は `crates/chat/src/autonomous.rs` に集約。read-only（web_search/web_fetch/
  doc_search/doc_read）はどのモードでも止まらない。**skill はモードを緩められない**（Task 6.9 不変条件維持）。
  実行中の緩和は **run の actor 本人による設定のみ有効**（共有スレッドの別編集者が他人の権限の run の承認を
  緩められない・confused-deputy 防御）。
- **共有した会話のツール結果と生成中の配信（#386・D-214）**:
  - 保存済みの画面（`get_messages`）と生成中の配信は、ツール結果（tool_result）の本文を run の actor 本人のほかには
    空にし、成否だけを残す（node に紐づかず個別に認可し直せないので、出さない方に倒す）。会話の分岐で写した行には
    actor が無いので、全員に空で返る（DB には全文が残る・#1200）。
  - 前のターンのツール結果は、直近 3 ターンに限り、1 呼び出し 1 行の作業記録（引数 200 字・結果 300 字・1 ターン 16 件まで・データであり指示では
    ない枠・`crates/chat/src/worker/history_work_log.rs`・#1196）として次の user 発話の前に戻す。共有の相手がいる会話（`thread_audience`・読めなければ相手ありの側・
    履歴を組むときに判定）では、結果の本文を載せず成否と固定の文だけを残す（呼び出しの名前と引数は相手の画面にも
    見えるので残す）。漏れうるのは、本人のモデルが結果を読んで書いた本文・思考・後の道具の引数（PIT-84・PIT-86）。
  - 生成中の配信は、actor でない閲覧者について、届いた分を流す前に 1 秒に 1 回まで閲覧の権限を問い直し
    （HigherConsistency）、外されていたら（読めないときも）打ち切りの文を 1 件流して閉じる。actor 本人の配信は
    問い直さない。
  - 試運転（`try_workflow`）の観測は、共有の相手がいる会話では、モデルに渡す前に状態・件数・画面の道だけに絞る
    （§4.7 の会話のボタンの結果と同じ考え方・[engine.md §6.9](./workflow/engine.md)）。
- **ドライブの探索・移動（#942）**: `drive.find`（名前でファイル・フォルダを探す・read-only）と `drive.move`
  （種別を問わない移動・名前変更）を通常チャット・自律の両方に提示する。認可は StorageService
  （検索は viewer の post-filter、移動は対象と移動先の editor）で、発話ユーザーの権限のまま昇格しない。
  `drive.move` は承認ゲート対象で、**オートでも承認を維持する**（共有フォルダへ移すと閲覧・RAG の可視範囲が
  広がり移し戻しても開示は取り消せず、ルートへ移すと継承権限が外れて戻せないことがあるため）。全自動（bypass）は
  明示オプトインの「全ての要確認ツールを自動承認」なので、他の不可逆ツールと同じく `drive.move` も自動承認する。
  作成系（`save_document` / `save_sheet` / `csv.write`）は `parent_id` で保存先を指定でき、下書き系
  （`save_note` / `save_slide` / `save_csv`）の `parent_id` は保存ダイアログの初期値にとどめる（確定は人）。
- **ワークスペース封じ込め（#350 で明示化）**: 自律 fs ツールは thread の起動フォルダ（`root_folder_id`）配下限定。
  名前解決は root 直下の SQL 完全一致のみ（パス解釈なし）・全操作は発話ユーザーの AuthContext（昇格しない）。
  フォルダ未指定は `agent-workspace-<thread>` を自動生成（「未指定なら Drive 全体」は採らない）。
  不変条件テスト: `crates/chat/tests/workspace_containment_it.rs`。
- **web ツール**: 新トレイト `SearchProvider`（SaaS=Brave Search API / オンプレ=SearXNG / エアギャップ=機能無効）。
  SaaS の選択肢に TinyFish Search API（`websearch.backend=tinyfish`・API キー必須・#1288）を足す。
  自己ホストの SearXNG は上流エンジンが送信元 IP 単位で CAPTCHA・403 を返すと全クエリが空になり、
  検索語を変えても回復しないため、外部 API を選べるようにする（shiki-preview は TinyFish）。
  **ページ取得は検索と別ポリシー**: allowlist に検索プロバイダだけ載せると検索結果 URL が開けないため、
  web ツール有効時、取得はサンドボックスを介さずホスト側で行い（#348・§4.6）、**宛先は解決後 IP の検証＋
  接続アドレス固定**で公開ホストに限定する（シークレット添付なし・リダイレクト非追従）。
  管理者ポリシーのドメイン拒否リストを重ねられる。
- **冪等 read はステップ内で並列実行する（#349）**: 1 ステップでモデルが出した呼び出しのうち、
  `Tool::is_read_only()` を表明したもの（`web_search` / `web_fetch` / `doc_search` / `doc_read`）だけを有界並列
  （既定 4・`chat.parallel_read_tools`）で走らせる。承認要・破壊系は従来どおり逐次で `Approver` を待ち、
  read はその待ちと並行して進む。**観測（`ToolResult`）とイベントは常に呼び出し順**に整列してから積む
  （再現性・監査）。同一ホストへの `web_fetch` はレーンを分けて直列化する（相手先への礼儀）。
  deep research の「検索 → 複数ページ取得」ファンアウトが直列にならないための土台（PIT-49）。
- **deepresearch = agent-core のプリセット**（専用エンジンを作らない）: 「長ホライズン＋web.search/rag.search/
  document.write＋サンドボックス」構成の first-party skill（FR-7 の枠）。成果物はストレージ保存→自動 RAG 対象化。
- **委譲（`subagent`）はロールで役割を分ける（#391・#402・#407）**: 子は**新しい履歴**で回し、親へ返すのは
  合成済みの成果だけ（生の取得本文は返さない）。`AuthContext` は親と同一・ツールは read-only の明示
  allowlist・`subagent` 自身は渡さない（入れ子の入れ子が構造的に不可能）。ロールは 3 つ:
  **research**（調べて findings。`boundary` 必須で重複なく割る）/ **plan**（ツールを渡さず、手元の知識だけで
  「何を確かめるべきか」を返す）/ **verify**（書き上がったレポートと証拠台帳を突き合わせ、**指摘リストだけ**を
  返す。書き直しはさせない）。**執筆は委譲しない**が、**検証は執筆ではないので委譲する** — 書いた本人が
  同じコンテキストで自分の主張を確かめると確証バイアスがそのまま残るため（#407）。子の消費は
  `Spent::add_external` で親へ積み、親の予算で止まる（トークンが十数倍になり得る機構の唯一の安全弁）。
- **作成系の道具での予算の 1 回だけの拡張（D-53 の HD-4 (c)・D-204）**: 通常の会話の予算（既定 6 手）は、道具を探す・
  スキーマを読む・作る・直して送り直す・答える、で尽きる。全体は上げず、作成系の道具（今は `emit_workflow`。
  テーブル・アプリの作成の道具は足したときに加える）を初めて呼んだ run だけ、手数・トークン（新規ぶん）・費用・1 応答の
  出力上限を `chat.app_builder.*`（既定 24 手・60 万トークン・$2・1 応答 32768）まで 1 回だけ広げる
  （`AgentOptions::budget_extension`）。モデルのコンテキスト窓が分かるときは、広げた 1 応答の上限を、窓から prompt の
  見積りと窓の 5% を引いた残りに収める（元の上限は下回らない・D-220）。**広げたかどうかは保存せず、毎ステップ履歴の呼び出し（tool_use）から導く**
  （チェックポイントの形を変えずに、再開・古いチェックポイント・takeover でも元の手数へ戻らない）。失敗・却下された
  呼び出しも数え、`tool_search` で定義を読み込んだだけでは広げない。数えるのはその run に提示した道具だけ。上限は
  固定値なので、プロンプト注入で何度呼ばせても広がるのは 1 回ぶん。トークンと費用の上限は残り、どれかに達したら
  着地する。思考強度と system は途中で変えない（キャッシュと一貫性）。自律は元から大きい予算で回るので付けず、
  サブエージェント・ワークフローの agent.invoke・ミニアプリの AI にも効かせない。
  1 応答の上限・予算の判定・着地はステップの頭の予算で行い、ツール結果に載せる [予算] の残量（#1176・
  `docs/agent/budget-planning.md`）は、このステップの呼び出しを履歴に入れた後の予算で数える（頭の予算で数えると、
  初めて作成系の道具を呼んだ手で「残り 1 ステップ」と出てモデルが畳む・D-216）。出力の上限で切れた呼び出しに返す
  結果も、入れた後の予算で次の応答の上限を見る。それで上限が広がったときは、小さく分けさせず「上限を N トークンに
  広げたので同じ呼び出しを書き直して」と返す（分けると、同じ呼び出しで収まるのにワークフローを部分ごとに作り、版が
  余分に増える）。書き直させる回数の上限（1 run で 3 回）は変わらない。
- **カスタム指示（設定 → パーソナライズ・#900）**: 本人が「自己紹介」「答え方の希望」（各 1500 文字）と
  「口調」を登録する（`user_custom_instruction`・tenant_id＋org＋user_id で 1 人 1 行・`GET/PUT /me/custom-instructions`）。
  生成ワーカーは run の実行主体の分を読み、system のプロファイル基本指示の後・skill の指示文／発話ごとの
  ツール指定／門の注記／今日の日付より前に `<custom_instructions>` で区切って足す（本文の山括弧は全角化し、
  閉じタグを偽造させない）。本人の発話と同じ重みの希望で、ツール・承認・認可には触れず、規則・手順と
  食い違えばそちらを優先させる。保存は次の発話から効く。変更は監査に残す
  （`me.custom_instructions.update`・本文は残さず文字数と口調だけ）。
- **ユーザー設定（設定 → チャット／表示・#952）**: 送信キー（Enter／Ctrl・⌘+Enter）・新しいチャットの既定
  （モデルと思考の深さ・Web 検索・承認モード）・思考過程の展開・操作ログの表示（シンプル／詳細・#1233。
  シンプルはツールごとの行や失敗を見出しに出さず進み具合だけを出し、開いた詳細には失敗も含めて全部出す）・
  日時の表示（日時／経過時間）を本人が
  アカウント単位で持つ（`user_preference`・tenant_id＋org＋user_id で 1 人 1 行の jsonb・`GET/PUT /me/preferences`）。
  型と検証は `chat::preferences` に閉じ、欠けた項目・読めない値は既定値で読む（項目追加に migration を要しない）。
  どれも画面側の好みで、サーバは認可・承認・ツールの提示に使わない。**既定の承認モードもホームの
  エージェントのモードにある承認モードの選択欄の初期値にすぎない**: スレッドはどの入口でも承認必須で作り、
  利用者がエージェントのモードで（初期値のまま、または選び直して）送ったときだけ、ホームが作成直後・最初の
  発話の前にそのモードを設定する（従来の明示操作の経路）。全自動（bypass）は既定へ新しく選ぶ保存時に
  org キャップ（`tenant.allow_autonomous_bypass`）を検査して明示エラーにし（保存済みの全自動を持ったままの
  ほかの項目の保存は拒否しない）、org が禁止していればホームは承認必須を初期値にする。既定のモデルも
  送信時は従来どおり API が検証する。変更は監査に残す（`me.preferences.update`・保存した値。個人の記述を含まない）。
- **ホームの「今日のこと」（#965）**: 本人の分だけを返す読み取り API を 3 本持つ。
  `GET /me/approvals` は自分が actor の承認待ち run（承認できるのは actor 本人だけ）を tenant＋org＋actor で
  1 本の SQL に絞り、thread の editor を OpenFGA でまとめて確かめる（承認 API と同じ relation・HigherConsistency）。
  ツールの入力・理由は返さない（中身は会話の承認カードで確かめる）。`GET /me/workflow-runs` は本人に見える
  ワークフロー（viewer の ListObjects・所有を含む。一覧の件数上限では切らない。可読集合が上限 500 を超えたら RAG と同じく tenant＋org に縮退）を先に確定し、直近 24 時間に実行が終わったものだけを viewer で
  確かめ直してから、成功・失敗の件数と失敗の明細（最大 3 件）を返す。`GET /me/usage` は利用上限の判定と同じ
  集計（日本時間の暦月・tenant＋本人）で当月の利用額と上限を返し、上限が無い環境では集計しない（`null`）。
- **会話履歴は tenant スコープのスキーマで新設（SAAS.1 / #91）**: thread/message テーブルは既存規約を踏襲し
  全行 `tenant_id text not null`＋複合 PK/unique に `tenant_id` を含める（例: `node` の
  `(org, tenant_id, parent_id, name)`）。thread の OpenFGA オブジェクトも `thread:<tenant>|<id>` になるよう
  `authz::Namespace` に `thread()` ビルダを追加する（現状 organization/role/folder/file のみ）。

#### 4.4.1 非同期生成（バックグラウンド継続生成・run 抽象）

チャット送信後にページを離れても生成が続く。生成ジョブは単発 LLM 呼び出しではなく **agent-core の run**
（ツール呼び出しを含むループ）であり、**durability はステップ境界（ツール呼び出し完了点）にのみ存在する**
（workflow-engine と同じ原理。[miniapp-platform §2](./miniapp-platform.md) と claim/リース/チェックポイントの
実装パターン・テーブル規約を共有）。

- **投入**: `POST /threads/:id/messages` が単一 Tx で「ユーザーメッセージ保存＋run 行(status=queued)＋jobq enqueue」
  （outbox と同型）→ 202 で `run_id` を即返す。
- **実行**: shiki-server 内 tokio ワーカープール（**チャット専用の高優先レーン**。ワークフロー/ingestion と同居させない）が
  `FOR UPDATE SKIP LOCKED` で claim＋リース（heartbeat）。イベントを `(run_id, seq)` で DB 追記＋Redis pub/sub 配信。
- **購読**: `GET /runs/:id/events`（SSE/EventSource）。順序は必ず **①Redis 購読を開始 → ②`Last-Event-ID`(=seq)
  以降を DB からリプレイ → ③ライブイベントと合流し seq で重複破棄**。リプレイ完了前に届いたライブイベントは
  バッファして seq 順に放出する（**先リプレイ→後購読はその隙間のイベントを取り逃がすため禁止**）。
  どのインスタンスでも Redis 経由で受信。
- **整合性の不変条件**: ①単一ライタ（リース保持ワーカーのみ）＋ `(run_id, seq)` unique で追記 exactly-once
  ②クラッシュ回復はステップ境界から（完了済みツール結果はチェックポイント復元、**生成途中の LLM ストリームは破棄して
  当該ステップのみ再生成**。「途中から続き生成」は採らない。#351 で配線済み: 自律 run はステップ境界ごとに
  Checkpoint（計画・消費・剪定後履歴・ループ検出器）を `generation_run.checkpoint` へ fenced 保存し、
  claim/takeover 時に resume へ渡す・端末確定でクリア・projection はイベント replay で再構築。
  **通常の会話は、作成系の道具（`emit_workflow`・試運転の `try_workflow`）を呼んだステップの終わりから保存を始める**
  （R1・T03。sink が呼び出しのイベントを見て立て、run の終わりまで下ろさない。チェックポイントのある run は自律かどうかに
  よらず resume し、再開した run は最初から保存する）。429 などで run を頭からやり直すと作成や試運転が二重に走るため。
  呼び出しから境界までの窓は、作成の冪等（同じ run で本人が作った同名）と試運転の台帳・承認カードが受け持つ。
  作成系の道具を呼ばない通常の会話は従来どおり保存しない）③キャンセルは status=`cancelling`＋pub/sub 通知で
  ステップ境界・ストリーム読取ループが検知（サンドボックス実行中ツールへ kill 伝播）
  ④課金は attempt 単位で実消費を記録（表示は run 単位に集約）。
- **途中で止まった理由（GAP-106）**: agent-core の停止理由のうち、自然な終了と利用者の停止以外
  （`chat::StopReason`: 出力の上限での打ち切り `truncated`・手数／時間／トークン量／費用の上限
  `step_limit` / `time_limit` / `token_limit` / `cost_limit`・失敗の繰り返しの検知 `loop_detected`）を、
  run の確定と同じ Tx で `message.stop_reason` に書き、SSE の `done` イベントと `GET /threads/:id/messages` の
  `Message` に `stop_reason` として載せる（自然に終わった回答では項目を出さない）。画面は回答の下に理由と
  続け方の注記を出す（生成の直後も読み直したときも）。古典 RAG の経路はツールのループが無いので、
  出力の上限での打ち切りだけを残す。プロバイダの拒否（`refusal`）は agent-core が自然な終了にまとめるため、
  まだ区別しない。

### 4.5 llm-gateway（自作・in-process）

- 内部正規形=OpenAI互換スキーマ（⚠️ 中立 content-block 案は [PIT-9](./design-caveats.md)。Task 3.2 着手時に確定）。
  薄いアダプタで vLLM / Anthropic / Gemini /（必要なら Azure）。
  Chat Completions を話さないモデル（Responses API 専用）は OpenAI Responses アダプタで受ける
  （`llm.backend=openai_responses`・#535）。会話ごとの ID（スレッド ID）はルーティング・キャッシュの
  手がかりとしてだけ渡す（`llm.session_header` で指定したヘッダ・`prompt_cache_key`）。
  会話はサーバに持たせない（`store: false`）ので、推論モデルの推論アイテムは暗号化された中身ごと受け取り、
  中立形の不透明なブロック（`Block::Reasoning`・プロバイダ名付き）として履歴に積んで、同じプロバイダへの
  次のツールのターンでだけ送り返す（他のプロバイダ・アプリ向け SSE には出さない・#542）。
- **LiteLLM は `LlmProvider` 実装の一つ（オプションアダプタ）**（2026-07-05 確定・#32）:
  雑多な外部プロバイダを一括で足したい時だけ LiteLLM Proxy アダプタを有効化。
  **チョークポイント（会計・認可・監査・Langfuse）は Rust in-process から動かさない**。
  エアギャップ構成では LiteLLM を積まない（vLLM 直結のみ・NFR-2 無傷）。
- 機能は必要分のみ（フォールバック/リトライ/トークン会計/Langfuse計装/権限注入）。
  セマンティックキャッシュ・高度ルーティング・仮想キーは後追い。
- **モデルカタログ**: モデルの実体（接続先・API キー）・**モデル別単価（課金単価表と同居）**・国外処理バッジ
  （データレジデンシ明示）は**デプロイ設定（運営側）が正**で、組織の管理者（`organization#admin`）は管理コンソールで
  「許可モデルリスト＋既定モデル（Auto かモデル）＋ユーザーに選ばせるか＋Auto の振り先」を管理する（単価は閲覧のみ・#553）。
  設定の粒度は **tenant_id ＋ org**（権限・利用量集計と同じ単位）。許可リストは管理者が保存した時点で確定し、
  それ以降にカタログへ足したモデルは管理者が有効にするまで使えない。未保存の組織はカタログの既定を使え、
  同意を取ってから使わせたいモデル（国外処理など）はカタログ側で `requires_opt_in` にする。
  許可外モデルは投稿時（400）に加えて **gateway の `stream` が経路によらず拒否する**（チャット・ミニアプリ・
  ワークフロー・エージェント）。ユーザーのモデル選択 UI はカタログの範囲内。
  モデルを指定しない呼び出し（ワークフローの `llm.invoke`・instructions だけの skill・ミニアプリの AI 能力）は、
  経路によらず組織の既定（Auto を含む）で解決する（チャットと同じ `resolve_choice`）。ワークフローとミニアプリの解決では
  本人専用のモデル（ChatGPT プラン）を、呼び出し主体によらず候補から外す。解決は入口で 1 回行い、解決後のモデル名を
  生成・会計・監査・ノード出力に同じ値で残す（gateway の `stream` に model を渡さない呼び出しはデプロイ設定の既定モデルで動くので、
  ノード・ミニアプリの経路は解決したモデルを渡す）。ワークフローで指定したモデルは保存時と実行時に組織の許可へ照らし、
  使えなければ既定へ戻さずに失敗する（選択を禁じた組織では既定と違うモデルを拒否する）。ミニアプリが明示したモデルも置き換えず、
  インストール時の許可モデルに加えて、ワークフローのノードと同じ規則で組織の許可と選択の禁止に照らし、使えなければ 400 と
  分かる誤りのコード（`model_choice_disabled`・`model_unavailable`・`no_model`。ワークフローの step の誤りと同じ語彙）で断る
  （D-117・BUG-140）。インストール時の許可モデル（アプリのモデルの一覧）は、明示したモデルなら解決の手前で照らし（一覧の外は
  403）、省略なら組織の既定で解決した後のモデルで照らす（既定が一覧の外なら断る・fail-closed）。一覧を宣言したアプリでも、
  組織の既定が一覧に入っていれば、省略で動く（選択を禁じた組織でも使える）。選択を禁じた組織で、組織の既定が一覧に入って
  いないアプリは、どう呼んでも使えないので、`model_choice_disabled` の文でそう言い、一覧へ組織の既定を足して入れ直すか、
  モデルを選べるようにするよう案内する。
  選択の禁止の規則はチャット・ワークフロー・ミニアプリで 1 か所（`TenantLlmSettings::may_choose`）から来る。
  利用者ごとのプロバイダの制限（`llm.user_provider_rules`・#1014）は、チャットの一覧・生成・判定で呼び出した本人に掛け
  （一覧から外し、既定は Auto へ差し替え、Auto は使えるモデルに絞る）、ワークフローとミニアプリの主体には掛けない。ワークフローの
  編集画面のモデルの欄と保存時の照合は、編集（保存）する人の制限を通し、使えないモデルを並べず、保存で断る（モデルを省いたノードと、
  instructions だけのスキルを呼ぶ skill.invoke も、実行時に動く既定が使えなければ断る・D-169・D-185・[ir.md](./workflow/ir.md) §7.3）。実行時の解決は変えない。
  `stream` の許可チェックは最終防衛線として残る。明示したモデルには組織の思考強度の既定を送らない。
  ワークフローの `llm.invoke` に書いた思考の深さ（`effort`）は、組織がモデルの選択を禁じているときと、モデルを省略して
  Auto で動くときは使わず、組織の設定に従う（チャットと同じ・D-75・[ir.md](./workflow/ir.md) §7.3）。選択を禁じた組織で既定と同じモデルを
  明示したノードは、省略と同じに解決する（思考強度も組織の既定。明示したモデルに既定の思考強度を送らない規則の例外）。
  ミニアプリの AI 能力が送る思考の深さにも同じ規則を当てる（選択を禁じた組織と、省略して既定の Auto で動くときはアプリの指定を
  使わない・選択を禁じた組織で既定と同じモデルを明示したものは省略と同じに解決する・BUG-116・BUG-140）。
  skill のモデル既定（FR-7）もここに整合（実行時点の許可リストと選択可否で照らし、外れていれば Auto の振り先へ戻す）。任意でモデル別の**コンテキスト窓**を持ち、agent-core は
  これを剪定閾値の天井に使う（有効窓＝窓 − 1 応答の出力上限・#529）。自律版で圧縮が有効なら、有効窓の 0.6 で古いやり取りを LLM の要約に置き換え（直近の有効窓 25% は逐語）、0.85 で剪定する（最後のツール結果以外を畳む。ただし直近ターンの結果が 1 ステップの結果の上限に収まれば守る）。圧縮を使わない run は従来どおり 0.6 で古いツール出力を畳む（詳細は [docs/agent/small-model-harness.md](agent/small-model-harness.md)）。作成系の道具で広げた 1 応答の上限も、この窓に収める（D-204 の段落・D-220）。Compose 等の env だけの構成では `SHIKI__LLM__CONTEXT_WINDOW_TOKENS` で既定モデルの窓を渡す。
  **表示名**: モデルの `display_name` に加えて、プロバイダにも表示名を持たせる。追加プロバイダは `llm.providers[].display_name`、
  既定プロバイダ（`llm.backend` 等の単一設定）は `llm.display_name` で、管理コンソールとユーザーのモデル選択の
  プロバイダ見出しに使う（省略時はプロバイダ ID。既定プロバイダは `default`・#583）。
  **本文に思考を混ぜるモデル**: 思考を `reasoning_content` ではなく本文の先頭に `<think>…</think>` で返すモデル
  （MiniMax M3 等。Gemini API の OpenAI 互換口の Gemma 4 は `<thought>…</thought>`・#743）は、カタログで `reasoning_in_content = true` にする。Chat Completions アダプタは、そのプロバイダへ
  送る実モデル ID（`real_id`、省略時は `id`）単位で本文先頭のタグを思考ブロックへ振り分ける。同じプロバイダで
  同じ実モデル ID を指す別のエントリにも効く。既定は false（`<think>` を正規に出力させる用途で、回答を思考と
  取り違えて消さないため・#584）。
  **ツール呼び出しの付帯情報**: Chat Completions のツール呼び出しに付いてくるプロバイダ固有の `extra_content`
  （Gemini API の `thought_signature`。Gemini API は送り返すことを求める）は不透明な推論ブロックとして履歴に持ち、
  次のターンで同じ呼び出しへ付けて返す。ツールを呼んだのに `finish_reason: "stop"` を返すプロバイダ（同）は、
  呼び出しがあればツールのターンとして扱う（#743）。
- **ChatGPT プランの個人利用（プレビュー環境限定・#854）**: モデルの実体はデプロイ設定が正、の**例外**として、
  連携した本人の ChatGPT Plus / Pro のプラン枠で GPT モデルを使うプロバイダ（`chatgpt_plan`）を置ける
  （`llm.chatgpt.enabled`・既定は無効。SaaS・オンプレの提供対象ではない）。資格情報は API キーではなく、
  本人が設定 → 接続済みアプリから OpenAI の Sign in with ChatGPT（オープンソース向け dynamic client・PKCE）で
  得たトークンで、アクセス・リフレッシュトークンはサーバ側のファイル（0600）にだけ置く（再ログインでは OpenAI の
  手順どおり前回の ID トークンを `id_token_hint` として本人のブラウザ経由で認可サーバへ渡す）。戻り先が
  `127.0.0.1` 固定でリモートのサーバに届かないため、ブラウザが戻された URL を本人に貼ってもらい、サーバ側の
  PKCE verifier で交換する（公式手順外・自己責任の扱い）。接続はプロセスに 1 件で、リフレッシュトークンが更新の
  たびに置き換わるので単一レプリカ・プロセス内で直列にする（全利用者が通る照合はこの直列化を待たない）。
  連携・解除は監査に残す（`me.chatgpt.connect` / `me.chatgpt.disconnect`）。
  **使えるのは連携した本人だけ**（tenant_id ＋ org ＋ principal が一致するユーザー）で、gateway の `stream` が
  経路によらず照合する（他の利用者・ワークフロー等の実行主体には使わせない＝プラン枠を他人に消費させない）。
  組織の既定や Auto の振り先に選ばれていても、モデルの解決は呼び出し主体から見た設定で行い、本人以外には
  無効に見せる（既定は Auto へ、Auto は次の候補へ落ちる）。単価は 0（本人のプラン枠で払う）・国外処理扱いで、
  組織のデータを個人のアカウントへ送るため `requires_opt_in`（管理者が公開するまで使えない）。
- **思考強度の正規化**: `effort: low/medium/high` を内部正規形に持ち、各アダプタが reasoning budget /
  thinking tokens に翻訳。UI は3段階セレクタのみ（プロバイダ固有ノブは晒さない）。
- **構造化出力と拒否（GAP-13）**: 中立形の生成リクエストに応答の形 `response_format`（`json_schema`＝名前と
  JSON Schema・`json_object`＝スキーマなしの JSON オブジェクト）を持ち、停止理由に `refusal`（プロバイダの
  安全分類器などによる拒否。Anthropic の `stop_reason: "refusal"`、OpenAI 互換の `refusal`・
  `finish_reason: "content_filter"`）を持つ。効かせ方はモデルカタログの `structured_output`
  （`json_schema` / `json_object` / `prompt`）で決め、gateway の `stream` がアダプタへ渡す前に整える。
  - 既定は「プロンプトで指示し、結果を検証する」（`prompt`: system の末尾に指示とスキーマを足し、
    プロバイダには形の指定を送らない）。Anthropic は対応モデルで `json_schema`（`output_config.format`）を既定にし、
    対応表に無い旧モデル（Claude 3 系・Opus 4.1 以前など）は接頭辞で除いて `prompt` にする。OpenAI 互換
    （vLLM・Gemini を含む）は版・実装で対応が違うので既定は `prompt` で、確かめたモデルだけカタログで
    `json_schema`（`response_format: json_schema`）か `json_object` を有効にする。Responses API と ChatGPT プランは
    `prompt` だけ。種別が写せないモード（Anthropic の `json_object` など）は `prompt` として扱う。
  - プロバイダへ送るスキーマは、受けない制約（数値・文字列の範囲、正規表現、配列の件数、対応外の `format`）を
    落として説明文に書き足し、全オブジェクトを閉じる（`additionalProperties: false`）。OpenAI 互換の `strict` は
    全プロパティが必須のときだけ付ける。**正しさはどのモードでも呼び出し側の事後検証が正**で、制約付き
    デコードは形の誘導にすぎない（ワークフローの `llm.invoke` の検証・修復は workflow-engine が持つ）。
  - 形の項目は、作者が並べた順でプロバイダへ書く（制約付きデコードは送った順に書き、指示だけのモードでもモデルは
    示された順に書きがち・[PIT-82](./design-caveats.md)・D-103）。各オブジェクトの `x-order` に書かれたキーを
    その順に先に、残りを保存された順（辞書順）で後ろに置き、`x-order` そのものは送らない。workspace の serde_json
    は `preserve_order` を有効にしないので、値の Map は辞書順のまま、本文を書くときだけ順を決める（`x-order` の
    無い形は今までと同じバイト列）。
  - Anthropic アダプタは effort と format を同じ `output_config` に併合する（片方で上書きしない）。
    `temperature`・`top_p`・`top_k` は Anthropic へ送らない（新しいモデルは既定以外を 400 で拒む）。決定性は
    temperature に頼らず、構造化出力・版の固定・checkpoint で担保する。
  - プロバイダがスキーマを拒んだ 4xx（Anthropic の上限は、1 回の要求の全スキーマの合計で任意項目 24・
    union 型〔`anyOf`・型の配列〕16・strict ツール 20、文法のコンパイル 180 秒）は、プロバイダの本文を
    利用者に出さない定型文の誤りにし（本文はログにだけ残す）、呼び出し側が出力の形の誤りとして扱えるようにする。
  - それ以外の 4xx（429 を除く）も、プロバイダの本文（要求の ID・組織やワークスペースの ID・URL が入りうる）を
    誤りの文言に入れない。文言は `{プロバイダ} {状態}: プロバイダが要求を受け付けませんでした（誤りの種類）` で、
    誤りの種類は本文の `type`・`code`・`status`・`error`・`detail` にある英字と `_`・`.`・`-` だけの語
    （`invalid_request_error`・`context_length_exceeded` など・3 つまで）に限る。数字を含む値（`org-abc123`・`req_011…`
    のような識別子）は拾わない。呼び出し側が文言で見分ける語（ChatGPT プランの対象外 `subscription_sharing_user_not_eligible`）は、
    本文のどこにあっても 3 つの上限より先に載せる（本文の並びで落とさない）。本文はログにだけ残す。すべてのアダプタが
    `provider::rejection` の 1 か所を通る（BUG-87）。
  - 5xx（Anthropic の 529 を含む）も同じく本文を誤りの文言に入れない。文言は `{プロバイダ} {状態}: プロバイダが一時的に
    応答できませんでした（誤りの種類）`（`LlmError::Unavailable`・誤りの種類の選び方は 4xx と同じ）で、すべてのアダプタが
    `provider::unavailable` の 1 か所を通る。流し始めた後にプロバイダが返した誤り（Responses API の `error`・
    `response.failed` のイベント、OpenAI 互換の素の誤りの JSON）も `{プロバイダ}: プロバイダが応答の途中で失敗しました
    （誤りの種類）` にする（`provider::midstream_failure`）。ミニアプリの AI の能力（応答の本文・SSE の error イベント）と
    agent.invoke の誤りへ、そのまま運ばれるため（BUG-210）。呼ぶ側は状態の行の「Timeout」「timed out」でタイムアウトを
    見分けるので、標準に名前の無い中継の時間切れ（522・524・598）にも時間切れと分かる名前を付ける。
  - Anthropic の SSE では、流し始めた後の `event: error`（`overloaded_error` など）も `{プロバイダ}: プロバイダが応答の
    途中で失敗しました（誤りの種類）` にし、終わりの合図（`message_stop`、または `message_delta` の `stop_reason`。
    OpenAI 互換の `[DONE]`・`finish_reason` にあたる）が無いまま閉じたストリームと、書きかけの `tool_use` で閉じた
    ストリームも完了にしない。どちらも OpenAI 互換の終わりの合図の無いストリームと同じく、プロバイダが切った印
    （`CUT_BY_PROVIDER`）付きの一時障害にし、まだ何も確定していなければ gateway が送り直す（BUG-214）。
  - Responses API の SSE でも、流し始めた後の `error`・`response.failed`、`response.completed`（か
    `response.incomplete`）の無いまま閉じたストリーム、大きさの上限（1 行・1 イベント 8 MiB）を超えた行・イベントに
    同じ印を付ける。3 つのアダプタに共通の本文の読み取りで、流し始めた後に接続が切れた誤りにも付ける。HTTP
    クライアント自体の時間切れは、こちらの無通信・全体の上限と同じく暴走止めなので付けない。ChatGPT プランも同じく
    送り直す。プランは連携した本人の生成にだけ使えるので、送り直すのも本人の生成だけで、送り直しのたびにトークンを
    取り直して本人と照合し直す（BUG-224）。
  - モデルが返したツールの引数の JSON が読めない呼び出しは、`{}` にして渡さない（読むだけのツールが既定の値で動き、
    副作用のあるツールには「項目が無い」としか伝わらず、ミニアプリの AI の能力は空の引数と見分けられないため）。
    応答が出力の上限で止まったなら、上限で切れた呼び出しとして渡さないだけにする。エージェントは始まりだけ届いた呼び出しを
    `{}` で履歴に積み、実行せずに「切れた・小さく分けて呼び直す」の結果で閉じて、次の生成で書き直させる（同じ応答の
    引数まで届いた呼び出しも実行せず、送り直させる）。書き直させるのは 1 run で 3 回までで、使い切ったら打ち切りで止まる
    （D-220）。
    それ以外は `{プロバイダ}: モデルがツールに渡す値を読める形で返しませんでした` の一時障害（同じ印付き）にする。
    呼び出しの始まりを渡した後なので gateway はふつう送り直さず、その生成の失敗になる。空の引数は引数の無い呼び出し
    （`{}`）として渡す。3 つのアダプタが `providers::tool_args` の 1 か所を通る（BUG-225）。
  - プロバイダへ要求を送れなかった誤り（接続を断られた・名前を引けない・TLS・時間切れ）は、送り先の URL（ホスト・IP・
    ポート・パス・userinfo）を文言に入れず、`{プロバイダ}: プロバイダに接続できませんでした（送り先の名前を引けません）`
    のように種類だけを言う（`providers::send_failure`。URL は userinfo とクエリを伏せてログにだけ残す）。オンプレの
    vLLM などの内部のホスト名が、ミニアプリの AI の能力の応答と agent.invoke の誤りに出ないようにするため。時間切れは
    呼ぶ側がタイムアウトを見分けられるよう `timeout` の語を残す（BUG-218）。
- **決定モデル（FEAT-1・D-6）**: 文章を生成せず、質問ごとに決められた選択肢（choice）・段階（score）・
  はい/いいえ（boolean）で答え、確からしさ（0〜1）を付けて返すモデル。生成と入出力の形が違うので、
  `LlmProvider` とは別の差し替えトレイト `DecisionProvider`（`decide(&DecideRequest) -> Result<DecideResponse,
  DecideFailure>`）にする（非生成モデルを別トレイトにした `EmbeddingProvider` と同じ）。ワークフローの `ai.decide` が使う。
  - **カタログ**: モデルに種類 `modality`（`chat` 既定 / `decision`）を持つ。判定用のモデルはチャットのモデル選択・
    既定・Auto の振り先に出ず、`stream` に渡すと拒否する。LLM に判定を真似させるエントリ（llm_decider）は、元にする
    chat モデルを `decision_via` で指し、`provider` を元のモデルと同じにする（会計・利用上限の軸を揃える）。元のモデルが
    本人専用（`chatgpt_plan`）なら起動を止め、元のモデルが国外処理なら判定用のモデルも国外処理と表示させる。
    `decision.samples`（1・3・5）と `decision.effort`（既定 low）で出し方を決める。`decision_via` の無い判定用の
    モデルは、振り先が stub のときだけ決まった規則で答える stub の決定器になる（テスト・E2E 用）。
  - **組織の許可**: 許可リストは種類を問わず全部を持ち（管理者の保存のたびに組み直すので、chat に絞ると判定用の
    モデルが黙って消える）、呼び出し元ごとに種類で絞る。チャットの選択・既定・Auto・`resolve_choice`・
    `llm.invoke` の照合・`GET /llm/models`（既定）は chat モデルだけ。chat モデルが 1 つも有効でない保存と、
    既定・Auto の振り先に判定用のモデルを選ぶ保存は 400。`GET /llm/models?modality=decision` は判定ノードの
    モデル欄向けで、元の chat モデルも有効な判定用のモデルだけを返す（`auto` は無い）。管理コンソールでは
    判定用のモデルに「判定用」と元のモデルを出し、既定にはできない。
    **モデルの選択の禁止（「ユーザーに選ばせるか」を切った組織・`allow_user_choice = false`）は chat のモデルにだけ効き、
    判定用のモデルには効かない**（D-76）。判定には組織の既定が無く（`ai.decide` はモデルを必ず書く）、判定用のモデルは
    管理者が 1 つずつ公開するので、公開した時点で元の chat モデルでの判定も認めている。保存時の照合（`ir.model_choice_disabled`）
    も判定のチョークポイントも、判定用のモデルには選択の禁止を掛けない（[ir.md](./workflow/ir.md) §7.11）。
  - **チョークポイント `LlmGateway::decide`**: `stream` と同じ順で確かめる。カタログ（判定用でなければ拒否）→
    要求の上限（質問 20 件・選択肢 2〜100・段階 2〜10・判定材料 64 KiB）→ 組織の許可を判定用のモデルと
    **元の chat モデルの両方**で（fail-closed。国外処理のモデルを止めた組織で判定用のモデルが抜け道にならない）→
    請求先プロバイダの利用上限 → 決定器 → 応答と要求の突き合わせ（答えの過不足・値域・確率のキーと範囲。合わなければ
    内部の誤りに定型文の頭を付け、呼び出し側は再試行しない応答の誤りと見分ける）。**会計はチョークポイントの中で行う**（ストリームではないので、呼び出し側の記録漏れを構造的に
    無くす）。請求の単位は llm_decider なら元のモデル（その単価・プロバイダ）。使えた判定は呼び出し側の冪等キー、
    使えなかった判定（決定器の失敗・突き合わせで弾いたもの）で使用量のあるものは `{key}#f{uuid}` で記録する
    （呼び出し側のキーで記録すると、後の再試行・run の再開で成功した分が重複除去で消える）。決定器は失敗しても、
    それまでに使ったトークン量を `DecideFailure` で返す。判定材料と答えは Langfuse にも送らない（質問のキーだけ）。
  - **決定キャッシュ `LlmGateway::decide_cached`**（ワークフローの `ai.decide` の step 属性 `cache`・D-52 の H6・
    [ir.md](./workflow/ir.md) §7.11）: 組織の許可（判定用のモデルと元の chat モデルの両方）を確かめた**後**、利用上限の
    前に、範囲（テナント＋組織＋ワークフロー）と期限の内の答えを引く。キーは決定器の版（構築時にカタログから決まる
    `resolved_model`）・正規化した質問・正規化した判定材料の sha256 で、材料そのものは DB（`llm_decision_cache`）に
    持たない。当たれば会計も利用上限も通さずに返す（使用量 0・決定器を呼ばない）。外れたら `decide` と同じ経路で
    判定し、使えた判定で答えた版が構築時の版と同じものだけを書く。キャッシュの読み書きの失敗は判定を止めない。
  - **llm_decider**: 判定材料（state）を信頼しないデータとして `<state>…</state>` の封筒に包み、中の
    `<state`・`</state` を中和する（[PIT-56](./design-caveats.md)）。system は固定文で、封筒の外にはこちらの文と
    作者が書いた質問だけを置く（形に合わない答えを直させる依頼にも、モデルが出した値・キーの名前を写さない）。出力の形は根のプロパティを質問ごとにして全部必須にし（`{answer, confidence}`・
    answer は選択肢のキー／段階の名前の列挙か真偽値）、元のモデルの構造化出力のモードで送り、本文は型付きで読み直す。
    制約付きデコードは送った形の項目の順に書き、形は `serde_json::Map`（キーを辞書順に並べる）で送るので、答えの名前は
    `confidence` より辞書順で前に置き（答えを先に書かせる）、質問の名前は番号を頭に付けて（`01_category`）作者が並べた順に
    書かせる（まとめの質問を最後に置ける・[PIT-82](./design-caveats.md)）。確からしさは「選んだ答えが正しい度合い」で、
    「はい」の確率ではないと system に書く。
    形に合わない答えは 1 回だけ直させ、拒否と上限での途切れは直させない。確からしさは自己申告（1 回・選んだ値を
    max(申告, 1/n)）か多数決（k 回を並べて呼んだ得票率）で、どちらも**較正されていない**（`calibrated: false`・
    [PIT-81](./design-caveats.md)）。自己申告を 1/n まで引き上げた（はい/いいえで 50% 未満を申告したなど。取り違えや
    迷いの合図が値から消える）ときは、引き上げた質問のキーを応答の `raised_questions`（質問の順）に載せ、キーと数を
    ログ（target `llm_decider.low_self_report`）にも残す（判定の材料と答えは載せない・BUG-124）。`raised_questions` は
    差し替えトレイトの戻り値 `DecideResponse` の項目で（D-114）、ほかの決定器（stub・TypeSafe）と多数決は空を返し、
    この項目の無い決定キャッシュの古い答えは空として読む。チョークポイントの突き合わせは、質問に無いキーと重なりを弾く。温度は送らず、思考の深さは既定 low・上限のトークン数は low で 2048（深いと 4096）。
    決定器の版 `resolved_model`（`{元の実 ID}+llm_decider/{プロンプトの版}/k{回数}/{思考の深さ}`）を応答に載せ、
    プロンプトを改訂したら版を上げる（しきい値の測り直しのきっかけ）。
  - **TypeSafe System One 互換（`typesafe_systemone`・FEAT-1 の T9・実験的）**: 非生成の決定モデルの API（Jev）を
    呼ぶ決定器。判定専用のプロバイダ種別で、chat モデルを振ると起動を止める。`POST {base_url}/v1/systemone`（既定の
    接続先は `https://api.typesafe.ai`・Bearer）に `{model, state, questions: {キー: {type, instructions, criteria}}}` を
    送る（はい/いいえは `noul`）。判定用のモデルは `decision_via`・`decision` を書かず、`requires_opt_in = true`（既定は
    無効・組織の管理者が有効にするまで外へ送らない）・`processed_abroad = true`（米国で処理）・版を固定した `real_id`
    （`jev-1.13.0` など。別名 `-latest`・`-preview` は版ガードと決定キャッシュの版が合わないので起動を止める）・API キーを
    必須とする。請求の単位は判定用のモデル自身（入力トークンだけ課金される）。確からしさは shiki の意味（選んだ答えの
    確率・はい/いいえは max(p, 1-p)）に揃え、TypeSafe の `confidence`（分布の偏りの統計）は使わない。公開文書は較正を
    主張していないので `calibrated: false`（`method: native`）。応答の `model` が設定の版と同じか、版の直後が区切り
    （`-`・`+`・`@`）でなければ使わない（`jev-1.1` に固定して `jev-1.13.0` が答えたものは別の版・課金された分は会計に
    載せる・ワークフローの判定は再試行しない）。429 は定型文、401/403 は設定の誤り、そのほかの 4xx は要求の誤り、5xx・タイムアウト
    （最初の応答 10 秒・全体 30 秒）は一時障害に写し、ベンダーの本文は利用者に出さない。API キーが無いので、公開文書の
    形を返すモックでだけ確かめた（実 API・日本語の精度・決定性は未検証）。設定例には載せない。
  - 判定の失敗の種類（要求の誤り・拒否・途切れ・形に合わない・決定器の応答が要求と合わない）は、`LlmError` の
    列挙を変えずに定型文の頭で表し、呼び出し側は `decide_error_kind` で見分ける（応答の不整合は `Internal` の頭で
    表す。`Internal` を一律に再試行しないものにはしない）。答えた決定器の名前は `LlmGateway::decider_name` で引ける
    （ワークフローの出力と監査の `provider`）。
  - 決定キャッシュの行は、ワークフローの論理削除でトリガが同じ TX の中で消し、期限切れ・実行履歴の保持期間より前に
    書いた行・ワークフローの無い行は日次の実行履歴 GC が消す（[engine.md](./workflow/engine.md) §12.2）。
- `LlmProvider` トレイト実装そのもの。別プロセス化しない（ホップ0、部品削減）。外部クライアント向け API も同一プロセスで公開し、別サービス化は §4.1.1 の条件（3 つ目の消費者）で再検討する。
- **外部クライアント向け LLM API（全社共通ゲートウェイ・§4.1.1・2026-09-29 決定）**: skillex 等の社内他製品向けに、
  shiki-server が**同一バイナリで** LLM API を公開する（OpenAI 互換を想定。パス・形は実装タスク〔parallel-tracks SK.8〕で確定）。
  会計・監査・Langfuse・認可のチョークポイントは内部利用と**同じ経路**を通す（外部用の別経路を作らない）。
  認証は realm `shiki` の client_credentials トークン（`aud=shiki-llm`・`iss`/`aud`/`azp` 厳密検証）、
  会計は `azp` をキーにした**外部クライアント別名前空間**（消費側の org id は会計ラベルのみ・認可根拠にしない）。
  ⚠️ **未実装**: 現時点で `aud=shiki-llm` のトークンを受け付けるエンドポイントは `crates/` に存在しない。
- **トークン会計は `tenant_id` + `org` スコープで day-1 から刻む（SAAS.3 課金の集計元・#91）**:
  計測レコード（prompt/completion tokens・model・cost・trace_id）に `tenant_id` + `org` を**必須カラム**とし、
  監査ハッシュチェーンが `tenant_id|org` で直列化・スコープする前例に倣う。金額クリティカル
  （[PIT-28](./design-caveats.md)）なので冪等キーを持たせ、テナント単位の集計をバイパス不能にする。
- **利用制限（月次コスト上限・運営の安全弁・#757）**: デプロイ設定 `llm.limits`（**既定は無効**）で、
  ①**ユーザー 1 人あたりの月額**（`tenant_id` ＋ `user_sub`・全プロバイダ合算）と
  ②**プロバイダ別の環境総枠**（`provider_id`・**テナント横断**）を掛ける。判定は gateway の `stream`
  ＝経路によらず効く位置で**生成を始める前**に行い、超過は 429（文言はそのままユーザーへ出す）。
  集計元は会計そのもの（別に数え直さない）で、月の区切りは利用量ダッシュボードと同じ日本時間。
  集計に失敗したら生成しない（fail-closed）。これは**誰でも触れるプレビュー環境で API キーの請求を
  守るための運営側の設定**であり、顧客管理者が管理画面で決める**組織の予算上限（Phase 12.1）とは別物**。
  会計の `provider` 列はアダプタ種別（同じ種別の追加プロバイダを区別できない）なので、②が数える軸は
  デプロイ設定のプロバイダ ID を刻む `provider_id` 列。
  上限は「超えたら次から止める」線で**厳密な天井ではない**: ①1 回の生成の中で枠を跨ぐ分は止まらない
  ②判定は読み取りだけで加算は生成後なので、同時に始めた生成は全部通る（超過は同時実行数×1 回分まで）。
  厳密に守るには予約行＋advisory lock が要るが、プレビューの安全弁には要らないと判断した。
- **プロバイダの稼働状況（#1338）**: gateway がプロバイダのアダプタを包み（`LlmProvider` トレイトは変えない）、
  **試行ごと**（送り直しも 1 回）の結果（成功・障害・レート制限）と最初のデルタまでの時間（TTFT）を数える。
  呼び出し側の不備（400・`Config`）は数えず、401/402/403/404（キー失効・残高切れ・接続先の誤り）は障害に数える。
  各インスタンスはメモリで分単位に数えて `llm_provider_health` へ加算で書き出し（15 秒ごと・保持 7 日）、
  同じ値を OTel（`llm.provider.attempts`・`llm.provider.ttft`）にも出す。直近 5 分の値から
  正常・不安定・停止・利用なしの 4 段階に判定する（閾値はデプロイ設定 `llm.health`）。
  連携者個人の枠で動く ChatGPT プランは数えない。
  **見せ方**: 組織管理者は「AI > プロバイダ」で状態・24 時間の稼働バー・失敗率・TTFT p95 を、
  一般ユーザーはモデル選択のプロバイダ見出しで「応答が不安定」「停止中」の状態だけを見る
  （`/llm/models` の `provider_notice`）。プロバイダはデプロイに属し全テナントで共有するので、集計は
  `tenant_id` を持たない全体表（顧客データではなく、テナント消去・RLS の対象外）で、**件数は返さない**。
  分母が小さい率は件数そのものになるので、試行の少ない窓・時間では率と時間も返さず、最後の成功の時刻は
  15 分単位に丸める（[PIT-75](./design-caveats.md) と同じ「他テナントのペースを推測させない」考え方）。
  少数の失敗で全テナントに「停止中」を出さないよう、停止は試行が一定数以上あるときだけにする。
  ベンダーコンソール（§4.12）の全テナント横断の集約ヘルス・SLO とは別物で、こちらは**プロバイダの**稼働を
  利用者側から見るためのもの。流量の無い時間帯の疎通確認（能動的な確認）はまだ無い（「利用なし」と表示する）。

### 4.6 サンドボックス（3ティア・gVisor 既定）

**2026-07 方針転換（#97）**: `Sandbox` トレイトは維持し、バックエンドを用途別3ティアに再定義する。
設計原則4「隔離プリミティブは自作しない」は本件で**一部撤回**（Rust 製 in-process OS カーネルを自分たちが所有）。

**2026-07 再転換（本項）**: #97 で定めた「既定＝wasm」は**撤回し、既定バックエンドを gVisor とする**。
根拠は 3 ティア横断ベンチの実測（[bench](./sandbox/bench.md)）— wasm は create が桁違いに軽い（11ms・21MB）が、
**Python 実行が exec ごとの Pyodide 初期化で ~6s** かかる。gVisor は create 132ms・104MB と重いものの
**native CPython が 82ms（~75×速い）**。code_interpreter の実効体感は「create + 実行」の総時間で決まるため、
create レイテンシだけを見て wasm を選んだ #97 の判断は誤りだった。wasm ティアは廃止せず、
**runsc の動かない環境（開発ホスト等）でコード実行を退避させる明示指定のティア**として残す。
なお web_fetch は 2026-07（#348）に**サンドボックスを使わないホストネイティブ取得へ移した**（下記）。

> **実装ノート（2026-07・Phase 4）**: [agentos](https://github.com/rivet-dev/agentos) はカーネルを含まず
> TS SDK/ACP 層であり、カーネル実体はその依存 **[secure-exec](https://github.com/rivet-dev/secure-exec)**（Rust・
> Apache-2.0）にある。よって我々が **フォークして所有するのは secure-exec** で、`vendor/secure-exec/` に取り込む
> （[fork-policy](./sandbox/fork-policy.md)）。隔離の実体は **V8 アイソレート＋WASI polyfill＋wasm32-wasip1 ゲスト**
> であり wasmtime ではない（「ブラウザ級」隔離）。sidecar（V8/Pyodide を抱える）は per-sandbox の非特権子プロセスとして
> orchestrator が spawn する。code_interpreter は **numpy/pandas**（matplotlib は非同梱・可視化は §4.7 の図ブロック）。

```mermaid
flowchart TB
  ORCH[sandbox-orchestrator] --> TIER{Sandbox トレイト<br/>3ティア}
  TIER -->|runsc 不在ホストの退避先（明示指定）| WASM["wasm: secure-exec フォーク<br/>vendor/secure-exec・per-sandbox 非特権 sidecar 子プロセス<br/>V8＋Pyodide・仮想FS/PTY/仮想net内蔵"]
  TIER -->|既定・フルLinux/native CPython| GV[gVisor]
  TIER -->|最強隔離/GPU 契約要件| FC[Firecracker microVM]
  WASM --> VFS["仮想FS → StorageService 直結<br/>（Stage B・Phase 5。アルファは成果物をサーバ回収）"]
  WASM --> NET2[仮想 net スタック → egress allowlist をホスト関数で強制]
  GV & FC --> FUSE[FUSE: StorageService マウント]
  ORCH --> NET[egress デフォルト遮断 + allowlist]
```

| ティア | 用途 | 隔離保証（正直な主張） | アルファ |
|--------|------|----------------------|---------|
| **gVisor（既定）** | エージェント実行・skill・code_interpreter（native CPython・任意 pip）・ネイティブツールチェーン | ユーザー空間カーネル（VM 級ではない・PIT-24） | ✅ |
| wasm | runsc 不在ホストでの code_interpreter 退避（明示指定・Pyodide） | プロセス分離＋wasm 二層（ブラウザ級・VM級ではない） | ✅ |
| Firecracker | 契約上 VM 級隔離が要件の顧客・GPU | VM 級（KVM 前提） | ポストアルファ |

- **wasm ティアの構造**: agentos は仮想FS・プロセステーブル・PTY・仮想ネットワークスタックを自前に持ち
  ホスト上で何も実行しない。コマンド群（coreutils/git/curl 等）は wasm パッケージ、Node.js スクリプト実行可、
  任意ネイティブバイナリ・フル Python は動かない（必要なら gVisor/FC へ自動昇格＋管理者ポリシー。ノード設定にティア選択は出さない）。
  **in-process カーネルは shiki-server に同居させず、専用の非特権プロセス（`crates/sandbox-wasm`）に隔離して RPC で使う**。
- **FUSE の位置づけ変更**: wasm ティアでは agentos の仮想FSを StorageService に直結するため
  **カーネル FUSE が不要**（PIT-4 の syscall 粒度問題・PIT-22 の温機プール時間衝突が構造ごと消える。
  capability モデルは仮想FSバックエンドにそのまま適用）。FUSE は gVisor/FC ティア用として残す。
- egress は wasm ティアでは仮想 net スタックのホスト関数分岐で allowlist を強制（PIT-25 の SNI プロキシは gVisor/FC 用）。
- code_interpreter は選択ティアの制約インスタンス（ネット遮断・短命・実行後破棄）。**既定は gVisor**（native CPython）、
  wasm ティアを選んだ場合は Pyodide になる。ティアによって Python の実体（native / Pyodide）と
  利用可能ライブラリが変わる点は、上記「前提条件」の通り rootfs 側で揃える。
- **ティア選択の導線（admin ポリシー）**: コード実行系（code_interpreter / agent shell / workflow の agent.invoke の道具 code.run）の
  隔離ティアは server 設定 `chat.sandbox_backend`（`gvisor`（既定・#346 で反転済み）/ `wasm` /
  `firecracker`）で選ぶ。ユーザー/ノード設定には
  出さない。gVisor/FC は orchestrator 側で当該ティアが構成済み（runsc/rootfs 等）であることが前提で、未構成なら create は
  `Unimplemented` で fail する（静かに wasm へ降格しない・監査に残す）。native Python が ~75x 速いことが既定を
  gVisor にした根拠（[bench](./sandbox/bench.md)）。

- **web_fetch はサンドボックスを使わない（2026-07・#348）**: 以前は「egress を単一ホストへ固定する短命 wasm sandbox」
  として実装していたが、GET 1 回のために exec ごと Pyodide 初期化（~6s）を払う構造で、隔離が守っていたのは
  **宛先の限定だけ**だった（実行するコードは我々が書いた固定の urllib 呼び出しで、untrusted コードではない）。
  現在は `crates/agent-core/src/tools/web_fetch.rs` がホスト側の reqwest で取得し、**封じ込めはポリシ層で等価に維持**する:
  ① アプリ層の URL 検証（http/https のみ・userinfo 不可・IP リテラル/単一ラベル/内部ドメイン拒否）、
  ② **解決後 IP の再検証**（全解決先が公開 IP であること・`sandbox_client::net_guard`）、
  ③ **検証済みアドレスへの接続固定**（`resolve_to_addrs`。接続時に再解決させない＝DNS リバインディング遮断）、
  ④ リダイレクト非追従（PIT-36）、⑤ シークレット非添付・環境のプロキシ非経由、⑥ 本文 256KiB 上限・テキストのみ。
  IP 分類は **net_guard が単一の正**で、egress プロキシ（gVisor/FC ティア）とミニアプリ HTTP（app-platform）も同じ表を使う。
  ミニアプリの関数の外部 HTTP も、②〜⑤（接続固定・リダイレクト非追従・環境のプロキシ非経由）と本文の上限（1 MiB）を
  同じく守る（BUG-196・[PIT-48](./design-caveats.md)）。外へ出るのに中継が要る環境（オンプレ）では、web_fetch・
  ワークフローの外部への送信・ミニアプリの関数の外部 HTTP・回答の画像の代理取得（PIT-77）を、運用者が設定で明示した
  中継（`egress.proxy_url`）にだけ通す。中継には③で確かめた IP アドレスへの CONNECT を頼み（名前を渡さない）、TLS はトンネルの中で URL の名前で結ぶ
  （`sandbox_client::egress_proxy`・GAP-72）。社内の送り先（管理者が内部の送り先として許したホスト）は中継を通さない。
  **前提条件（#346 で充足済み）**: code_interpreter が宣伝する numpy/pandas は、native rootfs へビルド時に同梱する
  （`deploy/sandbox-assets/rootfs-requirements.txt`・digest pin × wheel ハッシュ全固定 `--require-hashes` の二層で再現）。
  同梱物はティアで異なる（native のみ openpyxl・#384）ため、**ツール description はティアから導出**して
  宣伝と実体を一致させる（`agent-core/src/tools/code_interpreter.rs` の `describe`・PIT-51）。
  runsc・rootfs は orchestrator イメージへ焼き込み（`deploy/docker/sandbox-orchestrator.Dockerfile`・実行時 DL 無し＝PIT-33）。
  gVisor のメモリ上限は OCI spec の `linux.resources.memory.limit`（sentry が解釈するゲスト側上限。
  現行 runsc に旧 `--total-memory` フラグは無い）＋orchestrator 側メモリ watchdog
  （`runsc events --stats` 周期監視・超過 kill）の二重防御で、cgroups の使えない rootless 環境でもソフト強制が効く
  （ハード強制は cgroups が使える環境の cgroup 上限・PIT-24）。
- **web_fetch は生 HTML をモデルへ渡さない（2026-08・#405）**: 取得したバイト列は 4 段で本文へ落とす
  （`crates/agent-core/src/tools/web_fetch/`）。① `decode` — Content-Type / `<meta charset>` / BOM、
  最後に chardetng で文字コードを決める（Shift_JIS・EUC-JP の国内サイトが `from_utf8_lossy` で全滅するため。
  BOM・UTF-8・推定はファイルの読み取りと共有する `crates/textenc` にある・GAP-45）
  ② `extract` — ノイズ除去（script/style/nav/隠し要素）→ Readability 相当の本文特定（`dom_smoothie`）→
  構造保持 Markdown 化（`htmd`）。**掃除した DOM をそのまま本文特定へ渡す**（`dom_query` を共有＝二重パースしない）
  ③ `doc` — PDF/Office は ingestion-worker（Docling）へ回す。**URL ではなくバイト列**を渡す（PIT-55）。
  文書かどうかは Content-Type だけで決めない（官公庁の配信は PDF を `application/octet-stream` で返す）。
  宣言 → URL の拡張子 → 取得後の magic bytes の順に判定し、**上限で切れたバイト列はパーサへ渡さない**
  （末尾の索引が欠けた PDF/OOXML は必ず解析に失敗するため、「大きすぎる」と返す）。Docling は同期で
  キャンセルできないので、クライアント側の 90 秒期限は worker 側の**同時解析数の上限**（超過は即 503）と
  対で運用する（諦めた解析がスレッドプールを食い潰さないようにする）
  ④ `render` / `envelope` — 自己要約ヘッダ（タイトル/節一覧/出典/日付）＋ `query` による節の絞り込み ／
  `offset` の続き読み ＋ untrusted 封筒。上限は**バイトではなく文字**（既定 12,000 字）で数える
  （日本語が英語の 1/3 しか読めない歪みを消す）。**ページ由来の値は 1 つ残らず封筒の内側**に置き
  （タイトル・著者・節一覧を含む）、封筒タグは中和し、ヘッダも予算の内に収める（PIT-56）。
  DOM 構築は CPU バウンドなので `spawn_blocking` へ逃がす（敵対的な巨大 DOM で全 run を止めない・PIT-23）。
  削減率・抽出器・文字コードは `web_fetch` ターゲットの構造化ログで観測する
  （抽出が壊れても静かにトークンだけ焼けるため・PIT-54）。パーサは RAG 配線と**同一インスタンスを共有**し、
  RAG 無効時は `None`＝バイナリ文書を従来どおり拒否する（宣伝と実体を description で一致させる・PIT-51）。
- ⚠️ 落とし穴: gVisor/FC 制御層は [PIT-22〜25](./design-caveats.md)、wasm ティア固有は [PIT-32〜33](./design-caveats.md)
  （フォーク保守・wasm 脱出時の blast radius・wasm コマンドパッケージのサプライチェーン）。
  web_fetch のコンテキスト効率・文書パーサへの委譲・封筒の境界は
  [PIT-54・PIT-55・PIT-56](./design-caveats.md)。

### 4.7 generative UI / ミニアプリ / skill

> 📝 **2026-07-07 改訂（#97・[miniapp-platform.md §6](./miniapp-platform.md)）**: Phase 10 Stage A
> （workflow-engine・script-runtime・secrets・artifact共通基盤）が前倒しで実装済みのため、本節は
> **workflow-engine が既にある前提**で書く。また**旧 prompt template は skill に統合**する（呼称・定義をFR-7/FR-14へ一本化）。
> ミニアプリの完全な定義（画面＋**テーブル**＋ワークフロー＋skill＋script）のうち**テーブル（構造化データ）だけが
> Phase 9 待ち**。詳細・出典は [miniapp-platform.md §6](./miniapp-platform.md)。
>
> 📝 **2026-10 改訂（エピック #604）**: 生成 UI を回答の本文の図ブロック（`` ```ui ``・Yui）に一本化した。
> 旧方式（`emit_ui` ツール → 検証済み JSON スペック（`UiSpecDoc`）→ 信頼コンポーネントカタログ・`generative_ui`
> ブロック・`ui_spec` アーティファクト）は #763 で撤去し、既存のデータは migration 0073 で消した。
> 図ブロックの操作を持つ種類（app・ask・plan）は押せる（旧版の「表示専用」を改めた）。

- **生成UI**: LLM が回答の本文に図ブロック（`` ```ui ``）を書き、フロントの `@imanect/yui` が描く（任意コード実行なし）。
  表・コード・リンク・本文は Markdown に任せる（比較表・チェックリストのように Yui に種類があるものは図ブロックで書く）。
  図を出す専用ツールは持たない。
- **図ブロック（`` ```ui ``・#530）**: 回答の Markdown の中に、図（棒・折れ線・数値カード・流れ図・構成図など）を
  行単位の宣言で書かせ、フロントの `@imanect/yui` が描く（モデルへの書き方の指示は `chat.yui` で切り替え・既定オン。
  フロントは設定に関わらず `` ```ui `` フェンスを図として描き、描けなければコードブロックに戻す）。
  モデルへの説明は shiki で手書きしない: system には使い方の決まりと**種類の早見**だけを置き、種類ごとの書き方は
  読み取り専用の `ui_reference` で書く前に読ませる（どちらも `@imanect/yui/guide` から生成した
  `crates/chat/src/worker/yui_reference.json`。`cd web && pnpm gen:yui`・依存と版がずれたらテストと CI が落とす）。
  `ui_reference` は説明を返すだけで、図を出すツールではない。表示だけの種類は
  URL・HTML を持たず、描くのは文字と数値だけ＝扱いは Markdown の表と同じ信頼水準なので、別のスペックは持たず
  本文と一緒に保存・再送する。
  ノート本文の `` ```ui `` コードブロックも同じ部品で図として描く（#597）。保存は language=`ui` の通常の
  コードブロックのままで、図にするのは表示（TipTap の NodeView）だけ。Yjs・md 往復・サーバ側の扱いは変えない。
- **操作を持つ図（app・ask・plan・#604）**: 入力部品とボタン（`-> workflow 名前`・`-> chat`）、
  質問、計画の承認を、同じ `` ```ui `` で書く（2026-10 の human 決定・エピック #604）。本文は文字のまま保存し、
  **信頼の境界はサーバー側の次の経路**に置く（画面の図・画面の検証は信用しない）。
  - **束縛**: 回答が確定したとき、サーバーが本文の操作を持つブロック（トップレベル・エラーの無いもの）を読み
    （`crates/yui`・TS 版と共有の課題集で一致を確かめる Rust 版のパーサ）、`-> workflow 名前` を**回答した主体**の
    権限で解決して版を固定し、本文と同じトランザクションで保存する。ボタンの id は
    `{ブロックのソースの SHA-256 の先頭 16 桁}:{a1}`。画面から送れるのは id・値・冪等キーだけで、束縛は送れない。
    モデルが名前を推測しないよう、読み取り専用の `search_workflows` で**発話ユーザーに見える**ワークフロー
    （一覧 API と同じ所有 ∪ 共有の経路・名前で SQL 絞り込み）の名前と入力項目を引ける（解決できない名前の
    ボタンは押せないので、検索は誘導であって権限ではない）。
  - **束縛の追加（実行先を選ぶ・shiki-test#110・2026-12 の human 決定）**: 回答の確定時に解決できなかった
    ワークフローのボタンには、会話の**編集者**が画面から実行先を選んで結び付けられる
    （`POST /threads/{thread_id}/messages/{message_id}/ui-bindings`）。上の「束縛は送れない」の唯一の例外で、
    送れるのはボタンの id とワークフローの id だけ。サーバーは保存済みの本文からボタンを読み直し（ワークフローの
    ボタンだけ）、ワークフローは**選んだ人**の viewer 権限で読んで現行の版に固定する（読めないものは存在を区別せず
    404）。書くのは**まだ束縛の無い**ボタンだけで、回答の確定時の束縛や先に選ばれた束縛は変えない。同じ図で同じ
    実行先名を書いたボタンはまとめて同じワークフローに結び付け、同名のボタンが別のワークフローに結び付いていれば
    断る（同じメッセージへの結び付けはメッセージの行のロックで直列にする）。「アプリとして保存」でも、同じ名前が
    別々のワークフローを指していれば黙ってどちらかに寄せずに断る。監査は `thread.ui_action`。押したときの起動は
    従来どおり押した人の権限で確かめる。
  - **押せる人**: 会話の**編集者**だけ。実行は押した人の権限（ワークフローは本人 ReBAC ∩ declared_scopes）。
  - **値**: 押されるたびに保存済みの本文からブロックを読み直し、部品の定義で検証する。ワークフローは run を作る前に
    `input_schema` でも検証する（対話起動の全経路）。
  - **回数**: 会話に送るボタンは 1 回だけ、ワークフローは送信ごとの冪等キーで 1 回だけ起動する。
  - **結果**: 起動と結果（run の終端）を会話に記録し、画面とモデル（次の回答の履歴）に渡す。
    ワークフローが画面に返した結果（`workflow.reply` の節・GAP-09・D-28）と失敗の理由は**押した本人の画面にだけ**
    付け、共有した会話の他の閲覧者・編集者には状態だけを見せる。モデルの履歴には状態の語（順番待ち・待機中・
    承認待ち・成功・失敗）だけを渡し、結果の本文は渡さない（次に話しかけた別の編集者の回答に、押した人の結果が
    混ざらないように・PIT-56）。結果の中の操作を持つ図・表（` ```ui `・` ```yui `・` ```data_grid `）はサーバーが
    表示専用（` ```text `）に書き換え、結果からの再起動は認めない（[engine.md §11.6](./workflow/engine.md)）。
  確認・計画の段階（skill の `plan_first`）も本文の ask・plan で進む。質問の段階ではツールを渡さず、回答の
  ask・plan への応答で段階を進める（`crates/chat/src/worker/gate.rs`・#755）。
- **ミニアプリ** = 画面（Yui の `` ```ui `` を含む Markdown）＋ skill ＋ ワークフロー（＋Phase 9合流後はテーブル）、の
  バージョン付きアーティファクト。画面のボタンの実行先は、そのアプリに固定したワークフローの中からだけ選べる
  （`crates/gui/src/miniapp.rs`）。アンビエント権限なし。ReBACで共有。
  完全な定義・出典は [miniapp-platform.md §6](./miniapp-platform.md)。
- **skill**（旧 prompt template を統合）= **SKILL.md 相当の指示文**（frontmatter: name/description ＋ 用途・
  振る舞いを書く本文。Claude Code の skill と同型）＋知識スコープ（RAG範囲限定）＋許可ツール＋モデル既定＋few-shot
  （旧 prompt template の構成要素）＋（任意）script＋宣言ツール/スコープ＋（任意）参照資料。
  **script は shiki script（`.shiki`。script-runtime で実行する ms 級グルーコード）と shell script（`.sh`。
  agent.invoke のサンドボックス内で実行する重量級の自動化。Claude Code の `scripts/` と同じ位置づけ）の
  どちらも、また両方を同時に含められる**。
  知識スコープで絞っても最終可読性は個人ReBACで再チェック。呼び出し面は①チャット開始時の初期コンテキスト適用
  ②エージェントへのツールマウント（agent.invoke）③ワークフローの skill ノード、の3つ。
- すべて「共有可能アーティファクト＋ReBAC＋監査」の共通枠に収まる。
- 図の種類（棒・折れ線・円・散布図・流れ図・構成図・地図など）の正本は Yui の仕様（`@imanect/yui`）。
  地図（`map`）は Yui が地点の位置関係と道順を描き、背景の地図はホストが `renderMap` で重ねる。背景の地図タイルは
  shiki-server が配る PMTiles（OSM 由来・OpenMapTiles 形式）から読み、ブラウザは shiki 以外へ接続しない
  （スタイルは glyphs・sprite を持たず、文字は端末のフォントで描く）。このため NFR-2 の「外部接続必須機能」には当たらない。
  地図データが配備されていない環境では背景なしの図にする。外部の配信元のタイルを使う設定にした場合だけ
  「外部接続必須機能」として扱う（現在はその設定を持たず、web もスタイル中の自オリジン以外のソースを読まない）。
  配信は `GET /map/config`・`/map/style.json`・`/map/basemap.pmtiles`（範囲指定）で、置き場所は `SHIKI__MAP__DATA_DIR`
  （compose では `SHIKI_MAP_DATA_HOST_DIR` にホスト側のディレクトリを書くとマウントして有効になる。既定は無し）、
  作り方は `scripts/basemap/build-basemap.sh`。データの古さと範囲外の扱いは PIT-93。
- ワークフロー・ミニアプリの編集面（dnd / AI 編集 / shiki script）は [miniapp-platform.md](./miniapp-platform.md) が正本。

### 4.8 資料作成・Office 統合（Collabora＝docx/xlsx 系・スライドは §4.8.3 の自前実装）

- **役割分担（2026-07 確定）**: 製品の第一級ドキュメントは **ノート（md・§4.8.1）／スライド（§4.8.3）／
  CSV（§4.8.2）** の 3 種で、いずれも shiki 自身の編集エンジン上にあり **AI が人間と同じ共同編集参加者**。
  Collabora は **Office 互換ファイル（docx/xlsx・アップロード済み pptx）のブラウザ内編集・共同編集**を担う
  互換レイヤであり、スライドの新規作成経路には使わない。
- **生成（旧 v1）**: `DocumentGenerator` トレイト。xlsx=`rust_xlsxwriter`、docx/pptx=ingestion-worker(Python)。
  ひな型プレースホルダ穴埋め併設。サンドボックスのエージェントが「スペック→生成→ストレージ保存」。
- **ブラウザ内編集・共同編集**: **Collabora Online** を採用し
  `OfficeSuite` トレイト（`crates/office`）でラップ（OnlyOffice への差し替え退路）。
  Office 系の共同編集は Collabora 内蔵機能に完全委任（自作しない）。
  - **WOPI ホスト = StorageService の一クライアント**として `crates/office` に実装。
    CheckFileInfo/GetFile/PutFile は StorageService 経由（チョークポイント維持）。
    WOPI access_token は（実行主体×ファイル×短寿命）で発行し**毎呼び出しで ReBAC 再チェック**
    （共有解除後もトークンが生き残る事故を防ぐ。PIT-11 の HIGHER_CONSISTENCY と同じ扱い）。
    トークンのクレームに tenant_id/org を焼き込み、他テナントのファイルに流用できない。
    PutFile → `update_file_content_internal` → 新バージョン → 既存の書込イベント → RAG 再索引が無改造で動く。
  - **デプロイ（ライセンス方針込み・2026-07 確定）**: Collabora はステートレスコンテナ。
    **配布物は MPLv2 ソースからの自前ビルド**（公式 CODE バイナリは Collabora が本番利用を想定しておらず、
    無償で本番に使う条件として「MPLv2 ソースから自前でビルド・自前のブランドで出す・自前でサポートする」ことを
    求めている。自前ビルドは **Shiki Office** としてブランドし、Collabora の名称・ロゴ・EULA を外す（#549。
    エンジンの内部名 "Collabora Office" は About の「powered by」等に残る。詳細は `deploy/docker/collabora/README.md`）。
    `deploy/docker/collabora/` にタグ pin＋sha256 manifest のビルドパイプライン・fork-policy 準拠・PIT-43）。
    ビルドは重いため別 CI ワークフローでレジストリへ push し、**開発/CI は暫定で upstream CODE イメージ pin 可**
    （配布物は必ず自前ビルド）。SaaS はテナント共有プール、オンプレ/エアギャップは同一イメージ同梱
    （実行時ダウンロードなし・PIT-33 と同型）。compose は `profiles: ["office"]` のオプトイン。
  - **ブラウザ ↔ Collabora は shiki-server の中継を通す（PIT-68・2026-10）**: 26.04 の `executescript`
    （kit 内で完全な UNO API の JS を走らせる命令）は閲覧専用セッションからも通るため、ブラウザの経路を
    `office::relay`（`office.relay_port`・既定 9980）へ一本化し、編集セッションのフレームから
    `executescript`/`proxyreturn` を落とす。HTTP は編集画面が使う経路だけの許可リスト。Collabora 自体は
    ブラウザへ公開せず、`server_name` は中継の公開ホストを指す。AI 参加者は内部網から直接つなぐ。
  - **AI の読み書き（3段・issue #352 でライブ参加を実装済み）**:
    ① read = Docling パース（構造保持）を正、convert-to は補助
    ② edit（ライブ・`office.live_edit`）= **AI が CoolWSD セッションの headless 参加者**
    （`crates/office` の `live::LiveEditor`・独立 view・参加者リストに「Shiki AI」表示）として接続し、
    **自 view の選択**でアンカー指定編集（`replace_text`=ExecuteSearch→選択照合→paste /
    `append_html` / `set_cells`=GoToCell→表 paste→貼った矩形の列幅自動調整）。
    ユーザーの選択に依存しない（TOCTOU なし）。`set_cells` は値を数値のまま入れて**表示だけ**を整える
    （桁区切りは `sdval`/`sdnum`・見出し行は `<th>`・列幅は `.uno:SetOptimalColumnWidthDirect`。
    幅調整の失敗は不発扱いにしない・#385/PIT-52）。
    編集は CoolWSD の協調プロトコルで全 view へ即時反映され、保存は CoolWSD 自身の WOPI PutFile →
    既存チョークポイント（版・監査・outbox→RAG 再索引）。文書が開かれていなくても実行できる
    （AI 単独セッションが立ち、新バージョンとして保存）。WOPI トークンは `ai_actor` クレーム付きで発行し、
    認可は常に実行を依頼した実ユーザーの editor@file（毎呼び出し HigherConsistency・PIT-11）。
    ③ edit（ファイルレベル・`office.edit`）= ingestion-worker の編集系 `edit.py`
    （python-docx/openpyxl/python-pptx）による構造編集・バッチ編集。非ロック時=新バージョン／
    WOPI ロック中=**提案バージョン**（`node_version.is_proposal`・current を進めない・RAG 索引除外・
    バージョン履歴 UI から editor が「採用」して通常の新バージョン化。PIT-44）。
    ④ read / edit（レイアウト水準・`office.read` / `office.excel_edit` / `office.word_edit`・#725・2026-10）=
    **Shiki Office Engine**。AI は②と同じ headless 参加者として接続し、Collabora 26.04 の `executescript`
    で **kit 内の固定 JS インタプリタ**（`crates/office/engine/*.js`・リポジトリ管理）を走らせる。LLM が書くのは
    検証済みの JSON 引数だけで、LLM のコードは kit に入れない（PIT-68）。Excel は値・数式・数値書式・罫線・
    結合・列幅・条件付き書式・グラフ・印刷設定、Word は ID 付きのブロック一覧・書式つき HTML の差し込みと
    置換・スタイル・ページ設定・ヘッダー/フッター・目次・表の直接編集・変更履歴まで扱う。一括は UndoManager の
    1 文脈にまとめ、**途中で失敗したら丸ごと取り消す**（人は 1 回の「元に戻す」で取り消せる）。結果に最新の
    読み取りを返し、読む→書く→確かめるが 1 本で閉じる。権限は毎呼び出し OpenFGA（読み取り=viewer・
    編集=editor）、編集系は承認ゲート対象。docx/odt・xlsx/ods を開いたドキュメントアシスタントは④を使い、
    pptx などは②③のまま。
    **グラフ（#731）**: Word のグラフは内部データを持つ埋め込みの chart（`insert_chart`）として入れ、docx では
    画像ではなく Word のグラフになる（種類・題・凡例・配色の決め方は Excel の `add_chart` と共有）。
    チャットの図（Yui の棒・折れ線・円）は「Excel / Word に挿入」で同じエンジンへ渡す（`POST /office/charts`）。
    Office の画面のチャット欄では開いている文書へ、通常のチャット・ノートではドライブから選んだ文書へ入れる。
    Excel は新しいシートに表を書いてその右にグラフを置き、Word は末尾に入れる。
    人の操作なので承認ゲートは通らないが、editor の確認・丸ごと取り消し・1 回の「元に戻す」は AI と同じ。
    **ネイティブ 3 種（ノート/スライド/CSV）と Collabora の別なく、AI は共同編集参加者**。
  - **新規作成も Collabora へ一本化（#381・2026-07 確定）**: Word/Excel の**新規作成**は
    「**空テンプレ（`crates/office/templates/blank.docx` / `blank.xlsx`）を StorageService へ実体化
    → 同じ HTML paste で本文を流し込む**」の 2 段（`office::OfficeCreator`）。md 下書き画面は廃止した。
    理由は 2 つ: ①同じ「Word 文書」なのに新規作成だけ md エディタになり編集体験が割れる
    ②md→docx の自前サブセット（`append_markdown`）は太字/リンク/ネスト箇条書き/引用が落ち、
    **対応記法を足し続けるいたちごっこ**になる。本物のエンジン（LibreOffice の HTML インポート）に
    docx 化させる方が忠実度が高い。AI 側は `save_document` / `save_sheet`（いずれも**承認ゲート対象**＝
    AI が黙ってドライブへファイルを作らない）で、Collabora 未配備の構成では**ツール自体を提示しない**。
    `append_markdown` は `office.edit`（非ライブのファイル単位編集）が使うため残るが、新規作成経路からは外れた。
  - **編集結果の可視化（#381）**: 作成/編集ツールは `ToolOutcome.document_refs`（`{id, name, kind, version}`）を
    返し、`AgentEvent::DocumentRef` → `StreamEventKind::DocumentRef` → `ContentBlock::DocumentRef` を通って
    チャットに成果物カードとして残る（`note_ref` と同型）。遷移先を決める `kind` の判定は**サーバ側 1 箇所**
    （`chat::document_ref::kind_for`）。履歴にも `[編集済み文書: name（node_id: id）]` として載せ、
    「さっき編集した Excel をもう一度直して」が node_id 解決できるようにする。
  - **AI の編集の取り消し（#1049）**: 既存ファイルを編集したカード（新規作成・提案版・移動・版未確定を除く）に
    「元に戻す／やり直す」を出す。`StorageService::revert_edit`（`POST /files/{id}/versions/{v}/revert`・editor）が
    取り消す編集の版の集合（`v` ＋ `also_versions`）のうち最も古い版の**直前の内容版を新しい版として**復元する
    （履歴は巻き戻さない＝取り消しの取り消しもできる・既に戻っていれば版を積まない）。直前の版より後に、その集合に
    無い**内容版**（`node_version`）があれば `force` が無い限り 409 で止め、UI は確認ダイアログを出す（後から入った
    他人の編集を黙って消さない・名前変更や移動のような内容の変わらない版上げでは止めない）。Office エディタで
    開かれている間（有効な WOPI ロック）は戻さない（409 `locked`・次の自動保存で書き戻されるため）。操作は
    **ファイル単位**で、同じ回答で同じファイルを複数回編集したら最後のカードでまとめて戻す。複数ファイルは
    「まとめて元に戻す」でファイルごとに戻し、ファイルをまたいだ原子性は持たない。
  - **AI 同時編集の一貫性モデル（#352）**: 同一ファイルへ複数のサブエージェント／複数チャットから
    並行 AI 編集が走るケースは面ごとに担保する。ノート/スライド=`LiveDoc` の原子適用＋Yjs CRDT 収束
    ＋アンカー不一致の skipped 報告／CSV=`base_rev` 楽観ロック（RevConflict→再読込リトライ）／
    Collabora=**ファイル単位の advisory lock で AI↔AI を直列化**（取得待ち超過は busy 観測・
    人間↔AI は view 別選択の共同編集に委ねて制限しない）。
  - **スプレッドシート×GAS 相当**: シートのカスタム関数/マクロは shiki script（[miniapp-platform §3](./miniapp-platform.md)）。
    （Phase 11 完遂スコープ外・将来イシュー）

### 4.8.1 マークダウン共同編集（Yjs）

- **CRDT は Yjs エコシステム（Rust 側 y-crdt/yrs）に乗る**（OT/CRDT 自作は論外＝「枯れた基盤に乗る」側）。
  WebSocket 同期サーバは axum 内（yrs）。update log＋snapshot は Postgres/StorageService へ（新規ステートフル依存ゼロ）。
- エディタは **TipTap(ProseMirror)＋y-prosemirror** の WYSIWYG（Obsidian/Notion/Loop 風）。
- **「内部は md」の正確な定義**: 真実は **Yjs ドキュメント（リッチ構造）**、Markdown は**正規化シリアライズ形式**。
  保存時に md へシリアライズして StorageService に書く（→書込イベント→RAG 再索引）。
  md ファイルを正にすると並行編集のマージ単位がテキスト行になり表・埋め込みで壊れるため採らない。
- **AI 編集は共同編集参加者**: エージェントの `document.edit` ツールは Yjs トランザクションを発行する専用クライアント
  として同一セッションに参加（awareness に「AI」表示・**既定=直接適用**（AI 名義・undo 可）/サジェストは切替）。
  ファイル直接上書きで人間の編集と衝突する経路を作らない。権限は人間と同じ editor relation チェック。
  - **編集は変わる所だけ（#886）**: 節や文書を丸ごと書き直すと、人がその節で並行して書いた内容・カーソル位置・
    提案の印を巻き込む。`document.edit` は本文の語句で場所を決める操作（`replace_text`＝1 ブロック内の差分だけを
    差し替え・`replace_block`・`insert_after`）と、節単位の操作（`replace_section`・`insert_after_heading`・
    `delete_section`・`move_section`）を持ち、全文置換（`replace_all`）は最終手段。語句も見出しも文書（または指定した節）で
    一意でなければ適用しない（同名の見出しは `親 > 子` で引く）。操作列は**全部適用するか何も適用しないか**で、
    適用できないときは理由付きで失敗として返す（AI に成功と言わせない・送り直しで二重にならない）。
  - **提案は消す側も印に留める**: サジェストでは入れるテキストに `aiSuggestion`、消すテキストに `aiDeletion` の印を
    付け、元の本文を消さない（承認で消える・棄却で印が外れて元に戻る）。文字を持たないブロック（区切り線・埋め込み）は
    要素の属性に同じ印を付ける。印は md に落とさず、未決のあいだの md（保存・RAG・`document.read`）は承認した形で書く
    （旧文と新文を並べない）。
  図の本文への追記は **`document.embed`**（本文の末尾へ `` ```ui `` の Markdown を非破壊 append・確認不要）で行う（通常チャットは
  確認要ツールを承認者無しで拒否するため `document.edit`（要確認）とは別ツールにする・#282）。
- **メタデータは frontmatter 型軽量属性**（タイトル・アイコン・タグ・任意 key-value・アクティブ会話 active_thread_id）。
  シリアライズ時に YAML frontmatter へ往復可能に落とす。型付きプロパティ DB（Notion 型）はやらない（将来トラック）。
- **埋め込み境界（stored XSS 遮断）**: ノートに埋め込めるのは ①ミニアプリ/artifact の**別オリジン iframe**
  （B1 と同じ分離）②ドライブファイル参照（**閲覧者本人の ReBAC で解決**）の 2 種のみ。**生 HTML/JSX はレンダリングしない**
  （コードブロック表示のみ）。既存の信頼境界以外を作らない。
  `` ```ui `` の図ブロックは埋め込みではなくコードブロックの表示の一種（文字と数値だけを描く・Markdown の表と同じ
  信頼水準）で、この 2 種には加えない。旧 ①genui スペックの埋め込みは #604 で撤去した。既存のノートに残るものは
  「旧形式の図」と表示するだけで描かない（Yjs の中にあるため migration では書き換えられない）。
- **ノート×チャット UI**: ノートページが分割ビューを一元ホストし、チャットスレッド UI をサイドパネルとして再利用。
  ノート:会話は **1:N**（実態は M:N）— 会話に由来ノート `thread.origin_note_id` を持ち、アシスタントパネルで
  会話を切替・「新しい会話」でリセット（旧会話は履歴に残る）、サイドバー履歴は「ノート由来」表示＋ノートへ辿れる。
  ノート共有とスレッド共有は**別 ReBAC**（暗黙共有しない・権限なしは fail-closed 表示）。#282。
- **チャット→ドキュメントは下書き確定型**（#282）: `save_note` は保存せず**下書き**（note_draft）を返し、下書きノート
  画面（クライアント内・複数下書きは名前キーでタブ並存）で AI と詰めてから「ドライブに保存」で実体化する
  （保存先ピッカー。初期値は AI が `parent_id` で指定したフォルダ → 由来ノートと同じフォルダ → ルートの順・#942）。
  確定と同時にその会話を由来ノートへ紐付ける。既存ノートの編集はライブ
  （`document.edit`）で、下書き→確定の状態機械は**新規作成パスのみ**（二重の状態を作らない）。
- **Yjs ドキュメント種は閉集合 `DocKind`**（`crates/collab`・拡張子で判定: `.md`=Note / `.slide`=Slide）。
  `collab_doc`/`collab_update` の永続化・authz・snapshot 圧縮は種別非依存で共有し、
  シリアライズ（saver）と AI 編集演算だけを kind ごとに差し替える。新 doc 種はここに追加する。
- 共同編集は **ネイティブ系（md/スライド）=Yjs / Office 系=Collabora 内蔵** の2系統
  （二重実装ではなく「Office の共同編集を自作しない」判断）。CSV はパッチ＋rev 楽観ロック（§4.8.2）。

### 4.8.2 CSV エディタ・クエリサービス（tabular）

- **ファイルが真実**: CSV は StorageService 上のファイル。authz は**ファイル単位 ReBAC**（読めるなら全行読める）。
  Phase 9 の data_table（JSONB 行・行 authz）には乗せない — 行レベル権限が要るデータは data_table、
  ファイルとして持ち込む/持ち出す表データは CSV、と役割を分ける。
- **`crates/tabular` = CSV クエリ/パッチの単一チョークポイント**。UI・エージェントツール・ワークフローステップの
  すべてが同一経路を通る（AuthContext 必須）。
  - **クエリ**: SQL は**読み取り専用**（DDL/DML・`ATTACH`・`PRAGMA`・`LOAD`・extension 導入をすべて拒否）。
    実行は **DuckDB を非特権別プロセスに隔離**
    （sandbox-wasm/script-runtime と同じパターン・敵対的 CSV を api に食わせない）。**外部アクセス無効化**
    （`enable_external_access=false`・httpfs 等 extension 無効・PIT-39）。メモリ/時間/結果サイズのクォータ強制。
    結果はページ配信（グリッドの無限スクロールと共用）。
  - **編集**: セル/行/列の**パッチ操作＋rev 楽観ロック**→新バージョン保存（既存バージョニング・書込イベント・
    RAG 再索引に乗る）。CSV の CRDT 共同編集はやらない（巨大ファイルで update log が破綻するため）。
  - **文字コード**: 読むときに BOM（UTF-8・UTF-16）→ UTF-8 → 日本の文字コード（Shift_JIS・EUC-JP）の推定の順で
    決めて UTF-8 にし、ランナーへは UTF-8 だけを渡す（日本語の Windows の Excel が保存する CSV の既定は Shift_JIS）。
    推定の確からしさが低い・文章でない CSV は断る（文章でないとするのは NUL を含むもの。BOM で始まる UTF-16 だけは、
    改行・タブ・改ページ以外の制御文字も見る〔文章でないファイルも UTF-16 として誤りなく読めてしまうため〕。MS-DOS の頃の
    帳票の末尾の EOF の印〔0x1A〕やログの色の指定〔ESC〕を含む Shift_JIS・EUC-JP の文章は読む）。編集は元の文字コードと BOM のまま書き戻し、元の文字コードに無い
    文字は書かずに拒否する（`&#…;` に置き換えて黙って中身を変えない）。ただし Shift_JIS・EUC-JP へは、Windows
    （CP932）が見た目の同じ全角の文字で持つ記号（Mac の入力の 〜・—・‖・¢・£・¬）を、その全角の文字
    （～・―・∥・￠・￡・￢）にして書く（読むと 0x8160 は ～ に見えるので、同じ文字なのに書けないと言わない）。判定は `crates/textenc` の単一定義で、
    ワークフローの「ファイルを読む」・データの取り込み・web_fetch・社内文書の検索の取り込み（GAP-46）・
    AI のワークスペースのファイルの読み書き（BUG-142）・ドライブのテキストの表示と編集（D-119）と共有する（GAP-45）。
    区切りと改行は、集計の読み込み（`read_csv_auto`）と同じ推定（隔離ランナーの `sniff_csv`・同じ引数）で決め、
    編集も同じ区切りと改行で書き戻す（Excel の「Unicode テキスト」は UTF-16LE・タブ区切り・CRLF。推定できなければ
    以前と同じカンマ区切り・BUG-144）。新しく保存する CSV（`csv.write`・CSV として保存する `storage.write`）は
    `encoding`（UTF-8〔BOM 付き〕・UTF-8・Shift_JIS）で書く。省略は BOM なしの UTF-8（保存済みの定義の挙動）で、
    エディタで新しく置くブロックは BOM 付き（日本語の Windows の Excel は BOM の無い UTF-8 を文字化けして開く・D-120）。
  - **Excel（.xlsx）**: 集計（クエリ・列・行の読み取り）だけ受ける（D-17）。api は先頭のバイト（zip）で形式を決める
    だけで中身を解釈せず、展開と読み取りは隔離ランナーの中で行う（calamine・deflate だけの zip）。表示している
    左端のシート（隠したシートは飛ばす）を `data` として読み、ほかのシートは SQL に名前を書くと（`FROM "集計"`）
    その名前の表として読む（SQL が読むシートだけを読む・GAP-84）。表の上の表題の行は飛ばし、値の多い最初の行を
    列の名前にする（列の案内は見出しにした行の番号とシートの一覧を返す・GAP-83）。数式は計算せず保存された値を読み、
    外部のブックへの参照と XML の外部の実体はたどらない。アップロードされた Excel は敵対的な入力として扱い、
    ファイルの大きさ・zip の中の数・実際に展開した大きさ（ヘッダの大きさは信じない）・読むシートを合わせた値の数・
    値の文字の合計・表の大きさ（値のある行の数 × 列の幅）・シートごとの列の幅に上限を置く（`tabular::input` の単一定義。
    実体はランナーと共有する `crates/tabular/protocol` にある・離れた 2 つの
    セルで宣言の範囲の表を確保しない・値は疎のまま持つ）。ランナーのプロセスにはアドレス空間の上限（RLIMIT_AS）も
    掛ける（DuckDB の memory_limit は Rust 側の確保に効かない・PIT-39）。
    古い形式（.xls）とパスワードを付けたファイルは読まない。編集（`csv.patch`）と新しい保存（`csv.write`）は
    CSV だけを扱い、Excel を渡すと分かる文で断る。シートと見出しの行を選ぶ欄は置かない（`NodePorts::csv_query` の
    形を変えるため。シートは SQL の名前で選ぶ）。
  - **集計の結果の値**: 結果の行は、以前からのテキストの形（`rows`）と、値の種類を保った形（ワークフローの `items`・
    数値・はい／いいえ・空はそのまま）の両方を返す（GAP-40）。日付・時刻・小数（DECIMAL）などは DuckDB の文字の形で
    返す。列の案内（schema）の型は、集計で読むときの型（CSV は DuckDB の推定・Excel はセルの種類から決めた型）。
    集計の結果は 10,000 行か、大きさ 8 MB（ワークフローの結果に入れる `rows` と `items` を JSON にした大きさ）を
    超える行の手前で打ち切り、`truncated` を立てる（ランナーが読みながら数える・ランナーの出力と api のメモリも
    この大きさで抑える・GAP-92）。
  - **公開面**: `csv.query` / `csv.patch` / `csv.write` をエージェントツールとワークフローステップの両方へ。
    実行主体のファイル ReBAC で判定（workflow の実行主体交差則と同じ）。**操作別に要求 relation を分ける**:
    query=viewer / patch=editor / write=保存先フォルダへの作成権限（読めるだけの viewer が書き換え・派生保存
    できてはならない）。ワークフローステップは at-least-once 再試行（PIT-31）に備え、
    **エンジンの冪等キーを tabular 側で消費して書込を重複排除**する。ノード型/スコープは
    workflow IR の閉カタログ・codegen 認可語彙（単一定義）に登録して公開する。
  - **複数 CSV クエリ（JOIN）**（#1037）: 主ファイルは `data`、追加ファイルは `tables` の各要素
    （HTTP `{name, file_id}`・ツール `{name, node_id}`・ワークフローノード `{name, file}`＝各面の既存の
    ファイル参照キーに合わせる）で指定名のテーブルとして**同じ隔離ランナー**にロードする（最大 8 個・名前は `^[a-z_][a-z0-9_]{0,62}$`・
    `data` と SQL の予約語は不可。名前の形は api 側とランナー側の両方で検証してから識別子に埋め込み、予約語は
    DuckDB 自身の語彙（`duckdb_keywords()`）を正としてランナー側で判定する＝予約語の一覧を手書きしない）。
    取得前に全ファイルの viewer をメタデータで確認し、入力の合計サイズに上限（`Quotas::max_query_input_bytes`）を掛ける。**対象の全ファイルで
    viewer を個別に要求**し、1 つでも欠ければ全体を拒否する（部分結果は返さない。読めないファイルは
    StorageService の存在秘匿で not found になる）。全テーブルをロードしてから外部アクセスを封鎖する順序は変えない。
    UI（SQL コンソール）・`csv.query` ツール・ワークフロー `csv.query` ノードのすべてで同じ経路を使う。
- **将来**: BI（チャート・ダッシュボード）は tabular の複数 CSV クエリを土台に別トラックで足す（#247）。

### 4.8.3 スライド（自前実装・Yjs＋GrapesJS＋pptx エクスポート）

FR-8。スライドは Collabora に委任せず**自前の第一級ドキュメント**として実装する（2026-07 確定）。
選定理由: ①オンプレ配布でライセンス契約・費用ゼロ（GrapesJS core=BSD-3・pptxgenjs=MIT。
商用の GrapesJS Studio SDK / tldraw / Polotno は不採用）②生成 AI のデザイン表現力を HTML に解放する
（OOXML 直生成の制約を受けない）③AI をノートと同じ共同編集エンジンに乗せる。

- **ファイル種**: `.slide`・MIME `application/vnd.shiki.slide+json`。真実は **Yjs ドキュメント**
  （`DocKind::Slide`・§4.8.1 の collab 基盤を共有）。保存時に正規化 JSON
  `{version, meta, slides[{id, html, notes, bg, hidden}]}` へシリアライズし StorageService へ
  （→書込イベント→RAG 再索引。RAG はスライド順の HTML 連結を既存 html パスでパース）。
  `hidden` は発表で飛ばすスライド（プレゼンでは送らず、pptx では非表示スライド。ページ番号は数える。
  全部が非表示なら、何も映さない代わりに全部を出す）。既定 false は書き出さず、true 以外の値は false として読む
  （既存ファイルの形は変わらず version も据え置き）。
  外部書込（fs_write 等）はノートと同じ**単方向インポート**規約。
- **Yjs 構造**: `Map "meta"`（title/theme_id/thread_id/任意 kv・**ノートと同一マップ名/型を共用** —
  メタデータパネル・アシスタントパネルのフロント実装を共通化するため）＋ `Array "slides"`
  （要素= `Map {id, html: Y.Text, notes: Y.Text, bg, hidden}`・`hidden` は true の時だけ置く）。スライドの増減・並べ替えは Y.Array で収束し、
  同一スライド内の並行編集は Y.Text の文字粒度マージ＋取り込み時 DOMParser 正規化で自己修復（PIT-41）。
- **エディタ = GrapesJS core を別オリジン砂箱で**: コンテンツモデルは**自由 HTML 許可**。
  そのため「生 HTML をアプリオリジンでレンダリングしない」不変条件を守る配置にする —
  エディタ全体（GrapesJS＋ブリッジ）を self-contained バンドル（`web/editor-sandbox/`）として
  app-gateway 第3リスナ（apps オリジン）の `/builtin/slide-editor` から配信し、web からは
  `sandbox="allow-scripts allow-same-origin"` の iframe で埋め込む。**opaque origin にはしない**
  （GrapesJS は自身のキャンバス iframe に同一オリジンで触る必要があり、opaque origin では動かない・実測）。
  隔離は「**アプリ本体と別オリジン**（同一オリジンポリシーでアプリの DOM/cookie に不可達）＋
  **通信の全遮断 CSP**（`default-src 'none'`・connect 不許可）」で担保する。組み込みバンドルは
  プラットフォーム同梱の信頼済みコードであり、**ユーザー供給の B1 バンドルは従来どおり opaque origin**
  （`bundle_csp`）— 信頼境界の緩和は同梱コードに限る。親（アプリオリジン）が Yjs doc と
  CollabProvider を保持し、MessagePort ブリッジ（スキーマ検証・砂箱発は敵対的入力として扱う=
  PIT-23 と同型）でやり取りする。運ぶのはスライド HTML の入出力（読込・変更・選択）、親→砂箱の
  編集コマンド（取り消し・挿入・書式・スタイル・図の値・グラフのデータ・レイアウト変更・テーマ・背景・確定要求）とデッキの枠の表示設定（ページ番号・
  フッター文言）、砂箱→親の書式状態通知、
  pptx エクスポートの依頼と結果に限る。砂箱発の値（HTML・色・書式状態）は親で型と値域を検証してから使い、
  HTML は下記 XSS 多層防御（書込時サニタイズ・描画直前 DOMPurify）を通る。砂箱に認証情報を渡さない。
  レイアウト変更（`web/src/lib/slides/relayout.ts`）は、表示中のスライドの本文から上見出し・見出し・リード・
  項目・図表・結論の帯・注記を読み取り、選んだひな形の同じ役の場所へ入れ直す。入れる場所の無い中身は末尾に
  本文として残し（黙って消さない）、1 回の「元に戻す」で戻せる。生 HTML を扱うので砂箱の中で組み立てる。
  グラフのデータ（`web/src/lib/slides/chart-data.ts`）は、棒グラフの列を「項目・値・強調」の行として親の
  表へ出し、編集した行を砂箱へ返して部品を組み直す。親が送るのは行の文字と真偽値だけで、砂箱が形と長さを
  検証し、文字は textContent で入れる。棒の長さは値の比で決め、1 回の「元に戻す」で戻せる。
- **画像（ドライブ参照・#1605）**: スライドの画像は `<img data-shiki-node="<ファイル id>">` で、中身（src）を
  保存しない。描く側（アプリオリジンの親・`web/src/lib/slides/drive-images.ts`）が**閲覧者本人のセッション**で
  `download-url`（ReBAC の read）から取得し、先頭のバイトで形式を確かめ、長辺 1920px に縮めた data URL にして
  閲覧の srcdoc・エディタの砂箱（`images` メッセージ）・pptx／PDF の書き出しへ渡す（描画面の CSP は
  `img-src data: blob:` のまま）。読めない人には代わりの印を出し、名前も中身も見せない。保存する HTML からは
  砂箱と親の両方で src を外す。挿入は「挿入 → 画像」でドライブから選ぶか、アップロード（スライドと同じフォルダに置く）。
  代替テキストは保存する HTML に入り画像を読めない人にも見えるので、ファイル名からは作らず、利用者が書いたものだけを入れる。
  画像を選ぶとツールバーに「差し替え」（参照だけを替え、大きさ・位置は保ち、代替テキストは外す）と代替テキストが出る。
  差し替えは選び始めた時点の画像に掛け、その画像が消えていれば何もしない。
  キャンバスへの画像ファイルの貼り付け・ドロップ（キャンバスの外へのドロップも）は、砂箱がファイルを読まずに親へ渡し
  （`image:file`）、親が先頭のバイトで形式を確かめてからアップロードと同じ経路でドライブへ上げて参照で入れる
  （ドロップは落とした位置の要素の後ろ・名前の無い画像には日時の名前を付ける）。
  ハンドルでの大きさの変更は、絵の縦横比のまま置ける場所（親の幅・レイアウトの残りの高さ・スライドの下端）に収めて
  保存する（画像は `object-fit: contain` で描くので、収まらない値や比の崩れた値は選択の枠と絵をずらす）。
  写真のレイアウト（「写真と説明」`layout-photo`・「全面写真」`layout-cover`）は画像の枠 `<div class="image-slot">` を持つ。
  空の枠は編集キャンバスにだけ「画像を入れる」と見せ（ダブルクリックでドライブの一覧・ツールバー・ドロップ）、閲覧・発表・
  書き出しには出さない。枠を選んで入れた画像は枠と置き換わり、枠を埋めるよう切り抜いて描く（`object-fit: cover`・
  pptx は `srcRect` で同じく切り抜く。大きさはレイアウトが決め、ハンドルは出さない）。レイアウトの変更では最初の画像を枠へ移す。
- **XSS 多層防御（4層・PIT-40）**: ①書込時サニタイズ（サーバ最終防壁・ammonia。AI 編集・保存・
  インポートの全経路。script/iframe/object/on*/javascript: と外部 URL を除去、画像は data: と
  ドライブ参照のみ）②描画直前 DOMPurify ③閲覧= srcdoc＋`sandbox=""`（scripts 全拒否）
  ④編集=上記の別オリジン砂箱（通信全遮断 CSP）。
- **AI 編集は共同編集参加者**（ノートと同一原則・排他なし）: `slide.edit` ツールが `SlideEditOp`
  （スライド追加/差替/削除・要素差替・ノート/背景/メタ設定）を Yjs トランザクションとして発行
  （editor relation・HigherConsistency・人間と同一経路）。`save_slide` は**下書き確定型**
  （note の `save_note` と同型: 下書きスライド画面→「ドライブに保存」で実体化）。
  チャット「パワポを作成して」→スライド下書き画面、「表を作成して」→ CSV 下書き画面に遷移する。
- **デザイン品質**: テーマカタログ（配色・フォント対・スケール）とレイアウトパターンを閉集合で持ち、
  ツール定義に「変換可能サブセットの語彙」として焼き込む。テーマの配色・書体の値は `web/src/lib/slides/themes.json` が
  単一定義で、描画 CSS（`web/src/lib/slides/design.ts`・閲覧/編集/pptx 計測/PDF の印刷文書の 4 面共通）とツール定義
  （`crates/chat/src/slide_templates.rs`）が同じファイルを読む。サーバの sanitize（PIT-40）が
  落とすのは安全上の記法（script・外部 URL 等）だけで、変換可能サブセット外の記法（CSS transform 等）は
  残り、pptx では要素単位の画像化になる。`slide.edit` が返すのは適用件数と、対象が見つからずスキップした
  操作だけで、変換可能性を検査して警告を返す lint は**未実装**（#1498）。
- **pptx エクスポート（必須要件）**: 砂箱内で DOM 計測（1280×720 固定・テーマのフォント対）→
  **pptxgenjs でテキスト/画像/図形/背景/表/チャートをネイティブシェイプへ 1:1 変換**
  （PowerPoint で完全に再編集可能）。キャンバス全面を覆う線形グラデーションの地は、スライド背景の
  ネイティブなグラデーションに写す。変換不能な要素（CSS transform・それ以外のグラデ・SVG 等）のみ
  **要素単位**で画像化（**スライド全体のラスタライズは禁止**・PIT-42）。変換レポート
  （ラスタライズ要素数）を保存ダイアログで可視化。
  フォントは同梱しない: 計測はブラウザのシステムフォントスタック（テーマの sans/serif）で行い、pptx には
  テーマの `pptxHeading`/`pptxBody`（PowerPoint で解決できる書体名）を書く。開く環境の書体で字幅が
  変わりうるため、行の折り返し位置の完全な一致は保証しない。生成 bytes は既存アップロード API で `.pptx` 保存
  → Collabora（§4.8）で再編集できる。
- **PDF（ブラウザの印刷）**: 全スライドを 1 枚 = 1 ページ（`@page` 1280×720）の印刷文書に組み、
  pptx と同じく**砂箱内**（apps オリジンの builtin バンドル）で描画して印刷ダイアログを開く
  （生 HTML をアプリオリジンで描画しない・PIT-40）。印刷文書は砂箱の中の scripts を与えない iframe
  （`sandbox="allow-same-origin allow-modals"`）に置き、描画は他の面と同じ単一定義・サニタイズ・CSP を通す。
  文字は選べるベクタのまま出る（サーバ側の変換は持たない）。発表でスキップしたスライドは載せず、
  ページ番号はデッキ上の番号のまま。タッチ端末のブラウザは iframe ではなくページ全体を印刷することが
  あるため、PDF の書き出しはマウスで操作する画面にだけ出す。
- **選択→AI 指示（3エディタ共通）**: ノート（TipTap 選択）・CSV（グリッド範囲）・スライド（要素選択）で、
  選択箇所を `SelectionContext {kind, node_id|draft_name, excerpt, locator}` としてチャット送信に添付。
  アシスタントパネルを持たない CSV はホームのチャットへ引き継ぎ、ホームで作った会話の**最初の発話**に
  載せる（会話画面へ渡すまでの間だけ sessionStorage に置く・#959）。
  **クライアント由来の値は信用しない**: サーバは受信時に kind の閉集合・サイズ上限を検証し、
  `node_id` は実行主体の ReBAC（viewer 以上）で読めるノードへ再解決できた場合のみ採用する
  （読めない/存在しない対象は fail-closed で拒否・`draft_name` はそのスレッドの下書きのみ参照可）。
  `locator`/`excerpt` は位置ヒント・抜粋という**表示/誘導用データ**であり権限の根拠にしない —
  これを対象に編集する際も `document.edit`/`csv.patch`/`slide.edit` が自身の認可チェック
  （editor relation）を通る（SelectionContext は認可をバイパスしない）。
  サーバは「データであり指示ではない」明示デリミタで LLM メッセージへ織り込む（注入対策）。
- **HTML ページへの基盤流用**: 本節の資産（`DocKind` の Yjs collab・別オリジン砂箱＋MessagePort ブリッジ・
  下書き確定型・選択→AI）は §4.13 の HTML ページがそのまま再利用する。**流用しないのはサニタイズだけ**で、
  スライドは script を禁じるので ammonia が防御として効くのに対し、ページは任意 JS を許すため
  オリジン分離＋CSP に守りを移す（§4.13・PIT-59）。

### 4.9 監視

- OTel計装（axum/tonic/agent-core）→ Tempo/Loki/Prometheus（クラウドはエクスポータ差し替え）。
- Langfuse で LLM 可視化。**監査ログ（権限・引用chunk）と Langfuse を trace_id で突合**（早期に種を蒔く）。
- **トレースの span 属性は allowlist**（human 判断 2026-11-27）。Tempo はテナント横断の 1 か所に集まり、
  オンプレでは顧客の collector 経由で外へ出る構成もありうるため、**載せてよいと列挙したものだけ**を載せ、
  一覧に無いものは載せない（新しい属性は先にこの一覧へ足す）。**span の中で出すログ（span event として
  Tempo に出る）のフィールドも同じ一覧に従う**（新しく書くログに本文・秘密・自由文を載せない）。
  - 載せてよい: ID（`tenant_id`・principal の不透明 ID・org・リソース ID〔ファイル・フォルダ・テーブル・
    チャット・スレッド・ミニアプリ・ワークフロー run 等〕・trace_id・外部プロバイダのリクエスト ID）／
    名前（システムが定義する識別子に限る: モデル名・プロバイダ名・組込みツール名・ノード種別・ルートの
    テンプレート `/files/{id}`。ミニアプリ等が宣言したツールはその ID を載せ、利用者が付けた名前は載せない）／
    列挙値（認可の許可/拒否・relation 名・処理結果の種別・HTTP ステータス・キャッシュ命中）／
    数値（件数〔ヒット数・pre/post-filter で落ちた件数・行数〕・バイト数・トークン数・所要時間・再試行回数）。
  - 載せない（一覧に無いので不可の例）: プロンプト・応答の本文、文書の中身・抜粋、検索クエリの文字列、
    SQL・フィルタ式・バインド値、シークレット・トークン、メールアドレス・氏名・表示名、ファイル名・
    テーブル名などユーザーが付けた名前、URL のクエリ文字列。
  - **エラー**: span 属性にはエラーの種別（列挙値・エラーコード・HTTP ステータス）だけを載せ、`Display`
    の文言は載せない。`tracing` のログは span event として Tempo にも出るため、既存ログの `error = %e` 等で
    ユーザー入力が混ざる経路は別途棚卸しして塞ぐ。
  - **`traceparent` は外部へ送らない**: 内部コンポーネント（同じ配備内の ingestion-worker 等）への HTTP/gRPC
    にだけ注入し、外部 LLM プロバイダ・公開 Web 取得には注入も転送もしない。プロバイダとの突合は応答の
    リクエスト ID を span 属性に載せて行う（外部から来た値なので、英数字と `-` `_` `.` だけで 128 文字以内の
    ときだけ載せ、合わなければ載せない）。
  - **本文は Langfuse だけ**: 本文を見たいときは同じ trace_id で Langfuse を引く。Tempo には ID・名前・
    列挙値・数値だけを置く。Langfuse は配備内に置き、閲覧は運用者に限るのを基本とする
    （[connect-ops-foundation.md](./connect-ops-foundation.md) §4 と同じ扱い）。
- **トレースの URL 情報と trace_id の出どころ**（#1380・human 判断 2026-11-28）:
  - Tempo（span 名・属性・イベント）に出す HTTP の URL 情報は**ルートテンプレート（`http.route`、例 `/files/{id}`）だけ**。
    生パス（ファイル ID 等）とクエリ（WOPI の `access_token` 等）は載せない。旧 `path` 属性は廃止。
  - **ブラウザが持ち込んだトレース ID は監査ログの突合に使わない。** 公開入口（BFF）は外部の `traceparent` /
    `tracestate` を捨て、Shiki が発行した ID を信頼済みの内部経路で引き継ぐ。api は既定で受信コンテキストを信頼せず
    （`telemetry.trust_incoming_trace_context=false`）、入口側の対応が揃うまで継続を有効にしない。
  - 生 URL なしでの調査手順と、いまできる範囲は [guides/tracing.md](./guides/tracing.md)。
- **監査ログの保持期間**（#831・human 判断 2026-10-22）: 既定 365 日、運用者がテナントごとに 90〜3650 日で設定
  （`tenant.audit_retention_days`・`PUT /admin/tenants/{id}/audit-retention`／`shiki-admin audit-retention`）。
  期限を過ぎた行は日次で削除し、外部へは退避しない。ハッシュチェーン（#828）は**先頭から連続して**消し、消した
  最後の行の id と entry_hash を `audit_chain_anchor` に残す（検証はこの境目から）。テナント撤去の記録
  （`tenant.purge`）とそれより後ろの連結行は消さず、撤去後は tombstone に残った保持期間で消し続ける。
- DB は `pg_stat_statements` ＋ `auto_explain` ＋ `postgres_exporter` → 既存 Prometheus/Grafana。商用 SaaS（pganalyze 等）を正に据えない理由（オンプレ/エアギャップでクエリ形状を外へ出せない・部品点数最小）と実際の見方は [guides/db-observability.md](./guides/db-observability.md)。

### 4.10 ミニアプリ／業務アプリ基盤

FR-11。FR-6(A:宣言的) の上に B(コードベース) を足した二層。両者は同一の artifact＋ReBAC＋監査枠に乗り、
違いはランタイムと認可の入口だけ。汎用PaaS/DBaaSは作らず「管理データサービス＋サンドボックス再利用＋公開API」の3点で構成。

```mermaid
flowchart TB
  subgraph UT["ミニアプリ（out-of-trust）"]
    A["A 宣言的(FR-6)<br/>図ブロックの画面"]
    B1["B1 薄型: フロントのみ<br/>別オリジン+CSP"]
    B2["B2 厚型: +サーバ側関数<br/>サンドボックス上"]
  end
  KC[Keycloak<br/>認可サーバ OAuth2/PKCE]
  GW["公開APIゲートウェイ(BFF)<br/>唯一の入口・能力面再公開<br/>二重ゲート: scope ∩ ReBAC"]
  A -- 宣言的アクション束縛 --> GW
  B1 -- PKCEトークン --> GW
  B2 -- token-exchange --> GW
  B1 -. authcode+PKCE .-> KC
  B2 -. authcode+PKCE .-> KC
  GW --> FGA[OpenFGA<br/>per-resource authz]
  GW --> CAP
  subgraph CAP["内部能力（直接は公開しない）"]
    ST[storage]
    DATA["data 構造化データ<br/>Postgres: record JSONB<br/>+スキーマレジストリ"]
    RAGC[rag]
    AIC["ai: llm-gateway / agent-core"]
    IDN[identity]
    EVT[events]
  end
```

- **認可（FR-11最重要）**: ユーザー委譲OAuth2(PKCE)。実効権限 = アプリスコープ ∩ ユーザーReBAC。
  内部APIは晒さずゲートウェイが能力面を再公開。B2はtoken-exchangeでユーザー代理を維持、自動化のみ所有データ限定サービスidentity。
  サービス identity（B2 のサービスアカウントのトークン）が使えるのは、アプリのテーブル（`owner@miniapp`）と通知の記録だけで、
  利用者のファイル・文書・身元・AI・できごとの購読・関数の起動はゲートウェイが断る（ルート表で決める・BUG-183）。
- **能力カタログ**: storage/data/rag/ai/identity/events。`能力.操作`＋リソース束縛、実認可OpenFGA、アプリ所有リソースあり。
- **構造化データ**（`crates/data`）: 概念表記として `record(tenant_int,table_int,id,record_int,data JSONB,rev)` ＋ `table_schema`。物理定義は [data-platform.md](./data-platform.md) §3.3 に従う。
  フィールド型に user/dept/file/record 参照。
  **行認可 = テーブルReBAC（OpenFGA・有界）＋クエリ時述語（ABAC・WHERE強制付与・集計にも適用・バイパス不可）＋フィールドマスク＋個別共有のみスパースtuple**。
  テーブルReBAC の共有語彙は viewer / editor / **submitter（レコードを追加するだけ・D-113）**。submitter は editor が含意し、
  viewer とは互いに含意しない。追加だけの人が読めるのは**自分が作ったレコード ∧ 行述語（∨ 個別共有）**だけで、
  書き換え・削除・状態を進めるには editor が要る（申請者が申請の後に承認者の列を書き換える経路を最初から閉じる・
  kintone のレコード追加／編集・Salesforce の作成／編集の分離と同じ形・[data-platform.md](./data-platform.md) §6.7）。
  ただし状態の進め方と書き込みの決まりが作成者の列で本人を指すときは、その分（例: 差し戻しから直して出し直す）を
  自分のレコードに許す（D-127）。
  宣言的クエリ/保存ビュー（生SQL非公開）、リビジョン履歴、`rev`で楽観ロック。
  **正本は [data-platform.md](./data-platform.md)**（Teable/Lists 級への再設計・Phase 15）。要点:
  索引はフィールドごとの式インデックスではなく**型付き pivot 索引テーブル**（Salesforce `MT_Indexes` /
  SharePoint `NameValuePair` と同型）に載せ、**物理オブジェクト数をテナント数・テーブル数から独立させる**
  （フルプール §4.1 が課す制約。ランタイム DDL は完全にゼロになる）。
  フィールド識別子は id/key/display_name の 3 層、クエリは条件木＋keyset、
  計算列のマテリアライズ可否は参照先の authz 不変性で決める。
- **ワークフロー（2026-07 全面改訂・#97）**: 旧「軽量FSMエンジン」は廃止し、
  **workflow-engine（自作 Durable Execution・n8n/Power Automate 相当）を唯一の実行エンジン**に格上げ。
  FSM は data サービスの宣言的ガード（status フィールド＋遷移認可=行述語の再利用・可視性駆動）に縮退し、
  遷移の副作用はすべて workflow-engine へ委譲（遷移コミット→outbox→トリガ）。
  IR（JSON DAG）・shiki script・skill・シークレット・実行主体/委譲モデルを含む設計正本は
  **[miniapp-platform.md](./miniapp-platform.md)**。
- **ランタイム**: B1=別オリジン+CSP（connect-srcゲートウェイ限定・ホスト無権限）／B2=既存サンドボックス（Firecracker/gVisor）+egress allowlist。
  B1 の「匿名・cookieless・content-address 検証つきで別オリジンに静的バンドルを配る」構造は、
  §4.13 のサイト公開リスナがそのまま雛形として継ぐ（差分はマニフェストによる複数アセット対応とホスト名解決）。
- **Webhook の受信（ワークフローの `webhook.received`・#1474）**: 外部のシステムからの POST でワークフローを起こす受け口を、
  app-gateway の**hooks リスナ**（第2〜第4リスナと別のポート・オリジン）に置く。§4.13 の sites リスナと同じく
  `AuthContext` を作らず、宛先は URL のトークンから引いた行だけで決め、署名（HMAC）・レート制限・冪等・監査は
  workflow-engine の `WebhookIntake`（単一チョークポイント）に閉じる。テナントの管理者がテナント設定で許可するまで開かない（既定オフ）。正本は [workflow/engine.md](./workflow/engine.md) §5.7、
  落とし穴は PIT-92。
- **配布**: マニフェストartifact→内部レジストリへ不変publish→同意インストール（所有テーブル自動プロビジョン＋ReBAC付与）。
  信頼ティア（first-party署名/in-house同意/将来marketplace審査）、オンプレ署名バンドル（ネット不要）、SDK＋CLI（`shiki app init/dev/publish`）。

### 4.11 シークレット管理（`crates/secrets`）

外部コネクタ（http.request＋skill）の API キーを預かる。不変条件は
**write-only/use-only（平文読み返し API なし）・ReBAC オブジェクト（`secret:<tenant>|<id>`・owner/can_use）・
宛先束縛（登録時宣言ホスト以外への添付を fail-closed 拒否・egress allowlist と AND）・
envelope encryption（マスターキーは `KeyProvider` トレイト）・利用イベント毎回監査**。
詳細は [miniapp-platform §5](./miniapp-platform.md)。

### 4.12 SaaS 運用面（アルファ必須）

**不具合報告の追加提案（#1251）**: 既存 feedback と別の本人提出集約を設け、以下の二重同意に従う。
`BugReportService` が AuthContext・現 membership・organization#admin（共通 OpenFGA helper）を検証する。
全 SQL は tenant tx＋org 条件、複合 FK と FORCE RLS で隔離。本人だけが draft を編集・提出できる。
管理者は提出 snapshot だけ読め、thread viewer は含意しない。revision の競合・異なる内容の冪等キー再利用は409。
提出時に payload/hash・policy revision・同意文面版・本人・宛先版を固定する。本文の承認後編集は禁止。
本番は承認 ON が既定、OFF にしても二重ゲートは省けない。送り先未決は held（承認設定に関係なく未送信）。
held/rejected は本人が draft に戻して再提出する。設定変更だけで held を配送しない。
変化系監査は同一 transaction の Chain::Yes。本文・token・却下理由を監査 metadata に入れない。
外部配送の timeout/crash は delivery_unknown とし、照合で不明なら人間確認（盲目的な再 POST 禁止）。
外部保持・消去手順と保存期間の最終値、本番送り先はリリース前に決定する。
PR1 は disabled のローカル受付のみ。配送 worker・lease/fence は PR2、HTTP/手動画面は PR3、
help receipt/case・本人確認カードは PR4、purge/監視は PR5。help_resolution_case は消費経路と整合する PR4 に回す。
PR2 の設定・App 権限・鍵ローテーション・unknown 対応は [配送運用手順](./guides/bug-report-delivery.md) を参照。

- **フィードバック（テナント境界を跨ぐ唯一のデータフロー）**: 二段構え。
  ①既定=メタデータのみ（評価＋カテゴリ＋run_id/trace_id・**会話本文なし**）を shiki の SaaS コントロールプレーンの
  feedback ストアへ。ベンダー側は Langfuse/監査と trace_id 突合（本文は見えない）。
  ②内容の共有（本文添付・**自由記述コメントも同格の「顧客コンテンツ」として扱う**。コメント欄に会話の抜粋を
  貼れば本文添付と同じため）=報告ダイアログでのユーザー明示同意時のみ。さらに**組織管理者ポリシーで禁止可能**
  （禁止時はカテゴリ選択のみ・自由記述欄自体を出さない）。添付の事実は監査記録。
  👎カテゴリ「やり方がわからなかった」をヘルプの穴検出器に使う。
- **ヘルプ（正本の変更提案・人間承認済み）**: private `imanect-labs/shiki-hp` の `help/` のみを原稿の正本とし、Shiki に原稿を置かず、
  ①ヘルプセンター UI ②**RAG 組み込み知識スコープ「shiki-help」**（全テナント同梱・事前インデックス・テナントデータと別イン
  デックス）の両面に出す。チャットでは**ヘルプ専用のツール `help_search`** が help コーパスを検索し、
  Shiki 自体の使い方・「できること」の質問に答える。`doc_search`（社内文書・二段 authz）には混ぜない:
  `doc_search` は「社内固有の情報が要るとき」に絞って提示しており（#1018）、Shiki の使い方の質問を
  それに当てるとモデルが検索せず推測で答えうる。また help は認可チェック不要の公開コーパスなので、
  テナント文書の pre/post-filter と同じ経路・同じ引用台帳に載せない（2026-11 決定）。
  Cloudflare の `https://shiki.imanect.app/help/` と同じ reviewed/final 公開本文を、
  GHCR `shiki-help-corpus:sha-<12桁>` / `:main`（manifest/chunks、画像なし）で配布する。
  server のビルドで digest を固定しラベルへ記録、既定 ruri の document vectors を同梱する。
  起動時に専用メモリ Tantivy/Lindera 索引を作り、本人 AuthContext の EmbeddingProvider で
  query を埋め込み、dense と BM25 を RRF で融合する。モデル不一致・推論失敗はログとメトリクスを
  残して keyword へ縮退する。未同梱なら help_search は提示しない。
  出典は専用 HelpCitation/台帳で `[H1]` と採番し（本文では押すと節を開く番号チップ）、サーバ設定の
  base URL と検証済み相対 URL から生成した節リンク、題名・見出し・抜粋、節の図（公開ヘルプの画像 URL・
  回答の画像の代理取得で表示。モデルが本文に入れなかった図は表示時に引いた手順の下へ足す）、
  そのページの操作を行う Shiki の画面（アプリ内パス・複数可）を保持する。
  運用手順は `docs/help-corpus.md`。
- **管理ダッシュボードは2枚**:
  ①**顧客管理者**（shiki web の通常ページ。SaaS/オンプレ共通）: メンバー/ロール・モデルカタログ/予算・
  使用量（org/ユーザー/アプリ/ワークフロー別）・監査ビューア＋エクスポート（管理者とは独立した監査閲覧ロール
  `organization#audit_viewer` を持つ人だけが開ける・#634）・**同意/委譲の一覧/棚卸し/失効**
  （ワークフロー委譲・skill インストール・secret 利用）・プラン/請求（Stripe ポータル）・組織ポリシー。
  **AI 活用分析（#751）**: 使用量（会計）とは別に、浸透・用途・効果を見る管理画面。
  - 集計は利用者×日のロールアップ（`ai_activity_daily`）を既存の記録（`llm_usage`・`generation_run`・
    メッセージの content blocks・監査ログ・`workflow_run`）から定期的に作り直す（日付は Asia/Tokyo・
    直近 7 日と、その前に作られて後から終わったワークフローの作成日は毎回作り直し・作り直しなので at-least-once で冪等）。
    数えるのはディレクトリの在籍者だけ。在籍者はログイン（と refresh）のたびに `directory_user` へ載せ、
    新しく載った人がいればその組織の集計を遡ってやり直す（初回の遡りは 180 日＝最長の期間と前期比の分）。
  - 部署はログイン時の groups claim から作るロールの写し（`directory_user_role`・source=group）。
    部署で絞れるのは部署まるごとだけで、5 人未満の部署・区分は値を伏せ、絞り込みも断る（PIT-17）。
  - 用途は組織の設定でオンのときだけ、会話の最初の発話（最大 3 件・2,000 文字）を llm-gateway 経由で
    分類し、ラベルだけを保存する（本文は保存しない・管理者は読めない）。分類器の呼び出しは利用量に計上し、
    利用者には数えない。
  - 個人別（人ごとの利用日数・会話数・機能）は組織の設定で既定オフ。閲覧のたびに監査へ記録し、
    記録できなければ返さない。
  - 回答への 👍/👎（理由は定型カテゴリのみ・自由記述なし）は組織内の `message_feedback` に持ち、満足度と
    👎 の理由に使う。上の「フィードバック」（ベンダーへのメタデータ送信）とは別で、テナント境界を越えない。
  - 推定削減時間 =（正常に終わり 👎 の付かない会話）× 用途ごとの前提分数（管理者が調整可）＋
    成功したワークフロー × 手作業の分数。前提にもとづく推定値で、会計・請求の数字ではない。
  ②**ベンダーコンソール**（shiki の SaaS コントロールプレーン〔§4.1.1〕のモジュール・Imanect 専用）: テナントライフサイクル
  （テナントプロビジョニング/停止/解約・専用ストア契約時は cell 払い出し）・プラン/サブスク・テナント別機能フラグ・
  全テナント横断の**集約**使用量/SLO/ヘルス（顧客データ本文には構造的に到達不能）。
  サポートアクセスは **break-glass 方式のみ**: 顧客管理者の明示許可→時限→全操作監査→顧客画面にバナー。
  **サイレントアクセスの経路は作らない**。
- **テナント消去機構**: 解約・APPI/GDPR 削除要求に応える「**テナント論理消去**＋バックアップからの期限付き消滅証明」。
  blob・ベクタ・FGA タプル・監査・Langfuse・バックアップまでの消去経路を設計に含める（DPA の前提。
  `StorageService::purge_tenant` / `DataStore::purge_tenant` を全ストアへ拡張）。
  **フルプールでは「ストアごと捨てる」ができないため、消去の網羅性を機械的に保証する仕組みが要る**:
  tenant スコープを持つ全テーブル/全ストアの台帳を単一定義から生成し、消去経路の抜けを CI で検出する
  （テーブル追加時に purge 実装を強制）。専用ストア（cell）契約時のみ物理消去が使える。
- **バックアップ/DR**: テナント単位バックアップ・復元手順・RPO/RTO 宣言。**整合スナップショットの対象は Postgres・blob・FGA の 3 つ**
  （バラバラ復元は FGA タプルとファイルがズレて権限事故 → PIT-38）。**Qdrant / Tantivy は Postgres から再構築する派生索引**で、
  整合点には含めない（復元後に再索引する・Phase 12.10）。
  **フルプールの弱点**: 「A 社だけ 3 日前に戻す」は共有ストアでは自明でない（全体復旧か論理エクスポート/
  インポートかの二択になる）。テナント単位 PITR は未解決課題として明示し、論理エクスポートによる
  部分復旧手順を用意する（Phase 12・[data-platform.md §12](./data-platform.md)）。
- **データレジデンシ**: 東京リージョン固定を明示。外部 LLM 使用時の越境はモデルカタログの「国外処理」バッジで顧客に明示。
- **IaC**: `deploy/` に **OpenTofu** で GCP を記述。**環境（プール）＝モジュールのインスタンス化**。
  フルプールなので**テナント追加はインフラ操作ではなく論理プロビジョニング**（tenant レジストリ登録・
  Keycloak group/realm・DNS サブドメイン・初期管理者招待）であり、「契約→ベンダーコンソールから
  テナントプロビジョニング→初期管理者ログイン」まで自動化する（リリースブロッカー扱い）。
  専用ストア（cell）契約時のみ `tofu apply` でプール実体を追加する。オンプレは compose/k8s のまま。
- **API レート制限**: テナント単位。workflow-engine のトークンバケット（Redis）を API 面にも適用。

### 4.13 HTML ページ／サイト公開（アーティファクト・CMS・フォーム）

2026-08 確定（フォームのオーサリング面は 2026-10 追記・#436 の受付・埋め込みと共存）。
用途は2つある。①**アーティファクト**＝AI が資料を文字ではなく HTML で組んで見やすくする
（シキの中で読まれるドキュメント）②**サイト**＝対外的な Web ページを作って公開する（CMS・フォーム・
マーケティング計測を伴う）。**保存実体・エディタ・レンダラ・砂箱・AI 編集ツールは完全に共有し、
束ねる器だけを分ける** — アーティファクトは site に属さない単体ページ、サイトは複数ページを束ねて
ルーティング/ナビ/公開設定/テーマを持つ。
**フォームは②のサイトへ埋め込む経路に加え、①と同型の単独ページとしても公開する**
（Google フォームの「リンクで共有」に相当。埋め込み HTML だけが公開の形ではない）。
スライド（§4.8.3）とは独立の機能だが、基盤（Yjs collab・
別オリジン砂箱・下書き確定型）はそのまま流用する。ドメインロジックは `crates/site`、
匿名配信は app-gateway の新リスナに置く（app-platform と app-gateway の分担と同型）。

```mermaid
flowchart LR
  subgraph DRIVE["ドライブ（ReBAC・StorageService）"]
    F["フォルダ = site"]
    P[".page × N"]
    N["ノート = collection"]
    F --> P
    F --> N
  end
  P -- publish --> PUB["publication<br/>不変マニフェスト<br/>path → sha256"]
  N -- ビルド時生成 --> PUB
  PUB --> OBJ["ObjectStore<br/>site_bundle_key()"]
  SITES["第4リスナ: sites オリジン<br/>AuthContext なし・FGA 不介在"] --> PUB
  SITES --> OBJ
  BROWSER["匿名ブラウザ<br/>{site}.sites.example"] --> SITES
  BROWSER -- POST --> FORM["フォーム受付<br/>匿名 principal"]
  FORM --> DT["data_table<br/>(crates/data)"]
```

- **モデル**:
  - **`page`**: `.page`・MIME `application/vnd.shiki.page+json`。真実は **Yjs**（`DocKind::Page`・§4.8.1 の
    collab 基盤を共有）。`Map "meta"` はノート/スライドと同一マップ名/型を共用（メタデータパネル・
    アシスタントパネルの実装を共通化するため）。人間の GrapesJS 編集と AI の op 編集が
    **同一 Yjs ドキュメントへ収束する**ことが Yjs を選ぶ理由で、明示保存＋楽観ロックでは両者が `rev` 衝突で戦う。
    ただし**収束は HTML の構文健全性を保証しない** — 本文を単一の `Y.Text` に持つ以上、CodeMirror・GrapesJS・AI が
    同じタグの周辺を並行編集すると文字粒度のマージでタグが割れる。スライドが PIT-41 で採った防御
    （取り込み時の DOMParser parse→serialize 正規化・編集中プレゼンス・収束後の well-formed 検査）を
    **そのまま適用する**。
  - **`site`**: **ドライブのフォルダ node ＋ それを指す `site` メタ**（slug・ドメイン・テーマ・公開設定）。
    フォルダを器にすることで権限・移動・削除・共有・全文検索・ゴミ箱・版が ReBAC の folder→file 継承で
    そのまま効き、StorageService の単一チョークポイントを迂回しない。
  - **`publication`**: **不変の公開スナップショット**（マニフェスト `path → {sha256, content_type}`・
    `indexable`・**そのページが参照するフォーム定義の版**）。公開読み取りが FGA を通さずに引く唯一の表なので、
    node とは別テーブルに切る。
  - **`form`**: `data_table` を指すメタ（質問＝公開するフィールドのサブセット・型・必須・並び・選択肢・既定値）。
    1 テーブルに複数フォームから入る（問い合わせとセミナー申込が同じ顧客テーブル）ため、
    `data_table` 直結にはしない。**質問の正本はこのメタ**であり、ページ HTML でもビルダー画面でもない
    （HTML は見せ方、ビルダーは編集 UI）。**定義は版を持ち、publication がその版をピン留めする** —
    `form` は可変メタなので、不変 HTML が「現在の定義」を参照すると、**再 publish なしに過去ページの
    宛先・スキーマ・既定値が変わる**（バンドルから外部参照を断った PIT-60 と同じ穴が、アセットではなく
    定義で開く）。受付は送信が属する publication からピン留め版を解決して検証し、署名済み送信トークンと
    冪等キーも同じ版に束縛する。定義を変えたら**再 publish を要求する**
    （ミニアプリが同意時に `frontend_bundle` を焼くのと同型）。
    ビルダーで並べ替えた質問も、AI が単独ページの見た目を変えても、受付が信じるのはこのピン留め版だけである。
  - **`collection`**: site フォルダ配下のノート群（`posts/` 等）を記事集合として登録したもの。
- **配信は2経路**（本節の最重要判断）: 一般公開は性能とコストの理由で **FGA を通さない**。
  - **匿名公開** = app-gateway に**第4リスナ（sites オリジン）**を新設し、B1（§4.10）と同型に
    **`AuthContext` を作らない**。ゲートは「host → site → active publication → マニフェスト」の 1 引きと
    sha256 照合だけで、認証コードがそもそも存在しないという B1 の保証を継ぐ。
  - **限定共有** = 既存の Session＋FGA 経路（共有リンク・§4.1）。下書きを関係者に見せるのはこちら。
  - **Next 側 SSR は採らない**: 「生 HTML をアプリオリジンでレンダリングしない」不変条件（§4.8.3・PIT-40）に
    反し、任意 JS 可と組み合わせるとセッションを取られる。
  - **FGA を通さないことと、チョークポイントを持たないことは別**: 配信リスナは DB と ObjectStore を
    直接触らず、`crates/site` の **`PublicSiteService`（公開読み取りの単一チョークポイント）**だけを呼ぶ。
    Host からの site/tenant/org 解決・publication 引き・blob 取得・監査・バックエンド差し替えを
    ここ 1 箇所に閉じ、リスナには HTTP の作法しか置かない。FGA を参照しないのは
    **publication が publish 時点で認可済みの不変スナップショットだから**であって、
    認可判断を各リスナへ散らしてよいという意味ではない。なお `AuthContext` に匿名 principal を足すことは
    しない（PIT-58 の「やってはいけない代替」）— 公開読み取りが運ぶのは Host 由来の
    `PublicSiteContext {site_id, tenant_id, org}` であり、これは認可の根拠ではなく監査と多テナント絞り込みの帰属情報である。
- **バンドル**: publish はページ HTML と参照アセット（CSS/JS/画像）を **content-address でバンドルへ取り込む**
  （ドライブ参照を残さない理由は PIT-60）。キーは `content_address.rs` に `site_bundle_key()` として単一定義
  （書込側/配信側の drift 防止・B1 と同じ理由）。配信時に sha256 を再計算して照合する。
  **ロールバックは active ポインタの差し替え**で済む（スナップショットが不変なので再ビルド不要）。
  - **キャッシュは URL の性質で二分する**（B1 をそのまま真似ない）。B1 の URL は `/a/{app_id}/{sha256}` で
    内容が URL に含まれるため `immutable` が正当だが、サイトの公開 URL は Host と通常のパスから
    **active publication を引く安定 URL** なので同じ扱いにできない。`immutable` を付けると共有キャッシュが
    最長 1 年古い HTML を配り続け、publish もロールバックも、とりわけ **unpublish が温まった CDN に届かない**。
    したがって **HTML と active マニフェストは再検証可能**（`no-cache` ＋ 現行 publication の ETag。
    切り替えは ETag が変わるので次の要求で反映される）とし、**`immutable` は URL に sha を含めたアセットにのみ**
    与える（publish 時にアセット URL を sha 付きへ書き換える）。
  - **A/B を有効にしたページは、既定では共有キャッシュに置けない**。割当をサーバ側で決めても、安定 URL の
    キャッシュキーはバリアント間で同一なので、共有キャッシュが A の HTML を B の訪問者へ配り、
    publication 単位の ETag ではバリアント差を表せないため**日次ソルトを切り替えても 304 で古い方が返る**。
    したがって既定は `private, no-store`（CDN キャッシュを捨てるのが対価）。
    **バリアントとソルト世代をキャッシュキーと ETag の両方に含める構成が取れる場合に限り、共有キャッシュを許す** —
    どちらか一方だけでは足りない（キーだけだと 304 で古い方が返り、ETag だけだと別バリアントに当たる）。
- **オリジンと URL**: `{site}.sites.<domain>`。**サイトごとに独立したオリジン**にするのは任意 JS を許すための
  前提条件で、パスベース相乗りではサイト A の JS がサイト B の localStorage に届く（PIT-59）。
  名前は **publish 時に発番する不透明 ID が既定**で、望むテナントだけ vanity を申請する
  （グローバル先着・予約語リスト）。既定が不透明なら 404/403 の差から他テナントのサイト名を推測できない。
  ワイルドカード証明書を 1 階層で済ませるためテナント名はホストに出さない。独自ドメインは
  ACME on-demand ＋ CNAME 所有確認で後段。**ホスト名でのルーティングは本節が初出**であり、
  セッション cookie は従来どおりテナントを値に埋め込む（`crates/api/src/session`）— 匿名面は cookie を読まない。
- **CSP とサニタイズ**: `site_csp()` を `bundle_csp()`/`builtin_csp()` と同型の純粋関数＋golden テストで固定する。
  許可は self ＋ シキ CDN のみ、`connect-src` はフォーム受付と計測ビーコンの 2 宛先だけ、
  **外部 CDN と外部 fetch は全面禁止**。**`default-src` が届かない 3 つを明示する**（PIT-62）—
  `form-action` はシキの受付先のみ（`connect-src` は fetch/XHR/beacon にしか効かず、`<form>` の送信を止めない。
  `builtin_csp()` が同じ理由で `form-action 'none'` を明示している）、`base-uri` は自オリジン固定
  （`<base>` で相対 action を外部へ向けられる）、`worker-src 'none'`
  （Service Worker は publication 切替後も生き残り、ロールバックと unpublish を無効化する）。
  **サニタイズはしない** — ammonia は `<script>` を落とすことが防御の本体
  なので、script を許した時点で防御力を失い、正当な HTML を理由も告げず壊すだけの機構が残る
  （§4.8.3 のスライドは script を禁じているので ammonia が効く。前提が違う）。守りはオリジン分離と CSP に
  集約し、構造的上限（バンドル合計サイズ・ファイル数・1 ファイルサイズ）だけ B1 と同型に置く。
- **インデックス制御（既定 noindex）**: 四重で守る。①配信レスポンスの `X-Robots-Tag: noindex, nofollow`
  ②配信オリジンの `robots.txt` 既定 `Disallow: /` ③publication の `indexable`（既定 false）
  ④`sitemap.xml` は indexable なページからのみ生成。`indexable=true` にできるのは「公開範囲＝匿名」かつ
  「テナント管理者がテナント設定で許可（既定 OFF）」の**二重ゲート**（PIT-61）。
- **エディタ**: 1 ページ＝1 HTML ドキュメントで、タブは**プレビュー／ビジュアル／コード**の 3 つ。
  アセットは同じドライブフォルダの普通のファイルとして置き publish 時に集める（マルチファイル IDE は作らない）。
  ビジュアルは §4.8.3 の GrapesJS 砂箱を一般化して再利用し、コードは **CodeMirror 6**
  （`y-codemirror.next` で Yjs 直結・TipTap＋y-prosemirror と同型）。プレビューは opaque origin iframe を既定とし、
  実機同等の確認が要るときだけ sites オリジンの短命プレビュー URL を使う
  （未公開ページを推測不能 URL で常時配るのは採らない）。共通シェル（`usePageHeader`・没入モード・
  新規作成フック）は既存 3 エディタと共用する。
- **AI 生成とデザイン規範**: 生成は `save_page` の**下書き確定型**（`save_slide` と同型: 下書きカード→下書き画面→
  「ドライブに保存」）、編集は `page.edit` が Yjs トランザクションを発行する共同編集参加者
  （§4.8.3 と同一原則・排他なし）。デザイン規範は**アーティファクト＝シキのデザイン言語**
  （`globals.css` のトークン。§4.7 の図ブロックを既存画面へ合わせるのと同じ理由）、**サイト＝site テーマ**
  （色・フォント・角丸・余白・アニメの強さ）。テーマ値は CSS カスタムプロパティとプロンプトの
  **両方へ 1 箇所から注入**する（人間が見るものと AI が知るものを分けない）。
- **フォーム**: 公開の入口は 2 つあり、**定義と受付は 1 本**にする。
  ①**サイト埋め込み** — ページ HTML に生の `<form>` を書くか、`<div data-shiki-form="...">` を置く
  （#436 / Task 13.13 の既存範囲）。
  ②**単独ページ** — フォームだけを 1 枚の公開 URL として配る（Google フォームの共有リンクに相当。
  サイトの一部として埋め込むのではない）。
  どちらも同じ `form` 定義版を publication がピン留めし、同じ sites リスナの受付へ POST する。
  見せ方を 2 系統にしても、宛先・スキーマ・冪等・監査の境界（PIT-58）は増やさない。
  - **送信プロトコルの正本は生 HTML の `<form>`**（`action` が受付エンドポイント・JS 無効でも動く）。
    これは「質問の正本が HTML である」という意味ではない。質問・型・必須・並びの正本は `form` メタで、
    HTML はそれに従う見せ方である。ノーコード用に `<div data-shiki-form="...">` の埋込タグを併設する
    （自前 CDN の JS が §4.7 の Form を描画。2026-10・#604 で genui を撤去したため Yui の `app`）。
    送信フィールド名は自己申告なので信用せず、`form` 定義に照らして検証する
    （`crates/data` のスキーマ検証を再利用。未宣言は拒否）。
  - **蓄積先は `data_table`。CSV は使わない** — CSV は「ファイルが真実」（§4.8.2）で 1 送信ごとに
    全読み全書きの新バージョンになり、同時送信が `base_rev` 409 で落ちる。CSV は `csv.write` による
    エクスポート先に留める。
  - 受付は**メイン API ではなく sites リスナ側**に置く（匿名 principal・レート制限・冪等台帳・監査の
    要件は PIT-58）。送信は `data.record.created` を outbox へ出してワークフロー（§4.10）のトリガにする。
  - **フォームビルダー（Google フォーム型）**: 質問の追加・並べ替え、質問タイプ、必須、プレビュー、
    公開、回答の受付と閲覧を **GUI で行う**。手書き HTML と埋込タグは残すが、業務ユーザーが
    フォームを組む主経路はビルダーである。質問タイプの **Phase 13 必須セット**は
    短文・長文・選択式（単一）・チェックボックス（複数選択）・日付。語彙は Yui の `FieldKind`
    （短文 `Text`・長文 `Textarea`・選択式 `Choice`・日付 `Date`。複数選択は `Choice` の `multi`）を
    流用し、フォーム専用の並列 enum は作らない（codegen が正）。`Toggle` はオンオフ 1 問であり、
    複数選択のチェックボックスとは別物として扱う。
    ビルダーが書き換えてよいのは `form` メタ（と、それに追随する見せ方）だけで、
    受付 URL の宛先や `data_table` の束縛を GUI から外へ逃がさない。
  - **単独ページの AI デザイン**: 埋め込みとは別に、単独フォームの見た目（レイアウト・配色・テーマ・
    余白・見出しのコピー）を AI に生成・調整させる。フィールドの増減や型の変更はデザイン生成の
    範囲外で、それらはビルダー（`form` メタ）側の操作である。AI が HTML に足した未宣言フィールドは
    受付が拒否し、必須を落とした見せ方はプレビューで落ちる（画面側の検証は信用しない、と同じ）。
    生成経路はアーティファクトの `save_page` / `page.edit` とテーマの単一注入点（本節・13.3 / 13.4）を
    **流用するのを既定**とし、フォーム専用の第二ツール面は作らない方向で考える
    （専用ツールが要るかは未決事項）。
  - **#436 との関係**: Stage 3（#436）は**受付面と埋め込み面**（13.12 匿名 principal と受付、
    13.13 `form` メタと生 HTML / 埋込タグ、13.14 ワークフロー、13.15 CMS、13.16 アニメ CDN）である。
    ビルダーと単独ページの AI デザインは、そのパイプの上に乗る**オーサリング面**であり、
    受付の不変条件を置き換えない。埋め込みを廃止してビルダーに寄せる、という読みは採らない。
  - **冪等性は 2 段構えにする**。静的 publication に焼かれた生 HTML は、JS も cookie も動的レンダリングも
    使わないので**閲覧ごとに一意な冪等キーを埋め込めない**（publish 時に焼けば全訪問者が同じ値になり、
    省けば再送を識別できない）。したがって、JS がある経路（埋込タグ・生 HTML＋任意 JS）は
    **受付が発行する短命の署名済み送信トークン**を冪等キーとして使い、**no-JS 経路は
    `(publication_id, form_id, フォーム定義版, 正規化ペイロードのハッシュ, クライアント IP ハッシュ)` を鍵に短い時間窓で重複排除する**という
    縮退した冪等性に留める。後者は「同じ内容の正当な再送信が窓の間だけ落ちる」ことを意図した縮退として受け入れる
    （窓は分単位）。**全経路で一様な冪等性が成り立つ、とは書かない**。
  - **レート制限は分散でなければ意味がない**。`share_link_redeem` の limiter は自ら
    「プロセス内 best-effort（各レプリカ独立）」と宣言しているので、匿名フォームに流用すると
    許容量がレプリカ数だけ増え、再起動で消える。**workflow-engine の Redis トークンバケット**
    （Lua でアトミック・キーは自由形式）を基盤として流用するが、**キー契約は新たに定義する** —
    既存の呼び出し側は能力呼び出し向けに `tenant_id:capability` を使い、名前空間も `wf:ratelimit:` なので、
    sites リスナ用の契約はまだ存在しない。決めるのは ①バケットキー（`tenant_id` ＋ 制限対象の種別
    （IP / `form_id`）＋ 正規化した値）②IP 単位・`form_id` 単位・テナント全体の 3 段の上限と**適用順序**
    ③実クライアント IP の入力契約（trusted-proxy 境界から得た値のみ）④sites 用の名前空間。
    既存 API で表現できなければ、キー生成と適用を sites 側の薄い API として足す。流用するのは
    `share_link_redeem` の**構造**（ロック外での重い検証・advisory lock による直列化・deny 台帳・
    理由を区別しない失敗）であって、limiter の実装ではない。
  - **クライアント IP は信頼境界を決めてから使う**。sites リスナは ingress の背後に置かれるため、
    ソケットの peer IP では全訪問者が 1 アドレスに潰れ、`X-Forwarded-For` を無条件に信じれば
    値を偽って制限を回避できる。**ingress がヘッダを上書きし、設定済みの proxy hop からのみ実 IP を採る**契約を
    構成として持つ（リポジトリに前例が無いので本節が初出）。
  - **未決事項（フォームのオーサリング面）**:
    1. **段階分け** — ビルダー（roadmap 13.21）と単独ページの AI デザイン（13.22）を
       Stage 3（#436）の作業範囲に含めるか、13.13 の埋め込みパイプが通った後の別 issue / 別 Stage にするか。
       本節は要件として確定するが、#436 の完了条件（公開ページの問い合わせ送信が `data_table` に入り
       ワークフローが起動する）をビルダー実装まで広げない。
    2. **必須セット以外の質問タイプ** — 数値・評価スケール・ファイルアップロード・グリッド等を
       Phase 13 に含めるか。含めるなら `FieldKind` の閉集合を先に足す（フォーム側だけに種類を足さない）。
    3. **単独フォームの器** — サイトに属さない単体 `.page`（アーティファクトと同型）か、
       1 フォーム 1 `site` の縮退か、`form` 専用の publication 種か。どれを採っても
       配信は sites リスナ、受付は PIT-58、定義版は publication ピン、の 3 点は変えない。
    4. **ビルダーの出力** — `form` メタだけを書き、見せ方は埋込タグに任せるか、
       生 HTML の `<form>` も生成するか。単独ページの見せ方は 3 の器に従う。
    5. **回答閲覧 UI** — 専用の回答ビューアを Phase 13 に置くか、`data_table` のグリッド
       （Phase 15）に任せるか、13.19 の CSV エクスポートで足りるか。
       「GUI で閲覧できる」は要件だが、器は未決。
    6. **AI デザインの操作面** — 既存の `page.edit` とテーマ注入で足りるか、
       フォーム専用ツール（「この質問のラベルを大きく」等）が要るか。
    7. **受付停止** — ページを unpublish せずに受付だけ止める操作を分けるか。
       分けるならピン留め版側のフラグになり、HTML 側の hidden では止まらない。
- **CMS**: コンテンツ本体は**ノート**（§4.8.1）。frontmatter に `status`/`date`/`slug`/`category` を持たせ
  （`NoteMeta` の任意 kv をそのまま使う）、site フォルダ配下のコレクションとして登録する。publish 時に
  テンプレート `.page` を当てて記事 HTML と一覧を**ビルド時に生成**する。publish がバンドル生成である以上、
  動的レンダリングを持たない静的サイトジェネレータ型が「FGA を通さない配信」と整合する。
  一覧・ページネーション・カテゴリ絞り込みはビルド時、サイト内検索は静的 index JSON。
  構造化コンテンツ（商品カタログ等）を `data_table` から生成するのは後段。
- **アニメーション**: 外部 CDN を塞ぐため、シキ製の薄い CSS ライブラリを**自前 CDN**（`builtin` 配信の一般化）に
  置き、クラス付与だけで効く形にする。スクロール連動は小さな IntersectionObserver フォールバックを同梱し、
  URL にバージョンを焼いて不変配信する。`prefers-reduced-motion` での一括停止は `globals.css` と同型で必ず入れる
  （「JS は見せ場だけ」という既存方針を公開ページにも適用する）。
- **A/B テストと計測**: 割当は配信リスナ側で行うが **cookie は焼かない** — 日次ソルト付きハッシュ（IP＋UA）で
  決定的に算出する。これが避けるのは **ePrivacy が要求する「端末への保存/読み出し」への同意**であって、
  **IP と UA の処理そのものが不要になるわけではない** — ソルト付きハッシュは匿名化ではなく仮名化なので、
  法的根拠・利用目的・保持期間・ソルト（または HMAC 鍵）の保護方法・オプトアウト手段を定める必要がある。
  **同意バナーの要否は法務確認事項として残し、設計側で「同意不要」と断定しない**。A/B の既定有効化は
  この確認が済むまで行わない。計測は**専用テーブル `site_event`**
  （`llm_usage` と同型だが、一意制約は **`unique(tenant_id, site_id, idempotency_key)`** —
  `tenant_id` だけで括ると、同一テナントの別サイトが同じ鍵を使ったイベントまで重複排除され、
  片方のサイトの計測が黙って落ちる）を新設する。outbox は `node_id not null` かつ
  配送後に GC されるため分析ストアにならない。生の IP/UA は保存せず日次ソルト付きハッシュのみ、
  **計測も既定 OFF**。集計は jobq 経由の非同期だが、`jobq` は at-least-once（PIT-31）なので
  **一意制約が守るのは受信行の重複だけで、集計値の二重加算は防がない** — 集計は `site_event` を真実として
  導出するか、増分を持つなら集計更新と「集計済みの印」を同一トランザクションで行う。
  未投入（行は残ったが enqueue 前に落ちた）は at-least-once では回復しないので、
  `jobq::enqueue_on` を `site_event` の挿入と**同一トランザクション**で呼ぶ（`crates/jobq` の本質価値）。
  **ビーコンもフォームと同じ匿名書き込み面**なので、PIT-58 の境界（Host/publication からの site/tenant/org 束縛・
  サイズ上限・分散レート制限・クォータ・監査）を**そのまま適用する**。`unique(tenant_id, site_id, idempotency_key)` は
  同じキーの再送しか止めず、鍵を作り変え続ける相手には `site_event` と jobq を埋められる。
- **オンプレの縮退**: サイト公開はワイルドカード DNS ＋ ワイルドカード証明書 ＋ ingress が構成されている場合に
  のみ有効化する。未構成なら**機能フラグ OFF** でアーティファクト（シキ内閲覧＋共有リンク）だけが使える。
  パスベースへのフォールバックは採らない — オリジン分離という前提条件が崩れ、オンプレだけサイト間 XSS が
  成立する。コードは同一で、構成による無効化に留める。
- **公開範囲の現段階**: 匿名公開の解禁自体は PIT-46（テナント跨ぎ閲覧共有の安全包絡）と同じ包絡に属し、
  human 承認を要する。**「同一テナント内に閉じた公開」の意味を取り違えない** — 匿名リスナは閲覧者の
  テナントを持たないので、これは「閲覧者が同じテナントに属することを検査する」という意味ではない。
  本設計の境界は**所有テナント基準**で、`Host → site → publication` で解決した所有テナント/org に対して
  publish 時に検査し、以後は不変 publication を匿名へ配る。**閲覧者テナントによる制限が要件なら、
  匿名配信ではなく Session＋FGA 経路（共有リンク）を使う**。したがって現段階の縮退は「匿名到達を既定 OFF に
  したまま、限定共有だけで配る」ことであり、**将来のパブリック公開を前提に境界（別オリジン・noindex 既定・
  匿名 principal の束縛・参照断ち・定義の版ピン）を先に敷く**。

### 4.14 職員間メッセージ（チャンネル／DM・`crates/messaging`）

2026-08 追加・2026-11 に未決事項を human 決定で確定。**人と人が会話する面**。§4.4 のチャット（人と LLM）とは
別機能だが、**content blocks・配信・監査・ReBAC はすべて既存の枠に載せる**。メッセージ機能のために権限判定を
新設しないことが設計の要。**「メッセージ」は人と人、「チャット」は人と AI**（§4.4）を指し、両者を混同しない。

```mermaid
flowchart LR
  subgraph FGA["OpenFGA"]
    CH["channel<br/>admin / member / org_reader / poster"]
    FILE["file / folder<br/>既存の relation"]
  end
  subgraph MSG["crates/messaging"]
    C["channel"] --> M["message<br/>blocks: text/file_ref/mention"]
    M --> R["reaction"]
    C --> RS["read_state"]
  end
  M -- file_ref --> SS["StorageService<br/>（表示時に FGA 評価）"]
  SS --> FILE
  C --> FGA
  M -- 索引 --> FT["全文検索<br/>二段 authz"]
  M -- "@シキ" --> AC["agent-core<br/>AuthContext は照会者"]
  AC -- 必要なら作成 --> TH["チャット（§4.4）<br/>持ち主は照会者"]
  TH -- 人の承認が要る --> M
  M --> AUD["audit_log"]
  API["SSE + Redis pub/sub<br/>topic に tenant_id"] --> M
```

#### ドメイン

`crates/messaging`。`channel`（`kind` = Public / Private / Dm）・`channel_member`・`message`（`parent_id` で
スレッド返信・入れ子は 1 段）・`message_reaction`・`read_state`。

- **DM は 1 対 1 に限る。** 3 人以上の会話は非公開チャンネルで作る（グループ DM という種別は持たない）。
  DM は独立テーブルにせず `kind = Dm` のチャンネルとして持ち、検索・監査・配信・保存期間の経路を 1 本に保つ。
  同じ 2 人の DM は 1 つだけ（作成は冪等）。
- **チャンネルも DM も 1 つの org に閉じる**（org をまたがない・PIT-45）。
- 未読は `read_state.last_read_at` より新しい件数で導出し、既読フラグを行ごとに持たない
  （1,000 接続 × 発言数の書き込みを避ける）。

#### 本文

**§4.4 の content blocks を共有する。** `text` / `file_ref` / `mention` の部分集合。書式はチャットと同じ
Markdown の部分集合。上限は 1 発言 4,000 文字・添付 10 件。

- `file_ref` は **file_id を持つだけで本文を複製しない**。表示のたびに StorageService 経由で ReBAC を評価し、
  権限が無い相手には「参照できない添付」として出す（ファイル名・サイズも出さない）。共有した後に文書の権限を
  絞れば、過去の発言からも見えなくなる。
- リアクションは Unicode 絵文字だけ。
- **リンクのプレビュー**は、取得できる構成では出す。取得は `crates/web-access` の `public_fetch`
  （URL・解決後 IP の検証・接続先固定・PIT-48）だけを通し、外部接続を持たない構成（エアギャップ・
  テナントが外部アクセスを止めた構成）では出さない（NFR-2 の「外部接続必須機能」に区分する）。

#### 認可（OpenFGA `channel` 型・human 承認済み）

```fga
type channel
  relations
    define parent: [organization]
    define admin: [user]
    define member: ([user] or admin) and member from parent
    define org_reader: [organization#member]
    define poster: [user, channel#member]
    define can_read: member or org_reader
    define can_join: org_reader
    define can_post: poster and member
    define can_manage: admin and member
```

- **参加は公開チャンネルでも明示タプル**（`member`）。退出できる。公開チャンネルは作成時に
  `org_reader@organization#member` を書き、参加していない組織メンバーも読める・参加できる。
  非公開と DM には書かない。
- **投稿は `poster ∩ member`**。通常は `poster@channel#member`、アナウンス専用チャンネルは投稿者を個別に書く。
  退出すれば投稿もできなくなる。
- **`admin` は org 管理者から継承しない**（`organization#admin` を計算式から参照しない方針と同じ・PIT-65）。
- **参加者は今も組織（`parent`）の member である人だけ**（human 決定 2026-12・意思決定シート #154）。所属の同期で
  `organization#member` を外すと、参加・admin のタプルが残っていても、発言の閲覧・投稿・管理と、チャンネルに共有した
  資料（`channel#member` の `viewer`）が同時に止まる。組織に戻れば、残っている参加のタプルがそのまま効く（参加し直しは
  要らない）。退出させたいときは、組織から外すのとは別にチャンネルから外す。
- **参加前の発言**: 公開チャンネルは過去の発言も読める。**非公開と DM は参加（入り直し）した時刻
  （`channel_member.visible_from`）より後だけ**読める。FGA では表せないため messaging の読取関数 1 か所で
  掛け、一覧・スレッド・配信・検索・対話文脈の全経路が同じ関数を通る（PIT-63）。監査担当者の閲覧・
  エクスポートはこの経路に相乗りしない別経路で、承認レコードの期間と範囲で絞る（後述・PIT-65）。

#### チャンネルの運用

- 公開チャンネルは**誰でも作れる**。org の設定で作れる人を絞れる。作成者が `admin` になる。
  **非公開チャンネルは組織のメンバーなら誰でも作れる**（公開チャンネルの作成者の設定は効かない・human 決定 2026-11）。
- **チャンネル名は org 内で一意**（公開・非公開とも）。
- **アーカイブ**で読み取り専用になり一覧から外れる（元に戻せる）。利用者が完全に削除する手段は持たない
  （消えるのは保存期間の満了だけ）。
- **最後の `admin` は退出できない。**
- 退職などで無効化された利用者の発言は残し、表示名に「（無効）」を付ける。
- **1 対 1 の DM は退出できない**（非表示にするだけ）。

#### 編集・削除

- 編集は**本人だけ**（期限なし）。他の人には「（編集済み）」とだけ出し、編集履歴は見せない。
- 削除は**本人とチャンネルの `admin`**。論理削除で、表示は「この発言は削除されました」。スレッドの返信は残す。
- **編集前・削除前の本文は保存期間まで残し、管理者閲覧（後述）の手続でだけ読める**（消せば証拠が消える
  状態を作らない）。通常の読取経路・検索・対話文脈には最新の本文だけを渡す。

#### メンションと通知

- メンションの候補は**そのチャンネルの参加者だけ**。
- **ロール宛てのメンション**（`@営業部` 等）を持つ。通知先は**そのチャンネルの参加者かつそのロールの
  メンバー**（ロール階層は展開する）。参加していない人には通知しない（非公開チャンネルの存在と中身を
  漏らさない）。
- `@channel` は**チャンネルの `admin` と投稿者だけ**が使える。
- 通知は既存のアプリ内通知の枠に載せる。メール・プッシュ通知は範囲外。
- チャンネルごとのミュート（すべて／メンションだけ／なし）。

#### 配信

SSE ＋ Redis pub/sub。**トピック名に必ず `tenant_id` を含める**（アンビエント権限の禁止）。
購読開始時に FGA でチャンネル可視性を解決するが、**開始時の 1 回では足りない** — メンバーシップを
剥奪された接続が購読を持ち続ける。剥奪イベントで接続側へ leave を push し、あわせて購読の再評価に
上限 TTL を置く（PIT-64）。

#### 検索

RAG の索引には入れず、発言専用のコレクションを全文検索側に持つ。対象は**検索者が参加しているチャンネルと
自分の DM**。**二段 authz** は RAG と同型で、pre-filter が「検索者が member のチャンネル」に絞り、
post-filter が結果の `channel_id` を再評価する（参加前の発言の境界も post-filter で掛ける）。
索引はメンバーシップ変更に追従させる（退出後のチャンネルの発言が pre-filter をすり抜けても
post-filter で落ちること）。

#### メッセージからの AI 呼出し（`@シキ`）

メッセージの中で AI（シキ）を呼べる。シキは**独自の権限を持たない** — 新しい `PrincipalKind` を作らず、
`AuthContext` は**呼んだ人（照会者）**のものを使う。シキの発言は `author = assistant`・`invoked_by = 照会者` で記録する。

- **公開返信（既定）**: チャンネルに返信する回答は、**チャンネル内の発言と、チャンネルに共有した資料だけ**を
  根拠にする。共有の時点で参加者全員が読める状態になっているので、公開しても漏れない。
- **資料のチャンネル共有**（human 決定 2026-11）: `folder` / `file` の `viewer` は `channel#member` を受理する
  （`editor` には入れない・閲覧だけ）。共有できるのは**その資料の owner で、かつチャンネルの参加者**
  （参加していないチャンネルへ資料を流し込めない）。解除は owner なら参加不要。ユーザー・ロールへの共有
  （`ShareTarget`）とは別の API（`/nodes/{id}/channel-shares`）にする — `ShareTarget` は表・アーティファクトでも
  使う語彙で、それらの型は `channel#member` を受理しないため。付与・解除は同じノード・チャンネルの操作と
  セッションの advisory lock で直列化し、**監査を先に確定させてから** FGA を変える（巻き戻しを持たない・
  FGA の変更に失敗したら要求は失敗し、失敗を監査に追記する）。退出すれば共有資料も読めなくなる
  （ReBAC がそのまま効く）。
  - 公開返信の根拠は、照会者の権限で引いた検索結果から **`channel#member` が viewer の文書だけ**を残す（実行部）。
    **公開チャンネルは参加していない組織メンバーも返信を読める**（`org_reader`）ので、組織全体
    （`organization#member`）にも読める文書に限る（手動投稿の前の警告と同じ読み手の基準）。
    さらに messaging 側でも、根拠の文書がすべてチャンネルに共有されていることを FGA で確かめ、1 件でも
    外れていれば公開せず本人だけに表示する（二重の確認・実行部の取り違えでも漏らさない）。
- **自分だけに表示**: 照会者の権限で答えさせたいときは、回答を照会者だけに見せる。照会者が明示的に
  「チャンネルに投稿」したときだけ公開する。**投稿の直前に、参照した資料のうち一部の参加者が読めないものを
  知らせる**（止めはしない — 利用者が自分の責任で出すのは妨げず、黙って漏れることだけを防ぐ）。
- **文脈に渡す発言は照会者が読めるものだけ**（参加前の発言の境界を含む）。参照文書側は RAG の二段 authz が守るが、
  発言そのものの混入は messaging 側でしか止められない（PIT-63）。
- **チャンネル内で AI が使える道具は既定で読み取り系だけ。** 他人の発言が AI への指示として入り込む
  （プロンプトインジェクション）ため、書き込み系は照会者の承認を通す。
- **回答の図と UI（```ui・Yui）**: 回答にはチャットと同じ図を書ける（human 決定）。会話は呼び出した発言の
  スレッドで続ける（スレッドで呼ぶと、親とスレッドの発言を文脈に読み直す）。
  - 押せるのは `-> chat` のボタンだけ。押すと、サーバーが**保存済みの回答から**ボタンと値を読み直して検証し、
    押した内容を**押した人の発言**（自分のエージェントへのメンション付き）としてそのスレッドに書き、
    エージェントが続けて答える（`POST /messaging/messages/{id}/ui-actions`）。権限は押した人のまま増えない。
  - 押せるのは**回答したエージェントの持ち主だけ**。ワークフローを起動するボタン（`-> workflow`）と ask・plan は
    チャンネルでは使わない（回答はほかの参加者の発言から作られ、紛れ込んだボタンを押した人の権限で起動させない）。
  - 自分だけに表示の回答の図は表示だけ（チャンネルに投稿した後の発言で押せる）。

**パーソナルエージェント（名前とアイコン）。** メッセージで呼ぶ AI は**利用者ごとのパーソナルエージェント**で、
名前とアイコンを各自が設定できる（未設定なら「シキ」と既定のアイコン）。

- **呼べるのは持ち主本人だけ。** 他の利用者は他人のエージェントを呼べない（持ち主の権限で答えを引き出させない）。
  呼び出しの名前が人によって違っても、中身は常に「呼んだ人のエージェント」で、`AuthContext` は呼んだ人のもの。
- **名前とアイコンは見た目だけ**で、権限・承認・使える道具に影響しない。
- **なりすまし対策**: エージェントの発言には名前・アイコンと並べて「〇〇 のエージェント」と持ち主を必ず表示する。
  実在の利用者名や「シキ」「管理者」と紛らわしい名前は付けさせない。アイコンはプロフィール画像と同じ置き場・制限で扱う。

**AI によるチャットの作成。** シキが必要と判断したとき、または照会者が頼んだとき、**チャット（§4.4 のスレッド。
エージェントモードに限らない）を新しく作り、作業はそちらで進める**。

- チャットの**持ち主と実行者は照会者**。`AuthContext` も照会者のままで、権限は増えない。
- チャットの中の承認は**シキが出す**。ただし**シキが承認できるのは、照会者の承認モード設定で自動承認される
  操作まで**（§4.4 の承認 3 モード）。それ以外は人の承認に回す。
- 人の承認が要るときは、**シキがメッセージ（照会者への DM）で通知**し、チャットの承認カードへのリンクを付ける。
  承認できるのは従来どおり照会者本人だけで、承認カードでツールの入力を確かめてから承認する。

#### ピン留め・スター・チャンネルの資料一覧

画面の見通しのための機能（human 決定 2026-11・画面改善案 4・5）。どれも新しい権限を作らず、既存の読取経路と ReBAC に乗せる。

- **ピン留め**: 発言を参加者共通の「大事な発言」の一覧に留める。付け外しできるのは**そのチャンネルに投稿できる人**
  （アーカイブ中・削除・期限切れの発言は不可）で、監査（`messaging.message.pin` / `unpin`）に残す。一覧は通常の読取と
  同じ `fetch_messages` を通し、参加前の発言の境界（PIT-63）が掛かる。最大 100 件・新しく留めた順。
- **スター**: チャンネルを一覧の上に固定する**自分だけの設定**（`channel_member.starred`）。参加者だけが付けられる。
- **DM の最新の一言**: 一覧の DM に最新の発言の冒頭を出す。読める発言（削除・期限切れ・参加前を除く）からだけ取る。
- **チャンネルの資料一覧**: そのチャンネルに共有した資料（`channel#member` が `viewer` の file / folder）を
  **参加者にだけ**返す（`GET /messaging/channels/{id}/files`）。FGA の `list_objects` で候補を引き、
  さらに**呼んだ人の権限で読めるもの**だけを StorageService の通常の確認で残す（二重の確認・最大 200 件）。

#### 保存期間

**発言の保存期間は監査ログとは別の設定**で、**既定は無期限**。テナントが期限を設定する場合も、
**監査ログの保存期間より短くはできない**（eDiscovery が成り立たなくなるため）。期限で削除した発言は
検索の索引からも消し、表示は「この発言は保存期間を過ぎました」にする（スレッドの返信は残す）。

#### 管理者による閲覧・エクスポート（eDiscovery）

**通常の read 経路に相乗りさせない。** 専用の管理 API に分け、全操作を `audit_log` へ落とす（PIT-65）。

- **閲覧するのは監査担当者（`organization#audit_viewer`）**。管理者（`admin`）には与えない。
- **公開チャンネル**: 承認レコードは不要。専用 API を通して読む。
- **DM と非公開チャンネル**: **承認レコード（申請者・承認者・理由・対象・期間）がある期間内だけ**読める。
  - 承認者は**テナントが指名する**（設定可能）。**申請者本人は承認できない。承認者が未設定のテナントでは
    閲覧できない**（fail-closed）。
  - 対象は**チャンネル単位 ＋ 発言の期間**。「ある利用者の DM 全部」のような指定は許さない。
  - 閲覧できる期間は**既定 7 日・最長 30 日**。期間外の閲覧・エクスポートは失敗させる。
- **読まれた本人には通知しない**。閲覧したこと自体を監査ログに残す（法務確認は
  [launch-compliance §7.3](./legal/launch-compliance.md) で別途）。
- エクスポートは期限付きのダウンロードで出し、shiki のドライブには保存しない（別の権限経路を作らない）。
- shiki の運用者が代理で読む経路は作らない（break-glass の対象からも発言本文を外す）。

#### 外部ユーザー

**外部ユーザーは参加できない。** principal はテナント内に限り、Phase 13 の匿名 `PrincipalKind` を
messaging の経路へ流さない。

### 4.15 Shiki Connect / Shiki Ops / Shiki Desktop（設計先行）

FR-19/20/21の将来設計。**この節の追加は実装・配備・PoCコードのマージを意味しない。**

- **Connect**: 業務データ/システム接続。初期はRust file daemonとShiki側Gateway。原本I/OはStorageService、認可はOpenFGA、RAGはpre/postの二段認可を経由する。
- **Ops**: オンプレの任意の運用・セキュリティ管理。外部LLM/Web proxy、選択的監視送信、署名更新/rollback、弊社fleet管理。SaaS運営コンソールやConnectの業務主体とは権限を分ける。
- **Desktop**: Windows / macOSのアプリ。シェルはTauri 2に決めた。本体画面は既存Webを使い、Shiki Palette（ランチャー）・取り込み・通知を足す。クラウド版の接続先は全社で1つとし、オンプレ等の接続先はWebの画面からのリンクか管理者の設定で渡す。リンクはアドレスだけを運び、本人が確かめるまで通信しない。PCのフォルダは「つなぐ」（Connectの個人端末モード・原本はPC）と「同期する」（Drive Sync・原本はDrive）を使い分ける。拡張として、外部ランチャー連携、オンデマンド表示、引き渡したタブのブラウザ操作を予定する。認証はブラウザ用のセッションと別の端末専用の入口を通し、リモートの画面にはネイティブ機能を渡さない。
- **共有範囲**: outbound TLS、認証部品、再接続/有界配送、台帳、安全なファイル操作のライブラリ（総称Outpost。Opsはファイル操作の部品に依存しない）。プロセス・資格情報・audience・台帳・キュー・特権を共有しない。
- **外部送信/停止**: 顧客側の最終許可を必須とし、Ops障害をコアreadinessの条件にしない。エアギャップでは外部poll/exportを含め停止する。
- **既存境界**: 弊社proxyはLlmProvider/SearchProviderのadapterとして追加し、§4.5の認可/会計/監査をオンプレ側に残す。Ops agentは業務本文や任意shellへ到達しない。

詳細は[共通基盤](./connect-ops-foundation.md)、[Connect](./shiki-connect.md)、[Ops](./shiki-ops.md)、[Desktop](./shiki-desktop.md)。
[PoC記録](./connect-poc-evidence.md)は条件付きの試験事実を示し、本番保証やOpsの実証とは区別する。
実装順と既存Phase 8との対応は[COトラック](./roadmap/parallel-tracks.md#connect-ops-track)、Desktopは[DTトラック](./roadmap/parallel-tracks.md#desktop-track)を参照。

### 4.16 箱と線の図（`crates/diagram`）

組織図・業務の流れ・システム構成・人の関係など、箱と線でかく図の共通の部品。**AI は「何と何がどうつながるか」と
根拠だけを出し、位置は出さない**（AI に座標を決めさせると、箱の重なりやはみ出しが起きるため）。資料も DB も読まない
純粋な計算で、見せてよい箱・線・資料だけを渡すのは呼び出し側の責任とする。

- **箱と線の種類を決め打ちにしない**: 線は、始点・終点・向き・線の上の自由な文（空でもよい）・根拠と、それを表す
  1 文だけを持つ。選べる値が決まっているのは向き（片方向・両方向・向きなし）だけで、文との組み合わせも縛らない。
  箱の種類は、書かなくてもよい自由な文。
- **向きの取り違えは人が 1 文で見つける**: AI は線ごとに文の形（`{from}が{to}に貸した`）を書き、名前は線の始点・終点の
  箱からプログラムが入れる。始点と終点が逆なら文も逆になる。意味が正しいかどうかは機械では判定しない。
- **形の単一定義は Rust の型**: 上限と合わせて JSON Schema を作り、同じ定義で検査する。誤りは場所・内容・直し方を
  まとめて返す。
- **根拠**は `crates/quote-match` で原文と照合し、位置か「見つからない」などの状態を添える。確かめるのは抜き書きが
  原文にあることだけで、内容の裏付けは見ない。見つからなくても箱と線は消さない。
- **別名は候補を挙げるだけで統合しない**。名前の先頭が同じ組を候補に足す規則は、人物の図のときだけ呼び出し側が選ぶ。
- ⚠️ **未実装**: 位置の計算と、図を作る機能からの呼び出し。並べる向き（上から下・左から右・自由）は呼び出し側が選ぶ。

## 5. リポジトリ構成（モノレポ・Rustワークスペース）

```
crates/
  api/             # axum, SSE, OpenAPI(utoipa)
  chat/            # スレッド/メッセージ/content blocks
  agent-core/      # エージェントループ・Tool トレイト
  llm-gateway/     # プロバイダアダプタ・LlmProvider
  storage/         # StorageService・ObjectStore
  rag/             # retrieval・VectorStore・二段authz
  authz/           # OpenFGA クライアント・relation 定義
  sandbox-client/  # orchestrator gRPC クライアント
  sandbox-orchestrator/ # サンドボックス制御（wasm ティアは非特権化可・gVisor/FC は特権）
  sandbox-wasm/    # agentos フォーク（wasm ティア・非特権別プロセス）
  fuse/            # StorageService の FUSE 表現（gVisor/FC ティア用）
  data/            # 構造化データサービス・record/schema・行authz述語・FSMガード
  app-gateway/     # 公開APIゲートウェイ(BFF)・OAuth2/スコープ・能力面・B1配信・sites 匿名配信リスナ・Webhook 受信リスナ
  app-platform/    # ミニアプリ artifact・マニフェスト・レジストリ・skill
  workflow-engine/ # ワークフロー IR・Durable Execution・スケジューラ・トリガ
  script-runtime/  # shiki script 実行（swc＋wasmtime/QuickJS・非特権別プロセス）
  secrets/         # シークレット管理・KeyProvider
  office/          # OfficeSuite トレイト・WOPI ホスト（Collabora）
  collab/          # Yjs(yrs) 共同編集同期サーバ・DocKind（ノート md／スライド／HTML ページ）シリアライズ
  tabular/         # CSV クエリ/パッチ単一チョークポイント（DuckDB は非特権別プロセスに隔離）
    protocol/      #   隔離ランナーと共有するプロトコルの型・Excel の入力の上限・SQL の検証（ランナーはこれだけに依存する）
  textenc/         # 文字コードの判定（BOM・UTF-8・日本の文字コードの推定）と書き戻しの単一定義
  quote-match/     # 引用の照合で「同じ文」とみなす規則と、原文での位置の単一定義
  diagram/         # 箱と線の図のデータの形・検査・根拠の照合（§4.16）
  site/            # サイト/ページ/publication・publish パイプライン・マニフェスト・フォーム定義
ingestion-worker/  # Python: Docling パース・docx/pptx 生成/編集
web/               # Next.js / TypeScript（generative UIレンダラ・ミニアプリB1配信・dnd/TipTap エディタ・
                   # editor-sandbox=GrapesJS スライドエディタの別オリジン砂箱バンドル）
help/              # ヘルプコーパス（1ソース→ヘルプUI/RAG shiki-help スコープ）
sdk/               # ミニアプリ SDK ＋ CLI（shiki app init/dev/publish・公開API型配布）
deploy/            # docker compose / k8s manifests
docs/
```

- 型契約: Rust→OpenAPI(utoipa)→openapi-typescript、SSEイベント型は ts-rs/typeshare（手書き型なし）。
  公開APIゲートウェイの能力面も同じ生成物を SDK としてミニアプリへ配布（手書き型なし）。
