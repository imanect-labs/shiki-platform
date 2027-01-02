# shiki ROADMAP

> [要件定義書](./requirements.md) / [設計書](./design.md) に基づく実装順。
> 依存関係（認証→ストレージ→RAG→チャット→サンドボックス→…）に沿って縦スライスで進める。
> 期間見積は付さない。
>
> **フェーズ別の超細粒度タスク（イシュー粒度）は `docs/roadmap/` 配下:**
> [Phase 0](./roadmap/phase-0.md) ・ [Phase 1](./roadmap/phase-1.md) ・ [Phase 2](./roadmap/phase-2.md) ・
> [Phase 3](./roadmap/phase-3.md) ・ [Phase 4](./roadmap/phase-4.md) ・ [Phase 5](./roadmap/phase-5.md) ・
> [Phase 6](./roadmap/phase-6.md) ・ [Phase 7](./roadmap/phase-7.md) ・ [Phase 8](./roadmap/phase-8.md) ・
> [Phase 9](./roadmap/phase-9.md) ・ [Phase 10](./roadmap/phase-10.md) ・ [Phase 11-pre](./roadmap/phase-11-pre.md) ・
> [Phase 11](./roadmap/phase-11.md) ・ [Phase 12](./roadmap/phase-12.md) ・ [Phase 13](./roadmap/phase-13.md) ・
> [Phase 14](./roadmap/phase-14.md) ・ [Phase 15](./roadmap/phase-15.md) ・ [並行/将来トラック](./roadmap/parallel-tracks.md)
>
> 各タスクは1つのGitHub Issueに対応（area:* ラベル）。

## フェーズ依存関係

```mermaid
flowchart LR
  P0["Phase 0<br/>歩く骨格"] --> P1["Phase 1<br/>ストレージ"]
  P1 --> P2["Phase 2<br/>RAG"]
  P2 --> P3["Phase 3<br/>チャット+RAG<br/>★初デモ可能"]
  P3 --> P4["Phase 4<br/>サンドボックス+CI"]
  P4 --> P5["Phase 5<br/>自律エージェント"]
  P3 --> P6["Phase 6<br/>generative UI/skill"]
  P6 --> P9["Phase 9<br/>ミニアプリ/業務アプリ基盤"]
  P4 -.->|B2実行| P9
  P5 -.->|agent.invoke| P9
  P3 --> P7["Phase 7<br/>資料作成 v1"]
  P3 --> P8["Phase 8<br/>エンプラ硬化"]
  P4 -.->|前倒し 2026-07 #121| P10A["Phase 10 Stage A<br/>WFエンジン核心 前倒し<br/>durable/IR/run/トリガ/script/secrets"]
  P3 --> T61["Phase 6 Task 6.1<br/>artifact 共通枠（先行実施）"]
  T61 -.-> P10A
  T61 --> P6
  P10A -.->|6.5/6.10が対話トリガ起動に依存| P6
  P10A --> P10["Phase 10 Stage B<br/>ワークフロー基盤 完成<br/>skill/dnd/AI編集/dataノード"]
  P5 --> P10
  P9 --> P10
  P3 --> P11P["Phase 11-pre<br/>ノート/CSVエディタ<br/>Yjs・DuckDB"]
  P10A -.->|csvワークフロー公開 11P.9| P11P
  P11P --> P11["Phase 11<br/>スライド自前＋Office統合<br/>GrapesJS/Yjs・Collabora"]
  P8 --> P12["Phase 12<br/>SaaSアルファ運用<br/>管理2枚/フィードバック/IaC"]
  P9 --> P15A["Phase 15.1-15.3<br/>構造化データ再基盤化<br/>pivot索引/識別子/クエリIR"]
  P15A --> P15B["Phase 15.4-15.8<br/>Teable/Lists 級の表体験<br/>リンク・数式/ビュー/SSE/各面公開"]
  P10 --> P15B
  P6 --> P15B
  P11P --> P15B
  P15A -->|アルファ前必須| ALPHA["★プライベートアルファ"]
  P10 --> ALPHA
  P11 --> ALPHA
  P12 --> ALPHA
  ALPHA --> P13["Phase 13<br/>HTMLページ/サイト公開<br/>アーティファクト/CMS/フォーム"]
  ALPHA --> P14["Phase 14<br/>職員間メッセージ<br/>チャンネル/DM"]
  P3 -.->|content blocks/配信/agent-core| P14
  P2 -.->|全文検索の二段authz| P14
  P11 -.->|collab/砂箱の流用| P13
  P9 -.->|B1匿名配信の型| P13
  P0 -.->|並行| SK["llm-gateway 外部クライアント<br/>（skillex m2m）"]
  P8 -.->|将来オプション| CELL["専用ストア cell<br/>専用環境契約向け"]
```

