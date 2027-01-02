# 認可・ReBAC 実装ガイド（新規メンバー向け）

> 対象: 新しくアサインされたエンジニアで、**OpenFGA の概要は知っているが実務で扱うのは初めて**の人。
> このドキュメントは shiki-platform の認可（AuthZ）と ReBAC（OpenFGA）の仕組み・使い方・規約を
> **実装のコードに紐づけて**解説する。「概念は分かるが、じゃあ実際どこに何を書くのか」を埋めるのが狙い。
>
> 正本（迷ったら必ずこちらが正）:
> - 設計: [`docs/design.md`](../design.md) §4.1（認証・認可）／§4.2（ストレージ）／§4.3（RAG）
> - 概念入門（前提知識ゼロから）: [`docs/guides/mini-app-onboarding.md`](../guides/mini-app-onboarding.md) §2
> - 不変条件チェックリスト: `architecture-invariants` スキル
> - 落とし穴: [`docs/design-caveats.md`](../design-caveats.md)（PIT-1〜PIT-30）
>
> ⚠️ この資料は「実装を読むための地図」です。仕様の最終判断は上の正本とコードを見てください。
> 本文中の `path:line` はコードの位置。ソースジャンプに使ってください。

---

## 0. 30 秒サマリ

- **認可は OpenFGA（ReBAC）に一本化**する。「この人はこれを触れるか?」は最終的に必ず 1 つの問い
  `AuthzClient::check(subject, relation, object)` に帰着する。個別ハンドラに `if user.role == ...` を書かない。
- タプルは `object#relation@subject` の 3 つ組。例: `file:acme|123#viewer@user:acme|alice`
  =「alice は file 123 の viewer」。
- **識別子は必ず tenant 名前空間化**される: `<type>:<tenant_id>|<local_id>`。生の文字列を組む経路は
  `AuthContext::ns()`（`authz::Namespace`）に一本化され、**テナント越境は型レベルで不能**。
- **全データアクセスは `AuthContext`（principal + org + tenant_id）を受け取る**。アンビエント権限（暗黙のグローバル権限）は持たない。
- **RAG は二段 authz**（pre-filter ＋ post-filter）。片方が壊れても権限を守る、この製品の心臓部。
- 認可語彙（type 名・relation 名）は **Rust enum が単一ソース**。手書き文字列を作らない（`authz::vocab`）。

覚え方: **単一チョークポイント（AuthzClient）／アンビエント権限なし（AuthContext）／越境不能（Namespace）／二段 authz（RAG）**。この 4 つが柱。

---

## 1. 全体像 — 認証と認可は別物、認可は 1 経路に集約

まず用語。混同しやすいので最初に固定する。

- **認証 (AuthN)** = 「**あなたは誰か?**」。Keycloak（OIDC）が担う。結果は `Principal`（誰・どのテナント・どのグループ）。
- **認可 (AuthZ)** = 「**あなたはこれをしてよいか?**」。OpenFGA（ReBAC）が担う。結果は `check → bool`。

リクエストが入ってから認可判定に至るまでの流れ:

```mermaid
flowchart LR
  browser([ブラウザ]) -->|Cookie<br/>不透明セッション| mw[require_session<br/>middleware]
  mw -->|Redis| sess[(SessionStore)]
  sess -->|Principal| mw
  mw -->|"Principal + TenantId を<br/>request extension に載せる"| ext[AuthContextExt<br/>extractor]
  ext -->|"AuthContext { principal, org, tenant_id }"| handler[各ハンドラ]
  handler -->|"サービス経由でのみ"| svc[StorageService / RAG /<br/>chat / artifact / secret]
  svc -->|"check / write_tuple / list_objects"| authz[[AuthzClient<br/>単一チョークポイント]]
  authz -->|HTTP| fga[(OpenFGA)]
```

ポイントは 2 つ:

1. **AuthN（Keycloak/セッション）と AuthZ（OpenFGA）は完全に分離**している。認証は「誰か」を確定するだけ。
   「何を触れるか」は必ず OpenFGA に問う。セッションを消しても個別ファイルの共有解除にはならない（それは OpenFGA のタプル剥奪）。
2. **アプリのどのコードも OpenFGA を直叩きしない**。必ず `AuthzClient` トレイト（`crates/authz/src/client.rs:47`）経由。
   これが「単一チョークポイント」= 認可・監査・イベントをそこ 1 か所で担保する不変条件。

---

## 2. ReBAC のおさらい（この製品版）

ReBAC = Relationship-Based Access Control。「関係（タプル）」を積み上げ、**継承・グループ・個別共有をグラフの到達可能性**として判定する。

タプルの形（OpenFGA 共通）:

```text
  <object>          #  <relation>  @  <subject>
  file:acme|123        viewer          user:acme|alice
  └ 誰に対する権限か     └ どんな権限    └ 誰が持つか
```

`check(user:acme|alice, viewer, file:acme|123)` は「alice→file123 に viewer で到達できるか」をグラフ探索する。
直接タプルが無くても、**親フォルダの viewer**や**所属ロール経由**で到達できれば `allowed=true` になる。ここが RBAC との決定的な違い。

### なぜ ReBAC なのか

- **フォルダ継承**（親フォルダの権限が子に効く）、**ロール階層**（営業部 ⊇ 営業1課）、**個別共有**（この 1 ファイルだけ渡す）を
  すべて同じ「タプル＋到達可能性」で自然に表現できる。
- RBAC の「ロール × 権限」表をコアにすると、階層と個別共有でロールが組合せ爆発する（design.md §4.1）。
- **可読性判定が単一のクエリに帰着**する。ファイル共有 UI も permission-aware RAG も、同じ `check` / `list_objects` を使う。

---

## 3. 認可モデル全体図（型と relation のカタログ）

正本は 2 ファイル。**必ず両方を同期**させる（乖離すると CI が落ちる・後述 §14）:

- `crates/authz/model/authorization-model.fga` … 人がレビューする DSL（可読用）
- `crates/authz/model/authorization-model.json` … 実際に OpenFGA へ投入する JSON（正本）

現在のモデル全体（`.fga` より）:

```mermaid
flowchart TB
  user((user))
  workflow((workflow<br/>実行主体プリンシパル))

  subgraph ORG[組織・ロール]
    organization["organization<br/>・member<br/>・admin"]
    role["role<br/>・member: [user, role#member]"]
    role -->|"member ⊇ 配下role#member<br/>（上方向ロールアップ）"| role
  end

  subgraph TREE["ストレージ folder / file（owner/editor/viewer は同一・ツリー継承あり）"]
    folder["folder<br/>owner / editor / viewer / parent"]
    file["file<br/>owner / editor / viewer / parent"]
    folder -->|parent| folder
    file -->|parent| folder
  end

  subgraph FLAT[非階層・作成者owner ＋ 明示共有のみ]
    thread["thread<br/>owner⊇editor⊇commenter⊇viewer"]
    artifact["artifact<br/>owner⊇editor⊇viewer"]
    secret["secret<br/>owner⊇can_use（write-only/use-only）"]
  end

  %% --- 誰が subject（権限の持ち主）になれるか。正確な受理型は下表が正 ---
  user -.->|member| role

  %% ストレージ: folder / file は同一 relation。user・role#member・workflow が subject
  user -.->|"owner / editor / viewer"| TREE
  role -.->|"editor / viewer"| TREE
  workflow -.->|"owner / editor / viewer"| TREE

  %% thread: workflow は subject にならない（owner は user のみ）
  user -.->|"owner / editor / commenter / viewer"| thread
  role -.->|"editor / commenter / viewer"| thread

  %% artifact: owner は user のみ・editor/viewer に workflow も
  user -.->|"owner / editor / viewer"| artifact
  role -.->|"editor / viewer"| artifact
  workflow -.->|"editor / viewer"| artifact

  %% secret: owner は user のみ・can_use に role#member/workflow も
  user -.->|"owner / can_use"| secret
  role -.->|can_use| secret
  workflow -.->|can_use| secret
```

> 図の `user` / `role` / `workflow` は **subject（権限を持つ側）**。`role` から出るエッジは正確には
> **`role#member`**（そのロールのメンバー集合を共有先にする意味）。`folder` と `file` は relation 定義が
> **完全に同一**なので TREE 内でまとめている（どちらも owner/editor/viewer を user・role#member・workflow が持てる）。
> **owner に `role#member` は付かない**（owner の横展開防止）。`workflow` は thread の subject にならない。
> 各オブジェクトが実際に受理する subject 型の正確な一覧は、直下の表を正とする。

### 型（ObjectType）と relation（Relation）の一覧

いずれも `crates/authz/src/vocab.rs` の Rust enum が**単一ソース**。ここに無い名前は存在しない（タイポは compile/検証時に弾かれる）。

| ObjectType | relation | 継承・含意 | 共有語彙（誰を付与できるか） |
|---|---|---|---|
| `organization` | `member` / `admin` / `audit_viewer` | —（admin・audit_viewer は互いにも、member・各オブジェクトの relation も**含意しない**） | `[user]` |
| `role` | `member` | `member ⊇ 配下 role#member`（上方向） | `[user, role#member]` |
| `folder` | `parent` / `owner` / `editor` / `viewer` | `owner⊆editor⊆viewer`、`editor/viewer from parent` | owner=`[user, workflow]`、editor/viewer=`[user, role#member, workflow]` |
| `file` | `parent` / `owner` / `editor` / `viewer` | folder と同じ（parent は folder のみ） | 同上 |
| `thread` | `owner` / `editor` / `commenter` / `viewer` | `owner⊇editor⊇commenter⊇viewer`（階層なし） | owner=`[user]`、他=`[user, role#member]` |
| `artifact` | `owner` / `editor` / `viewer` | `owner⊇editor⊇viewer`（階層なし） | owner=`[user]`、他=`[user, role#member, workflow]` |
| `secret` | `owner` / `can_use` | `owner⊇can_use`（**viewer 無し**＝平文読み返し不可） | owner=`[user]`、can_use=`[user, role#member, workflow]` |
| `workflow` | （relation なし） | subject 専用型（schedule/event run の実行主体） | — |

