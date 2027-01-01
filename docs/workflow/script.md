# shiki script 処理系設計

> 本書は [miniapp-platform.md](../miniapp-platform.md) §3（shiki script）の詳細設計。
> 概念・スコープの正本は [miniapp-platform.md](../miniapp-platform.md)。実装は [roadmap Phase 10](../roadmap/phase-10.md)（主に Task 10.7 / 10.8）。
> 着手前に [design-caveats](../design-caveats.md) の **PIT-23（ゲスト→特権 RPC 脱出面）・PIT-35（ホスト関数ブリッジ）・PIT-36（シークレット宛先束縛の迂回）** を必ず確認すること。
> 本書が正を持つ範囲は **言語サブセット・コンパイル・ランタイム・ホスト関数ブリッジ・`Shiki.*` API** に限る。
> IR 上の `script.run` ノード定義・保存時 V6 検証は [ir.md](./ir.md)、リトライ・冪等キー・step 契約の実行セマンティクスは [engine.md](./engine.md) が正本であり、本書はそこへ委譲して二重記述しない。
> 数値はすべて **初期値（実運用・ベンチで調整。コード上は設定値）** として読むこと。

---

## 1. 位置づけ

### 1.1 「shiki script → IR」は code view ではない（誤解を先回りして潰す）

**shiki script は IR を生成・編集する言語ではない。** ワークフロー定義（IR＝JSON DAG）を編集する手段は dnd エディタと AI 編集の 2 つだけであり（[ir.md](./ir.md) §1）、code view（IR→script の双方向同期）は**スコープ外**（[miniapp-platform.md](../miniapp-platform.md) §2.1）。この点を最初に固定する。

本書やロードマップに現れる「shiki script → IR」という言い回しは、**言語で IR を書く**という意味では断じてなく、次のパイプラインを指す:

```
IR の script.run ノード（source を参照）
  → 保存時にコンパイル検証（本書 §3・ir.md V6）
  → 実行時に script-runtime プロセスで実行（本書 §4・§5）
```

すなわち script は **IR の中に格納される 1 ノードの実装言語**であって、IR そのものの記述言語でも編集面でもない。IR＝配線（データフロー模型・[ir.md](./ir.md) §3）、script＝ロジック、というすみ分けが全体の前提である。複雑な変換・計算は IR の式言語ではなく script ノードへ昇格させる（IR は自由記述の式言語を持たない・[ir.md](./ir.md) §3）。

### 1.2 3 つの顔・同一言語同一ランタイム

shiki script は次の 3 つの用途（顔）を持つが、**同一言語・同一ランタイム・同一 `Shiki.*` API** で実装される。顔ごとに異なるのは**能力プロファイル**だけである（§6）。

| 顔 | 実行契機 | 実行主体 | 主な制約 |
|---|---|---|---|
| ワークフローの `script.run` ノード | run の step 実行 | run の実行主体（トリガ種別で決まる・[engine.md](./engine.md) §6） | ノード retry / timeout に従う |
| スプレッドシートのカスタム関数・マクロ（GAS 相当） | セル再計算（関数）／明示クリック（マクロ） | シート閲覧者本人 | 関数は read-only を構造で保証（§6・§7） |
| skill の実装 | agent マウント／skill ノード | 実行主体 ∩ skill 宣言スコープ | skill 宣言に従う |

スプレッドシート用途（セル再計算のたびに VM を起こす）が **ms 級起動要件**の根拠であり、ランタイム設計（§4）を規定する。

### 1.3 script は durable にならない

1 実行は**有界**（wall-clock 上限 360s＝初期値・設定可・§4）。「3 日待つ」「リトライ」「補償」はすべて**ノード境界＝engine の仕事**であり（[miniapp-platform.md](../miniapp-platform.md) §2.1・durability はノード境界にのみ存在する）、script 内に long await を書く構文は**存在しない**。そもそも非同期 API 自体がない（§2・§5 の同期橋渡し）。長時間・多パッケージ・任意プロセスが要る処理は script の守備範囲外であり、`sandbox.exec` ノード（予約）か AI エージェント（`agent.invoke`）の道具 `code.run` へ昇格させる（すみ分け: script＝ms 級起動のグルーコード／サンドボックス＝何でもできる重量級・[miniapp-platform.md](../miniapp-platform.md) §2.4）。

---

## 2. 言語サブセット

- **構文**: TypeScript 構文を **swc（Rust）でパース**する。型注釈は**チェックせず剥がすだけ**（型検査は v1 でやらない。エディタ側の TS language service 支援は将来課題）。emit ターゲットは **ES2020**。
- **エントリ**: トップレベルに `function main(input) { ... return <JSON 値>; }` を必須とする。ヘルパー関数・トップレベル `const` は可。
- **禁止構文（保存時に [ir.md](./ir.md) §8 V6 で拒否）**: `import` / `export` / `async` / `await` / トップレベル `return` / `with`。`eval` / `new Function` は**ランタイムで無効化**する（QuickJS 設定）。
- **決定論は要求しない**: `Date.now()` / `Math.random()` は使用可。決定論リプレイ型 durability（Temporal 型）を採らなかったためであり、契約は **at-least-once ＋冪等キー**（[engine.md](./engine.md) §7）。この判断の背景は [README.md](./README.md) の FAQ に往復リンクする。ただし、副作用（内部能力の書込・送り先の状態を変えうる `Shiki.http.request`）の順序と内容は、その値で変えない（動かし直したときに前の記録と内容が合わず `effect_conflict` で失敗する・§7）。
- **標準ライブラリ**: QuickJS 組込（`JSON` / `Math` / `Date` / `String` / `RegExp` / `Array` 等）。`fetch` / `XMLHttpRequest` / タイマー（`setTimeout` 等）/ `console` は**存在しない**。`console` の代替は `Shiki.log`（§6）。**npm import は v1 不可**（標準ライブラリ＋ `Shiki.*` のみ）。

