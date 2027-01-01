<!--
メンテナ向けメモ（HTML コメントはコンテキスト注入時に除去される）:
- CLAUDE.md はこのファイルへの symlink。編集はここだけ。
- 方針: コードを読めば分かること（ディレクトリ構成・依存一覧・関数名）と、
  どのリポジトリでも同じ心得（「読みやすく書く」等）は書かない。
  ここに書くのは「コードからは読み取れない前提・決まりごと・振る舞い」だけ。
- 各行に「これを消したらエージェントが誤るか？」を問い、No なら消す。100 行以内を維持する。
- 手順はスキル（.claude/skills/）、設計の根拠は docs/ に置き、ここには再掲しない。
-->

# shiki-platform エージェント指示

権限考慮 RAG・自律エージェント・ミニアプリ基盤を備えるエンタープライズ AI プラットフォーム
（Rust モジュラモノリス ＋ Next.js ＋ Python ワーカー）。

## タスク開始時

**作業は develop から切り、PR も develop 宛てに出す。** main には、develop が1日2回まとめて入る。
手元のブランチは古いことがあるので、着手前に必ず最新化する。

```bash
git fetch origin develop
git switch -c <branch-name> origin/develop   # 作業中のブランチは git rebase origin/develop
```

- 入れ先は、まず依頼の指示（ファクトリーの指示文など）に書いてあるものに従う。指示に `main` とあれば、`develop` があっても
  main から切って main 宛てに出す（上の `develop` を `main` と読み替える）。
- 指示が無く、`develop` も無いとき（`git ls-remote --heads origin develop` が空）も、`main` と読み替える。
- main や develop で直接作業しない。1 タスク = 1 ブランチ = 1 GitHub Issue（手順は `dev-workflow` スキル）。
- 実装前に `docs/design-caveats.md` に該当する落とし穴（PIT-*）が無いか確認する。
- そのタスクがどのフェーズ・どの依存に属するかを `docs/roadmap.md` で確認する。

## 振る舞い

- **検証してから完了と言う。** 変更したレイヤの検証コマンド（後述）を実際に流し、出力を示す。通していないものを「完了」と報告しない。
- **推測で埋めない。** 仕様が曖昧なら正本ドキュメントを読む。それでも決まらなければ human に聞く。
- **human に必ず確認する:** OpenFGA relation schema（ポリシ決定）／トレイト境界の変更／タスクの優先順位／外部に出る操作（PR 作成・push 先の変更・デプロイ）／破壊的操作。
- **UI 変更は実際に起動して目で確かめる**（`pr` スキルの手順）。「動くはず」で出さない。余白・状態遷移・ローディング・エラー表示・キーボード操作まで詰め、妥協した箇所は PR に明記する。
- **ドキュメントと実装の乖離は勝手に直さない。** 正本は docs/ 側なので、human に修正を提案する。
- **特定の顧客に寄せない。** 本体（コード・migration・AI への説明・ひな形・テスト・docs）に、1 社だけの様式・用語・分類・手順を入れず、設定・スキル・データの側で受ける。依頼文が寄っているときは黙って作らず、寄っている点と一般化した案を先に示す（目安は `architecture-invariants` スキル）。
- **顧客が分かることを書かない。** このリポジトリは公開。顧客名と、組み合わせると推測できる事情（業種と地域、案件、打ち合わせ、受け取った資料）を、コード・コミット・ブランチ名・PR・Issue・コメントに書かない。既にある記述を見つけたら、公開の場所には書かず、場所と直し方を human に直接伝える。
- **範囲を勝手に広げない。** ただし着手中のタスクの範囲内で見つけた前フェーズの不備は直す。
- **Issue は確認なしで作ってよい。** ただし作った Issue は、作業の最後に必ず human へ報告する（番号・題名・URL）。本文には、作成時に対応していた PR（番号か URL。まだ PR が無ければ「なし」と書き、対応中の Issue やタスクを添える）と、可能なら Claude Code のスレッドを特定できる情報（セッション URL など）を書く。
- コミット・PR・応答は日本語。コミットメッセージは命令形で簡潔に（例: `feat(storage): フォルダ共有の ReBAC タプル付与を追加`）。

## 必ず守る不変条件

破ると認可バイパス・テナント越境に直結する核。詳細チェックリストは `architecture-invariants` スキル、根拠は `docs/design.md` §1,§4,§5。

- **単一チョークポイント:** ストレージ = StorageService／認可 = OpenFGA クライアント／LLM = llm-gateway を必ず経由する。個別ハンドラに権限チェックを散らさない。
- **アンビエント権限の禁止:** 全データアクセスは `AuthContext { principal, org, tenant_id }` 経由。tenant_id が落ちる経路を作らない。
- **二段 authz:** RAG・構造化データは pre-filter ＋ post-filter の両方を通す。実効権限 = スコープ ∩ ユーザー ReBAC。片方が壊れても権限が守られること。
- **差し替えはトレイト裏で:** cloud/onprem 差は ObjectStore / VectorStore / LlmProvider / Sandbox / DocumentParser / EmbeddingProvider で吸収し、アプリ本体を分岐させない。
- **codegen が正:** 型（Rust → OpenAPI → TS、SSE は ts-rs/typeshare）と認可語彙（relation・スコープ・ツール名）は単一定義から生成する。手書きの対応物を作らない。

## コーディング規約（既定と異なる点のみ）

