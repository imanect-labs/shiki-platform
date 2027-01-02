//! pptx.template_read / pptx.create の単体テスト（見本と SQL は差し替え）。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use office::pptx::{PictureSource, PptxSources};

use super::*;

fn ctx() -> AuthContext {
    AuthContext::new(
        authz::Principal {
            kind: authz::PrincipalKind::User,
            id: "u1".into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some("t1".into()),
        },
        "org1".into(),
        authz::TenantId::parse("t1").unwrap(),
    )
}

/// 止められない run。
struct Never;

#[async_trait::async_trait]
impl StopSignal for Never {
    async fn requested(&self) -> Option<bool> {
        Some(false)
    }
}

/// 決まった答えを返し、渡された中身を覚える。
#[derive(Default)]
struct FakePptx {
    parent_denied: bool,
    data_denied: Mutex<bool>,
    /// check が返す失敗（None なら成功）。
    check_error: Mutex<Option<PptxError>>,
    problems: Vec<serde_json::Value>,
    created: Mutex<Vec<(PptxContent, PptxSources, String)>>,
    create_error: Mutex<Option<PptxError>>,
    operations: Mutex<Vec<String>>,
}

fn sources(content: &PptxContent) -> PptxSources {
    PptxSources {
        template_name: "見本.pptx".into(),
        template_sha256: "abc".into(),
        pictures: content
            .pictures
            .iter()
            .map(|_| PictureSource {
                name: "絵.png".into(),
                sha256: "def".into(),
            })
            .collect(),
    }
}

#[async_trait::async_trait]
impl PptxOps for FakePptx {
    async fn read(
        &self,
        _: &AuthContext,
        _: Uuid,
        _: Option<&str>,
    ) -> Result<(String, TemplateInfo), PptxError> {
        match self.check_error.lock().unwrap().take() {
            Some(e) => Err(e),
            None => Ok((
                "見本.pptx".into(),
                TemplateInfo {
                    width_mm: 210,
                    height_mm: 297,
                    total_pages: 1,
                    pages: vec![],
                },
            )),
        }
    }
    async fn authorize_parent(
        &self,
        _: &AuthContext,
        _: Option<Uuid>,
        _: Option<&str>,
    ) -> Result<(), PptxError> {
        if self.parent_denied {
            return Err(PptxError::NotFound);
        }
        Ok(())
    }
    async fn readable(
        &self,
        _: &AuthContext,
        node_id: Uuid,
        _: Option<&str>,
    ) -> Result<String, PptxError> {
        if node_id == Uuid::from_u128(2) && *self.data_denied.lock().unwrap() {
            return Err(PptxError::NotFound);
        }
        Ok("予定.csv".into())
    }
    async fn check(
        &self,
        _: &AuthContext,
        _: Uuid,
        content: &PptxContent,
        _: Option<&str>,
    ) -> Result<PptxCheck, PptxError> {
        if let Some(e) = self.check_error.lock().unwrap().take() {
            return Err(e);
        }
        Ok(PptxCheck {
            problems: self.problems.clone(),
            notes: vec!["絵の枠は見本の絵のままです。".into()],
            content: content.clone(),
            sources: sources(content),
        })
    }
    async fn create(
        &self,
        _: &AuthContext,
        request: PptxCreate<'_>,
        _: Option<&str>,
    ) -> Result<PptxCreated, PptxError> {
        if let Some(e) = self.create_error.lock().unwrap().take() {
            return Err(e);
        }
        assert_eq!(request.data, Some(Uuid::from_u128(2)));
        self.operations
            .lock()
            .unwrap()
            .push(request.operation.into());
        self.created.lock().unwrap().push((
            request.content.clone(),
            request.expected.clone(),
            request.name.into(),
        ));
        Err(PptxError::Storage(storage::StorageError::Conflict))
    }
}

/// SQL の文ごとに、決まった結果を返す。
#[derive(Default)]
struct FakeSql {
    answers: HashMap<&'static str, Result<RunnerResponse, &'static str>>,
    /// 呼ばれるたびに返す資料の版（尽きたら 1）。
    versions: Mutex<VecDeque<i64>>,
}

