//! 職員間メッセージ（Phase 14・design §4.14）の OpenAPI 定義。
//!
//! `openapi.rs` の [`ApiDoc`](crate::openapi::ApiDoc) が 1000 行の上限に届くため、メッセージの経路
//! （チャンネル・発言・エージェント・監査担当者の閲覧・資料のチャンネル共有）をここに分け、
//! [`openapi_json`](crate::openapi::openapi_json) で 1 つの仕様に合わせる。スキーマは経路から辿って集まる。

use utoipa::OpenApi;

#[derive(OpenApi)]
#[openapi(paths(
    crate::routes::channel_shares::share_with_channel,
    crate::routes::channel_shares::unshare_from_channel,
    crate::routes::channel_shares::list_channel_shares,
    crate::routes::messaging::list_channels,
    crate::routes::messaging::create_channel,
    crate::routes::messaging::browse_channels,
    crate::routes::messaging::get_channel,
    crate::routes::messaging::update_channel,
    crate::routes::messaging::set_archived,
    crate::routes::messaging::join_channel,
    crate::routes::messaging::list_members,
    crate::routes::messaging::invite_members,
    crate::routes::messaging::remove_member,
    crate::routes::messaging::update_member,
    crate::routes::messaging::set_notify,
    crate::routes::messaging::hide_dm,
    crate::routes::messaging::mark_read,
    crate::routes::messaging::open_dm,
    crate::routes::messaging_messages::list_messages,
    crate::routes::messaging_messages::post_message,
    crate::routes::messaging::set_starred,
    crate::routes::messaging_messages::set_pin,
    crate::routes::messaging_messages::clear_pin,
    crate::routes::messaging_messages::list_pins,
    crate::routes::channel_shares::list_channel_files,
    crate::routes::messaging_messages::invoke_ui_action,
    crate::routes::messaging_messages::get_thread,
    crate::routes::messaging_messages::stream_channel,
    crate::routes::messaging_messages::list_agent_replies,
    crate::routes::messaging_messages::get_message,
    crate::routes::messaging_messages::edit_message,
    crate::routes::messaging_messages::delete_message,
    crate::routes::messaging_messages::react,
    crate::routes::messaging_messages::search,
    crate::routes::messaging_messages::list_mentions,
    crate::routes::messaging_messages::read_mentions,
    crate::routes::messaging_agent::get_profile,
    crate::routes::messaging_agent::put_profile,
    crate::routes::messaging_agent::put_icon,
    crate::routes::messaging_agent::delete_icon,
    crate::routes::messaging_agent::get_icon,
    crate::routes::messaging_agent::publish_reply,
    crate::routes::messaging_agent::dismiss_reply,
    crate::routes::messaging_admin::get_settings,
    crate::routes::messaging_admin::put_settings,
    crate::routes::messaging_admin::audit_channels,
    crate::routes::messaging_admin::audit_messages,
    crate::routes::messaging_admin::audit_export,
    crate::routes::messaging_admin::request_access,
    crate::routes::messaging_admin::list_grants,
    crate::routes::messaging_admin::decide,
    crate::routes::messaging_admin::revoke,
))]
pub struct MessagingApiDoc;
