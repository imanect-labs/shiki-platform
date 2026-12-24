//! 発言の操作（投稿・編集・削除・スレッド・リアクション・既読・検索・メンション通知）。
//!
//! 読取はすべて [`store_message::fetch_messages`]（参加前の発言の境界・PIT-63）を通り、
//! 書込の前後で FGA を判定する。メンションの宛先は「チャンネルの参加者」に限る
//! （非公開チャンネルの存在と中身を参加していない人に漏らさない）。

use authz::{AuthContext, CheckTuple, Consistency, Relation};
use chat::model::{ContentBlock, Mention};
use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use std::collections::{HashMap, HashSet};
use storage::audit::{record_on, AuditAction, AuditEntry, Chain, Decision};
use storage::db_tenant::begin_tenant_tx;
use uuid::Uuid;

use crate::model::{file_ids, normalize_blocks, plain_text, validate_blocks};
use crate::pubsub::Signal;
use crate::store::{self, ChannelRow};
use crate::store_message::{self as sm, InsertMessage, MessageFilter, MessageRow};
use crate::{
    AuthorKind, AuthorView, ChannelKind, Error, FileView, MentionNotice, MessageState, MessageView,
    MessagingService, NewMessage, NotifyLevel, SearchHit,
};

/// 検索語の最小・最大文字数。
const MIN_QUERY_CHARS: usize = 1;
const MAX_QUERY_CHARS: usize = 200;

impl MessagingService {
    /// 最上位の発言（新しい順・`before` より前）。`before` に発言 id を添えると `(created_at, id)` の境界にする。
    pub async fn list_messages(
        &self,
        ctx: &AuthContext,
        channel: Uuid,
        before: Option<(DateTime<Utc>, Option<Uuid>)>,
        limit: i64,
    ) -> Result<Vec<MessageView>, Error> {
        let mut tx = begin_tenant_tx(&self.pool, ctx.tenant()).await?;
        self.readable_channel(&mut tx, ctx, channel).await?;
        let rows = sm::fetch_messages(
            &mut tx,
            ctx,
            &ctx.principal().id,
            MessageFilter::Timeline {
                channel,
                before: before.map(|(at, _)| at),
                before_id: before.and_then(|(_, id)| id),
                limit,
            },
        )
        .await?;
        let parts = self.view_parts(&mut tx, ctx, rows).await?;
        tx.commit().await?;
        self.finish_views(ctx, parts).await
    }

    /// スレッド（親＋返信・古い順）。親が読めなければ返信だけ。
    pub async fn thread(
        &self,
        ctx: &AuthContext,
        channel: Uuid,
        parent: Uuid,
    ) -> Result<Vec<MessageView>, Error> {
        let mut tx = begin_tenant_tx(&self.pool, ctx.tenant()).await?;
        self.readable_channel(&mut tx, ctx, channel).await?;
        let me = ctx.principal().id.clone();
        // 親がこのチャンネルの最上位の発言であることを確かめる（境界は掛けない・存在だけ）。
        let p = sm::peek_message(&mut tx, ctx, parent)
            .await?
            .ok_or(Error::NotFound)?;
        if p.channel_id != channel || p.parent_id.is_some() {
            return Err(Error::NotFound);
        }
        // 親が参加前の発言でも、参加後の返信は読める（親も返信も読めなければ存在を開示しない）。
        let ids = [parent];
        let mut rows =
            sm::fetch_messages(&mut tx, ctx, &me, MessageFilter::Ids { ids: &ids }).await?;
        rows.extend(
            sm::fetch_messages(&mut tx, ctx, &me, MessageFilter::Thread { channel, parent })
                .await?,
        );
        if rows.is_empty() {
            return Err(Error::NotFound);
        }
        let parts = self.view_parts(&mut tx, ctx, rows).await?;
        tx.commit().await?;
        self.finish_views(ctx, parts).await
    }

    /// 1 件（読めなければ NotFound）。
    pub async fn message(&self, ctx: &AuthContext, id: Uuid) -> Result<MessageView, Error> {
        let mut tx = begin_tenant_tx(&self.pool, ctx.tenant()).await?;
        let raw = sm::peek_message(&mut tx, ctx, id)
            .await?
            .ok_or(Error::NotFound)?;
        self.readable_channel(&mut tx, ctx, raw.channel_id).await?;
        let ids = [id];
        let rows = sm::fetch_messages(
            &mut tx,
            ctx,
            &ctx.principal().id,
            MessageFilter::Ids { ids: &ids },
        )
        .await?;
        let parts = self.view_parts(&mut tx, ctx, rows).await?;
        tx.commit().await?;
        self.finish_views(ctx, parts)
            .await?
            .into_iter()
            .next()
            .ok_or(Error::NotFound)
    }

