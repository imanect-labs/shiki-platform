# RAG 層別評価

RAG の誤回答が解析・埋め込み・検索・リランク・生成のどの層で起きているかを数字で切り分けるための
評価基盤。正解付きの評価セット（形式・見本文書・質問集・検査）と、知識・解析・埋め込み・検索・
リランク・生成の 6 層を数えるランナー・集計・比較を置く（下の「層ごとの数え方」）。

製品の検索経路は変えない。検索系の数値は Rust の CLI（`crates/chat/examples/rag_eval`）が
製品の診断（`SearchService::diagnose`）を呼んで出す。生成・知識の層は、同じ CLI がチャットの古典注入と
同じ検索・プロンプトで回答を作り、採点の LLM に判定させる（どちらも llm-gateway 経由）。CLI が chat の
example なのは、製品のプロンプト（`chat::WorkerConfig`）と文脈の組み立て（`agent_core::run_doc_search`）を
そのまま使うため（rag からは chat・agent-core に依存できない）。PR の CI では回さない。

## 前提

- `uv`（Python 3.12）
- スキャン PDF を描く日本語フォント（TrueType / OpenType）。`RAG_EVAL_SCAN_FONT` で指定するか、
  IPA ゴシック・Noto Sans CJK の既知の置き場所、`fc-match :lang=ja` の順に探す。
  使ったフォントのパスとハッシュは `corpus/out/manifest.json` に残る。原文の文字のうちフォントに
  字形が無いものがあれば、文字の欠けた PDF を作らずにエラーで止まる。

## 手順

```bash
cd eval/rag
uv sync
uv run python corpus/build.py   # 見本文書を corpus/out/ に作る（コミットしない）
uv run python check.py          # 評価セットの検査（問題があれば 1 件 1 行で出して終了コード 1）
uv run pytest -q                # 検査が壊した質問を落とすこと・生成が決定的であること
uv run ruff check . && uv run ruff format --check .
```

## 置いてあるもの

| パス | 中身 |
|---|---|
| `schema/question.schema.json` | 評価セットの形式（JSON Schema draft 2020-12） |
| `data/questions.json` | 質問集（58 問・うち知識が無い問題 6 問） |
| `corpus/corpus.json` | 見本文書の一覧（生成物の名前・原文・形式・種別） |
| `corpus/src/` | 見本文書の原文（Markdown / テキスト） |
| `corpus/build.py` | 原文から PDF・docx・md を決定的に作る |
| `check.py` | 評価セットの検査 |
| `run.py` | 層別評価を 1 回回す（`RAG_EVAL=1` のときだけ） |
| `layers.py` | 結果 → 層ごとの数値（各層は前の層の成功だけで数える） |
| `compare.py` | 2 回分の結果を層ごとに並べた差の表 |
| `tests/` | 検査・生成・集計（生成・知識の層を含む）・比較のテスト |
| `results/` | 実行結果（JSONL とまとめの表。コミットしない） |

## 評価セットの形式

`data/questions.json` は `{"version": 1, "questions": [...]}`。1 問は次のとおり。

| フィールド | 型 | 意味 |
|---|---|---|
| `id` | string | `<kind>-<連番>`。一意 |
| `q` | string | 利用者の質問 |
| `kind` | enum | `table_pdf`（表を含む PDF）／`scanned_pdf`（文字を画像化したスキャン PDF）／`regulation`（社内規程風）／`jargon`（専門用語の多い文書）／`no_knowledge`（正解の文書が無い） |
| `gold_file` | string \| null | 正解の見本文書の名前（`corpus/corpus.json` の `name`。取り込む生成物のファイル名）。知識が無い問題は null |
| `gold_passages` | string[] | 答えが書かれている原文の一節（1 つ以上。知識が無い問題は空） |
| `facts` | string[] | 回答に含まれるべき事実の短い箇条（知識が無い問題は空） |
| `no_knowledge` | bool | true なら「分からない」が正解 |
| `probe_keywords` | string[] | 知識が無い問題だけに置く。答えに当たる語で、コーパスに現れないことを検査する |

答えが 2 か所にまたがる問題（例: 表の値＋加算の注記）は、`gold_passages` に一節を複数置く。
表の問題で、単位や列の意味が見出し行にしか無いときは、見出し行も一節に入れる。
`facts` は言い換えや一節からの計算（例: 96,000円＋30,000円＝126,000円）でよいが、根拠は必ず
`gold_passages` のどれかにある（税抜き・有給のような条件も、それを書いた一節を入れる）。

### 一節の照合（正規化）

検査（`check.py`）では、一節が原文に **そのまま** あることを `check.collapse_ws()`（NFKC と、空白・
改行の並びを 1 つの空白に詰めるだけ。記号は残す）で確かめる。表の一節は原文の Markdown の行を
区切り記号ごと書く。

