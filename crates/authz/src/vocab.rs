//! 認可語彙の単一ソース（Single Source of Truth）。
//!
//! OpenFGA の relation 名・object type 名をここの enum でのみ定義する。
//! Rust enum が正本であり、`#[derive(TS)]` で TypeScript 型を生成して
//! フロント/ミニアプリ側も同じ閉じた集合を共有する（docs/design.md §4.1）。
//!
//! Phase 0 は骨格のみ（organization/role/user, member/parent）。
//! Phase 1（ストレージ）で folder/file と owner/editor/viewer を追加した。
//! 後続フェーズで thread/doc_chunk 等を追加する。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// ReBAC の relation 名。OpenFGA タプル `object#relation@subject` の `relation`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum Relation {
    /// あるオブジェクトのメンバー（例: ロール/組織のメンバー）。
    Member,
    /// 親オブジェクトへの継承関係（例: file → folder）。
    Parent,
    /// オブジェクトの所有者（例: ファイル/フォルダの作成者）。editor/viewer を含意する。
    Owner,
    /// 編集権限（読み＋書き）。owner と親からの継承を含意する。
    Editor,
    /// コメント権限（閲覧＋コメント）。editor を含意し viewer を含意する（thread 共有語彙・#37）。
    Commenter,
    /// 閲覧権限（読み取り）。editor と親からの継承を含意する。
    Viewer,
    /// テーブルへのレコードの追加だけ（data_table・D-113）。editor が含意し、**viewer は含意しない**
    /// （追加だけの人に他人のレコードを見せない）。読めるのは自分が作ったレコードだけで、行述語との積で
    /// 絞る（crates/data の `table_access`）。書き換え・削除・状態を進める・一括取込には editor が要る。
    Submitter,
    /// 共有リンク（パスワード redeem）由来の閲覧権限（per-user・#366）。`viewer` が含意する。
    /// 明示共有の `viewer` とタプルの出自を分け、リンク失効時の reconcile が明示共有を誤剥奪しない
    /// ようにするための専用 relation（editor_via_link と対）。付与は redeem 経路でのみ書かれる。
    ViewerViaLink,
    /// 共有リンク（パスワード redeem）由来の編集権限（per-user・#366）。`editor` が含意する。
    EditorViaLink,
    /// シークレットの利用権限（解決して使える・平文の読み返しではない・Task 10.9）。owner が含意する。
    CanUse,
    /// 組織管理者（管理コンソール・管理 API を使える）。**閲覧権を含意しない**（PIT-65）。
    Admin,
    /// 監査閲覧者（組織の監査ログを検索・書き出しできる・#634）。admin とは独立で、互いに
    /// 含意しない（管理者でない監査担当者を置ける）。閲覧権にも連鎖しない（PIT-65）。
    AuditViewer,
    /// 公開チャンネルの組織読者（`org_reader@organization#member`・Task 14.2）。公開チャンネルの
    /// 作成時だけ書かれ、参加していない組織メンバーにも閲覧・参加を許す。非公開と DM には書かない。
    OrgReader,
    /// チャンネルの投稿者（Task 14.2）。通常は `poster@channel#member`、アナウンス専用は個別の user。
    Poster,
    /// チャンネルを読める（`member or org_reader`・Task 14.2）。
    CanRead,
    /// 公開チャンネルに参加できる（`org_reader`・Task 14.2）。
    CanJoin,
    /// チャンネルへ投稿できる（`poster and member`・退出で失う・Task 14.2）。
    CanPost,
    /// チャンネルを管理できる（`admin`・org 管理者から継承しない・Task 14.2）。
    CanManage,
}

