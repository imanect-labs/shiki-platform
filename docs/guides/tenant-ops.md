# テナント運用 Runbook（SAAS.2 / SAAS.5）

SaaS のテナント作成・削除・名前空間移行の運用手順。実装: #87（プロビジョニング/削除）・#89（reconciliation・移行 CLI）・
#811（org group のテナント修飾）。

## 前提

- `auth.provisioner_client_id` / `auth.provisioner_client_secret` が設定されていること
  （未設定なら `/admin/*` はルート自体が存在しない＝fail-closed）。
- `auth.tenancy=multi` であること（`SHIKI__AUTH__TENANCY=multi`）。single のままテナント作成を呼ぶと
  409 `tenancy_single` で拒否される（single は全ユーザーを固定テナントに解決するため、作ったテナントに誰も入れない・#808）。
  single＋provisioner 設定時は起動ログに warn が出る。
- provisioner は Keycloak の confidential client（service account 有効・realm-management ロール
  `manage-users` / `manage-realm` / `query-*` 付与・audience `shiki-api`）。dev は realm import 済み。
  shiki-server はこの資格情報で、組織の member と部署を利用者の所属グループと定期に照合する（D-136・
  `deploy/keycloak/README.md`）。照合が読むのは利用者の所属グループと属性 `roles` で、`manage-users` に含まれる
  `view-users` で足りる。
- realm の User Profile で `tenant` / `roles` を**宣言済み・管理者のみ閲覧/編集**であること
  （`deploy/keycloak/README.md`「User Profile」・#809）。宣言が無いと Keycloak 26 は admin REST 経由の
  `tenant` も保存せず、作成したテナントの初期 admin がログインできない（プロビジョニングが黙って効かない）。

## テナント作成（1 操作）

```bash
# 1. provisioner トークンを取得（client_credentials）
TOKEN=$(curl -s -X POST "$KEYCLOAK/realms/shiki/protocol/openid-connect/token" \
  -d grant_type=client_credentials \
  -d client_id=shiki-provisioner -d client_secret="$PROVISIONER_SECRET" | jq -r .access_token)

# 2. テナント作成
curl -s -X POST "$SHIKI/admin/tenants" \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{
    "tenant_id": "acme",
    "display_name": "Acme Inc.",
    "admin_email": "admin@acme.example.com"
  }'
# → 201 { tenant_id, org, status, admin_user_id, temp_password }
```

- `temp_password` は**新規作成時のみ一度だけ**返る（サーバに保存されない）。初回ログインで変更必須。
- 冪等: 同一リクエストの再実行は既存を返す（password は null）。
- `tenant_id` は FGA/オブジェクトキーの名前空間になるため `| : # @` 空白は不可。
- 削除済み（tombstone）の tenant_id は再利用**不可**（名前空間衝突防止）。別 id を使う。
- 初期管理者には org の `member`・`admin`（管理コンソール）・`audit_viewer`（監査ログ・#634）が付く。
  `audit_viewer` 導入前に作ったテナントは、同じリクエストを再実行するか、下の `shiki-admin audit-viewer grant`
  で付与するまで、誰も監査ログを読めない。
- Keycloak の org group は **`/tenants/<tenant_id>/<org>`** に作られ、初期 admin はそこへ入る（#811）。
  realm は全テナント共用なので、group をテナントで修飾して同じ org slug の別テナントと共有させない。

## 監査閲覧者の付与・剥奪（shiki-admin audit-viewer）

監査ログ（管理コンソール › 監査ログ・`/org-audit/*`）を読める人（`organization#audit_viewer`）を付ける・外す。
admin とは独立なので、管理者でない監査担当者もここで付与する（メンバー管理の画面ができるまでの運用経路）。
即時実行（dry-run は無い）。

```bash
shiki-admin audit-viewer grant  --tenant acme --org acme --user <ユーザーの sub>
shiki-admin audit-viewer revoke --tenant acme --org acme --user <ユーザーの sub>
```