    /// 投稿する。`can_post`（poster ∩ member）が要る。アーカイブ中は投稿できない。
    pub async fn post(
        &self,
        ctx: &AuthContext,
        channel: Uuid,
        input: NewMessage,
        trace: Option<&str>,
    ) -> Result<MessageView, Error> {
        let r = self.post_unaudited(ctx, channel, input, trace).await;
        self.audited(ctx, trace, r).await
    }

    /// [`Self::post`] の本体。拒否は [`Error::Denied`] で返し、監査は接続を返した後に呼び出し側が残す。
    async fn post_unaudited(
        &self,
        ctx: &AuthContext,
        channel: Uuid,
        input: NewMessage,
        trace: Option<&str>,
    ) -> Result<MessageView, Error> {
        validate_blocks(&input.blocks)?;
        let blocks = normalize_blocks(input.blocks);
        let mut tx = begin_tenant_tx(&self.pool, ctx.tenant()).await?;
        let c = self.readable_channel(&mut tx, ctx, channel).await?;
        self.require_post(ctx, &c).await?;
        Self::lock_writable(&mut tx, ctx, channel).await?;
        if let Some(parent) = input.parent_id {
            let p = sm::raw_message(&mut tx, ctx, parent)
                .await?
                .ok_or(Error::NotFound)?;
            if p.channel_id != channel || p.parent_id.is_some() {
                return Err(Error::Invalid(
                    "返信できるのはチャンネルの最上位の発言だけです".into(),
                ));
            }
            let ids = [parent];
            if sm::fetch_messages(
                &mut tx,
                ctx,
                &ctx.principal().id,
                MessageFilter::Ids { ids: &ids },
            )
            .await?
            .is_empty()
            {
                return Err(Error::NotFound);
            }
        }
        let me = ctx.principal().id.clone();
        let id = Uuid::new_v4();
        let text = plain_text(&blocks);
        sm::insert_message(
            &mut tx,
            ctx,
            &InsertMessage {
                id,
                channel_id: channel,
                parent_id: input.parent_id,
                author_kind: AuthorKind::User.as_str(),
                author_id: &me,
                blocks: &blocks,
                search_text: &text,
            },
        )
        .await?;
        let targets = self.resolve_mentions(&mut tx, ctx, &c, &blocks).await?;
        sm::insert_mentions(&mut tx, ctx, id, channel, &targets).await?;
        store::unhide_all(&mut tx, ctx, channel).await?;
        store::mark_read(&mut tx, ctx, channel, &me, Utc::now()).await?;
        audit_message(
            &mut tx,
            ctx,
            AuditAction::MessagingMessagePost,
            id,
            channel,
            trace,
            serde_json::json!({
                "parent": input.parent_id,
                "files": file_ids(&blocks).len(),
                "mentions": targets.len(),
            }),
        )
        .await?;
        tx.commit().await?;
        self.hub
            .publish(ctx.tenant_id(), channel, Signal::Changed)
            .await;
        if let Some(previews) = &self.previews {
            previews.spawn(self, ctx, id, channel, &blocks);
        }
        self.message(ctx, id).await
    }

