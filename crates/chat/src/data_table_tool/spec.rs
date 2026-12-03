//! `data_table_create` / `data_table_update` の入力と、それを data の型（列の定義・状態の進め方）へ組む純粋な部分。
//!
//! - 列は**表示名**（`name`）で受け、参照名（`key`）は省略できる（利用者に内部のキーを打たせない）。省略したら
//!   `field_1` のように振る。型は利用者の言葉に近い閉じた語彙（[`ColumnType`]）で受ける。
//! - 状態の進め方は、状態の一覧・どこからどこへ・誰が進められるか（[`Who`]）で受ける。誰が進められるかは
//!   web の状態の進め方の画面（`web/src/lib/state-flow.ts`）と同じ 4 種で、data の述語（[`PolicyExpr`]）へ組む。
//! - ここでの検証は「作り始める前に断る」ためのもの（作成の後で状態の進め方の保存に失敗すると、途中まで
//!   できたテーブルが残る）。最終的な検証は data が改めて行う（同じ入力を data が断れば、その理由を返す）。

use std::collections::HashSet;

use data::{CmpOp, FieldDef, FieldType, FsmBody, FsmTransition, PolicyExpr, PolicyOperand};
use serde::Deserialize;

/// 1 回で作る・足す列の上限（data のテーブルの上限 200 より小さく、承認カードで読める量）。
pub const MAX_COLUMNS: usize = 50;
/// 状態の数の上限。
pub const MAX_STATES: usize = 20;
/// 進め方（遷移）の数の上限。
pub const MAX_TRANSITIONS: usize = 60;
/// 選択肢の数の上限（data の上限と同じ）。
const MAX_OPTIONS: usize = 100;
/// 表示名・状態の名前の上限（文字）。
const MAX_LABEL_CHARS: usize = 100;
/// 索引を付ける列の数の上限（data の既定の上限 20 より少し少なく・後から列を足す余地を残す）。
pub const MAX_INDEXED: usize = 16;

/// 列の型（利用者の言葉に近い閉じた語彙）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnType {
    /// 文字。
    Text,
    /// 数値。
    Number,
    /// 日付（YYYY-MM-DD）。
    Date,
    /// 日時。
    Datetime,
    /// 単一選択（options 必須）。
    Select,
    /// 複数選択（options 必須）。
    MultiSelect,
    /// ユーザー（社内の人）。
    #[serde(alias = "user_ref")]
    User,
    /// 部署。
    #[serde(alias = "role_ref")]
    Role,
    /// 作成者（レコードを追加した人で自動的に埋まる・書き込めない）。
    CreatedBy,
}

impl ColumnType {
    /// data の列の型。
    #[must_use]
    pub const fn field_type(self) -> FieldType {
        match self {
            ColumnType::Text => FieldType::Text,
            ColumnType::Number => FieldType::Number,
            ColumnType::Date => FieldType::Date,
            ColumnType::Datetime => FieldType::DateTime,
            ColumnType::Select => FieldType::Select,
            ColumnType::MultiSelect => FieldType::MultiSelect,
            ColumnType::User => FieldType::UserRef,
            ColumnType::Role => FieldType::RoleRef,
            ColumnType::CreatedBy => FieldType::CreatedBy,
        }
    }

    /// 利用者の言葉（観測・承認カードと同じ呼び名）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            ColumnType::Text => "文字",
            ColumnType::Number => "数値",
            ColumnType::Date => "日付",
            ColumnType::Datetime => "日時",
            ColumnType::Select => "単一選択",
            ColumnType::MultiSelect => "複数選択",
            ColumnType::User => "ユーザー",
            ColumnType::Role => "部署",
            ColumnType::CreatedBy => "作成者",
        }
    }

    /// 選択肢を持つ型か。
    const fn has_options(self) -> bool {
        matches!(self, ColumnType::Select | ColumnType::MultiSelect)
    }

    /// 索引を付けられる型か（複数選択は要素ごとの部分一致の検索に載せ、作成者は擬似列で絞れる）。
    const fn indexable(self) -> bool {
        !matches!(self, ColumnType::MultiSelect | ColumnType::CreatedBy)
    }
}