- 付与・剥奪は監査に `org_audit.viewer.grant` / `org_audit.viewer.revoke` として残り、ハッシュチェーンに連結する。
  記録できなければ FGA の変更を戻す。
- 監査の `actor` 列は固定値 `cli`。`--actor <id>`（省略時は `$SUDO_USER` → `$USER`）は自己申告として
  metadata の `actor_claimed` / `actor_source` に残る（retenant と同じ扱い）。

## ワークフロー実行履歴の保持期間

```bash
curl -s -X PUT "$SHIKI/admin/tenants/acme/workflow-retention" \
  -H "Authorization: Bearer $TOKEN" -H 'content-type: application/json' \
  -d '{"retention_days": 30}'
# → 204
```

- 既定 90 日・範囲 1〜3650 日（範囲外は 400）。active でないテナントは 404。
- 起算は **run が terminal になった時刻**。実行中の run は保持期間を跨いでも消えない。
- 期限切れの run と、その step/イベント/wait 購読・副作用 journal を日次 GC が消す（不可逆）。
- **短くする方向は次回の日次 GC で効く。** 監査要件で履歴が要るなら縮める前に退避する。
- GC の状態確認・詰まったときの調べ方は [db-maintenance.md](./db-maintenance.md) §3。
- 設定の変更は `tenant.workflow_retention.set` として監査に残り、ハッシュチェーンに連結する（actor は
  `provisioner:<client>`、metadata に `retention_days` と変更前の `previous`）。自律ポリシ
  （`PUT /admin/tenants/{t}/autonomous-policy`）の変更も同様に `tenant.autonomous_policy.set` として残る。

## 監査ログの保持期間

```bash
curl -s -X PUT "$SHIKI/admin/tenants/acme/audit-retention" \
  -H "Authorization: Bearer $TOKEN" -H 'content-type: application/json' \
  -d '{"retention_days": 730}'
# → 204

# 同じことを CLI で（--actor は自己申告として metadata に残る）
shiki-admin audit-retention --tenant acme --days 730
```

- 既定 365 日・範囲 90〜3650 日（範囲外は 400）。active でないテナントは 404（#831）。
- 期限を過ぎた行は日次で消す（不可逆・外部への退避はしない）。間隔は `storage.audit_retention.interval_secs`
  （既定 1 日）、`storage.audit_retention.enabled=false` で止められる。
- 実データを変える操作の行（ハッシュチェーン）は先頭から消し、消した最後の行を `audit_chain_anchor` に
  境目として残す。チェーンの検証（`GET /org-audit/verify`）はこの境目から始まる。消したことは
  `audit.retention.purge` として、設定の変更は `tenant.audit_retention.set` として監査に残る。
- **テナント撤去の記録（`tenant.purge`）は消さない。** 撤去後は tombstone に残った保持期間で、ほかの行を
  消し続ける。テナント台帳に無いテナント（オンプレなど）は既定の 365 日で消す。
- **短くする方向は次回の日次処理で効く。** 監査や法令で長く要るなら縮める前に書き出しておく。

## ゴミ箱の保持期間

```bash
curl -s -X PUT "$SHIKI/admin/tenants/acme/trash-retention" \
  -H "Authorization: Bearer $TOKEN" -H 'content-type: application/json' \
  -d '{"days": 30}'
# → 204（止めるときは {"days": null}）

# 同じことを CLI で（off で止める・--actor は自己申告として metadata に残る）
shiki-admin trash-retention --tenant acme --days 30
shiki-admin trash-retention --tenant acme --days off
```

- **既定は無効**（`null`・自動では消さない・D-202）。範囲は 1〜3650 日。範囲外と `days` の省略は 400
  （止めるときは `null` を明示する）。active でないテナントと、テナント台帳に行が無いテナントは 404。
  `auth.tenancy=single`（オンプレ）はテナント作成の口が使えず台帳に行が無いので、今は設定できない。
