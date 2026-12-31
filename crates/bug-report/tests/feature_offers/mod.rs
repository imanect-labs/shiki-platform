//! 会話の中に AI が出す要望のフォーム（下書き）の条件・上限・見える範囲。
use super::help_cases::{finish, run};
use super::*;
use shiki_bug_report::{HelpReceipt, HelpRun, OfferRefused};

async fn thread(db: &PgPool, fga: &OpenFgaClient, ctx: &AuthContext) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO thread (id,tenant_id,org,owner,title) VALUES ($1,$2,$3,$4,'相談')")
        .bind(id)
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(&ctx.principal().id)
        .execute(db)
        .await
        .unwrap();
    fga.write_tuple(
        &ctx.subject(),
        Relation::Owner,
        &ctx.ns().thread(&id.to_string()),
    )
    .await
    .unwrap();
    id
}
async fn searched(service: &BugReportService, ctx: &AuthContext, run: &HelpRun) {
    service
        .record_help_receipt(
            ctx,
            run,
            "search",
            HelpReceipt {
                hit_count: 0,
                corpus_versions: vec![],
                chunk_ids: vec![],
            },
        )
        .await
        .unwrap();
}
fn titled(title: &str) -> ReportContent {
    ReportContent {
        title: title.into(),
        ..feature_request()
    }
}
fn cancel(id: Uuid, rev: i64) -> CommandRequest {
    CommandRequest {
        id,
        expected_rev: rev,
        key: Uuid::new_v4().to_string(),
        command: Command::Cancel,
    }
}