/// 列の指定（1 件）。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ColumnSpec {
    /// 表示名（画面に出る名前・日本語可）。
    pub name: String,
    /// 参照名（英小文字・数字・`_`・先頭は英小文字）。省略したら道具が振る。
    #[serde(default)]
    pub key: Option<String>,
    #[serde(rename = "type")]
    pub column_type: ColumnType,
    /// 必須。
    #[serde(default)]
    pub required: bool,
    /// 選択肢（単一選択・複数選択で必須）。
    #[serde(default)]
    pub options: Vec<String>,
    /// 重複を許さない。
    #[serde(default)]
    pub unique: bool,
    /// 説明（列の見出しのツールチップ）。
    #[serde(default)]
    pub description: Option<String>,
}

/// 誰が進められるか（1 件）。web の状態の進め方の画面と同じ 4 種。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Who {
    /// 部署（名前か id）に属する人（配下の部署も含む）。
    Role(String),
    /// レコードのユーザーの列・部署の列に入っている人（列の表示名か参照名）。
    Field(String),
    /// レコードを作った人。
    Creator,
    /// テーブルを編集できる人みんな。
    Editors,
}

/// 進め方（遷移）の 1 件。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransitionSpec {
    pub from: String,
    pub to: String,
    /// 進められる人（1 件以上・どれかに当てはまれば進められる）。
    pub who: Vec<Who>,
}

/// 状態の進め方の指定。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusSpec {
    /// 状態の列（単一選択の列の表示名か参照名）。
    pub field: String,
    /// 状態の一覧（先頭が最初の状態）。省略したら状態の列の選択肢の順。
    #[serde(default)]
    pub states: Vec<String>,
    pub transitions: Vec<TransitionSpec>,
}

/// 部署の解決（名前か id → 部署の id）。呼ぶ側が本人のテナントのディレクトリで引く。
pub type ResolvedRoles = std::collections::HashMap<String, String>;

/// 1 行・上限で切ったか確かめた文字（表示名・状態の名前）。
fn label(s: &str, what: &str) -> Result<String, String> {
    let t = s.trim();
    if t.is_empty() {
        return Err(format!("{what}が空です。"));
    }
    if t.chars().count() > MAX_LABEL_CHARS {
        return Err(format!(
            "{what}「{}…」が長すぎます（{MAX_LABEL_CHARS} 字まで）。",
            t.chars().take(20).collect::<String>()
        ));
    }
    if t.chars().any(char::is_control) {
        return Err(format!("{what}「{t}」に改行や制御文字は使えません。"));
    }
    Ok(t.to_string())
}

/// 参照名の形（data の `is_valid_field_key` と同じ: 先頭は英小文字、続きは英小文字・数字・`_`、64 バイトまで）。
#[must_use]
pub fn is_valid_key(key: &str) -> bool {
    let b = key.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// 列の指定を data の列の定義へ組む（`existing` は既にある列・参照名と表示名の重なりを断る）。
///
/// 参照名の省略は `field_<n>` で埋める（既存・今回の列と重ならない最小の番号）。索引は、索引を付けられる型の列に、
/// `existing_indexed` と合わせて [`MAX_INDEXED`] まで付ける（ワークフローの絞り込みは索引のある列しか使えない）。
pub fn build_columns(specs: &[ColumnSpec], existing: &[FieldDef]) -> Result<Vec<FieldDef>, String> {
    if specs.is_empty() {
        return Err("列を 1 つ以上指定してください。".into());
    }
    if specs.len() > MAX_COLUMNS {
        return Err(format!("列が多すぎます（1 回に {MAX_COLUMNS} 列まで）。"));
    }
    let mut keys: HashSet<String> = existing.iter().map(|f| f.key.clone()).collect();
    let mut names: HashSet<String> = existing.iter().map(|f| f.label().to_string()).collect();
    let mut indexed = existing.iter().filter(|f| f.indexed).count();
    // 先に明示の参照名を予約する（省略した列の自動の番号と重ならないように）。
    for s in specs {
        if let Some(k) = s.key.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
            if !is_valid_key(k) {
                return Err(format!(
                    "列「{}」の参照名「{k}」は使えません。英小文字で始め、英小文字・数字・_ だけにしてください（省略すると自動で付けます）。",
                    s.name.trim()
                ));
            }
            if !keys.insert(k.to_string()) {
                return Err(format!(
                    "参照名「{k}」が重なっています。列ごとに別の参照名にしてください。"
                ));
            }
        }
    }
    let mut out = Vec::with_capacity(specs.len());
    let mut next = 1usize;
    for s in specs {
        let name = label(&s.name, "列の名前")?;
        // 表示名を別の列の参照名と同じにしない（名前で列を引くときにどちらか決まらなくなる）。
        let own_key = s.key.as_deref().map(str::trim).unwrap_or_default();
        if name != own_key && keys.contains(&name) {
            return Err(format!(
                "列の名前「{name}」は別の列の参照名と同じです。名前か参照名を変えてください。"
            ));
        }
        if !names.insert(name.clone()) {
            return Err(format!(
                "列の名前「{name}」が重なっています。列ごとに別の名前にしてください。"
            ));
        }
        let key = match s.key.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
            Some(k) => k.to_string(),
            None => loop {
                let k = format!("field_{next}");
                next += 1;
                // 自動の参照名は、どの列の表示名とも重ねない。
                if !names.contains(&k) && keys.insert(k.clone()) {
                    break k;
                }
            },
        };
        let mut f = FieldDef::new(key, s.column_type.field_type());
        f.display_name.clone_from(&name);
        f.required = s.required;
        f.unique = s.unique;
        f.description = s
            .description
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(str::to_string);
        if s.column_type.has_options() {
            f.options = options(&name, &s.options)?;
        } else if !s.options.is_empty() {
            return Err(format!(
                "列「{name}」は{}の列なので選択肢は持てません。選択肢を使うなら type を select にしてください。",
                s.column_type.label()
            ));
        }
        if s.column_type == ColumnType::CreatedBy && (s.required || s.unique) {
            return Err(format!(
                "列「{name}」は作成者の列なので、必須・重複なしは付けられません（自動で埋まります）。"
            ));
        }
        if s.column_type.indexable() && indexed < MAX_INDEXED {
            f.indexed = true;
            indexed += 1;
        }
        f.searchable = matches!(s.column_type, ColumnType::Text | ColumnType::MultiSelect);
        out.push(f);
    }
    Ok(out)
}