- 日数を入れると、ゴミ箱に入れてからその日数を過ぎたもの（ゴミ箱の一覧に出る削除の根。フォルダは中身ごと）を、
  システムが完全に削除する（**元に戻せない**・版も消える）。消したことは `storage.trash_retention.purge`
  （記録者 `system:trash-retention`）として、設定の変更は `tenant.trash_retention.set` として監査のチェーンに残る。
- **日数を入れたときと短くしたときは、その時点から数え直す。** 期限は「ゴミ箱に入れた時刻」と「最後に日数を入れた・
  短くした時刻」の遅いほうに日数を足した時刻。入れた直後・縮めた直後に、古いゴミ箱が一斉に消えることはない。
  そのため、短くすると前の期限より後に消えるものもある。長くしたとき・止めたとき・同じ値を入れ直したときは数え直さない。
- 中断アップロードの回収と同じ周（`storage.upload_gc.interval_secs`・既定 1 時間）に回る。1 回に消すのは、
  全テナントを通して古い順に 100 件（中身を合わせて 2,000 件）まで。残りは次の回に回すので、古いゴミ箱が多いと
  消えきるまで日がかかる。複数のレプリカが動いていても、進めるのは 1 台だけ（advisory lock）。
- **`storage.upload_gc.enabled=false` にすると回らない**（完全削除の後片付け──権限のタプルと本体の削除──も
  回らない）。起動時に warn が出る。
- 削除したフォルダの中に削除されていないものが残っている（古い版の不具合で崩れた）ものは消さずに飛ばし、回ごとに
  warn を出す。
- 利用者が手で消す口（ゴミ箱の「完全に削除」「ゴミ箱を空にする」）は、保持期間とは別にいつでも使える。消せるのは
  削除した根の持ち主と組織の管理者（D-201）。

## テナント削除（破壊的・不可逆）

```bash
curl -s -X DELETE "$SHIKI/admin/tenants/acme" -H "Authorization: Bearer $TOKEN"
# → 204
```

**始める前の確認**: OpenFGA と（使っていれば）Langfuse に届くかを先に確かめる。届かなければ何も消さずに
503（`tenant_erasure_unavailable`）を返す。テナントは使えるまま残る。

撤去順（全段冪等・対象と順番の正本は `crates/api/src/tenant_erasure/mod.rs` の `Place`）:
1. tenant 行を `deleting` へ。ここから先、このテナントへの権限の付与と Langfuse への送信は断る
   （先に始まっていた分は、終わるのを待ってから消し始める）
2. セッション全失効（Redis）
3. Keycloak: AD 連携・`tenant` 属性一致ユーザー・`/tenants/<tenant>` subtree（org・部署 group）を削除
4. DB: 台帳にある権限 → オブジェクト → DB 行（1 txn・FK 順）
5. オブジェクト `{tenant}/`・`miniapp-bundle/{tenant}/`（4 の後に届いた分）
6. 検索の索引（Qdrant の全 collection・Tantivy）
7. ChatGPT プランの接続（連携した本人がこのテナントの利用者のとき）
8. Langfuse の記録（質問と回答の一部が入っている）
9. 権限: OpenFGA の store 全体を読み、テナントの名前空間のタプルを種類によらずすべて外す
10. 全置き場所の残りを数える。残りがあれば、その置き場所だけをもう 1 回消して数え直す
11. 0 件なら tenant 行を `deleted`（tombstone）へ

9 と 10 は、OpenFGA の store **全体**のタプル数に比例して時間がかかる（10 万件で数秒〜30 秒ほど）。
呼び出し側のタイムアウトは長めに取る。

### 途中で失敗したとき

残りがあるか、調べられない置き場所があれば、503（`tenant_erasure_incomplete`・`places` に置き場所の名前）を返し、
tenant 行は `deleting` のまま残る。原因を直して**同じ DELETE をもう一度送る**と続きから進む。`deleted` になった
テナントへもう一度送っても同じ処理を通るので、古い版で消して残りのあるテナントも片付けられる。

### Langfuse の設定

Langfuse v2 の公開 API では記録を消せないので、Langfuse が使っている Postgres から消す。
**Langfuse を使う構成では、次を設定しないとテナントを削除できない**（503 の文に理由が出る）。