### 2.1 正しい `main` の例

```typescript
// 経費申請レコードを引き、金額でしきい値を付けて返す（配線は IR 側が担う）
function classify(amount: number): "high" | "normal" {
  return amount >= 100000 ? "high" : "normal";
}

function main(input: { recordId: string }) {
  const record = Shiki.data.get("expense", input.recordId); // 同期・ホスト関数
  const tier = classify(record.fields.amount);
  Shiki.log.info(`expense ${input.recordId} classified as ${tier}`);
  return { tier, applicant: record.fields.applicant_name };
}
```

### 2.2 禁止構文の NG 例（保存時 V6 で拒否される）

```typescript
// ✗ import は禁止（npm import 不可・V6 で ir.script_syntax）
import { z } from "zod";

// ✗ async / await は禁止（非同期 API は存在しない・long await はエンジンの仕事）
async function main(input) {
  const data = await fetch("https://example.com"); // fetch も存在しない
  return data;
}
```

保存時にこの source を含む IR は `ir.script_syntax` エラーで拒否され、該当行・列とノード id が返る（[ir.md](./ir.md) §8）。

---

## 3. コンパイルパイプライン（保存時・「script→IR」の実体）

script の source（TS 風・≤64KB＝初期値）は、保存時に次の固定パイプラインを通る。これが §1.1 で述べた「script→IR」の実体である。

```mermaid
flowchart TB
  SRC["source（TS 風・≤64KB＝初期値）"]
  P1["[1] swc parse<br/>構文エラーは node_id＋行・列で返す"]
  P2["[2] AST lint<br/>禁止構文・main 存在・関数シグネチャ"]
  P3["[3] swc transform<br/>TS 型剥がし・ES2020 emit＋source map 生成"]
  P4["[4] compiled_js＋source_map を保存"]
  SRC --> P1 --> P2 --> P3 --> P4
  P4 --> INLINE["inline script:<br/>IR artifact version の付随データとして保存"]
  P4 --> ART["script artifact:<br/>script artifact version の本体（シート／skill／共有）"]
  P4 --> CACHE["キャッシュキー:<br/>{tenant_id}/{sha256(source)}/{swc_version}<br/>（テナント prefix 規約・design §4.3）"]
```

- IR 保存（[ir.md](./ir.md) §8 の V6）は**必ず [1][2] を通す**。[3][4] は保存時に前倒し実行してよい（実装最適化であって必須ではない）。artifact 参照（`script:<name>@<ver>`）は version 固定なので、保存時は**存在検証のみ**で足り再コンパイルしない。
- **コンパイルは使い捨ての子プロセスで行う**（`crates/script-runtime` の `compile_worker`）: source は敵対的な入力として扱い、解析に使う資源を shiki-server から切り離して上限を掛ける。shiki-server は自分の実行ファイルを子として起動し、環境変数（資格情報）を渡さず、CPU 時間 1 秒・メモリ 256 MiB・出力 8 MiB・経過時間 10 秒（すべて初期値）を超えたら落とす。1 つの IR の script は 1 つの子でまとめて処理し、上限は合計に掛ける。同時に動かす子の数は、実行の直前と保存前の検証で別々に限る（待った順に渡し、待つ数にも上限がある）。子の上限に達した script は「複雑すぎる」誤り（保存時は `ir.script_syntax`・やり直しても同じ）、混雑などソースと関係ない失敗はやり直せる誤り（保存時は `ir.script_unavailable`）にする。
- **ソースが正・compiled は導出物**: `compiled_js` には `swc_version` を記録する。swc 更新時は**次回保存で再コンパイル**する。既存 artifact はソースが正なのでいつでも再生成でき、compiled を永続的な真実として扱わない。
- **実行時のバイトコード**: script-runtime は `compiled_js` を受け取る。QuickJS バイトコードへの事前コンパイルは**ランタイムプロセス内 LRU キャッシュ**（key: `tenant_id`＋`sha256(js)`＋`qjs_version`）に留め、**バイトコードを永続化しない**（qjs 版更新時の無効化が複雑になるのを避ける。キャッシュミスのコストは ms 級で許容）。
- **エラー表示**: 実行時例外は source map で元ソース行へマップし、`run_event`・実行履歴 UI に出す（[engine.md](./engine.md) §11）。

---

## 4. ランタイム（script-runtime プロセス）

### 4.1 構成（wasmtime 上の QuickJS・javy 方式）

script-runtime は **wasmtime 上の QuickJS**（javy 方式・二層隔離）である。QuickJS 本体を wasm モジュール（`wasm32-wasip1`）としてビルドし、wasmtime で実行する。ゲスト JS は**データとして**渡す（コードとしてロードしない）。QuickJS 脱出バグが出ても wasm のメモリ空間内に閉じ、wasmtime の fuel（CPU）・メモリ上限・epoch interruption（wall-clock 強制中断）がそのままリソース制限になる。

**sandbox（agent 実行）とは別系統である点を明記する。** サンドボックスの wasm ティア（[design.md](../design.md) §4.6）は **secure-exec フォーク（V8 ベース・`vendor/secure-exec/`）**であり、script-runtime の **wasmtime＋QuickJS** とは**エンジンが異なる**。

| 観点 | script-runtime（本書） | sandbox wasm ティア（design §4.6） |
|---|---|---|
| 隔離エンジン | wasmtime＋QuickJS（javy 方式） | secure-exec フォーク（V8＋WASI polyfill） |
| 想定ワークロード | ms 級起動・同期ホスト関数・最小フットプリントのグルーコード | フル環境（プロセステーブル・PTY・仮想 net）・任意ツール |
| 起動要件 | セル再計算に耐える ms 級（§4.3） | エージェント実行（重量級・秒〜分） |

