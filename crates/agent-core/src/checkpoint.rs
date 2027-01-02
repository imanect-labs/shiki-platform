//! チェックポイント（Task 5.5）。
//!
//! サブタスク境界で run の進捗（計画・消費・会話履歴・ステップ）を**直列化可能**な状態として
//! 切り出し、中断/再開を可能にする。durable run（`generation_run` の lease/fencing・design §4.4.1）に
//! 載せて永続化するのは chat/api 側（W3/W4）で、agent-core は状態の生成/復元だけを担う。
//!
//! **不変条件**: durability はステップ境界にのみ存在する。生成途中の LLM ストリームは保存しない
//! （復元時は当該ステップを頭から再生成する・design §4.4.1）。

use llm_gateway::Message;
use serde::{Deserialize, Serialize};

use crate::budget::Spent;
use crate::loop_detect::LoopDetector;
use crate::plan::Plan;

/// 再開可能な run 状態のスナップショット（ステップ境界で撮る）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Checkpoint {
    /// 現在の計画（サブタスク列）。
    pub plan: Plan,
    /// 累積消費（step/token/cost）。予算ガードは復元後もここから継続する。
    pub spent: Spent,
    /// 会話履歴（剪定後）。次ターンの入力・復元の起点。
    pub messages: Vec<Message>,
    /// 完了済みステップ数（＝次に走るステップ index）。
    pub step: usize,
    /// 失敗ループ検出器の状態（resume でも失敗履歴を引き継ぐ・旧チェックポイントは既定で空）。
    #[serde(default)]
    pub loop_detector: LoopDetector,
    /// 引用番号の台帳（再開しても `[n]` の通し番号が続く・#508。旧チェックポイントは空から）。
    #[serde(default)]
    pub citations: crate::cite::CitationLedger,
    #[serde(default)]
    pub help_citations: crate::help_cite::HelpCitationLedger,
    /// 剪定の見積りに足す、実測 prompt との差（system/ツール定義ぶん・#529）。再開直後の
    /// ステップでも窓判定から落とさないために載せる。`None` は未測定（旧チェックポイント・
    /// 1 ステップも生成していない）で、実測の結果 0 になった `Some(0)` とは区別する。
    #[serde(default)]
    pub context_overhead_tokens: Option<usize>,
    /// 停滞（同じ呼び出しが同じ結果を返し続ける）の観測（再開しても数え続ける）。
    #[serde(default)]
    pub repeats: crate::loop_detect::RepeatTracker,
    /// この run で要約による圧縮（[`crate::compaction`]）を試みた回数（縮まずに捨てた要約も
    /// 1 生成ぶん会計に積むので数える・会計の冪等キー）。
    #[serde(default)]
    pub compactions: u32,
    /// 保存した原本に振った参照の通し番号（[`crate::archive`]・再開しても重ならない）。
    #[serde(default)]
    pub archive_seq: u32,
    /// この run で実行した読み戻し（`recall_read` / `recall_search`）の回数。
    #[serde(default)]
    pub recalls: u32,
    /// 最後に呼ぶツール（`AgentOptions::final_tool`）が成功したか。圧縮で履歴から呼び出しが
    /// 消えても、提出済みを忘れて二重に提出させない。
    #[serde(default)]
    pub final_tool_done: bool,
    /// 最後に呼ぶツールの催促を済ませたか（圧縮で催促の文が消えても 2 度目を出さない）。
    #[serde(default)]
    pub final_tool_nudged: bool,
}

impl Checkpoint {
    /// 計画の題と、ハーネスが文脈に書き足した文（圧縮した要約・未完了の計画の連絡）のうち、モデルの書いた
    /// 部分を書き換える。どれも元の呼び出しが履歴から消えても残る。目印・見出し・利用者の発言の原文は変えない。
    pub fn edit_carried_text(&mut self, edit: &mut dyn FnMut(&mut String)) {
        for task in &mut self.plan.subtasks {
            edit(&mut task.title);
        }
        for block in self.messages.iter_mut().flat_map(|m| &mut m.content) {
            let llm_gateway::Block::Text { text } = block else {
                continue;
            };
            if text.starts_with(crate::compaction::SUMMARY_MARK) {
                crate::compaction::edit_summary(text, edit);
            } else {
                crate::agent_completion::edit_unfinished_titles(text, edit);
            }
        }
    }