設計上の約束（コードのコメントに根拠あり）:

- **owner に `role#member` を付与しない**（全型）。owner は「横展開の起点」なので、グループに渡すと
  そのメンバー全員が owner になってしまう。共有語彙（`ShareRole`）は viewer/editor（thread は +commenter）に限る（`model.fga:37-38, 57`）。
- **owner に `workflow` を許すのは folder/file だけ**。workflow プリンシパルは `for_workflow` ＋ storage 作成経路で
  ストレージオブジェクトを**自分で作成**でき、そのとき作成者として owner タプルを持つ（`ctx.subject()` が `workflow:...`）。
  一方 **thread/artifact/secret の owner は `[user]` のみ**（実行主体を owner にしない）。表の「共有語彙」列が正確な受理型。
- **secret に viewer 系は無い**。write-only / use-only。`can_use` は「解決して使える」であって**平文の読み返しではない**
  （`vocab.rs:30-31`, `secret` の doc）。
- **workflow は subject 専用型**。オブジェクトとして relation を持たない。委譲タプルの右辺（誰が持つか）にだけ現れる（§11）。
- **`organization#admin` は閲覧権に連鎖しない**（PIT-65）。管理コンソールの API（`/org-admin/*`・ルート表の
  `AccessPolicy::OrgAdmin`）を通すためだけの relation で、どのオブジェクトの `viewer` 等にも `from` で繋がない。
  管理者でも中身の読み取りは各チョークポイントの ReBAC が通常どおり判定する（#553）。
- **`organization#audit_viewer` も閲覧権に連鎖しない**（PIT-65）。監査ログの API（`/org-audit/*`・ルート表の
  `AccessPolicy::OrgAuditor`）を通すためだけの relation で、admin とも独立（管理者でない監査担当者を置ける・
  管理者でも付与されなければ読めない）。監査ログは行の ID・判定・metadata を返すだけで、ファイルや会話の中身は
  通常の ReBAC でしか開けない（#634）。

---

## 4. authz crate の構造

`crates/authz` が認可のすべて。アプリ（storage/rag/chat/api…）はこの crate の**公開トレイトと型だけ**に依存する。

```mermaid
flowchart TB
  subgraph app[アプリ層 storage / rag / chat / artifact / secret / api]
    direction LR
    a1[各サービス]
  end
  subgraph authz[crates/authz]
    trait["AuthzClient トレイト<br/>（client.rs）= チョークポイント"]
    vocab["vocab.rs<br/>ObjectType / Relation enum<br/>（単一ソース・TS 型も生成）"]
    object["object.rs<br/>FgaObject / Subject / Namespace<br/>（識別子の型安全ラッパ）"]
    context["context.rs<br/>AuthContext / Principal"]
    ident["ident.rs<br/>識別子の文字ポリシー検証"]
    impl["OpenFgaClient（client.rs）"]
    http["FgaHttp（fga_http.rs）<br/>OpenFGA HTTP 直叩き"]
    model["model.rs<br/>store/model の冪等ロード"]
  end
  a1 -->|"dyn AuthzClient"| trait
  a1 --> vocab
  a1 --> object
  a1 --> context
  trait -.実装.- impl
  impl --> http
  impl --> model
  context --> object
  object --> vocab
  object --> ident
  http --> fga[(OpenFGA)]
```

役割分担:

- **`AuthzClient` トレイト**（`client.rs:47`）: アプリが依存する唯一の口。`check` / `write_tuple` / `delete_tuple` /
  `read_tuples` / `list_objects` / `delete_object_tuples` / `read_subject_objects`。アプリは具象 `OpenFgaClient` ではなく
  `Arc<dyn AuthzClient>` に依存する（テストでモック差し替え可能・cloud/onprem 差をトレイト裏に閉じる）。
- **`vocab.rs`**: `ObjectType` / `Relation` の enum。`#[derive(TS)]` で TypeScript 型も生成し、フロント/ミニアプリと
  同じ閉じた集合を共有する。`Relation::parse`（`vocab.rs:52`）は未知の relation を fail-closed で `None` にする。
- **`object.rs`**: `FgaObject`（`type:id`）と `Subject`、そして tenant 名前空間化の要 `Namespace`（§5）。
- **`context.rs`**: `AuthContext` / `Principal`（§6）。
- **`fga_http.rs`**: OpenFGA の HTTP API を叩く低レベル実装（公式 SDK 不使用）。冪等化のロジック（`ensure_ok_idempotent`）もここ。
- **`model.rs`**: 起動時に store と authorization model を**冪等**にロード（`ensure_store_and_model`）。model は
  イミュータブル追記なので、意味的に同じなら書き込まずに再利用する（`model.rs:30`）。

---

## 5. 識別子とテナント名前空間化（SAAS.1）— これが越境を止める要

SaaS は**全テナント共有の単一 OpenFGA ストア**を使う。テナント分離は「識別子に tenant を織り込む」ことで担保する。

```text
  folder:acme|123          ← tenant "acme" の folder 123
         └──┬──┘
       tenant_id | local_id     区切りは '|' = authz::TENANT_SEP
```

これを**構造的に強制**するのが `Namespace`（`object.rs:96`）。

```mermaid
flowchart LR
  ctx["AuthContext { tenant_id: acme }"] -->|"ns()"| ns["Namespace('acme')"]
  ns -->|"ns.folder('123')"| obj["FgaObject<br/>folder:acme|123"]
  ns -->|"ns.user('alice')"| subj["Subject<br/>user:acme|alice"]
  ns -->|"ns.role_member('sales')"| rm["Subject<br/>role:acme|sales#member"]
  raw["生の folder(id) / user(id)"] -.->|"pub(crate) で封印<br/>アプリからは呼べない"| x((✗))
```

なぜこれで越境が止まるのか:

- `FgaObject::new` や `Subject::user` の**生コンストラクタは `pub(crate)`**（`object.rs:33, 221`）。
  アプリ層（storage/api…）はこれらを直接呼べない。
- 識別子を作る唯一の入口が `AuthContext::ns()`（`context.rs:76`）。ここは必ず `self.tenant_id` で名前空間化する。
  → **tenant を渡さずに識別子を組むことが型レベルで不可能**。acme のコンテキストからは `folder:beta|...` を組めない。
- FGA から読み戻す側も対称的に守る: `strip_object_id`（`object.rs:237`）は自 tenant プレフィクスに一致しなければ `None`。
  他テナントのオブジェクトが混ざっても防御的に除外される。

> **例外（背景ジョブ用の入口）**: 「型レベルで越境不能」が成り立つのは **`AuthContext` を持つリクエスト経路**。
> `AuthContext` が無い背景処理には 2 つの `pub` な入口があり、そこでは**呼び出し側が tenant 境界を負う**:
>
> - `Namespace::for_tenant(tenant_id)`（`object.rs:138`）: tenant_id を明示してビルダを得る。委譲チェック・棚卸し
>   （`workflow-engine` の delegation/inventory）など `AuthContext` が無い経路専用。渡す tenant_id は信頼できる源
>   （台帳・キュー行）由来にし、必要なら `validate_tenant_id` を通すこと。
> - `FgaObject::from_qualified(qualified, expected_tenant)`（`object.rs:106`）: 保存済みの**完全修飾識別子**（委譲台帳
>   `workflow_delegation.object_ref` など、一度 `Namespace` を通して生成・保存したもの）を読み戻す専用。
>   形式（`<type>:<tenant>|<local>`）に加え、tenant 部が `expected_tenant`（台帳行の `tenant_id`）と一致することを検証し、
>   崩れ・不一致は `None`（fail-closed。台帳破損・改竄で他テナントの object を指す行を弾く・#813）。**新規の生 id 組み立てには使わない**。
>
> レビュー時の含意: 背景ジョブのコードでは「tenant 越境は型が防ぐ」と思い込まず、これらの入口に渡す文字列の**出所と検証**を確認する。

さらに `tenant_id` と local id の**文字ポリシーを 1 か所に集約**する（`ident.rs`）。区切り文字 `|` や FGA 構造文字
（`: # @`）、パス境界 `/` の混入を fail-closed で弾く。これが分散するとタイポ 1 個で名前空間が壊れる（`ident.rs:1-7`）。

| 関数 | 対象 | 拒否するもの |
|---|---|---|
| `validate_tenant_id`（`ident.rs:48`） | tenant_id | `\| : # @ /`・空白・制御文字・`.` `..` |
| `validate_local_id`（`ident.rs:76`） | 共有先 user/role id 等 | `: # \|`・制御文字（`/` や `@` は AD パス/email 由来で許可） |

> **落とし穴（PIT・#91）**: RAG の `authz_tags` は名前空間化形式（`folder:acme|123`）のまま格納する。
> local に剥がして保存すると「タグから tenant 境界が消え」、pre-filter バグ 1 個で越境する（design.md §4.3）。

---

## 6. AuthContext のライフサイクル

**全データアクセスは `AuthContext` を第一引数で受け取る**（アンビエント権限の禁止）。その中身と作られ方。

```rust
// crates/authz/src/context.rs
pub struct AuthContext {
    pub principal: Principal,   // 誰（OIDC sub 由来 or workflow プリンシパル）
    pub org: String,            // 所属組織（テナント内の最上位スコープ）
    pub tenant_id: String,      // SaaS 隔離境界。new() の必須引数（型レベルで欠落不能）
    pub origin_run: Option<Uuid>, // ワークフローの run の中の操作ならその run（認可には使わない）
}
```