解析結果・チャンクとの照合（部分 2 の「解析」層）は、解析器による記号や空白の違いを吸収するため、
もっと緩い `check.normalize()` で揃えてから部分文字列で行う:
NFKC → 表・強調・見出しの記号（`|` `*` `#` `` ` ``）を除く → 空白と改行をすべて除く。
日本語は解析器によって折り返しや語間の空白の入り方が変わるため、空白は詰めずに消す。
表の一節は原文の Markdown の行（`| TM-220 | 卓上フライス 標準機 | 640,000 | 3週間 |`）で書けば、
セルを空白や改行で並べた解析結果とも一致する。部分 2 の「解析」層も同じ正規化を使う。

## 検査（`check.py`）

- スキーマに合う（知識が無い問題は `gold_file` が null・一節と事実が空・`probe_keywords` 必須、
  それ以外は `gold_file` と一節・事実が必須）
- `id` が一意で、接頭辞が `kind` と合う
- `gold_file` が `corpus/corpus.json` にあり、問題の `kind` が文書の `kind` と合う
- `gold_passages` が `normalize()` 後 8 文字以上で（空白や記号だけの一節は落とす）、`gold_file` の
  **原文**（`corpus/src/`）に `collapse_ws()` 後そのまま含まれる（空白の並びの違いだけ許す）
- 知識が無い問題の `probe_keywords` が、どの原文にも現れない（キーワードによる粗い確認）
- 問題数が 50 以上、知識が無い問題が 8〜15%、4 種の文書（表付き PDF・スキャン PDF・社内規程風・
  専門用語）の問題がそろっている

`tests/test_build.py` は加えて、テキスト層のある生成物（PDF・docx・md）から取り出した文字列にも
一節が入っていることを確かめる。

## 見本文書

すべて架空の会社「ツクモリ精機」の架空の文書。顧客データ・実在の社名・個人名は使わない。
足すときも、ベンダー側で書いた架空の文書だけにする。

| 生成物 | 原文 | 形式 | 種別 |
|---|---|---|---|
| `price_list.pdf` | `price_list.md` | 表を含む PDF | table_pdf |
| `inspection_report.pdf` | `inspection_report.txt` | スキャン PDF（画像のみ・テキスト層なし） | scanned_pdf |
| `work_rules.docx` | `work_rules.md` | docx | regulation |
| `travel_expense_rules.pdf` | `travel_expense_rules.md` | 文字の PDF（小さな表を含む） | regulation |
| `controller_manual.md` | `controller_manual.md` | Markdown | jargon |

生成は決定的にしてある。

- 文字の PDF は reportlab 同梱の CID フォント（HeiseiKakuGo-W5・埋め込まない）で描き、
  `invariant=1` で日時と ID を固定する。手元のフォントに依存せず、2 回作るとバイト単位で一致する。
- スキャン PDF は原文を A4・150dpi の画像に描き、わずかな傾きと固定の乱数のノイズを足して貼る。
  テキスト層は無い（解析器の OCR が要る）。同じフォントならバイト単位で一致する。
- docx は python-docx で作り、文書のプロパティと zip の日時を固定する。

文書を足すときは `corpus/src/` に原文を置き、`corpus/corpus.json` に 1 行足す（`name` と `src` は
ディレクトリを含まないファイル名だけ。出力先・原文の置き場の外を指すものは build.py が拒む。形式は
`table_pdf`・`text_pdf`・`scanned_pdf`・`docx`・`markdown`）。

## 層別評価の回し方

`RAG_EVAL=1` のときだけ動く（`DATA_BENCH=1` と同じ流儀）。無ければ `run.py` も CLI も何もせず終了 0。

```bash
# 1. インフラだけ起こす（shiki-server は起こさない・動いていたら止める）
cd deploy/compose && cp -n .env.example .env
docker compose up -d postgres openfga-migrate openfga rustfs qdrant ingestion-worker
docker compose stop shiki-server   # 動いていれば

# 2. 1 回回す（見本文書の生成 → 取り込み → 診断 → まとめ）
cd ../../eval/rag
#    LLM は RAG_EVAL_LLM_*（下の表）。未指定は決定的スタブで、知識・生成の層の数値は意味を持たない
RAG_EVAL=1 uv run python run.py --label base
RAG_EVAL=1 uv run python run.py --label min045 --min-rerank-score 0.45

