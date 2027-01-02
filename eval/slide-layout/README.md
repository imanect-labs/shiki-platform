# スライドの崩れの検査と、自由なデザインの評価

自由なデザインのスライド（`docs/design.md` §4.8.3）について、次の 2 つを測る。

## 1. 検査の当たり外れ（LLM は使わない）

サーバーの見積もり（`crates/chat/src/slide_layout`）を、実際のブラウザで描いて測った結果と比べる。

```bash
cargo run -q -p shiki-chat --example slide_layout_check -- templates > /tmp/slides.json   # 公式テンプレート
node eval/slide-layout/measure.mjs /tmp/slides.json                                       # どちらも崩れなしのはず
node eval/slide-layout/perturb.mjs /tmp/slides.json > /tmp/broken.slide                   # 決まった乱数で 1 か所ずつ崩す
cargo run -q -p shiki-chat --example slide_layout_check -- /tmp/broken.slide > /tmp/broken.json
node eval/slide-layout/measure.mjs /tmp/broken.json                                       # 見逃し（browserOnly）・誤検知（serverOnly）
```

和文の書体（Noto Sans CJK JP など）が入った環境で流す。書体が無いと、字幅が実際の画面と変わる。

## 2. 実際のモデルで、頼むところから pptx を開くところまで（費用が掛かる）

`cases.json` の題材（どれも架空）を、画面から新しい会話で頼む。題材と言い方は、結果に合わせて変えない。

```bash
SHIKI__LLM__BACKEND=anthropic SHIKI__LLM__DEFAULT_MODEL=<モデル> SHIKI__LLM__API_KEY=… \
  .claude/skills/pr/scripts/dev-up.sh
node eval/slide-layout/run.mjs /tmp/slide-runs 3            # 題材 3 つ × 3 回
node eval/slide-layout/run.mjs /tmp/slide-follow 1 training --follow
cargo run -q -p shiki-chat --example slide_layout_check -- /tmp/slide-runs/*.slide > /tmp/runs.json
node eval/slide-layout/measure.mjs /tmp/runs.json /tmp/slide-runs/images   # 残った崩れと、全スライドの画像
```
