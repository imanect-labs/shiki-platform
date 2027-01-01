//! 認可チョークポイント: [`AuthzClient`] トレイトと OpenFGA 実装。
//!
//! アプリ本体は具象 [`OpenFgaClient`] ではなく `dyn AuthzClient` に依存し、
//! 認可判定を単一の [`AuthzClient::check`] に帰着させる。

use async_trait::async_trait;
use serde_json::Value;

use crate::{
    error::AuthzError,
    fga_http::{FgaHttp, MAX_CHECKS_PER_BATCH},
    model,
    object::FgaObject,
    subject::Subject,
    visible::BATCH_CHECKS_IN_FLIGHT,
    vocab::{ObjectType, Relation},
};

pub use crate::fga_http::ReadTupleKey;

/// OpenFGA `check` の整合性モード（PIT-11）。
///
/// ホットパス（通常の read 認可）は `MinimizeLatency`（既定・結果整合で高速）。共有解除を
/// **即時**に反映させたい read だけ `HigherConsistency` を使う（強整合・レイテンシ代償）。
/// 全 check を一律強整合にすると性能が劣化するため、必要な経路のみで明示的に選ぶ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Consistency {
    /// 結果整合・低レイテンシ（既定）。
    MinimizeLatency,
    /// 強整合（書込直後の付与/剥奪を即座に反映）。
    HigherConsistency,
}

impl Consistency {
    /// OpenFGA に送出する文字列。
    pub const fn as_str(self) -> &'static str {
        match self {
            Consistency::MinimizeLatency => "MINIMIZE_LATENCY",
            Consistency::HigherConsistency => "HIGHER_CONSISTENCY",
        }
    }
}

/// [`AuthzClient::batch_check`] の 1 問（`object#relation@subject` を持つか）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CheckTuple {
    pub subject: Subject,
    pub relation: Relation,
    pub object: FgaObject,
}

/// 認可判定の単一エントリポイント（単一チョークポイント）。
///
/// 判定（`check`）に加え、ReBAC タプルの付与/剥奪（`write_tuple`/`delete_tuple`）も
/// このトレイト裏に閉じ込める。StorageService 等はファイル作成時の `owner`/`parent`
/// タプル書き込みをここ経由で行い、OpenFGA 直叩きを排する。
#[async_trait]
pub trait AuthzClient: Send + Sync {
    /// `subject` が `object` に対して `relation` を持つか判定する。
    ///
    /// `consistency` で整合性モードを選ぶ（共有解除の即時反映が要る read は
    /// [`Consistency::HigherConsistency`]、それ以外は [`Consistency::MinimizeLatency`]）。
    async fn check(
        &self,
        subject: &Subject,
        relation: Relation,
        object: &FgaObject,
        consistency: Consistency,
    ) -> Result<bool, AuthzError>;

    /// 複数の check をまとめて判定する。結果は `items` と同じ順（Task 15.9・data-platform §16.4）。
    ///
    /// OpenFGA 実装は BatchCheck API で **50 問ごとに 1 往復**にまとめ、数本ずつ並べて送る。1 問でも判定に失敗したら
    /// 全体をエラーにする（単発 [`check`](Self::check) と同じく fail-closed）。
    ///
    /// 既定実装は 1 問ずつ [`check`](Self::check) を呼ぶ（追加的な拡張点。BatchCheck を持たない
    /// 実装・テストダブルはそのまま動く）。
    async fn batch_check(
        &self,
        items: &[CheckTuple],
        consistency: Consistency,
    ) -> Result<Vec<bool>, AuthzError> {
        let mut out = Vec::with_capacity(items.len());
        for i in items {
            out.push(
                self.check(&i.subject, i.relation, &i.object, consistency)
                    .await?,
            );
        }
        Ok(out)
    }

    /// `object#relation@subject` のタプルを付与する。**実際に付与したら `true`**、既存で
    /// no-op なら `false`。
    ///
    /// **冪等**: 既に存在するタプルの再付与は成功扱いとする（失敗した書込を同一操作の
    /// 再試行で安全に修復できるようにするため）。返す bool は補償ロールバックを実変更時のみに
    /// 限定するのに使う（冪等 no-op を巻き戻して既存共有を壊さない）。
    async fn write_tuple(
        &self,
        subject: &Subject,
        relation: Relation,
        object: &FgaObject,
    ) -> Result<bool, AuthzError>;