    /// チャンネルがアーカイブされていないことを、アーカイブ（`set_archived` の UPDATE）と競合する共有ロックで
    /// 確かめ直す。書き込みと同じトランザクションで、書き込みの直前に呼ぶ（読んだ後・生成を待つ間にアーカイブ
    /// されたチャンネルへ、確定前の書き込みが入り込まない・design §4.14 の読み取り専用）。
    pub(crate) async fn lock_writable(
        conn: &mut PgConnection,
        ctx: &AuthContext,
        channel: Uuid,
    ) -> Result<(), Error> {
        let archived: Option<Option<DateTime<Utc>>> = sqlx::query_scalar(
            "SELECT archived_at FROM channel WHERE tenant_id = $1 AND org = $2 AND id = $3 FOR SHARE",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(channel)
        .fetch_optional(conn)
        .await?;
        match archived {
            None => Err(Error::NotFound),
            Some(Some(_)) => Err(Error::Forbidden(
                "アーカイブされたチャンネルは読み取り専用です",
            )),
            Some(None) => Ok(()),
        }
    }

    pub(crate) async fn require_post(
        &self,
        ctx: &AuthContext,
        c: &ChannelRow,
    ) -> Result<(), Error> {
        if c.archived_at.is_some() {
            return Err(Error::Forbidden(
                "アーカイブされたチャンネルは読み取り専用です",
            ));
        }
        if !self.check(ctx, Relation::CanPost, c.id).await? {
            return Err(Self::denied(
                "channel",
                c.id,
                "post",
                "このチャンネルに投稿する権限がありません",
            ));
        }
        Ok(())
    }

    /// メンションの宛先を解決する（参加者だけ・ミュートを除く・自分を除く）。
    ///
    /// - 個人: その人がチャンネルの参加者なら。
    /// - ロール: 参加者のうち、そのロールのメンバー（FGA で展開）。
    /// - `@channel`: admin と投稿者だけが使える（使えなければ宛先にしない）。
    async fn resolve_mentions(
        &self,
        conn: &mut PgConnection,
        ctx: &AuthContext,
        c: &ChannelRow,
        blocks: &[ContentBlock],
    ) -> Result<Vec<(String, &'static str)>, Error> {
        let mentions: Vec<&Mention> = blocks
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Mention { mention } => Some(mention),
                _ => None,
            })
            .collect();
        if mentions.is_empty() {
            return Ok(Vec::new());
        }
        let me = ctx.principal().id.clone();
        // 宛先は参加者に限る（上限なしで全員を引く・id と通知設定だけ）。
        let members: Vec<(String, String)> = store::member_notify(conn, ctx, c.id).await?;
        let notify: HashMap<&str, NotifyLevel> = members
            .iter()
            .map(|(u, n)| (u.as_str(), NotifyLevel::parse(n)))
            .collect();
        let mut out: Vec<(String, &'static str)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut push = |user: &str, via: &'static str, out: &mut Vec<(String, &'static str)>| {
            if user != me
                && notify.get(user).is_some_and(|n| *n != NotifyLevel::None)
                && seen.insert(user.to_string())
            {
                out.push((user.to_string(), via));
            }
        };
        for m in &mentions {
            if let Mention::User { user_id } = m {
                push(user_id, "user", &mut out);
            }
        }
        for m in &mentions {
            let Mention::Role { role_id } = m else {
                continue;
            };
            if authz::validate_local_id(role_id).is_err() {
                continue;
            }
            let role = ctx.ns().role(role_id);
            let items: Vec<CheckTuple> = members
                .iter()
                .map(|u| CheckTuple {
                    subject: ctx.ns().user(&u.0),
                    relation: Relation::Member,
                    object: role.clone(),
                })
                .collect();
            let ok = self
                .authz
                .batch_check(&items, Consistency::MinimizeLatency)
                .await?;
            for (u, ok) in members.iter().zip(ok) {
                if ok {
                    push(&u.0, "role", &mut out);
                }
            }
        }
        // `@channel` は admin と投稿者だけが使える。投稿には can_post（poster ∩ member）が要り、
        // アナウンス専用チャンネルの poster は個別指定なので、投稿できた時点で条件を満たす。
        // エージェントの発言（呼んだ人の名義）からは @channel を広げない。
        if mentions.iter().any(|m| matches!(m, Mention::Channel))
            && c.kind() != ChannelKind::Dm
            && (self.check(ctx, Relation::CanPost, c.id).await?
                || self.check(ctx, Relation::CanManage, c.id).await?)
        {
            for u in &members {
                push(&u.0, "channel", &mut out);
            }
        }
        Ok(out)
    }

    /// 編集する（本人だけ・期限なし）。前の本文は管理者閲覧の手続でだけ読める改訂として残す。
    pub async fn edit(
        &self,
        ctx: &AuthContext,
        id: Uuid,
        blocks: Vec<ContentBlock>,
        trace: Option<&str>,
    ) -> Result<MessageView, Error> {
        let r = self.edit_unaudited(ctx, id, blocks, trace).await;
        self.audited(ctx, trace, r).await
    }

