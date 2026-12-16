//! 一太郎（.jtd）→ Word（.docx）の変換（トラックJTD・JTD.7）。
//!
//! 元のファイルは変えず、同じフォルダに `<元の名前>.docx` を新しく作る。読み出し・変換は
//! `office::convert_jtd_file`（StorageService ＋ `jtd::convert_to_docx` の防御）、保存は
//! `drive.copy` と同じく本人の StorageService で冪等に書く（再実行で二重に作らない）。
use std::sync::Arc;

use agent_core::{ArtifactRef, Tool, ToolError, ToolName, ToolOutcome};
use authz::AuthContext;
use serde::Deserialize;
use serde_json::{json, Value};
use storage::{StorageError, StorageService};
use uuid::Uuid;

pub struct DriveConvertTool {
    storage: Arc<StorageService>,
    run_id: Uuid,
}

impl DriveConvertTool {
    pub fn new(storage: Arc<StorageService>, run_id: Uuid) -> Self {
        Self { storage, run_id }
    }
}

#[derive(Deserialize)]
struct ConvertInput {
    node_id: Uuid,
}

fn converted_outcome(source_id: Uuid, node_id: Uuid, name: &str, replayed: bool) -> ToolOutcome {
    let status = if replayed {
        "以前に完了した変換結果を復元しました。"
    } else {
        "一太郎の文書を Word に変換して保存しました。元ファイルは変更していません。罫線の種類（太線・点線）・文字の大きさの違い・図形と画像はまだ写らないので、必要なら Word で整えてください。"
    };
    let mut outcome = ToolOutcome::ok(format!(
        "{status}\n元ファイルid: {source_id}\n変換後: {name} (id: {node_id})"
    ));
    outcome.artifacts.push(ArtifactRef {
        node_id: node_id.to_string(),
        name: name.into(),
    });
    outcome
}

fn storage_error(error: StorageError) -> ToolOutcome {
    ToolOutcome::error(match error {
        StorageError::Forbidden | StorageError::NotFound => {
            "元ファイルまたは保存先のフォルダーにアクセスできません。".into()
        }
        StorageError::Conflict => {
            "保存先に同じ名前の Word ファイルが多すぎるため保存できません。".into()
        }
        StorageError::Invalid(reason) => format!("変換できません: {reason}"),
        _ => "Word への変換に失敗しました。".into(),
    })
}

fn office_error(error: office::OfficeError) -> ToolOutcome {
    match error {
        office::OfficeError::Invalid(reason) => ToolOutcome::error(reason),
        office::OfficeError::Storage(error) => storage_error(error),
        office::OfficeError::NotFound | office::OfficeError::Forbidden => {
            storage_error(StorageError::NotFound)
        }
        _ => ToolOutcome::error("Word への変換に失敗しました。".to_string()),
    }
}

#[async_trait::async_trait]
impl Tool for DriveConvertTool {
    fn name(&self) -> &str {
        ToolName::DriveConvertToWord.as_str()
    }
    fn description(&self) -> &'static str {
        "ドライブの一太郎（.jtd）の文書を Word（.docx）に変換し、同じフォルダに「元の名前.docx」として新しく保存する（同名があれば (2) を付ける）。元ファイルは変更しない。罫線の表・行揃え・用紙の大きさと向き・行送りを写す。罫線の種類（太線・点線）、文字ごとの大きさ、図形・画像はまだ写らない。元の閲覧権限と保存先フォルダの作成権限が必要。"
    }
    fn input_schema(&self) -> Value {
        json!({"type":"object","properties":{
            "node_id":{"type":"string","format":"uuid","description":"一太郎（.jtd）のファイルID。drive.findで探す"}
        },"required":["node_id"]})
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
        let input: ConvertInput = serde_json::from_value(input)
            .map_err(|_| ToolError::Invalid("node_idを指定してください".into()))?;
        let operation = json!({"run_id":self.run_id,"actor":ctx.subject().to_string(),"org":ctx.org(),"source":input.node_id,"to":"docx"});
        let digest = storage::content_address::sha256_hex(operation.to_string().as_bytes());
        let key = format!("chat-convert:{digest}");
        match self
            .storage
            .replay_internal_file_write(ctx, &key, &digest, trace_id)
            .await
        {
            Ok(Some(node)) => {
                return Ok(converted_outcome(input.node_id, node.id, &node.name, true))
            }
            Ok(None) => {}
            Err(error) => return Ok(storage_error(error)),
        }

        let converted =
            match office::convert_jtd_file(&self.storage, ctx, input.node_id, trace_id).await {
                Ok(converted) => converted,
                Err(error) => return Ok(office_error(error)),
            };
        let written = match self
            .storage
            .write_file_internal_idempotent(
                ctx,
                converted.source.parent_id,
                &converted.name,
                &converted.bytes,
                converted.content_type(),
                storage::OnNameTaken::AddNumber,
                &key,
                &digest,
                trace_id,
            )
            .await
        {
            Ok(node) => node,
            Err(error) => return Ok(storage_error(error)),
        };
        let node_id = written
            .get("id")
            .and_then(Value::as_str)
            .and_then(|id| Uuid::parse_str(id).ok())
            .ok_or_else(|| ToolError::Internal("変換結果のIDが不正です".into()))?;
        let name = written
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(&converted.name)
            .to_string();
        Ok(converted_outcome(input.node_id, node_id, &name, false))
    }
}
