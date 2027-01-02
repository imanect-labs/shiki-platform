//! CSV エージェントツール（csv.query / csv.patch / csv.write・Task 11P.9）。
//!
//! すべて `TabularService`（11P.7 の単一チョークポイント・隔離 DuckDB）を通し、実行主体の
//! ファイル ReBAC で判定する（**操作別 relation**: query=viewer / patch=editor / write=作成権限・
//! 昇格しない）。権限不足・存在しないはモデルが読む error 観測へ畳む（confused-deputy 回避）。

use std::sync::Arc;

use agent_core::{Tool, ToolError, ToolName, ToolOutcome};
use authz::AuthContext;
use serde::Deserialize;
use tabular::{PatchOp, TabularService};
use uuid::Uuid;

/// tabular エラーを**モデルが読む error 観測**へ（fail-closed・存在秘匿）。
fn denied(err: &tabular::TabularError) -> ToolOutcome {
    use tabular::TabularError as TE;
    // クエリ実行エラー（未知の列・型不一致等）は DuckDB の理由をそのまま返し、モデルが
    // SQL を自己修正できるようにする（viewer 権限は既に確認済み＝存在秘匿の懸念なし）。
    if let TE::QueryFailed(m) = err {
        return ToolOutcome::error(format!("SQL の実行に失敗しました: {m}"));
    }
    // 文字コードを決められない・文章でない CSV は、UTF-8 か Shift_JIS で保存し直すよう伝える。編集が元の文字コードで
    // 書けない文字を含むときも、理由（どの文字か）を返してモデルに直させる（GAP-45）。Excel を編集・保存しようとした
    // ときは、CSV だけを扱うことを伝える（D-17）。テーブル指定の誤り（名前の形・重複・上限）も理由を返して自己修正させる
    // （入力の検証のみ・ストレージに触れる前に弾くので存在秘匿の懸念なし）。
    match err {
        TE::NotText(m) | TE::Unsupported(m) => return ToolOutcome::error(m.clone()),
        TE::InvalidPatch(m) => return ToolOutcome::error(format!("CSV を編集できません: {m}")),
        TE::InvalidTables(m) => return ToolOutcome::error(format!("tables の指定が不正です: {m}")),
        _ => {}
    }
    // SQL の検証で弾いた理由（解析失敗・複数文・危険関数）は入力だけから決まるので返してよい。
    // 一律「SELECT のみ」に畳むと、全角空白入りの列名を引用符なしで書いただけの SELECT でも
    // モデルが原因を掴めず同じ誤りを繰り返す（プレビュー検証 T3 で 4 回）。
    if let TE::SqlRejected(reason) = err {
        let hint = if reason.starts_with("解析に失敗") {
            "空白（全角空白を含む）・括弧・記号を含む列名は \"売上日　　年\" のように二重引用符で囲んでください。"
        } else {
            "読み取り専用の SELECT を 1 文だけ実行できます。"
        };
        return ToolOutcome::error(format!("SQL が拒否されました（{reason}）。{hint}"));
    }
    let msg = match err {
        TE::Forbidden | TE::Authz(_) | TE::Storage(storage::StorageError::Forbidden) => {
            "この CSV を操作する権限がありません。"
        }
        TE::NotFound(_) | TE::Storage(storage::StorageError::NotFound) => {
            "指定された CSV が見つかりません。"
        }
        TE::RevConflict { .. } => "CSV が他の編集で更新されています。最新を読み直してください。",
        // ランナー起動失敗・クォータ・内部エラー。モデルへは秘匿するが、**運用側には残す**
        // （ランナー未ビルド/パス誤りが「CSV 操作に失敗しました。」だけで消え、原因調査に
        // 時間を溶かした実績がある）。
        other => {
            tracing::warn!(error = %other, "csv ツールが失敗（モデルへは汎用メッセージを返す）");
            "CSV 操作に失敗しました。"
        }
    };
    ToolOutcome::error(msg)
}

