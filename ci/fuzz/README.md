# ファジング

機械で変異させた入力を大量に流し、パニック・abort・ハングを見つける（[cargo-fuzz](https://rust-fuzz.github.io/book/)）。
外から届くバイト列を、サーバーのプロセスの中で読む所を対象にする。

## 役割の分担

| どこで | 何をするか |
|---|---|
| CI（`.github/workflows/fuzz.yml`） | ビルドと、`seeds/` の見本の実行。fuzz クレートか、それが読むクレートの変更で動く |
| CI の外（定期の作業・手元） | 新しい入力の探索。下の表の全対象を回す |

**探索を GitHub Actions に足さない。** ログと成果物は公開されるので、未修正の不具合の再現入力を配ることになる。見つけた入力（`artifacts/`）は、直しが main に入るまで Issue・PR・見本に載せない。

## 対象の一覧

この表が正本で、CI と `scripts/fuzz_targets.py` が読む。行を足すほかに、登録する場所は無い。

<!-- fuzz-targets:begin -->
| 対象 | クレート | 確かめること | 長さの上限（バイト） | 1 件の上限（秒） | メモリの上限（MB） |
|---|---|---|---|---|---|
| fuzz_frames | crates/script-runtime | ホスト関数の呼び出しの検証（`frames.rs`）が、どんな api 名・引数の JSON でも落ちない（フレームのデコードは通らない） | 4096 | 10 | 1024 |
| fuzz_compile | crates/script-runtime | script のコンパイルが、どんなソースでも落ちない | 4096 | 10 | 1024 |
| fuzz_open | crates/jtd | 一太郎ファイルの読み取りが、どんなバイト列でも落ちず、時間とメモリの上限の中で返る | 65536 | 10 | 1024 |
<!-- fuzz-targets:end -->

長さの上限は、探すときの入力の大きさ。これを超える見本は `run` には渡さず、`smoke` だけが元の長さで流す。1 件の上限は、最適化なしで動かす `smoke` では 6 倍にする。

## 動かし方

```sh
rustup toolchain install "$(python3 scripts/fuzz_targets.py toolchain)" --profile minimal
cargo install cargo-fuzz --version 0.13.2 --locked

python3 scripts/fuzz_targets.py run fuzz_open --seconds 600   # 1 つを 10 分
python3 scripts/fuzz_targets.py run --seconds 600             # 一覧のすべてを、順に 10 分ずつ
python3 scripts/fuzz_targets.py smoke                         # CI と同じ確認（ビルドと見本）
```

- 1 つが落ちても残りは続け、最後に落ちた対象を並べて終了コード 1 で終わる。
- 見つけた入力は `<クレート>/fuzz/artifacts/<対象>/`、育った入力は `<クレート>/fuzz/corpus/<対象>/` に残る（どちらも git の対象外）。
- 1 件だけ試し直すときは、クレートの中で `cargo +<ツールチェーン> fuzz run <対象> <ファイル>`。
- 依存の版は、毎回ルートの `Cargo.lock` に合わせる（製品と同じ版を調べるため。`fuzz/Cargo.lock` は git に置かない）。

## 対象を足す

1. `<クレート>/fuzz/` に独立ワークスペースの cargo-fuzz クレートを作り（`crates/jtd/fuzz` が見本）、ルートの `Cargo.toml` の `exclude` に載せる。すでにあるクレートなら `[[bin]]` を足す。`libfuzzer-sys` の版を上げたら、`scripts/ci-select.py` の `LIBFUZZER_DEPS` も見直す。
2. `<クレート>/fuzz/seeds/<対象>/` に、典型的な入力と、製品の上限と同じ大きさの入力を置く。全対象の合計で 1 MB まで。大きいものは `.gz` で置く（実行の前に展開する）。中身は合成したものに限る。
3. 上の一覧に 1 行足す。

一覧と `[[bin]]`・見本の食い違いは、CI の Quality gates が落とす（`scripts/test_fuzz_targets.py`）。

見本の作り方: 一太郎は `crates/jtd/examples/fuzz-seeds.rs`（すべて合成）。`fuzz_frames` の `args-limit.gz` は引数が 1 MiB ちょうどのフレーム、
`fuzz_compile` の `source-limit.ts.gz` は 64 KiB ちょうどのソース。