```bash
SHIKI__LLM__LANGFUSE__DATABASE_URL=postgres://<ユーザー>:<パスワード>@<ホスト>:5432/langfuse
```

`traces`・`observations`・`scores` などの SELECT と DELETE、一時表の作成ができるユーザーを使う。対応するのは v2 だけで、
v3（保存先が ClickHouse）では消さずに断る。Langfuse を使わない構成（`llm.langfuse` が未設定）では、この段は無い。

### 撤去後の点検（shiki-admin tenant-residue）

```bash
shiki-admin tenant-residue --tenant acme   # 読み取り専用
```

置き場所ごとに残りの種類と件数を出す。**残りが 1 件でもあるか、調べられない置き場所があれば 0 以外で終わる。**
全文索引はサーバのディスクにあるので、サーバと同じコンテナの中で実行する。

保持する設計のものは、分けて出る:

| 残るもの | 消える時期 |
| --- | --- |
| 監査ログと、その索引・検証の起点 | 撤去の記録（`tenant.purge`）は消さない。ほかは保持期間（既定 365 日）で消える |
| テナントの台帳（tombstone）と内部番号 | 消さない（同じ名前・番号を使い回さないため） |
| バックアップ内の写し | バックアップの保持期限（コマンドは調べない） |
| Redis の流量制限の数、ログとトレース | それぞれの期限（コマンドは調べない） |

DB 行の対象は `information_schema` から `tenant_id` 列を持つ実テーブルを**実行時に導出**し、FK 依存の
子→親順で削除する（`storage::tenant_scope`・#420）。保持するのは `audit_log`（削除証跡）と `tenant`
（tombstone）だけで、それ以外は自動的に対象になる —— 新しいテーブルが増えても消し忘れない。
撤去したテーブル数と行数は `tenant.purge` 監査の `tables_purged` / `rows_deleted_direct` に残る。
`rows_deleted_direct` は各 `DELETE` が**直接**消した行数。#815（migration 0080）以降は
`generation_event` / `collab_update` / `app_function_run` も `tenant_id` を持ち、子→親順で直接消されて
この数に含まれる（`tenant_id` を持たない表は全体共有の `maintenance_schedule` / `outbox_consumer` /
`scheduler_lease` だけ）。0080 適用前の環境では、これらは親から `ON DELETE CASCADE` で消え、
数に含まれない——消滅証明に使う際はこの定義に注意する。

> ⚠️ 2026-08 以前はテーブル名を手で列挙しており、**51 テーブル中 13 しか消していなかった**。
> チャット履歴・RAG の本文・構造化データ・ワークフロー履歴・利用量が撤去後も残っていた（#420）。

**audit_log は削除証跡として保持**される（`tenant.purge` エントリがチェーンに残る）。
完全消去（GDPR 型）が要件になったら別途手当てする。

## role/部署メンバーシップの reconciliation

ログイン時に IdP claims（`roles` ＋ `groups`＝AD 部署）と FGA の直接 role タプルを **diff 同期**する。
部署異動・ロール剥奪は**次回ログインで自動反映**（それまではセッション TTL 内は旧権限が残る点に注意。
即時失効が必要ならセッション削除を併用）。role タプルの正は IdP claims — **FGA へ手動で role
member タプルを足しても次回ログインで剥がれる**。本番の SCIM/グループ完全同期は SAAS.6。

**group の置き場所（AD 連携顧客の運用要件・#811）**: org と部署の group は必ず
**`/tenants/<tenant_id>/<org>[/<部署>...]`** の配下に置く（LDAP group マッパーの `groups.path`・IdP マッパーの
`group` もこの配下を指す）。サーバは解決済み tenant_id の配下だけを org/部署とみなし、role id はテナントルート
からの相対パス（`<org>/<部署>`）になる。

- multi（SaaS）では、テナント無修飾の group（`/acme`・`/acme/eng`）や他テナント配下の group は
  **org にも部署 role にもならない**（org は `default` に落ちる）。