/// 結果テーブルをモデル向けに整形（列＋先頭 N 行）。Excel はシートの一覧も添える（ほかのシートを名前で読める・GAP-84）。
fn format_table(resp: &tabular::RunnerResponse, max_preview: usize) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    if !resp.sheets.is_empty() {
        let sheets: Vec<String> = resp
            .sheets
            .iter()
            .map(|s| {
                let mut name = format!("\"{}\"", s.name.replace('"', "\"\""));
                if s.data {
                    name.push_str("（data）");
                } else if !s.usable {
                    name.push_str("（名前で読めない）");
                } else if s.hidden {
                    name.push_str("（隠したシート）");
                }
                name
            })
            .collect();
        let _ = writeln!(out, "シート: {}", sheets.join(", "));
    }
    if let Some(row) = resp.header_row {
        let _ = writeln!(
            out,
            "data の列の名前: {row} 行目（上の行は表題として読まない）"
        );
    }
    let _ = writeln!(out, "列: {}", resp.columns.join(", "));
    if let Some(total) = resp.total_rows {
        // LIMIT・WHERE の後の行の数。「総行数」と書くと、モデルが CSV 全体の件数と読み違える。
        let _ = writeln!(
            out,
            "この SQL の結果: {total} 行（CSV 全体の件数は count(*) で数える）"
        );
    }
    let shown = resp.rows.len().min(max_preview);
    for row in resp.rows.iter().take(shown) {
        let cells: Vec<String> = row.iter().map(|c| c.clone().unwrap_or_default()).collect();
        out.push_str(&cells.join(", "));
        out.push('\n');
    }
    if resp.rows.len() > shown || resp.truncated {
        // 何行のうち何行を見せたかを書く。書かないと、モデルが見えた行を全部と思って答える。
        let returned = resp.rows.len();
        let or_more = if resp.truncated { "以上" } else { "" };
        let _ = writeln!(
            out,
            "…（結果は一部のみ表示: {returned} 行{or_more}のうち先頭 {shown} 行。残りは見えていない。\
             件数は count(*) で数え、見たい行は WHERE・GROUP BY で {max_preview} 行以内に絞る）"
        );
    }
    out
}

/// csv.query の説明（モデル向け）。
const QUERY_DESCRIPTION: &str = "CSV ファイルに読み取り専用 SQL（SELECT のみ）を実行して分析する。node_id の CSV のテーブル名は \
         `data`。例: SELECT category, count(*) FROM data GROUP BY category。複数の CSV を JOIN する\
         ときは tables に {name, node_id} を並べると、各 CSV が name のテーブルとして使える（最大 8 個）。\
         例: tables=[{name:\"customers\", node_id:…}] で SELECT c.name, sum(d.amount) FROM data d JOIN \
         customers c ON d.customer_id = c.id GROUP BY c.name。対象すべての CSV の閲覧権限が要る。\
         Excel（.xlsx）も読める。表示している左端のシートが `data` で、ほかのシートは FROM \"集計\" のように\
         シートの名前で読める（結果にシートの一覧が出る）。表の上の表題の行は飛ばし、値の多い最初の行が列の名前。\
         tables（JOIN）は CSV どうしだけで、Excel には使えない。\
         空白（全角空白を含む）・括弧・記号を含む列名は \"売上日　　年\" のように二重引用符で囲む。\
         列の型は値から推定される（先頭が 0 の \"000\" は文字列、\"11\" のようなコードは数値になる）。\
         合計・平均で型エラーなら CAST(\"数量\" AS INTEGER)、LIKE・文字列比較で型エラーなら\
         CAST(\"区分\" AS VARCHAR) のように変換する。\
         数値を一定の幅で区切って数えるときは、整数の割り算 // を使う: SELECT \"数量\" // 10 * 10 AS 区切りの始め, count(*) AS 件数 FROM data GROUP BY 1 ORDER BY 1。/ の答えは小数で、CAST(… AS INTEGER) は四捨五入なので、隣の区切りに入る。\
         // は小数の列では区切らず、負の値は隣の区切りに入れる。小数や負の値がある列は floor(\"数量\" / 10) * 10 と書く。\
         結果に出ない 0 件の区切りも 0 と書く。合計も SQL で数える。\
         一度に見える行は 50 行まで（超えた分は見えない）。\
         地図に出す座標は 10 進の緯度・経度（例 35.681236）だけ。空・0・数でない値・範囲の外（緯度は -90〜90、\
         経度は -180〜180）など緯度・経度として読めない値は、推測や計算で直さず除く。\
         読める値も書き方（+35.6 など）で地図に出ないことがあるので、件数も地図に書く値も、同じ TRY_CAST(CAST(… AS VARCHAR) AS DOUBLE) の結果を使う（文字にしてから数にする。直に数にすると true が 1 度になる）。\
         全部の件数と出せる件数は、行を目で数えず SQL で数えてから回答に書く（出せない件数は 2 つの差）: \
         SELECT count(*) AS 全件, count(*) FILTER (WHERE lat BETWEEN -90 AND 90 AND lng BETWEEN -180 AND 180 AND lat <> 0 AND lng <> 0) AS 出せる件数 \
         FROM (SELECT TRY_CAST(CAST(\"緯度\" AS VARCHAR) AS DOUBLE) AS lat, TRY_CAST(CAST(\"経度\" AS VARCHAR) AS DOUBLE) AS lng FROM data)。\
         地点は、同じ SELECT に名前の列を足し、同じ条件で絞って lat・lng を読む。\
         同じ場所の行をまとめて数える（「多い場所の上位」など）ときは、場所の番号か名前の列だけで GROUP BY し、緯度・経度は AVG で出す: \
         SELECT \"場所名\", ROUND(AVG(lat), 6) AS lat, ROUND(AVG(lng), 6) AS lng, count(*) AS 件数 \
         FROM (SELECT \"場所名\", TRY_CAST(CAST(\"緯度\" AS VARCHAR) AS DOUBLE) AS lat, TRY_CAST(CAST(\"経度\" AS VARCHAR) AS DOUBLE) AS lng FROM data) \
         WHERE lat BETWEEN -90 AND 90 AND lng BETWEEN -180 AND 180 AND lat <> 0 AND lng <> 0 GROUP BY \"場所名\" ORDER BY 件数 DESC LIMIT 20。\
         緯度・経度を GROUP BY に入れない（わずかな違いで 1 件ずつに割れる）。MAX・MIN で出さない（点がずれる）。\
         番号の列があれば名前より番号でまとめる（同じ名前の別の場所が混ざらない）。地点数は count(DISTINCT \"場所名\") で、件数（行の数）とは別に数える。\
         ある地点から半径 n m 以内の行は、関数 distance_m(緯度1, 経度1, 緯度2, 経度2)（2 点の距離・メートル）で絞る: \
         SELECT count(*) FROM data WHERE distance_m(\"緯度\", \"経度\", 35.681236, 139.767125) <= 500。\
         距離の式を自分で書かない。緯度・経度として読めない行は範囲に入らない。\
         内訳も合計も、同じ WHERE の条件のまま SQL で数える。";