    /// [`Self::edit`] の本体。拒否は [`Error::Denied`] で返し、監査は接続を返した後に呼び出し側が残す。
    async fn edit_unaudited(
        &self,
        ctx: &AuthContext,
        id: Uuid,
        blocks: Vec<ContentBlock>,
        trace: Option<&str>,
    ) -> Result<MessageView, Error> {
        validate_blocks(&blocks)?;
        let blocks = normalize_blocks(blocks);
        let mut tx = begin_tenant_tx(&self.pool, ctx.tenant()).await?;
        let raw = sm::raw_message(&mut tx, ctx, id)
            .await?
            .ok_or(Error::NotFound)?;
        let c = self.readable_channel(&mut tx, ctx, raw.channel_id).await?;
        self.require_visible(&mut tx, ctx, id).await?;
        if raw.author_kind != AuthorKind::User.as_str() || raw.author_id != ctx.principal().id {
            return Err(Self::denied(
                "message",
                id,
                "edit",
                "編集できるのは本人だけです",
            ));
        }
        if raw.deleted_at.is_some() || raw.expired_at.is_some() {
            return Err(Error::Forbidden("削除された発言は編集できません"));
        }
        // 投稿権を失った人（退出・アナウンスの投稿者から外れた）は過去の発言も書き換えられない。
        // アーカイブ中も require_post が拒否する（読み取り専用）。
        self.require_post(ctx, &c).await?;
        let text = plain_text(&blocks);
        Self::lock_writable(&mut tx, ctx, raw.channel_id).await?;
        sm::edit_message(&mut tx, ctx, &raw, &blocks, &text).await?;
        audit_message(
            &mut tx,
            ctx,
            AuditAction::MessagingMessageEdit,
            id,
            raw.channel_id,
            trace,
            serde_json::json!({}),
        )
        .await?;
        tx.commit().await?;
        self.hub
            .publish(ctx.tenant_id(), raw.channel_id, Signal::Changed)
            .await;
        if let Some(previews) = &self.previews {
            previews.spawn(self, ctx, id, raw.channel_id, &blocks);
        }
        self.message(ctx, id).await
    }

    /// 削除する（本人とチャンネルの admin）。論理削除で、返信は残す。
    pub async fn delete(
        &self,
        ctx: &AuthContext,
        id: Uuid,
        trace: Option<&str>,
    ) -> Result<(), Error> {
        let r = self.delete_unaudited(ctx, id, trace).await;
        self.audited(ctx, trace, r).await
    }

    /// [`Self::delete`] の本体。拒否は [`Error::Denied`] で返し、監査は接続を返した後に呼び出し側が残す。
    async fn delete_unaudited(
        &self,
        ctx: &AuthContext,
        id: Uuid,
        trace: Option<&str>,
    ) -> Result<(), Error> {
        let mut tx = begin_tenant_tx(&self.pool, ctx.tenant()).await?;
        let raw = sm::raw_message(&mut tx, ctx, id)
            .await?
            .ok_or(Error::NotFound)?;
        let c = self.readable_channel(&mut tx, ctx, raw.channel_id).await?;
        self.require_visible(&mut tx, ctx, id).await?;
        let own = raw.author_id == ctx.principal().id;
        let admin = c.kind() != ChannelKind::Dm
            && self.check(ctx, Relation::CanManage, raw.channel_id).await?;
        if !own && !admin {
            return Err(Self::denied(
                "message",
                id,
                "delete",
                "削除できるのは本人とチャンネルの管理者だけです",
            ));
        }
        if c.archived_at.is_some() {
            return Err(Error::Forbidden(
                "アーカイブされたチャンネルは読み取り専用です",
            ));
        }
        if raw.deleted_at.is_some() || raw.expired_at.is_some() {
            return Ok(());
        }
        Self::lock_writable(&mut tx, ctx, raw.channel_id).await?;
        sm::delete_message(&mut tx, ctx, &raw).await?;
        audit_message(
            &mut tx,
            ctx,
            AuditAction::MessagingMessageDelete,
            id,
            raw.channel_id,
            trace,
            serde_json::json!({ "by_admin": !own }),
        )
        .await?;
        tx.commit().await?;
        self.hub
            .publish(ctx.tenant_id(), raw.channel_id, Signal::Changed)
            .await;
        Ok(())
    }

    /// 境界の内側の発言か（参加前の発言に書込で触らせない）。
    pub(crate) async fn require_visible(
        &self,
        conn: &mut PgConnection,
        ctx: &AuthContext,
        id: Uuid,
    ) -> Result<(), Error> {
        let ids = [id];
        if sm::fetch_messages(
            conn,
            ctx,
            &ctx.principal().id,
            MessageFilter::Ids { ids: &ids },
        )
        .await?
        .is_empty()
        {
            return Err(Error::NotFound);
        }
        Ok(())
    }

    /// リアクションを付ける／外す（Unicode 絵文字だけ・投稿できる人だけ）。
    pub async fn react(
        &self,
        ctx: &AuthContext,
        id: Uuid,
        emoji: &str,
        on: bool,
        trace: Option<&str>,
    ) -> Result<MessageView, Error> {
        let r = self.react_unaudited(ctx, id, emoji, on, trace).await;
        self.audited(ctx, trace, r).await
    }

