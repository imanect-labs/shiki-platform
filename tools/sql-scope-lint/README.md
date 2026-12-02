# sql-scope-lint

SQL のスコープ条件（tenant・org など、行の帰属先）を **PostgreSQL 本体のパーサ（pg_query）の構文木**で静的に検査するリンタ（#1418）。

「SQL に `tenant_id` という文字列があるか」ではなく、**スコープ表の参照ごとに、スコープ列が束縛済みの値（パラメータ）に等しい行だけを返すことが構文から言えるか**を判定する。言えないものは fail-closed で指摘する。

| SQL | 判定 |
|---|---|
| `... WHERE tenant_id = $1` / `... AND id = $2` | 許可 |
| `... WHERE id = $2` | S1 |
| `... WHERE tenant_id = $1 OR id = $2` | S1（`OR` の下は条件とみなさない） |
| `... WHERE tenant_id != $1` / `IS NOT NULL` / `= ANY($1)` / `= 'acme'` | S1 |
| `users u JOIN orders o ON u.id = o.user_id WHERE u.tenant_id = $1` | S1（`orders` に条件が無い） |
| `... ON ... AND o.tenant_id = u.tenant_id WHERE u.tenant_id = $1` | 許可（等式で伝播） |
| `... WHERE tenant_id = $1 AND id IN (SELECT user_id FROM orders)` | S1（サブクエリは独立に判定） |

## 規則

| 規則 | 内容 |
|---|---|
| S0 | 解析できない位置・構文（MERGE・LOCK・NATURAL JOIN 等）でスコープ表を参照している／PL/pgSQL の本体（`DO`・`CREATE FUNCTION`）／SQL を読めない |
| S1 | スコープ表の参照（FROM・JOIN・CTE・サブクエリ・LATERAL、SELECT・UPDATE・DELETE）に、スコープ列が束縛済みの値に等しいという条件が無い |
| S2 | スコープ表への INSERT がスコープ列に束縛済みの値を入れていない（列リスト省略・定数・束縛されていない列からの INSERT ... SELECT） |
| S3 | スコープ列を書き換えている（UPDATE の SET・ON CONFLICT DO UPDATE の SET） |
| S4 | ON CONFLICT DO UPDATE の衝突対象にスコープ列が無い（別スコープの行を更新し得る） |
| S5 | スコープ表の TRUNCATE |

「条件」として認めるのは、トップレベルの `AND` の項にある等式（`=`・`IS NOT DISTINCT FROM`・行の等式）だけ。束縛済みの値は、パラメータ（パラメータ側のキャストは可。列側のキャスト `tenant_id::varchar(1)` は値を丸め得るので不可）・設定した関数（`anchor_functions`）・外側の階層で束縛済みの列（相関サブクエリ・LATERAL）・束縛済みの列だけを出す派生表の列。スコープ列を 2 つ持つ表（`tenant_id` と `tenant_int`）は、どちらか一方の条件でよいが、束縛済みになるのは条件を書いた列だけ（もう一方の列を経由した伝播は認めない）。外部結合では ON の条件が効く側（LEFT JOIN の右側）にだけその ON を使う。再帰 CTE は最大不動点で判定する。

**静的に分かるのは「条件がある」まで**で、`$1` に何を束縛したかは見ない。それは実行時の層（RLS・テナント文脈付きの実行器）が担う。

## 使い方

```bash
cargo run --manifest-path tools/sql-scope-lint/Cargo.toml --release -- --config ci/sql-scope-lint.toml
#   --all              ベースラインを無視して全指摘を出す（調査用・0 で終わる）
#   --update-baseline  今の指摘でベースラインを書き直す
#   --list-dynamic     静的に検査できなかった動的 SQL（format! 等）の位置を出す
```

- スコープ表は `migrations` の DDL から導出する（`CREATE TABLE`・`ADD/DROP COLUMN`・名前の変更・`DROP TABLE`・`PARTITION OF`・`LIKE`）。
- SQL は `sources` の Rust ソースから、`sqlx::query` 系の第 1 引数（文字列リテラル・`concat!`・同じファイルの `const`）を取り出す。`#[cfg(test)]`・`#[test]`・テスト用ファイルは飛ばす。
- 正当な例外は、呼び出しの直前 3 行以内に `// <allow_marker>: allow(<理由>)` を書いて外す（理由必須・スコープごと）。直前の別の呼び出しより上の注記は拾わない。`const` を指す呼び出しは、その定義の直前の注記でも外せる。`const` は Rust と同じく内側の定義を優先して解決する。
- 既存の指摘はベースライン（ファイル・スコープ・規則・表・SQL の指紋）に載せ、**新しい指摘**と**直したのにベースラインに残る指摘**で落とす（ラチェット）。

## 設計上の位置づけ

- shiki のクレート・型・テーブル名には依存しない（設定はすべて TOML で渡す）。後で OSS として切り出す前提。
- pg_query（libpg_query の C ビルド）をメイン workspace に混ぜないよう、独自の `[workspace]` を持つ独立クレートにしてある。CI は `sql-scope` ジョブで回す。

## 既知の限界

- 動的に組み立てた SQL（`format!`・`QueryBuilder`）とマクロ呼び出しの中の SQL は見えない（`--list-dynamic` で位置を出す）。実行時の検査は別 Issue。
- 指摘の行番号は SQL の文字列中の改行から数える。`\` で行を継いだ文字列や `concat!` では、リテラルの開始行を指す（合否・ベースラインには影響しない）。
- 外部キーによる伝播（`message.thread_id = thread.id` で `thread` が束縛済みなら `message` も同じテナント）は認めない。複合外部キーの情報を使えば認められる。