#[tokio::test]
async fn offer_requires_a_help_search_recorded_in_the_same_run() {
    let Some((db, fga, svc, ctx)) = setup().await else {
        return;
    };
    let thread = thread(&db, &fga, &ctx).await;
    let (first, answer) = run(&db, &ctx, thread, None).await;
    // ヘルプを引いていない・失敗した（記録が無い）回答では作れない。
    assert!(matches!(
        svc.offer_feature_request(&ctx, &first, feature_request(), "t")
            .await,
        Err(OfferRefused::HelpSearchRequired)
    ));
    searched(&svc, &ctx, &first).await;
    finish(&db, &ctx, &first, answer).await;
    // 前の回答で引いた記録は、次の回答の証拠にならない。終わった run でも作れない。
    let (second, _) = run(&db, &ctx, thread, Some(answer)).await;
    assert!(matches!(
        svc.offer_feature_request(&ctx, &second, feature_request(), "t")
            .await,
        Err(OfferRefused::HelpSearchRequired)
    ));
    assert!(svc
        .offer_feature_request(&ctx, &first, feature_request(), "t")
        .await
        .is_err());
    searched(&svc, &ctx, &second).await;
    // 引き継がれて古くなった run（fencing 違い）からは作れない。
    let stale = HelpRun {
        run_id: second.run_id,
        fencing: 2,
    };
    assert!(svc
        .offer_feature_request(&ctx, &stale, feature_request(), "t")
        .await
        .is_err());
    // 自律・スキル・ミニアプリの run では、道具の提示も下書きも断る。
    for change in [
        "autonomous=true",
        "skill_pins='[{\"skill_id\":\"x\",\"skill_version\":1}]'",
        "mini_app_id=gen_random_uuid(),mini_app_version=1",
    ] {
        sqlx::query("UPDATE generation_run SET autonomous=false,skill_pins='[]',mini_app_id=NULL,mini_app_version=NULL WHERE tenant_id=$1 AND org=$2 AND run_id=$3").bind(ctx.tenant_id()).bind(ctx.org()).bind(second.run_id).execute(&db).await.unwrap();
        sqlx::query(&format!(
            "UPDATE generation_run SET {change} WHERE tenant_id=$1 AND org=$2 AND run_id=$3"
        ))
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(second.run_id)
        .execute(&db)
        .await
        .unwrap();
        assert!(svc.feature_request_context(&ctx, &second).await.is_err());
        assert!(
            svc.offer_feature_request(&ctx, &second, feature_request(), "t")
                .await
                .is_err(),
            "{change}"
        );
    }
    sqlx::query("UPDATE generation_run SET autonomous=false,skill_pins='[]',mini_app_id=NULL,mini_app_version=NULL WHERE tenant_id=$1 AND org=$2 AND run_id=$3")
        .bind(ctx.tenant_id()).bind(ctx.org()).bind(second.run_id).execute(&db).await.unwrap();

    // 種別違い・必須の欄の空・使えない文字は断る。
    let mut no_need = feature_request();
    no_need.symptom = " ".into();
    let mut url = feature_request();
    url.symptom = "https://example.com".into();
    for bad in [content(), no_need, url] {
        assert!(matches!(
            svc.offer_feature_request(&ctx, &second, bad, "t").await,
            Err(OfferRefused::Report(Error::Invalid))
        ));
    }
    let draft = svc
        .offer_feature_request(&ctx, &second, feature_request(), "t")
        .await
        .unwrap();
    assert_eq!(draft.status, Status::Draft);
    // 再開した run のやり直しは同じ下書き。別の内容の 2 つ目は断る。
    assert_eq!(
        svc.offer_feature_request(&ctx, &second, feature_request(), "t")
            .await
            .unwrap()
            .id,
        draft.id
    );
    assert!(matches!(
        svc.offer_feature_request(&ctx, &second, titled("別の要望"), "t")
            .await,
        Err(OfferRefused::AlreadyOffered)
    ));

    // run のやり直し（fencing が進む）では、要約の文が変わっても同じ下書きを出し直す。
    sqlx::query(
        "UPDATE generation_run SET fencing_token=2 WHERE tenant_id=$1 AND org=$2 AND run_id=$3",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(second.run_id)
    .execute(&db)
    .await
    .unwrap();
    searched(&svc, &ctx, &stale).await;
    let retried = svc
        .offer_feature_request(&ctx, &stale, titled("言い直した要望"), "t")
        .await
        .unwrap();
    assert_eq!(
        (retried.id, retried.content.title.as_str()),
        (draft.id, "言い直した要望")
    );
    // 本人が触った後のやり直しは、本人の内容を上書きしない。
    svc.update(&ctx, draft.id, retried.rev, titled("本人の題"), "t")
        .await
        .unwrap();
    sqlx::query(
        "UPDATE generation_run SET fencing_token=3 WHERE tenant_id=$1 AND org=$2 AND run_id=$3",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(second.run_id)
    .execute(&db)
    .await
    .unwrap();
    let third = HelpRun {
        run_id: second.run_id,
        fencing: 3,
    };
    searched(&svc, &ctx, &third).await;
    let kept = svc
        .offer_feature_request(&ctx, &third, titled("また言い直した要望"), "t")
        .await
        .unwrap();
    assert_eq!(
        (kept.id, kept.content.title.as_str()),
        (draft.id, "本人の題")
    );

    // 送る前の中身は、共有の相手・管理者・別の組織の人に読めない。
    let bob = context(ctx.tenant_id(), ctx.org(), "bob");
    for relation in [Relation::Member, Relation::Admin] {
        fga.write_tuple(&bob.subject(), relation, &ctx.ns().organization(ctx.org()))
            .await
            .unwrap();
    }
    fga.write_tuple(
        &bob.subject(),
        Relation::Viewer,
        &ctx.ns().thread(&thread.to_string()),
    )
    .await
    .unwrap();
    for admin in [false, true] {
        assert!(svc.detail(&bob, draft.id, admin, "t").await.is_err());
        assert!(svc
            .list(&bob, admin, None, "t")
            .await
            .unwrap()
            .items
            .is_empty());
    }
    assert!(svc.get(&bob, draft.id, "t").await.is_err());
    let other = context(ctx.tenant_id(), "other", "alice");
    fga.write_tuple(
        &other.subject(),
        Relation::Member,
        &other.ns().organization("other"),
    )
    .await
    .unwrap();
    assert!(svc.detail(&other, draft.id, false, "t").await.is_err());
}

#[tokio::test]
async fn offer_follows_the_organization_settings() {
    let Some((db, fga, svc, ctx)) = setup().await else {
        return;
    };
    let thread = thread(&db, &fga, &ctx).await;
    let (run, _) = run(&db, &ctx, thread, None).await;
    searched(&svc, &ctx, &run).await;
    assert!(svc
        .feature_request_context(&ctx, &run)
        .await
        .unwrap()
        .is_empty());
    for (enabled, sharing) in [(false, true), (true, false)] {
        let mut policy = svc.policy(&ctx, "t").await.unwrap();
        policy.enabled = enabled;
        policy.allow_content_sharing = sharing;
        svc.set_policy(&ctx, policy, "t").await.unwrap();
        assert!(svc.feature_request_context(&ctx, &run).await.is_err());
        // 道具を渡した後に設定が変わっても、作る瞬間に断る。
        assert!(svc
            .offer_feature_request(&ctx, &run, feature_request(), "t")
            .await
            .is_err());
    }
}

#[tokio::test]
async fn settled_requests_are_not_offered_again_in_the_thread() {
    let Some((db, fga, svc, ctx)) = setup().await else {
        return;
    };
    let thread_id = thread(&db, &fga, &ctx).await;
    let mut parent = None;
    // 送らない・送ったの両方で、同じ題は二度と出さない。
    for (title, send) in [("送らない要望", false), ("送る要望", true)] {
        let (offer, answer) = run(&db, &ctx, thread_id, parent).await;
        searched(&svc, &ctx, &offer).await;
        let draft = svc
            .offer_feature_request(&ctx, &offer, titled(title), "t")
            .await
            .unwrap();
        // 送る方は、本人が題を直してから送る。AI が付けた題でも、直した題でも出し直さない。
        let command = if send {
            svc.update(&ctx, draft.id, 1, titled("直した題"), "t")
                .await
                .unwrap();
            submit(draft.id, 2, 1, true, "send")
        } else {
            cancel(draft.id, 1)
        };
        svc.command(&ctx, command, "t").await.unwrap();
        finish(&db, &ctx, &offer, answer).await;
        let (again, answer) = run(&db, &ctx, thread_id, Some(answer)).await;
        searched(&svc, &ctx, &again).await;
        assert!(svc
            .feature_request_context(&ctx, &again)
            .await
            .unwrap()
            .contains(&if send { "直した題" } else { title }.to_owned()));
        for same in [title, if send { "直した題" } else { title }] {
            assert!(matches!(
                svc.offer_feature_request(&ctx, &again, titled(&format!(" {same} ")), "t")
                    .await,
                Err(OfferRefused::AlreadySettled)
            ));
        }
        finish(&db, &ctx, &again, answer).await;
        parent = Some(answer);
    }
    // 別の会話なら出せる。
    let elsewhere = thread(&db, &fga, &ctx).await;
    let (offer, _) = run(&db, &ctx, elsewhere, None).await;
    searched(&svc, &ctx, &offer).await;
    assert!(svc
        .offer_feature_request(&ctx, &offer, titled("送らない要望"), "t")
        .await
        .is_ok());
}

#[tokio::test]
async fn untouched_offers_do_not_consume_the_personal_draft_limit() {
    let Some((db, fga, svc, ctx)) = setup().await else {
        return;
    };
    let thread = thread(&db, &fga, &ctx).await;
    let mut parent = None;
    let mut drafts = vec![];
    for i in 0..20 {
        let (offer, answer) = run(&db, &ctx, thread, parent).await;
        searched(&svc, &ctx, &offer).await;
        drafts.push(
            svc.offer_feature_request(&ctx, &offer, titled(&format!("要望{i}")), "t")
                .await
                .unwrap(),
        );
        finish(&db, &ctx, &offer, answer).await;
        parent = Some(answer);
    }
    let (over, _) = run(&db, &ctx, thread, parent).await;
    searched(&svc, &ctx, &over).await;
    assert!(matches!(
        svc.offer_feature_request(&ctx, &over, titled("21 件目"), "t")
            .await,
        Err(OfferRefused::Report(Error::RateLimited))
    ));
    // 本人が保存した 1 件と、送った 1 件だけを本人の下書きに数える。
    svc.update(&ctx, drafts[0].id, 1, titled("直した要望"), "t")
        .await
        .unwrap();
    svc.update(&ctx, drafts[0].id, 2, titled("また直した要望"), "t")
        .await
        .unwrap();
    svc.command(&ctx, submit(drafts[1].id, 1, 1, true, "send"), "t")
        .await
        .unwrap();
    // 送らないと決めた分は数えない。
    svc.command(&ctx, cancel(drafts[2].id, 1), "t")
        .await
        .unwrap();
    for _ in 0..18 {
        svc.create(&ctx, content(), "t").await.unwrap();
    }
    assert!(matches!(
        svc.create(&ctx, content(), "t").await,
        Err(Error::RateLimited)
    ));
    // 上限に達した後は、AI が出した下書きの保存も数えられずに断られる。中身は変わらない。
    assert!(matches!(
        svc.update(&ctx, drafts[3].id, 1, titled("保存できない"), "t")
            .await,
        Err(Error::RateLimited)
    ));
    assert_eq!(
        svc.get(&ctx, drafts[3].id, "t")
            .await
            .unwrap()
            .content
            .title,
        "要望3"
    );
}