    /// `object#relation@subject` のタプルを剥奪する（共有解除・ノード削除等で使う）。
    /// **実際に剥奪したら `true`**、不在で no-op なら `false`。
    ///
    /// **冪等**: 存在しないタプルの剥奪は成功扱いとする。
    async fn delete_tuple(
        &self,
        subject: &Subject,
        relation: Relation,
        object: &FgaObject,
    ) -> Result<bool, AuthzError>;

    /// オブジェクトに張られた **直接タプル**を列挙する（共有相手一覧）。
    ///
    /// `relation` 指定でその relation のみ。継承（親フォルダ/部署メンバー）は展開せず、
    /// そのオブジェクトに直接書かれた tuple のみ返す（誰に共有したかの管理ビュー）。
    async fn read_tuples(
        &self,
        object: &FgaObject,
        relation: Option<Relation>,
    ) -> Result<Vec<ReadTupleKey>, AuthzError>;

    /// `subject` が `relation` を持つ `object_type` のオブジェクト id 一覧（共有された一覧）。
    ///
    /// 継承（部署メンバー・親フォルダ）も解決した**実効集合**を返す。
    async fn list_objects(
        &self,
        subject: &Subject,
        relation: Relation,
        object_type: ObjectType,
    ) -> Result<Vec<String>, AuthzError>;

    /// オブジェクトに張られた**全直接タプルを一括剥奪**する（テナント撤去・SAAS.2）。
    ///
    /// Read で列挙し write API の `deletes` でバッチ削除する。剥奪した件数を返す。
    /// **冪等**: タプルが無ければ 0 で成功。raw subject 文字列は authz crate 内に閉じ、
    /// 呼び出し側に生文字列の組み立て/解釈をさせない。
    async fn delete_object_tuples(&self, object: &FgaObject) -> Result<u32, AuthzError>;

    /// `subject` が**直接タプル**を持つ `object_type` のオブジェクト識別子（`type:id` 文字列）
    /// 一覧を返す（role reconciliation・SAAS.2）。
    ///
    /// [`list_objects`](Self::list_objects) と違い継承を**展開しない**（Read API の
    /// user＋object type プレフィクス問い合わせ）。剥奪対象の特定は直接タプルが正。
    async fn read_subject_objects(
        &self,
        subject: &Subject,
        object_type: ObjectType,
    ) -> Result<Vec<String>, AuthzError>;
}

/// OpenFGA への接続設定。
#[derive(Debug, Clone)]
pub struct OpenFgaConfig {
    /// OpenFGA HTTP API のベース URL（例: `http://openfga:8080`）。
    pub base_url: String,
    /// store 名（起動時に自己発見 or 作成）。
    pub store_name: String,
}

/// OpenFGA を backend とする [`AuthzClient`] 実装。
pub struct OpenFgaClient {
    fga: FgaHttp,
    store_id: String,
    model_id: String,
}

impl OpenFgaClient {
    /// store と authorization model を冪等に用意して接続する。
    ///
    /// `model_json` は `crates/authz/model/authorization-model.json` の内容
    /// （human レビュー済みの正本）を呼び出し側で読み込んで渡す。
    pub async fn connect(
        http: reqwest::Client,
        config: &OpenFgaConfig,
        model_json: &Value,
    ) -> Result<Self, AuthzError> {
        let fga = FgaHttp::new(http, &config.base_url);
        let (store_id, model_id) =
            model::ensure_store_and_model(&fga, &config.store_name, model_json).await?;
        Ok(OpenFgaClient {
            fga,
            store_id,
            model_id,
        })
    }

    /// 既にある store に、モデルを書き換えずに接続する（撤去・残りの確認用）。
    ///
    /// [`connect`](Self::connect) と違い store もモデルも作らない。store が無ければエラーにする
    /// （名前の打ち間違いで空の store を読み、「残りなし」と答えないため）。
    pub async fn open_existing(
        http: reqwest::Client,
        config: &OpenFgaConfig,
    ) -> Result<Self, AuthzError> {
        let fga = FgaHttp::new(http, &config.base_url);
        let store_id = fga
            .find_store(&config.store_name)
            .await?
            .ok_or_else(|| AuthzError::StoreUnavailable(config.store_name.clone()))?;
        let model_id = fga.latest_model_id(&store_id).await?.ok_or_else(|| {
            AuthzError::InvalidModel("store に authorization model がありません".into())
        })?;
        Ok(OpenFgaClient {
            fga,
            store_id,
            model_id,
        })
    }

    pub fn store_id(&self) -> &str {
        &self.store_id
    }

    pub fn model_id(&self) -> &str {
        &self.model_id
    }