`tenant_id` は `new()` の**必須引数**なので、「tenant_id 無しの AuthContext」はコンパイルできない（`context.rs:52-62`）。

`origin_run` は**認可の判断に使わない**由来の印で、ワークフローの実行時（ノードの実行・委譲元の文脈）だけが
`in_run` で付ける。書込は outbox の consumer 非公開部に載せ、ワークフローの relay が因果の鎖（自分の書込で自分を
起こさない）と `by_workflow` をここから引く。リクエストから組む文脈（下の図）は常に `None` で、要求が運ぶ値
（trace_id など）からは決まらないので、利用者が run を名乗れない（[engine.md](../workflow/engine.md) §5.4・BUG-44）。

### リクエストから AuthContext まで（BFF 方式）

```mermaid
sequenceDiagram
  participant B as ブラウザ
  participant M as require_session<br/>(middleware/session.rs)
  participant R as Redis SessionStore
  participant E as AuthContextExt<br/>(extract/auth_context.rs)
  participant H as ハンドラ

  B->>M: リクエスト（Cookie: 不透明セッション）
  M->>M: decode_session_cookie → (session_id, tenant_id)
  M->>R: sessions.get(tenant_id, session_id)
  R-->>M: SessionRecord { principal, ... }
  M->>M: Cookie tenant と record.tenant_id 一致検証（改竄拒否）
  M->>M: 状態変更系は double-submit CSRF 検証
  M->>M: resolve_org(principal, tenant_id)（/tenants/<tenant>/<org> の org）
  M->>M: req.extensions に Principal・TenantId・OrgId を載せる
  M->>H: next（保護ルートへ）
  H->>E: AuthContextExt を extract
  E-->>H: AuthContext { principal, org, tenant_id }
  H->>H: サービス呼び出し（第一引数に &AuthContext）
```

実装の要点:

- **BFF（Backend-for-Frontend）**: ブラウザには**不透明セッション Cookie だけ**。トークンはブラウザに置かない。
  `Authorization: Bearer` 入口は撤去済み（`middleware/auth.rs:3-6`）。
- middleware（`session.rs:30` の `require_session`）が state を使い、`Principal`・`TenantId`・`OrgId` を
  request extension に載せる（`session.rs:92-95`）。org の解決はテナンシー設定に依存するため、ここで解く。
- **org の解決（`resolve_org`・規則の本体は `authz::org_group`・#811）**: Keycloak group は
  `/tenants/<tenant>/<org>[/<dept>]` に置き、**解決済み tenant_id の配下だけ**を見る（tenant はセグメント単位で比較し、
  `/tenants/acme2/...` は `acme` に一致しない）。テナントルート（`/tenants/<tenant>`）だけでは org にならず、
  自テナント配下の候補が複数ならソートして最小を採る（claim の並び順に依存しない）。該当無しは `default`。
  multi（SaaS）ではテナント無修飾の旧 group（`/acme`）を org にも部署にもしない。single（オンプレ）は
  自テナント配下が無ければ従来の直下 group（`/acme`・`/acme/eng`）を使い、その結果は #811 以前と同じ
  （claim の先頭要素の先頭セグメント・ソートしない。`/tenants` 配下だけは除く）。公開 API ゲートウェイも同じ関数を使う。
- extractor（`auth_context.rs` の `AuthContextExt`）は **state 非依存**で extension を読むだけ。
  「middleware が載せる → extractor が読む」の分業で、AuthContext を経由しないデータアクセスを構造的に書きにくくしている。
- middleware はグループ単位で**一律適用**される。`route_table()`（`server.rs`）の `AccessPolicy`
  （`Public` / `Session` / `OrgAdmin` / `OrgAuditor` / `Provisioner` …）ごとに `route_layer` で付ける。個別ハンドラに認証チェックを散らさない。

### tenant_id の解決 — `authz::TenantSource`（`authz/src/tenancy.rs`）

規則は `authz::TenantSource` に**単一定義**し、内部 API の `resolve_tenant_id`（`extract/auth_context.rs:75`）と
app-gateway の二重ゲートが共有する（入口によって別テナントへ解決される食い違いを作らない・#808）。
設定からの変換は `AuthConfig::tenant_source()` の 1 か所。

```rust
// AuthConfig::tenant_source(): single → Fixed(auth.tenant_id) / multi → Claim
match self {
    // オンプレ/cell: 設定 auth.tenant_id の固定値（既定 "default"）。claim `tenant` は無視
    TenantSource::Fixed(fixed) => non_empty(Some(fixed)).ok_or(EmptyFixed)?,
    // SaaS: claim `tenant` 必須。欠落・空白は fail-closed（呼び出し側で 401）
    TenantSource::Claim => non_empty(claim).ok_or(MissingClaim)?,
};
// 由来を問わず必ず文字ポリシー検証（authz::validate_tenant_id）
validate_tenant_id(tenant_id).map_err(Invalid)?;
```

- **Multi（SaaS）**: JWT の `tenant` claim を使う。無ければ認証を通さない（越境の余地を残さない）。
- **Single（オンプレ/cell）**: 設定の固定値。claim があっても無視し、`tenant_id="default"` 名前空間で一様に動く。
  single では SaaS のテナント作成（`POST /admin/tenants`）を 409 `tenancy_single` で拒否する
  （multi の設定漏れで全テナントが `default` に融合するのを防ぐ・#808）。

### Principal の 2 種別（PrincipalKind）

```rust
pub enum PrincipalKind { User, Workflow }   // context.rs:18
```

- `User` = 対話トリガの本人（OIDC subject）。`subject()` は `user:<tenant>|<id>`。
- `Workflow` = schedule/event run の実行主体（`workflow:<tenant>|<id>`）。委譲タプルの照合に使う（§11）。
  `AuthContext::for_workflow(...)`（`context.rs:93`）で組む。

`AuthContext::subject()`（`context.rs:85`）が kind に応じて正しい subject を返すので、呼び出し側は種別を意識しない。

---

## 7. AuthzClient API リファレンス（実務で使う 7 メソッド）

すべて `crates/authz/src/client.rs:47` のトレイト。アプリはこれだけ使う。

| メソッド | 何をするか | 継承展開 | 主な用途 |
|---|---|---|---|
| `check(subject, relation, object, consistency) -> bool` | 1 件の権限判定 | ○（到達可能性） | 読み書きの許可判定・post-filter |
| `write_tuple(subject, relation, object) -> bool` | タプル付与。**実付与で `true`**、既存 no-op で `false` | — | owner/parent 付与・共有・ロール同期 |
| `delete_tuple(subject, relation, object) -> bool` | タプル剥奪。**実剥奪で `true`**、不在 no-op で `false` | — | 共有解除・move の旧親剥奪 |
| `read_tuples(object, relation?) -> Vec<ReadTupleKey>` | オブジェクトの**直接タプル**列挙 | ✗（直接のみ） | 共有相手一覧（誰に共有したか） |
| `list_objects(subject, relation, object_type) -> Vec<String>` | subject が relation を持つ**実効集合** | ○ | 共有された一覧・RAG pre-filter |
| `read_subject_objects(subject, object_type) -> Vec<String>` | subject が**直接タプル**を持つ object 一覧 | ✗（直接のみ） | ロール同期の差分算出・テナント撤去 |
| `delete_object_tuples(object) -> u32` | オブジェクトの全直接タプル一括剥奪 | — | テナント撤去（SAAS.2）・完全削除・テーブル等の削除（§9.5） |

`read_tuples` と `list_objects` の違いは頻出の混乱ポイント:

- `list_objects`（**継承展開する**）= 「alice が**実際に**読める file 全部」。部署メンバー・親フォルダ経由も含む。**共有された一覧**画面や RAG pre-filter に使う。
- `read_tuples`（**直接タプルのみ**）= 「この file に**直接書かれた**共有タプル」。**誰に共有したか**の管理ビューに使う。継承は見せない。

### 冪等性と bool の意味（重要）

`write_tuple` / `delete_tuple` は**冪等**。既存タプルの再付与、不在タプルの再剥奪は「成功」扱いにする
（`fga_http.rs:404` の `ensure_ok_idempotent`。OpenFGA が 400 で返す "already exists" / "does not exist" を no-op 成功へ変換）。

返す bool は「**実際に ACL を変えたか**」。これを補償ロールバックに使う（§9.5）。冪等 no-op を巻き戻すと既存状態を壊すため、
「実変更したときだけ巻き戻す」の判断材料にする（`client.rs:64-83`）。

### Consistency の使い分け（PIT-11）

```rust
pub enum Consistency { MinimizeLatency, HigherConsistency }   // client.rs:24
```

- `MinimizeLatency`（既定・結果整合・高速）: 通常の書込・管理系の check。多少の反映遅延を許容できる経路。
- `HigherConsistency`（強整合・レイテンシ代償）: **共有解除を即座に反映させたい read**。書込直後の付与/剥奪を確実に見る。

原則: **「読めなくなったことを即座に効かせたい」経路は `HigherConsistency`**。全 check を一律強整合にすると性能が落ちるので、
必要な経路だけ明示する。

| 経路 | Consistency | 理由 |
|---|---|---|
| ストレージ書込/管理系 `require`（`admin.rs:240`） | MinimizeLatency | 反映遅延を許容 |
| ストレージ読取 `require_read`（`admin.rs:280`） | **HigherConsistency** | 共有解除の即時反映（存在秘匿と対） |
| RAG post-filter（`authz_filter.rs:101`） | **HigherConsistency** | 剥奪の即時反映（正しさクリティカル） |
| chat/artifact/secret の `require`（後述） | **HigherConsistency** | 同上 |
| chat 引用の再評価 `can_view_file`（`threads.rs:239`） | MinimizeLatency | 表示フィルタ・大量判定 |
| RAG pre-filter `list_objects`（`fga_http.rs:262`） | HigherConsistency（内部固定） | grant/剥奪の即時反映 |

