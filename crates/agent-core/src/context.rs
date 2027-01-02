//! コンテキスト管理・圧縮（Task 5.3）。
//!
//! 長ホライズンでコンテキスト長を超えないよう、**古いツール結果を剪定**する。直近 `keep_recent`
//! メッセージの観測は無傷で残し、それ以前の**大きな `tool_result`**だけを短い要約プレースホルダに
//! 畳み込む（窓の非常閾値を超えたときだけは、最後のツール結果以外を全て畳む）。重要事実・計画・成果物参照は agent-core 外（外部メモリ＝ワークスペースの `plan.md`/
//! `notes.md`・W2）に逃がす前提で、ここでは**冗長なツール出力の畳み込み**に徹する。
//!
//! 閾値はモデルのコンテキスト窓が分かればそれに合わせる（[`ContextLimits`]・#529）。窓に対する
//! 比率（省略 0.6・非常 0.85）は arXiv:2609.20804 の段階的管理に倣う。同論文では管理の効果の
//! 大半が**窓あふれ失敗の防止**で、窓が狭いほど効く。窓判定の見積りは、プロバイダが報告した
//! prompt トークンで補正する（[`ContextGauge`]・system/ツール定義の分を拾う）。
//!
//! 剪定は**純粋関数**（ループは [`ContextLimits::apply`]・固定閾値だけなら [`prune_history`]）。tool_use / text / thinking は保持し（呼び出しと結果の
//! 対応を壊さない）、`tool_result` の本文のみ縮める。引用は別イベントで既に外部化済みのため
//! 出所追跡は壊れない（Task 2.7 整合・PIT-5）。

use llm_gateway::{Block, Message, Role, ToolDef};

/// トークン概算（1 トークン ≒ 4 バイトの粗い近似・予算/剪定のトリガにのみ使う）。
#[must_use]
pub fn estimate_tokens(messages: &[Message]) -> usize {
    let bytes: usize = messages
        .iter()
        .flat_map(|m| m.content.iter())
        .map(block_bytes)
        .sum();
    bytes / 4
}

/// prompt トークンの見積り（窓判定用）。ASCII は 4 バイト ≒ 1 トークン、それ以外は 1 文字 ≒
/// 1 トークンで数える。
///
/// bytes/4 は日本語（3 バイト/字）を 1 字 0.75 トークンと数え、実トークナイザより小さく出る。
/// 補正（[`ContextGauge`]）は直前ステップまでの差しか拾えないため、**このステップで入った大きな
/// 日本語のツール結果**を過小評価して非常閾値を素通りする。溢れの判定は過小評価側に倒さない。
#[must_use]
pub fn estimate_prompt_tokens(messages: &[Message]) -> usize {
    messages
        .iter()
        .flat_map(|m| m.content.iter())
        .map(|b| match b {
            Block::Text { text } | Block::WorkLog { text } | Block::Thinking { text } => {
                text_tokens(text)
            }
            // base64の文字数は画像トークン数ではない。実測usageで補正するまでの保守的な概算。
            Block::Image { .. } => 4096,
            Block::ToolResult { content, .. } => text_tokens(content),
            Block::ToolUse { name, input, .. } => {
                text_tokens(name) + text_tokens(&input.to_string())
            }
            // 暗号化された推論もプロバイダ側では入力トークンとして数えられる。
            Block::Reasoning { item, .. } => text_tokens(&item.to_string()),
        })
        .sum()
}

/// system プロンプトとツール定義（毎回送る固定分）のトークン見積り。
///
/// 実測の補正が無いうち（新規開始・旧チェックポイントからの再開の最初のステップ）に使う。
/// 窓の小さいモデルでは、履歴が閾値未満でも固定分を足すと溢れうる。溢れて拒否されると実測
/// usage が得られず、以後の補正にも到達できない。
///
/// `tools` には**文脈に載る定義**だけを渡す（遅延ロードで未読込のものは数えない・
/// [`llm_gateway::tool_loading::context_tools`]）。
#[must_use]
pub fn estimate_static_tokens<'a>(
    system: Option<&str>,
    tools: impl IntoIterator<Item = &'a ToolDef>,
) -> usize {
    let tools: usize = tools
        .into_iter()
        .map(|t| {
            text_tokens(&t.name)
                + text_tokens(&t.description)
                + text_tokens(&t.input_schema.to_string())
        })
        .sum();
    system.map_or(0, text_tokens) + tools
}