impl Relation {
    /// OpenFGA に送出する文字列表現。
    pub const fn as_str(self) -> &'static str {
        match self {
            Relation::Member => "member",
            Relation::Parent => "parent",
            Relation::Owner => "owner",
            Relation::Editor => "editor",
            Relation::Commenter => "commenter",
            Relation::Viewer => "viewer",
            Relation::Submitter => "submitter",
            Relation::ViewerViaLink => "viewer_via_link",
            Relation::EditorViaLink => "editor_via_link",
            Relation::CanUse => "can_use",
            Relation::Admin => "admin",
            Relation::AuditViewer => "audit_viewer",
            Relation::OrgReader => "org_reader",
            Relation::Poster => "poster",
            Relation::CanRead => "can_read",
            Relation::CanJoin => "can_join",
            Relation::CanPost => "can_post",
            Relation::CanManage => "can_manage",
        }
    }

    /// OpenFGA から読み戻した relation 文字列を閉じた集合へ写す（未知は `None`）。
    ///
    /// 共有相手一覧（Read API）で受け取る生の relation 名を型へ戻すのに使う。
    /// 閉じた語彙の外（タイポ・将来語彙）はフェイルクローズで `None`。
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "member" => Some(Relation::Member),
            "parent" => Some(Relation::Parent),
            "owner" => Some(Relation::Owner),
            "editor" => Some(Relation::Editor),
            "commenter" => Some(Relation::Commenter),
            "viewer" => Some(Relation::Viewer),
            "submitter" => Some(Relation::Submitter),
            "viewer_via_link" => Some(Relation::ViewerViaLink),
            "editor_via_link" => Some(Relation::EditorViaLink),
            "can_use" => Some(Relation::CanUse),
            "admin" => Some(Relation::Admin),
            "audit_viewer" => Some(Relation::AuditViewer),
            "org_reader" => Some(Relation::OrgReader),
            "poster" => Some(Relation::Poster),
            "can_read" => Some(Relation::CanRead),
            "can_join" => Some(Relation::CanJoin),
            "can_post" => Some(Relation::CanPost),
            "can_manage" => Some(Relation::CanManage),
            _ => None,
        }
    }
}

impl std::fmt::Display for Relation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// ReBAC の object type 名。OpenFGA オブジェクト識別子 `type:id` の `type`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ObjectType {
    Organization,
    /// テナント内のメンバーシップ集合。階層は親ロールが子ロールを含む（上方向ロールアップ）。
    Role,
    User,
    /// ストレージのフォルダ（ツリーの内部ノード・継承の親）。
    Folder,
    /// ストレージのファイル（ツリーの葉・認可の最小オブジェクト）。
    File,
    /// チャットスレッド（会話。viewer/commenter/editor で ReBAC 共有・#37）。
    Thread,
    /// 共有可能アーティファクト（バージョン付き JSON 本文の共通枠・Task 6.1）。
    /// prompt template / UI スペック / ミニアプリ / ワークフロー IR / skill / script が乗る。
    Artifact,
    /// シークレット（write-only/use-only・owner/can_use で ReBAC・Task 10.9）。
    Secret,
    /// ワークフロープリンシパル（schedule/event run の実行主体・subject 専用型・Task 10.4a）。
    Workflow,
    /// ミニアプリ・サービス identity（B2 自動化の実行主体・subject 専用型・Task 9.6）。
    /// workflow と同型で自身の relation は持たず、data_table の owner/editor/viewer の
    /// subject として所有テーブルに束縛される（越境は per-call OpenFGA で拒否）。
    MiniApp,
    /// 構造化データのテーブル（第1層 ReBAC・viewer/editor/owner・Task 9.2）。
    /// 行レベルの可視性は Task 9.3 のクエリ時述語（ABAC）が担い、ここはテーブル単位のみ。
    DataTable,
    /// 構造化データの**個別共有された行**（Task 9.3）。
    /// 全行をタプルにしない原則の唯一の例外で、明示共有した行だけがスパースに載る
    /// （タプル数は共有件数に比例・design §4.10）。
    DataRecord,
    /// 職員間メッセージのチャンネル（公開／非公開／DM・Task 14.2・design §4.14）。
    Channel,
}