> **SaaS を優先ターゲットとする**（requirements §1.1）。**SaaS トポロジ（shiki の SaaS コントロールプレーン＋フルプールのデータプレーン・design §4.1・§4.1.1）と `tenant_id` を Phase 0 の歩く骨格から前提**にし、クラウド向けトレイト実装（GCS/Cloud SQL/Vertex 等）は各フェーズで該当機能を作る都度に実装する（旧 Phase 8「クラウド対応」を解体し各フェーズへ溶かした）。オンプレ版は同一コードベースをトレイト差し替え＋デプロイ構成で吸収する従ターゲット。フルプールは SAAS.5 で既定トポロジとして達成済みで、専用ストア（cell）は専用環境契約向けの将来オプションとして残す（プール分割などの将来項目は下の「並行 / 将来トラック」）。
>
> 📌 **テナンシー方式の正本化（2026-07）**: データプレーンは**フルプール（全テナント共有ストア＋`tenant_id` 論理分離）が既定**であり、**顧客ごと専用ストア（cell）は専用環境契約向けの将来オプション**へ降格した。実装（全テーブル `tenant_id`・FGA 識別子名前空間化・Qdrant 単一 collection・プール型 Redis）は当初からフルプールで、requirements/roadmap 側の「cell 隔離が正」という記述が実装と乖離していたため本改訂で統一した。**この前提は「テナント数に比例して物理オブジェクト（索引・テーブル）が増える設計を禁じる」という制約を全フェーズに課す**（→ Phase 15）。スケール戦略は [data-platform.md §12](./data-platform.md)。

---

## Phase 0 — 歩く骨格（Walking Skeleton）
**目的**: トレイト境界・**SaaS トポロジ**・配布形態を最初に通す。
- モノレポ／Rustワークスペース、axum、Postgres、Next.js。
- Keycloak（OIDCログイン）、OpenFGA（authz）配線、認証付きエンドポイント1本をE2E。
- **認証は BFF + オパークセッション Cookie**（Redis セッションストア。Task 0.11/#55）。ブラウザにトークンを置かない。
- **SaaS トポロジを前提**: shiki の SaaS コントロールプレーン（Keycloak/テナント）＋**フルプールのデータプレーン**（全テナント共有ストア＋`tenant_id` 論理分離・design §4.1）。ローカル開発は compose、優先デプロイ先はクラウド（GCP）。
- OTel計装の土台、`docker compose` 一発起動。
- 認可コンテキスト（**principal + org + `tenant_id`**）を最初から導入（SaaS マルチテナントを day-1 前提・後付けで隔離境界を壊さない）。
- **成果物**: ログインして認可された空のアプリが起動する（SaaS トポロジで `tenant_id` スコープが通っている）。

## Phase 1 — ストレージ
**依存**: Phase 0。
- StorageService（S3 互換ストア RustFS＋メタPostgres＋OpenFGA権限、単一チョークポイント）。
- Drive風UI（アップロード/閲覧/フォルダ・ファイル共有）、バージョニング、コンテンツアドレッシング。
- 書込イベント発行（後段RAGのトリガ）。
- **成果物**: 権限付きでファイル/フォルダを操作・共有できる。

