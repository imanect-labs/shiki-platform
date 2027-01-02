//! テナント撤去の対象の**単一定義**と、撤去・残りの確認（SAAS.2）。
//!
//! テナントのデータは、DB のほかに権限（OpenFGA）・実体（S3）・検索の索引・セッション・IdP・Langfuse などに
//! 分かれて置かれる。置き場所を足したのに撤去を足し忘れると、消したはずのデータが黙って残る。そこで:
//!
//! - 置き場所は [`Place`] に 1 つずつ並べる。消す処理（[`purge`]）も数える処理（[`Stores::count`]）も、
//!   `_` の無い `match` で [`Place`] を分岐する。足して片方を書き忘れるとコンパイルが通らない
//! - 設定（`AppConfig`）の項目は、どの置き場所か・なぜ顧客のデータを持たないかを `inventory_tests` が
//!   分解して言い切る。項目を足すとテストがコンパイルできず、分類を求める
//! - DB の表と権限の種類は並べない。表はカタログから、権限は名前空間から対象を決める
//!
//! 撤去（`DELETE /admin/tenants/{id}`）と確認コマンド（`shiki-admin tenant-residue`）は、同じ [`Stores`] で
//! 残りを数える。撤去は残りが 0 件になるまで完了の印を付けない。

mod purge;
mod stores;

pub use purge::purge;
pub use stores::Stores;

use std::{any::Any, fmt::Write as _};

use authz::TenantId;
use storage::tenant_fence::TenantFence;