/// csv.query の入力スキーマ。追加テーブルの上限・名前規則は tabular の定義を参照する（単一定義）。
fn query_input_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "node_id": { "type": "string", "format": "uuid", "description": "CSV のノード ID（テーブル名 data）" },
            "sql": { "type": "string", "description": "読み取り専用 SELECT（主 CSV は data、追加 CSV は tables の name）" },
            "tables": {
                "type": "array",
                "description": "JOIN 用に追加する CSV（省略可・最大 8 個）",
                "maxItems": tabular::MAX_EXTRA_TABLES,
                "items": {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "pattern": tabular::TABLE_NAME_PATTERN, "description": "SQL で使うテーブル名（英小文字・数字・_。data 以外）" },
                        "node_id": { "type": "string", "format": "uuid", "description": "追加する CSV のノード ID" }
                    },
                    "required": ["name", "node_id"]
                }
            }
        },
        "required": ["node_id", "sql"]
    })
}

/// csv.query（RO SQL・viewer）。
pub struct CsvQueryTool {
    tabular: Arc<TabularService>,
}
impl CsvQueryTool {
    pub fn new(tabular: Arc<TabularService>) -> Self {
        CsvQueryTool { tabular }
    }
}

#[derive(Debug, Deserialize)]
struct QueryInput {
    node_id: Uuid,
    sql: String,
    /// JOIN 用の追加 CSV（#1037）。省略時は単一 CSV クエリ。
    #[serde(default)]
    tables: Vec<QueryTableInput>,
}

#[derive(Debug, Deserialize)]
struct QueryTableInput {
    name: String,
    node_id: Uuid,
}

/// csv.query の入力を (主 CSV, SQL, 追加テーブル) へ。名前の形・重複・上限は tabular が検証する。
fn parse_query_input(
    input: serde_json::Value,
) -> Result<(Uuid, String, Vec<tabular::TableRef>), ToolError> {
    let input: QueryInput = serde_json::from_value(input)
        .map_err(|e| ToolError::Invalid(format!("入力が不正です: {e}")))?;
    let tables = input
        .tables
        .into_iter()
        .map(|t| tabular::TableRef {
            name: t.name,
            file_id: t.node_id,
        })
        .collect();
    Ok((input.node_id, input.sql, tables))
}