## Phase 2 — RAG（インジェスト＋検索）
**依存**: Phase 1。
- `ingestion-worker`（Docling／日本語OCR）、ジョブキュー（自作 `crates/jobq`・vanilla Postgres）。
- Qdrant＋Tantivy/Lindera、Ruri埋め込み、reranker。
- permission-aware 二段フィルタ（pre+post）、引用チャンクの監査記録。
- **成果物**: API で「権限を守った引用付き検索」が返る。
- **前倒しオプション**: 高品質パース（Docling）を後回しにして簡易パース＋権限フィルタ先行→ Phase 3 を前倒し。

## Phase 3 — チャット＋RAG ★最初のデモ可能な製品
**依存**: Phase 2。
- チャットドメイン（thread / content blocks / JSONB）。
- llm-gateway（vLLM＋外部API）、agent-core 制約版（doc_search ツール）。
- SSEストリーミング、引用表示、Langfuse、スレッド共有（ReBAC）。
- **成果物**: 権限を守ったRAGチャットが動く（第一の縦スライス完成）。

## Phase 4 — サンドボックス＋コードインタプリタ
**依存**: Phase 3。
- sandbox-orchestrator（Firecracker/gVisor、温機プール、egress遮断+allowlist、ツールRPC）。
- FUSEでStorageServiceをマウント。
- チャットの code_interpreter ツール（制約インスタンス）。
- **成果物**: チャットでコード実行できる／サンドボックス基盤が稼働。

## Phase 5 — 自律エージェント
**依存**: Phase 4。
- フルツールの agent-core をサンドボックス内でFUSEストレージ上に展開、長ホライズン。
- ①コード実行 ②ファイルCRUD ③任意コマンド。書込はイベント経由で自動再索引。
- **成果物**: Claude Code 級エージェントがストレージ上で自律動作。

## Phase 6 — generative UI ＋ skill ＋ ミニアプリ
**依存**: Phase 3 ＋ **Phase 10 Stage A（前倒し・#121。workflow-engine・script-runtime・secrets・artifact共通基盤）**。
6.5（宣言的バックエンド束縛）・6.10（ミニアプリ実行）が workflow-engine の対話トリガ起動へ直接依存するため、
Stage A 完了前に本フェーズへ着手する場合はこの2タスクを後回しにする。
- 宣言的コンポーネント・カタログ＋レンダラ（2026-10・#604 で回答の本文の図ブロック（Yui）に置き換え、カタログは撤去）。
- skill（旧 prompt template を統合: SKILL.md相当の指示文＋知識スコープ／許可ツール／モデル既定／few-shot＋
  任意script。shiki script(`.shiki`)/shell script(`.sh`)のどちらも可）。
- ミニアプリ（skill＋画面＋ワークフロー。画面は #604 で Yui を含む Markdown に）をアーティファクト化、ReBAC共有。宣言的バックエンド束縛は
  workflow-engine 対話トリガ起動も含む。**テーブル（構造化データ）を含む完全な定義は Phase 9 合流後、
  [miniapp-platform.md §6](./miniapp-platform.md) が正本**。
- **成果物**: ロール共有可能な社内ミニアプリが増殖し始める。

## Phase 7 — 資料作成 v1
**依存**: Phase 3（生成）／Phase 5（エージェント連携でより強力）。
- ライブラリ生成（xlsx=Rust、docx/pptx=Python worker）、ひな型穴埋め。
- **成果物**: パワポ/ワード/エクセルを生成しストレージ保存。

## Phase 8 — エンプラ硬化
**依存**: Phase 3 以降随時。
- 監査ダッシュボード、アカウント/管理画面、監視整備。
- **オンプレ版の硬化**: 同一コードベースのトレイト差し替え（RustFS/vLLM 等）＋ k8s 化、受注用 HW サイジング表、エアギャップ縮退（PIT-29）の検証。
  ※ **クラウド向けトレイト実装（GCS/Cloud SQL/Vertex）は本フェーズに集約せず、各フェーズで該当機能を作る都度に実装する**（SaaS が優先ターゲットのため）。
- **成果物**: SaaS（フルプール＋テナント論理プロビジョニング）が本番運用可能で、オンプレ版も同一成果物として運用可能。

