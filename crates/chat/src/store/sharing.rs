//! `ChatStore`: 会話に話した人のほかの相手がいるかの判定（[`ChatStore::thread_audience`]・PIT-84・D-214）。
//!
//! 共有の付け外し・一覧と、作業フォルダの権限は [`super::workspace_access`] に置く。

#[allow(clippy::wildcard_imports)]
use super::*;

use authz::{AuthContext, AuthzError, ReadTupleKey, Relation};
use uuid::Uuid;

/// 会話を、話した人のほかに読める人がいるか（[`ChatStore::thread_audience`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ThreadAudience {
    /// スレッドの直接のタプルが 1 本以上あって、どれも話した人の owner・editor・commenter・viewer。
    SpeakerOnly,
    /// ほかの人かロールのタプルがある・タプルが無い・解釈できないタプルがある・読めなかった（fail-closed）。
    Shared,
}

impl ThreadAudience {
    /// 相手がいる（か、いないと確かめられなかった）。
    pub(crate) fn is_shared(self) -> bool {
        self == ThreadAudience::Shared
    }
}

/// スレッドの直接のタプルから相手の有無を決める（`me` は話した人の subject・`user:<tenant>|<id>`）。
///
/// [`ThreadAudience::SpeakerOnly`] は、タプルが 1 本以上あって、どれも主体が `me` で relation が thread の 4 つ
/// （owner・editor・commenter・viewer）のどれかのときだけ。ほかは全部 [`ThreadAudience::Shared`] にする。
/// - 空: 本物の会話には必ず owner のタプルがある（create_thread は書けなければ行を消して補償する）ので、異常として相手が
///   いる側に倒す。
/// - 持ち主でない話し手から見た owner も相手として数える。
/// - `role#member` は、話した人だけのロールでも数える（所属はスレッドの外で増減する）。
/// - 解釈できない主体と、知らない relation も数える。
pub(crate) fn audience_of(tuples: &[ReadTupleKey], me: &str) -> ThreadAudience {
    let only_me = !tuples.is_empty()
        && tuples.iter().all(|t| {
            t.user == me
                && matches!(
                    Relation::parse(&t.relation),
                    Some(
                        Relation::Owner | Relation::Editor | Relation::Commenter | Relation::Viewer
                    )
                )
        });
    if only_me {
        ThreadAudience::SpeakerOnly
    } else {
        ThreadAudience::Shared
    }
}

/// 読み取りの結果から相手の有無を決める（読めなければ [`ThreadAudience::Shared`]・fail-closed）。
pub(crate) fn audience_or_shared(
    read: Result<Vec<ReadTupleKey>, AuthzError>,
    me: &str,
) -> ThreadAudience {
    match read {
        Ok(tuples) => audience_of(&tuples, me),
        Err(_) => ThreadAudience::Shared,
    }
}

impl ChatStore {
    /// 会話（スレッド）に、話した人（`ctx` の主体）のほかに読める人がいるか（PIT-84・D-214）。
    ///
    /// スレッドに直接書いたタプルを全部読み、[`audience_of`] で決める。thread 型は owner・editor・commenter・viewer の
    /// 直接の relation だけを持ち、主体は user か `role#member` で、親も組織も持たない（共有リンクの付与も無い）ので、
    /// 直接のタプルで相手を数え尽くせる。relation は問わずに数える（閲覧だけの相手も相手）。
    ///
    /// - 読めなければ warn を残して [`ThreadAudience::Shared`] を返す。fail-closed を口の中に閉じ、呼び手が誤りを
    ///   「相手がいない」側に倒せないようにする。
    /// - 監査は書かない（前例: [`Self::sync_workspace`] も owner かを確かめずに読み、監査を残さない）。
    /// - [`Self::list_thread_shares`] は使わない。Owner を要求するので持ち主でない editor が話すと deny の監査を残して
    ///   断られ、呼ぶたびに一覧の監査を書くため。
    pub(crate) async fn thread_audience(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
    ) -> ThreadAudience {
        let read = self
            .authz
            .read_tuples(&ctx.ns().thread(&thread_id.to_string()), None)
            .await;
        if let Err(e) = &read {
            tracing::warn!(%thread_id, error = %e, "会話の共有の相手を読めないので、相手がいるものとして扱う");
        }
        audience_or_shared(read, ctx.subject().as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: &str = "user:t1|alice";

    fn tuple(user: &str, relation: &str) -> ReadTupleKey {
        ReadTupleKey {
            user: user.into(),
            relation: relation.into(),
            object: "thread:t1|00000000-0000-0000-0000-000000000001".into(),
        }
    }

    /// 話した人だけのタプルなら相手はいない（relation を問わない）。
    #[test]
    fn only_the_speaker_is_speaker_only() {
        assert_eq!(
            audience_of(&[tuple(ME, "owner")], ME),
            ThreadAudience::SpeakerOnly
        );
        assert_eq!(
            audience_of(&[tuple(ME, "owner"), tuple(ME, "editor")], ME),
            ThreadAudience::SpeakerOnly
        );
        assert!(!ThreadAudience::SpeakerOnly.is_shared());
    }

    /// 空・ほかの人・ロール・知らない relation・解釈できない主体は、どれも相手がいる側に倒す。
    #[test]
    fn anything_else_is_shared() {
        let cases: Vec<Vec<ReadTupleKey>> = vec![
            vec![],
            vec![tuple(ME, "owner"), tuple("user:t1|dave", "viewer")],
            // 話した人が持ち主でないとき（editor の bob が話す）の owner も相手。
            vec![tuple("user:t1|bob", "owner"), tuple(ME, "editor")],
            // 話した人だけのロールでも数える。
            vec![
                tuple(ME, "owner"),
                tuple("role:t1|solo#member", "commenter"),
            ],
            vec![tuple(ME, "owner"), tuple(ME, "can_share")],
            vec![tuple(ME, "owner"), tuple("user:*", "viewer")],
            vec![tuple(ME, "owner"), tuple("alice", "viewer")],
            // 別のテナントの同じ id は別の人。
            vec![tuple("user:t2|alice", "owner")],
        ];
        for tuples in cases {
            assert_eq!(
                audience_of(&tuples, ME),
                ThreadAudience::Shared,
                "{tuples:?}"
            );
        }
        assert!(ThreadAudience::Shared.is_shared());
    }

    /// 読めなければ相手がいる側に倒す（fail-closed）。読めれば中身で決める。
    #[test]
    fn unreadable_is_shared() {
        assert_eq!(
            audience_or_shared(Err(AuthzError::InvalidModel("down".into())), ME),
            ThreadAudience::Shared
        );
        assert_eq!(
            audience_or_shared(Ok(vec![tuple(ME, "owner")]), ME),
            ThreadAudience::SpeakerOnly
        );
        assert_eq!(audience_or_shared(Ok(vec![]), ME), ThreadAudience::Shared);
    }
}