    /// 生 HTTP クライアント（crate 内の移行ツール専用。アプリはトレイト経由のみ）。
    pub(crate) fn fga(&self) -> &FgaHttp {
        &self.fga
    }
}

/// span 属性用: FGA 識別子 `<type>:<tenant>|<local>` の type 部。
///
/// span には型・tenant・件数だけを載せ、local id（AD グループのパス等を含み得る）や
/// subject は載せない（属性は tenant_id と ID・件数に限る方針）。
fn span_object_type(object: &FgaObject) -> &str {
    object.as_str().split_once(':').map_or("", |(ty, _)| ty)
}

/// span 属性用: `<type>:<tenant>|<local>` 形式の識別子から tenant 部を取り出す
/// （名前空間化されていない識別子は空文字）。
fn span_tenant_of(qualified: &str) -> &str {
    qualified
        .split_once(':')
        .and_then(|(_, rest)| rest.split_once(crate::object::TENANT_SEP))
        .map_or("", |(tenant, _)| tenant)
}

/// span 属性用: [`FgaObject`] の tenant 部。
fn span_tenant(object: &FgaObject) -> &str {
    span_tenant_of(object.as_str())
}

/// span へのエラー記録（`#[instrument(err)]` の代わり）。
///
/// `err` はエラーの Display（OpenFGA の応答本文を含み得る）をそのまま span に載せるため、
/// **種別と HTTP ステータスだけ**を ERROR イベントとして残す（span は error 状態になる）。
fn record_err<T>(r: Result<T, AuthzError>) -> Result<T, AuthzError> {
    if let Err(e) = &r {
        let (kind, status) = match e {
            AuthzError::Http(_) => ("http", None),
            AuthzError::Unexpected { status, .. } => ("unexpected", Some(*status)),
            AuthzError::Decode(_) => ("decode", None),
            AuthzError::InvalidModel(_) => ("invalid_model", None),
            AuthzError::StoreUnavailable(_) => ("store_unavailable", None),
            AuthzError::TenantClosed => ("tenant_closed", None),
            AuthzError::TenantCheck(_) => ("tenant_check", None),
        };
        tracing::error!(error.kind = kind, status, "認可の呼び出しに失敗");
    }
    r
}

/// 一括判定の span 属性: 全問で同じ値ならその値、混在なら `"mixed"`（空なら空文字）。
///
/// 先頭の問いの値だけを載せると、種別の混ざった一括判定を誤って 1 種別に見せてしまう。
fn uniform<'a>(items: &'a [CheckTuple], f: impl Fn(&'a CheckTuple) -> &'a str) -> &'a str {
    let mut values = items.iter().map(f);
    let Some(first) = values.next() else {
        return "";
    };
    if values.all(|v| v == first) {
        first
    } else {
        "mixed"
    }
}

/// 一括判定の span に載せる「許可した件数」。
fn allowed_count(results: &[bool]) -> usize {
    results.iter().filter(|b| **b).count()
}

