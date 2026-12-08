//! 業務データのテーブル（台帳）を作る・直すエージェントの道具（`data_table_create` / `data_table_update`・T05）。
//!
//! - すべて data のチョークポイントを**発話ユーザー本人の `AuthContext`** で通す（昇格しない）。作成は
//!   [`DataStore::create_table`]（作った本人がテーブルの持ち主になる・データの画面の「新しいテーブル」と同じ入口）、
//!   状態の進め方は [`FsmStore::save_for_table`]（テーブルの設定の「状態の進め方」と同じ入口・持ち主だけ）、列の
//!   追加は [`DataStore::update_table_schema`]（持ち主だけ・足すだけ）。閲覧だけの人は直せない。
//! - どちらも書き込みなので `requires_confirmation = true`（承認カードを経ずに実行しない）。承認カードの中身は
//!   web が入力から利用者の言葉で組む（`web/src/components/chat/data-table-approval-summary.tsx`）。
//! - 列は表示名で受け、参照名（内部のキー）は省略できる（[`spec`]）。観測には参照名も書き、続くワークフロー
//!   （`human.approval` の `record.table`・状態の名前）や data_record_write で使わせる。
//! - 作ったテーブルは参照カード（builder_ref の data_table）で会話に出す（[`crate::builder_obs`]）。
//! - 作った後で状態の進め方の保存に失敗したら、作れたテーブルの参照を付けて理由を返す（空のテーブルを消す
//!   補償はしない。続きは data_table_update で設定させる）。

pub mod roles;
pub mod spec;

use std::fmt::Write as _;
use std::sync::Arc;

use agent_core::{Tool, ToolError, ToolName, ToolOutcome};
use authz::AuthContext;
use data::{
    DataError, DataStore, DataTable, FsmBody, FsmStore, NewDataTable, PolicyExpr, SaveTableFsm,
    TableSchema,
};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::builder_obs::{BuilderKind, BuilderRef};
use crate::data_tool::{denied, one_line, DataTableCatalog};
use crate::tool_args::{accept_object_args, TABLE_STATUS};
use roles::{resolve_roles, RoleDirectory};
use spec::{build_columns, build_fsm, role_names, ColumnSpec, ResolvedRoles, StatusSpec};

/// 観測に書く名前の上限（文字）。
const MAX_NAME_CHARS: usize = 60;

/// 道具が共有する依存（data・状態の進め方・部署のディレクトリ）。
#[derive(Clone)]
pub struct TableToolDeps {
    pub data: DataStore,
    pub fsm: Arc<FsmStore>,
    /// ワークフローの承認待ち（`human.approval`）の材料。状態の進め方を変えて、待っている判断ができなくなるなら
    /// 保存しない（画面の「状態の進め方」の保存と同じ確かめ・無ければ確かめない＝ワークフローの無い構成）。
    pub pending: Option<Arc<dyn PendingApprovals>>,
    /// 部署を名前で引く（無ければ部署は列でしか指定できない）。
    pub roles: Option<Arc<dyn RoleDirectory>>,
}

/// `data_table_create` の入力。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataTableCreateInput {
    /// テーブル名（画面に出る名前）。
    pub name: String,
    pub columns: Vec<ColumnSpec>,
    #[serde(default)]
    pub status: Option<StatusSpec>,
}

/// `data_table_update` の入力。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataTableUpdateInput {
    /// テーブルの id か名前。
    pub table: String,
    /// 足す列（既存の列は変えない）。
    #[serde(default)]
    pub add_columns: Vec<ColumnSpec>,
    /// 状態の進め方（設定し直すときだけ）。
    #[serde(default)]
    pub status: Option<StatusSpec>,
}

fn invalid(e: &serde_json::Error) -> ToolError {
    ToolError::Invalid(format!("入力が不正です: {e}"))
}

