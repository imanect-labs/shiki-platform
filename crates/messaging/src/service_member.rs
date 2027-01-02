//! 参加者の操作（参加・招待・退出・役割・一覧・通知設定・DM の非表示・既読）。
//!
//! 剥奪は FGA から先に行い、購読中の接続へ leave を push する（PIT-64）。

use authz::{AuthContext, CheckTuple, Consistency, Relation, TenantId};
use sqlx::PgConnection;
use storage::audit::AuditAction;
use storage::db_tenant::{begin_tenant_tx, protect_tenant_lifecycle, set_tenant};
use uuid::Uuid;

use crate::pubsub::Signal;
use crate::service::audit;
use crate::store::{self, ChannelRow};
use crate::{ChannelKind, ChannelView, Error, MemberView, MessagingService, NotifyLevel};

/// 管理権が無いときの拒否（ロックの内側の引き直しで失ったときも同じ文言）。
const MANAGE_ONLY: &str = "チャンネルの管理者だけが操作できます";

impl MessagingService {
    /// 組織の member を外された人の購読を閉じさせる（ログイン・セッション更新の同期と定期の照合が呼ぶ）。
    ///
    /// チャンネルの参加者は今も組織の member である人だけなので（design §4.14）、外された人は参加の行が残っていても
    /// 読めない。その人が参加しているその組織のチャンネルと、参加せずに購読できる公開チャンネルへ `Leave` を送り、購読中の接続に権限を引き直させる
    /// （読み取り許可の TTL を待たずに閉じる・各レプリカへは Redis で届く）。失敗は記録だけして続ける。
    pub async fn notify_left_org(&self, tenant: &TenantId, org: &str, user: &str) {
        let channels: Vec<Uuid> = match begin_tenant_tx(&self.pool, tenant).await {
            Ok(mut tx) => {
                // 参加しているチャンネルに加え、参加せずに開ける（購読できる）その組織の公開チャンネルにも送る。
                let r = sqlx::query_scalar(
                    "SELECT c.id FROM channel c WHERE c.tenant_id = $1 AND c.org = $2 AND (c.kind = 'public' \
                       OR EXISTS (SELECT 1 FROM channel_member m WHERE m.tenant_id = $1 AND m.org = $2 \
                                    AND m.channel_id = c.id AND m.user_id = $3))",
                )
                .bind(tenant.as_str())
                .bind(org)
                .bind(user)
                .fetch_all(&mut *tx)
                .await;
                let _ = tx.commit().await;
                match r {
                    Ok(ids) => ids,
                    Err(e) => {
                        tracing::warn!(error = %e, "messaging: 組織を外れた人のチャンネルを引けません");
                        return;
                    }
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "messaging: 組織を外れた人のチャンネルを引けません");
                return;
            }
        };
        for channel in channels {
            self.hub
                .publish(
                    tenant.as_str(),
                    channel,
                    Signal::Leave {
                        user_id: user.to_string(),
                    },
                )
                .await;
        }
    }

    /// 公開チャンネルに参加する（`can_join`）。
    pub async fn join(
        &self,
        ctx: &AuthContext,
        id: Uuid,
        trace: Option<&str>,
    ) -> Result<ChannelView, Error> {
        let r = self.join_unaudited(ctx, id, trace).await;
        self.audited(ctx, trace, r).await
    }

    /// [`Self::join`] の本体。拒否は [`Error::Denied`] で返し、監査は接続を返した後に呼び出し側が残す。
    async fn join_unaudited(
        &self,
        ctx: &AuthContext,
        id: Uuid,
        trace: Option<&str>,
    ) -> Result<ChannelView, Error> {
        let mut tx = begin_tenant_tx(&self.pool, ctx.tenant()).await?;
        let c = self.readable_channel(&mut tx, ctx, id).await?;
        // チャンネルのロック（役割変更・公開返信と同じ）を取ってから、アーカイブと権限を確かめる。
        // 待つ間に確定したアーカイブ・剥奪を見落として参加者を書かない。
        store::lock_channel(&mut tx, ctx, id).await?;
        // ロックの下で読んだ状態で決める（待つ間のアーカイブ・解除の両方に従う）。DB の障害・対象の消失は
        // そのまま返す（アーカイブの 403 にまとめない）。
        match Self::lock_writable(&mut tx, ctx, id).await {
            Ok(()) => {}
            Err(Error::Forbidden(_)) => {
                return Err(Error::Forbidden(
                    "アーカイブされたチャンネルには参加できません",
                ));
            }
            Err(e) => return Err(e),
        }
        if !self.check(ctx, Relation::CanJoin, id).await? {
            return Err(Self::denied(
                "channel",
                id,
                "join",
                "このチャンネルには招待が必要です",
            ));
        }
        let me = ctx.principal().id.clone();
        self.add_members_on(&mut tx, ctx, &c, &[me], trace).await?;
        tx.commit().await?;
        self.channel_view(ctx, id).await
    }