/// ASCII は 4 バイト ≒ 1 トークン、それ以外は 1 文字 ≒ 1 トークン。
pub(crate) fn text_tokens(s: &str) -> usize {
    let ascii = s.bytes().filter(u8::is_ascii).count();
    let non_ascii = s.chars().filter(|c| !c.is_ascii()).count();
    ascii / 4 + non_ascii
}

fn block_bytes(b: &Block) -> usize {
    match b {
        Block::Text { text } | Block::WorkLog { text } | Block::Thinking { text } => text.len(),
        Block::Image { .. } => 4096 * 4,
        Block::ToolResult { content, .. } => content.len(),
        Block::ToolUse { name, input, .. } => name.len() + input.to_string().len(),
        // 暗号化された推論もプロバイダ側では入力トークンとして数えられる。
        Block::Reasoning { item, .. } => item.to_string().len(),
    }
}

/// 剪定後に残す 1 ツール結果の先頭バイト数（要約プレースホルダの頭）。
const KEEP_HEAD_BYTES: usize = 400;
/// この長さ以下の tool_result は畳み込まない（畳み込みが割に合わない）。
const MIN_FOLD_BYTES: usize = 800;

/// 履歴を剪定する。**推定トークンが `soft_limit` を超える場合のみ**、直近 `keep_recent`
/// メッセージより古い大きな `tool_result` 本文を短縮する。戻り値は「剪定したか」。
///
/// - tool_use / text / thinking は縮めない（計画・意思決定の連続性を保つ）。
/// - 短い tool_result は縮めない（`MIN_FOLD_BYTES` 未満）。
/// - 既に畳み込み済みのものは再短縮しない（冪等）。
/// - 古い assistant メッセージのプロバイダ固有の推論アイテム（暗号化された推論）は落とす。送り返す
///   のは続きのツールのターンのためで、古いものは役目を終えている（溜まると剪定が効かなくなる・#542）。
pub fn prune_history(
    messages: &mut [Message],
    soft_limit_tokens: usize,
    keep_recent: usize,
) -> bool {
    if estimate_tokens(messages) <= soft_limit_tokens {
        return false;
    }
    fold_older_than(messages, keep_recent)
}

/// 直近 `keep_recent` メッセージより古い大きな `tool_result` 本文を畳む。戻り値は「畳んだか」。
fn fold_older_than(messages: &mut [Message], keep_recent: usize) -> bool {
    let cutoff = messages.len().saturating_sub(keep_recent);
    let dropped = drop_old_reasoning(messages, cutoff);
    fold_results(messages, cutoff, &[]) | dropped
}

/// `messages[..cutoff]` の assistant メッセージから、プロバイダ固有の推論アイテムを落とす
/// （推論以外のブロックが残るメッセージだけ）。戻り値は「落としたか」。
///
/// 送り返すのは続きのツールのターンのためで、古いものは役目を終えている（溜まると剪定が
/// 効かなくなる・#542）。非常閾値の畳み込みでは呼ばない（直近の推論は次のターンに要る）。
fn drop_old_reasoning(messages: &mut [Message], cutoff: usize) -> bool {
    let mut dropped = false;
    for msg in messages.iter_mut().take(cutoff) {
        if msg.role != Role::Assistant
            || msg
                .content
                .iter()
                .all(|b| matches!(b, Block::Reasoning { .. }))
        {
            continue;
        }
        let before = msg.content.len();
        msg.content
            .retain(|b| !matches!(b, Block::Reasoning { .. }));
        dropped |= msg.content.len() != before;
    }
    dropped
}

/// `messages[..cutoff]` の大きな `tool_result` 本文を畳む（`protect` の位置＝(メッセージ, ブロック)
/// は畳まない）。戻り値は「畳んだか」。
fn fold_results(messages: &mut [Message], cutoff: usize, protect: &[(usize, usize)]) -> bool {
    let mut pruned = false;
    for (mi, msg) in messages.iter_mut().enumerate().take(cutoff) {
        if msg.role != Role::Tool {
            continue;
        }
        for (bi, block) in msg.content.iter_mut().enumerate() {
            if protect.contains(&(mi, bi)) {
                continue;
            }
            if let Block::ToolResult {
                content, is_error, ..
            } = block
            {
                if content.len() >= MIN_FOLD_BYTES && !is_folded(content) {
                    *content = fold(content, *is_error);
                    pruned = true;
                }
            }
        }
    }
    pruned
}