impl ObjectType {
    /// OpenFGA に送出する文字列表現。
    pub const fn as_str(self) -> &'static str {
        match self {
            ObjectType::Organization => "organization",
            ObjectType::Role => "role",
            ObjectType::User => "user",
            ObjectType::Folder => "folder",
            ObjectType::File => "file",
            ObjectType::Thread => "thread",
            ObjectType::Artifact => "artifact",
            ObjectType::Secret => "secret",
            ObjectType::Workflow => "workflow",
            ObjectType::MiniApp => "miniapp",
            ObjectType::DataTable => "data_table",
            ObjectType::DataRecord => "data_record",
            ObjectType::Channel => "channel",
        }
    }
}

impl std::fmt::Display for ObjectType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relation_str_roundtrip() {
        assert_eq!(Relation::Member.as_str(), "member");
        assert_eq!(Relation::Parent.as_str(), "parent");
        assert_eq!(Relation::Owner.as_str(), "owner");
        assert_eq!(Relation::Editor.as_str(), "editor");
        assert_eq!(Relation::Viewer.as_str(), "viewer");
        assert_eq!(Relation::Admin.as_str(), "admin");
        assert_eq!(Relation::parse("admin"), Some(Relation::Admin));
        assert_eq!(Relation::AuditViewer.as_str(), "audit_viewer");
        assert_eq!(Relation::parse("audit_viewer"), Some(Relation::AuditViewer));
        assert_eq!(Relation::Submitter.as_str(), "submitter");
        assert_eq!(Relation::parse("submitter"), Some(Relation::Submitter));
        assert_eq!(
            serde_json::to_string(&Relation::Submitter).unwrap(),
            "\"submitter\""
        );
    }

    #[test]
    fn channel_vocab_roundtrips() {
        // channel 型の語彙（Task 14.2）は as_str と parse が往復する。
        for r in [
            Relation::OrgReader,
            Relation::Poster,
            Relation::CanRead,
            Relation::CanJoin,
            Relation::CanPost,
            Relation::CanManage,
        ] {
            assert_eq!(Relation::parse(r.as_str()), Some(r));
        }
        assert_eq!(ObjectType::Channel.as_str(), "channel");
    }

    #[test]
    fn object_type_str() {
        assert_eq!(ObjectType::Organization.as_str(), "organization");
        assert_eq!(ObjectType::User.as_str(), "user");
    }

    // --- Relation ---

    #[test]
    fn relation_display_matches_as_str() {
        // Display 実装は as_str と一致すること。
        assert_eq!(Relation::Member.to_string(), "member");
        assert_eq!(Relation::Parent.to_string(), "parent");
        assert_eq!(Relation::Member.to_string(), Relation::Member.as_str());
        assert_eq!(Relation::Parent.to_string(), Relation::Parent.as_str());
    }

    #[test]
    fn relation_serialize_snake_case() {
        // serde は snake_case で（OpenFGA 送出語彙と一致）シリアライズすること。
        assert_eq!(
            serde_json::to_string(&Relation::Member).unwrap(),
            "\"member\""
        );
        assert_eq!(
            serde_json::to_string(&Relation::Parent).unwrap(),
            "\"parent\""
        );
    }

    #[test]
    fn relation_deserialize_snake_case() {
        // snake_case 文字列から正しくデシリアライズできること。
        let member: Relation = serde_json::from_str("\"member\"").unwrap();
        let parent: Relation = serde_json::from_str("\"parent\"").unwrap();
        assert_eq!(member, Relation::Member);
        assert_eq!(parent, Relation::Parent);
    }

    #[test]
    fn relation_roundtrip_via_serde() {
        // serialize → deserialize のラウンドトリップで同値に戻ること。
        for r in [Relation::Member, Relation::Parent] {
            let json = serde_json::to_string(&r).unwrap();
            let back: Relation = serde_json::from_str(&json).unwrap();
            assert_eq!(r, back);
        }
    }

    #[test]
    fn relation_deserialize_unknown_fails() {
        // 閉じた集合外の relation はデシリアライズに失敗すること（負例）。
        // owner/editor/commenter/viewer は有効化済みのため、未定義の語で検証する。
        let result: Result<Relation, _> = serde_json::from_str("\"approver\"");
        assert!(result.is_err());
    }

    #[test]
    fn relation_derives_eq_hash_clone() {
        // Copy / PartialEq / Hash 由来の挙動を確認する。
        use std::collections::HashSet;
        let a = Relation::Member;
        let b = a; // Copy
        assert_eq!(a, b);
        assert_ne!(Relation::Member, Relation::Parent);
        let mut set = HashSet::new();
        set.insert(Relation::Member);
        set.insert(Relation::Member);
        set.insert(Relation::Parent);
        assert_eq!(set.len(), 2);
    }

    // --- ObjectType ---

    #[test]
    fn object_type_all_variants_as_str() {
        // 全 variant の文字列表現を確認する。
        assert_eq!(ObjectType::Organization.as_str(), "organization");
        assert_eq!(ObjectType::Role.as_str(), "role");
        assert_eq!(ObjectType::User.as_str(), "user");
        assert_eq!(ObjectType::Folder.as_str(), "folder");
        assert_eq!(ObjectType::File.as_str(), "file");
        assert_eq!(ObjectType::Artifact.as_str(), "artifact");
        assert_eq!(ObjectType::Secret.as_str(), "secret");
        assert_eq!(ObjectType::DataTable.as_str(), "data_table");
        assert_eq!(ObjectType::DataRecord.as_str(), "data_record");
        assert_eq!(Relation::CanUse.as_str(), "can_use");
    }

    #[test]
    fn object_type_display_matches_as_str() {
        // Display 実装は as_str と一致すること。
        for ot in [ObjectType::Organization, ObjectType::Role, ObjectType::User] {
            assert_eq!(ot.to_string(), ot.as_str());
        }
    }

    #[test]
    fn object_type_serialize_snake_case() {
        // serde は snake_case でシリアライズすること。
        assert_eq!(
            serde_json::to_string(&ObjectType::Organization).unwrap(),
            "\"organization\""
        );
        assert_eq!(
            serde_json::to_string(&ObjectType::Role).unwrap(),
            "\"role\""
        );
        assert_eq!(
            serde_json::to_string(&ObjectType::User).unwrap(),
            "\"user\""
        );
    }

    #[test]
    fn object_type_roundtrip_via_serde() {
        // serialize → deserialize のラウンドトリップで同値に戻ること。
        for ot in [ObjectType::Organization, ObjectType::Role, ObjectType::User] {
            let json = serde_json::to_string(&ot).unwrap();
            let back: ObjectType = serde_json::from_str(&json).unwrap();
            assert_eq!(ot, back);
        }
    }

    #[test]
    fn object_type_deserialize_unknown_fails() {
        // 閉じた集合外の object type はデシリアライズに失敗すること（負例）。
        // folder/file/thread は有効化済みのため、未定義の型名で検証する。
        let result: Result<ObjectType, _> = serde_json::from_str("\"doc_chunk\"");
        assert!(result.is_err());
    }

    #[test]
    fn object_type_derives_eq_hash_copy() {
        // Copy / PartialEq / Hash 由来の挙動を確認する。
        use std::collections::HashSet;
        let a = ObjectType::User;
        let b = a; // Copy
        assert_eq!(a, b);
        assert_ne!(ObjectType::User, ObjectType::Organization);
        let mut set = HashSet::new();
        set.insert(ObjectType::User);
        set.insert(ObjectType::User);
        set.insert(ObjectType::Organization);
        set.insert(ObjectType::Role);
        assert_eq!(set.len(), 3);
    }
}