    /// 招待する。公開チャンネルは参加者なら誰でも、非公開チャンネルは admin だけ。
    pub async fn invite(
        &self,
        ctx: &AuthContext,
        id: Uuid,
        users: Vec<String>,
        trace: Option<&str>,
    ) -> Result<Vec<MemberView>, Error> {
        let r = self.invite_unaudited(ctx, id, users, trace).await;
        self.audited(ctx, trace, r).await
    }

    /// [`Self::invite`] の本体。拒否は [`Error::Denied`] で返し、監査は接続を返した後に呼び出し側が残す。
    async fn invite_unaudited(
        &self,
        ctx: &AuthContext,
        id: Uuid,
        users: Vec<String>,
        trace: Option<&str>,
    ) -> Result<Vec<MemberView>, Error> {
        let mut tx = begin_tenant_tx(&self.pool, ctx.tenant()).await?;
        let c = self.readable_channel(&mut tx, ctx, id).await?;
        if c.kind() == ChannelKind::Dm {
            return Err(Error::Forbidden(
                "DM には招待できません（3 人以上は非公開チャンネルを作ってください）",
            ));
        }
        // ロックを取ってから、アーカイブと招待の権限を確かめる（待つ間の剥奪・アーカイブを見落とさない）。
        store::lock_channel(&mut tx, ctx, id).await?;
        // ロックの下で読んだ状態で決める（待つ間のアーカイブ・解除の両方に従う）。DB の障害・対象の消失は
        // そのまま返す（アーカイブの 403 にまとめない）。
        match Self::lock_writable(&mut tx, ctx, id).await {
            Ok(()) => {}
            Err(Error::Forbidden(_)) => {
                return Err(Error::Forbidden(
                    "アーカイブされたチャンネルには招待できません",
                ));
            }
            Err(e) => return Err(e),
        }
        let allowed = match c.kind() {
            // 参加の行ではなく OpenFGA の member で判定する（組織を外れた・除名の途中で行だけ残った人を通さない）。
            ChannelKind::Public => self.check(ctx, Relation::Member, id).await?,
            _ => self.check(ctx, Relation::CanManage, id).await?,
        };
        if !allowed {
            return Err(Self::denied(
                "channel",
                id,
                "invite",
                "このチャンネルに招待する権限がありません",
            ));
        }
        if users.len() > 500 {
            return Err(Error::Invalid("一度に招待できるのは 500 人までです".into()));
        }
        self.require_org_users(ctx, &users).await?;
        self.add_members_on(&mut tx, ctx, &c, &users, trace).await?;
        tx.commit().await?;
        self.members(ctx, id).await
    }

    async fn add_members_on(
        &self,
        conn: &mut PgConnection,
        ctx: &AuthContext,
        c: &ChannelRow,
        users: &[String],
        trace: Option<&str>,
    ) -> Result<(), Error> {
        let obj = ctx.ns().channel(&c.id.to_string());
        // テナントの撤去と直列化する（撤去中は書かない・S2/D2）。
        protect_tenant_lifecycle(conn, ctx.tenant()).await?;
        // 公開返信の書込（参加の境界の確かめ）と直列化する。
        store::lock_channel(conn, ctx, c.id).await?;
        // 新しく加わった人だけ（既に参加している人の境界 visible_from は動かさない）。
        let added = store::add_members(conn, ctx, c.id, users).await?;
        // member タプルは指定された全員に書く（冪等）。DB の行が残っているのにタプルが欠けた状態
        // （退出のタプル剥奪の後に DB のコミットが失敗した）も、参加し直せば直る。
        let tuples: Vec<_> = users
            .iter()
            .map(|u| (ctx.ns().user(u), Relation::Member, obj.clone()))
            .collect();
        if tuples.is_empty() {
            return Ok(());
        }
        if !added.is_empty() {
            audit(
                conn,
                ctx,
                AuditAction::MessagingMemberAdd,
                c.id,
                trace,
                serde_json::json!({ "users": added }),
            )
            .await?;
        }
        self.write_tuples(&tuples).await?;
        Ok(())
    }