- single（オンプレ）は `/tenants/<auth.tenant_id>/...` を優先し、無ければ従来どおり直下の group（`/acme`）を使う。
  従来解釈の結果は #811 以前と同じ（org は groups claim の**先頭要素**の先頭セグメント・ソートしない）。
  自テナント配下の group が 1 つでもあれば、そのユーザーの旧形式 group は org にも部署にも使わない。
- `tenants` はトップレベル group 名として予約。テナントルート（`/tenants/<tenant>`）自体は org にならない。
  **オンプレの注意**: 既存 realm に `tenants` という名前のトップレベル group があると、その配下は従来解釈でも
  org/部署として読まれなくなる（他テナントのものとみなす）。該当する場合はアップグレード前に名前を変える。

## シークレット暗号文の行束縛への移行（shiki-admin secrets-reencrypt）

#814 以降、シークレットの暗号文は AAD で行（`tenant_id`・`org`・`secret_id`）に束縛される（`enc_version=1`）。
それ以前に作られた行（`enc_version=0`）は読み出し時に遅延で移行されるが、**使われない行は旧版のまま残り、
暗号素材を別の行へ複製すると復号できてしまう**。デプロイ後に一度、明示的に移行する。

```bash
shiki-admin secrets-reencrypt                     # dry-run（旧版の件数だけ表示）
shiki-admin secrets-reencrypt --execute           # 行単位に再暗号化（DEK 再利用・冪等・稼働中に実行可）
shiki-admin secrets-reencrypt --execute --batch 500
```

- 復号できない行は書き換えずに残し、件数を表示して**非 0 で終了**する（改竄・鍵不一致の疑い。調査対象）。
- 新版で書かれた行は旧バイナリでは復号できない。**移行後のバイナリのロールバックは不可**と考えること。
- **旧バイナリと新バイナリを並走させない**（ローリング更新しない・停止して入れ替える）。旧バイナリの rotate は
  `enc_version` を書かないため、新バイナリが移行した行を旧バイナリが書き直すと復号不能な行ができる。
- バックアップ内の旧版暗号文は引き続き旧形式で有効（保持期限の経過で消える）。

## 共有の表示の合わせ直し（shiki-admin resync-direct-shares）

ドライブの一覧に「共有」と出すための写し（`node_direct_share`）を、全テナントぶん OpenFGA に合わせ直す（無い行を足し、
権限の無くなった相手の行を消す）。写しは表示だけに使うので、権限は変わらない。

```bash
shiki-admin resync-direct-shares    # 即時実行・冪等・稼働中に実行可
# compose なら、動いているサーバーのコンテナで（DB と OpenFGA の設定がサーバーと同じになる）
docker compose exec shiki-server shiki-admin resync-direct-shares
```

- サーバーは起動時に 1 回だけ同じことをする。**ローリング更新**では、前の版のサーバーが残っている間に済んでしまい、その後に
  前の版で変えた会話の共有が一覧に出ない（外した共有が残る）ことがある。会話の共有が写しを合わせるようになった版への更新では、
  **全台の入れ替えが終わってから 1 回実行する**。停止して入れ替えるなら要らない。
- ノードごとに OpenFGA を 1 回読む（行を足した・消したノードは、共有のロックを取ってもう 1 回読む）。
- `shiki-admin` はサーバーのイメージに入っている。ほかの場所で動かすなら、同じ版を使い、DB と OpenFGA の設定（ストア名も）を
  サーバーと同じにする。ストア名を間違えると、写しを変えずに誤りで終わる
  （その名前の空のストアが OpenFGA にできる）。正しい名前でもう一度実行する。
- サーバーのログに「作業フォルダの共有の写しを合わせられませんでした」と出たときも、これで直る。
- サーバーの起動時の処理が走っている間は、終わるまで何も表示せずに待つ。

## テナント名前空間の移行（shiki-admin retenant）

**メンテナンスウィンドウ中**（対象テナントの書込停止）に実行する。既定は dry-run。