**設計先行の追加トラック**: [Connect / Ops（CO）](./roadmap/parallel-tracks.md#connect-ops-track)。
Connectの業務接続とOpsのオンプレ運用管理を分離し、Phase 8.5/8.10〜8.12等を再利用する。
[Desktop（DT）](./roadmap/parallel-tracks.md#desktop-track)はWindows / macOSアプリで、COの接続部品（Outpost）を共有する。
文書整備のみで各機能/既存Phaseの完了にはせず、SaaS優先や他トラックの順序を変更しない。

## Phase 9 — ミニアプリ／業務アプリ基盤
**依存**: Phase 6（A=宣言的）。
- 二層モデル B（コードベース・ミニアプリ）＝out-of-trust 隔離実行（B1別オリジン+CSP／B2サンドボックス）。
- **公開APIゲートウェイ(BFF)** が唯一の入口・能力面再公開、ユーザー委譲OAuth2(PKCE)＋Keycloak再利用、**二重ゲート（スコープ ∩ ユーザーReBAC）**。
- **構造化データサービス**（record JSONB＋スキーマレジストリ＋行authz述語）＋**FSMガード**（Task 9.10 改訂:
  旧「軽量FSMエンジン」→ data の宣言的ガードに縮退。副作用は Phase 10 の workflow-engine へ委譲）。
- ミニアプリ内AI（llm.invoke／agent.invoke）、マニフェスト/レジストリ/同意インストール、SDK＋CLI。
- **成果物**: 構造化データ＋承認フロー＋AIを持つ業務アプリを、内部APIをセキュアに叩く形で実装・簡単デプロイできる。

## Phase 10 — ワークフロー基盤（engine・shiki script・skill・secrets）
**依存**: Stage B は Phase 9（data/ゲートウェイ/レジストリ）・Phase 5（agent.invoke フルツール）。詳細: [phase-10.md](./roadmap/phase-10.md)

> 📌 **部分前倒し（2026-07-07 決定・#121）**: 詳細設計（[docs/workflow/](./workflow/README.md)・#119）完了を受け、
> **Stage A（エンジン核心: 10.0 durable 切り出し・IR/検証・run/step・トリガ・委譲コア・制御/能力ノード・
> script-runtime・script→workflow.start・secrets・http.request）を Phase 5〜9 と並走で前倒し着手**する。
> 前提は **6.1（artifact 共通枠）の先行実施＋outbox の per-consumer fan-out 化（P10-A0）**。
> skill・dnd/AI 編集・実行履歴 UI・data 系ノードは Stage B（Phase 6/9 合流後）。
> Stage 分割・実行順・DoD は [phase-10.md](./roadmap/phase-10.md) 冒頭の節が正。
- **workflow-engine**（自作 Durable Execution・IR=JSON DAG・トリガ/リトライ/fan-out/concurrency/rate limit/実行履歴）。
- 実行主体モデル（対話=本人∩スコープ／スケジュール・イベント=専用プリンシパル＋明示委譲・fail-closed 停止）。
- **script-runtime**（swc＋wasmtime/QuickJS）・**skill＆スキルストア**・**シークレット管理**（宛先束縛・KeyProvider）。
- dnd エディタ＋AI 編集（IR 生成）＋実行履歴 UI。
- **成果物**: スケジュール/イベント/対話トリガの業務自動化が、権限委譲・監査・リトライ付きで動く（正本: [miniapp-platform.md](./miniapp-platform.md)）。

## Phase 11-pre — ノート（md）／CSV エディタ
**依存**: Phase 3（チャット・AI 編集ツール）・Phase 1（ストレージ）。埋め込み/ツール公開は Phase 6/9/10 の成果を再利用。詳細: [phase-11-pre.md](./roadmap/phase-11-pre.md)
- **ノート**: Yjs/yrs 共同編集基盤＋ TipTap WYSIWYG（真実=Yjs・md=シリアライズ・スラッシュコマンド・
  frontmatter メタデータ・AI は共同編集参加者=直接適用既定）。ノートページ×チャット分割ビュー（note_ref カード）。
  埋め込みは検証済みシキコンポーネント／別オリジン iframe／ドライブ参照のみ（生 HTML/JSX は実行しない）。
- **CSV**: ファイルが真実（ファイル単位 ReBAC）。`crates/tabular` クエリサービス（隔離 DuckDB・RO SQL・
  ページング=無限スクロール）＋グリッドエディタ（パッチ編集・楽観ロック）。csv.query/patch/write を
  エージェントとワークフローに公開。BI（チャート・ダッシュボード）・JSX サンドボックス実行・Notion 型プロパティ DB は将来イシュー
  （複数 CSV の JOIN は #1037 で先行実装）。
- **成果物**: ノートの共同編集＋AI 編集、CSV のグリッド編集＋SQL 分析が動き、チャット/ワークフローから同じ能力を使える。

## Phase 11 — スライド（自前）＋ Office 統合（Collabora）
**依存**: Phase 11-pre（collab 基盤・下書きフロー）・Phase 1（ストレージ）・Phase 2（RAG 還流）・Phase 9（B1 砂箱）。詳細: [phase-11.md](./roadmap/phase-11.md)
- **スライド自前実装**（GrapesJS 砂箱＋Yjs 共同編集・AI も参加者・pptx ネイティブエクスポート必須・design §4.8.3）。
  チャット「パワポを作成して」→スライド下書き・「表を作成して」→CSV 下書き（下書き確定型）。
- **選択→AI 指示**（ノート/CSV/スライドの3エディタ共通 SelectionContext）。
- **Collabora Online 統合**（ソース自前ビルド・OfficeSuite トレイト・WOPI ホスト=StorageService クライアント・
  共同編集は内蔵委任・AI は非ロック時ファイルレベル編集／ロック中は提案バージョン）。
- スプレッドシート×shiki script はスコープ外に据え置き（将来イシュー）。
- **成果物**: スライドの生成→共同編集→pptx 出力と、Office 文書の共同編集＋AI 編集が動き、
  保存が StorageService→RAG に還流する。

## Phase 12 — SaaS アルファ運用（管理・フィードバック・IaC・消去/DR）
**依存**: Phase 8（エンプラ硬化）・SAAS.3/4（課金・クォータ）。詳細: [phase-12.md](./roadmap/phase-12.md)
- 顧客管理者ダッシュボード完成（モデルカタログ/予算・同意/委譲棚卸し・監査エクスポート・Stripe ポータル）。
- **ベンダーコンソール**（テナントライフサイクル・機能フラグ・集約使用量/SLO・break-glass）。
- 追加提案 #1251: 不具合報告の基盤→GitHub配送→手動画面→help-first AI→保持/監視の5 PR。優先度・日程は未変更。
- フィードバック（二段同意）・ヘルプ（`help/`→UI＋shiki-help RAG スコープ）。
- IaC（OpenTofu＝共有プール基盤・テナントは論理プロビジョニングを自動化）・テナント消去機構・バックアップ/DR（整合スナップショット）・API レート制限。
- **成果物**: プライベートアルファを顧客に配れる運用体制（契約→プロビジョニング→サポート→解約消去が回る）。

---

> **プライベートアルファ = Phase 0〜12 ＋ Phase 15.1〜15.3 ＋ SAAS.1〜4 の完成形**（requirements §1.1 のリリース定義）。
> Phase 13・14 と Phase 15.4 以降はポストアルファ（15.4 以降はアルファと並走可）。

---

## Phase 13 — HTML ページ／サイト公開（ポストアルファ）
**依存**: Phase 11（collab 基盤・GrapesJS 砂箱・下書き確定型）・Phase 9（B1 匿名配信の型）・
Phase 10（ワークフロートリガ）・Phase 8/12（インフラ・IaC）。詳細: [phase-13.md](./roadmap/phase-13.md)
- **アーティファクト**（AI が資料を HTML で組む・`.page` ＝ Yjs collab ドキュメント・3タブエディタ・design §4.13）。
- **サイト公開**: 匿名配信は app-gateway 第4リスナで **`AuthContext` を作らず FGA を通さない**。
  サイトごとのサブドメインでオリジンを分離し、**インデックスは既定 noindex**（二重ゲート）。
- **フォーム**（生 HTML の `<form>`＋埋込タグ・蓄積は `data_table`・送信でワークフロー起動。
  加えて Google フォーム型ビルダーと、埋め込みとは別の**単独ページを AI でデザイン**する面。
  受付・埋め込みは Stage 3（#436）、ビルダー実装を同 Stage に含めるかは未決・[phase-13.md](./roadmap/phase-13.md)）と
  **CMS**（ノートコレクション→テンプレート適用→ビルド時生成）。
- 自前 CDN のアニメーション CSS ライブラリ、A/B テスト（cookie なし割当）、`site_event` 計測、独自ドメイン。
- **成果物**: 資料を HTML で作って社内に配れ、対外サイトを公開してフォームの反響が業務データとして溜まる。
  フォームはビルダーで組み、サイトへの埋め込みでも単独ページ（AI で見た目を調整）でも公開できる。

---

## Phase 14 — 職員間メッセージ（チャンネル／DM・ポストアルファ）
**依存**: Phase 3（content blocks・SSE 配信・agent-core）・Phase 2（全文検索の二段 authz）・
Phase 1（ストレージ・ReBAC）・Phase 8（監査）。詳細: [phase-14.md](./roadmap/phase-14.md)
- **人と人が会話する面**。§4.4 のチャット（人と LLM）とは別機能だが、**content blocks・配信・監査・
  ReBAC はすべて既存の枠に載せる**。メッセージ機能のために権限判定を新設しない。
- チャンネル（公開／非公開）・DM（1 対 1）・スレッド返信・リアクション・メンション・未読・リンクのプレビュー。
  **DM は独立テーブルにせず `kind = Dm` のチャンネル**として持ち、3 人以上は非公開チャンネルで作る（design §4.14）。
- **文書共有は `file_ref` のみを持ち本文を複製しない。** 閲覧可否は文書側の ReBAC が毎回決める。
- **発言の検索は RAG と同型の二段 authz。**発言は RAG の索引には入れない。
- **メッセージからの AI 呼出しは照会者の `AuthContext`** で行い、文脈に渡す発言も照会者が読めるものに限る。
  AI は必要に応じてチャットを作って作業を進め、人の承認が要るときはメッセージで照会者に通知する。
- **管理者の閲覧は通常の read 経路に相乗りさせない。** DM は承認レコードのある期間内だけ。
- ✅ OpenFGA `channel` relation schema・DM の閲覧手続・資料のチャンネル共有（`folder` / `file` の viewer に
  `channel#member`）・非公開チャンネルの作成者（組織メンバー全員）は human 決定済み（2026-11・design §4.14）。
- **規模と応答の目安**: 同時接続は登録利用者数と同数（オンプレ構成では 1,000）。
  送信から相手方への表示まで 3 秒以内。
- **成果物**: 職員同士が閉域内で会話でき、その文脈のまま権限を守った AI 照会ができる。
- ✅ **実装完了（2026-11・#1316）**: 14.1〜14.20 を実装した（結合テスト・HTTP 結合テスト・E2E）。資料のチャンネル
  共有と、それを根拠にした公開返信も含む。1,000 接続の計測はドメイン層の配信から読み直しまでで、「送信から表示まで
  3 秒以内」（14.4・14.16）は、Redis・HTTP SSE・BFF・ブラウザを通した計測が済むまで未達として扱う。


## Phase 15 — 構造化データ基盤 v2（Teable / Microsoft Lists 級）
**依存**: Phase 9（data v1）・Phase 10（IR 語彙・ノードカタログ）・Phase 6（genUI 束縛）・Phase 11-pre（グリッド UI 前例）。
詳細: [phase-15.md](./roadmap/phase-15.md) ／ 設計正本: [data-platform.md](./data-platform.md)

> ✅ **状況（2026-10-24）**: **15.0〜15.12 を実装済み**（ブランチ `claude/phase15-data-platform-v2`・受け入れ条件は全項目に根拠つきで
> [phase-15.md](./roadmap/phase-15.md) に記録・性能の実測は [data/benchmarks.md](./data/benchmarks.md)）。実装で変えた設計
> （400 / 422 の書き分け・索引 13 本・テーブルごとの配信ストリーム ほか）は data-platform.md / query-optimizer.md に反映済み。
> 15.8（RAG）はスパイク＋ PoC までで、本番の配線はポストアルファ（[data/rag-integration.md](./data/rag-integration.md) §8）。

> 🔴 **15.1〜15.3（再基盤化）はアルファ前必須**。v1 は索引宣言フィールドごとに `data_record` へ partial 式インデックスを張るため、
> 索引本数が **テナント数 × テーブル数 × 索引列数** で増え、1 行の INSERT で全索引を open する構造になっている。
> **フルプール前提では顧客 20〜50 社で劣化し数百社で停止する**（リリースブロッカー）。
> かつ移行はレコード数に比例するため、**データが小さい今が最安の時機**。15.4 以降はアルファと並走可。

- **物理設計の作り直し**: フィールドごとの式インデックス →**型付き pivot 索引テーブル**
  （Salesforce `MT_Indexes` ／ SharePoint `NameValuePair` と同型）。**索引の物理本数をテナント数・テーブル数から独立させ**、
  ランタイム DDL を完全にゼロにする。`HASH(table_int)` パーティション。
- **識別子 3 層**（id / key / display_name）で**日本語の列名**とゼロコストのリネームを可能にする。
- **クエリ IR 刷新**: AND/OR/NOT 条件木（workflow IR の `Condition` と同語彙）・複数ソート・keyset ページング（OFFSET 廃止）・
  上限付き件数・**自前クエリオプティマイザ**（統計と閲覧者の認可材料からソート駆動／フィルタ駆動／認可駆動を選び、推定が外れたら予算で切り替える・[data/query-optimizer.md](./data/query-optimizer.md)）＋EXPLAIN 回帰の CI ゲート。
- **リンク／ロールアップ／数式**（閉じた AST＋依存 DAG）。計算列の材料化は**参照先の authz 不変性**で決める
  （`Invariant` のみ材料化可。PIT-20 の全面解決）。
- **型付き ViewSpec**（grid/kanban/calendar/gallery）＋フロント一式、**サーバ権威の SSE 差分配信**（CRDT は不採用）、
  **索引の自動昇格**（オンラインバックフィル）。
- **全面公開**: workflow の `data.*` ノード・shiki script の `Shiki.data.*`・generative UI の束縛・chat ツール。
  **単一の `DataQuery` / `ViewSpec` を全面が共有**する。
- **成果物**: 権限を厳密に守ったまま Teable / Microsoft Lists 相当の表体験が動き、同じテーブルを
  ワークフロー・スクリプト・生成 UI・チャットから呼び出しユーザーの権限で操作できる。

---

## 並行 / 将来トラック

| トラック | タイミング | 備考 |
|----------|-----------|------|
| **Phase 10 Stage A（WF エンジン核心 前倒し）** | **完了（2026-07-10・#203〜）**。dnd/AI 編集/実行履歴 UI も完了し、残りは Phase 9 依存分（skill/data 系）のみ | 6.1 先行＋既存基盤のみで Phase 5〜9 と並走。Stage 分割は [phase-10.md](./roadmap/phase-10.md) |
| **llm-gateway 外部クライアント（skillex）** | skillex 側の必要時期に合わせて**並行** | **2026-09-29 に縮小**: ユーザー認証の共有（共有プール）・統一請求・統一管理画面は廃止。残るのは skillex → llm-gateway の m2m（client_credentials・`aud=shiki-llm`）と外部クライアント向け LLM API（[parallel-tracks SK](./roadmap/parallel-tracks.md)） |
| ~~資料作成 v2（ブラウザ内編集）~~ | **Phase 11 に昇格**（2026-07） | V2 トラックは Phase 11（Collabora）へ統合 |
| 専用ストア（cell 隔離）＋テナント単位プール分割 | 専用環境契約 or 数千社規模になったら | **既定はフルプール**（design §4.1・2026-07 正本化で本項と旧「フルプール最適化」項が反転）。数十〜数百社の一次目標は単一プールで充足するため、Phase 15 では**プール解決の継ぎ目とシャード安全の禁止事項の明文化のみ**を行い、実分割・テナント引越ツールは需要発生時に着手する（[data-platform.md §12](./data-platform.md)） |
| ミニアプリ marketplace（第三者公開） | Phase 9 安定後 | 信頼ティアに審査付き第三者枠を追加 |
| 会話ブランチUI | 任意 | 発話の編集による枝の切り替えと「新しいチャットに分岐」は実装済み（#1166）。再生成の枝は未着手（[parallel-tracks.md](./roadmap/parallel-tracks.md) トラックBR） |
| **音声入力（トラックASR）** | Phase 3 の後ならいつでも | マイクの発話を文字にして入力欄へ。認識は `SpeechToText` トレイト裏でオンプレ完結。対話用 GPU に CUDA MPS で同居（GPU 追加なし）。[parallel-tracks.md](./roadmap/parallel-tracks.md) |
| **一太郎（JTD）→ docx 変換（トラックJTD）** | Phase 1・2 の後ならいつでも | 官公庁・学会が現在も配布する `.jtd` を扱う。**Collabora / LibreOffice は JTD を読めない**ため Phase 11 の Office 経路は流用できず、変換器を自前で持つ（所有フォーク `vendor/openjtd`）。原本は保持し docx 派生を rendition として生成、以後は既存 docx 経路に乗せる。[parallel-tracks.md](./roadmap/parallel-tracks.md) / [fork-policy](./jtd/fork-policy.md) |
| **エージェントブラウザ（トラックAB）** | Phase 4・5 の後ならいつでも（設計の決定事項は承認済み・2026-11） | Web ページをたどり・フォームを送り・JS で描画されるページも扱う。既定は JS 非実行の自前テキストエンジン、JS が要るページだけ隔離した Chromium に切り替える（オンプレで軽く動かすため）。PoC まで（2026-11・#1264）。[browser.md](./agent/browser.md) / [parallel-tracks.md](./roadmap/parallel-tracks.md) |

## マイルストーン要約

- **M1（Phase 0–1）**: 認証・権限・ストレージの土台。
- **M2（Phase 2–3）**: ★permission-aware RAG チャット = 最初の顧客価値・デモ可能。
- **M3（Phase 4–5）**: サンドボックス＆自律エージェント = 差別化の核。
- **M4（Phase 6–8）**: ミニアプリ増殖・資料作成・エンプラ硬化 = 製品化（クラウド/SaaS は Phase 0 から前提・各フェーズで実装）。
- **M5（Phase 9）**: ★コードベース業務アプリ基盤（構造化データ＋ワークフロー＋セキュア内部API＋AI）。
- **M6（Phase 10–11）**: ★ワークフロー基盤（n8n 相当）＋エディタ（ノート/CSV=11-pre）＋Office 統合 = 業務自動化と文書作成の完成形
  （エンジン核心 Stage A は 2026-07 前倒しで M3 以降と並走・#121）。
- **M6.5（Phase 15.1–15.3）**: 🔴 構造化データの**再基盤化**（pivot 索引・識別子・クエリ IR）。
  フルプールで顧客を載せる前提条件であり、アルファのブロッカー。データが小さいうちに実施する。**実装済み（2026-10-24）**。
- **M7（Phase 12 ＋ Phase 15.1–15.3）**: ★★プライベートアルファ・リリース（運用体制込み）。
- **M8（Phase 13–14・ポストアルファ）**: HTML ページ／サイト公開と、職員間メッセージ。
  閉域構成では外部のチャットツール・音声入力を併用できないため、この2つは優先度が上がる。
- **M9（Phase 15.4–15.8）**: Teable / Microsoft Lists 級の表体験（リンク・数式・ビュー・リアルタイム・全面公開）。
  アルファと並走。**実装済み（2026-10-24・15.8 はスパイク＋ PoC まで）**。