// span（認可チョークポイントの所要時間・docs/design.md §4.9）: 全メソッドに `authz.*` の
// INFO span を張る（既定 EnvFilter `info,...` で落ちない）。エラーは `err` で span を error に。
// 子ごとに呼ばれ得るループ（一覧の post-filter）は呼び出し側を `batch_check` に寄せ、
// 1 リクエストの span 数を抑える。
#[async_trait]
impl AuthzClient for OpenFgaClient {
    #[tracing::instrument(
        name = "authz.check",
        skip_all,
        fields(
            tenant_id = span_tenant(object),
            relation = relation.as_str(),
            object_type = span_object_type(object),
            allowed = tracing::field::Empty,
        )
    )]
    async fn check(
        &self,
        subject: &Subject,
        relation: Relation,
        object: &FgaObject,
        consistency: Consistency,
    ) -> Result<bool, AuthzError> {
        record_err(
            async {
                let allowed = self
                    .fga
                    .check(
                        &self.store_id,
                        &self.model_id,
                        subject.as_str(),
                        relation.as_str(),
                        object.as_str(),
                        consistency.as_str(),
                    )
                    .await?;
                tracing::Span::current().record("allowed", allowed);
                Ok(allowed)
            }
            .await,
        )
    }

    /// 50 問ずつの BatchCheck を [`BATCH_CHECKS_IN_FLIGHT`] 本ずつ並べて送り、入力順に並べ直す（BUG-163）。
    ///
    /// OpenFGA v1.8 の BatchCheck は 50 問に 100 ミリ秒ほどかかる（手元の計測）。順に送ると 600 問（テーブル 200 件 ×
    /// 3 relation の先読み）で 1.6 秒かかっていたのが、4 本ずつ並べると 0.6 秒ほどになる。1 回の頼みが OpenFGA に
    /// 同時に掛けるのは、BatchCheck 4 本（1 本は 50 問）まで。
    #[tracing::instrument(
        name = "authz.batch_check",
        skip_all,
        fields(
            tenant_id = uniform(items, |i| span_tenant(&i.object)),
            relation = uniform(items, |i| i.relation.as_str()),
            object_type = uniform(items, |i| span_object_type(&i.object)),
            count = items.len(),
            allowed_count = tracing::field::Empty,
        )
    )]
    async fn batch_check(
        &self,
        items: &[CheckTuple],
        consistency: Consistency,
    ) -> Result<Vec<bool>, AuthzError> {
        record_err(
            async {
                let mut out = Vec::with_capacity(items.len());
                for group in items.chunks(MAX_CHECKS_PER_BATCH * BATCH_CHECKS_IN_FLIGHT) {
                    let calls: Vec<_> = group
                        .chunks(MAX_CHECKS_PER_BATCH)
                        .map(|chunk| {
                            let keys: Vec<(&str, &str, &str)> = chunk
                                .iter()
                                .map(|i| {
                                    (i.subject.as_str(), i.relation.as_str(), i.object.as_str())
                                })
                                .collect();
                            async move {
                                self.fga
                                    .batch_check(
                                        &self.store_id,
                                        &self.model_id,
                                        &keys,
                                        consistency.as_str(),
                                    )
                                    .await
                            }
                        })
                        .collect();
                    for part in futures::future::try_join_all(calls).await? {
                        out.extend(part);
                    }
                }
                tracing::Span::current().record("allowed_count", allowed_count(&out));
                Ok(out)
            }
            .await,
        )
    }

    #[tracing::instrument(
        name = "authz.write_tuple",
        skip_all,
        fields(
            tenant_id = span_tenant(object),
            relation = relation.as_str(),
            object_type = span_object_type(object),
            changed = tracing::field::Empty,
        )
    )]
    async fn write_tuple(
        &self,
        subject: &Subject,
        relation: Relation,
        object: &FgaObject,
    ) -> Result<bool, AuthzError> {
        record_err(
            async {
                let changed = self
                    .fga
                    .write_tuple(
                        &self.store_id,
                        &self.model_id,
                        subject.as_str(),
                        relation.as_str(),
                        object.as_str(),
                    )
                    .await?;
                tracing::Span::current().record("changed", changed);
                Ok(changed)
            }
            .await,
        )
    }

    #[tracing::instrument(
        name = "authz.delete_tuple",
        skip_all,
        fields(
            tenant_id = span_tenant(object),
            relation = relation.as_str(),
            object_type = span_object_type(object),
            changed = tracing::field::Empty,
        )
    )]
    async fn delete_tuple(
        &self,
        subject: &Subject,
        relation: Relation,
        object: &FgaObject,
    ) -> Result<bool, AuthzError> {
        record_err(
            async {
                let changed = self
                    .fga
                    .delete_tuple(
                        &self.store_id,
                        &self.model_id,
                        subject.as_str(),
                        relation.as_str(),
                        object.as_str(),
                    )
                    .await?;
                tracing::Span::current().record("changed", changed);
                Ok(changed)
            }
            .await,
        )
    }

    #[tracing::instrument(
        name = "authz.read_tuples",
        skip_all,
        fields(
            tenant_id = span_tenant(object),
            relation = relation.map_or("", Relation::as_str),
            object_type = span_object_type(object),
            count = tracing::field::Empty,
        )
    )]
    async fn read_tuples(
        &self,
        object: &FgaObject,
        relation: Option<Relation>,
    ) -> Result<Vec<ReadTupleKey>, AuthzError> {
        record_err(
            async {
                let tuples = self
                    .fga
                    .read_tuples(
                        &self.store_id,
                        object.as_str(),
                        relation.map(Relation::as_str),
                    )
                    .await?;
                tracing::Span::current().record("count", tuples.len());
                Ok(tuples)
            }
            .await,
        )
    }

    #[tracing::instrument(
        name = "authz.list_objects",
        skip_all,
        fields(
            tenant_id = span_tenant_of(subject.as_str()),
            relation = relation.as_str(),
            object_type = object_type.as_str(),
            count = tracing::field::Empty,
        )
    )]
    async fn list_objects(
        &self,
        subject: &Subject,
        relation: Relation,
        object_type: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        record_err(
            async {
                let ids = self
                    .fga
                    .list_objects(
                        &self.store_id,
                        &self.model_id,
                        object_type.as_str(),
                        relation.as_str(),
                        subject.as_str(),
                    )
                    .await?;
                tracing::Span::current().record("count", ids.len());
                Ok(ids)
            }
            .await,
        )
    }

    #[tracing::instrument(
        name = "authz.delete_object_tuples",
        skip_all,
        fields(
            tenant_id = span_tenant(object),
            object_type = span_object_type(object),
            count = tracing::field::Empty,
        )
    )]
    async fn delete_object_tuples(&self, object: &FgaObject) -> Result<u32, AuthzError> {
        record_err(
            async {
                // Read で全直接タプルを列挙 → deletes 配列でバッチ削除（ページングしつつ収束まで）。
                let mut deleted: u32 = 0;
                loop {
                    let tuples = self
                        .fga
                        .read_tuples(&self.store_id, object.as_str(), None)
                        .await?;
                    if tuples.is_empty() {
                        tracing::Span::current().record("count", deleted);
                        return Ok(deleted);
                    }
                    deleted += self
                        .fga
                        .delete_tuples_batch(&self.store_id, &self.model_id, &tuples)
                        .await?;
                }
            }
            .await,
        )
    }

    #[tracing::instrument(
        name = "authz.read_subject_objects",
        skip_all,
        fields(
            tenant_id = span_tenant_of(subject.as_str()),
            object_type = object_type.as_str(),
            count = tracing::field::Empty,
        )
    )]
    async fn read_subject_objects(
        &self,
        subject: &Subject,
        object_type: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        record_err(
            async {
                let ids = self
                    .fga
                    .read_subject_objects(&self.store_id, subject.as_str(), object_type.as_str())
                    .await?;
                tracing::Span::current().record("count", ids.len());
                Ok(ids)
            }
            .await,
        )
    }
}

