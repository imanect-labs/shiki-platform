//! 声掛けで始まった会話の履歴をモデルに渡せる形にする（#1482）。
//!
//! 新規作成の「AI と作る」で始めたスレッドは、スキルの声掛け（決まった文）がアシスタントの最初のメッセージに
//! なる。プロバイダには会話が利用者の発話から始まることを求めるものがあり、few-shot（user/assistant の対）を
//! 先頭に足すとアシスタントが続いてしまうので、先頭がアシスタントなら短い利用者の発話を前に置く。

use llm_gateway::{Message as LlmMessage, Role as LlmRole};

/// 声掛けの前に置く利用者の発話（指示ではなく、会話を始めたという事実だけ）。
pub(super) const OPENING_LEAD: &str = "（このスキルで会話を始めました）";

/// 履歴の先頭がアシスタントなら、[`OPENING_LEAD`] だけの利用者メッセージを前に置く。
pub(super) fn lead_with_user(messages: &mut Vec<LlmMessage>) {
    if messages
        .first()
        .is_some_and(|m| m.role == LlmRole::Assistant)
    {
        messages.insert(0, LlmMessage::text(LlmRole::User, OPENING_LEAD.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roles(messages: &[LlmMessage]) -> Vec<LlmRole> {
        messages.iter().map(|m| m.role).collect()
    }

    #[test]
    fn an_opening_gets_a_user_turn_in_front() {
        let mut msgs = vec![
            LlmMessage::text(LlmRole::Assistant, "何を作りますか".to_string()),
            LlmMessage::text(LlmRole::User, "週報".to_string()),
        ];
        lead_with_user(&mut msgs);
        assert_eq!(
            roles(&msgs),
            vec![LlmRole::User, LlmRole::Assistant, LlmRole::User]
        );
    }

    #[test]
    fn a_conversation_that_starts_with_the_user_is_left_alone() {
        let mut msgs = vec![LlmMessage::text(LlmRole::User, "こんにちは".to_string())];
        lead_with_user(&mut msgs);
        assert_eq!(msgs.len(), 1);
        let mut empty: Vec<LlmMessage> = Vec::new();
        lead_with_user(&mut empty);
        assert!(empty.is_empty());
    }
}