/// 畳み込みマーカー（再短縮の冪等判定に使う）。
const FOLD_MARK: &str = "…［古い出力を要約のため省略";

pub(crate) fn is_folded(s: &str) -> bool {
    s.contains(FOLD_MARK)
}

/// 剪定で畳まれた `tool_result` 1 件（回答ごとの文脈の控えが使う）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoldedResult<'a> {
    /// 畳まれた結果の呼び出し ID（`tool_use_id`）。
    pub tool_use_id: &'a str,
    /// 畳んだ後も先頭に**丸ごと**残った文書（`<document>…</document>` と直後の ID 行）の数。
    /// 検索結果は並び順に入るので、先頭からこの数までは切られていない。
    pub intact_documents: usize,
}

/// 剪定で畳まれた `tool_result` を履歴の順に返す（どの結果が畳まれ、先頭に何件残ったか）。
///
/// 回答ごとの文脈の控え（chat）が「どの検索結果が文脈長の都合で切られたか」を数えるのに使う。
/// 剪定そのもの（[`ContextLimits::apply`]）の振る舞いは変えない。文書の境界は封筒の閉じタグの
/// 直後の ID 行（doc_search の `（file_id: …）`）が**行末まで**残っているかで数える。切れ目で
/// 補った閉じタグ（[`crate::tools::document_envelope::close_dangling`]）の後ろには ID 行が無く、
/// ID 行の途中で切れた文書は行末の `）` と改行が無いので、どちらも残ったとは数えない。
#[must_use]
pub fn folded_tool_results(messages: &[Message]) -> Vec<FoldedResult<'_>> {
    messages
        .iter()
        .filter(|m| m.role == Role::Tool)
        .flat_map(|m| m.content.iter())
        .filter_map(|b| match b {
            Block::ToolResult {
                tool_use_id,
                content,
                ..
            } => content.find(FOLD_MARK).map(|at| FoldedResult {
                tool_use_id: tool_use_id.as_str(),
                intact_documents: intact_documents(&content[..at]),
            }),
            _ => None,
        })
        .collect()
}

/// 畳んだ結果の先頭（注記より前）に丸ごと残った文書の数（閉じタグ＋行末までの ID 行）。
fn intact_documents(head: &str) -> usize {
    let mark = format!("{}\n（", crate::tools::document_envelope::CLOSE);
    head.match_indices(mark.as_str())
        .filter(|(at, _)| {
            let line = &head[at + mark.len()..];
            line.find('\n')
                .is_some_and(|end| line[..end].ends_with('）'))
        })
        .count()
}

/// tool_result 本文を「先頭 KEEP_HEAD_BYTES ＋省略注記」に畳む（UTF-8 境界を守る）。
fn fold(content: &str, is_error: bool) -> String {
    let mut end = KEEP_HEAD_BYTES.min(content.len());
    while end > 0 && !content.is_char_boundary(end) {
        end -= 1;
    }
    let omitted = content.len().saturating_sub(end);
    let tag = if is_error {
        "エラー出力"
    } else {
        "出力"
    };
    // 切れ目が封筒（<document> / <web_page>）の内側なら閉じてから注記を付ける。閉じないと
    // こちらの注記まで「文書のデータ」に見える（#1065）。
    let head = crate::tools::document_envelope::close_dangling(&content[..end]);
    format!("{head}{FOLD_MARK}: {tag} {omitted} バイト。{FOLD_HINT}］")
}

/// 畳んだ結果に添える案内（#1326）。
///
/// 注記が「省略」だけだと、モデルは畳まれた中身を「根拠が無かった」と読み違える。実際に、
/// 検索結果から正しく取った数値を「自分で入れた数字」と疑い、作業を止めて利用者に確認を
/// 求めた。中身はあったこと、確かめ方を書く。
///
/// 呼び直しを勧めるのは検索・読み取りのツールに限る。剪定はツールの種類を見ずに全結果を
/// 畳むので、変更を伴うツール（ファイル保存・編集・コマンド実行）を同じ引数で呼び直すと、
/// 確認ではなく保存や追記が重なる。そちらは保存先を読んで確かめるよう書く。
const FOLD_HINT: &str = "中身が無かったのではなく、文脈を空けるために省いただけ。\
     この出力を根拠に書いた内容を確かめるには、検索・読み取りのツールなら同じ引数で呼び直して\
     読む。保存・編集・コマンド実行など変更を伴うツールは呼び直さず、保存先を読んで確かめる。\
     検索対象が変わって呼び直しで同じ内容が返らなくても、前の結果が無かったことにはならない";