#[async_trait::async_trait]
impl Tool for CsvQueryTool {
    fn name(&self) -> &str {
        ToolName::CsvQuery.as_str()
    }
    fn description(&self) -> &'static str {
        QUERY_DESCRIPTION
    }
    fn input_schema(&self) -> serde_json::Value {
        query_input_schema()
    }
    async fn call(
        &self,
        ctx: &AuthContext,
        input: serde_json::Value,
        trace_id: Option<&str>,
    ) -> Result<ToolOutcome, ToolError> {
        let (node_id, sql, tables) = parse_query_input(input)?;
        match self
            .tabular
            .query_tables(ctx, node_id, &tables, &sql, trace_id)
            .await
        {
            Ok(resp) => Ok(ToolOutcome::ok(format_table(&resp, 50))),
            Err(e) => Ok(denied(&e)),
        }
    }
}

/// csv.patch（パッチ編集→新バージョン・editor）。
pub struct CsvPatchTool {
    tabular: Arc<TabularService>,
}
impl CsvPatchTool {
    pub fn new(tabular: Arc<TabularService>) -> Self {
        CsvPatchTool { tabular }
    }
}

#[derive(Debug, Deserialize)]
struct PatchInput {
    node_id: Uuid,
    base_rev: i64,
    ops: Vec<PatchOp>,
}

#[async_trait::async_trait]
impl Tool for CsvPatchTool {
    fn name(&self) -> &str {
        ToolName::CsvPatch.as_str()
    }
    fn description(&self) -> &'static str {
        "CSV をパッチ編集して新しいバージョンを保存する（編集権限が要る）。ops は cell_update /\
         row_insert / row_delete / column_add / column_delete / column_rename。base_rev には編集前の\
         版（csv.query 等で得た version）を渡す（競合検出）。"
    }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "node_id": { "type": "string", "format": "uuid" },
                "base_rev": { "type": "integer", "description": "編集前の版（競合検出）" },
                "ops": { "type": "array", "description": "パッチ操作列", "items": { "type": "object" } }
            },
            "required": ["node_id", "base_rev", "ops"]
        })
    }
    fn requires_confirmation(&self) -> bool {
        true
    }
    async fn call(
        &self,
        ctx: &AuthContext,
        input: serde_json::Value,
        trace_id: Option<&str>,
    ) -> Result<ToolOutcome, ToolError> {
        let input: PatchInput = serde_json::from_value(input)
            .map_err(|e| ToolError::Invalid(format!("入力が不正です: {e}")))?;
        match self
            .tabular
            .patch(ctx, input.node_id, input.base_rev, &input.ops, trace_id)
            .await
        {
            Ok(a) => {
                let mut outcome = ToolOutcome::ok(format!(
                    "CSV「{}」を更新しました（v{}・{} 行 × {} 列）。",
                    a.name, a.version, a.rows, a.cols
                ));
                // 編集結果をチャットに残す（#381・成果物への導線）。
                outcome.document_refs.push(crate::document_ref::payload(
                    a.node_id,
                    &a.name,
                    Some(a.version),
                ));
                Ok(outcome)
            }
            Err(e) => Ok(denied(&e)),
        }
    }
}

/// csv.write（新規 CSV 保存・作成権限）。
pub struct CsvWriteTool {
    tabular: Arc<TabularService>,
}
impl CsvWriteTool {
    pub fn new(tabular: Arc<TabularService>) -> Self {
        CsvWriteTool { tabular }
    }
}

#[derive(Debug, Deserialize)]
struct WriteInput {
    name: String,
    csv: String,
    #[serde(default)]
    parent_id: Option<Uuid>,
}

#[async_trait::async_trait]
impl Tool for CsvWriteTool {
    fn name(&self) -> &str {
        ToolName::CsvWrite.as_str()
    }
    fn description(&self) -> &'static str {
        "新しい CSV ファイルを保存する（保存先フォルダの作成権限が要る）。csv には CSV 本文（\
         ヘッダ行＋データ行）を渡す。"
    }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "ファイル名（.csv は自動付与）" },
                "csv": { "type": "string", "description": "CSV 本文" },
                "parent_id": { "type": "string", "format": "uuid", "description": "保存先フォルダ（省略で直下）" }
            },
            "required": ["name", "csv"]
        })
    }
    fn requires_confirmation(&self) -> bool {
        true
    }
    async fn call(
        &self,
        ctx: &AuthContext,
        input: serde_json::Value,
        trace_id: Option<&str>,
    ) -> Result<ToolOutcome, ToolError> {
        let input: WriteInput = serde_json::from_value(input)
            .map_err(|e| ToolError::Invalid(format!("入力が不正です: {e}")))?;
        if input.name.trim().is_empty() {
            return Err(ToolError::Invalid("ファイル名を指定してください".into()));
        }
        match self
            .tabular
            .save_new(
                ctx,
                input.parent_id,
                input.name.trim(),
                input.csv.as_bytes(),
                // AI の保存は同じ名前があると失敗にする（黙って別の名前で作らない）。
                storage::OnNameTaken::Fail,
                trace_id,
            )
            .await
        {
            Ok(s) => {
                let mut outcome = ToolOutcome::ok(format!(
                    "CSV「{}」を保存しました（node_id: {}）。",
                    s.name, s.node_id
                ));
                // 新規作成なのでカードは「作成しました」と名乗る（created=true）。
                outcome
                    .document_refs
                    .push(crate::document_ref::created_payload(
                        s.node_id,
                        &s.name,
                        Some(s.version),
                    ));
                Ok(outcome)
            }
            Err(e) => Ok(denied(&e)),
        }
    }
}

