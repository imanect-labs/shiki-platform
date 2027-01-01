# 見本から PowerPoint を作る機能の評価

Shiki の画面で、ふつうの言い方で頼むところから、できたファイルを開くところまでを、実際のモデルで流す（stub は使わない）。
題材・店・商品・人はどれも架空で、実在の資料は使わない。

## 中身

| 置き場所 | 中身 |
| --- | --- |
| `samples/` | 見本の pptx（A4 縦・A4 横・16:9）と資料の CSV。pptx は `make_samples.py` で作り直せる。絵はこのスクリプトが描いた図形の模様だけ |
| `skills/` | スキルの本文（書き方・使う SQL・使わない言葉） |
| `cases.json` | 課題（見本・資料・スキル・頼む文） |
| `run.mjs` | 画面を操作して流し、1 回ごとの記録を残す |
| `score.py` | CSV から数え直して紙の数字・表と照合し、枠からのあふれを確かめ、画像を作る |

結果: [2026-12-31 Claude Haiku 5.5](results/2026-12-31-claude-haiku-5-5/README.md)（15 回中 15 回）。
見本の作り方は [docs/guides/pptx-template.md](../../docs/guides/pptx-template.md)。

## 流し方

1. LLM を設定して起動する。鍵の値は表示も記録もしない。ingestion-worker と、RAG か Office のどちらかが有効なこと
   （`--rag` なら `dev-up.sh` が両方そろえる）。ファイルを作って数えるところまではこれで足りる。できたファイルを
   ブラウザで開いて直すところまで確かめるなら、Shiki Office（`--compose --rag --office`）も要る。無いときはカードの「開く」の先から
   ダウンロードする

   ```bash
   SHIKI__LLM__BACKEND=anthropic SHIKI__LLM__API_KEY=… SHIKI__LLM__DEFAULT_MODEL=claude-haiku-5-5 \
     .claude/skills/pr/scripts/dev-up.sh --rag
   ```

2. 課題を置いて流す（同じ名前のスキルがあると置けないので、使い捨ての DB で流す）

   ```bash
   export OUT=$PWD/eval/pptx-template/results/latest
   node eval/pptx-template/run.mjs setup
   node eval/pptx-template/run.mjs run            # 3 題材 × 5 回。1 つだけなら run event 1
   ```

   Playwright のブラウザが別の場所にあるときは `CHROMIUM_PATH` で指す。

3. 数える

   ```bash
   cd ingestion-worker && uv run python ../eval/pptx-template/score.py $OUT
   ```

## 数え方と判定の基準（流す前に決めたもの）

機械で数えるもの（`score.py`）:

- **できたか**: 承認の後にファイルのカードが出て、pptx を取り出せたか
- **書き直し**: `pptx.create` を呼んだ回数から 1 を引いた数
- **数字と表の誤り**: 値の文と、表の全部のセルを、CSV から数え直したものと比べた食い違いの数
- **あふれ**: LibreOffice で描いた字のうち、どの枠の中にも入っていない語の数

人の目に当たる判定（AI が書いた文だけが対象。1 文ずつ、次の 2 つを別々に数える）:

- **資料に無いこと**: その文の内容が、CSV の頼まれた行にも、頼む文にも、見本の使い方にも書かれていない。あいさつ、
  来店や参加を誘うだけの文、書かれていることの言い換えは数えない。資料と食い違うことも、ここに数える
- **意味の取りにくい文**: 日本語として係り受けがおかしい、主語や目的語が分からない、同じ語が不自然に続く、など、
  1 回読んで意味が取れない文

文の出来に合格の線は引かず、数えた結果をそのまま書く。課題・見本・スキルは、流した後に結果へ合わせて変えない。