```bash
# SAAS.1 以前の旧無印識別子 → 名前空間形式（P1 フォロー）
shiki-admin retenant --legacy --to default            # dry-run（件数レポート）
shiki-admin retenant --legacy --to default --execute

# cell→pool 移行（SAAS.5）: tenant_id リネーム
shiki-admin retenant --from default --to acme
shiki-admin retenant --from default --to acme --execute
```

- 対象: FGA タプル（node/role/org・subject 込み）・オブジェクトキー（copy→delete）・
  DB 全テーブル（rename 時。audit_log/tenant 行含む）・セッション（rename 時に失効）。
  「DB 全テーブル」は `information_schema` から `tenant_id` 列を持つ実テーブルを**実行時に導出**する
  （`storage::tenant_scope`・#420）。テーブル名を手で列挙していた頃は 51 中 11 しか移行せず、
  チャット履歴・RAG 本文・構造化データ・ワークフロー履歴・利用量が旧テナントに取り残されていた。
  dry-run は**行のある全テーブルの件数**を出すので、実行前に対象範囲を必ず確認すること。
- `--legacy` は、タプルを移した後に、ドライブの一覧に「共有」と出すための写し（`node_direct_share`）を全テナントぶん
  埋め戻す（ノードごとに OpenFGA を 1 回読む）。失敗しても移行は続き、警告が出る。そのときは
  同じコマンドをもう一度実行する（冪等）。
- 冪等: 再実行はコピー済み/削除済み/移行済みをスキップして収束する。
- **実行者の記録**: 監査の `actor` 列は固定値 **`cli`**（＝CLI 経由の管理操作）。`--actor <id>`
  （省略時は `$SUDO_USER` → `$USER`）は**認証されていない自己申告**なので actor 列には入れず、
  `tenant.retenant` の metadata に `actor_claimed`（申告 ID）と `actor_source`
  （`flag` / `sudo_user` / `user` / `none`）として残る。**実行者を調べるときは actor 列ではなく
  metadata を見ること**。CLI は DB/FGA/S3 の資格情報を直接持つため OpenFGA 認可は境界にならないが、
  誰が実行したと主張したかは追えるようにしている（#420）。
- **副産物を移送できないテナントは拒否**する（fail-closed・#420）。artifact/secret/構造化データ/
  RAG/ワークフロー/ミニアプリの行があると、FGA タプル・索引・バンドル実体が旧テナントに残り
  不整合になるため、dry-run の時点で止まる。該当サブシステムの移行実装が入るまで移行できない。
- 他テナントの識別子には触れない（移行元名前空間に属さないタプルは skipped として報告）。
- **監査チェーンの注意**: audit_log の `entry_hash` は tenant_id を含んで計算されるため、
  リネーム**以前**の chained エントリは**旧 tenant_id で検証**する必要がある。CLI は
  `tenant.retenant` エントリ（from/to 込み）を、新テナントで連結行を持つ**各 org** の chain へアンカーとして記録する。
  チェーンの検証（`GET /org-audit/verify`・#828）はこの記録の `from` を読み、境目より前の行を
  旧 tenant_id で自動的に検証する。
- **IdP の tenant 属性と group**: リネーム後、Keycloak ユーザーの `attributes.tenant` と group
  `/tenants/<from>` → `/tenants/<to>` を CLI が自動追従する（provisioner 設定時）。未設定の場合は**手動で更新するまで新ログインが
  旧テナント名前空間に落ちる**（org/部署も解決されない）ため、必ず更新すること。`/tenants/<to>` が既にあると
  group はリネームせず、警告を出して非 0 で終わる。`/tenants/<from>` 配下の org・部署 group のツリーを
  `/tenants/<to>` 配下へ統合し（メンバー・group のロール割り当て・属性も移す）、移し終えたら `/tenants/<from>` を削除する。

## org group のテナント修飾への移行（shiki-admin migrate-org-groups）

#811 以前は org group を素の slug（`/acme`）で作っていたため、同じ slug を使うテナント同士で group
（とそこに付いた client role・マッパー・属性）を共有し得た。新しいサーバはテナント修飾の
`/tenants/<tenant>/<org>` しか org/部署として読まない（multi）。稼働中の SaaS テナントが無い前提で、
**停止して一括移行**する（二重読みの移行期間は設けない）。