/// 配列の引数が JSON の文字列で来たら 1 段だけ読む（object の引数と同じ扱い・読めなければそのまま渡して型で断る）。
fn accept_array_arg(input: &mut Value, key: &str) {
    if let Some(slot) = input.as_object_mut().and_then(|m| m.get_mut(key)) {
        if let Value::String(raw) = slot {
            if let Ok(parsed @ Value::Array(_)) = serde_json::from_str::<Value>(raw) {
                *slot = parsed;
            }
        }
    }
}

/// 入力を読む（JSON の文字列で来た `status`・列の配列は 1 段だけ読む）。
fn parse<T: for<'de> Deserialize<'de>>(mut input: Value, array: &str) -> Result<T, ToolError> {
    accept_object_args(&mut input, &[TABLE_STATUS]).map_err(ToolError::Invalid)?;
    accept_array_arg(&mut input, array);
    serde_json::from_value(input).map_err(|e| invalid(&e))
}

/// 状態の列に選択肢が書かれていなければ、状態の一覧を選択肢にする（状態の列は状態の一覧と同じ選択肢を持つ）。
fn fill_status_options(columns: &mut [ColumnSpec], status: Option<&StatusSpec>) {
    let Some(st) = status else { return };
    let target = st.field.trim();
    if let Some(c) = columns
        .iter_mut()
        .find(|c| c.key.as_deref().map(str::trim) == Some(target) || c.name.trim() == target)
    {
        if c.options.is_empty() {
            c.options.clone_from(&st.states);
        }
    }
}

/// 進められる人を観測の言葉に（部署は指定された名前で言う）。
fn who_text(expr: &PolicyExpr, fields: &[data::FieldDef], roles: &ResolvedRoles) -> String {
    let field_name = |k: &str| {
        fields
            .iter()
            .find(|f| f.key == k)
            .map_or_else(|| k.to_string(), |f| f.label().to_string())
    };
    match expr {
        PolicyExpr::Public => "編集できる人みんな".into(),
        PolicyExpr::IsOwner => "レコードを作った人".into(),
        PolicyExpr::HasRole { role, .. } => {
            let name = roles
                .iter()
                .find(|(_, id)| *id == role)
                .map_or(role.as_str(), |(n, _)| n.as_str());
            format!("部署「{}」の人", one_line(name, MAX_NAME_CHARS))
        }
        PolicyExpr::FieldCmp { field, .. } => {
            format!("列「{}」に入っている人", field_name(field))
        }
        PolicyExpr::Any(parts) => parts
            .iter()
            .map(|p| who_text(p, fields, roles))
            .collect::<Vec<_>>()
            .join("・"),
        PolicyExpr::All(_) => "条件に合う人".into(),
    }
}

/// 観測に書くテーブルの中身（[`DataTable`] から写す・テストで組めるように）。
#[derive(Debug, Clone)]
struct TableInfo {
    id: Uuid,
    name: String,
    schema_version: i64,
    schema: TableSchema,
}

impl From<&DataTable> for TableInfo {
    fn from(t: &DataTable) -> Self {
        TableInfo {
            id: t.id,
            name: t.name.clone(),
            schema_version: t.schema_version,
            schema: t.schema.clone(),
        }
    }
}

/// テーブルの説明（観測・AI が続きの作業で使う参照名と状態を書く）。
fn describe(table: &TableInfo, fsm: Option<&FsmBody>, roles: &ResolvedRoles) -> String {
    let mut out = String::new();
    let schema = &table.schema;
    let _ = writeln!(out, "列（表示名 / 参照名 / 型）:");
    for f in &schema.fields {
        let mut notes = vec![type_label(f.field_type).to_string()];
        if f.required {
            notes.push("必須".into());
        }
        if f.unique {
            notes.push("重複なし".into());
        }
        if !f.options.is_empty() {
            notes.push(format!("選択肢: {}", f.options.join("・")));
        }
        let _ = writeln!(
            out,
            "- {} / {} / {}",
            one_line(f.label(), MAX_NAME_CHARS),
            f.key,
            notes.join("・")
        );
    }
    if let (Some(status), Some(body)) = (schema.status_field.as_deref(), fsm) {
        let label = schema.field(status).map_or(status, data::FieldDef::label);
        let _ = writeln!(
            out,
            "状態の列: {} / {status}（最初の状態: {}。レコードを追加すると最初の状態になる。状態は data_record_write では変えられず、進められる人が進める）",
            one_line(label, MAX_NAME_CHARS),
            body.states.first().map_or("", String::as_str)
        );
        let _ = writeln!(out, "状態の進め方:");
        for t in &body.transitions {
            let _ = writeln!(
                out,
                "- {} → {}: {}",
                t.from,
                t.to,
                who_text(&t.actor, &schema.fields, roles)
            );
        }
        let _ = writeln!(
            out,
            "ワークフローで承認を待つ（human.approval）なら、record.table にこのテーブルの id、approve / reject / return の to に上の状態の名前を使う。"
        );
    }
    out
}