/// 省略（畳み込み）を始める閾値の、有効窓に対する千分率。
const SOFT_PERMILLE: usize = 600;
/// 非常時の閾値（千分率）。超えたら最後のツール結果以外を全て畳む。
const HARD_PERMILLE: usize = 850;
/// 1 ステップのツール結果の合計の上限（千分率）。直前の要約・剪定で空けた分に収まり、
/// 次のステップで soft を大きく超えない量。
const STEP_RESULTS_PERMILLE: usize = 300;

/// **最後のツール結果ブロック**の位置（剪定で守る対象）。
///
/// 次の一手（あるいは「まとめて」等の追質問への回答）の根拠は直前の観測なので、通常の剪定でも
/// 非常時でも消さない（末尾がユーザー発話でも、その手前の結果を守る）。メッセージ単位ではなく
/// ブロック単位で守る: 並列実行の結果は 1 つの Tool メッセージにまとまるため、メッセージごと
/// 守ると大きな結果が複数同時に返ったときに畳めず、そのまま溢れる。
fn last_result_position(messages: &[Message]) -> Option<(usize, usize)> {
    messages.iter().enumerate().rev().find_map(|(mi, m)| {
        m.content
            .iter()
            .rposition(|b| matches!(b, Block::ToolResult { .. }))
            .map(|bi| (mi, bi))
    })
}

/// 剪定で守る位置。**最後のツールのターン（Tool メッセージ）の結果は、まだモデルが一度も
/// 読んでいない**ので、1 ステップの結果の上限（[`WindowLimits::step_results`]）に収まって
/// いれば全部守る。収まらないとき（上限を入れる前の履歴・上限の無い経路）だけ、従来どおり
/// 最後の 1 件に絞る。
///
/// 並列で読んだ 12 件のうち 11 件を、モデルが見る前に畳むと、畳み注記が「呼び直せ」と促して
/// 同じ 11 件を読み直し、また畳まれる——を窓が溢れるまで繰り返した（実測・
/// docs/agent/small-model-harness.md）。
fn protected_positions(messages: &[Message], step_results: usize) -> Vec<(usize, usize)> {
    let Some((mi, _)) = last_result_position(messages) else {
        return Vec::new();
    };
    let positions: Vec<(usize, usize)> = messages[mi]
        .content
        .iter()
        .enumerate()
        .filter(|(_, b)| matches!(b, Block::ToolResult { .. }))
        .map(|(bi, _)| (mi, bi))
        .collect();
    let tokens: usize = messages[mi]
        .content
        .iter()
        .map(|b| match b {
            Block::ToolResult { content, .. } => text_tokens(content),
            _ => 0,
        })
        .sum();
    if tokens <= step_results {
        positions
    } else {
        last_result_position(messages).into_iter().collect()
    }
}

/// 1 run の剪定閾値（設定値とモデルの窓から決める）。
///
/// 判定は 2 系統ある。**設定値**（既定 24k）は従来どおり履歴の概算だけと比べる（この値は
/// その尺度で調整されてきたので、窓を知らないモデルの挙動は一切変えない）。**窓由来**の閾値は
/// system/ツール定義を含む実 prompt の見積り（[`ContextGauge`]）と比べる（溢れは prompt 全体で
/// 起きるため）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextLimits {
    /// 履歴の概算がこれを超えたら畳む（0 で剪定そのものを無効化）。
    pub history_soft: usize,
    /// 窓由来の閾値（窓を知らなければ `None`）。
    pub window: Option<WindowLimits>,
    pub keep_recent: usize,
}