---

## 8. 型ごとの認可モデル詳細

### 8.1 ストレージ（folder / file）— ツリー継承あり

folder/file は**明示付与（owner/editor/viewer）と親フォルダからの継承のみ**で権限を持つ「厳格モデル」。
「org メンバーだから配下が全部読める」といった自動継承は**入れない**（`model.fga:32-38`）。

```fga
  define parent: [folder]
  define owner:  [user, workflow]
  define editor: [user, role#member, workflow] or owner or editor from parent
  define viewer: [user, role#member, workflow] or editor or viewer from parent
```

含意関係（下ほど弱い。上を持てば下も持つ）: `owner ⊆ editor ⊆ viewer`。
さらに `editor/viewer from parent` = **親フォルダの editor/viewer は子にも効く**。

```mermaid
flowchart TB
  subgraph tree[ツリー継承の例]
    F1["folder:acme|営業部<br/>viewer@role:acme|営業部#member"]
    F2["folder:acme|案件A"]
    Doc["file:acme|見積.xlsx"]
    F1 -->|parent| F2
    F2 -->|parent| Doc
  end
  bob["user:acme|bob<br/>（営業部ロールのメンバー）"]
  bob -.->|"role#member 経由で<br/>営業部の viewer"| F1
  F1 ==>|"viewer from parent<br/>（自動で子へ）"| F2
  F2 ==>|"viewer from parent"| Doc
  note["→ bob は見積.xlsx を viewer で読める。<br/>個別タプルは営業部フォルダに 1 本だけ。"]
```

bob に対する個別タプルは 1 本も無い（営業部フォルダに `role#member` の viewer が 1 本あるだけ）。
継承で末端の file まで到達するので、**共有はフォルダ単位で 1 回**すればよい。

### 8.2 ロール階層 — 上方向ロールアップ

`role` の `member: [user, role#member]` が肝。**配下ロールのメンバーを親ロールに含める**（上方向）。

```text
  role:acme|営業部#member@role:acme|営業1課#member
  = 「営業1課のメンバーは営業部のメンバーでもある」
```

```mermaid
flowchart TB
  alice["user:acme|alice"] -->|member| sec1["role:acme|営業1課"]
  bob["user:acme|bob"] -->|member| sec2["role:acme|営業2課"]
  sec1 -->|"member（#member を親へ）"| dept["role:acme|営業部"]
  sec2 -->|member| dept
  dept -.->|"folder viewer など<br/>営業部に共有すると"| shared[["営業1課・2課の<br/>全員に効く"]]
```

> 注意: これは**上方向**（配下→親）。旧 department 型にあった「上位組織メンバーが自動で全部署メンバーになる」下方向継承は**撤去済み**
> （`model.fga:24-30`）。営業部に共有すれば配下の課に効くが、逆（課に共有しても営業部全体には効かない）は起きない。

### 8.3 非階層型（thread / artifact / secret）— 作成者 owner ＋明示共有のみ

ツリー継承を持たず、`owner` の一直線の含意だけ。

- **thread**（会話・`model.fga:56-65`）: `owner ⊇ editor ⊇ commenter ⊇ viewer`。共有語彙は viewer/commenter/editor。
- **artifact**（バージョン付き共有本文・`model.fga:67-76`）: `owner ⊇ editor ⊇ viewer`。prompt template / UI スペック /
  ミニアプリ / ワークフロー IR / skill / script が同じ枠に乗る。**editor/viewer は workflow subject も受理**（委譲経路）。
- **secret**（`model.fga:78-84`）: `owner ⊇ can_use`。**viewer 系が無い**＝平文の読み返し不可（write-only/use-only）。
  `can_use` = 「解決して使える」。can_use も workflow subject を受理。

どの型も、relation に加えて**行の組織が `ctx.org()` と同じこと**を確かめる（組織はテナントの中の隔離の境界・
design-caveats PIT-45）。OpenFGA の object は組織を持たないので、DB の行で見る。relation が無ければ従来どおり `Forbidden`、
relation があっても組織が違えば `NotFound`。判定は `ChatStore::require_thread`・`ArtifactStore::allows` / `require_relation`・
`SecretStore` の各操作が行うので、ハンドラから `AuthzClient::check` を直接呼んで済ませない。

```mermaid
flowchart LR
  subgraph thread
    to[owner] --> te[editor] --> tc[commenter] --> tv[viewer]
  end
  subgraph artifact
    ao[owner] --> ae[editor] --> av[viewer]
  end
  subgraph secret
    so[owner] --> sc[can_use]
  end
```

---

## 9. ストレージでの使い方（実装の型）

`crates/storage` が「タプルをどう読み書きするか」の最良の教科書。パターンを覚えれば他 crate も同型。

### 9.1 作成時 — owner ＋ parent を書く

フォルダ作成 `create_folder`（`service/folder.rs:19`）/ ファイル確定 `finalize_upload`（`service/finalize.rs:148`）は同型。
**DB commit の前に**タプルを書く:

```rust
let folder_obj = ctx.ns().folder(&folder_id.to_string());
// ① 作成者を owner に
self.authz.write_tuple(&ctx.subject(), Relation::Owner, &folder_obj).await?;
// ② 親フォルダとの parent 結線（親ありのとき）
if let Some(p) = parent_id {
    if let Err(e) = self.authz.write_tuple(
        &Subject::object(&ctx.ns().folder(&p.to_string())),  // 右辺は folder:acme|<parent>
        Relation::Parent,
        &folder_obj,
    ).await {
        // 親付与に失敗したら owner を補償剥奪してから返す
        let _ = self.authz.delete_tuple(&ctx.subject(), Relation::Owner, &folder_obj).await;
        return Err(StorageError::Authz(e));
    }
}
```

- owner タプル: `folder:acme|<id>#owner@user:acme|<uid>`。subject は `ctx.subject()`。
- parent タプル: `folder:acme|<id>#parent@folder:acme|<parent>`。subject は `Subject::object(...)`
  （オブジェクトを subject として参照する結線）。
- 事前認可: 親ありなら親フォルダに `Editor`、ルートなら org に `Member` を要求（`folder.rs:27-53`）。

### 9.2 読み書きの認可 — require / require_read

2 つのヘルパ（`service/admin.rs`）に集約:

```mermaid
flowchart TB
  op[操作] --> kind{読取 or 書込?}
  kind -->|書込・管理| req["require(ctx, relation, obj, ...)<br/>check MinimizeLatency<br/>deny → Forbidden（403）"]
  kind -->|読取 viewer| reqr["require_read(ctx, obj, ...)<br/>check Viewer HigherConsistency<br/>deny → NotFound（404）"]
```

- **`require`**（`admin.rs:229`）: 書込/管理系。deny は監査記録して `Forbidden`。
- **`require_read`**（`admin.rs:270`）: 読取系。deny は**存在秘匿で `NotFound`**。403 と 404 を使い分けて
  「私有ファイルの存在」を漏らさない（P2-6）。強整合で共有解除を即反映。

`list_children` など「子を列挙して 1 件ずつ viewer 判定」する箇所も、すべて `HigherConsistency` で post-filter する
（`read.rs:148`「即時剥奪反映のため強整合」）。

### 9.3 共有 — viewer/editor を付与/剥奪

共有 API（`service/sharing.rs`）。前段で必ず**owner 権限**を要求する（`authorize_share_admin`）。
editor が勝手に再共有する confused-deputy を防ぐため。

**共有は同じ組織の中だけ**（会話・アーティファクト・表も同じ）。付与の前に、相手の人・部署が呼ぶ人の組織の名簿にいるかを
`DirectoryStore::ensure_shareable` で確かめ、いなければ 400 で断ってタプルを書かない。解除は名簿を見ない（名簿から消えた
相手のタプルも外せるように）。名簿にはログインの同期か管理画面で載るので、まだ載っていない人・部署には共有できない。

付与 `share_node` も解除 `unshare_node` も、認可の後は同じ `change_share` を通る（要点だけの抜粋）:

```rust
// StorageService::change_share
run_to_end(async move {                                                  // 別のタスクで最後まで走らせる
    let mut lease = ShareLease::acquire(&db, &ctx, audit.node_id).await?; // 同じノードの付け外しを 1 つずつにする
    let mut changed = None;
    let result = audit
        .apply(lease.conn()?, authz.as_ref(), &ctx, change, &mut changed) // タプル → 写し・監査 → commit
        .await;
    match (&result, changed) {
        // 実際に変えた後で確定に失敗したときだけ戻す（§9.6）
        (Err(_), Some(before)) => audit.undo(lease, &db, authz.as_ref(), &ctx, change, before).await,
        _ => lease.release().await,
    }
    result
})
.await
```

1. **最後まで走らせる**（`run_to_end`）: 呼び出し側が途中で切れても（HTTP の切断・チャットの中止）、区間は別のタスクで
   最後まで走る。タプルだけが変わって監査が無い状態で止まらないようにするため。
   サーバのプロセス自体が落ちたとき（kill・OOM など）は途中で止まり、タプルだけが残りうる。
2. **順番に行う**（`ShareLease`・`service/share_lease.rs`）: 同じノードの付け外しを、DB の**セッション**のロックで 1 つずつにする。
   Tx のロックは文や COMMIT の失敗で外れるので使わない。ロックは戻し（§9.6）が終わるまで持つ。
   ただし、戻す途中で DB の誤りが出ると一度外して取り直すので、その間はほかの付け外しが先に進むことがある。
   テナント撤去とも排他で、撤去が進行中か順番待ちなら `NotFound` で断る。
3. **変えて確定する**（`ShareAudit::apply`）: Tx を開いてノードの行を押さえ、タプルを付ける（`write_tuple`）か外す
   （`delete_tuple`）。続けて DB の写し `node_direct_share` と監査を書き、**同じ Tx で** commit する。写しと監査は片方だけ残らない。
   写しは表示用で、**認可には使わない**（判定は常に OpenFGA）。