fn options(column: &str, opts: &[String]) -> Result<Vec<String>, String> {
    if opts.is_empty() {
        return Err(format!(
            "列「{column}」は選択の列なので、選択肢（options）を 1 つ以上指定してください。"
        ));
    }
    if opts.len() > MAX_OPTIONS {
        return Err(format!(
            "列「{column}」の選択肢が多すぎます（{MAX_OPTIONS} 個まで）。"
        ));
    }
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(opts.len());
    for o in opts {
        let o = label(o, &format!("列「{column}」の選択肢"))?;
        if !seen.insert(o.clone()) {
            return Err(format!("列「{column}」の選択肢「{o}」が重なっています。"));
        }
        out.push(o);
    }
    Ok(out)
}

/// 列を表示名か参照名で引く。表示名と参照名で別の列に当たる・同じ表示名の列が複数ある（どれか決まらない）ときは
/// 断る（ある列の表示名が別の列の参照名と同じだと、参照名を優先すると意図と違う列の人に権限を付けうる）。
pub fn find_field<'a>(fields: &'a [FieldDef], name: &str) -> Result<Option<&'a FieldDef>, String> {
    let n = name.trim();
    let mut hits: Vec<&FieldDef> = Vec::new();
    for f in fields.iter().filter(|f| f.key == n || f.label() == n) {
        if !hits.iter().any(|h| h.key == f.key) {
            hits.push(f);
        }
    }
    match hits.as_slice() {
        [] => Ok(None),
        [one] => Ok(Some(one)),
        many => Err(format!(
            "「{n}」に当たる列が複数あります（{}）。列の参照名で指定してください。",
            many.iter()
                .map(|f| format!("{} / {}", f.label(), f.key))
                .collect::<Vec<_>>()
                .join("、")
        )),
    }
}