/// [`Place`] と、その全件の一覧を一緒に作る（一覧だけの足し忘れを作らない）。
macro_rules! places {
    ($($(#[$doc:meta])* $name:ident => $label:literal,)+) => {
        /// テナントのデータを置く場所。**並びが撤去の順**。
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Place { $($(#[$doc])* $name,)+ }

        impl Place {
            /// 全ての置き場所（撤去の順）。
            pub const ALL: &'static [Place] = &[$(Place::$name,)+];

            /// 運用者に見せる名前。
            #[must_use]
            pub const fn label(self) -> &'static str {
                match self { $(Place::$name => $label,)+ }
            }
        }
    };
}

places! {
    /// Redis のセッション。入口を最初に閉じる。
    Sessions => "セッション",
    /// Keycloak の利用者・グループ・AD 連携。新しいログインを止める。
    IdentityProvider => "Keycloak",
    /// Postgres の全テナント表。データ基盤の副産物・台帳にある権限・実体も、行を頼りにここで消す。
    Database => "DB",
    /// オブジェクトストア。DB の段の後に届いた分を消す。
    Objects => "実体",
    /// Qdrant と Tantivy。索引を作り直す入力（DB のジョブ）が無くなってから消す。
    SearchIndex => "検索の索引",
    /// ChatGPT プランの資格情報ファイル（連携した本人のもの）。
    PersonalCredential => "個人の資格情報",
    /// Langfuse の LLM の記録。
    LlmTraces => "Langfuse",
    /// OpenFGA のタプル。ほかの段の後始末で付け外しされる分も含めて、最後に名前空間ごと外す。
    Permissions => "権限",
}

/// 残してよいもののうち、DB の表でないもの（名前, 理由）。DB の表は [`storage::tenant_scope::PURGE_RETAINED`]。
///
/// このコマンドは中身を調べない。
pub const RETAINED_OUTSIDE_DB: &[(&str, &str)] = &[
    ("バックアップ内の写し", "バックアップの保持期限で消える"),
    (
        "Redis の流量制限の数（wf:ratelimit: など）",
        "数と時刻だけで、キーの期限で消える",
    ),
    (
        "Redis のセッションの逆引き（shiki:sess:idx:）",
        "無効なセッションの番号だけで、セッションと同じ期限で消える",
    ),
    (
        "ログとトレース（OTLP の送り先）",
        "送り先の保持期限で消える。属性は ID と件数に限る決まり",
    ),
];

/// 1 つの置き場所に残るもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Residue {
    /// 種類（表名・権限の種類・索引の名前など）。
    pub kind: String,
    pub count: u64,
}

/// 1 つの置き場所を調べた結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finding {
    /// 調べた。空なら残りなし。
    Counted(Vec<Residue>),
    /// この構成では使っていない（理由）。
    NotUsed(&'static str),
    /// 調べられなかった（理由）。**残りなしとは扱わない。**
    Unknown(String),
}

/// 残りの確認の結果。
#[derive(Debug, Default)]
pub struct Report {
    pub findings: Vec<(Place, Finding)>,
    /// 残してよい DB の表（表名・理由・件数）。
    pub retained: Vec<(&'static str, &'static str, u64)>,
}

impl Report {
    /// すべての置き場所を調べ終え、残りが無いか。
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.unfinished().is_empty()
    }

    /// 残りがあるか、調べられなかった置き場所。
    #[must_use]
    pub fn unfinished(&self) -> Vec<Place> {
        // 調べていない置き場所も「残りなし」にしない。
        Place::ALL
            .iter()
            .copied()
            .filter(|place| {
                !self.findings.iter().any(|(p, f)| {
                    p == place
                        && match f {
                            Finding::Counted(rest) => rest.is_empty(),
                            Finding::NotUsed(_) => true,
                            Finding::Unknown(_) => false,
                        }
                })
            })
            .collect()
    }

    /// 残りの合計。
    #[must_use]
    pub fn total(&self) -> u64 {
        self.findings
            .iter()
            .filter_map(|(_, f)| match f {
                Finding::Counted(rest) => Some(rest.iter().map(|r| r.count).sum::<u64>()),
                _ => None,
            })
            .sum()
    }

    /// 人が読む形に整える。
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::from("## 残ってはいけないもの\n");
        for (place, finding) in &self.findings {
            let label = place.label();
            let _ = match finding {
                Finding::Counted(rest) if rest.is_empty() => writeln!(out, "{label}: 0 件"),
                Finding::Counted(rest) => {
                    let sum: u64 = rest.iter().map(|r| r.count).sum();
                    let _ = writeln!(out, "{label}: {sum} 件 ← 残っています");
                    rest.iter()
                        .try_for_each(|r| writeln!(out, "  {}: {} 件", r.kind, r.count))
                }
                Finding::NotUsed(why) => writeln!(out, "{label}: 対象なし（{why}）"),
                Finding::Unknown(why) => writeln!(out, "{label}: 調べられませんでした（{why}）"),
            };
        }
        out.push_str("\n## 残してよいもの\n");
        for (table, reason, n) in &self.retained {
            let _ = writeln!(out, "DB の {table}: {n} 件（{reason}）");
        }
        for (name, reason) in RETAINED_OUTSIDE_DB {
            let _ = writeln!(out, "{name}: 調べていません（{reason}）");
        }
        out
    }
}

/// Langfuse への送信をテナント撤去と排他にする門（[`TenantFence`] を通す）。
pub struct FencedTraces(TenantFence);

impl FencedTraces {
    #[must_use]
    pub fn new(fence: TenantFence) -> Self {
        FencedTraces(fence)
    }
}

#[async_trait::async_trait]
impl llm_gateway::TraceGate for FencedTraces {
    async fn enter(&self, tenant: &TenantId) -> Option<Box<dyn Any + Send>> {
        match self.0.enter(tenant).await {
            Ok(Some(pass)) => Some(Box::new(pass)),
            Ok(None) => None,
            Err(e) => {
                // 計装は best-effort。確かめられないときは、消した後に増やすより送らないほうを選ぶ。
                tracing::warn!(tenant_id = %tenant, error = %e, "テナントの状態を確かめられず、Langfuse への送信を見送りました");
                None
            }
        }
    }
}

#[cfg(test)]
mod inventory_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn clean() -> Report {
        Report {
            findings: Place::ALL
                .iter()
                .map(|p| (*p, Finding::Counted(vec![])))
                .collect(),
            retained: vec![("audit_log", "削除の証跡", 3)],
        }
    }

    #[test]
    fn clean_only_when_every_place_was_counted() {
        let mut r = clean();
        assert!(r.is_clean());
        r.findings[0].1 = Finding::NotUsed("未使用");
        assert!(r.is_clean(), "使っていない置き場所は残りなし");
        r.findings[1].1 = Finding::Unknown("止まっている".into());
        assert_eq!(r.unfinished(), vec![Place::ALL[1]]);
        // 調べ忘れた置き場所も残りなしにしない。
        r.findings.remove(1);
        assert_eq!(r.unfinished(), vec![Place::ALL[1]]);
        assert!(!Report::default().is_clean());
    }

    #[test]
    fn render_names_the_kind_and_count() {
        let mut r = clean();
        r.findings[2].1 = Finding::Counted(vec![Residue {
            kind: "thread".into(),
            count: 2,
        }]);
        assert_eq!(r.total(), 2);
        let text = r.render();
        assert!(text.contains("DB: 2 件 ← 残っています"), "{text}");
        assert!(text.contains("  thread: 2 件"), "{text}");
        assert!(
            text.contains("DB の audit_log: 3 件（削除の証跡）"),
            "{text}"
        );
        assert!(
            text.contains("バックアップ内の写し: 調べていません"),
            "{text}"
        );
    }
}