/// 有効窓（窓 − 1 応答の出力上限）に対する閾値。単位は prompt 全体のトークン。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowLimits {
    /// 超えたら `keep_recent` を残して畳む（有効窓の 0.6）。
    pub soft: usize,
    /// 超えたら最後のツール結果以外を全て畳む（有効窓の 0.85・溢れ直前の非常手段）。
    pub hard: usize,
    /// 有効窓そのもの（窓 − 1 応答の出力上限）。
    pub effective: usize,
    /// 1 ステップで返すツール結果の合計の上限（有効窓の 0.3・[`crate::result_budget`]）。
    pub step_results: usize,
}

impl ContextLimits {
    /// 設定値（`soft_limit`・0 で無効）とモデルの窓から閾値を決める。
    ///
    /// 窓は**閾値を下げる方向にだけ**効く。大きい窓のモデルで設定値より遅く畳むことはしない
    /// （毎ステップ再送する履歴が増えてコストが伸びる。それは評価を経て決める判断）。
    #[must_use]
    pub fn resolve(
        soft_limit: usize,
        keep_recent: usize,
        window_tokens: Option<u32>,
        max_output_tokens: Option<u32>,
    ) -> Self {
        let window = window_tokens
            .map(|w| w.saturating_sub(max_output_tokens.unwrap_or(0)) as usize)
            .filter(|&u| u > 0 && soft_limit > 0)
            .map(|u| WindowLimits {
                soft: u * SOFT_PERMILLE / 1000,
                hard: u * HARD_PERMILLE / 1000,
                effective: u,
                step_results: u * STEP_RESULTS_PERMILLE / 1000,
            });
        ContextLimits {
            history_soft: soft_limit,
            window,
            keep_recent,
        }
    }

    /// 1 ステップのツール結果の上限（窓を知らない・無効なら `None`・[`crate::result_budget`]）。
    #[must_use]
    pub fn step_results(&self, enabled: bool) -> Option<usize> {
        self.window.filter(|_| enabled).map(|w| w.step_results)
    }

    /// 履歴を閾値に収める。まず `keep_recent` を残して畳み、それでも非常閾値を超えるなら
    /// 最後のツール結果以外を全て畳む。戻り値は「畳んだか」。
    pub fn apply(&self, messages: &mut [Message], gauge: &ContextGauge) -> bool {
        self.apply_with(messages, gauge, true)
    }

    /// [`Self::apply`] の段階を選べる版。`soft_fold = false` なら非常閾値（hard）の畳み込みだけを
    /// 行う（窓を知らないモデルには影響しない）。
    ///
    /// 要約による圧縮（[`crate::compaction`]）を使う run では、soft での畳み込みは圧縮が受け持つ。
    /// 畳み込みを残すと、圧縮の間隔（直後の 2 ステップ）に、まだ要約していない結果を畳んで
    /// 値を失う（実測: 思考にだけ値を書いたモデルが、畳まれた報告を読み直し続けた）。
    pub fn apply_with(
        &self,
        messages: &mut [Message],
        gauge: &ContextGauge,
        soft_fold: bool,
    ) -> bool {
        let soft_fold = soft_fold || self.window.is_none();
        if self.history_soft == 0 {
            return false;
        }
        let over_history = soft_fold && estimate_tokens(messages) > self.history_soft;
        let over_window = match self.window {
            Some(w) if soft_fold => gauge.tokens(messages) > w.soft,
            Some(w) => gauge.tokens(messages) > w.hard,
            None => false,
        };
        if !over_history && !over_window {
            return false;
        }
        // 守る位置は畳む前に決める（`keep_recent = 0` でも最後の結果は残す）。窓を知らない
        // モデルでは保護しない（設定値だけの剪定は従来どおり・#529）。
        let protect = self
            .window
            .map(|w| protected_positions(messages, w.step_results))
            .unwrap_or_default();
        let cutoff = messages.len().saturating_sub(self.keep_recent);
        let mut pruned = drop_old_reasoning(messages, cutoff);
        if soft_fold {
            pruned |= fold_results(messages, cutoff, &protect);
        }
        if self.window.is_some_and(|w| gauge.tokens(messages) > w.hard) {
            pruned |= fold_results(messages, messages.len(), &protect);
        }
        pruned
    }
}

/// 窓あふれで拒否されたときの最後の手段: 最後のツール結果以外を全て畳み、古い推論アイテムを
/// 落とす。戻り値は「畳んだか」。
pub(crate) fn emergency_fold(messages: &mut [Message]) -> bool {
    let protect: Vec<(usize, usize)> = last_result_position(messages).into_iter().collect();
    let cutoff = messages.len().saturating_sub(2);
    let dropped = drop_old_reasoning(messages, cutoff);
    fold_results(messages, messages.len(), &protect) | dropped
}