#[cfg(test)]
mod span_attr_tests {
    use super::*;

    #[test]
    fn span_attrs_extract_type_and_tenant_only() {
        let ns = crate::object::Namespace::for_tenant("acme");
        let file = ns.file("0b6f-uuid");
        assert_eq!(span_object_type(&file), "file");
        assert_eq!(span_tenant(&file), "acme");
        // subject（user:<tenant>|<local>）からも tenant 部だけを取り出す。
        assert_eq!(span_tenant_of(ns.user("alice").as_str()), "acme");
        // 名前空間化されていない識別子・型の無い文字列は空（local id を誤って載せない）。
        assert_eq!(span_tenant(&FgaObject::new(ObjectType::File, "raw")), "");
        assert_eq!(span_tenant_of("no-colon"), "");
        assert_eq!(span_tenant_of("file:no-sep"), "");
    }

    #[test]
    fn uniform_reports_mixed_types() {
        let ns = crate::object::Namespace::for_tenant("acme");
        let subject = ns.user("alice");
        let q = |object: FgaObject| CheckTuple {
            subject: subject.clone(),
            relation: Relation::Viewer,
            object,
        };
        let files = [q(ns.file("a")), q(ns.file("b"))];
        assert_eq!(uniform(&files, |i| span_object_type(&i.object)), "file");
        let mixed = [q(ns.file("a")), q(ns.folder("b"))];
        assert_eq!(uniform(&mixed, |i| span_object_type(&i.object)), "mixed");
        assert_eq!(uniform(&mixed, |i| i.relation.as_str()), "viewer");
        assert_eq!(uniform(&[], |i| i.relation.as_str()), "");
    }

    #[test]
    fn record_err_passes_values_through() {
        let e: Result<(), _> = record_err(Err(AuthzError::Unexpected {
            status: 400,
            body: "user:acme|alice".into(),
        }));
        assert!(e.is_err());
        for e in [
            AuthzError::InvalidModel("x".into()),
            AuthzError::StoreUnavailable("x".into()),
            AuthzError::Decode(serde_json::from_str::<Value>("{").unwrap_err()),
        ] {
            assert!(record_err::<()>(Err(e)).is_err());
        }
        assert_eq!(record_err(Ok::<_, AuthzError>(3)).unwrap(), 3);
    }

    #[test]
    fn allowed_count_counts_true_only() {
        assert_eq!(allowed_count(&[true, false, true]), 2);
        assert_eq!(allowed_count(&[]), 0);
    }
}
