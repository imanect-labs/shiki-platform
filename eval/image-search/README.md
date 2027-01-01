# 画像検索の埋め込みの評価（実装前の測定）

日本語の問いから、写真・イラスト・図を探せるかを測る。画像 366 枚（写真 174・イラスト 142・図と画面の写し 50）、
問い 97 問（答えあり 82・答えなし 15）。問いと正解の表はモデルに通す前に固定した（`data/queries.json`）。
正解は 1 人（AI）が画像の一覧を目で見て付けた。

写真は PD12M（CC0 / Public Domain。2 枚だけ Openclipart）、イラストは Openclipart（CC0）、図は `diagrams.py` の自作。画像そのものは
リポジトリに置かず、`fetch.py` が `data/manifest.json` のとおりに取り寄せて中身のハッシュを確かめる。

## 流し方

Python 3.12。図を描くのに日本語フォントの WenQuanYi Zen Hei が要る（Debian / Ubuntu なら `apt install fonts-wqy-zenhei`）。
ほかのフォントや、`requirements.txt` と違う版では、画像のハッシュが合わなくなることがある。Ubuntu 24.04 と Debian 13（どちらも x86_64、
フォントは fonts-wqy-zenhei 0.9.45-8）で、366 枚すべてが合うことを確かめた。

```bash
cd eval/image-search
uv venv --python 3.12
uv pip install torch==2.16.0 torchvision==0.29.2 --index-url https://download.pytorch.org/whl/cpu
uv pip install -r requirements.txt
source .venv/bin/activate

python fetch.py                   # 366 枚をそろえ、全部のハッシュを確かめる
python embed.py eg2 --tokens 70   # 140・280 も同じ。4 コアの CPU で約 5 分・10 分・20 分
python score.py                   # 下の表と、その内訳を出す
python threshold.py eg2_70        # 「近いものが無い」の線
python contention.py --image-threads 2 --text-threads 2 --image-prefix "nice -n 19"   # 画像の取り込み中の、文書の検索の遅れ（約 2 分）
taskset -c 2,3 python contention.py --image-threads 2 --text-threads 2 --image-prefix "taskset -c 0,1"   # コアを分ける
```

- モデルを流さずに表だけを出し直すなら `python score.py --from-results`（`results/` に入っている採点と速さを使う）
- clip-japanese-base は、配布元のコードが transformers 5 系で動かない。画像をそろえたあと、別の環境で流す。
  このモデルは配布元のコードを手元で実行するので、そのコードが読みに行く先も含めて版を固定してある

  ```bash
  uv venv --python 3.12 .venv-clip && source .venv-clip/bin/activate
  uv pip install torch==2.16.0 torchvision==0.29.2 --index-url https://download.pytorch.org/whl/cpu
  uv pip install -r requirements-clip.txt
  python embed.py clip
  ```

- 埋め込みに NaN や、採点に使う次元（768・256）で長さ 0 のものがあれば、保存も採点もせずに、どれかを示して止まる
- 画像と埋め込みは `set/` に置く（リポジトリには入れない）。`score.py` の速さの列は、流した機器の速さになる

## 結果（2026-12-31・CPU 4 コア・float32・GPU は未確認）

上位 5 件に正解が入った割合（%）。

| 設定 | 全体 | 写真 (34) | イラスト (28) | 図・画面 (20) | 1 位が正解 | 画像（枚/秒） | 問い 1 件 |
|---|---|---|---|---|---|---|---|
| EmbeddingGemma 2・70 トークン・768 次元 | 98.8 | 100 | 96.4 | 100 | 87.8 | 1.58 | 53 ms |
| 同・256 次元 | 96.3 | 100 | 89.3 | 100 | 85.4 | 同じ | 同じ |
| 140 トークン・768 次元 | 96.3 | 100 | 89.3 | 100 | 91.5 | 0.71 | 44 ms |
| 同・256 次元 | 96.3 | 100 | 89.3 | 100 | 89.0 | 同じ | 同じ |
| 280 トークン・768 次元 | 97.6 | 100 | 92.9 | 100 | 92.7 | 0.34 | 46 ms |
| 同・256 次元 | 96.3 | 100 | 89.3 | 100 | 92.7 | 同じ | 同じ |
| clip-japanese-base・512 次元 | 95.1 | 100 | 92.9 | 90.0 | 80.5 | 11.0 | 16 ms |