- `ShareTarget`（`model.rs`）: `User{id}` → `user:acme|<id>`、`Role{id}` → `role:acme|<id>#member`（部署共有）。
- `ShareRole`（`model.rs`）: `Viewer` / `Editor` のみ（owner/parent/member は共有語彙から除外）。
- 共有相手一覧 `list_shares` は `read_tuples`（直接タプルのみ）で「誰に共有したか」を返す。
- 自分に共有された一覧 `list_shared_with_me`（`shared_list.rs`）は `list_objects`（継承込み実効集合）で引き、
  自テナント分のみ `strip_object_id` で抽出、作成者本人分を除いてページング。
  file か folder の `list_objects` の応答が上限（1,000 件・`authz::visible`）に届いたら実効集合を正にせず、組織・テナントの
  生きている、自分が作っていないノードを新しい順に 200 件ずつ引いて BatchCheck で絞る（`list_objects` が返した分は問い直さない・
  1 回の頼みで問うのは 1,000 問まで）。届いたら見つけた分と続きの位置を返す（**ページが空でも `next_cursor` があれば続きがある**）。
  続きの位置は見えないノードを指しうるので、API がテナントに束縛して暗号化する（読めない位置は `cursor_invalid`・BUG-162）。
- 自分に共有された会話の一覧（`GET /threads/shared-with-me`・`crates/chat/src/store/shared_with_me.rs`・#649）も同じ形で絞る。
  部署・ロールへの共有も含み、自分が持ち主の会話を除く。返す直前にページの会話の viewer・commenter・editor を
  `batch_check`（強整合）の呼び出し 1 回で問い（OpenFGA へは 50 問ずつに分けて送る。1 件につき 3 問なので、既定の 30 件で最大
  2 リクエスト、上限の 100 件で最大 6 リクエスト）、見られない会話を落として、残りに自分の権限（`my_role`）を付ける。続きの位置はテナントと一覧の種類に
  束縛して暗号化する。
- アーティファクトの一覧（`GET /artifacts`）とワークフローの一覧（`GET /workflows`）の共有分も同じ形で絞る
  （`crates/artifact/src/shared.rs`）。どちらも同じ入口（`crates/api/src/routes/artifact_list.rs`）で、先頭のページは所有分と
  共有分を合わせて返し、続きの位置はそれぞれ別に返す。共有分に続きがあれば `shared_next_cursor` を返し、`shared_cursor` に
  渡すと共有分の続きだけを返す（所有分の `before_*` とは同時に使えない・BUG-162・BUG-185）。共有分の位置は、テナントに加えて
  一覧の種類（`kind`。`GET /workflows` は `workflow`・絞らない `GET /artifacts` は無し）にも束縛し、別の種類の一覧に渡すと
  `cursor_invalid`（その位置より新しい共有分を黙って読み飛ばさない）。所有分に続きがあれば `owned_next`
  （`before_updated_at`・`before_id`）を返し、`before_*` に渡すと所有分の続きだけを返す。所有分の位置は自分のものを指すだけ
  なので封をしない。合わせたページの最後の 1 件を所有分の位置に使うと、最後が共有分だったときに、それより新しい所有分を
  読み飛ばす（BUG-185・BUG-186）。

```mermaid
flowchart LR
  subgraph 誰に共有したか
    a["read_tuples(obj)"] --> b["直接タプルのみ<br/>継承展開しない"]
  end
  subgraph 自分に共有された一覧
    c["list_objects(user, viewer, file)"] --> d["継承込み実効集合<br/>部署・親フォルダ経由も"]
  end
```

### 9.4 move/rename — 自ノードの parent だけ張り替える

`update_node`（`service/move_rename.rs`）。過剰権限を生まない順序で行う:

```mermaid
sequenceDiagram
  participant S as StorageService
  participant A as AuthzClient
  participant DB as Postgres
  Note over S: 認可: 対象に Editor、移動先に Editor（or org Member）
  S->>A: ① delete_tuple(旧親, parent, self)  ※commit 前
  S->>DB: closure 張り替え → commit
  alt commit がエラー（確定していないか、確定したが応答だけ失われた）
    S->>DB: 行を FOR SHARE で押さえ、今の親を読む
    S->>A: 今の親（確定していなければ旧親、確定していれば新親）の parent を付け直す（補償・冪等）
    S-->>S: エラー返却（移動が確定しているかは、取得し直して parent_id で確かめる）
  else commit 成功
    S->>DB: 行を FOR SHARE で押さえ、今の親を読む
    S->>A: ② write_tuple(今の親, parent, self)  ※押さえている間に・冪等
  end
```

- 認可は行を押さえる前に済ませ、**押さえた後に、対象・移動先とその祖先の並びが認可した時のままかを確かめる**
  （`service/placement.rs`。論理削除も同じ）。動いていれば何も変えず、版なども返さずに、強い整合で認可からやり直す。
  祖先の行は押さえないので、確かめた後に祖先が動く短い競合は残る。内容の更新・復元はまだこの確かめをしない。
- 旧親剥奪は commit 前（失敗しても tx drop で移動が無かったことになる）。
- commit に失敗したときの付け直しも、DB の今の親を読めたときだけ行う。commit の応答だけが失われて移動が確定していることが
  あり、読まずに旧親を付けると余分な権限が残るため。DB に届かないままなら、移動していないのに旧親からの継承が抜けた状態
  （足りない側）で終わる。今いるフォルダへの移動か改名を送れば付け直る。
- 新親付与は commit 後。付けるのは自分の移動先ではなく、行を押さえて読んだ **DB の今の親**（付与までの間に別の移動が
  確定しても、もう親でないフォルダのタプルを残さない）。
- 旧親の剥奪と付与の間は DB の接続と行のロックを持つので、移動の並行数を接続プールの半分に絞る。OpenFGA が遅くても、
  移動だけで接続を使い切らないようにするため。移動が押さえている行や監査のチェーンのロックを待つほかの書き込み（改名・
  内容の保存・削除・復元）は、接続を持って待ち、その数は絞っていない。
- 付けるときは、今の親でない親のタプルも外す（付けている途中で DB の接続が切れると行のロックも外れ、次の移動の後で先の
  付与が成立していることがある）。親が変わらない改名でも同じことをする。
- 付与に失敗したら、サーバが間を空けて 3 回までやり直す。それでも失敗したら移動は確定したままエラーを返し、付け残しは
  次に誰かが移動・改名するまで直らない。多くは継承した権限が足りない側で残る。最後の付与の途中で接続が切れて次の移動が
  確定したときや、期限切れにした付与が後から成立したときは、もう親でないフォルダの権限が残ることもありうる。どちらも、
  同じ移動先への移動を送り直せば直る（冪等）。送れるのは**対象と移動先のフォルダの両方に Editor を持つ人**だけ。対象の
  Editor を旧親からの継承だけで持っていた人は、対象の認可で止まる。
- **移動するのは自ノードの parent タプルのみ**。子は OpenFGA の `from parent` 継承で自動追従する。
- RAG の `authz_tags`（file＋祖先 folder）は move 時のみ再評価される（§10）。

### 9.5 削除・テナント撤去 — delete_object_tuples

- **ゴミ箱（soft-delete）は authz タプルに触らない**。`soft_delete_*`（`service/trash.rs`）は DB の `deleted_at` を立てるだけ。
  復元可能な間はタプルを残す（復元と対称）。
- **完全削除（1 件ずつ `purge_node`・ゴミ箱を空にする `empty_trash`・保持期間の自動削除）は、消したノードの直接のタプルを外す**
  （`service/purge.rs`）。ノード・版・blob などの行を 1 つの Tx で消し、**同じ Tx で**消したノードごとの「タプルを外す仕事」
  を片付け待ち `storage_purge_pending`（migration 0159）に積む（`enqueue_tuples`）。commit の後に、根の行から先に
  その場で `delete_object_tuples` で外す（`drain_cleanup` → `cleanup_one`。根から継いでいた閲覧を先に閉じる）。
  その場で外しきれなかった分・失敗した分は、中断アップロードの回収タイマの周の掃除 `sweep_purge_pending`
  （`service/purge_pending.rs`・`upload_gc_timer.rs`）がやり直す。`upload_gc.enabled=false` だと掃除は回らない
  （DB の行はもう無いので、残ったタプルから見えるものは増えない）。子は `from parent` で継ぐだけでなく、自分の直接の
  タプル（共有など）も持ちうるので、根だけでなく消したノードすべてを積む。
- **`delete_object_tuples` を呼ぶ所**（どれも冪等。OpenFGA 側は Read → `delete_tuples_batch`（100 件チャンク）を空になる
  までループ・`client.rs:330`）:
  - テナント撤去 `purge_tenant`（`storage/src/service/admin.rs:77`）: node/role/org/artifact/secret/thread を DB から列挙し、
    各オブジェクトの全直接タプルを一括剥奪する。テーブルは `data` の `purge_tenant`（`data/src/store.rs`）。
  - ストレージの完全削除（上の項）。
  - 構造化データのテーブルの削除（`data/src/table_purge.rs`・BUG-149）: 削除の commit の後に外し、外せなかったものは
    `DeletedTableTupleSweeper` がやり直す。アプリのアンインストールとインストールの補償（`app-platform/src/install_ops.rs`
    の `uninstall`・`compensate_tables`）も、アプリが持つテーブルのタプルを外す。
  - シークレットの削除（`secrets/src/store/mod.rs` の `delete`）。
  - 会話の分岐に失敗したときの後始末（`chat/src/store/branches.rs` の `discard_forked`）。

### 9.6 補償ロールバック — bool で実変更時だけ巻き戻す