const fn type_label(t: data::FieldType) -> &'static str {
    use data::FieldType as T;
    match t {
        T::Text => "文字",
        T::Number => "数値",
        T::Date => "日付",
        T::DateTime => "日時",
        T::Select => "単一選択",
        T::MultiSelect => "複数選択",
        T::UserRef => "ユーザー",
        T::RoleRef => "部署",
        T::FileRef => "ファイル",
        T::RecordRef => "リンク",
        T::Lookup | T::Computed | T::Rollup | T::Formula => "計算",
        T::CreatedBy => "作成者",
    }
}

/// 成功の観測（説明＋参照の行・参照カード）。
fn done(
    verb: &str,
    table: &TableInfo,
    fsm: Option<&FsmBody>,
    roles: &ResolvedRoles,
) -> ToolOutcome {
    let r = BuilderRef::new(
        BuilderKind::DataTable,
        table.id,
        &table.name,
        table.schema_version,
    );
    let mut outcome = ToolOutcome::ok(format!(
        "テーブル「{}」を{verb}しました（id: {}）。\n{}{}",
        one_line(&table.name, MAX_NAME_CHARS),
        table.id,
        describe(table, fsm, roles),
        r.line()
    ));
    outcome.builder_refs.push(r.to_value());
    outcome
}

/// 途中まで済んだときの観測（作れた・直せたテーブルの参照つきの誤り）。
fn partial(table: &TableInfo, done_part: &str, err: &DataError) -> ToolOutcome {
    let r = BuilderRef::new(
        BuilderKind::DataTable,
        table.id,
        &table.name,
        table.schema_version,
    );
    let reason = denied(err).content;
    let mut outcome = ToolOutcome::error(format!(
        "テーブル「{}」は{done_part}が、状態の進め方を設定できませんでした: {reason}\n\
         直してから data_table_update（table にこの id）で status を設定し直してください（テーブルは作り直さない）。\n{}",
        one_line(&table.name, MAX_NAME_CHARS),
        r.line()
    ));
    outcome.builder_refs.push(r.to_value());
    outcome
}

/// 承認を待っている判断の組（いまの状態 → 判断の行き先）と数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingMove {
    pub from: String,
    pub to: String,
    pub count: i64,
}

/// ワークフローの承認待ち（`human.approval`）を引く口（テナントとテーブルで絞る・数だけ）。
#[async_trait::async_trait]
pub trait PendingApprovals: Send + Sync {
    async fn pending_moves(
        &self,
        tenant_id: &str,
        table_id: Uuid,
    ) -> Result<Vec<PendingMove>, String>;
}

#[async_trait::async_trait]
impl PendingApprovals for workflow_engine::ApprovalStore {
    async fn pending_moves(
        &self,
        tenant_id: &str,
        table_id: Uuid,
    ) -> Result<Vec<PendingMove>, String> {
        workflow_engine::ApprovalStore::pending_moves(self, tenant_id, table_id)
            .await
            .map(|v| {
                v.into_iter()
                    .map(|m| PendingMove {
                        from: m.from,
                        to: m.to,
                        count: m.count,
                    })
                    .collect()
            })
            .map_err(|e| {
                tracing::warn!(error = %e, "承認待ちの数の取得に失敗");
                "承認を待っているレコードを確かめられませんでした。".to_string()
            })
    }
}

