# shiki script ゲスト wasm の出所と再現ビルド

`crates/script-runtime/assets/shiki_qjs_guest.wasm` は **リポジトリにコミットされたバイナリ**
（in-repo vendor）である。`vendor/secure-exec/` と同じ統治モデルに従い、品質ゲート
（1000 行/ファイル・カバレッジ・clippy）から除外し、出所と再現手順を本書に固定する。

## なぜバイナリを vendor するのか

ゲストは QuickJS（QuickJS-ng・MIT）の Rust バインディング [rquickjs](https://github.com/DelSkayn/rquickjs)
（MIT）を用い、`wasm32-wasip1` へビルドする。このビルドには
**wasi-sdk（clang + sysroot）と libclang（bindgen）** が要り、113MB 超の wasi-sdk を
ダウンロード・展開する。これを CI の毎回のジョブで行うのは非現実的（時間・供給元固定の
両面）なため、**pinned なツールチェーンで一度だけ再現ビルドし、成果物をコミットする**。

## 再現ビルド

```bash
bash scripts/build-qjs-guest.sh
```

- 実行環境: `rust:1.96-bookworm` Docker イメージ（`scripts/build-qjs-guest.sh` の `RUST_IMAGE` で固定）。
- ターゲット: `wasm32-wasip1`。
- 依存の版: `crates/script-runtime/guest/Cargo.toml`（`rquickjs = "0.15"`）と `Cargo.lock`。rquickjs-sys が
  QuickJS-ng のソースを同梱し、ビルド時に wasi-sdk を取得する。
- 出力: `crates/script-runtime/assets/shiki_qjs_guest.wasm`（約 1.2MB）。
- いまコミットしている wasm: rquickjs-sys 0.15.0・sha256
  `f8a86b9c271152b69a9f31a8c749d39783c3774cca63cd99a90383764c6e51a1`。

ビルド中間成果物（wasi-sdk 展開物等）はコンテナ内 `/tmp` に置き、ソースツリーへは残さない
（`crates/script-runtime/guest/.gitignore`）。

## javy を使わない理由と、互換の保ち方

以前は [javy](https://github.com/bytecodealliance/javy) 経由で rquickjs を使っていた。javy の公開版（8.1.0）が
rquickjs 0.12 に留まり、QuickJS の use-after-free の修正（RUSTSEC-2026-0709・rquickjs-sys 0.15.0）を取り込めないため
外した。javy が担っていた分（組み込みの選択・`console`・`Math.random`・例外の文字列化）は
`crates/script-runtime/guest/src/js_runtime.rs` に持ち、スクリプトから見える面は javy の既定の構成と同じにしてある。
`crates/script-runtime/tests/guest_compat_it.rs` が、javy で作っていたゲストの結果を期待値として固定する。

QuickJS の版が上がって変わり、戻していない差: スタックの行と桁の一部、fuel の消費量（配列のソートは約 +5%、ほかは同じか減る。
例外を投げて捕まえる処理は 1〜2 割減る）、以前は構文エラーだった正規表現の新しい構文（`(?i:…)` など）が通ること、
再帰できる深さが増えること（下記）。

例外の `stack` は `guest/src/error_stack.rs` が以前と同じ自身のプロパティとして作る。

スタックが尽きたら、以前と同じく wasm のトラップで実行ごと止まる（捕まえられる `RangeError` にはならない）。以前の QuickJS は
wasi 向けでは JS の側の深さを調べていなかったので、ゲストもその検査を無効にしている。QuickJS 0.15 は再帰 1 段あたりの
消費が増えたため、ホストの wasm のスタック（`engine.rs` の `MAX_WASM_STACK`）を 512KiB から 768KiB に広げ、以前通っていた
深さが通るようにしてある。

## ライセンス

- QuickJS-ng: MIT
- rquickjs / rquickjs-sys: MIT
- `guest/src/js_runtime.rs` のうち javy 8.0.0 から移して書き換えた部分: Apache-2.0 WITH LLVM-exception
  （本文は `crates/script-runtime/guest/LICENSE-javy`。依存ではないので `cargo deny` は見ない）

いずれも `deny.toml` の `allow` に含まれる permissive ライセンス。ホスト側依存
（wasmtime = Apache-2.0 WITH LLVM-exception 等）は通常の依存グラフとして `cargo deny` が検査する。
ゲストはワークスペースの外で自分の `Cargo.lock` を持つので、CI の cargo-deny のジョブが
`--manifest-path crates/script-runtime/guest/Cargo.toml` でルートの `deny.toml` を使って別に検査する（GAP-85）。
advisories（脆弱性・yanked）だけは `crates/script-runtime/guest/deny-advisories.toml` を使う。wasm の中で動くことを
前提にした除外を、ワークスペースや tabular runner の検査に効かせないため。

## ABI 契約（ホスト ⇄ ゲスト）

`crates/script-runtime/guest/src/lib.rs` と `crates/script-runtime/src/engine.rs` が合意する:

- export `alloc(len) -> ptr` / `dealloc(ptr, len)`: 線形メモリの受け渡し。
- export `exec(js_ptr, js_len, input_ptr, input_len) -> u64`: 実行。戻り値は
  `(result_ptr << 32) | result_len`（結果エンベロープ JSON）。
- import `shiki.hostcall(req_ptr, req_len) -> u64`: 同期能力呼び出し（深さ 1）。応答は
  ホストがゲスト `alloc` で確保した領域へ書き、`(resp_ptr << 32) | resp_len` を返す。

WASI は最小サブセット（`random_get` / `clock_time_get` / `environ_*` / `fd_write`(stdio) のみ・
`crates/script-runtime/src/wasi_stub.rs`）だけを与える。`path_open` / `sock_*` は提供せず、
ゲストは**ファイル/ネットワークへ到達できない**（受け入れ条件「外界不達」の担保）。

## 更新手順

1. `crates/script-runtime/guest/` のソースまたは `rquickjs` の版を更新する。
2. `bash scripts/build-qjs-guest.sh` で再ビルドする。
3. `cargo test -p shiki-script-runtime` を通す（`guest_compat_it` が落ちたら、期待値を直す前に保存済みのスクリプトへの影響を確かめる）。
4. 生成された `.wasm` をコミットし、PR に本書の該当箇所（版・ハッシュ）を更新する。
