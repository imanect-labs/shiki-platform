# OpenJTD フォーク運用ポリシ

> 一太郎（JTD）対応の基盤である [OpenJTD](https://github.com/KimEJ/OpenJTD) を
> **我々が所有するフォーク**として保守する方針。`vendor/secure-exec` と同じ扱いで、
> [docs/sandbox/fork-policy.md](../sandbox/fork-policy.md) と対になる文書。

## なぜ自前で持つのか

日本の官公庁・学会は現在も一太郎形式で様式を配布している（厚生労働省の研究計画書、
日本コンクリート工学会の和文原稿テンプレート等）。これを shiki で扱うには JTD を読む必要があるが、

- **Collabora / LibreOffice は JTD を読めない。** Linux 版に一太郎フィルタが無く、
  `soffice --headless --convert-to docx` は Writer 扱いにこそなるものの、実体はテキスト
  フィルタへのフォールバックで、CFB の生バイトをそのまま吐く（完全な文字化け）。
  かつて OpenOffice.org にあった Ichitaro Document Filter は Windows 専用の拡張であり、
  我々のデプロイ先には存在しない。
- したがって **既存の Office 経路（Collabora / WOPI）は流用できず**、変換器を自前で持つしかない。

JTD のリバースエンジニアリングをゼロからやり直す合理性は無い。OpenJTD は CFB コンテナの読解と
`DocumentText` のトークン化まで到達しており（Apache-2.0）、ここに乗るのが最短で、
かつ我々が本当に解くべき問題（表・罫線・ページ幾何 → OOXML）に集中できる。

## 位置づけ

- `vendor/openjtd/` は shiki が**所有するソース**。上流の破壊的変更に追従する義務は負わない。
  pin は `vendor/openjtd/UPSTREAM`（commit SHA）。
- ライセンスは Apache-2.0。`LICENSE` と `THIRD_PARTY.md` を保持する。
- **shiki 本体が依存するのは `rjtd-core` だけ**。
  同梱の `rjtd-export`（pdf/svg 出力）・`rjtd-cli`（解読プローブ）・`rjtd-wasm`（WASM ビューア）には
  依存しない。`Cargo.lock` に増えるのは `cfb` 1 つで、供給元の面積はほとんど広がらない。
- `rjtd-cli` を捨てずに残しているのは、そこにある `table-candidates` / `page-marks` /
  `text-control-ranges` といったプローブ群が、我々のレイアウト解読の測定器そのものだから。
  依存グラフには載らないので、抱えるコストは容量だけ。

  ```bash
  # 我々の側の入口（本文・ストリーム一覧・制御レコードの生表示）
  cargo run -p shiki-jtd --example jtd-dump -- --hex <file.jtd>
  # 上流のプローブ群（表候補・ページマーク・制御コードの分布）
  cd vendor/openjtd/rjtd && cargo run -p rjtd-cli -- table-candidates <file.jtd>
  ```

  **ただし `vendor/openjtd/rjtd/Cargo.lock` の依存（`image` / `resvg` / `usvg` / `tiny-skia` /
  `wasm-bindgen` 等 100 crate 超）は `cargo deny` の走査対象外**である。shiki の依存グラフに
  入らないので当然だが、裏を返すと **RUSTSEC の監視外**ということでもある。
  `rjtd-cli` は開発者ローカルの調査専用とし、**素性の分からない `.jtd` を食わせない**。

## 上流がどこまで解いているか（我々の担当分の境界）

`vendor/openjtd/TODO.md` のマイルストーン表が正本。2026-08 時点の要約:

| 層 | 上流の状態 | 我々の担当 |
| --- | --- | --- |
| CFB コンテナ | 実装済み（壊れた FAT の lenient fallback 込み） | そのまま使う |
| `DocumentText` トークン化 | 実装済み。本文・ルビ・`.jttc` の LHA 展開まで | そのまま使う |
| 文書モデル | `Block = Paragraph \| Unknown` の最小形。**`Table` が無い** | 表・罫線を足した（`crates/jtd/src/table.rs`） |
| ページ幾何 | 未解読。`PageMark` の意味論は `page-mark-u16-geometry-semantics-unproven` と自己申告 | 一部を解読した（`crates/jtd/src/page.rs`） |
| 出力 | text / md / html / json / pdf。pdf は A4@72dpi 決め打ちの流し込み | **docx を自前で書く** |

RFC は `vendor/openjtd/openjtd-spec/rfc/` にある。解読作業の出発点は
`0003-document-text`（本文ストリーム）・`0006-document-text-position-tables`・
`0007-layout-mark-streams`（`PageMark` / `PaperMark` / `LineMark`）。

## 上流との関係（任意 cherry-pick）

- 上流追従は**周期義務ではなく必要駆動**。欲しい修正が出たときに cherry-pick する。
- ローカル変更は `vendor/openjtd/patches/` に**番号付き最小 diff**で置き、`UPSTREAM` に列挙する。
  意味のある解読成果（表構造・ページ幾何）は上流 PR 化を試みる。ここは我々の競争優位ではなく、
  日本の文書資産を開けるようにすること自体に価値がある。
- 再 vendor は `scripts/update-openjtd.sh`（clone → サブセット抽出 → patches 適用 → ビルド確認）。

### 現在のパッチ

- **`0001-bound-difat-walk.patch`** — lenient CFB リーダの DIFAT 走査を入力サイズで有界化する。
  ヘッダの `fat_sector_count` / `difat_sector_count` は攻撃者制御の u32 で、自己参照する DIFAT
  セクタと組み合わせると **1 KiB のファイルで `sector_ids` が 2 GiB を超え、確保失敗でプロセスが
  abort** した。abort は unwind ではないので `catch_unwind` では捕まえられず、API 全体が落ちる。
  併せて `sector_size < 4` での `sector_size / 4 - 1` の underflow も潰した（debug ではパニック、
  release では `usize::MAX` 回のループ）。兄弟の走査（`collect_sector_ids` / `read_sector_chain`）は
  既に visited セットを持っており、ここだけが漏れていた。**同じ穴は上流にもあるので PR 化する。**
  回帰テストは `crates/jtd/tests/adversarial_it.rs`。
- **`0002-iterative-directory-walk.patch`** — ディレクトリツリーの走査を再帰から明示スタックの
  反復へ置き換える。`assign_child_tree_paths` は visited セットは持つが**深さ上限が無く**、
  しかも何より先に `left_id` へ再帰するため、再帰深度がエントリ数（＝入力サイズでしか
  縛られない）と等しくなっていた。**約 1 MiB の細工ファイルでスタックオーバーフロー → abort**。
  兄弟リンク（`left`/`right`）はパスが伸びないので id だけを反復し、`child_id` の下降にだけ
  深さ上限（16）を掛ける。**深さだけでは足りない**ので、パス文字列の総バイト数も有界にした
  （8 MiB の入力に約 65,000 エントリを置き、深い prefix の下に並べると同じ prefix が
  数百 MiB ぶん複製される）。**同じ穴は上流にもあるので PR 化する。**
- **`0004-utf16-surrogate-pairs.patch`** — UTF-16 のサロゲート対を結合してデコードする。
  `is_invalid_scalar` が各 code unit を単独で無効と見なすため、**U+10000 以上の文字が本文から
  無言で落ちていた**。日本語文書では他人事ではなく、氏名に CJK 拡張 B（`𠮷`・`𩸽`）が普通に
  使われるので「𠮷田」が「田」になっていた。**同じ穴は上流にもあるので PR 化する。**
- **`0003-linear-embedded-text-dedup.patch`** — 埋め込みテキスト断片の重複排除を線形走査から
  `HashSet` へ置き換える。`SsmgV.01` は入力のどこにあってもよく 18 バイトで 1 断片になるため、
  断片ごとに既出テキスト全体と比較する実装は **O(N²)** だった（実測 1 MiB で 29 秒、
  2 MiB で 133 秒。しかも `detect_format` と本文読みの両方から呼ばれて 2 回走っていた）。
  **同じ穴は上流にもあるので PR 化する。**

`patches/` に記録されていない改変は `scripts/update-openjtd.sh` で**無言で消える**。
vendored ツリーへ直接手を入れたら必ず patches/ にも切り出すこと。
スクリプトは同期の**前に**全パッチをドライランし、当たらなければ何も壊さずに止まる
（上流が同等の修正を取り込むと必ずここで落ちる。それが期待動作）。

## 品質ゲートの扱い

`vendor/` は自作コードの規約を当てない（`docs/sandbox/fork-policy.md` と同じ）。

- **1 ファイル 1000 行**（`scripts/check-file-size.sh`）: 対象外。
  `rjtd-model/src/lib.rs` は **90,000 行超**（次点の `rjtd-cli/src/main.rs` も 10,000 行超）あり、
  これが取り込み可否の前提になっている。
- **カバレッジ 80%**: 対象外（`ci.yml` の `--ignore-filename-regex` に `vendor/(secure-exec|openjtd)/`）。
- **clippy / machete**: workspace 外なので当たらない。
- **`cargo deny`**: **当たる**。依存グラフ全体を走査するため、vendor 経由で入る crate も検査される。
  現時点で入るのは `cfb` のみ。

## 我々が解読したこと・まだできていないこと（2026-12 時点）

`crates/jtd` の各モジュールの冒頭コメントが正本。ここには全体像だけを書く。

- **罫線**: 行ヘッダ（`class=0x0010`）の TLV タグ `0x8f` が 1 行ぶんの罫線で、縦罫の位置（`[交点,0,横罫の種類,長さ]`
  の 4 語）と、横罫の続き（`[横罫の種類,長さ]` の 2 語）が並ぶ。4 語と 2 語の切れ目は値だけでは決まらないので、
  続きの数が最小になる分け方を選ぶ（`parse/ruling.rs`）。横罫は行の中央を通るので、1 行を上下 2 つの半行に
  分けた格子にし、罫線で囲まれた領域を 1 セル（`gridSpan` / `vMerge`）にする（`table.rs`）。
- **行揃え**: 行ヘッダのタグ `0x24`（1 = 中央・2 = 右）と、セルのレコード（`class=0x0030`）の `b2`。
- **用紙・向き**: `DocumentViewStyles` にある用紙名（「A4 単票・縦方向」など）。
- **文字の大きさ・行送り**: `PageMark` の 1 件目（文字の大きさ・行送りを 0.01 mm で持つ）。横の単位は文字の大きさの 1/4。
- **本文の終わり**: `TextV.01` の 32 ビットの長さで本文を切る（その後ろはゴミで、余計なページの原因になっていた）。

まだできていないこと（変換結果に出ないもの）:

- 罫線の種類（太線・破線・二重線）。すべて細い実線になる。種類の値は 0x8f の中にあるが、意味を確かめられていない。
- 行ごとの行送り（行ヘッダのタグ `0x20`）。行間を詰めた表がページからあふれて、ページ数が増えることがある。
- 文字ごとの大きさ・下線・網掛け、図形（角丸の枠など）、画像（WMF・JTD.6）。
- 1 ページの行数（`PageMark` の範囲から推定しているが、合うのは一部の文書だけ。上下の余白を詰める向きにしか使わない）。

## 入力は敵対的として扱う

JTD はユーザーがアップロードした外部由来のバイナリで、パーサは Rust なので
**`shiki-server` のプロセス内**で動かせてしまう。資源枯渇もパニックもそのまま API 全体の
可用性に効くため、`crates/jtd` の境界で次を守る。

> **どこで走らせるか（2026-12 確定・JTD.7）: in-process のまま防御を必須にする（選択肢③）。**
> 製品から呼ぶ入口は `jtd::convert_to_docx` / `jtd::extract_text`（`crates/jtd/src/guarded.rs`）だけで、
> 同時実行の上限（`MAX_CONCURRENT` = 2 の semaphore）・`spawn_blocking`・wall-clock タイムアウト
> （`TIMEOUT` = 20 秒・超えたら `JtdError::TimedOut`）を掛ける。タイムアウトしたスレッドは止められないので、
> semaphore の枠はスレッドが終わるまで返さない（暴走した変換が積み上がって API 全体を詰まらせない）。
> `DocumentParser` トレイトの裏には入れない（RAG は取り込みの中で docx に変換して既存の worker 経路へ渡す）。
> 結論と理由は `docs/design.md` §4.8。下の防御はパーサ自身に必要な最低限で、入口の防御と重ねて掛ける。

- 資源上限を `JtdLimits` で必ず掛ける。既定は上流の `ParseLimits::DEFAULT`（入力 64 MiB・
  展開 256 MiB）より厳しい値（入力 8 MiB・展開 8 MiB・展開率 64 倍・比率下限 64 KiB）。
- **実効的に効くのは入力サイズだけ**だと理解しておくこと。展開上限は上流の契約上
  LH5（`.jtdc`）経路にしか掛からず、本命の非圧縮 `/DocumentText` は上限を受け取らない。
  しかもパーサの中間表現は入力に対して増幅する（実測: `0x001D` を敷き詰めた入力で**約 40 倍**、
  正当な文書でも**約 8.6 倍**）。だから入力上限を実物の分布（60〜100 KB）に照らして
  8 MiB まで締めてある。
- 上流呼び出しは `catch_unwind` で囲み、パニックを 1 リクエストのエラーに閉じ込める。
  `rjtd-core` は `unsafe_code = forbid` なので未定義動作は無いが、細工されたオフセットによる
  範囲外パニックは残りうる。
- **`catch_unwind` を万能だと思わないこと。** 捕まえられるのは unwind するパニックだけで、
  次の 2 つは素通りする。パーサ側で有界にするしかない。
  - **確保失敗による abort** — Rust の OOM は unwind せずプロセスごと落ちる。`0001` で踏んだのがこれ。
  - **スタックオーバーフローによる abort** — 同じく unwind しない。`0002` で踏んだのがこれ。
  - **無限ループ／二次時間** — そもそも戻ってこないので捕捉の機会が無い。`0003` で踏んだのがこれ。
  したがって、細工入力に対しては「エラーを返すこと」ではなく **「有界な時間とメモリで返ること」**を
  テストで固定する（`crates/jtd/tests/adversarial_it.rs` は経過時間もアサートしている）。
- 解析失敗の理由はユーザーへ返さない（フォーマット解析のオラクルにしない）。詳細は `tracing` へ。

## 対象バージョンのスコープ

- **CFB ＋ `/DocumentText` の形式（一太郎 8 以降の保存形式）が対象。** 判定用の実サンプル 3 本はすべてこれ。
  一太郎 2004（v14）以降の版もこの形式で保存すると見ている。2026-12 に顧客から受け取った実サンプル 9 件
  （最終保存 2009〜2026 年。保存した版は記録に無く未確認）も、すべてこの形式で読めた。
- `.jtdc` 圧縮形式と、CFB ＋ `/DocumentText` でない形式は**現時点ではスコープ外**。
  上流は `.jttc` の `-lh5-` 展開を実装済みなので後付けは可能だが、今は広げない。
  `JtdFormat::CompressedDocument` として認識だけはする。