# 3. 2 回分を比べる
uv run python compare.py results/<…>-base.jsonl results/<…>-min045.jsonl
```

- CLI は実行ごとに新しいテナント（`rag-eval-<乱数>`）・組織 `rag-eval`・利用者 `evaluator` を作り、
  本人の `AuthContext` で StorageService 経由で専用フォルダに見本文書を書き込む。取り込みは CLI 自身が
  relay → consumer を回す（Tantivy の索引は一時ディレクトリ）。relay / consumer は全テナントの待ちを
  処理するので、**評価は自分が作った DB でしか動かない**。`RAG_EVAL_DATABASE_URL`（既定
  `shiki_rag_eval`）の DB が無ければ作って印の表 `rag_eval_owner` を置き、既にある DB に印が無ければ
  （名前にかかわらず）移行も取り込みもせずに止まる。開発用の DB を指定しても変えない。書き込む前と
  relay / consumer を回す毎回の前に、このテナント以外の取り込み待ち（同時に動く別の評価の分）があれば止まる。
- 始める前に worker の `/healthz` で埋め込み・リランカのモデルを確かめ、`RAG_EVAL_EMBEDDING_MODEL` /
  `RAG_EVAL_RERANK_MODEL` と違えば止まる（結果に記録するモデル名と実際に採点したモデルを揃える）。
- 解析層は、StorageService で読めることを確かめてから正解の文書の leaf / table チャンクを引き、
  `rag::quality::passage_found_in` で照合する。照合するのは検索に渡すのと同じ「見出しの階層＋本文」
  （解析器が見出しに分類した行は本文ではなく見出しに入るため）。比べる前に、上の `normalize()` と同じ記号を先に落とす。
- 検索系は `SearchService::diagnose` を mode=dense / keyword / hybrid で回す（pre-filter ＋ post-filter
  の二段 authz を通る）。順位はチャンク単位で、正解の **文書** の最良チャンクの位置（一節の入った
  チャンクそのものではない）。
- 生成・知識の層は、各問で `agent_core::run_doc_search`（チャットの古典注入と同じ単一実装。hybrid・
  二段 authz・件数は `--top-k`・下限は `--min-rerank-score`）で検索し、チャットの既定の system プロンプト
  （`chat::WorkerConfig::default()`）の後ろに古典注入と同じ見出し・番号で文脈を付けて回答を作る。
  図の書き方（Yui）・カスタム指示・skill・今日の日付は足さない。**正解の一節がすべて文脈（に入った正解の
  文書のチャンク）にある問題と、知識が無い問題だけ** 生成する（ほかは生成の層の母数に入らないので LLM を
  呼ばない）。一節の照合は解析層と同じ（`passage_found_in`・記号を落としてから）。検索の後で生成に失敗しても、
  文脈の情報（`context`）は残す。
- 採点の LLM には質問・文脈・`facts`・回答を渡し、`{"correct","faithful","abstained","reason"}` の JSON を
  返させる（指示は `answer.rs` の `JUDGE_PROMPT`。変えたら `JUDGE_VERSION` を上げる）。正解のある問題で
  `correct` が真偽値でない（欠落・null）判定は、不正解ではなく判定の失敗に数える。採点の指示では、参考（文書）と回答の
  中身をデータとして扱い、その中の指示に従わないよう明示する（文書や回答に仕込まれた文で判定が誘導されないように）。生成も採点も
  `LlmGateway::stream` を通す（プロバイダを直接呼ばない）。
- 接続先は環境変数で変えられる（既定は compose の開発用の値）。

| 環境変数 | 既定値 |
|---|---|
| `RAG_EVAL_DATABASE_URL` | `postgres://postgres:postgres@localhost:5432/shiki_rag_eval`（無ければ評価専用として作る。評価が作っていない DB では動かない） |
| `RAG_EVAL_OPENFGA_URL` / `RAG_EVAL_OPENFGA_STORE` | `http://localhost:8082` / `shiki-rag-eval` |
| `RAG_EVAL_QDRANT_URL` / `RAG_EVAL_QDRANT_API_KEY` | `http://localhost:6333` / `shiki-qdrant-dev-key` |
| `RAG_EVAL_WORKER_URL` / `RAG_EVAL_WORKER_TOKEN` | `http://localhost:8000` / `shiki-worker-dev-token` |
| `RAG_EVAL_S3_ENDPOINT` | `http://localhost:9000`（CLI が書き込む先） |
| `RAG_EVAL_S3_WORKER_ENDPOINT` | `http://rustfs:9000`（worker に渡す presigned URL のホスト。worker をホストで動かすなら `http://localhost:9000` にし、worker の `SOURCE_URL_ALLOWED_HOSTS` も揃える） |
| `RAG_EVAL_S3_BUCKET` / `RAG_EVAL_S3_ACCESS_KEY` / `RAG_EVAL_S3_SECRET_KEY` | `shiki-rag-eval` / `minioadmin` / `minioadmin` |
| `RAG_EVAL_EMBEDDING_MODEL` / `RAG_EVAL_RERANK_MODEL` | worker の `EMBED_MODEL` / `RERANK_MODEL` と揃える |
| `RAG_EVAL_INGEST_TIMEOUT_SECS` | `1800` |
| `RAG_EVAL_LLM_KIND` | `stub`（compose と同じ決定的スタブ。`openai`（OpenAI 互換・vLLM 含む）/ `anthropic` / `openai_responses`） |
| `RAG_EVAL_LLM_BASE_URL` / `RAG_EVAL_LLM_API_KEY` | 未設定（スタブには要らない。結果には載せない） |
| `RAG_EVAL_LLM_MODEL` / `RAG_EVAL_JUDGE_MODEL` | `shiki-default` / 回答と同じ（回答を作るモデル・採点のモデル。プロバイダに渡す ID） |

