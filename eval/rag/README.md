# RAG 層別評価

RAG の誤回答が解析・埋め込み・検索・リランク・生成のどの層で起きているかを数字で切り分けるための
評価基盤。ここ（部分 1）には **正解付きの評価セットの形式・見本文書・質問集・その検査** だけを置く。
ランナーと層ごとの集計は部分 2・3 で足す（下の「層ごとの数え方の予定」）。

製品コード（`crates/`・`web/`・`ingestion-worker/`）には触らない。PR の CI でも回さない。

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
| `tests/` | 検査と生成のテスト |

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

## 層ごとの数え方の予定（部分 2・3 で実装）

実行は `RAG_EVAL=1` のときだけ（`DATA_BENCH=1` と同じ流儀）。各層は **前の層が成功した問題だけ**
で数える。検索系の数値は Python で書き直さず、製品の検索経路の診断（Rust 側）を呼ぶ。

| 層 | 数えるもの | 対象 |
|---|---|---|
| 知識 | 知識が無い問題で「分からない」と答えた割合 | `no_knowledge` の問題 |
| 解析 | 正解の一節がいずれかのチャンクに（正規化後）入っている割合 | それ以外の問題 |
| 埋め込み | dense のみ・keyword のみの recall@k | 解析が成功した問題 |
| 検索 | 融合・二段 authz 後・リランク前の recall@k | 解析が成功した問題 |
| リランク | 前後の recall@k・正解の順位の変化・下限（`min_rerank_score`）で落とした割合 | 検索が成功した問題 |
| 生成 | LLM 判定（llm-gateway 経由）＋`facts` の照合で正しさ・忠実さ | 正解が文脈に入った問題 |

実行ごとに設定（パーサの版・埋め込みモデル・チャンク設定・リランカと下限・プロンプトの版・LLM）を
記録し、結果は JSONL とまとめの表で出す。2 回分の結果を層ごとに並べた差の表も出す。