    /// [`Self::react`] の本体。拒否は [`Error::Denied`] で返し、監査は接続を返した後に呼び出し側が残す。
    async fn react_unaudited(
        &self,
        ctx: &AuthContext,
        id: Uuid,
        emoji: &str,
        on: bool,
        _trace: Option<&str>,
    ) -> Result<MessageView, Error> {
        if !is_emoji(emoji) {
            return Err(Error::Invalid("リアクションは絵文字 1 つだけです".into()));
        }
        let mut tx = begin_tenant_tx(&self.pool, ctx.tenant()).await?;
        let raw = sm::raw_message(&mut tx, ctx, id)
            .await?
            .ok_or(Error::NotFound)?;
        let c = self.readable_channel(&mut tx, ctx, raw.channel_id).await?;
        self.require_visible(&mut tx, ctx, id).await?;
        self.require_post(ctx, &c).await?;
        if raw.deleted_at.is_some() || raw.expired_at.is_some() {
            return Err(Error::Forbidden("削除された発言にはリアクションできません"));
        }
        Self::lock_writable(&mut tx, ctx, raw.channel_id).await?;
        sm::set_reaction(&mut tx, ctx, id, &ctx.principal().id, emoji, on).await?;
        tx.commit().await?;
        self.hub
            .publish(ctx.tenant_id(), raw.channel_id, Signal::Changed)
            .await;
        self.message(ctx, id).await
    }

    /// 発言を検索する（二段 authz・Task 14.7）。
    ///
    /// - **pre-filter**: 検索者が member のチャンネル（FGA の list_objects）に絞る。速度のための絞り込み。
    /// - **post-filter**: 結果の `channel_id` ごとに `can_read` を引き直し、参加前の発言の境界を
    ///   [`sm::fetch_messages`] で掛ける。pre-filter が壊れても post-filter だけで権限が守られる。
    /// - 索引（`search_text`）にはメンバーシップを焼き込まない（PIT-64）。
    pub async fn search(
        &self,
        ctx: &AuthContext,
        query: &str,
        limit: i64,
        trace: Option<&str>,
    ) -> Result<Vec<SearchHit>, Error> {
        self.require_member(ctx).await?;
        let q = query.trim();
        let n = q.chars().count();
        if !(MIN_QUERY_CHARS..=MAX_QUERY_CHARS).contains(&n) {
            return Err(Error::Invalid("検索語は 1〜200 文字です".into()));
        }
        let channels = self.prefilter_channels(ctx).await?;
        self.search_in(ctx, q, &channels, limit, trace).await
    }

    /// pre-filter: 検索者が参加しているチャンネル（`channel_member` の写し）。
    ///
    /// 速度のための絞り込みで権限の正本ではない（正本は post-filter の FGA）。FGA の list_objects は
    /// 応答件数に上限があり、超えた分が黙って消えるので使わない。
    pub(crate) async fn prefilter_channels(&self, ctx: &AuthContext) -> Result<Vec<Uuid>, Error> {
        let mut tx = begin_tenant_tx(&self.pool, ctx.tenant()).await?;
        let ids = store::my_channel_ids(&mut tx, ctx, &ctx.principal().id).await?;
        tx.commit().await?;
        Ok(ids)
    }