設定どうしの差は 1〜3 問分で、この問いの数では優劣を言い切れない。メモリは EmbeddingGemma 2 が約 3.1 GB、
clip-japanese-base が約 1.3 GB（プロセス全体の最大）。

### 「近いものが無い」の線（70 トークン・768 次元）

- 線を 0.68 に置くと、答えのある問いの 95% を残し、答えの無い 15 問の 93% を断れた
- ただし、答えのある問いから正解の画像だけを抜くと（似た画像は残る）、断れたのは 59%
- 最高点は画像の枚数とともに上がる（答えの無い問いの平均で 50 枚 0.634 → 366 枚 0.657）。枚数が増えると線は甘くなる

### 文書の検索への影響（4 コアを共有）

`contention.py` で、各場面を 30 秒ずつ測った（出力は `results/contention.txt`）。問いは 0.25 秒ごとに届くものとし（120 件）、前の問いが
終わっていなければ待たせる。画像は、写真・イラスト・図から 2 枚ずつの同じ 6 枚を、同じ順で先頭から繰り返す。問いと画像は同じ時刻に始め、
同じ締切までに終わった件数だけを数える。7 つの条件を順に測り、これを 3 回繰り返した。表は 3 回の最小〜最大。
スレッド数は「文書の側 / 画像の側」。

| 画像の取り込み（別プロセス） | スレッド | 問いの計算・画像なし（中央値） | 問いの計算・画像あり（中央値） | 同（p95） | 届いてから答えるまで・画像あり（p95） | 120 件のうち締切までに答えた問い | 画像（枚/秒。単独 → 同時） |
|---|---|---|---|---|---|---|---|
| 手当てなし | 4 / 4 | 7〜8 ms | 18〜600 ms | 602〜619 ms | 3.9〜16.8 秒 | 49〜97 件 | 1.57〜1.87 → 0.00〜0.93 |
| 手当てなし | 4 / 2 | 7〜8 ms | 108〜600 ms | 602〜608 ms | 6.5〜13.2 秒 | 68〜114 件 | 0.90〜0.97 → 0.37〜0.57 |
| 手当てなし | 4 / 1 | 7〜9 ms | 81〜176 ms | 411〜530 ms | 411〜701 ms | 119〜120 件 | 0.50〜0.53 → 0.47〜0.53 |
| `nice -n 19` | 4 / 2 | 7〜8 ms | 144〜152 ms | 243〜329 ms | 243〜360 ms | 120 件 | 0.97〜1.00 → 0.60〜0.63 |
| `nice -n 19` で、文書の側を 2 スレッドに絞る | 2 / 2 | 8〜9 ms | 8〜10 ms | 10〜13 ms | 10〜13 ms | 120 件 | 0.97〜1.07 → 0.97〜1.07 |
| `chrt -i 0`（空いているときだけ動かす） | 4 / 2 | 7〜8 ms | 7〜11 ms | 12〜63 ms | 12〜63 ms | 120 件 | 0.97〜1.00 → 0.90〜1.00 |
| `taskset` で使うコアを分ける（2 と 2） | 2 / 2 | 8〜9 ms | 8〜9 ms | 12〜14 ms | 12〜14 ms | 120 件 | 0.97〜1.07 → 1.03 |

- **優先度を `nice` で下げるだけでは、遅れは防げない。** 文書の側のスレッドも絞って 2 つの合計をコア数に収めるか、`chrt -i 0` か、
  コアを分けると、画像なしに近くなる
- はじめの測定では `nice -n 19` で 4 / 8 ms と出ていたが、間を空けずに問いを送り、0.2 秒ほどしか見ていなかった。
  休みなく送り続けると画像の側がほとんど進まないので、同時に動かしたときの遅れを見たことにならない
- 手当てなしでは、同じ条件でも回によって大きく揺れる（4 / 4 の中央値は 18〜600 ms）。一方 p95 は、4 / 4 と 4 / 2 のどの回も約 600 ms だった
- `chrt -i 0` は、3 回のうち 1 回だけ p95 が 63 ms に延びた。スレッドを絞る・コアを分ける、の 2 つは 3 回とも 14 ms 以下だった
- 1 台の仮想マシンでの結果。本番の機器では測り直す

### ライブラリを上げたときの、今の文書のモデルの出力