1. shiki-server を停止する。multi（SaaS）では旧サーバは新パスを読めず、新サーバは旧パスを読まないため、混在させない。
   single（オンプレ）の新サーバは自テナント配下が無ければ旧形式（`/acme`）も読むが、移行中の group 変更を
   利用者から隔離するため同じく停止して行う。
2. dry-run で計画を確認する:
   ```bash
   shiki-admin migrate-org-groups            # dry-run（旧 group ごとの複製先・移動件数・警告）
   shiki-admin migrate-org-groups --only acme --exclude ops-admins   # 対象を明示・除外
   ```
   - 対象は **org と分かっている旧トップレベル group だけ**: tenant 登録簿の org、既に `/tenants/<t>/<slug>` へ
     移した slug、`--only` で明示した slug（`--exclude` で除外）。LDAP 同期・運用用のトップレベル group を
     `/tenants/<t>/` へ複製すると org 候補に紛れて org が入れ替わり得るため、それ以外は「対象外」と出して触らない。
     single（オンプレ）は登録簿が空のことが多いので `--only` で指定する。
   - 対象の旧 group を部署ごと読み、移行先テナントごとに
     `/tenants/<tenant>/<org>/...` へ複製する計画を出す。移行先は multi ならユーザーの `tenant` 属性、
     single なら `auth.tenant_id`。メンバーの居ない旧 group は、tenant 登録簿で同じ org を使うテナントへ複製する。
   - `tenant` 属性が無い・不正なメンバーは**動かさない**（旧 group も残る）。⚠️ として名前と旧パスが出るので、
     属性を直して再実行する。
   - 旧 group の **client role / realm role の割り当て・属性はコピーしない**（件数だけ出る）。旧 group パスを参照する
     IdP マッパー・LDAP group マッパー（`groups.path`）・既定 group も一覧に出る。必要なものは新パスへ手で付け直す。
     これらを取得できなかった場合は、実際の参照ではなく「⚠️ 調べられなかった realm 設定（手で確認要）」として
     種別だけが出る。その場合は dry-run の一覧を信用せず、Keycloak 側で手動確認を終えるまで `--execute` しない。
3. 実行する:
   ```bash
   shiki-admin migrate-org-groups --execute
   ```
   旧 group ごとに、新 group を用意 → 各メンバーを新 group へ追加してから旧 group から外す → 全員を移せた
   旧 group を subtree ごと削除 → その旧 group の計画に含まれる全移行先テナントのセッションを失効（再ログインで
   新しい groups claim を取らせる。移動の成否を問わず、計画に載ったテナントは失効させてから次へ進む・途中で
   失敗した場合も、その旧 group の移行先までは失効させてから止まる）。全段冪等で、
   途中で失敗しても再実行で収束する（移動だけ済んで削除に失敗した旧 group も、移行済み slug として削除まで進む）。
   旧 group から外せないメンバー（LDAP_ONLY の同期 group 等）は ⚠️ で報告し、その旧 group は残す。
   このときは全計画を処理した後に**非 0 で終了**する（旧 group と付いた role が残るため成功扱いにしない）。
   LDAP 側のマッパー設定を直してから再実行する。再実行して「移行する旧 org group はありません」になれば完了。
4. 新しい shiki-server を起動する。dev の compose は realm を初回だけ import するため、既存の Keycloak
   ボリュームを使い続けるなら同じ CLI で移行するか、Keycloak の DB を作り直す。

## アップグレード時の注意

- **#816 のリリースは旧バイナリと並走させない（非ローリングで切り替える）**: 監査チェーンの直列化ロックが
  32bit → 64bit キーに変わり、新旧が同じ (tenant, org) を別キーでロックするため、並走中の chained 書込で
  ハッシュチェーンが分岐し得る。compose は単一コンテナなので停止 → 起動の順で入れ替える。