    /// 検索の本体（pre-filter の結果を受け取り、post-filter を掛ける）。
    ///
    /// テストで pre-filter を壊した（全チャンネルを渡した）ときも、ここだけで権限を守る。
    pub async fn search_in(
        &self,
        ctx: &AuthContext,
        query: &str,
        prefilter: &[Uuid],
        limit: i64,
        trace: Option<&str>,
    ) -> Result<Vec<SearchHit>, Error> {
        self.require_member(ctx).await?;
        let pattern = format!("%{}%", storage::directory::escape_like(query));
        let mut tx = begin_tenant_tx(&self.pool, ctx.tenant()).await?;
        let me = ctx.principal().id.clone();
        let rows = sm::fetch_messages(
            &mut tx,
            ctx,
            &me,
            MessageFilter::Search {
                channels: prefilter,
                pattern: &pattern,
                limit: limit.clamp(1, 100) * 2,
            },
        )
        .await?;
        // post-filter: 結果に現れたチャンネルごとに can_read を引き直す（正本は FGA）。
        let mut channel_ids: Vec<Uuid> = rows.iter().map(|r| r.channel_id).collect();
        channel_ids.sort();
        channel_ids.dedup();
        let items: Vec<CheckTuple> = channel_ids
            .iter()
            .map(|c| CheckTuple {
                subject: ctx.subject(),
                // 検索の対象は「参加しているチャンネルと自分の DM」なので member で引き直す
                // （公開チャンネルを退出した人は org_reader で読めても検索には出さない）。
                relation: Relation::Member,
                object: ctx.ns().channel(&c.to_string()),
            })
            .collect();
        let ok = self
            .authz
            .batch_check(&items, Consistency::HigherConsistency)
            .await?;
        let readable: HashSet<Uuid> = channel_ids
            .iter()
            .zip(ok)
            .filter_map(|(c, ok)| ok.then_some(*c))
            .collect();
        let mut channels: HashMap<Uuid, ChannelRow> = HashMap::new();
        for c in &readable {
            if let Some(row) = store::channel(&mut tx, ctx, *c).await? {
                channels.insert(*c, row);
            }
        }
        let rows: Vec<MessageRow> = rows
            .into_iter()
            .filter(|r| readable.contains(&r.channel_id))
            .take(usize::try_from(limit.clamp(1, 100)).unwrap_or(100))
            .collect();
        let parts = self.view_parts(&mut tx, ctx, rows).await?;
        let names = store::display_names(
            &mut tx,
            ctx,
            &channels
                .values()
                .filter_map(|c| c.dm_peer(&me))
                .collect::<Vec<_>>(),
        )
        .await?;
        record_on(
            &mut tx,
            ctx,
            AuditEntry {
                action: AuditAction::MessagingSearch,
                object_type: "channel_message",
                object_id: "",
                decision: Decision::Allow,
                trace_id: trace,
                metadata: serde_json::json!({ "hits": parts.rows.len() }),
            },
            Chain::No,
        )
        .await?;
        tx.commit().await?;
        let views = self.finish_views(ctx, parts).await?;
        Ok(views
            .into_iter()
            .filter_map(|m| {
                let c = channels.get(&m.channel_id)?;
                let name = c.name.clone().unwrap_or_else(|| {
                    c.dm_peer(&me).map_or_else(
                        || crate::DEFAULT_AGENT_NAME.to_string(),
                        |p| names.get(&p).cloned().unwrap_or(p),
                    )
                });
                Some(SearchHit {
                    channel_id: c.id,
                    channel_name: name,
                    channel_kind: c.kind(),
                    message: m,
                })
            })
            .collect())
    }

    /// 自分あてのメンション（読めなくなった発言は出さない）。
    pub async fn mentions(
        &self,
        ctx: &AuthContext,
        unread_only: bool,
    ) -> Result<Vec<MentionNotice>, Error> {
        self.require_member(ctx).await?;
        let me = ctx.principal().id.clone();
        let mut tx = begin_tenant_tx(&self.pool, ctx.tenant()).await?;
        let rows = sm::my_mentions(&mut tx, ctx, &me, unread_only, 50).await?;
        let mut channel_ids: Vec<Uuid> = rows.iter().map(|r| r.1).collect();
        channel_ids.sort();
        channel_ids.dedup();
        let items: Vec<CheckTuple> = channel_ids
            .iter()
            .map(|c| CheckTuple {
                subject: ctx.subject(),
                relation: Relation::CanRead,
                object: ctx.ns().channel(&c.to_string()),
            })
            .collect();
        let ok = self
            .authz
            .batch_check(&items, Consistency::MinimizeLatency)
            .await?;
        let readable: HashSet<Uuid> = channel_ids
            .iter()
            .zip(ok)
            .filter_map(|(c, ok)| ok.then_some(*c))
            .collect();
        let ids: Vec<Uuid> = rows
            .iter()
            .filter(|r| readable.contains(&r.1))
            .map(|r| r.0)
            .collect();
        let msgs = sm::fetch_messages(&mut tx, ctx, &me, MessageFilter::Ids { ids: &ids }).await?;
        let parts = self.view_parts(&mut tx, ctx, msgs).await?;
        let mut names: HashMap<Uuid, String> = HashMap::new();
        for c in &readable {
            if let Some(row) = store::channel(&mut tx, ctx, *c).await? {
                let peer = row.dm_peer(&me);
                let name = match (&row.name, peer) {
                    (Some(n), _) => n.clone(),
                    (None, Some(p)) => store::display_names(&mut tx, ctx, std::slice::from_ref(&p))
                        .await?
                        .remove(&p)
                        .unwrap_or(p),
                    (None, None) => crate::DEFAULT_AGENT_NAME.to_string(),
                };
                names.insert(*c, name);
            }
        }
        let mentioned: Vec<String> = parts
            .rows
            .iter()
            .flat_map(|r| crate::model::mentioned_users(&r.blocks.0))
            .collect();
        let mention_names = store::display_names(&mut tx, ctx, &mentioned).await?;
        tx.commit().await?;
        let views: HashMap<Uuid, MessageView> = self
            .finish_views(ctx, parts)
            .await?
            .into_iter()
            .map(|v| (v.id, v))
            .collect();
        Ok(rows
            .into_iter()
            .filter_map(|(mid, cid, via, read_at, created_at)| {
                let v = views.get(&mid)?;
                if v.state != MessageState::Normal {
                    return None;
                }
                Some(MentionNotice {
                    message_id: mid,
                    channel_id: cid,
                    channel_name: names.get(&cid).cloned().unwrap_or_default(),
                    parent_id: v.parent_id,
                    author: v.author.clone(),
                    excerpt: crate::model::plain_text_named(&v.blocks, &mention_names)
                        .chars()
                        .take(140)
                        .collect(),
                    via,
                    read: read_at.is_some(),
                    created_at,
                })
            })
            .collect())
    }