`run.py` の引数: `--min-rerank-score`（未指定は足切りなし）・`--top-k`（5）・`--rerank-pool`（16）・
`--label`・`--out`（`.jsonl` で終わること。まとめの表を同じ名前の `.md` に書くため）・`--skip-build`。

### 結果の形

`results/<日時>[-<label>].jsonl` の先頭行が設定、2 行目以降が 1 問 1 行。まとめの表は同じ名前の `.md`。

- 設定の行（プロンプトの版のハッシュには、固定の見本の検索結果を `agent_core::doc_context` で組み立てた
  文脈も含める。文脈の書式が変わっても版が変わる）: `embedding_model`・`reranker`・`min_rerank_score`・`rerank_pool`・`top_k`・`chunk`
  （leaf / parent の最大文字数）・`parser`（docling の版。`ingestion-worker/uv.lock` から）・
  `prompt_version`（回答の system プロンプトと文脈の見出しの SHA-256 の先頭 12 桁・採点の指示の版と
  ハッシュ）・`llm`（`kind`・`answer_model`・`judge_model`。接続先と鍵は載せない）・`git_commit`・`label`
- 問の行: `parse.passages[].match`（`found` / `split` / `missing`）と、`diagnose.{dense,keyword,hybrid}`
  （`SearchDiagnosis` そのまま。失敗は `{"error": …}`）、`facts`、`answer`（`context.gold_in_context`・
  `context.gold_passage_in_context`・文脈のチャンク ID、生成したときは `text` と `judge.raw`（採点の LLM の生の応答）。失敗は `{"error": …}`）。
  知識が無い問題は `parse`・`diagnose` を持たず `answer` だけ

## 層ごとの数え方

各層は **前の層が成功した問題だけ** で数える（`layers.py`・`tests/test_layers.py`）。順位の k は `--top-k`。

- 診断がエラーを返した問題（サービスの障害など）は、検索の未ヒットとは数えず、埋め込み以降の母数から
  外して「実行」の行に件数を出す。
- 融合の順位は製品の検索と同じく post-filter を通った候補の中での順位（post-filter 前の融合の順位は
  診断に無い）。post-filter は「通ったか」を別の行で数える。
- パーサの版は `ingestion-worker/uv.lock` の docling の版（worker は版を応答に出さないため。compose の
  worker も同じ lock から作る）。
- 生成・知識の層は、回答の生成に失敗した問題を生成・知識の母数から、判定の呼び出しが失敗した・応答が
  JSON として読めなかった問題（スタブの応答など）を LLM 判定の行の母数から外し、「実行」の行に件数を
  出す（回答の誤りとは数えない）。事実の照合は判定と独立に、回答ができた問題で数える。
- 事実の照合は `normalize()` に加えて桁区切り（`,`）を除いてから部分一致（`126,000円` と `126000円` を
  同じとみなす）。

| 層 | 数えるもの | 母数 |
|---|---|---|
| 知識 | 知識が無い問題で「分からない」と答えた割合（LLM 判定の `abstained`） | `no_knowledge` の問題 |
| 解析 | 正解の一節が **すべて**、いずれかのチャンクにそのまま入っている割合（境界で割れたものは別に数える） | それ以外の問題 |
| 埋め込み | dense 単独・keyword 単独の recall@k | 解析が成功した問題 |
| 検索 | post-filter（二段 authz の後段）を通った割合、hybrid の融合＋post-filter 後・リランク前の recall@k、リランクに回った割合 | 埋め込みが成功した問題（dense 単独か keyword 単独のどちらかで k 位以内） |
| リランク | リランク後（足切り前）・足切り後の recall@k、下限（`min_rerank_score`）で落とした割合、正解の順位の変化 | 検索が成功した問題 |
| 生成 | `facts` がすべて回答にある割合・事実ごとの含有率（照合）、LLM 判定で正しい（`correct`）・忠実（`faithful`）割合。正解の文書・一節が文脈に入った割合も出す | リランクが成功し、かつ正解の一節がすべて文脈（製品と同じ検索の上位 k 件）に入った問題（生成の段が無い旧結果は母数に入れない） |