/// prompt 全体の実トークン数の見積り。履歴の見積り（[`estimate_prompt_tokens`]）に、プロバイダ
/// 実測との差（system プロンプト・ツール定義・トークナイザ差）を足す。差は直前ステップの実測で
/// 更新し、チェックポイントに載せて再開後も使う（再開直後のステップで差を落とさない）。
#[derive(Debug, Clone, Copy, Default)]
pub struct ContextGauge {
    overhead_tokens: usize,
    /// 差に含まれている（＝前回送った）ツール定義のトークン見積り。
    tool_tokens: usize,
}

impl ContextGauge {
    /// チェックポイントに保存した差から復元する。
    #[must_use]
    pub fn with_overhead(overhead_tokens: usize) -> Self {
        ContextGauge {
            overhead_tokens,
            tool_tokens: 0,
        }
    }

    /// 差に既に含まれているツール定義の見積り（以後の増分だけを [`Self::observe_tools`] で足す）。
    #[must_use]
    pub fn with_tool_tokens(mut self, tool_tokens: usize) -> Self {
        self.tool_tokens = tool_tokens;
        self
    }

    /// 次に送るツール定義の見積りを知らせる。
    ///
    /// `tool_search` が遅延ツールを読み込むと、次のリクエストから定義が文脈に増える。差は前回の
    /// 実測から求めたものなので、その増分を足しておかないと窓の判定が足りなくなる（溢れて
    /// 拒否されうる）。次の [`Self::calibrate`] で実測に置き換わる。
    pub fn observe_tools(&mut self, tool_tokens: usize) {
        if tool_tokens > self.tool_tokens {
            self.overhead_tokens = self
                .overhead_tokens
                .saturating_add(tool_tokens - self.tool_tokens);
        }
        self.tool_tokens = tool_tokens;
    }

    /// 現在の差（チェックポイントへ保存する）。
    #[must_use]
    pub fn overhead_tokens(&self) -> usize {
        self.overhead_tokens
    }

    /// 現在の履歴を送ったときの prompt トークンの見積り。
    #[must_use]
    pub fn tokens(&self, messages: &[Message]) -> usize {
        estimate_prompt_tokens(messages).saturating_add(self.overhead_tokens)
    }

    /// 実トークンが手元の見積りの何倍か（トークナイザ比・1.0〜4.0）。`static_est` は system と
    /// ツール定義の見積り（[`estimate_static_tokens`]）。
    ///
    /// 見積り（日本語 1 字 ≒ 1 トークン）は、日本語で重いトークナイザ（実測で Claude Haiku 5.5 は
    /// 約 2 倍）を下回る。窓の判定は実測で補正済みの [`Self::tokens`] で行うので、見積りの単位で
    /// 決める量（圧縮で残す直近・1 ステップの結果の上限）はこの比で割って揃える。揃えないと、閾値を
    /// 超えても「直近」に全部が収まり、要約に回す部分が無いまま窓に近づく。1 未満（見積りより軽い
    /// トークナイザ）は 1 に丸める（量を広げる方向には効かせない）。
    #[must_use]
    pub fn ratio(&self, messages: &[Message], static_est: usize) -> f64 {
        let est = estimate_prompt_tokens(messages).saturating_add(static_est);
        if est == 0 {
            return 1.0;
        }
        #[allow(clippy::cast_precision_loss)] // トークン数は f64 の仮数に十分収まる。
        let r = self.tokens(messages) as f64 / est as f64;
        r.clamp(1.0, 4.0)
    }

    /// 送った履歴の見積り（`sent_estimate`＝[`estimate_prompt_tokens`]）と、プロバイダが報告した
    /// prompt トークンで差を更新する。報告が無い（0）プロバイダでは補正しない。
    pub fn calibrate(&mut self, sent_estimate: usize, reported_prompt_tokens: u64) {
        if reported_prompt_tokens > 0 {
            let reported = usize::try_from(reported_prompt_tokens).unwrap_or(usize::MAX);
            self.overhead_tokens = reported.saturating_sub(sent_estimate);
        }
    }
}

#[cfg(test)]
mod tests;