FGA と監査 DB は別の durability 境界。「ACL は変わったのに監査が無い」を残さないため、写しと監査の確定に失敗したらタプルを戻す。
ただし**冪等 no-op を巻き戻すと逆に壊す**（既存共有の誤剥奪 / 存在しなかった権限の新規付与＝昇格）ので、bool で実変更時のみに絞る:

```rust
// ShareAudit::apply（付与は write_tuple・解除は delete_tuple）
if change.write(authz, ctx, self).await? {   // ← 実際に変えたときだけ true
    *changed = Some(before.unwrap_or(0));    //    変える前に確定していた監査の最後の id
}
self.mirror(&mut tx, ctx, change).await?;                  // 表示用の写し
self.record(&mut tx, ctx, change.action()).await?;         // 監査
tx.commit().await?;                                        // 写しと監査を一緒に確定
```

`changed` が入った後で失敗すると、`change_share`（§9.3）が `ShareAudit::undo` を呼ぶ。no-op なら `changed` は空のままで、
何も戻さない（タプルの付け外し自体が誤りを返したときも、その誤りを返すだけ）。付与と解除は対称で、
付与は「実際に付けたときだけ外す」、解除は「実際に外したときだけ付け直す」が基本になる。

戻しは、最初の 1 回もやり直しも、ロック（`ShareLease`）の中で監査を確かめてから行う（`ShareAudit::undo_locked`）:

| 監査で分かったこと | 終わり方 |
|---|---|
| `before` より後に確定した、同じ相手・同じ権限の付け外しが無い | 変える前に戻す |
| ある（ロックが切れた間のほかの操作か、応答だけが失われた自分の COMMIT） | 最後に確定した**その結果に合わせる** |
| 確かめられない（やり直しを使い切った）・ノードやテナントが消えていた | **権限が無い側で終える**。元の操作が付与でも解除でも、対象のタプルを外す（ほかで成功した解除の後に権限を復活させない） |

- **やり直し**: 途中で DB の誤りが出たら、接続が生きていても元のロックを先に外し（持ったままだと自分を待つ）、`UNDO_RETRY` の回数まで
  ロックを取り直して、監査の確認からやり直す。取り直すまでの間はほかの付け外しが確定しうるので、毎回確かめる。
- 判定は監査で行い、表示用の写しは使わない。
- 戻しは best-effort。OpenFGA の失敗で戻せなければ、警告をログに残す。

---

## 10. RAG 二段 authz（この製品の心臓部）

**pre-filter と post-filter の二段**で権限を守る。片方が壊れても、もう片方が守る。実装は `crates/rag/src/authz_filter.rs`。

```mermaid
flowchart LR
  q[クエリ + AuthContext] --> pre
  subgraph pre[① pre-filter 可読集合で索引を絞る]
    lo["readable_set:<br/>ListObjects(viewer, folder)<br/>∪ ListObjects(viewer, file)"]
    lo --> ovf{"件数 > 上限 500?"}
    ovf -->|Yes| tenant["tenant-only 縮退<br/>over-fetch 3×→8×"]
    ovf -->|No| tags["authz_tags ∩ 可読集合"]
  end
  pre --> dense[Qdrant dense]
  pre --> kw[Tantivy BM25]
  dense --> rrf[RRF 融合]
  kw --> rrf
  rrf --> post
  subgraph post[② post-filter file 粒度で最終検証]
    pf["post_filter_by_file:<br/>file ごとに check(viewer)<br/>HigherConsistency"]
  end
  post --> rk[reranker] --> cite[引用 → LLM + 監査]
```

### pre-filter（`readable_set`, `authz_filter.rs:35`）

- `ListObjects(viewer, folder)` と `ListObjects(viewer, file)` を並列に呼び、**ユーザーの可読オブジェクト集合**を
  クエリごとに算出（継承込みの実効集合）。
- chunk に焼いた `authz_tags`（= file 自身 ＋ 祖先 folder 群）と**交差**を取って dense/keyword 両系統を絞る。
- **タグは構造タグ**（共有変更で書き換わらない）なので、**grant は次のクエリで即反映**（PIT-3 解消）。タグが変わるのは move のみ。

### カーディナリティ上限と縮退（`config.rs:88`, 既定 500）

```rust
if folders.len() + files.len() > max_tags {   // 既定 max_tags = 500
    return Ok(ReadableSet { tags: Vec::new(), overflowed: true });  // tenant-only へ縮退
}
```

OpenFGA `ListObjects` の応答上限（1000）で**切り詰められた不完全集合を正として使う under-recall 事故**を防ぐため、
上限手前（500）で pre-filter を**放棄して tenant-only へ縮退**する。縮退時は post-filter に全依存し、over-fetch を
3× → 8× に引き上げて正しさを維持する（`search.rs:98`）。

### post-filter（`post_filter_by_file`, `authz_filter.rs:76`）

```rust
let object = ctx.ns().file(&file_id.to_string());
let allowed = authz.check(&subject, Relation::Viewer, &object,
    Consistency::HigherConsistency).await?;   // 剥奪の即時反映（PIT-11）
```

- RRF 融合後に、候補を **file（node_id）単位に dedup** して並列 check。deny の file に属する chunk を全部落とす。
- **reranker の前**に呼ぶ（PIT-2）。読めない chunk に rerank 計算を浪費しないため。
- `HigherConsistency` で共有解除を即反映。

### 守るべき 2 つの不変条件

1. **chunk を OpenFGA オブジェクトにしない**（PIT-7）。post-filter は必ず `file:<tenant>|<local>` 粒度。
   chunk→file 対応は RAG メタ側で持つ。ObjectType にも `doc_chunk` は存在しない（`vocab.rs`、`doc_chunk` は拒否される）。
2. **tenant_id フィルタは authz_tags と独立に無条件 AND**。Qdrant は `must` に `tenant_id` を必ず入れる
   （`vector_qdrant.rs:59`、tenant-only 縮退でも tenant must は残る）。Tantivy は index-per-tenant で境界を強制。
   → authz_tags のフィルタが空/バグでも、tenant 境界は別の防壁として効く（design.md §4.3）。

```mermaid
flowchart TB
  subgraph 二重の防壁
    t["tenant_id フィルタ<br/>（テナント間・無条件）"]
    a["authz_tags 交差<br/>（テナント内 ReBAC）"]
  end
  t -.独立.- a
  note["どちらか片方が壊れても<br/>もう片方が越境/漏洩を止める"]
```

---

## 11. workflow 委譲（confused-deputy 防御）

schedule/event で自動起動する run は「誰の権限で動くのか?」が問題になる。本人の全権限で動かすと、
**トリガした人が意図しないファイルまで触れてしまう**（confused deputy）。これを**明示委譲**で防ぐ。

実装: `crates/workflow-engine/src/delegation.rs`（`DelegationStore`）、`src/run/launcher.rs`、台帳 `migrations/0017_workflow_registration.sql`。

### 考え方

- schedule/event run は**本人ではなく専用の workflow プリンシパル** `workflow:<tenant>|<id>` として動く。
- workflow プリンシパルが触れるのは、**有効化時に委譲者が明示的に渡したオブジェクトだけ**（委譲タプル）。
- 委譲できるのは**委譲者自身が今持っている権限の範囲内**のみ（スコープ ∩ 委譲者の ReBAC）。

```mermaid
sequenceDiagram
  participant U as 委譲者（user）
  participant D as DelegationStore
  participant A as AuthzClient
  participant DB as workflow_delegation 台帳

  Note over U,DB: ── 有効化（enable）──
  U->>D: enable(workflow_id, scopes, grants[])
  loop 各 grant
    D->>A: check(user, relation, object, Higher)  範囲検証
  end
  Note over D: 1 つでも欠ければ OutOfScope で全体拒否（fail-closed）
  D->>A: write_tuple(workflow:tenant|id, relation, object)
  D->>A: write_tuple(workflow:tenant|id, viewer, artifact:tenant|id)  定義IR読取用
  D->>DB: registration=enabled / delegation 行 upsert（単一TX）

  Note over U,DB: ── 実行（schedule/event 発火）──
  D->>D: for_workflow(tenant, org, id) で workflow ctx
  D->>A: check_run_start: 各委譲者が今も relation を持つか check(Higher)
  Note over D: 失権していれば suspend＋run を作らない（fail-closed）
  D->>D: workflow プリンシパルで run 実行（委譲タプルの範囲だけ触れる）
```

### 有効化 `DelegationStore::enable`（`delegation.rs:72`）

```rust
// ① 範囲検証: 委譲者が各 grant の権限を今持っているか
//    check は Err ではなく Ok(false) で「権限なし」を返す。? では止まらないので bool を必ず分岐する。
let ok = authz.check(&enabler.subject(), g.relation, &g.object, HigherConsistency).await?;
if !ok {
    // 1 つでも欠ければ OutOfScope で全体拒否（部分委譲しない・fail-closed）
    return Err(DelegationError::OutOfScope(g.scope.clone()));
}

// ② 委譲タプル書込: workflow プリンシパルへ（①を全 grant 通過した後）
let wf_subject = enabler.ns().workflow_principal(&workflow_id.to_string());
authz.write_tuple(&wf_subject, g.relation, &g.object).await?;

// 定義 IR（artifact）への viewer も付与（schedule run が IR を読むため）
let wf_artifact = enabler.ns().artifact(&workflow_id.to_string());
authz.write_tuple(&wf_subject, Relation::Viewer, &wf_artifact).await?;
```

### 実行時 `check_run_start`（`delegation.rs:221`）

run 開始のたびに 3 条件を fail-closed で確認:

1. registration が `enabled` か。
2. `declared ⊆ consented`（宣言スコープが同意済みスコープに収まるか）。欠けたら suspend。
3. **各委譲について、委譲者が今も relation を持つか** `check(HigherConsistency)`。失権していれば suspend＋run 中止。