/// AI 生成 CSV を**下書き**として用意するツール（csv_draft カード化・Task 11.11）。
///
/// 「表を作って」等の依頼に対し、CSV 本文を**下書き**として返す（この時点では StorageService
/// へは作らない）。フロントは下書き CSV 画面（グリッド）を開き、ユーザーがそこで内容を詰めて
/// から「ドライブに保存」を押して初めて CSV を実体化する（save_note と同型の下書き確定型・
/// issue #282 の状態機械を CSV へ展開）。
///
/// 下書きは**会話内で name をキーに識別**する: 同じ name で呼び直すと同じ下書きが更新され、
/// 別 name なら別の下書きになる。ストレージ書込を伴わないため確認ゲートは不要（確定は UI の
/// 保存ボタンが担う・保存時のパース/クォータは TabularService が最終防壁）。
pub struct SaveCsvTool;

impl SaveCsvTool {
    pub fn new() -> Self {
        SaveCsvTool
    }
}

impl Default for SaveCsvTool {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Deserialize)]
struct SaveCsvInput {
    /// CSV 名（`.csv` は自動付与）。下書きの識別キーも兼ねる。
    name: String,
    /// CSV 本文（ヘッダ行＋データ行）。
    csv: String,
    /// 保存先フォルダ（保存ダイアログの初期値にするだけ・確定は人・#942）。
    /// `"root"` はルートへ戻す指定、省略は前回の指定を保つ。
    #[serde(default, deserialize_with = "crate::drive_tool::de_draft_parent")]
    parent_id: Option<String>,
}