#[async_trait::async_trait]
impl DataSql for FakeSql {
    async fn query(
        &self,
        _: &AuthContext,
        _: Uuid,
        sql: &str,
        _: Option<&str>,
    ) -> Result<(RunnerResponse, i64), TabularError> {
        match self.answers.get(sql) {
            Some(Ok(resp)) => {
                let version = self.versions.lock().unwrap().pop_front().unwrap_or(1);
                Ok((resp.clone(), version))
            }
            Some(Err("denied")) => Err(TabularError::Forbidden),
            Some(Err("missing")) => Err(TabularError::NotFound("x".into())),
            Some(Err(m)) => Err(TabularError::QueryFailed((*m).into())),
            None => panic!("想定外の SQL: {sql}"),
        }
    }
}

fn rows(columns: &[&str], rows: &[&[Option<&str>]]) -> RunnerResponse {
    RunnerResponse {
        ok: true,
        columns: columns.iter().map(ToString::to_string).collect(),
        rows: rows
            .iter()
            .map(|r| r.iter().map(|c| c.map(ToString::to_string)).collect())
            .collect(),
        ..RunnerResponse::default()
    }
}

fn sql() -> FakeSql {
    let answers = HashMap::from([
        ("one", Ok(rows(&["回数", "空"], &[&[Some("4"), None]]))),
        (
            "table",
            Ok(rows(&["開始", "内容"], &[&[Some("10:00"), Some("受付")]])),
        ),
        ("none", Ok(rows(&["回数"], &[]))),
        ("two", Ok(rows(&["回数"], &[&[Some("1")], &[Some("2")]]))),
        ("bad", Err("列 x はありません")),
        ("denied", Err("denied")),
        ("missing", Err("missing")),
    ]);
    FakeSql {
        answers,
        ..FakeSql::default()
    }
}

fn input(values_sql: &str, table_sql: &str) -> serde_json::Value {
    json!({
        "template_id": Uuid::from_u128(1), "page": 1, "name": "案内",
        "texts": [{ "slot": "lead", "text": "全4回、定員20名。10時から。" }],
        "data": {
            "node_id": Uuid::from_u128(2), "values_sql": values_sql,
            "tables": [{ "slot": "timetable", "sql": table_sql }]
        },
        "inputs": [{ "name": "部屋", "value": "第1会議室" }],
        "pictures": [{ "slot": "picture", "node_id": Uuid::from_u128(3), "alt": "会場" }]
    })
}

fn tool(pptx: FakePptx) -> (PptxCreateTool, Arc<FakePptx>) {
    let pptx = Arc::new(pptx);
    let run_id = Uuid::from_u128(9);
    (
        PptxCreateTool::new(pptx.clone(), Arc::new(sql()), run_id, Arc::new(Never)),
        pptx,
    )
}

async fn refused(tool: &PptxCreateTool, input: &serde_json::Value) -> String {
    match tool.prepare(&ctx(), input, None).await.unwrap() {
        Prepared::Refused(outcome) => {
            assert!(outcome.is_error);
            outcome.content
        }
        other => panic!("断られること: {other:?}"),
    }
}

/// 承認の画面に出る中身が、値の出どころと、出どころの無い数字を含む。
#[tokio::test]
async fn confirmed_content_shows_where_values_come_from() {
    let (tool, pptx) = tool(FakePptx::default());
    let Prepared::Ready(confirmed) = tool
        .prepare(&ctx(), &input("one", "table"), None)
        .await
        .unwrap()
    else {
        panic!("通ること")
    };
    assert_eq!(confirmed["name"], "案内.pptx");
    assert_eq!(confirmed["data"]["name"], "予定.csv");
    assert_eq!(confirmed["sources"]["template_name"], "見本.pptx");
    let origins: Vec<(&str, &str)> = confirmed["values"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| (v["name"].as_str().unwrap(), v["origin"].as_str().unwrap()))
        .collect();
    assert_eq!(
        origins,
        [("回数", "data"), ("空", "data"), ("部屋", "conversation")]
    );
    assert_eq!(confirmed["tables"][0]["rows"][0][1], "受付");
    // 4 は SQL、10 は表にある。20 だけがどこにも無い。
    assert_eq!(confirmed["texts"][0]["unsourced"], json!(["20"]));

    // 承認の後は、確定した中身がそのまま作る処理へ渡る（SQL は流し直さない）。
    let out = tool.call(&ctx(), confirmed, None).await.unwrap();
    assert!(out.content.contains("同じ名前のファイルが多すぎます"));
    let created = pptx.created.lock().unwrap();
    let (content, sources, name) = &created[0];
    assert_eq!(name, "案内.pptx");
    assert_eq!(content.values.len(), 3);
    assert_eq!(content.texts[0].text, "全4回、定員20名。10時から。");
    assert_eq!(sources.pictures.len(), 1);
}