さらに背景ジョブ `inventory`（`delegation.rs:286`）が全 active 委譲を棚卸しし、失権を検知したら
workflow プリンシパルのタプルを撤去する（二段目の防壁）。

### 台帳（DB・`migrations/0017`）

- `workflow_registration`: `status ∈ {enabled, disabled, suspended_reconsent}` / `enabled_version` / `consented_scopes`。
- `workflow_delegation`: `delegator` / `scope` / `object_ref`（`folder:acme|123` 等）/ `relation`。撤去に `relation` を使う。

> workflow-engine には ReBAC の `Relation` とは別に `Scope` 語彙（`crates/workflow-engine/src/vocab.rs`）がある。
> **Scope = API 呼び出しの天井**（`storage.read` 等）、**Relation = ReBAC の実インスタンス認可**。役割が違うので混同しない。

---

## 12. ロール同期（IdP → OpenFGA reconciliation）

OpenFGA の `role` タプルが「実効メンバーシップの正本」。IdP（Keycloak）の groups/roles claim を**正本として差分同期**する。
JWT の `roles` claim はあくまで識別メタデータで、認可判定には OpenFGA タプルを使う（`context.rs:36-40`）。

実装 `provision_roles`（`routes/auth/callback.rs:170`）。ログイン時と refresh 周期に detached で走る（レイテンシに載せない）:

```mermaid
flowchart TB
  claims["IdP claims<br/>roles[] + groups[]（自テナント配下のみ）"] --> desired["desired: あるべき role 集合<br/>（org グループは除外・validate_local_id）"]
  fga["read_subject_objects(user, role)<br/>= 現在の直接タプル"] --> current["current: 現在の role 集合"]
  desired --> diff{差分}
  current --> diff
  diff -->|"current − desired"| revoke["delete_tuple(user, member, role)<br/>剥奪"]
  diff -->|"desired − current"| grant["directory_role upsert<br/>→ write_tuple(user, member, role)<br/>付与"]
```

- **desired**（`desired_role_ids`, `callback.rs:254`）: `roles` claim ＋ `groups` claim を統合。groups は
  自テナント配下（`/tenants/<tenant>/...`）だけを、テナントルートからの相対パス（`/tenants/acme/acme/eng` → `acme/eng`）で
  role id にする（他テナント配下は捨てる・#811）。org そのもののグループ（`acme`）は organization タプルの責務なので除外。
  `validate_local_id` で構造文字を弾く。
- **current**（`read_subject_objects`, `callback.rs:180`）: **直接タプルのみ**（継承展開しない）を自テナント名前空間で抽出。
  剥奪対象は「直接付与されたもの」が正なので `list_objects` ではなく `read_subject_objects` を使う。
- **剥奪 → 付与**の順。付与時は台帳 `directory_role` を FGA タプルより先に upsert（purge 漏れ防止・#91）。
- 台帳の行の org はロールを持つ組織（`role_member::role_owner_org`）。所属グループから来た部署（`acme/eng`）はその
  部署の組織（`acme`）、属性 `roles` のロールは `/` を含んでも利用者の組織。付けた人の組織で書くと、2 つの組織の
  部署にいる人がログインするたびに、ほかの組織の部署がその組織の相手検索とロールの照合（`role_exists`）に出る。
- タプルが既にあるロール（desired ∩ current）も、台帳の行が欠けていれば足す（あれば表示名・作成日時を変えない）。
  DB だけを戻したときなどに、タプルだけが残って共有の相手検索・ロールの列の照合・テナント撤去の列挙から漏れるのを、
  次のログインかセッションの更新で直す（`role_member::sync_roles`・BUG-270）。部署の行の org が部署の組織と違えば
  直す（付けた人の組織で書いていた前の行）。
- **fail-safe**: READ 失敗時は 1 回読み直し、それでも読めなければ剥奪も付与もしない（次の同期に回す）。剥奪しないのは
  誤って全ロールを剥がさないため。付与しないのは、もとの集合が分からないまま書くと、書き込みが誤りで返ったときに
  もとからあったロールと付けたロールを見分けられず、付け外しの監査（下の GAP-78）が合わなくなるため。claims が空＝
  ロール無しは正当に解釈して stale タプルを剥奪する（fail-open を避ける）。

### 組織の member（D-130）

`organization:<tenant>|<org>#member` も同じ契機（ログインとセッションの更新）で claims にそろえる
（`routes/auth/org_member.rs`）。

- **desired**: `groups` claim から [`resolve_org`](../../crates/authz/src/org_group.rs)（内部 API の `AuthContext` と同じ規則）で
  決まる 1 つの組織。決まらない人（既定の組織 `default` に落ちる人）と、FGA の識別子にできない名前には書かない。
- **current**: `read_subject_objects(user, organization)`（relation を問わず直接タプルのある組織）。desired でない組織の
  `member` だけを外す（`admin`・`audit_viewer` は管理の側の付与なので触らない・PIT-65）。READ 失敗時は外さない。
  組織が決まらない人は、既定の組織（`default`）の `member` を残す（手で書いた既定の組織の member を使う構成・BUG-200）。
- 付ける前に `check`（HigherConsistency）で確かめ、無いときだけ書く。ログインはリダイレクトの前に待つ（3 秒まで）。
  戻った直後の `/me` と、アプリのゲートウェイがこのタプルで組織のメンバーかを判定するため。
- アプリのゲートウェイは利用者の組織をトークンではなくインストールから決め、このタプルで確かめる（member でなければ
  403）。アプリのトークン（B1）は Keycloak から直接取れる（認可コードは利用者のブラウザーに届く）ので、shiki の web を
  使わずにアプリだけを使い続ける人もいる。その人の member は、次の定期の照合で外れる。

### 定期の照合（D-136）

組織の `member` と部署の `role#member` の直接タプルを、Keycloak の管理 API で読んだ所属グループと定期に照合して
**外す**（`membership_reconcile.rs`）。付けるのはログインとセッションの更新だけ。

```mermaid
flowchart LR
  dir["directory_user<br/>(tenant_id, user_id) の順に 500 人"] --> fga["read_subject_objects<br/>(organization・role)"]
  fga --> kc["Keycloak 管理 API<br/>GET /users/{id}/groups<br/>（所属グループで決まらない候補があれば属性 roles）"]
  kc --> keep{"残す集合"}
  keep -->|"current − 残す"| revoke["delete_tuple(user, member, …)"]
```

- **組織**: 残すのは所属グループから決まりうる組織のすべて（`org_group::org_candidates`。ログインの同期が選ぶ組織は必ず
  この中にある）と、既定の組織（`default`）。既定の組織の `member` は自動で付けない（手で書いたものだけ）ので、照合は
  所属グループと照らさずにいつも残す。照合は Keycloak の管理 API の所属グループで決め、ログインの同期はトークンの `groups`
  で決めるので、shiki-web のクライアントに所属グループのマッパーが無い構成では 2 つが食い違う（照合が外すと次のログインでも
  戻らない）。既定の組織を外すのはログインの同期だけ（BUG-200）。複数の組織のグループに入っている人を 1 つにそろえるのも
  ログインの同期（GAP-75）。
- **ロールと部署**: 候補は、ログインの同期が記録したロール（`directory_user_role`・所属グループ由来も属性 `roles` 由来も）
  のうち直接タプルがあるもの。member であるべきロールはログインの同期と同じ決め方（`role_member::desired_roles`・所属
  グループの部署と属性 `roles`・D-140）で決め、それに無いものを外し、写しからも消す。記録の無いロール（手で書いた
  タプル）には触れない。
- **読む順**: OpenFGA の今のタプル → Keycloak。ログインの同期が付けたばかりのタプルを、それより前に読んだ所属で外さない。
- **外さない（fail-safe）**: Keycloak を読めない（接続できない・権限が無い・5xx）人、Keycloak にいない（404）人、
  OpenFGA を読めないとき。Keycloak の失敗が 3 人続いたらトークンを取り直して届くかを確かめ、届かなければその回を止めて
  位置を進めない。Keycloak が 403 を返したら（provisioner に利用者を読む権限が無い）、1 行の warn でその回を止める
  （位置を進めない。権限の誤りはどの人でも同じなので、人ごとの warn を出し続けない）。
- **回し方**: `membership_reconcile.interval_secs`（既定 60 秒・下限 10 秒）ごとに、続きの位置（`membership_reconcile_cursor`
  の `cursor_tenant_id`・`cursor_user_id`・migration 0153）から `batch_size`（既定 500・1〜1,000）人。N 人を 1 周するのに
  ceil(N / batch_size) 回。1 人につき OpenFGA の読み 1〜2 回と Keycloak の読み 1〜2 回（直接タプルの無い人は Keycloak を
  読まない）。サーバーが何台あっても、照合は全体で間隔に 1 回だけ進める: advisory lock を取れた 1 台が、最後に照合を
  始めた時刻（`last_run_at`・DB の時刻）から間隔の 9 割が経っていなければ何もしない（各サーバーのタイマーのずれで
  1 回ずつ飛ばさないための余裕）。そのため Keycloak と OpenFGA への読みは台数で増えない（全体で最大 1 分に 1.1 回）。
  最後まで読んだら行を消さずに位置だけを外す。位置の列は `tenant_id` という名前にしない（テナントの撤去と移行が
  テナントの持ち物として集めない・位置を指すだけで副産物は無い）。provisioner が無い構成では動かない。
- 外れる遅れ: グループから外してから、最長で 1 周＋1 回の間隔（既定で 1,000 人なら 3 分ほど、10,000 人なら 21 分ほど）。
  アプリのゲートウェイは強い整合で確かめるので、外れた次の要求から 403。
