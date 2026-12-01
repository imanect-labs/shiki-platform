//! 検索の取りこぼし診断（`SearchService::diagnose`）の結果型（単一定義）。
//!
//! 「期待した文書が検索のどの段階で落ちたか」を、段階ごとの順位とスコアだけで返す。
//! **本文（チャンクの content）は持たない**（診断は引用ではない）。api 層はこの型をそのまま
//! utoipa → OpenAPI → TS へ流す（手書きミラー禁止・codegen が正）。

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::search_types::SearchMode;

/// `POST /search/diagnose` のリクエスト（依頼者本人のセッションで呼ぶ内部 API）。
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct DiagnoseRequest {
    /// 診断する検索クエリ（通常検索と同じ入力）。
    pub query: String,
    /// 検索に出てほしかった文書（file）の ID。
    pub file_id: Uuid,
    /// 返す件数（通常検索と同じ既定・上限で丸める）。
    pub top_k: Option<u32>,
    /// 検索モード（既定 hybrid）。
    pub mode: Option<SearchMode>,
}

/// 期待した文書が落ちた段階（検索の処理順）。落ちていなければ [`DiagnoseStage::Found`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiagnoseStage {
    /// 索引に検索できるチャンクが無い（未取り込み・失敗）。dense 単独では埋め込みモデル版の
    /// 不一致も含む（keyword は埋め込みを使わないので hybrid / keyword では落ちない）。
    Index,
    /// 索引のチャンクが文書の最新の内容版より古い版のまま（新しい内容の取り込みが失敗・未完了）。
    /// rename / move だけの版の進みは内容が変わらないので該当しない。
    /// 検索には旧版の内容で当たるので、現行版の内容で期待した文書は出ないことがある。
    StaleVersion,
    /// pre-filter の可読タグに文書のタグが入らない（読める範囲の外）。
    Readable,
    /// dense 単独モードで、dense の候補に入らなかった。
    Dense,
    /// keyword 単独モードで、keyword の候補に入らなかった。
    Keyword,
    /// hybrid モードで、dense と keyword のどちらの候補にも入らなかった。
    Retrieval,
    /// 候補に入ったのに post-filter（OpenFGA の file 粒度の最終判定）の許可が得られなかった。
    /// 検索中に権限が剥奪されて拒否されたときは、読めない文書と同じく診断全体が NotFound になる。
    PostFilter,
    /// RRF 融合後の順位が rerank プールの上限より下だった。
    Fusion,
    /// rerank スコアが下限（`min_rerank_score`）未満だった（スコア下限で落ちた）。
    Rerank,
    /// 融合後の順位は top_k 以内だったのに、rerank で top_k より下へ押し出された。
    RerankDemoted,
    /// 融合後の順位の時点で top_k より下で、最終順位も top_k より下だった（top_k で切られた）。
    TopK,
    /// 落ちていない（検索結果に出る）。索引の記録（モデル版・古い版）より優先する。
    Found,
}

impl DiagnoseStage {
    /// 監査に残す文字列（serde の表記と同じ）。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            DiagnoseStage::Index => "index",
            DiagnoseStage::StaleVersion => "stale_version",
            DiagnoseStage::Readable => "readable",
            DiagnoseStage::Dense => "dense",
            DiagnoseStage::Keyword => "keyword",
            DiagnoseStage::Retrieval => "retrieval",
            DiagnoseStage::PostFilter => "post_filter",
            DiagnoseStage::Fusion => "fusion",
            DiagnoseStage::Rerank => "rerank",
            DiagnoseStage::RerankDemoted => "rerank_demoted",
            DiagnoseStage::TopK => "top_k",
            DiagnoseStage::Found => "found",
        }
    }
}