/// 新しい進め方で判断できなくなる承認待ちがあれば、その説明（画面の保存の 409 `fsm_in_use` と同じ判定）。
async fn lost_pending(
    p: &dyn PendingApprovals,
    ctx: &AuthContext,
    table_id: Uuid,
    body: &FsmBody,
) -> Result<Option<String>, String> {
    let lost: Vec<PendingMove> = p
        .pending_moves(ctx.tenant_id(), table_id)
        .await?
        .into_iter()
        .filter(|m| body.transition(&m.from, &m.to).is_none())
        .collect();
    if lost.is_empty() {
        return Ok(None);
    }
    let n: i64 = lost.iter().map(|m| m.count).sum();
    let moves = lost
        .iter()
        .map(|m| format!("{} → {}（{} 件）", m.from, m.to, m.count))
        .collect::<Vec<_>>()
        .join("、");
    Ok(Some(format!(
        "ワークフローで承認を待っているレコードが {n} 件あり、この変更では判断できなくなります（{moves}）。\
         テーブルは変更していません。これらの進め方を残すか、承認が終わってから変えてください。"
    )))
}

/// テーブルに状態の進め方を保存する（持ち主だけ）。
async fn save_fsm(
    deps: &TableToolDeps,
    ctx: &AuthContext,
    table: &DataTable,
    status_field: String,
    body: FsmBody,
    applicant_write_lock: Option<String>,
    trace_id: Option<&str>,
) -> Result<DataTable, DataError> {
    deps.fsm
        .save_for_table(
            ctx,
            table.id,
            &SaveTableFsm {
                status_field,
                body,
                applicant_write_lock,
                expected_schema_version: table.schema_version,
            },
            trace_id,
        )
        .await
}

/// `data_table_create`（テーブル＋状態の進め方を作る・作った本人が持ち主・承認必須）。
pub struct DataTableCreateTool {
    deps: TableToolDeps,
}

impl DataTableCreateTool {
    #[must_use]
    pub fn new(deps: TableToolDeps) -> Self {
        DataTableCreateTool { deps }
    }
}

const CREATE_DESCRIPTION: &str = "業務データのテーブル（台帳）を新しく作る。列（表示名・型・必須・選択肢）と、必要なら\
     状態の進め方（状態の一覧・どの状態からどの状態へ・誰が進められるか）を一度に決める。実行前にユーザーの承認を求め、\
     作ったテーブルはあなた（ユーザー本人）が持ち主になる。承認は画面のカードで求めるので、呼ぶ前に文章で\
     「作ってよいか」を聞き返さない（確認が二重になる）。決めかねる点（列・型）があるときだけ聞く。\n\
     - columns の name は画面に出る表示名（日本語でよい）。key は参照名（英小文字・数字・_、先頭は英小文字）で、\
     ユーザーには聞かずあなたが決めてよい（省略すると field_1 のように振る）。後のワークフロー・data_record_write では\
     この参照名を使う。\n\
     - type: text（文字）・number（数値）・date（日付）・datetime（日時）・select（単一選択・options 必須）・\
     multi_select（複数選択・options 必須）・user（社内の人）・role（部署）・created_by（レコードを追加した人で自動的に埋まる）。\n\
     - 承認や確認の流れがあるときは、状態の列を select で作り、status に field（その列の表示名か参照名）・states\
     （先頭が最初の状態。省略するとその列の options の順）・transitions（[{from, to, who}]）を書く。who は進められる人の\
     配列で、{\"role\":\"部署名\"}（その部署と配下の人）・{\"field\":\"列名\"}（レコードのユーザー・部署の列に入っている人）・\
     \"creator\"（レコードを作った人）・\"editors\"（テーブルを編集できる人みんな）のどれか。状態はレコードの追加で最初の\
     状態になり、進められる人だけが進める。ワークフローの承認待ち（human.approval）はこのテーブルの id と状態の名前を使う。\n\
     例: {\"name\":\"経費申請\",\"columns\":[{\"name\":\"件名\",\"key\":\"title\",\"type\":\"text\",\"required\":true},\
     {\"name\":\"金額\",\"key\":\"amount\",\"type\":\"number\",\"required\":true},\
     {\"name\":\"状態\",\"key\":\"status\",\"type\":\"select\",\"options\":[\"申請中\",\"承認\",\"却下\"]}],\
     \"status\":{\"field\":\"status\",\"transitions\":[{\"from\":\"申請中\",\"to\":\"承認\",\"who\":[{\"role\":\"経理部\"}]},\
     {\"from\":\"申請中\",\"to\":\"却下\",\"who\":[{\"role\":\"経理部\"}]}]}}\n\
     既にあるテーブルに列を足す・状態の進め方を変えるときは data_table_update を使う。";