    pub async fn mark_mentions_read(&self, ctx: &AuthContext, ids: &[Uuid]) -> Result<(), Error> {
        self.require_member(ctx).await?;
        let mut tx = begin_tenant_tx(&self.pool, ctx.tenant()).await?;
        sm::mark_mentions_read(&mut tx, ctx, &ctx.principal().id, ids).await?;
        tx.commit().await?;
        Ok(())
    }

    /// 閲覧者向けの形にするための DB の読み取り（リアクション・書き手の名前・エージェントの名前）。
    /// 接続を持っている間はここまでにし、添付の権限と在籍の判定は [`Self::finish_views`] で
    /// トランザクションを閉じてから行う（StorageService は同じプールから別の接続を取るので、
    /// 接続を持ったまま待つとプールが詰まったときに互いを待つ）。
    pub(crate) async fn view_parts(
        &self,
        conn: &mut PgConnection,
        ctx: &AuthContext,
        rows: Vec<MessageRow>,
    ) -> Result<ViewParts, Error> {
        if rows.is_empty() {
            return Ok(ViewParts::default());
        }
        let me = ctx.principal().id.clone();
        let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
        let reactions = sm::reactions(conn, ctx, &me, &ids).await?;
        let mut authors: Vec<String> = rows.iter().map(|r| r.author_id.clone()).collect();
        authors.sort();
        authors.dedup();
        let names = store::display_names(conn, ctx, &authors).await?;
        let agents = crate::agent_profile::profiles(conn, ctx, &authors).await?;
        Ok(ViewParts {
            rows,
            reactions,
            names,
            agents,
            authors,
        })
    }

    /// 行を閲覧者から見た形にする（file_ref を閲覧者の権限で解決・リアクション・書き手の表示）。
    /// DB の接続を持たずに呼ぶ（[`Self::view_parts`] の後でトランザクションを閉じてから）。
    pub(crate) async fn finish_views(
        &self,
        ctx: &AuthContext,
        parts: ViewParts,
    ) -> Result<Vec<MessageView>, Error> {
        let ViewParts {
            rows,
            mut reactions,
            names,
            agents,
            authors,
        } = parts;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let active = self.active_users(ctx, &authors).await?;
        let all_files: Vec<Uuid> = rows
            .iter()
            .flat_map(|r| file_ids(&r.blocks.0).into_iter().map(|(_, id)| id))
            .collect();
        let readable = if all_files.is_empty() {
            HashMap::new()
        } else {
            self.files.readable(ctx, &all_files).await
        };
        Ok(rows
            .into_iter()
            .map(|r| {
                let kind = AuthorKind::parse(&r.author_kind);
                let owner = names.get(&r.author_id).cloned().unwrap_or_default();
                let author = match kind {
                    AuthorKind::User => AuthorView {
                        kind,
                        user_id: r.author_id.clone(),
                        display_name: owner,
                        owner_name: None,
                        has_icon: false,
                        active: active.get(&r.author_id).copied().unwrap_or(false),
                    },
                    AuthorKind::Assistant => {
                        let profile = agents.get(&r.author_id);
                        AuthorView {
                            kind,
                            user_id: r.author_id.clone(),
                            display_name: profile.map_or_else(
                                || crate::DEFAULT_AGENT_NAME.to_string(),
                                |p| p.name.clone(),
                            ),
                            owner_name: Some(owner),
                            has_icon: profile.is_some_and(|p| p.has_icon),
                            active: active.get(&r.author_id).copied().unwrap_or(false),
                        }
                    }
                };
                let mut blocks = r.blocks.0;
                let mut files = Vec::new();
                for (i, node) in file_ids(&blocks) {
                    if let Some(meta) = readable.get(&node) {
                        files.push(FileView {
                            block_index: i,
                            available: true,
                            node_id: Some(node.to_string()),
                            name: Some(meta.name.clone()),
                            size_bytes: meta.size_bytes,
                            content_type: meta.content_type.clone(),
                        });
                    } else {
                        // 読めない添付は node_id も伏せる（「参照できない添付」・メタデータを漏らさない）。
                        blocks[i] = ContentBlock::FileRef {
                            node_id: String::new(),
                            name: String::new(),
                        };
                        files.push(FileView {
                            block_index: i,
                            available: false,
                            node_id: None,
                            name: None,
                            size_bytes: None,
                            content_type: None,
                        });
                    }
                }
                let state = if r.expired_at.is_some() {
                    MessageState::Expired
                } else if r.deleted_at.is_some() {
                    MessageState::Deleted
                } else {
                    MessageState::Normal
                };
                MessageView {
                    id: r.id,
                    channel_id: r.channel_id,
                    parent_id: r.parent_id,
                    author,
                    blocks,
                    files,
                    reactions: reactions.remove(&r.id).unwrap_or_default(),
                    link_previews: r.link_previews.0,
                    reply_count: r.reply_count,
                    last_reply_at: r.last_reply_at,
                    state,
                    edited: r.edited_at.is_some() && state == MessageState::Normal,
                    pinned: r.pinned_at.is_some() && state == MessageState::Normal,
                    created_at: r.created_at,
                    updated_at: r.updated_at,
                }
            })
            .collect())
    }
}