- 1 ファイル 1000 行以内（`*.rs`・CI ゲート）。超えたら責務で分割する。
- 全件取得 → フィルタではなく、最初から必要な行・フィールドのみ取得する。
- 新規 migration は既存の最大番号 +1。番号重複は新規 DB でだけ壊れるため CI で弾いている。
- E2E spec・ページ・クレートを足したら `ci/scenarios.toml`（PR の CI が回す E2E を選ぶ表）に載せる。載せ忘れは `python3 scripts/ci-select.py check` が落とす（直し方は `pr` スキルの `references/gates.md`）。
- `vendor/` は所有フォーク。品質ゲート（1000 行 / カバレッジ / clippy / machete）の対象外で、`docs/sandbox/fork-policy.md`（secure-exec）／`docs/jtd/fork-policy.md`（openjtd）に従う。サンドボックス由来の入力・アップロードされた文書バイナリは敵対的として扱う。
- workspace 外のクレート（`vendor/secure-exec`・`vendor/openjtd/rjtd`・`crates/script-runtime/{guest,fuzz}`・`crates/tabular/runner`・`desktop`）はワークスペースのコマンドでは検査されない。`--manifest-path` で個別に回す。
- tenant・org の表を読み書きする SQL は `tenant_id = <パラメータ>`（org の表なら `org = <パラメータ>` も）を AND の等式で書く。JOIN 先にも明示する。CI の querylint（`imanect-labs/querylint`・社内発の OSS）が構文木で検査し、既存分は `ci/querylint-baseline.json` で見逃している。直し方は `pr` スキルの `references/gates.md`。

## 検証コマンド（`.github/workflows/ci.yml` が正）

変更したレイヤの分だけ流せばよい。

| 対象 | コマンド |
| --- | --- |
| Rust | `cargo fmt --all --check` ／ `cargo clippy --all-targets --all-features -- -D warnings` ／ `cargo nextest run --workspace --all-features`（絞るなら `-p <crate>`）／ `bash scripts/check-ts-bindings.sh`（ts-rs の書き出しが Rust の型と合っているか） |
| 品質ゲート | `bash scripts/check-file-size.sh` ／ `bash scripts/check-migration-versions.sh` ／ `cargo machete crates` ／ `cargo deny --all-features check` ／ `querylint --config ci/querylint.toml`（入れ方は `pr` スキルの `references/gates.md`） |
| カバレッジ | `cargo llvm-cov --all`（CI は PR で変更行の 80%・main で総計の 80% 未満なら fail。PR の変更行の判定手順は `pr` スキルの `references/gates.md`、除外パターンは ci.yml 参照） |
| Web | `cd web && pnpm install --frozen-lockfile && pnpm gen:api && pnpm lint && pnpm build`（E2E は `pnpm e2e`） |
| Python | `cd ingestion-worker && uv sync --frozen && uv run ruff check . && uv run pytest -m "not slow" -q` |
| 統合 | `cd deploy/compose && cp .env.example .env && docker compose up -d --build shiki-server && bash smoke-bff.sh` |

**ローカル・CI の S3 互換ストレージは RustFS（Compose の `rustfs`）で、MinIO から移行済み。** `minioadmin` や旧設定の `minio` alias は互換用で、MinIO の起動は不要。S3 接続失敗を「MinIO が無い」「環境に S3 が無い」で片付けず、接続先・RustFS の起動/ready・認証を確認して再実行する。起動・確認手順は `.claude/skills/pr/references/gates.md` の結合テスト節。

結合テストは環境変数が無いと**黙ってスキップ**される（`OPENFGA_TEST_URL`・`STORAGE_TEST_DATABASE_URL`・`RAG_TEST_QDRANT_URL` 等）。ローカルでも `SHIKI_REQUIRE_IT=1` を付けて未設定を失敗にし、意図したテストが実際に走ったかを確認する。接続先は `shiki_testenv::var` で読む。
`crates/data` の読取経路を変えたら `policy_threat_it` を ci.yml の `data-strategies` ジョブと同じ環境変数（`SHIKI_DATA_READ_PATH` / `SHIKI_DATA_FORCE_STRATEGY` ほか）で全経路回す。性能ベンチは `DATA_BENCH=1`（Web は `DATA_PERF=1`）のときだけ走る（手順は `docs/data/benchmarks.md`）。

## 正本ドキュメント

アーキテクチャの詳細はここにあり、本ファイルには再掲しない。

| 知りたいこと | 場所 |
| --- | --- |
| 設計原則・全体構成・サブシステム・リポジトリ構成 | `docs/design.md` |
| 機能要件（FR-1〜17）・非機能要件 | `docs/requirements.md` |
| ミニアプリ／ワークフロー／shiki script／skill／シークレット | `docs/miniapp-platform.md` |
| 構造化データ基盤（テーブル／行 authz／クエリ／ビュー／リンク・数式／リアルタイム） | `docs/data-platform.md` |
| 実装順・フェーズ・依存関係 | `docs/roadmap.md` ＋ `docs/roadmap/phase-*.md` |
| 実装前に潰すべき落とし穴（PIT-*） | `docs/design-caveats.md` |
| 用語・セキュリティモデル入門 | `docs/guides/mini-app-onboarding.md` |

## スキル（`.claude/skills/`）

- `dev-workflow` — ブランチ → Issue → 実装 → PR → close の進め方
- `architecture-invariants` — 不変条件の詳細チェックリスト
- `pr` — PR 作成から CI・AI レビュー通過までのループ
- `merge` — `/pr` で緑にしてからマージキューに入れ、入るまで見届ける