- **識別子に使えない id の人は飛ばす**（D-205）: ログインとセッションの更新の入口と同じ `authz::validate_user_id` で
  確かめ、FGA の区切りの文字（`:`・`#`・`|`）を含む人は照合しない（入口で断っているので、ログインもアプリの
  ゲートウェイも使えない）。飛ばした人は数え、回ごとに 1 行「id が識別子に使えない人を飛ばしました」を warn に出す
  （人ごとには出さない）。この決まりより前に付いたタプルは自動では外れないので、運用者が手で外す
  （`deploy/keycloak/README.md`）。

### 付け外しの監査（GAP-78）

組織の `member` と部署・ロールの `role#member` の付け外しは、ログインの同期・セッションの更新・定期の照合のどれでも
監査（`audit_log`）に残す（`routes/auth/membership_audit.rs`）。どれも IdP の所属から決まった変更で本人の操作では
ないので、主体は仕事の名前にする（本人を主体にすると、監査を「この人の操作」で絞ったときに本人の操作でない行が混ざる）。

- **主体**: ログインとセッションの更新は `system:membership-sync`、定期の照合は `system:membership-reconcile`。
- **語彙**: `org.member.grant`・`org.member.revoke`・`role.member.grant`・`role.member.revoke`。
- **行の形**: `object_type = "user"`・`object_id = <sub>`（人ごとに引ける）。metadata は、組織が `{source, org}`、
  ロールが `{source, roles: […]}` で、`source` は `login`・`session_refresh`・`reconcile`。所属グループの一覧は入れない。
  組織は 1 つにつき 1 行、ロールは 1 回の同期の付与・剥奪をまとめて書く（行の org の列の決め方は
  `membership_audit.rs` のモジュールの文書）。変えたときだけ記録する。
- **ハッシュチェーンにつなぐ**（権限そのものの変更なので、共有・監査閲覧者の付与と同じ・`AuditRecorder::record_chained`）。
- **記録できなかったとき**（どちらの側でも権限が減る向き）: 付けた側は、付けたタプルを外す（記録の無い付与を残さない。
  付け損ねは次の同期で付け直して記録する）。外した側は、外したものを戻さない（戻すと外した権限がよみがえる）。error の
  ログに残して数える（照合は `ReconcileReport::audit_failed`）。

---

## 13. 規約・不変条件チェックリスト（DO / DON'T）

コードを書く・レビューするときの早見表。詳細は `architecture-invariants` スキル。

### ✅ DO

- データアクセスする公開関数は**第一引数に `&AuthContext`** を取る。
- 識別子は必ず `ctx.ns()`（`Namespace`）経由で組む。`FgaObject` / `Subject` の生文字列を作らない。
- 組織の列を持つ行は、relation に加えて `org = ctx.org()` を確かめる（§8.3・PIT-45）。
- 認可判定は `AuthzClient` トレイト経由。type/relation 名は `vocab` の enum を使う。
- 共有解除を即反映したい read は `Consistency::HigherConsistency`。
- 書込は「FGA 付与 → 失敗時は補償」。冪等 no-op は bool で見分けて巻き戻さない。
- `.fga` と `.json` を**必ず同時に更新**し、`vocab.rs` の enum も足す。

### ❌ DON'T

- ハンドラに `if principal.roles.contains(...)` のような**認可ロジックを散らさない**（チョークポイント違反）。
- OpenFGA を直叩きしない（`FgaHttp` はアプリから見えない）。
- `tenant_id` を bare `String` で引き回さない。必ず `AuthContext` に載せる。
- **chunk / 個々のデータ行を OpenFGA オブジェクトにしない**（タプル爆発。post-filter は file/テーブル粒度）。
- owner を `role#member` に付与しない（全型・横展開の禁止）。thread/artifact/secret の owner は `[user]` のみ
  （folder/file の owner のみ workflow を受理＝作成者としての実行主体。§3 の表が正確な受理型）。
- RAG で `authz_tags` を local に剥がして保存しない（tenant 境界が消える）。
- `list_objects` の結果を「読める一覧」として無条件に信じない（上限 500 縮退を考慮。post-filter が最終権威）。

---

## 14. 新しい型 / relation を足す手順

型や relation を増やすときは**単一ソースを全部そろえて更新**する。1 か所でも漏れると CI が落ちるか、実行時に壊れる。

```mermaid
flowchart LR
  s1["① vocab.rs<br/>enum に variant 追加<br/>as_str / parse も"] --> s2["② authorization-model.fga<br/>type / relation 追加"]
  s2 --> s3["③ authorization-model.json<br/>同じ内容を JSON でも"]
  s3 --> s4["④ object.rs<br/>Namespace/FgaObject に<br/>コンストラクタ追加"]
  s4 --> s5["⑤ 利用側で write_tuple/check"]
  s5 --> s6["⑥ cargo test -p shiki-authz<br/>drift テストが .fga↔.json 一致を検証"]
  s6 --> s7["⑦ authorization-model.fga.yaml に期待値<br/>check-fga-model.sh"]
```

1. **`vocab.rs`**: `ObjectType` / `Relation` に variant を追加。`as_str` と（読み戻すなら）`parse` も更新。
   TS 型は `#[derive(TS)]` で自動生成される。
2. **`authorization-model.fga`**: 人がレビューする DSL に type/relation を追記。含意（`or owner` 等）も書く。
3. **`authorization-model.json`**: OpenFGA へ投入する正本。**②と意味的に一致させる**。
4. **`object.rs`**: `Namespace` と `FgaObject` に新型のコンストラクタ（`pub(crate)` + `Namespace` 公開メソッド）を追加。
5. 利用側で `ctx.ns().新型(id)` を作り `write_tuple` / `check`。
6. `cargo test -p shiki-authz`（不変条件だけなら `--test model_invariants`）。**drift テスト**（`model.rs:121` の `fga_and_json_declare_same_types`）が
   `.fga` と `.json` の type 名集合の一致を検証し、片方だけ足す漏れを検出する。付与できる型・含意・継承まで含めた一致は
   `fga_and_json_are_structurally_equivalent`（`fga_dsl/tests.rs`）が比較する。
7. `authorization-model.fga.yaml` に期待値（届く側と届かない側）を足し、`bash scripts/check-fga-model.sh` を流す。
   付与できる型や継承の追加で `tests/model_invariants.rs` が落ちたら、期待値の変更はポリシ決定の変更なので
   human のレビューを通す。

> なぜ二重管理（.fga と .json）なのか: `.fga` は可読性のためのレビュー用、`.json` が実際に投入する形式。
> DSL コンパイラを実行時依存にせず、人のレビューと機械投入を両立するための割り切り。drift は CI で担保する（`model.rs:1-8`）。

model のロードは冪等（`ensure_store_and_model`, `model.rs:30`）。起動時に「最新 model が期待と意味的に一致すれば再利用、
差分があるときだけ新バージョンを書き込む」。model はイミュータブル追記なので毎起動 write するとバージョンが無限に増えるのを防ぐ。

---

## 15. よくある落とし穴・FAQ

**Q. `check` と `list_objects` はどう使い分ける?**
A. 1 件の判定は `check`。「この人が読めるもの全部」は `list_objects`。ただし `list_objects` は上限（RAG は 500）で
縮退し得るので、**最終的な権限の権威は常に `check`**（post-filter）に置く。

**Q. 共有相手一覧に部署のメンバーが出てこない**
A. `read_tuples`（直接タプル）を使っているから正しい。UI で「営業部（部署）に共有」と 1 行出れば OK。
個々のメンバー展開は見せない（それは継承）。「自分に共有された一覧」側は `list_objects` で展開済み。

**Q. 共有解除したのにまだ読める**
A. 読取経路が `MinimizeLatency` になっていないか確認。共有解除の即反映が要る read は `HigherConsistency`
（storage の `require_read`、RAG post-filter は既にそうなっている）。セッション削除では個別リソースの共有解除にはならない。

**Q. 別テナントのオブジェクトを間違って check してしまう心配は?**
A. `ctx.ns()` 経由でしか識別子を組めないので、acme のコンテキストから `folder:beta|...` は**作れない**（`pub(crate)` 封印）。
読み戻し側も `strip_object_id` が他テナントを `None` で弾く。テナント越境は型レベルで不能。

**Q. データ行（何万行）を個別に認可したい**
A. **行を OpenFGA タプルにしない**。テーブル単位を ReBAC、行は WHERE 述語（ABAC）、個別共有だけ例外的にスパースタプル。
詳細は `mini-app-onboarding.md` §6.2。RAG の chunk→file 粒度と同じ発想（タプル爆発を避ける）。

---

## 付録: 主要ファイル早見表

| 関心事 | ファイル |
|---|---|
| 認可の口（トレイト） | `crates/authz/src/client.rs` |
| type/relation 語彙（単一ソース） | `crates/authz/src/vocab.rs` |
| 識別子・テナント名前空間化 | `crates/authz/src/object.rs` |
| AuthContext / Principal | `crates/authz/src/context.rs` |
| 識別子の文字ポリシー | `crates/authz/src/ident.rs` |
| OpenFGA HTTP 実装・冪等化 | `crates/authz/src/fga_http.rs` |
| model 冪等ロード・drift テスト | `crates/authz/src/model.rs` |
| ReBAC モデル正本（DSL / JSON） | `crates/authz/model/authorization-model.{fga,json}` |
| ストレージの owner/parent/共有/move | `crates/storage/src/service/{folder,finalize,sharing,move_rename,admin,trash}.rs` |
| RAG 二段 authz | `crates/rag/src/authz_filter.rs` / `search.rs` |
| チャット thread 共有 | `crates/chat/src/store/threads.rs` |
| artifact / secret | `crates/artifact/src/store.rs` / `crates/secrets/src/store.rs` |
| workflow 委譲 | `crates/workflow-engine/src/delegation.rs` / `run/launcher.rs` |
| 認証 middleware / tenant 解決 / ロール同期 | `crates/api/src/middleware/session.rs` / `extract/auth_context.rs` / `routes/auth/callback.rs` |