/// 発言の監査（チェーンに入れる）。本文は載せない。
pub(crate) async fn audit_message(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    action: AuditAction,
    id: Uuid,
    channel: Uuid,
    trace: Option<&str>,
    mut metadata: serde_json::Value,
) -> Result<(), Error> {
    if let Some(obj) = metadata.as_object_mut() {
        obj.insert("channel_id".into(), serde_json::json!(channel));
    }
    record_on(
        conn,
        ctx,
        AuditEntry {
            action,
            object_type: "channel_message",
            object_id: &id.to_string(),
            decision: Decision::Allow,
            trace_id: trace,
            metadata,
        },
        Chain::Yes,
    )
    .await?;
    Ok(())
}

/// Unicode 絵文字 1 つ（結合・異体字セレクタ・肌色・ZWJ 列を含む）か。
#[must_use]
pub fn is_emoji(s: &str) -> bool {
    let n = s.chars().count();
    if n == 0 || n > 16 || s.len() > 64 {
        return false;
    }
    let mut has_pictograph = false;
    for c in s.chars() {
        let u = c as u32;
        let pictograph = matches!(u,
            0x1F000..=0x1FAFF | 0x2600..=0x27BF | 0x2B00..=0x2BFF | 0x2300..=0x23FF
            | 0x2190..=0x21FF | 0x3030 | 0x303D | 0x3297 | 0x3299 | 0x00A9 | 0x00AE | 0x203C
            | 0x2049 | 0x2122 | 0x2139 | 0x24C2 | 0x25AA..=0x25FE);
        let modifier = matches!(u,
            0x200D | 0xFE0E | 0xFE0F | 0x20E3 | 0x1F3FB..=0x1F3FF | 0xE0020..=0xE007F
            | 0x0030..=0x0039 | 0x0023 | 0x002A);
        if !(pictograph || modifier) {
            return false;
        }
        has_pictograph |= pictograph;
    }
    has_pictograph
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emoji_only() {
        for ok in ["👍", "🎉", "❤️", "👍🏽", "👨‍👩‍👧", "✅", "🇯🇵"] {
            assert!(is_emoji(ok), "{ok}");
        }
        for ng in ["", "a", "いいね", ":+1:", "<script>", "1", "👍 a"] {
            assert!(!is_emoji(ng), "{ng}");
        }
    }
}

/// [`MessagingService::view_parts`] で読んだ、閲覧者向けの形にする前の材料。
#[derive(Default)]
pub(crate) struct ViewParts {
    rows: Vec<MessageRow>,
    reactions: HashMap<Uuid, Vec<crate::model::ReactionView>>,
    names: HashMap<String, String>,
    agents: HashMap<String, crate::agent_profile::ProfileRow>,
    authors: Vec<String>,
}