    /// 空の初期チェックポイント（履歴を起点に新規開始）。
    #[must_use]
    pub fn start(messages: Vec<Message>) -> Self {
        Checkpoint {
            plan: Plan::default(),
            spent: Spent::default(),
            messages,
            step: 0,
            loop_detector: LoopDetector::default(),
            citations: crate::cite::CitationLedger::default(),
            help_citations: crate::help_cite::HelpCitationLedger::default(),
            context_overhead_tokens: None,
            repeats: crate::loop_detect::RepeatTracker::default(),
            compactions: 0,
            archive_seq: 0,
            recalls: 0,
            final_tool_done: false,
            final_tool_nudged: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use llm_gateway::Role;

    /// 未完了の計画の連絡は、題だけが変わり、1 度だけ出す判定に使う目印は残る。
    #[test]
    fn editing_carried_text_keeps_the_unfinished_plan_mark() {
        let mut cp = Checkpoint::start(vec![Message::text(Role::User, "計画を立てて")]);
        cp.plan.revise(vec![crate::plan::SubtaskInput {
            title: "計画の作業".into(),
            status: Some("doing".into()),
        }]);
        assert!(crate::agent_completion::nudge_unfinished_plan(
            &mut cp.messages,
            &cp.plan
        ));
        cp.edit_carried_text(&mut |s| *s = s.replace("計画", "＊").replace("作業", "＊"));
        assert_eq!(cp.plan.subtasks[0].title, "＊の＊");
        let text = serde_json::to_string(&cp.messages).expect("serialize");
        assert!(text.contains("未完了: ＊の＊") && text.contains("計画を立てて"));
        assert!(text.contains("依頼された作業"), "{text}");
        assert!(!crate::agent_completion::nudge_unfinished_plan(
            &mut cp.messages,
            &cp.plan
        ));
    }

    #[test]
    fn roundtrips_through_json() {
        let mut cp = Checkpoint::start(vec![Message::text(Role::User, "goal")]);
        cp.plan.revise(vec![crate::plan::SubtaskInput {
            title: "step 1".into(),
            status: Some("doing".into()),
        }]);
        cp.spent.add_step(100, 20, 300);
        cp.step = 3;
        // ループ検出器の失敗履歴も載せる（resume で失われないこと）。
        cp.loop_detector
            .observe("shell", &serde_json::json!({"cmd": "x"}), true);
        cp.loop_detector
            .observe("shell", &serde_json::json!({"cmd": "x"}), true);

        let json = serde_json::to_string(&cp).expect("serialize");
        let back: Checkpoint = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(cp, back);
        assert_eq!(back.plan.subtasks.len(), 1);
        assert_eq!(back.spent.steps, 1);
        assert_eq!(back.step, 3);
        // 復元した検出器は失敗履歴を保持: 同じ失敗の 3 回目（閾値 3）でループ判定に達する。
        let mut d = back.loop_detector;
        assert!(
            d.observe("shell", &serde_json::json!({"cmd": "x"}), true),
            "resume 後もループ検出履歴が継続する"
        );
    }

    #[test]
    fn measured_zero_overhead_is_distinct_from_unmeasured() {
        // 実測の結果 0 になった補正は、再開後も「測定済み」として残る（固定分の概算を足し直さない）。
        let mut cp = Checkpoint::start(vec![Message::text(Role::User, "goal")]);
        cp.context_overhead_tokens = Some(0);
        let json = serde_json::to_value(&cp).expect("serialize");
        let back: Checkpoint = serde_json::from_value(json.clone()).expect("deserialize");
        assert_eq!(back.context_overhead_tokens, Some(0));
        // フィールドの無い旧チェックポイントは未測定。
        let mut old = json;
        old.as_object_mut()
            .map(|o| o.remove("context_overhead_tokens"));
        let back: Checkpoint = serde_json::from_value(old).expect("deserialize");
        assert_eq!(back.context_overhead_tokens, None);
    }
}