    /// 退出する（自分）または外す（admin）。1 対 1 の DM は退出できず、最後の admin も退出できない。
    pub async fn remove_member(
        &self,
        ctx: &AuthContext,
        id: Uuid,
        user: &str,
        trace: Option<&str>,
    ) -> Result<(), Error> {
        let r = self.remove_member_unaudited(ctx, id, user, trace).await;
        self.audited(ctx, trace, r).await
    }

    /// [`Self::remove_member`] の本体。拒否は [`Error::Denied`] で返し、監査は接続を返した後に呼び出し側が残す。
    async fn remove_member_unaudited(
        &self,
        ctx: &AuthContext,
        id: Uuid,
        user: &str,
        trace: Option<&str>,
    ) -> Result<(), Error> {
        let mut tx = begin_tenant_tx(&self.pool, ctx.tenant()).await?;
        let c = self.readable_channel(&mut tx, ctx, id).await?;
        if c.kind() == ChannelKind::Dm {
            return Err(Error::Forbidden("DM は退出できません（非表示にできます）"));
        }
        let me = ctx.principal().id.clone();
        // ロックを取ってから管理権を確かめる（待つ間に管理権を外されていたら、他人を外さない）。
        store::lock_channel(&mut tx, ctx, id).await?;
        // アーカイブ中は参加者も変えない（読み取り専用・退出・除名は解除してから）。
        Self::lock_writable(&mut tx, ctx, id).await?;
        if user != me && !self.check(ctx, Relation::CanManage, id).await? {
            return Err(Self::denied(
                "channel",
                id,
                "remove_member",
                "ほかの参加者を外せるのは管理者だけです",
            ));
        }
        let obj = ctx.ns().channel(&id.to_string());
        let admins = self.effective_admin_ids(ctx, &obj).await?;
        let target = ctx.ns().user(user).to_string();
        if admins.contains(&target) && admins.len() <= 1 {
            return Err(Error::Forbidden(
                "最後の管理者は退出できません（先にほかの人を管理者にしてください）",
            ));
        }
        store::delete_member(&mut tx, ctx, id, user).await?;
        audit(
            &mut tx,
            ctx,
            AuditAction::MessagingMemberRemove,
            id,
            trace,
            serde_json::json!({ "user": user, "self": user == me }),
        )
        .await?;
        let subject = ctx.ns().user(user);
        // 剥奪は先に FGA から（DB を巻き戻しても権限は残さない側に倒す）。
        for rel in [Relation::Member, Relation::Admin, Relation::Poster] {
            self.authz.delete_tuple(&subject, rel, &obj).await?;
        }
        tx.commit().await?;
        // 購読中の接続へ leave を push する（PIT-64）。取りこぼしても購読の再評価 TTL で閉じる。
        self.hub
            .publish(
                ctx.tenant_id(),
                id,
                Signal::Leave {
                    user_id: user.to_string(),
                },
            )
            .await;
        Ok(())
    }

    async fn admin_ids(&self, obj: &authz::FgaObject) -> Result<Vec<String>, Error> {
        let tuples = self.authz.read_tuples(obj, Some(Relation::Admin)).await?;
        Ok(tuples.into_iter().map(|t| t.user).collect())
    }

    /// 今も管理できる管理者（`admin` のタプルがあり、`can_manage` が通る＝今も組織の member）。
    /// 組織から外れた管理者はタプルが残っても数えない（「最後の管理者」の判定を実効の管理者で行う・S21）。
    /// 判定の件数が合わなければ失敗にする（足りない判定を管理者と数えない）。
    async fn effective_admin_ids(
        &self,
        ctx: &AuthContext,
        obj: &authz::FgaObject,
    ) -> Result<Vec<String>, Error> {
        let admins = self.admin_ids(obj).await?;
        let ns = ctx.ns();
        let users: Vec<(String, authz::Subject)> = admins
            .iter()
            .filter_map(|raw| {
                ns.parse_user_subject(raw)
                    .map(|u| (raw.clone(), ns.user(u)))
            })
            .collect();
        if users.is_empty() {
            return Ok(Vec::new());
        }
        let items: Vec<CheckTuple> = users
            .iter()
            .map(|(_, s)| CheckTuple {
                subject: s.clone(),
                relation: Relation::CanManage,
                object: obj.clone(),
            })
            .collect();
        let ok = self
            .authz
            .batch_check(&items, Consistency::HigherConsistency)
            .await?;
        if ok.len() != users.len() {
            return Err(Error::Unavailable("管理者の判定を確かめられません"));
        }
        Ok(users
            .into_iter()
            .zip(ok)
            .filter_map(|((raw, _), on)| on.then_some(raw))
            .collect())
    }

