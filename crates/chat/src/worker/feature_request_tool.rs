use agent_core::{Tool, ToolError, ToolName, ToolOutcome};
use authz::AuthContext;
use shiki_bug_report::{BugReportService, Category, Error, HelpRun, OfferRefused, ReportContent};
use std::sync::Arc;

const DESCRIPTION: &str = "Shiki に無い機能の要望を、本人が確かめて送るためのフォームを回答の下に出す。下書きを作るだけで、送信は本人がフォームで行う。\n\
使うのは次のどちらか。\n\
- 頼まれたことを help_search で調べ、今ある道具でも画面の操作でもできず、その機能が Shiki に無いと分かったとき\n\
- 本人が、要望として送りたいと言ったとき（ほかのやり方では足りないと言われたときを含む）\n\
どちらも、同じ回答の中で先に help_search を実行し、結果を読んでから呼ぶ（同時に呼ばない）。\n\
次のときは使わない: ほかのやり方でできる（そのやり方を案内する）／権限や組織の設定で止められた（ファイルの持ち主や組織の管理者に頼むよう伝える）／通信や混雑などの一時的な失敗／社内文書に答えが無い・回答の内容の誤り／安全の決まりで断った。\n\
書くのは、本人がこの会話で言ったことの要約だけ。本人が言っていない行動・理由・条件を足さない。あなたが調べたことと案内した代わりの方法は、どの欄にも書かない。\n\
会話全文、社内文書の内容、氏名や取引先の名前、URL は入れない。1 回の回答に 1 つまで。フォームは画面が出すので、ui の図で作らない。";

pub(super) struct FeatureRequestDraftTool {
    service: Arc<BugReportService>,
    binding: HelpRun,
    description: String,
}
impl FeatureRequestDraftTool {
    /// `settled` はこの会話で本人が送った・送らないと決めた要望の題。言い換えた同じ要望は題の一致では
    /// 防げないので、モデルにも見せて避けさせる（題が同じものはサーバーが断る）。
    pub(super) fn new(
        service: Arc<BugReportService>,
        binding: HelpRun,
        settled: &[String],
    ) -> Self {
        let mut description = DESCRIPTION.to_owned();
        if !settled.is_empty() {
            description.push_str("\nこの会話で本人がすでに送った、または送らないと決めた要望。同じ内容では使わない: ");
            description.push_str(&serde_json::json!(settled).to_string());
        }
        Self {
            service,
            binding,
            description,
        }
    }
}
#[async_trait::async_trait]
impl Tool for FeatureRequestDraftTool {
    fn name(&self) -> &str {
        ToolName::FeatureRequestDraft.as_str()
    }
    fn description(&self) -> &str {
        &self.description
    }
    /// 名前は報告の欄（`steps_tried` など）に合わせない。「試した手順」に引っ張られて、AI が自分で調べたことを
    /// 本人の行動として書くため（実モデルで確かめた）。
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({"type":"object","properties":{
            "title":{"type":"string","minLength":1,"maxLength":200,"description":"欲しい機能をひとことで"},
            "goal":{"type":"string","minLength":1,"maxLength":2000,"description":"本人がやりたかったこと"},
            "hoped_result":{"type":"string","maxLength":2000,"description":"どうなるとうれしいか。本人が言ったことだけを書く。言っていなければ、この項目を省く"},
            "current_way":{"type":"string","maxLength":2000,"description":"本人が普段その作業をどうやっているか（例: 手で 1 件ずつ印刷している）。本人がこの会話で話したときだけ書く。ヘルプを調べたこと・見つからなかったことは書かない。話していなければ、この項目を省く（ふつうは省く）"}},
            "required":["title","goal"],"additionalProperties":false})
    }
    async fn call(
        &self,
        ctx: &AuthContext,
        input: serde_json::Value,
        trace: Option<&str>,
    ) -> Result<ToolOutcome, ToolError> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Input {
            title: String,
            goal: String,
            #[serde(default)]
            hoped_result: String,
            #[serde(default)]
            current_way: String,
        }
        let input: Input = serde_json::from_value(input)
            .map_err(|_| ToolError::Invalid("要約の項目が不正です".into()))?;
        let content = ReportContent {
            category: Category::FeatureRequest,
            title: input.title,
            symptom: input.goal,
            steps_tried: input.current_way,
            expected_behavior: input.hoped_result,
        };
        let report = self
            .service
            .offer_feature_request(
                ctx,
                &self.binding,
                content,
                trace.unwrap_or("feature-request-ai"),
            )
            .await
            .map_err(|e| ToolError::Invalid(refusal(&e).into()))?;
        let mut out = ToolOutcome::ok(
            "回答の下に、要望のフォームを出しました。まだ送信していません。今の Shiki ではできないことと、下のフォームで内容を直して送れることを、1〜2 文で伝えて終えてください。この回答ですでに書いた説明は繰り返しません。フォームは画面が出すので、ui の図やボタンで作り直しません。",
        );
        out.feature_request_draft = Some(report.id.to_string().into());
        Ok(out)
    }
}

/// モデルへ返す理由。要望の本文は含めない。
fn refusal(e: &OfferRefused) -> &'static str {
    match e {
        OfferRefused::HelpSearchRequired => {
            "先に help_search を実行し、結果を読んでから呼んでください"
        }
        OfferRefused::AlreadyOffered => "この回答では、もう要望のフォームを出しています",
        OfferRefused::AlreadySettled => {
            "この要望は、本人がこの会話で送ったか、送らないと決めています。フォームは出さず、改めて送りたいときは「不具合の報告と要望」の画面から送れることを伝えてください"
        }
        OfferRefused::Report(Error::Invalid) => {
            "要約に使えない文字があります。URL・HTML・< と >・パスワードや API キーを除き、題と、やりたかったことを必ず書いてください"
        }
        OfferRefused::Report(Error::RateLimited) => {
            "今日はこれ以上フォームを出せません。要望のことには触れずに回答してください"
        }
        OfferRefused::Report(_) => {
            "要望のフォームを出せません。要望のことには触れずに回答してください"
        }
    }
}