`ingestion-worker/uv.lock` の Linux の版（`transformers` 5.13.0・`sentence-transformers` 5.6.0・torch 2.12.1）と、
`requirements.txt` の版（5.27.1・6.3.0・torch 2.16.0）で、Ruri と reranker の出力の差は 2e-7 以下だった
（`ruri_versions.py` を両方の環境で流して比べた。モデルの版は同じものに固定）。Docling の解析結果が変わらないかは未確認。

## GPU での測り方（結果は未確認）

GPU ではまだ測っていない。次の手順で、CUDA の使える NVIDIA の GPU が 1 枚あれば測れる。

計算の型は bfloat16 に固定してある。float16 は、値があふれて NaN になりうるので選べない。
bfloat16 を計算できない GPU では、理由を出して止まる。

### 1. 環境

新しい環境を作る。CPU 版の torch が入った環境に重ねて入れても、CUDA 版には替わらない。
Linux では、入れ元を指定しなければ CUDA 版の torch が入る。画像は「流し方」と同じく `fetch.py` でそろえる。

```bash
uv venv --python 3.12 .venv-gpu && source .venv-gpu/bin/activate
uv pip install torch==2.16.0 torchvision==0.29.2
uv pip install -r requirements.txt
python -c "import torch; print(torch.cuda.get_device_name(), torch.cuda.is_bf16_supported(including_emulation=False))"
```

ほかのプロセスが GPU を使っていないことを、`nvidia-smi` で先に確かめる。

### 2. GPU メモリ、1 枚と 1 問の時間

```bash
python embed.py eg2 --tokens 70 --device cuda   # 140・280 も同じ
python score.py --device cuda                   # CPU の表と比べ、bfloat16 で精度が落ちていないかを見る
```

`embed.py` が最後に出す JSON を読む（`set/speed.jsonl` にも残る）。

| 見るもの | 項目 |
|---|---|
| 画像 1 枚の時間（中央値 / p95、秒） | `img_med_s` / `img_p95_s` |
| 問い 1 件の時間（中央値 / p95、ミリ秒） | `q_med_ms` / `q_p95_ms` |
| GPU メモリの最大（計算に使った分 / torch が確保した分、GB） | `gpu_allocated_gb` / `gpu_reserved_gb` |

- 値が壊れていれば（NaN など）、JSON を出さずに止まる
- 時間は、結果が CPU に戻るまでを 1 件ずつ測ったもの。画像の縮小などの前処理（CPU）は入り、ファイルを開く時間は入らない。
  最初の数件は捨ててある
- 上の GPU メモリには、CUDA 自体が使う分が入らない。GPU に載るかを決めるときは、流している間に別の端末で
  `nvidia-smi --query-compute-apps=pid,used_memory --format=csv -l 1` を動かし、最大の値を使う

### 3. ほかのモデルと同時に動かしたときの遅れ

文書の検索の Ruri と画像の埋め込みを、別々に動かしたときと同時に動かしたときで比べる（「問いだけ」「画像だけ」「両方」を 30 秒ずつ）。

```bash
python contention.py --image-device cuda --text-device cuda   # 同じ GPU を分け合う
python contention.py --image-device cuda --text-device cpu    # 画像だけ GPU（今の ingestion-worker は Ruri を CPU で動かす）
```

- 「問いだけ」と「両方」の問いの差が、文書の検索の遅れ（「計算」は 1 件の計算、「待ちを含む」は届いてから答えるまで）。「画像だけ」と「両方」の枚/秒の差が、画像の側の遅れ
- ここの枚/秒には画像のファイルを開く時間が入るので、2. の `img_per_s` とは比べない
- `nice` は CPU の順番だけを変え、GPU の順番は変えない。`--image-prefix "nice -n 19"` は、前処理の分にだけ効く
- 2 つのモデルを合わせた GPU メモリは、2. と同じ `nvidia-smi` で見る
- GPU に LLM など別のモデルも載せる予定なら、それに問い合わせを流しながら 2. をもう一度測る
- 問いの届く間隔は `--interval`（秒）で変えられる

### 4. 結果の書き方

GPU の名前と、次の表をここに足す。

| 設定（GPU・bfloat16） | 上位 5 件に正解 | 画像 1 枚 | 問い 1 件 | GPU メモリ（nvidia-smi） | 文書の問いの遅れ（問いだけ → 両方） |
|---|---|---|---|---|---|
| 70 トークン・768 次元 | 未確認 | 未確認 | 未確認 | 未確認 | 未確認 |