    /// admin・投稿者（アナウンス専用）を付け外しする（admin）。
    pub async fn set_member_role(
        &self,
        ctx: &AuthContext,
        id: Uuid,
        user: &str,
        admin: Option<bool>,
        poster: Option<bool>,
        trace: Option<&str>,
    ) -> Result<Vec<MemberView>, Error> {
        // 管理者の数の判定・タプルの書込・失敗時の巻き戻しまでを、チャンネル単位で 1 つの区間にする。
        // トランザクションのロックは rollback で外れるので、DB の失敗の後の巻き戻しが後続の役割変更と
        // 前後して、後続の剥奪を覆しうる。セッションのロックは巻き戻しが終わるまで持つ。
        // 区間内の DB 操作はロックと同じ接続で行う（2 本目の接続を待たない）。
        // 権限の判定と拒否の監査（別の接続を使う）は、ロックを取る前と外した後に行う。
        // 拒否の監査も接続を 1 本取るので、チャンネルを読む接続はその前に返しておく。
        let c = {
            let mut tx = begin_tenant_tx(&self.pool, ctx.tenant()).await?;
            let c = self.readable_channel(&mut tx, ctx, id).await?;
            tx.commit().await?;
            c
        };
        if c.kind() == ChannelKind::Dm || !self.check(ctx, Relation::CanManage, id).await? {
            self.deny(ctx, "channel", id, "manage", trace).await;
            return Err(Error::Forbidden(MANAGE_ONLY));
        }
        let announcement = c.announcement;
        let mut lock = store::lock_channel_session(&self.pool, ctx, id).await?;
        let result = self
            .apply_member_role(
                &mut lock,
                ctx,
                id,
                user,
                announcement,
                (admin, poster),
                trace,
            )
            .await;
        lock.release().await;
        match result {
            Err(Error::Forbidden(MANAGE_ONLY)) => {
                // ロックを待つ間に管理権を失っていた。拒否の監査はロックを外してから残す。
                self.deny(ctx, "channel", id, "manage", trace).await;
                return Err(Error::Forbidden(MANAGE_ONLY));
            }
            r => r?,
        }
        self.members(ctx, id).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn apply_member_role(
        &self,
        lock: &mut store::ChannelLock,
        ctx: &AuthContext,
        id: Uuid,
        user: &str,
        announcement: bool,
        roles: (Option<bool>, Option<bool>),
        trace: Option<&str>,
    ) -> Result<(), Error> {
        // テナントの撤去と直列化する（撤去がタプルを回収した後に役割のタプルを書かない・S19）。トランザクションの
        // 外の巻き戻し（タプルの再付与）まで覆うよう、ロックの接続でセッションの共有ロックを持つ。
        // ガードの共有ロックはチャンネルのロックと一緒に lock.release() で外す（外せない・中断されたら接続を閉じる）。
        lock.protect_tenant_lifecycle(ctx.tenant()).await?;
        self.apply_member_role_guarded(lock.conn()?, ctx, id, user, announcement, roles, trace)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn apply_member_role_guarded(
        &self,
        conn: &mut PgConnection,
        ctx: &AuthContext,
        id: Uuid,
        user: &str,
        announcement: bool,
        (admin, poster): (Option<bool>, Option<bool>),
        trace: Option<&str>,
    ) -> Result<(), Error> {
        let mut tx = sqlx::Connection::begin(&mut *conn).await?;
        set_tenant(&mut tx, ctx.tenant()).await?;
        // アーカイブ中は役割も変えない（読み取り専用・解除してから変える）。
        Self::lock_writable(&mut tx, ctx, id).await?;
        // 入力の検証を書込より先に済ませる（途中で失敗して権限だけ変わる状態を作らない）。
        if poster.is_some() && !announcement {
            return Err(Error::Invalid(
                "投稿者を個別に決めるのはアナウンス専用チャンネルだけです".into(),
            ));
        }
        let obj = ctx.ns().channel(&id.to_string());
        let subject = ctx.ns().user(user);
        // ここから先は set_member_role が持つチャンネルのロックの内側（同時に外して管理者 0 人にしない）。
        // 参加の確認は除名と同じロックの内側で行う（除名と並行して権限が復活しないように）。
        if store::member(&mut tx, ctx, id, user).await?.is_none() {
            return Err(Error::Invalid("参加していない利用者です".into()));
        }
        // 操作者自身の管理権もロックの内側で引き直す（待っている間に外されていたら変えない）。
        if !self.check(ctx, Relation::CanManage, id).await? {
            return Err(Error::Forbidden(MANAGE_ONLY));
        }
        // 今の状態を先に読み、変わらない指定は書かない。付与の通信エラーで巻き戻すのは
        // 「今回付けたかもしれない」タプルだけにするため（既に admin の人を admin=true にして
        // 通信エラーになっても、元からある admin を剥がさない＝最後の管理者を失わない）。
        let target = subject.to_string();
        let admin = match admin {
            Some(on) => {
                // 付け外しの要否は生のタプルで、「最後の管理者」は今も管理できる人で数える。
                let has = self.admin_ids(&obj).await?.contains(&target);
                let effective = self.effective_admin_ids(ctx, &obj).await?;
                if !on && has && effective.iter().all(|a| *a == target) {
                    return Err(Error::Forbidden("最後の管理者は外せません"));
                }
                (on != has).then_some(on)
            }
            None => None,
        };
        let poster = match poster {
            Some(on) => {
                let has = self
                    .authz
                    .read_tuples(&obj, Some(Relation::Poster))
                    .await?
                    .iter()
                    .any(|t| t.user == target);
                (on != has).then_some(on)
            }
            None => None,
        };
        audit(
            &mut tx,
            ctx,
            AuditAction::MessagingMemberRole,
            id,
            trace,
            serde_json::json!({ "user": user, "admin": admin, "poster": poster }),
        )
        .await?;
        // 付け外しが途中で失敗したら、変えた分を元に戻して失敗を返す（監査の無い変更を残さない）。
        let mut applied: Vec<(Relation, bool)> = Vec::new();
        let mut failed = None;
        for (flag, rel) in [(admin, Relation::Admin), (poster, Relation::Poster)] {
            let Some(on) = flag else { continue };
            let r = if on {
                self.authz.write_tuple(&subject, rel, &obj).await
            } else {
                self.authz.delete_tuple(&subject, rel, &obj).await
            };
            match r {
                Ok(true) => applied.push((rel, on)),
                Ok(false) => {}
                Err(e) => {
                    // 付与の通信エラーは適用されたか分からないので、剥がす側に倒す（fail-closed・
                    // share_link_redeem と同じ扱い）。剥奪のエラーは権限が残らない方向なので戻さない。
                    if on {
                        applied.push((rel, on));
                    }
                    failed = Some(Error::from(e));
                    break;
                }
            }
        }
        let result = match failed {
            Some(e) => {
                drop(tx);
                Err(e)
            }
            None => tx.commit().await.map_err(Error::from),
        };
        if let Err(e) = result {
            // 巻き戻すのはロックを持っている間だけ。セッションが切れていれば（ロックは外れている）、後続の
            // 役割変更が既に進んでいるかもしれないので、古い判断で戻さずに記録だけ残す。
            if !applied.is_empty() && sqlx::query("SELECT 1").execute(&mut *conn).await.is_err() {
                tracing::error!(
                    channel = %id,
                    "messaging: セッションが切れてロックを失ったため、役割変更を巻き戻さない（監査と食い違う）"
                );
                return Err(e);
            }
            for (rel, on) in applied {
                let undo = if on {
                    self.authz.delete_tuple(&subject, rel, &obj).await
                } else {
                    self.authz.write_tuple(&subject, rel, &obj).await
                };
                if let Err(err) = undo {
                    tracing::error!(error = %err, "messaging: 役割変更の巻き戻しに失敗（タプルが残る）");
                }
            }
            return Err(e);
        }
        Ok(())
    }

    /// 参加者の一覧。
    pub async fn members(&self, ctx: &AuthContext, id: Uuid) -> Result<Vec<MemberView>, Error> {
        let mut tx = begin_tenant_tx(&self.pool, ctx.tenant()).await?;
        let c = self.readable_channel(&mut tx, ctx, id).await?;
        let rows = store::members(&mut tx, ctx, id).await?;
        let ids: Vec<String> = rows.iter().map(|r| r.user_id.clone()).collect();
        let names = store::display_names(&mut tx, ctx, &ids).await?;
        tx.commit().await?;
        let obj = ctx.ns().channel(&id.to_string());
        let admins = if c.kind() == ChannelKind::Dm {
            Vec::new()
        } else {
            self.admin_ids(&obj).await?
        };
        let posters: Vec<String> = if c.announcement {
            self.authz
                .read_tuples(&obj, Some(Relation::Poster))
                .await?
                .into_iter()
                .map(|t| t.user)
                .collect()
        } else {
            Vec::new()
        };
        let active = self.active_users(ctx, &ids).await?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let subject = ctx.ns().user(&r.user_id).to_string();
                MemberView {
                    display_name: names.get(&r.user_id).cloned().unwrap_or_default(),
                    is_admin: admins.contains(&subject),
                    can_post: !c.announcement || posters.contains(&subject),
                    active: active.get(&r.user_id).copied().unwrap_or(false),
                    joined_at: r.visible_from,
                    user_id: r.user_id,
                }
            })
            .collect())
    }

    /// 利用者が組織のメンバーのままか（無効化された人の発言・参加者に「（無効）」を付ける）。
    pub(crate) async fn active_users(
        &self,
        ctx: &AuthContext,
        ids: &[String],
    ) -> Result<std::collections::HashMap<String, bool>, Error> {
        let org = ctx.ns().organization(ctx.org());
        let items: Vec<CheckTuple> = ids
            .iter()
            .map(|u| CheckTuple {
                subject: ctx.ns().user(u),
                relation: Relation::Member,
                object: org.clone(),
            })
            .collect();
        let ok = self
            .authz
            .batch_check(&items, Consistency::MinimizeLatency)
            .await?;
        Ok(ids.iter().cloned().zip(ok).collect())
    }

    /// 通知の受け方を変える。
    pub async fn set_notify(
        &self,
        ctx: &AuthContext,
        id: Uuid,
        level: NotifyLevel,
    ) -> Result<(), Error> {
        let mut tx = begin_tenant_tx(&self.pool, ctx.tenant()).await?;
        self.readable_channel(&mut tx, ctx, id).await?;
        if !store::set_notify(&mut tx, ctx, id, &ctx.principal().id, level).await? {
            return Err(Error::Forbidden("参加していないチャンネルです"));
        }
        tx.commit().await?;
        Ok(())
    }

    /// 一覧の上に固定する・外す（スター・自分だけの設定・参加しているチャンネルだけ）。
    ///
    /// # Errors
    ///
    /// 読めない（`NotFound`）・参加していない（`Forbidden`）・DB の失敗。
    pub async fn set_starred(
        &self,
        ctx: &AuthContext,
        id: Uuid,
        starred: bool,
    ) -> Result<(), Error> {
        let mut tx = begin_tenant_tx(&self.pool, ctx.tenant()).await?;
        self.readable_channel(&mut tx, ctx, id).await?;
        if !store::set_starred(&mut tx, ctx, id, &ctx.principal().id, starred).await? {
            return Err(Error::Forbidden("参加していないチャンネルです"));
        }
        tx.commit().await?;
        Ok(())
    }

    /// DM を一覧から隠す（新しい発言が来たら戻る）。
    pub async fn hide_dm(&self, ctx: &AuthContext, id: Uuid) -> Result<(), Error> {
        let mut tx = begin_tenant_tx(&self.pool, ctx.tenant()).await?;
        let c = self.readable_channel(&mut tx, ctx, id).await?;
        if c.kind() != ChannelKind::Dm {
            return Err(Error::Invalid("非表示にできるのは DM だけです".into()));
        }
        store::set_hidden(&mut tx, ctx, id, &ctx.principal().id, true).await?;
        tx.commit().await?;
        Ok(())
    }

    /// 既読位置を進める。
    pub async fn mark_read(
        &self,
        ctx: &AuthContext,
        id: Uuid,
        at: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), Error> {
        let mut tx = begin_tenant_tx(&self.pool, ctx.tenant()).await?;
        self.readable_channel(&mut tx, ctx, id).await?;
        let me = ctx.principal().id.clone();
        if store::member(&mut tx, ctx, id, &me).await?.is_some() {
            let at = at.min(chrono::Utc::now());
            store::mark_read(&mut tx, ctx, id, &me, at).await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