/// 列の指定の input_schema（作成・更新で共有）。
fn columns_schema() -> Value {
    json!({
        "type": "array",
        "minItems": 1,
        "items": {
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "表示名（画面に出る名前）" },
                "key": { "type": "string", "description": "参照名（英小文字・数字・_・省略可）" },
                "type": { "type": "string", "enum": ["text", "number", "date", "datetime", "select", "multi_select", "user", "role", "created_by"] },
                "required": { "type": "boolean" },
                "unique": { "type": "boolean", "description": "重複を許さない" },
                "options": { "type": "array", "items": { "type": "string" }, "description": "選択肢（select・multi_select）" },
                "description": { "type": "string", "description": "列の説明" }
            },
            "required": ["name", "type"]
        }
    })
}

/// 状態の進め方の input_schema（作成・更新で共有）。
fn status_schema() -> Value {
    json!({
        "type": "object",
        "description": "状態の進め方",
        "properties": {
            "field": { "type": "string", "description": "状態の列（単一選択の列の表示名か参照名）" },
            "states": { "type": "array", "items": { "type": "string" }, "description": "状態の一覧（先頭が最初の状態・省略可）" },
            "transitions": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "from": { "type": "string" },
                        "to": { "type": "string" },
                        "who": {
                            "type": "array",
                            "description": "進められる人: {\"role\":\"部署名\"}・{\"field\":\"列名\"}・\"creator\"・\"editors\"",
                            "items": {}
                        }
                    },
                    "required": ["from", "to", "who"]
                }
            }
        },
        "required": ["field", "transitions"]
    })
}

#[async_trait::async_trait]
impl Tool for DataTableCreateTool {
    fn name(&self) -> &str {
        ToolName::DataTableCreate.as_str()
    }
    fn description(&self) -> &'static str {
        CREATE_DESCRIPTION
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "テーブル名" },
                "columns": columns_schema(),
                "status": status_schema()
            },
            "required": ["name", "columns"]
        })
    }
    fn requires_confirmation(&self) -> bool {
        true
    }
    async fn call(
        &self,
        ctx: &AuthContext,
        input: Value,
        trace_id: Option<&str>,
    ) -> Result<ToolOutcome, ToolError> {
        let mut input: DataTableCreateInput = parse(input, "columns")?;
        fill_status_options(&mut input.columns, input.status.as_ref());
        // 作り始める前に、列・状態の進め方・部署をすべて確かめる（途中で断って空のテーブルを残さない）。
        let fields = match build_columns(&input.columns, &[]) {
            Ok(f) => f,
            Err(m) => return Ok(ToolOutcome::error(m)),
        };
        let (roles, fsm) = match &input.status {
            None => (ResolvedRoles::new(), None),
            Some(st) => {
                let roles =
                    match resolve_roles(self.deps.roles.as_deref(), ctx, &role_names(st)).await {
                        Ok(r) => r,
                        Err(m) => return Ok(ToolOutcome::error(m)),
                    };
                match build_fsm(st, &fields, &roles) {
                    Ok(f) => (roles, Some(f)),
                    Err(m) => return Ok(ToolOutcome::error(m)),
                }
            }
        };
        let schema = TableSchema {
            fields,
            status_field: None,
            row_policy: None,
            field_policy: Vec::new(),
            aggregate_min_rows: None,
            fsm_ref: None,
            rag: None,
        };
        let created = match self
            .deps
            .data
            .create_table(
                ctx,
                NewDataTable {
                    name: input.name.clone(),
                    schema,
                },
                trace_id,
            )
            .await
        {
            Ok(t) => t,
            Err(DataError::NameTaken) => {
                return Ok(ToolOutcome::error(format!(
                    "「{}」という名前のテーブルは作れません（同じ名前のテーブルがあります）。別の名前にするか、\
                     既にあるテーブルなら data_table_update で列を足してください。",
                    one_line(input.name.trim(), MAX_NAME_CHARS)
                )))
            }
            Err(e) => return Ok(denied(&e)),
        };
        let Some((status_field, body)) = fsm else {
            return Ok(done("作成", &(&created).into(), None, &roles));
        };
        match save_fsm(
            &self.deps,
            ctx,
            &created,
            status_field,
            body.clone(),
            None,
            trace_id,
        )
        .await
        {
            Ok(t) => Ok(done("作成", &(&t).into(), Some(&body), &roles)),
            Err(e) => Ok(partial(&(&created).into(), "作成しました", &e)),
        }
    }
}