/// SQL と枠の問題が、まとめて 1 回で返る。SQL が失敗した枠を「足りない」と重ねて言わない。
#[tokio::test]
async fn every_problem_is_reported_once() {
    let (tool, pptx) = tool(FakePptx {
        problems: vec![
            json!({ "slot": "lead", "code": "overflow", "message": "長い", "now_chars": 22, "max_chars": 19 }),
            json!({ "slot": "timetable", "code": "missing_slot", "message": "表がない" }),
            json!({ "slot": "回数", "code": "missing_value", "message": "値がない" }),
            json!({ "slot": "会費", "code": "missing_value", "message": "会費がない" }),
        ],
        ..FakePptx::default()
    });
    let out = refused(&tool, &input("none", "bad")).await;
    assert!(out.contains("0 行") && out.contains("列 x はありません") && out.contains("長い"));
    assert!(!out.contains("表がない") && !out.contains("値がない"));
    assert!(
        out.contains("会費がない"),
        "行数を直しても入らない値は、同じ回に知らせる: {out}"
    );
    // SQL そのものの誤りでは列が分からないので、不足は言わない。
    let out = refused(&tool, &input("bad", "table")).await;
    assert!(!out.contains("値がない") && !out.contains("会費がない"));
    assert!(
        out.contains(r#""max_chars":19"#),
        "数字で直せる形も返す: {out}"
    );
    assert!(refused(&tool, &input("two", "table"))
        .await
        .contains("2 行以上"));
    assert!(pptx.created.lock().unwrap().is_empty());
}

/// 見本の誤りは、呼び直さずに利用者へ伝えるよう返す。
#[tokio::test]
async fn template_mistakes_are_for_the_person() {
    let (tool, _) = tool(FakePptx {
        problems: vec![
            json!({ "slot": "x", "code": "template_error", "message": "名前が重なっています" }),
        ],
        ..FakePptx::default()
    });
    let out = refused(&tool, &input("one", "table")).await;
    assert!(out.contains("呼び直しても作れません") && out.contains("名前が重なっています"));
}

/// 見られないものと無いものは、同じ文言になる。
#[tokio::test]
async fn hidden_and_missing_look_the_same() {
    let (tool, _) = tool(FakePptx::default());
    let hidden = refused(&tool, &input("denied", "table")).await;
    assert_eq!(hidden, refused(&tool, &input("missing", "table")).await);

    let denied = self::tool(FakePptx {
        data_denied: Mutex::new(true),
        ..FakePptx::default()
    })
    .0;
    assert_eq!(hidden, refused(&denied, &input("one", "table")).await);

    let parent = self::tool(FakePptx {
        parent_denied: true,
        ..FakePptx::default()
    })
    .0;
    assert!(refused(&parent, &input("one", "table"))
        .await
        .starts_with("保存先のフォルダが見つかりません"));
    let template = self::tool(FakePptx {
        check_error: Mutex::new(Some(PptxError::NotFound)),
        ..FakePptx::default()
    })
    .0;
    assert!(refused(&template, &input("one", "table"))
        .await
        .starts_with("見本か絵が見つかりません"));
}

/// worker が止まっているときは、作っていないことと、繰り返さないことを伝える。
#[tokio::test]
async fn worker_down_is_explained() {
    let down = || Mutex::new(Some(PptxError::Worker("unreachable")));
    let (create, _) = tool(FakePptx {
        check_error: down(),
        ..FakePptx::default()
    });
    let out = refused(&create, &input("one", "table")).await;
    assert!(out.contains("応答しない") && !out.contains("unreachable"));
    // 混んでいるだけなら、止まっているとは言わない。
    let (busy, _) = tool(FakePptx {
        check_error: Mutex::new(Some(PptxError::Worker(office::pptx::WORKER_BUSY))),
        ..FakePptx::default()
    });
    let out = refused(&busy, &input("one", "table")).await;
    assert!(out.contains("混み合って") && !out.contains("応答しない"));
    let read = PptxTemplateReadTool::new(Arc::new(FakePptx {
        check_error: down(),
        ..FakePptx::default()
    }));
    let id = json!({ "template_id": Uuid::from_u128(1) });
    assert!(read.call(&ctx(), id.clone(), None).await.unwrap().is_error);
    let ok = read.call(&ctx(), id, None).await.unwrap();
    assert!(ok.content.contains(r#""width_mm":210"#));
    assert!(read.is_read_only() && !read.requires_confirmation());
}

/// 承認を待つ間に資料の共有が外れたら、作らない。
#[tokio::test]
async fn revoked_data_stops_the_creation() {
    let (tool, pptx) = tool(FakePptx::default());
    let Prepared::Ready(confirmed) = tool
        .prepare(&ctx(), &input("one", "table"), None)
        .await
        .unwrap()
    else {
        panic!("通ること")
    };
    *pptx.data_denied.lock().unwrap() = true;
    let out = tool.call(&ctx(), confirmed, None).await.unwrap();
    assert!(out.is_error && out.content.starts_with("資料が見つかりません"));
    assert!(pptx.created.lock().unwrap().is_empty());
}

/// 値と表の間に資料が書き換わったら、全部流し直す。落ち着かなければ、混ぜずに断る。
#[tokio::test]
async fn values_and_tables_come_from_the_same_version() {
    for (versions, settles) in [(vec![1, 2, 2, 2], true), (vec![1, 2, 2, 3, 3, 4], false)] {
        let data = FakeSql {
            versions: Mutex::new(versions.into()),
            ..sql()
        };
        let data = Arc::new(data);
        let tool = PptxCreateTool::new(
            Arc::new(FakePptx::default()),
            data.clone(),
            Uuid::from_u128(9),
            Arc::new(Never),
        );
        let input = input("one", "table");
        if settles {
            let prepared = tool.prepare(&ctx(), &input, None).await.unwrap();
            assert!(matches!(prepared, Prepared::Ready(_)));
        } else {
            assert!(refused(&tool, &input).await.contains("書き換えられている"));
        }
        assert!(data.versions.lock().unwrap().is_empty(), "全部流し直すこと");
    }
}

/// 版の違いが分かったら、残りの表は流さずにやり直す。
#[tokio::test]
async fn remaining_tables_are_skipped_once_versions_differ() {
    let data = Arc::new(FakeSql {
        // 1 回目は値（1）と最初の表（2）でやめる。2 回目は値と表 3 つが同じ版。
        versions: Mutex::new(VecDeque::from([1, 2, 3, 3, 3, 3])),
        ..sql()
    });
    let fake = Arc::new(FakePptx::default());
    let tool = PptxCreateTool::new(fake, data.clone(), Uuid::from_u128(9), Arc::new(Never));
    let mut raw = input("one", "table");
    let table = raw["data"]["tables"][0].clone();
    raw["data"]["tables"] = json!([table, table, table]);
    let prepared = tool.prepare(&ctx(), &raw, None).await.unwrap();
    assert!(matches!(prepared, Prepared::Ready(_)));
    assert!(data.versions.lock().unwrap().is_empty());
}

/// 集計が終わらない資料では、いつまでも待たずに断る。
#[tokio::test]
async fn slow_queries_are_given_up() {
    struct Stuck;
    #[async_trait::async_trait]
    impl DataSql for Stuck {
        async fn query(
            &self,
            _: &AuthContext,
            _: Uuid,
            _: &str,
            _: Option<&str>,
        ) -> Result<(RunnerResponse, i64), TabularError> {
            std::future::pending().await
        }
    }
    let fake = Arc::new(FakePptx::default());
    let mut tool = PptxCreateTool::new(fake, Arc::new(Stuck), Uuid::from_u128(9), Arc::new(Never));
    tool.max_data_time = Duration::from_millis(20);
    let out = refused(&tool, &input("one", "table")).await;
    assert!(out.contains("時間がかかりすぎた"), "{out}");
    // 枠は全部渡す決まりなので、表を減らすようには言わない。
    assert!(!out.contains("表の数を減らし"), "{out}");
}

/// 同じ回で同じ中身をやり直したら同じ操作、別の回なら別の操作になる。
#[tokio::test]
async fn retries_in_a_run_are_one_operation() {
    let (first, pptx) = tool(FakePptx::default());
    let other = PptxCreateTool::new(
        pptx.clone(),
        Arc::new(sql()),
        Uuid::from_u128(10),
        Arc::new(Never),
    );
    for tool in [&first, &first, &other] {
        let Prepared::Ready(confirmed) = tool
            .prepare(&ctx(), &input("one", "table"), None)
            .await
            .unwrap()
        else {
            panic!("通ること")
        };
        tool.call(&ctx(), confirmed, None).await.unwrap();
    }
    let seen = pptx.operations.lock().unwrap();
    assert_eq!(seen[0], seen[1]);
    assert_ne!(seen[0], seen[2]);
}

/// 検査を通していない入力では作らない。
#[tokio::test]
async fn call_refuses_unchecked_input() {
    let (tool, pptx) = tool(FakePptx::default());
    assert!(tool.requires_confirmation());
    assert!(tool
        .call(&ctx(), input("one", "table"), None)
        .await
        .is_err());
    assert!(pptx.created.lock().unwrap().is_empty());
}

/// data が JSON の文字列で来ても読む。名前の拡張子は 1 つだけ付ける。
#[tokio::test]
async fn small_input_slips_are_accepted() {
    let (tool, _) = tool(FakePptx::default());
    let mut raw = input("one", "table");
    raw["data"] = serde_json::Value::String(raw["data"].to_string());
    raw["parent_id"] = json!("root");
    assert!(matches!(
        tool.prepare(&ctx(), &raw, None).await.unwrap(),
        Prepared::Ready(_)
    ));
    assert_eq!(file_name(" 案内.PPTX ").unwrap(), "案内.pptx");
    assert_eq!(file_name("あ").unwrap(), "あ.pptx");
    // 保存で断られる字と長さは、承認の前に直しておく。
    assert_eq!(file_name("1/23の\n催し").unwrap(), "1_23の_催し.pptx");
    assert_eq!(file_name(&"あ".repeat(400)).unwrap().chars().count(), 205);
    assert!(file_name(".pptx").is_err() && file_name("  ").is_err());
}

/// 表と絵が多すぎる呼び出しは、SQL を流す前に断る。
#[tokio::test]
async fn too_many_parts_are_refused_before_any_work() {
    let create = PptxCreateTool::new(
        Arc::new(FakePptx::default()),
        Arc::new(FakeSql::default()), // どの SQL も流れれば panic する
        Uuid::from_u128(9),
        Arc::new(Never),
    );
    let mut raw = input("", "table");
    let table = raw["data"]["tables"][0].clone();
    raw["data"]["tables"] = json!(vec![table; MAX_TABLES + 1]);
    assert!(create.prepare(&ctx(), &raw, None).await.is_err());
}

/// 引数に、大きさ・色・書体を受け取る口が無い。
#[test]
fn schema_has_no_styling() {
    let (tool, _) = tool(FakePptx::default());
    let schema = tool.input_schema().to_string();
    for word in ["mm", "color", "font", "size", "oneOf", "anyOf"] {
        assert!(!schema.contains(&format!("\"{word}\"")), "{word}");
    }
}
