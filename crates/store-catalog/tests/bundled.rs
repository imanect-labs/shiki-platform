//! 同梱のカタログが、作るときの口の検証を通ることを固定する（#1482）。
//!
//! - スライド: 色の名前がすべて配色にある・サーバのサニタイザで style が落ちない（見た目が崩れない）。
//! - テーブル: `POST /data/tables` と同じ形の検証を通る・見本の行の key と選択肢が形に合う。
//! - ワークフロー: 保存の口と同じ検証（V1〜V7）を誤りなく通る。
//! - スキルの案内: `sdk/first-party-skills/` にある名前だけを案内する。

#![allow(clippy::panic)]

use std::collections::HashSet;

use store_catalog::{theme, Catalog, TemplateBody, TemplateFormat};

#[test]
fn bundled_catalog_loads_with_expected_items() {
    let c = Catalog::load().expect("同梱のカタログが読めること");
    let templates = c.templates(None, "");
    assert!(templates.len() >= 9, "テンプレートは 9 件以上");
    for format in [
        TemplateFormat::Slide,
        TemplateFormat::Note,
        TemplateFormat::Table,
    ] {
        assert!(
            c.templates(Some(format), "").len() >= 3,
            "{format:?} は 3 件以上"
        );
    }
    assert!(c.workflows("").len() >= 4);
    assert!(c.skill_guides("").len() >= 7);
    // bundled は load と同じ中身を返す。
    assert_eq!(
        Catalog::bundled().templates(None, "").len(),
        templates.len()
    );
}

#[test]
fn search_finds_by_title_and_tag() {
    let c = Catalog::bundled();
    assert!(c
        .templates(None, "議事録")
        .iter()
        .any(|t| t.id == "meeting-minutes"));
    assert!(c
        .templates(None, "パイプライン")
        .iter()
        .any(|t| t.id == "deal-pipeline"));
    assert!(c
        .templates(Some(TemplateFormat::Slide), "議事録")
        .is_empty());
    // スライドは用途の言葉で引ける（#2048）。
    for (q, id) in [
        ("会社紹介", "company-profile"),
        ("定例", "monthly-report"),
        ("研修", "training-session"),
        ("振り返り", "project-retrospective"),
    ] {
        assert!(
            c.templates(Some(TemplateFormat::Slide), q)
                .iter()
                .any(|t| t.id == id),
            "{q} で {id} が見つかること"
        );
    }
    assert!(c.workflows("契約").iter().any(|w| w.id == "contract-check"));
    assert!(c
        .skill_guides("メール")
        .iter()
        .any(|g| g.name == "business-mail"));
    assert!(c.template("nope", None).is_none());
    assert!(c.workflow("nope").is_none());
}

/// エディタのテーマの ID（描画と AI のツールが読むのと同じ定義）。
#[allow(clippy::expect_used)]
fn editor_theme_ids() -> Vec<String> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../web/src/lib/slides/themes.json");
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).expect("themes.json")).expect("JSON");
    json.as_array()
        .or_else(|| json["themes"].as_array())
        .expect("テーマの一覧")
        .iter()
        .filter_map(|t| t["id"].as_str().map(str::to_string))
        .collect()
}

#[test]
fn slides_use_known_tokens_and_survive_sanitizer() {
    let c = Catalog::bundled();
    let editor_themes = editor_theme_ids();
    for t in c.templates(Some(TemplateFormat::Slide), "") {
        assert!(t.themes.len() >= 2, "{}: 配色を選べる", t.id);
        for th in &t.themes {
            assert!(th.swatch.len() >= 2, "{}: 配色の見本", t.id);
            let detail = c.template(&t.id, Some(&th.id)).expect("詳細");
            assert_eq!(detail.theme.as_deref(), Some(th.id.as_str()));
            let TemplateBody::Slide { slides, content } = &detail.body else {
                panic!("{} はスライド", t.id)
            };
            assert_eq!(
                content["slides"].as_array().map(Vec::len),
                Some(slides.len())
            );
            let base = content["meta"]["theme_id"].as_str().expect("テーマ");
            assert!(
                editor_themes.iter().any(|id| id == base),
                "{}: エディタに無いテーマ {base}",
                t.id
            );
            for s in slides {
                // 色の名前はすべて置き換わっている（知らない名前が残らない）。
                assert!(
                    theme::tokens_in(&s.html).is_empty(),
                    "{}: 知らない色の名前 {:?}",
                    t.id,
                    theme::tokens_in(&s.html)
                );
                let clean = collab::slide::sanitize_html(&s.html);
                assert_eq!(
                    clean.matches("style=").count(),
                    s.html.matches("style=").count(),
                    "{} の {}: サニタイザで style が落ちる",
                    t.id,
                    s.id
                );
                assert!(!s.notes.is_empty(), "{} の {}: 話す内容がある", t.id, s.id);
            }
        }
    }
}

#[test]
fn tables_pass_schema_validation_and_samples_fit() {
    let c = Catalog::bundled();
    for t in c.templates(Some(TemplateFormat::Table), "") {
        let detail = c.template(&t.id, None).expect("詳細");
        let TemplateBody::Table {
            schema,
            sample_rows,
        } = &detail.body
        else {
            panic!("{} はテーブル", t.id)
        };
        let parsed: data::TableSchema =
            serde_json::from_value(schema.clone()).expect("TableSchema として読めること");
        data::validate_table_schema_public(&parsed)
            .unwrap_or_else(|e| panic!("{}: テーブルの形の検証: {e}", t.id));
        assert!(!sample_rows.is_empty(), "{}: 見本の行がある", t.id);
        for row in sample_rows {
            for (k, v) in row {
                let field = parsed
                    .fields
                    .iter()
                    .find(|f| &f.key == k)
                    .unwrap_or_else(|| panic!("{}: 見本の行の key {k} が形に無い", t.id));
                if field.field_type == data::FieldType::Select {
                    let s = v.as_str().expect("選択肢は文字列");
                    assert!(
                        field.options.iter().any(|o| o == s),
                        "{}: {k} の {s} が選択肢に無い",
                        t.id
                    );
                }
            }
        }
    }
}

#[test]
fn workflows_pass_save_validation() {
    let c = Catalog::bundled();
    for w in c.workflow_templates() {
        let ir = w.ir();
        let parsed = workflow_engine::validate(ir, &workflow_engine::Catalog::default())
            .unwrap_or_else(|errs| panic!("{}: IR の検証の誤り: {errs:#?}", w.id()));
        assert_eq!(parsed.name, w.id(), "IR の name はひな形の ID と同じ");
        assert!(!w.summary().declared_scopes.is_empty());
    }
}

#[test]
fn skill_guides_name_existing_first_party_bundles() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sdk/first-party-skills");
    let bundles: HashSet<String> = std::fs::read_dir(&dir)
        .expect("sdk/first-party-skills")
        .filter_map(Result::ok)
        .filter(|e| e.path().join("skill.json").exists())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    for g in Catalog::bundled().skill_guides("") {
        assert!(
            bundles.contains(&g.name),
            "{} は first-party に無い",
            g.name
        );
    }
    // first-party のバンドルにはすべて案内がある（ストアで例文なしに並ばない）。
    let guided: HashSet<String> = Catalog::bundled()
        .skill_guides("")
        .into_iter()
        .map(|g| g.name)
        .collect();
    for b in &bundles {
        assert!(guided.contains(b), "{b} の案内が skill-guides.json に無い");
    }
}