/// 状態の進め方の指定から、状態の列の参照名と data の定義を組む（作る前の検証を兼ねる）。
///
/// `fields` はテーブルの列（作るときは今回の列、直すときは既存の列＋今回足す列）。`roles` は [`Who::Role`] の
/// 名前 → 部署の id（呼ぶ側が引いたもの・引けなかった名前は入っていない）。
pub fn build_fsm(
    spec: &StatusSpec,
    fields: &[FieldDef],
    roles: &ResolvedRoles,
) -> Result<(String, FsmBody), String> {
    let field = find_field(fields, &spec.field)?.ok_or_else(|| {
        format!(
            "状態の列「{}」がありません。単一選択の列の名前を指定してください。",
            spec.field.trim()
        )
    })?;
    if field.field_type != FieldType::Select {
        return Err(format!(
            "状態の列「{}」は単一選択の列にしてください。",
            field.label()
        ));
    }
    let states: Vec<String> = if spec.states.is_empty() {
        field.options.clone()
    } else {
        spec.states
            .iter()
            .map(|s| label(s, "状態の名前"))
            .collect::<Result<_, _>>()?
    };
    if states.is_empty() {
        return Err("状態を 1 つ以上決めてください。".into());
    }
    if states.len() > MAX_STATES {
        return Err(format!("状態が多すぎます（{MAX_STATES} 個まで）。"));
    }
    let set: HashSet<&str> = states.iter().map(String::as_str).collect();
    if set.len() != states.len() {
        return Err("同じ名前の状態が 2 つあります。どちらかの名前を変えてください。".into());
    }
    if spec.transitions.is_empty() {
        return Err(
            "進め方（どの状態からどの状態へ・誰が進められるか）を 1 つ以上指定してください。"
                .into(),
        );
    }
    if spec.transitions.len() > MAX_TRANSITIONS {
        return Err(format!("進め方が多すぎます（{MAX_TRANSITIONS} 個まで）。"));
    }
    let mut pairs = HashSet::new();
    let mut transitions = Vec::with_capacity(spec.transitions.len());
    for t in &spec.transitions {
        let (from, to) = (t.from.trim(), t.to.trim());
        for s in [from, to] {
            if !set.contains(s) {
                return Err(format!(
                    "「{s}」は状態にありません。状態は {} から選んでください。",
                    states.join("・")
                ));
            }
        }
        if from == to {
            return Err(format!("「{from}」から同じ状態へは進められません。"));
        }
        if !pairs.insert((from, to)) {
            return Err(format!(
                "「{from}」から「{to}」への進め方が 2 つあります。1 つにまとめ、進められる人を who に並べてください。"
            ));
        }
        transitions.push(FsmTransition {
            from: from.to_string(),
            to: to.to_string(),
            actor: actor(&t.who, fields, roles, from, to)?,
        });
    }
    Ok((
        field.key.clone(),
        FsmBody {
            states,
            transitions,
        },
    ))
}

/// 誰が進められるかを data の述語へ（1 件ならそのまま、複数ならどれか・空は断る）。
fn actor(
    who: &[Who],
    fields: &[FieldDef],
    roles: &ResolvedRoles,
    from: &str,
    to: &str,
) -> Result<PolicyExpr, String> {
    if who.is_empty() {
        return Err(format!(
            "「{from}」から「{to}」へ進められる人（who）を指定してください。"
        ));
    }
    let mut parts = Vec::with_capacity(who.len());
    for w in who {
        parts.push(match w {
            Who::Editors => PolicyExpr::Public,
            Who::Creator => PolicyExpr::IsOwner,
            Who::Role(name) => {
                let id = roles.get(name.trim()).ok_or_else(|| {
                    format!("部署「{}」が見つかりません。", name.trim())
                })?;
                PolicyExpr::HasRole {
                    role: id.clone(),
                    subtree: true,
                }
            }
            Who::Field(name) => {
                let f = find_field(fields, name)?.ok_or_else(|| {
                    format!(
                        "進められる人の列「{}」がありません。ユーザーの列か部署の列の名前を指定してください。",
                        name.trim()
                    )
                })?;
                match f.field_type {
                    FieldType::UserRef | FieldType::CreatedBy => PolicyExpr::FieldCmp {
                        field: f.key.clone(),
                        op: CmpOp::Eq,
                        value: PolicyOperand::UserId,
                    },
                    FieldType::RoleRef => PolicyExpr::FieldCmp {
                        field: f.key.clone(),
                        op: CmpOp::In,
                        value: PolicyOperand::UserRoles { subtree: true },
                    },
                    _ => {
                        return Err(format!(
                            "進められる人の列「{}」は、ユーザーの列か部署の列にしてください。",
                            f.label()
                        ))
                    }
                }
            }
        });
    }
    Ok(if parts.len() == 1 {
        parts.remove(0)
    } else {
        PolicyExpr::Any(parts)
    })
}

/// 指定にある部署の名前（重なりを除いた順）。呼ぶ側がディレクトリで引く材料。
#[must_use]
pub fn role_names(spec: &StatusSpec) -> Vec<String> {
    let mut seen = HashSet::new();
    spec.transitions
        .iter()
        .flat_map(|t| t.who.iter())
        .filter_map(|w| match w {
            Who::Role(r) => Some(r.trim().to_string()),
            _ => None,
        })
        .filter(|r| seen.insert(r.clone()))
        .collect()
}

#[cfg(test)]
#[path = "spec_tests.rs"]
mod tests;