#[async_trait::async_trait]
impl Tool for SaveCsvTool {
    fn name(&self) -> &str {
        ToolName::SaveCsv.as_str()
    }
    fn description(&self) -> &'static str {
        "会話で生成した表データを新しい CSV の下書きとして用意する。ユーザーが「〜の表を作って」\
         「一覧表にして」等と依頼したときに使う。呼ぶと下書き CSV 画面（グリッド）が開き、ユーザー\
         はそこで内容を確認・編集してから自分で「ドライブに保存」して確定する（このツールは保存\
         しない）。内容を直す場合は**同じ name で呼び直す**と同じ下書きが更新される。別の表を\
         同時に作る場合は別の name で呼ぶ。既存 CSV の編集は csv.patch を使うこと。\
         保存先を指定されたら drive.find でフォルダ id を調べて parent_id に渡す（保存画面の保存先の初期値になる）。"
    }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "CSV 名（.csv は自動付与）。同じ name で呼び直すと同じ下書きを更新する" },
                "csv": { "type": "string", "description": "CSV 本文（1 行目がヘッダ・RFC4180 のクォート）" },
                "parent_id": { "type": "string", "description": "保存先フォルダの id（保存画面の初期値になる）。ルートに戻すときは \"root\"。省略すると前回の指定のまま" }
            },
            "required": ["name", "csv"]
        })
    }
    /// 下書きは StorageService へ書かない（確定は UI の保存ボタン）。承認ゲートは不要。
    fn requires_confirmation(&self) -> bool {
        false
    }

    async fn call(
        &self,
        _ctx: &AuthContext,
        input: serde_json::Value,
        _trace_id: Option<&str>,
    ) -> Result<ToolOutcome, ToolError> {
        let input: SaveCsvInput = serde_json::from_value(input)
            .map_err(|e| ToolError::Invalid(format!("入力が不正です: {e}")))?;
        let name = input.name.trim();
        if name.is_empty() {
            return Err(ToolError::Invalid("CSV 名を指定してください".into()));
        }
        if input.csv.trim().is_empty() {
            return Err(ToolError::Invalid(
                "csv が空です（ヘッダ行＋データ行を指定してください）".into(),
            ));
        }
        // 表示名は .csv を落として持つ（下書きカード/画面のタイトル用）。保存時に付与する。
        let display_name = name.strip_suffix(".csv").unwrap_or(name);
        let rows = input.csv.lines().filter(|l| !l.trim().is_empty()).count();
        let mut outcome = ToolOutcome::ok(format!(
            "下書き CSV「{display_name}」を用意しました（{rows} 行・ヘッダ含む）。画面で内容を\
             確認・編集し、「ドライブに保存」で確定してください。"
        ));
        outcome.csv_drafts.push(agent_core::CsvDraft {
            name: display_name.to_string(),
            csv: input.csv,
            parent_id: input.parent_id,
        });
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    //! error 写像（`denied`）と結果整形（`format_table`）の純関数を検証する。
    use super::{denied, format_table, parse_query_input, query_input_schema, QUERY_DESCRIPTION};
    use tabular::{RunnerResponse, TabularError as TE};

    #[test]
    fn denied_query_failed_returns_duckdb_reason() {
        let o = denied(&TE::QueryFailed("no column x".into()));
        assert!(o.is_error);
        assert!(
            o.content.contains("SQL の実行に失敗"),
            "理由を素通しする: {}",
            o.content
        );
        assert!(o.content.contains("no column x"));
    }

    #[test]
    fn parse_query_input_maps_tables_and_defaults_to_none() {
        let main = uuid::Uuid::new_v4();
        let other = uuid::Uuid::new_v4();
        let (id, sql, tables) = parse_query_input(serde_json::json!({
            "node_id": main, "sql": "SELECT 1",
            "tables": [{ "name": "customers", "node_id": other }]
        }))
        .unwrap();
        assert_eq!((id, sql.as_str()), (main, "SELECT 1"));
        assert_eq!(
            tables,
            vec![tabular::TableRef {
                name: "customers".into(),
                file_id: other
            }]
        );
        // tables 省略は従来どおり単一 CSV。
        let (_, _, none) =
            parse_query_input(serde_json::json!({ "node_id": main, "sql": "SELECT 1" })).unwrap();
        assert!(none.is_empty());
        // 追加テーブルの node_id が UUID でなければ入力不正（モデルの自己修正へ）。
        assert!(parse_query_input(serde_json::json!({
            "node_id": main, "sql": "SELECT 1",
            "tables": [{ "name": "c", "node_id": "x" }]
        }))
        .is_err());
    }

    /// スキーマの上限・名前規則は tabular の単一定義と一致し、説明も tables に触れている。
    /// 説明に載せた SQL の例は、そのまま流せる形にしておく（読み取り専用の検査を通る）。
    #[test]
    fn coordinate_example_in_the_description_is_a_valid_read_only_query() {
        let start = QUERY_DESCRIPTION
            .find("SELECT count(*) AS 全件")
            .expect("例がある");
        let example = QUERY_DESCRIPTION[start..].split('。').next().unwrap();
        assert!(example.ends_with("FROM data)"), "{example}");
        tabular::validate_read_only(example).expect("検査を通る");

        // 場所ごとにまとめる例は、場所の列だけで GROUP BY する。
        let start = QUERY_DESCRIPTION
            .find("SELECT \"場所名\", ROUND(")
            .expect("まとめ方の例がある");
        let example = QUERY_DESCRIPTION[start..].split('。').next().unwrap();
        assert!(
            example.ends_with("GROUP BY \"場所名\" ORDER BY 件数 DESC LIMIT 20"),
            "{example}"
        );
        tabular::validate_read_only(example).expect("検査を通る");
    }

    #[test]
    fn query_schema_uses_tabular_limits() {
        let schema = query_input_schema();
        let tables = &schema["properties"]["tables"];
        assert_eq!(tables["maxItems"], tabular::MAX_EXTRA_TABLES);
        assert_eq!(
            tables["items"]["properties"]["name"]["pattern"],
            tabular::TABLE_NAME_PATTERN
        );
        assert_eq!(schema["required"], serde_json::json!(["node_id", "sql"]));
        assert!(QUERY_DESCRIPTION.contains("tables"));
    }

    /// 説明に書いた範囲の例も、api の検証を通る SELECT である（実際の計算は隔離ランナーのテストで確かめる）。
    #[test]
    fn description_area_example_is_a_valid_select() {
        let start = QUERY_DESCRIPTION
            .find("SELECT count(*) FROM data WHERE distance_m(")
            .unwrap();
        let example = QUERY_DESCRIPTION[start..].split('。').next().unwrap();
        assert!(example.ends_with("<= 500"), "{example}");
        tabular::validate_read_only(example).unwrap();
    }

    /// 説明に書いた、一定の幅で区切る例も、api の検証を通る SELECT である（// を構文として読める）。
    #[test]
    fn description_binning_example_is_a_valid_select() {
        let start = QUERY_DESCRIPTION
            .find("SELECT \"数量\" // 10 * 10")
            .unwrap();
        let example = QUERY_DESCRIPTION[start..].split('。').next().unwrap();
        assert!(example.ends_with("GROUP BY 1 ORDER BY 1"), "{example}");
        tabular::validate_read_only(example).unwrap();
    }

    #[test]
    fn denied_invalid_tables_returns_reason() {
        let o = denied(&TE::InvalidTables("テーブル名 `data` は予約".into()));
        assert!(o.is_error);
        assert!(o.content.contains("tables の指定が不正"), "{}", o.content);
        assert!(o.content.contains("予約"));
    }

    #[test]
    fn denied_maps_each_variant_to_fixed_message() {
        assert!(denied(&TE::Forbidden).content.contains("権限がありません"));
        assert!(
            denied(&TE::Authz(authz::AuthzError::InvalidModel("m".into())))
                .content
                .contains("権限がありません")
        );
        assert!(denied(&TE::Storage(storage::StorageError::Forbidden))
            .content
            .contains("権限がありません"));
        assert!(denied(&TE::NotFound("f".into()))
            .content
            .contains("見つかりません"));
        assert!(denied(&TE::Storage(storage::StorageError::NotFound))
            .content
            .contains("見つかりません"));
        assert!(denied(&TE::SqlRejected("ddl".into()))
            .content
            .contains("SQL が拒否されました"));
        // 解析失敗は理由と、列名を引用符で囲む直し方を返す（SELECT なのに「SELECT のみ」と言わない）。
        let parse = denied(&TE::SqlRejected(
            "解析に失敗: Expected end of statement".into(),
        ))
        .content;
        assert!(parse.contains("Expected end of statement"), "{parse}");
        assert!(parse.contains("二重引用符"), "{parse}");
        assert!(!parse.contains("SELECT を 1 文だけ"), "{parse}");
        // 入口の上限を超えた SQL は、上限の値と直し方を返す。
        let long = format!("SELECT '{}'", "x".repeat(tabular::sql_guard::MAX_SQL_BYTES));
        let long = denied(&tabular::validate_read_only(&long).unwrap_err()).content;
        assert!(
            long.contains("64KB まで") && long.contains("問い合わせを分けてください"),
            "{long}"
        );
        let multi = denied(&TE::SqlRejected("複数文は実行できません".into())).content;
        assert!(
            multi.contains("複数文") && multi.contains("SELECT を 1 文だけ"),
            "{multi}"
        );
        assert!(denied(&TE::RevConflict {
            base: 1,
            current: 2
        })
        .content
        .contains("他の編集で更新されています"));
        // 読めない CSV と、元の文字コードで書けない編集は、理由を返してモデルに直させる（GAP-45）。
        assert_eq!(
            denied(&TE::NotText(
                "UTF-8 か Shift_JIS で保存した CSV を選んでください。".into()
            ))
            .content,
            "UTF-8 か Shift_JIS で保存した CSV を選んでください。"
        );
        assert!(denied(&TE::InvalidPatch("「😀」は書けません".into()))
            .content
            .contains("「😀」は書けません"));
        // Excel を編集・保存しようとしたときは、CSV だけを扱うことを伝える（D-17）。
        assert_eq!(
            denied(&TE::Unsupported(tabular::input::NOT_EDITABLE.into())).content,
            tabular::input::NOT_EDITABLE
        );
        // フォールバック（_）: クォータ超過等は汎用メッセージへ。
        assert_eq!(
            denied(&TE::QuotaExceeded("mem".into())).content,
            "CSV 操作に失敗しました。"
        );
        assert!(denied(&TE::Runner("proc".into())).is_error);
    }

    fn resp(rows: Vec<Vec<Option<String>>>, total: Option<u64>, truncated: bool) -> RunnerResponse {
        RunnerResponse {
            ok: true,
            columns: vec!["a".into(), "b".into()],
            rows,
            total_rows: total,
            truncated,
            ..RunnerResponse::default()
        }
    }

    #[test]
    fn format_table_header_total_and_null_cells() {
        let r = resp(vec![vec![Some("1".into()), None]], Some(42), false);
        let out = format_table(&r, 50);
        assert!(out.contains("列: a, b"));
        assert!(out.contains("この SQL の結果: 42 行"));
        assert!(out.contains("1, "), "NULL セルは空文字へ: {out}");
        assert!(!out.contains("一部のみ表示"));
    }

    #[test]
    fn format_table_marks_preview_when_over_limit_or_truncated() {
        let many = resp(
            (0..5).map(|i| vec![Some(i.to_string()), None]).collect(),
            None,
            false,
        );
        let out = format_table(&many, 2);
        assert!(
            out.contains("一部のみ表示"),
            "max_preview 超過で注記: {out}"
        );
        assert!(out.contains("5 行のうち先頭 2 行"), "見せた行の数: {out}");
        assert!(
            !out.contains("この SQL の結果"),
            "total_rows None なら行数表示なし"
        );

        let trunc = resp(vec![vec![Some("x".into()), Some("y".into())]], None, true);
        let out = format_table(&trunc, 50);
        assert!(
            out.contains("一部のみ表示") && out.contains("1 行以上のうち先頭 1 行"),
            "打ち切りは「以上」と書く: {out}"
        );
    }

    /// Excel の表の上の表題の行を飛ばしたときは、見出しにした行を添える（GAP-83）。
    #[test]
    fn format_table_reports_the_header_row_after_title_rows() {
        let mut r = resp(vec![vec![Some("1".into()), None]], Some(1), false);
        assert!(!format_table(&r, 50).contains("行目"));
        r.header_row = Some(3);
        let out = format_table(&r, 50);
        assert!(
            out.starts_with("data の列の名前: 3 行目（上の行は表題として読まない）\n列: a, b\n"),
            "{out}"
        );
    }

    /// Excel は、シートの一覧（data・名前で読めないシート・隠したシート）と、表題を飛ばした見出しの行を添える（GAP-84・
    /// GAP-83）。CSV は添えない。
    #[test]
    fn format_table_lists_excel_sheets_and_the_header_row() {
        let sheet = |name: &str, hidden: bool, data: bool, usable: bool| tabular::SheetInfo {
            name: name.into(),
            hidden,
            data,
            usable,
        };
        let mut r = resp(vec![vec![Some("1".into()), None]], Some(1), false);
        assert!(!format_table(&r, 50).contains("シート"));
        r.sheets = vec![
            sheet("明細", false, true, true),
            sheet("集計 \"年\"", false, false, true),
            sheet("Data", false, false, false),
            sheet("マスタ", true, false, true),
        ];
        r.header_row = Some(3);
        let out = format_table(&r, 50);
        assert!(
            out.starts_with(
                "シート: \"明細\"（data）, \"集計 \"\"年\"\"\", \"Data\"（名前で読めない）, \"マスタ\"（隠したシート）\n"
            ),
            "{out}"
        );
        assert!(out.contains("data の列の名前: 3 行目"), "{out}");
    }

    /// save_csv: 下書きが csv_drafts に載り（保存はしない）、.csv は表示名から落ちる。
    #[tokio::test]
    async fn save_csv_returns_draft_without_saving() {
        use agent_core::Tool as _;
        let ctx = authz::AuthContext::new(
            authz::Principal {
                kind: authz::PrincipalKind::User,
                id: "alice".into(),
                email: None,
                groups: vec![],
                roles: vec![],
                tenant_id: None,
            },
            "acme".into(),
            authz::TenantId::parse("default").unwrap(),
        );
        let tool = super::SaveCsvTool::new();
        assert!(!tool.requires_confirmation(), "下書きは確認ゲート不要");
        let out = tool
            .call(
                &ctx,
                serde_json::json!({ "name": "売上一覧.csv", "csv": "a,b\n1,2\n" }),
                None,
            )
            .await
            .unwrap();
        assert_eq!(out.csv_drafts.len(), 1);
        assert_eq!(out.csv_drafts[0].name, "売上一覧", ".csv は落とす");
        assert_eq!(out.csv_drafts[0].csv, "a,b\n1,2\n");
        assert!(out.content.contains("下書き CSV"));

        // 空 csv / 空 name は Invalid で差し戻す（モデルの自己修正へ）。
        assert!(tool
            .call(&ctx, serde_json::json!({ "name": "x", "csv": "  " }), None)
            .await
            .is_err());
        assert!(tool
            .call(&ctx, serde_json::json!({ "name": " ", "csv": "a,b" }), None)
            .await
            .is_err());
    }
}