/// `data_table_update`（列を足す・状態の進め方を設定し直す・持ち主だけ・承認必須）。
pub struct DataTableUpdateTool {
    deps: TableToolDeps,
}

impl DataTableUpdateTool {
    #[must_use]
    pub fn new(deps: TableToolDeps) -> Self {
        DataTableUpdateTool { deps }
    }

    /// テーブルの指定（id か名前）を id へ。名前は本人が読めるテーブルの一覧の中で引く。
    async fn resolve(&self, ctx: &AuthContext, table: &str) -> Result<Uuid, ToolOutcome> {
        if let Ok(id) = Uuid::parse_str(table.trim()) {
            return Ok(id);
        }
        let catalog = DataTableCatalog::load(&self.deps.data, ctx)
            .await
            .map_err(|e| denied(&e))?;
        catalog.resolve(table).map_err(ToolOutcome::error)
    }
}

const UPDATE_DESCRIPTION: &str = "既にある業務データのテーブルに列を足す（add_columns）か、状態の進め方を設定し直す\
     （status）。テーブルの持ち主だけができ、実行前にユーザーの承認を求める。既存の列は変えない・消さない。\
     add_columns と status の書き方は data_table_create と同じ（status の field には既存の列も足す列も使える。\
     状態の進め方を一度作った後は、状態の列は変えられない）。table はテーブルの id（data_table_create の結果の id）か名前。";