エンジン系を 2 つ持つ判断ではなく、**隔離ランタイム 2 種（重量級 secure-exec ／ 軽量級 QuickJS）の用途別使い分け**である。script は「フル環境が不要な軽量グルーコード実行」が要件なので、wasmtime＋QuickJS が適合する。

### 4.2 プロセスモデル

> **現状（目標との差）**: 本節は目標の設計で、script の実行はまだ専用のプロセスに分かれていない（プロセスプール・再起動・予防的リサイクルも無い）。インスタンス使い捨てと、Module をプロセスで 1 回だけ作ることは、今の実行でも行っている。
>
> - 別のプロセスで行うのはコンパイルだけ（§3）。実行は、ワークフローの script もミニアプリの関数も、`EngineHandle::shared()` のエンジンを使って **shiki-server のプロセスの中**で行う（`crates/api/src/workflow_runtime/mod.rs`・`crates/api/src/wiring_gateway.rs`）。
> - gRPC over UDS のサーバ（`crates/script-runtime/src/server.rs`）は実装済みだが、本番の配線にはつながっていない。
> - 実行を別プロセスにする作業は [#685](https://github.com/imanect-labs/shiki-platform/issues/685) で扱う。ワークフロー側の今の配線は [implementation.md](./implementation.md) §1 にも書いてある。

- **専用の非特権プロセス**として `crates/script-runtime` を立てる（seccomp・no network・no fs・最小権限）。shiki-server から **gRPC over UDS** で呼ぶ。in-process 実行は脱出＝全テナント侵害になるため採らない。
- **プロセスプール**: 初期値 **CPU コア数 / 2**（設定可）。プロセスは複数実行を**直列**に処理してよいが、分離はインスタンス境界で担保する（下記）。
- **インスタンス使い捨て**: 1 実行 = 1 wasmtime Store / Instance。実行後に破棄し、**テナント間で共有しない**。
- **異常時の回復**: panic / 異常終了で**即プロセス再起動**。加えて **N 実行（初期値 256・設定可）ごとに予防的リサイクル**する。
- **プリウォーム**: QuickJS wasm モジュールのコンパイル済み Module 生成は**プロセス起動時に 1 回**だけ行う。実行ごとに走るのは Instance 生成＋JS 読込のみ。

### 4.3 リソース制限（すべて wasmtime 側で強制・すべて初期値／設定可）

| 制限 | 初期値 | 最大 | 備考 |
|---|---|---|---|
| fuel（CPU 予算） | 「単純ループ 1 秒相当」を実測較正して設定 | ― | 枯渇で強制中断 |
| メモリ | 128MB | 512MB | ノード設定で**縮小のみ**可 |
| wall-clock（epoch interruption） | 30s | 360s | GAS 6 分と同型。ノード timeout と接続（§7） |
| ホスト呼び出し回数 | ≤1000 回/実行 | ― | §5 のフレーム往復回数 |
| ホスト呼び出しリクエスト | ≤1MB | ― | runtime→server フレーム |
| ホスト呼び出し応答 | ≤4MB | ― | server→runtime フレーム |
| `Shiki.log` | ≤100 行・合計 ≤16KB | ― | 超過は打ち切りマーカー |
| 戻り値 | ≤256KB | ― | step output 上限と一致（[engine.md](./engine.md) §12） |

- **コールドスタート目標**: p50 < 5ms・コールド < 50ms（初期値・スプレッドシート関数要件）。この目標がプリウォーム設計（§4.2）とインスタンス使い捨ての両立を要求する。
- ノード設定でのリソース**縮小のみ**を許し、**拡大は不可**（実効権限・実効リソースはどこでも縮小方向のみ・二重ゲート原則）。

---

## 5. ホスト関数ブリッジ（PIT-35 の決定・最重要節）

本節は **[design-caveats PIT-35](../design-caveats.md) の「実装前に決めること」への回答**である。PIT-35 は「`Shiki.*` ホスト関数はゲスト（テナントのコード）からの入力を Rust 側で解釈する。wasmtime の隔離が完璧でも、ブリッジ実装の入力検証が甘ければそこが脱出経路」と指摘する（PIT-23＝ゲスト→特権 RPC と同型の脅威モデル）。以下の設計決定と不変条件でこれを閉じる。

> **設計決定: 能力実行は shiki-server 側で行う。script-runtime プロセスは資格情報・シークレット・AuthContext を一切持たない。**

### 5.1 呼び出し経路

```mermaid
sequenceDiagram
  autonumber
  participant G as guest JS
  participant Q as QuickJS C 関数
  participant H as wasm hostfn（wasmtime）
  participant R as script-runtime プロセス
  participant W as エンジンワーカー（shiki-server）
  participant CG as 能力ゲートウェイ（既存チョークポイント）
  G->>Q: Shiki.data.query() 同期呼び出し
  Q->>H: hostfn 呼び出し
  H->>R: フレーム化（ブロック）
  R->>W: HostCall{seq, api, payload}<br/>（gRPC 双方向ストリーム）
  Note over W: NodeContext を保持<br/>（AuthContext・scope_ceiling・冪等キー）
  W->>CG: 能力呼び出し
  Note over CG: 認可・監査・レダクト・rate limit<br/>がすべて既存チョークポイントで効く
  CG-->>W: 結果
  W-->>R: HostCallResult{seq, payload | error}
  R-->>H: 応答フレーム
  H-->>Q: hostfn 戻り（ブロック解除）
  Q-->>G: 同期 return
```

要点は、能力の**認可・監査・レダクト・rate limit がすべてエンジンワーカー側の能力ゲートウェイ（既存チョークポイント）で効く**ことである。script-runtime は「どの api をどのペイロードで呼びたいか」をフレームで伝えるだけで、その要求が許されるかを一切判断しない。scope_ceiling（`declared_scopes ∩ ノード設定`）の交差検証も能力ゲートウェイ側で行われる（[engine.md](./engine.md) §6）。個別の script 実装・個別ノードに認可を書かせない。

### 5.2 gRPC メッセージ型（proto 風スケッチ）

`Execute` は**双方向ストリーム**である。実装時の proto は別途確定するが、メッセージ型のスケッチは次のとおり。

```proto
service ScriptRuntime {
  // 1 実行 = 1 双方向ストリーム
  rpc Execute(stream RuntimeToServer) returns (stream ServerToRuntime);
}

// server → runtime
message ServerToRuntime {
  oneof msg {
    ExecStart      exec_start        = 1; // { compiled_js, input, limits, exec_id }
    HostCallResult host_call_result  = 2; // { seq, payload | error }
    Cancel         cancel            = 3; // 実行の強制中断
  }
}

// runtime → server
message RuntimeToServer {
  oneof msg {
    HostCall   host_call   = 1; // { seq, api, payload }  ← 能力要求
    Log        log         = 2; // { level, message }     ← Shiki.log
    ExecResult exec_result = 3; // { return | error }      ← main の終了
  }
}
```

- `ExecStart` は `compiled_js`（§3 の導出物）・`input`（`main(input)` へ渡る JSON）・`limits`（§4.3）・`exec_id`（実行識別子）を運ぶ。**資格情報・シークレット・AuthContext は含まない**（それらは server 側 NodeContext にのみ存在する）。
- `HostCall.api` は閉じた集合（§6 の `Shiki.*` に 1:1 対応）。`seq` は単調増加。
- **同期橋渡し・深さ 1 固定**: guest は hostfn でブロックし、runtime プロセスはフレーム往復を待つ（ホスト側は async Rust）。**HostCall 処理中にゲストへ再入しない**（コールバック API を作らない）。これにより再入起因の状態破壊・スタック無限成長を型で排除する。

### 5.3 敵対的入力前提の防御（PIT-23 と同型・双方向不信）

runtime→server の**全フレーム**に対し、server 側は次を検証する。違反は**即実行破棄＋監査**とする。

1. **サイズ上限**（§4.3 のリクエスト/応答上限）。
2. **UTF-8 / JSON 妥当性**の検証。
3. **api 名の閉じた集合照合**（未知 api は拒否）。
4. **seq の単調性**検証。
5. **exec_id 一致**検証（別実行のフレーム混線を排除）。

加えて:

- server 側の hostfn ハンドラは **`catch_unwind` 境界**を張り、panic は**そのゲスト実行のみを失敗**させる（プロセスを巻き添えにしない・ホスト側 panic 起因 DoS を封じる）。
- runtime プロセス側も**同様に server 応答（`ServerToRuntime`）を検証する**（双方向不信）。
- **フレームデコーダと hostfn 引数を `cargo-fuzz` で継続 fuzzing する**（受け入れ条件に含める）。※**フレームデコーダは未達。** 今の対象は `frames.rs` の検証で、変えるのは api 名と引数の JSON。exec_id は一致・不一致の固定値を通すだけで、seq の単調性は単体テストが見る。wasm ブリッジが生のバイト列からフレームを読む所（`engine.rs` の `process_frame`）と gRPC のデコードはまだ通らない。CI が見るのはビルドと見本の実行までで、新しい入力の探索は CI の外で定期に行う（分担と理由は [ci/fuzz/README.md](../../ci/fuzz/README.md)）。
- **キャンセル**: エンジンからの `Cancel` → epoch interruption で wasm を強制中断 → インスタンス破棄（§4.2）。

### 5.4 受け入れ条件に使える不変条件（PIT-35 への回答の核）

以下は実装の受け入れ条件としてそのまま使える不変条件文である。

- **[INV-1]** script-runtime プロセスは資格情報・シークレット・AuthContext を**一切保持しない**（`ExecStart` にも含まれない）。※実行はまだ別プロセスになっていない（§4.2 の「現状」）。
- **[INV-2]** 能力の認可・監査・レダクト・rate limit・scope_ceiling 交差検証は**例外なくエンジンワーカー側の能力ゲートウェイで**行われ、script-runtime も個別ノード実装もこれを判断しない。
- **[INV-3]** HostCall 処理はゲストへ**再入しない**（深さ 1 固定・コールバック API 不在）。
- **[INV-4]** runtime→server の全フレームはサイズ・UTF-8/JSON・api 名閉集合・seq 単調性・exec_id 一致で検証され、違反は即実行破棄＋監査に残る。
- **[INV-5]** server 側 hostfn ハンドラは `catch_unwind` 境界を持ち、panic は当該ゲスト実行のみを失敗させプロセスを再起動しても他実行の正当性を壊さない。
- **[INV-6]** runtime プロセスも server 応答を検証する（双方向不信）。
- **[INV-7]** フレームデコーダ・hostfn 引数の fuzz ターゲット（cargo-fuzz）があり、CI がそのビルドと見本の実行を確かめる。新しい入力の探索は CI の外で定期に行う。※今あるのは hostfn の呼び出しの検証（api 名と引数の JSON）のターゲットまでで、フレームデコーダは未達（§5.3）。

---

## 6. `Shiki.*` API v1 と能力プロファイル

すべての `Shiki.*` API は**同期**であり、**能力ゲートウェイの操作（codegen スコープ語彙）に 1:1 対応**する。以下の表は顔ごとの能力プロファイルである（[miniapp-platform.md](../miniapp-platform.md) §3 由来）。

| API | 対応スコープ | workflow ノード | skill | シート関数 | シートマクロ |
|---|---|---|---|---|---|
| `Shiki.data.query` / `get` | `data.read` | ✅ | 宣言次第 | ✅（read-only） | ✅ |
| `Shiki.data.create` / `update` | `data.write` | ✅ | 宣言次第 | ❌ | ✅ |
| `Shiki.data.transition` | `data.write` | ✅ | 宣言次第 | ❌ | ✅ |
| `Shiki.storage.read` / `list` | `storage.read` | ✅ | 宣言次第 | ✅ | ✅ |
| `Shiki.storage.write` | `storage.write` | ✅ | 宣言次第 | ❌ | ✅ |
| `Shiki.rag.search` | `rag.query` | ✅ | 宣言次第 | ❌（コスト） | ✅ |
| `Shiki.notify.send` | `notify.send` | ✅ | 宣言次第 | ❌ | ✅ |
| `Shiki.http.request` | `http.egress` | ✅ | 宣言次第 | ❌ | ✅ |
| `Shiki.workflow.start` | `workflow.start` | ✅ | 宣言次第 | ❌ | ✅ |
| `Shiki.log.*` / `Shiki.context` | ― | ✅ | ✅ | ✅ | ✅ |

- **顔ごとのプロファイルはホスト側で強制する**（guest からは呼べない API が例外になるだけ）。シート関数（セル再計算で暗黙実行される）は**副作用ゼロ＝read-only を構造で保証**する。マクロ（明示クリック）は interactive トリガ相当＝本人権限。
- **`Shiki.secrets` は存在しない**（明記）。シークレットは参照名のみを渡し（§6.7）、解決・宛先束縛検証・注入はエンジン側で行う。平文がゲストメモリに乗る経路は**レスポンス経由を含め存在しない**。

以下、各 API の小節でシグネチャ・引数/戻り値（TS 風型）・エラーを示す。型は概形であり、正は codegen 語彙（Rust 型→TS）が持つ。

### 6.1 `Shiki.data.query` / `Shiki.data.get`（`data.read`）

```typescript
// data の宣言的クエリ。q は data の DataQuery そのもの（REST の POST /data/tables/{id}/query・
// ワークフローの data.query ノードと同一型・面ごとの独自フィルタ表現は無い）。
Shiki.data.query(tableId: string, q: DataQuery): QueryResult;   // { items, next_cursor, ... }

// 単一レコード取得
Shiki.data.get(tableId: string, recordId: string): DataRecord;   // { id, rev, data, ... }

// 実行主体が viewer のテーブル一覧
Shiki.data.listTables(): { items: { id: string; name: string }[]; truncated: boolean };  // truncated: 載らなかったテーブルがあるかもしれない
```

- 認可: 行レベル述語・フィールドマスクは能力ゲートウェイ側で適用（ゲストは post-mask 済みの行しか受け取らない）。
- エラー: 未存在は `ShikiError { code: "not_found" }`、権限不足は `permission_denied`。

### 6.2 `Shiki.data.create` / `Shiki.data.update`（`data.write`）

```typescript
Shiki.data.create(tableId: string, data: Record<string, unknown>): DataRecord;
Shiki.data.update(tableId: string, recordId: string, patch: Record<string, unknown>, expectedRev?: number): DataRecord;
```

- **rev 楽観ロック**。`rev` 不一致は `ShikiError { code: "conflict", retryable: true }`。
- 冪等性: 内部能力ノードは host 側 dedupe（effect_journal・[engine.md](./engine.md) §7）が既定で効くため、同一 step attempt 系列の再実行で書込は高々 1 回。

### 6.3 `Shiki.data.transition`（`data.write`）

```typescript
// FSM 遷移 API を叩く。status への直接書込は構造的に不可能（miniapp-platform §1）。
// to は遷移先の status（FSM は from → to で遷移を定義する）。expectedRev 省略時は実行時点の rev。
Shiki.data.transition(tableId: string, recordId: string, to: string, expectedRev?: number): DataRecord;
```

- ガード・遷移認可は FSM 側で再評価される。ガード不成立は `ShikiError { code: "forbidden" }`（actor 述語）・
  定義外の遷移は `invalid`。**status を直接書く API は提供しない**（FSM の不変条件を破らせない）。
- `Shiki.data.*` はゲスト wasm を再ビルドせず、コンパイル済みユーザーコードの前に置く前置き JS
  （`script_runtime::prelude`）で定義する。ワークフロー／skill とミニアプリ関数で同じ定義・同じ引数の形
  （Task 15.7）。

### 6.4 `Shiki.storage.read` / `list` / `write`（`storage.read` / `storage.write`）

```typescript
Shiki.storage.read(fileRef: string): { bytes: Uint8Array; contentType: string }; // ≤4MB（初期値・ブリッジ応答上限 §4.3 と一致）
Shiki.storage.list(folderRef?: string | null, cursor?: string | null): {
  items: { id: string; name: string; kind: "file" | "folder"; size: number | null }[]; // 名前の順・最大 100 件
  truncated: boolean;          // 続きがあるとき true
  next_cursor: string | null;  // 続きの位置（cursor に渡すと続きを読む・続きが無ければ null）
};
Shiki.storage.write(folderRef: string | null | undefined, name: string, bytes: Uint8Array, contentType?: string): { fileRef: string; version: number };
```

- `write` の `folderRef` を省くか null ならドライブのトップに置き、UUID でない値（フォルダーの名前・パス・数・オブジェクト・空の文字）は
  `invalid` で断る（ドライブのトップへ黙って書かない。トップのファイルは親フォルダーの共有を受け継がないので、渡すつもりの
  フォルダーの人に届かないまま成功に見えた・BUG-198。`list` と同じ）。
- `write` は新しいファイルを作る（engine-dedup）。既存のファイルは書き換えず、新しいバージョンも足さない。同じ名前のファイルがあると `name_taken` で失敗する（ワークフローの `storage.write` の `on_name_taken` に当たる引数は無い・BUG-97・D-112）。読み書きとも StorageService（既存チョークポイント）を経由し、権限・監査・再索引が無改造で効く。
- `list` はワークフローの `storage.list` と同じ結果を返す（ir.md §7）。`folderRef` を省くか null ならドライブのトップを一覧にし、
  UUID でない値は `invalid` で断る（ドライブのトップへ黙って落とさない）。`cursor` に前の結果の `next_cursor` を渡すと続きを読み、
  省略・null・空の文字は先頭から。続きの位置はテナントと一覧（フォルダー）に束縛した不透明な文字列で、別のフォルダーの位置・
  読めない位置は `invalid`。2 つ目の引数はゲスト wasm を再ビルドせず前置き JS（`script_runtime::prelude`）で足す（D-131）。
- `read` の上限はブリッジの server→runtime 応答上限（§4.3・4MB）に一致させる。それ以上のファイルを扱う処理は script の守備範囲外であり、storage ノード（spill 対応・[engine.md](./engine.md) §12）または `sandbox.exec` ノード（予約・サンドボックスの仮想 FS）へ昇格させる。
- エラー: サイズ超過は `payload_too_large`、権限不足は `permission_denied`。
- `read` は文章のファイルだけを読む。PDF・Office・画像などは `not_text_file` で断り、文言は script の作者向けに、前に「ファイルを
  読む」ブロック（社内文書の検索に取り込まれた本文を読む）を置いてその結果を script の入力に渡す組み方を言う（BUG-158）。

### 6.5 `Shiki.rag.search`（`rag.query`）

```typescript
Shiki.rag.search(q: { query: string; topK?: number; scope?: { folder?: string } }): {
  hits: { fileRef: string; snippet: string; score: number }[];
};
```

- permission-aware 検索（二段 authz は RAG 側で適用）。実行主体が読めない chunk は結果に現れない。

### 6.6 `Shiki.notify.send`（`notify.send`）

```typescript
Shiki.notify.send(to: { user?: string; role?: string }, msg: { title: string; body: string; link?: string }): { notificationId: string };
```

- アプリ内通知（engine-dedup）。宛先の到達可否は能力ゲートウェイで検証。

### 6.7 `Shiki.http.request`（`http.egress`）— シークレットは参照名のみ

```typescript
Shiki.http.request(req: {
  method: "GET" | "POST" | "PUT" | "PATCH" | "DELETE";
  url: string;                                 // ホスト部の allowlist・宛先束縛はエンジン側で強制
  headers?: Record<string, string>;            // 書いたとおりに送る（決まりは下・BUG-179）
  body?: string | Record<string, unknown>;     // object は JSON 化
  secret?: {                                    // ← 参照名のみ。平文はゲストに存在しない
    name: string;                               // 例: "slack-bot-token"
    attach: { kind: "bearer" } | { kind: "header"; header: string };
  };
  redirect?: "deny";                            // 既定 deny（follow_stripped は未実装・ほかの値は invalid）
}): {
  status: number;
  headers: Record<string, string>;              // 許可リストのみ（未実装・いまは返さない）
  host: string;                                 // 送り先のホスト（照合したもの）
  body: unknown;                                // JSON なら parse・そうでなければ text・≤1MB（初期値）
};
```

- **`headers` は作成者が書いたとおりに送る**（以前は黙って捨てていた・BUG-179）。次のものは送らずに `invalid` で断る（黙って捨てない）。
  - Shiki が決めるヘッダー: `Host`・`Content-Length`・`Transfer-Encoding`・`Connection`・`Keep-Alive`・`Proxy-Connection`・`Proxy-Authorization`・`TE`・`Trailer`・`Upgrade`・`Expect`・`Accept-Encoding`（大文字と小文字は区別しない）。`Host` を変えると宛先の照合（URL のホスト部）と違う相手に届きうる。応答は圧縮を解かずに読むので `Accept-Encoding` も書けない。断った呼び出しは監査に残す（reason `header_not_allowed`）。
  - シークレットを付けるヘッダー（`bearer` なら `Authorization`、`header` ならその名前）と同じ名前。シークレットを使わないなら `Authorization` も書ける。`secret.attach.header` も同じ決まりで確かめ、Shiki が決めるヘッダーには付けられない。
  - 名前が HTTP の token でない・64 字を超える。値が文字でない・制御文字（タブを除く）を含む（改行でヘッダーを差し込ませない）・4 KB を超える。同じ名前が 2 つ（大文字と小文字は区別しない）。20 個を超える。名前と値を合わせて 8 KB を超える。
- `Idempotency-Key` と `Content-Type` を書いたら、Shiki が付ける値（呼び出しごとの冪等キー・本文があるときの `application/json`）の代わりにそれを送る。書かなければ、これまでどおり Shiki が付ける。

- 送れる先と、名前解決の後のアドレスの確認（内部のネットワークへは送らない。管理者がデプロイ設定 `workflow.http_internal_hosts` にそのホストを書いたときだけ送れ、リンクローカル・メタデータは送らない）と、外へ出るのに中継が要る環境での中継（`egress.proxy_url`・GAP-72）の扱いは、http.request ノードと同じ（[ir.md](./ir.md) §7.2・[engine.md](./engine.md) §7.4・BUG-181・D-135）。API キーなどの鍵は script に書かず、`secret` で付ける（書いた値は IR と版の履歴に残り、ワークフローを見られる人に見える・GAP-19）。
- **`Shiki.http.request({ secret: { name } })` は参照名のみを渡す。** シークレットの解決・宛先束縛検証（PIT-36）・注入は**エンジン側で行い、http.request ノードと同一実装を通る**（二重実装しない）。平文がゲストメモリに乗る経路はレスポンス経由を含め存在しない（レスポンスに反射するのは外部サービスの責任範囲外であり、レダクトは run 履歴側で実施する）。
- リダイレクトは追わない（3xx は `redirect_denied` で失敗）。`redirect` に書けるのは `"deny"` だけで、省略・null も同じ。`follow_stripped`（追従時にシークレットを剥がし再検証する・PIT-36）は未実装で、ほかの値は送らずに `invalid` で断る（以前は redirect を読まず、何を書いても黙って deny として扱っていた・GAP-27）。
- exactly-once は**約束しない**（外部副作用・best-effort）。冪等性は `Idempotency-Key` ヘッダ注入支援（[engine.md](./engine.md) §7）。ただし、送り先の状態を変えうる呼び出し（GET・HEAD・OPTIONS 以外）で相手が誤り（400 以上）を返さなかったものは、試す回数と呼び出し連番のキーで結果を効果の記録に残し、リースが切れて同じ試行を拾い直したときは送り直さずに記録した応答を返す（GAP-28）。やり直しと再開は新しい試行なので送り直す（2xx の応答の中身を見て失敗にした script が、原因を直した再開で新しい応答を受け取れる。`Idempotency-Key` は試行によらず同じ）。拾い直した script が同じ連番で別の内容（方法・URL・本文・シークレットの名前）を送ろうとすると、送らずに `effect_conflict` で失敗する（再開は今の内容で送る）。前の実行が送っている途中で落ちた呼び出しは、送り直さずに `http_delivery_unknown` の誤りを返す。前の実行がまだ送っている途中（`effect_in_progress`）の誤りは、script が捕まえても step をその code で失敗にして待つ（後の `Shiki.*` も断る）。

### 6.8 `Shiki.workflow.start`（`workflow.start`）

```typescript
Shiki.workflow.start(name: string, input: unknown): { runId: string }; // fire-and-forget
```

- 起動されるワークフローの権限は**起動側 run の実行主体で interactive トリガとして評価**される（権限昇格経路にならない）。冪等キーで二重起動を防止（engine-dedup・起動 1 回保証）。

### 6.9 `Shiki.log.*` / `Shiki.context` / `Shiki.fail`

```typescript
Shiki.log.info(msg: string): void;     // console 代替。≤100 行・合計 ≤16KB（初期値）で打ち切り
Shiki.log.warn(msg: string): void;
Shiki.log.error(msg: string): void;

// 読み取り専用・PII なし
Shiki.context: { runId: string; workflowId: string; nodeId: string; attempt: number; idempotencyKey: string };

// 明示的 permanent 失敗（engine のリトライ分類に接続・engine.md §7）
Shiki.fail(message: string, opts?: { permanent?: boolean }): never;
```

- **エラー表現**: 能力エラーは JS 例外 `ShikiError { code, retryable }` として throw される。捕まえずに `main` から投げ返された能力エラーは、
  ホストが返した `code`・`retryable`・文のまま step の失敗になり、engine のリトライ分類（`retryable` / `permanent` / `rate_limited` / `wait`）と
  失敗の分類（engine.md §11.4）に接続する（D-121・BUG-136）。
  - ゲストの結果エンベロープは例外の文しか運ばない（`code` は常に `internal`・[script-runtime-guest.md](../script-runtime-guest.md)）ので、
    ゲストは変えずにホスト側で写す: ホストは 1 実行の中で返した誤りを記録し、投げ返された例外の文（`Error: <文>` に続くスタックの行）が
    そのどれかの文と一致すれば、その誤りとみなす（いちばん後のもの）。エンベロープの `code`・`retryable` は使わない（ゲストの中の値は
    作成者が書き換えられるので、ホストが実際に返した誤りだけを信じる）。
  - 捕まえて同じ例外を投げ直したもの（`catch (e) { throw e; }`）はホストの誤りのまま。文を変えて投げ直したもの・作成者が投げたもの
    （`throw`・`Shiki.fail`・`TypeError` などの書き誤り）は `script_error`（設定の誤り・やり直さない・再開しても同じ結果）になる
    （BUG-137）。`Shiki.fail` の `permanent` を省いても、やり直しはしない（いまの挙動のまま）。
  - 要求が大きすぎる・応答をゲストのメモリに置けない呼び出し（ゲストには `host returned empty`）は `resource`。
  - やり直せる `code`（`unavailable` など）を投げ返すと、step の `retry` の範囲で script ごと動かし直す。内部能力の副作用は
    §7 の host 側 dedupe で高々 1 回だが、外部 http（`Shiki.http.request`）は前に成功した送信も**もう一度送られる**
    （`Idempotency-Key` を守る相手だけが 1 回にできる）。
- `Shiki.context.idempotencyKey` は冪等にしたい副作用の相関に使う（内部能力は host 側 dedupe が既定で効く・http は明示ヘッダ）。

---

## 7. script ノード実行契約（engine との接続）

本節は script の**入出力とライフサイクル契約**を示す。step の状態機械・リトライスケジュール・冪等キー生成規則そのものは [engine.md](./engine.md)（B3・B7）が正であり、ここでは接続点のみを述べる。

- **入力**: `params.input` を解決した JSON（`$from` 解決済み・[ir.md](./ir.md) §3）が `main(input)` に渡る。
- **出力**: `main` の戻り値（JSON 化可能・≤256KB＝初期値）が step output になる。JSON 化不能・上限超過は step 失敗。
  上限超過は作成者が直す誤り（code `invalid`・やり直さない）で、文言は戻り値の大きさと上限（`MAX_RESULT_BYTES` から作る）と
  直し方（返す項目を絞る・行を分けて返す）を言う。ワークフローの `script.run` では、テーブルに書く行を包んで返す書き方で当たるので、
  戻り値の大きさから決めた数 N（それぞれの戻り値が上限に収まる数・2 つ以上）に行を分けて包む `script.run` を N 個置き
  （k 個目は `Math.ceil(i.items.length / N)` から自分の範囲を計算する）、それぞれの結果を別の `data.bulk_upsert` に渡す
  書き方と、1 つの `data.bulk_upsert` に渡せる行の数の上限も言う（BUG-264。以前は `internal`・英語の「result too large」）。
- **タイムアウト・リトライ**: ノードの `retry` / `timeout_sec` 設定に従う（[ir.md](./ir.md) §4・A7 で `script.run` は timeout 既定 30s／最大 360s＝初期値）。
- **at-least-once**: script は**再実行され得る**（リース失効・クラッシュ再実行）。冪等にしたい副作用は次の 2 系統で守る:
  - 内部能力（data / storage / notify / workflow.start）は **host 側 dedupe が既定で効く**（effect_journal・[engine.md](./engine.md) §7）。1 実行内で複数の内部副作用を呼ぶ場合、dedupe キーは「step 冪等キー＋実行内の効果的呼び出し連番」で呼び出しごとに独立し、リトライ間で同じ連番に**別の操作**が来た場合（操作 digest 不一致）は黙って記録済み結果を返さず permanent エラーになる。**副作用を呼ぶ順序・内容は `input` にのみ依存させること**（`Date.now()` / `Math.random()` で副作用の分岐を変えない）。
  - 外部 http は **exactly-once を約束しない**。`Shiki.context.idempotencyKey` を `Idempotency-Key` ヘッダに注入して外部側の冪等性に委ねる。送り先の状態を変えうる呼び出しは、試す回数と連番のキーで結果を記録し、リースが切れて同じ試行を拾い直したときだけ送り直さない（やり直しと再開は送り直す・§6.7・GAP-28）。本文に `Date.now()` を入れるなど、送る内容を動かすたびに変えると、拾い直したときに `effect_conflict` で失敗する（再開すれば今の内容で送る）。内部能力の書込は試行によらないキーなので、内容を変えると、やり直しと再開でも `effect_conflict` で失敗し、再開では抜けられない（「同じ入力でもう一度実行」で新しい実行にする）。
- **冪等性区分**: `script.run` ノードは best-effort（script 次第・engine が冪等キーを供給・[ir.md](./ir.md) §7）。

### 7.1 スプレッドシート関数の実行契約（差分）

シート関数はワークフロー script ノードと同一言語・同一ランタイムだが、実行契約が異なる。

| 観点 | workflow `script.run` | スプレッドシート関数 |
|---|---|---|
| トリガ | run の step 実行 | セル再計算 |
| 実行主体 | run の実行主体（トリガ種別で決まる） | シート閲覧者本人 |
| 出力 | step output（≤256KB＝初期値） | セル値（≤32KB＝初期値） |
| タイムアウト | 30s（初期値・最大 360s） | 10s（初期値） |
| リトライ | ノード設定に従う | **なし** |
| 能力 | ノードプロファイル（§6） | read-only（副作用ゼロを構造で保証） |

マクロ（明示クリック）は interactive トリガ相当＝本人権限で、関数より広い能力プロファイル（§6 の「シートマクロ」列）を持つ。

<!-- TODO(design): シート関数のセル依存グラフ再計算バッチ（1 再計算で多数の関数が並列起動する場合のプロセスプール占有・レート制御）は未設計。Phase 11（スプレッドシート）着手時に engine 側の concurrency 模型と併せて確定する。 -->

---

## 8. セキュリティまとめ

脅威 → 防御の対応表で締める。各防御は前節までの設計に対応する。

| 脅威 | 防御 | 根拠節 |
|---|---|---|
| QuickJS 脱出（JS エンジンのバグ） | wasm 境界（wasmtime のメモリ空間に閉じる二層隔離） | §4.1 |
| wasm 脱出 | 非特権プロセス＋seccomp（no network / no fs / 最小権限）。blast radius＝プロセス内の**他実行なし**（インスタンス使い捨て）。※プロセスの分離は目標（§4.2 の「現状」） | §4.1・§4.2 |
| ブリッジ入力の悪用（巨大ペイロード・不正 UTF-8・再入・ホスト側 panic → DoS） | フレーム検証（サイズ・UTF-8/JSON・api 名閉集合・seq 単調性・exec_id 一致）＋深さ 1 固定＋`catch_unwind`＋fuzzing（PIT-23/35 と同型） | §5.3・§5.4 |
| リソース枯渇（無限ループ・メモリ爆発） | fuel（CPU）・epoch interruption（wall-clock）・メモリ上限＋プロセスリサイクル | §4.3 |
| 資格情報窃取 | **プロセスに資格情報が構造的に存在しない**（AuthContext は server 側 NodeContext のみ・INV-1）。※プロセスの分離は目標（§4.2 の「現状」） | §5・§5.4 |
| シークレット窃取 | 参照名のみ渡し・エンジン側解決＋宛先束縛（PIT-36）。平文がゲストに乗る経路なし | §6.7 |
| テナント混線 | インスタンス使い捨て＋exec_id 検証＋キャッシュキーの tenant prefix | §4.2・§5.3・§3 |
| 権限昇格（script→ワークフロー起動経由） | 起動先は起動側実行主体で interactive 評価（昇格経路にならない） | §6.8 |
| FSM の不変条件破壊（status 直書き） | `data.transition` のみ提供・直接 status 書込 API を作らない | §6.3 |

これらは互いに独立の層をなし、単一層の破れが即座に全体侵害へ至らない多層防御（defense-in-depth）を構成する。最上位の不変条件は **§5.4 の [INV-1]〜[INV-7]** であり、Phase 10 Task 10.7 の受け入れ条件に直接転写できる。