/// 索引の状態（`rag_ingest_job` の最新版と `rag_chunk`）。
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct IndexDiagnosis {
    /// 最新版の取り込みジョブの状態（`running` / `succeeded` / `skipped` / `failed` / `dead`）。
    /// ジョブが無ければ null。
    pub job_status: Option<String>,
    /// 最新の取り込みジョブの版。
    pub job_version: Option<i64>,
    /// 最新の取り込みジョブにエラーが記録されているか（エラー文は返さない）。
    pub job_has_error: bool,
    /// 検索対象のチャンク（leaf / table）の数。
    pub chunk_count: i64,
    /// 検索対象のチャンクの埋め込みモデル版（重複なし）。
    pub embedding_model_versions: Vec<String>,
    /// 全チャンクの埋め込みモデル版が現行設定と一致するか（チャンクが無ければ false）。
    /// 不一致で索引落ちと判定するのは dense 単独モードだけ。
    pub model_matches: bool,
    /// 検索対象チャンクの最も古い版（新旧が混在する途中の索引も古い版と判定できるように）。
    /// チャンクが無ければ null。
    pub indexed_version: Option<i64>,
    /// 文書の最新の内容版（`node_version` の提案でない版のうち現行版以下の最大）。rename / move は
    /// 内容を変えないので含まない。分からなければ null（古い版の判定はしない）。
    pub content_version: Option<i64>,
}

/// 読める範囲（pre-filter）の判定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ReadableDiagnosis {
    /// `tags`（可読タグで絞った）か `tenant_only`（上限超過で縮退・post-filter に全依存）。
    pub prefilter_mode: String,
    /// 文書（または祖先フォルダ）のタグが可読タグに入ったか。`tenant_only` では常に true。
    pub in_readable_tags: bool,
}

/// dense / keyword の 1 系統での位置（文書の最良チャンク）。
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct RetrievalDiagnosis {
    /// 最初に候補に入った取得ラウンド（1 始まり・バックフィルで 2 以降）。圏外なら null。
    pub round: Option<u32>,
    /// そのラウンドの候補内での順位（1 始まり）。圏外なら null。
    pub rank: Option<u32>,
    /// 最良チャンクのスコア。圏外のときは文書だけに絞った同じ検索で補った値。
    /// スコアの付かない文書（keyword で語が当たらない等）は null。
    pub score: Option<f32>,
}

/// RRF 融合後の位置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct FusionDiagnosis {
    /// 認可済みの候補を融合スコア順に並べたときの順位（1 始まり）。候補に無ければ null。
    pub rank: Option<u32>,
    /// rerank に回す候補数の上限（`max(rerank_pool, top_k)`）。
    pub pool_limit: u32,
}

/// rerank の結果。
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct RerankDiagnosis {
    /// rerank 後の順位（1 始まり・足切り前）。
    pub rank: Option<u32>,
    /// 最良チャンクの rerank スコア。
    pub score: Option<f32>,
    /// 足切りの下限（設定 `min_rerank_score`）。未設定なら null。
    pub min_score: Option<f32>,
}

/// 診断の結果。段階の記録が無い（その段階まで進まなかった・該当しないモード）ものは null。
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct SearchDiagnosis {
    pub file_id: Uuid,
    pub mode: SearchMode,
    pub top_k: u32,
    /// 落ちた段階（落ちていなければ `found`）。
    pub dropped_at: DiagnoseStage,
    pub index: IndexDiagnosis,
    pub readable: Option<ReadableDiagnosis>,
    /// dense の位置（keyword 単独モードでは null）。
    pub dense: Option<RetrievalDiagnosis>,
    /// keyword の位置（dense 単独モードでは null）。
    pub keyword: Option<RetrievalDiagnosis>,
    /// post-filter（OpenFGA）の判定。候補に入らず判定されなかったら null。
    pub post_filter_allowed: Option<bool>,
    pub fusion: Option<FusionDiagnosis>,
    pub rerank: Option<RerankDiagnosis>,
    /// 足切り後の最終順位（1 始まり）。`top_k` 以下なら検索結果のその位置に出る。
    pub final_rank: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_str_matches_serde() {
        for stage in [
            DiagnoseStage::Index,
            DiagnoseStage::StaleVersion,
            DiagnoseStage::Readable,
            DiagnoseStage::Dense,
            DiagnoseStage::Keyword,
            DiagnoseStage::Retrieval,
            DiagnoseStage::PostFilter,
            DiagnoseStage::Fusion,
            DiagnoseStage::Rerank,
            DiagnoseStage::RerankDemoted,
            DiagnoseStage::TopK,
            DiagnoseStage::Found,
        ] {
            assert_eq!(
                serde_json::to_value(stage).ok(),
                Some(serde_json::json!(stage.as_str()))
            );
        }
    }
}