#[async_trait::async_trait]
impl Tool for DataTableUpdateTool {
    fn name(&self) -> &str {
        ToolName::DataTableUpdate.as_str()
    }
    fn description(&self) -> &'static str {
        UPDATE_DESCRIPTION
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "table": { "type": "string", "description": "テーブルの id か名前" },
                "add_columns": columns_schema(),
                "status": status_schema()
            },
            "required": ["table"]
        })
    }
    fn requires_confirmation(&self) -> bool {
        true
    }
    async fn call(
        &self,
        ctx: &AuthContext,
        input: Value,
        trace_id: Option<&str>,
    ) -> Result<ToolOutcome, ToolError> {
        let mut input: DataTableUpdateInput = parse(input, "add_columns")?;
        if input.add_columns.is_empty() && input.status.is_none() {
            return Err(ToolError::Invalid(
                "add_columns か status のどちらかを指定してください。".into(),
            ));
        }
        fill_status_options(&mut input.add_columns, input.status.as_ref());
        let table_id = match self.resolve(ctx, &input.table).await {
            Ok(id) => id,
            Err(o) => return Ok(o),
        };
        // 持ち主でなければ、ここ（状態の進め方の読み取り）で断られる（閲覧だけの人は直せない）。
        // 申請者の決まりは、それを読んだときのスキーマの版と組で扱う（間に別の更新が入ったら、古い決まりで上書き
        // しないよう競合として断る）。
        let (lock, read_version) = match self.deps.fsm.table_fsm(ctx, table_id, trace_id).await {
            Ok(f) => (f.applicant_write_lock, f.schema_version),
            Err(e) => return Ok(denied(&e)),
        };
        let table = match self.deps.data.get_table(ctx, table_id, trace_id).await {
            Ok(t) if t.schema_version == read_version => t,
            Ok(t) => {
                return Ok(denied(&DataError::Conflict(format!(
                    "テーブルが読んでいる間に変更されました（版 {read_version} → {}）",
                    t.schema_version
                ))))
            }
            Err(e) => return Ok(denied(&e)),
        };
        let added = if input.add_columns.is_empty() {
            Vec::new()
        } else {
            match build_columns(&input.add_columns, &table.schema.fields) {
                Ok(f) => f,
                Err(m) => return Ok(ToolOutcome::error(m)),
            }
        };
        let mut all_fields = table.schema.fields.clone();
        all_fields.extend(added.iter().cloned());
        let (roles, fsm) = match &input.status {
            None => (ResolvedRoles::new(), None),
            Some(st) => {
                let roles =
                    match resolve_roles(self.deps.roles.as_deref(), ctx, &role_names(st)).await {
                        Ok(r) => r,
                        Err(m) => return Ok(ToolOutcome::error(m)),
                    };
                match build_fsm(st, &all_fields, &roles) {
                    Ok(f) => (roles, Some(f)),
                    Err(m) => return Ok(ToolOutcome::error(m)),
                }
            }
        };
        // 書く前に、承認を待っているレコードが判断できなくなる変更を断る（持ち主だと確かめた後に数だけ言う）。
        if let (Some((_, body)), Some(p)) = (&fsm, &self.deps.pending) {
            match lost_pending(p.as_ref(), ctx, table_id, body).await {
                Ok(None) => {}
                Ok(Some(msg)) => return Ok(ToolOutcome::error(msg)),
                Err(m) => return Ok(ToolOutcome::error(m)),
            }
        }
        let table = if added.is_empty() {
            table
        } else {
            let mut next = table.schema.clone();
            next.fields.extend(added);
            match self
                .deps
                .data
                .update_table_schema(ctx, table_id, next, Some(table.schema_version), trace_id)
                .await
            {
                Ok(t) => t,
                Err(e) => return Ok(denied(&e)),
            }
        };
        let Some((status_field, body)) = fsm else {
            let current = self.current_fsm(ctx, &table, trace_id).await;
            return Ok(done("更新", &(&table).into(), current.as_ref(), &roles));
        };
        match save_fsm(
            &self.deps,
            ctx,
            &table,
            status_field,
            body.clone(),
            // 「最初の状態を過ぎたら申請者は書き換えられない」決まりは引き継ぐ（None は「外す」の意味になる）。
            lock,
            trace_id,
        )
        .await
        {
            Ok(t) => Ok(done("更新", &(&t).into(), Some(&body), &roles)),
            Err(e) if !input.add_columns.is_empty() => {
                Ok(partial(&(&table).into(), "列を足しました", &e))
            }
            Err(e) => Ok(denied(&e)),
        }
    }
}

impl DataTableUpdateTool {
    /// いまの状態の進め方（列だけ足したときの観測に書く・読めなければ書かない）。
    async fn current_fsm(
        &self,
        ctx: &AuthContext,
        table: &DataTable,
        trace_id: Option<&str>,
    ) -> Option<FsmBody> {
        self.deps
            .fsm
            .table_fsm(ctx, table.id, trace_id)
            .await
            .ok()
            .and_then(|f| f.fsm)
            .map(|p| p.body)
    }
}

#[cfg(test)]
#[path = "data_table_tool/tests.rs"]
mod tests;
