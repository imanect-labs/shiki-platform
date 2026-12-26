//! 種類の単一定義。1 つの表から、enum・AI に渡すスキーマの説明・1 文にする関数を作る。

use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use utoipa::openapi::schema::{ObjectBuilder, Schema, Type};
use utoipa::openapi::RefOr;
use utoipa::{PartialSchema, ToSchema};

use crate::text::{clean, inner_quotes, is_blank, quoted};

/// 表の 1 行から、スキーマの説明の 1 行を作る。
trait Row {
    /// 人に見せる語。
    fn label(&self) -> &'static str;
    /// `符号（語）: ` に続く説明。
    fn describe(&self) -> String;
}

/// 種類の表から、enum・符号の対応・スキーマを作る。
macro_rules! vocabulary {
    (
        $(#[$meta:meta])*
        $name:ident: $row:ty, $title:literal {
            $($variant:ident = $code:literal => $spec:expr,)+
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $code)] $variant,)+
        }

        impl $name {
            /// 全部の種類（表の順）。
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            /// JSON に書く符号。
            pub const fn code(self) -> &'static str {
                match self { $(Self::$variant => $code,)+ }
            }

            /// 表の行。
            pub const fn spec(self) -> &'static $row {
                match self { $(Self::$variant => const { &$spec },)+ }
            }

            /// 人に見せる語。
            pub fn label(self) -> &'static str {
                Row::label(self.spec())
            }
        }

        impl PartialSchema for $name {
            fn schema() -> RefOr<Schema> {
                let rows = Self::ALL.iter().map(|v| {
                    format!("\n- {}（{}）: {}", v.code(), v.label(), v.spec().describe())
                });
                ObjectBuilder::new()
                    .schema_type(Type::String)
                    .description(Some(std::iter::once($title.to_owned()).chain(rows).collect::<String>()))
                    .enum_values(Some(Self::ALL.iter().map(|v| v.code())))
                    .into()
            }
        }

        impl ToSchema for $name {
            fn name() -> Cow<'static, str> {
                Cow::Borrowed(stringify!($name))
            }
        }
    };
}

/// 語と説明だけの行。
#[derive(Debug, Clone, Copy)]
pub struct Term {
    pub label: &'static str,
    pub note: &'static str,
}

impl Row for Term {
    fn label(&self) -> &'static str {
        self.label
    }

    fn describe(&self) -> String {
        self.note.to_owned()
    }
}

vocabulary! {
    /// 箱の種類。
    NodeKind: Term, "箱の種類。" {
        Person = "person" => Term { label: "人物", note: "個人。" },
        Organization = "organization" => Term {
            label: "組織",
            note: "会社・団体・部署・グループなど、人の集まり。",
        },
        Place = "place" => Term { label: "場所", note: "住所・建物・地域など。" },
        Thing = "thing" => Term { label: "物", note: "品物・口座・契約・書類など。" },
        Other = "other" => Term { label: "その他", note: "上のどれにも当たらないもの。" },
    }
}

vocabulary! {
    /// 線の向き。
    Direction: Term, "線の向き。関係の種類ごとに使える向きが決まっている（kind の説明を見る）。" {
        OneWay = "one_way" => Term { label: "片方向", note: "始点（from）から終点（to）へ。" },
        TwoWay = "two_way" => Term { label: "両方向", note: "互いに同じことをしている。" },
        Undirected = "undirected" => Term { label: "向きなし", note: "向きの無い間柄。" },
    }
}

/// 関係の種類が許す向きと、そのときの文の形: `「始点」{after_from}「終点」{after_to}`。
#[derive(Debug, Clone, Copy)]
pub struct RelationForm {
    pub direction: Direction,
    pub after_from: &'static str,
    pub after_to: &'static str,
}

const fn form(
    direction: Direction,
    after_from: &'static str,
    after_to: &'static str,
) -> RelationForm {
    RelationForm {
        direction,
        after_from,
        after_to,
    }
}

/// 関係の種類の表の 1 行。
#[derive(Debug, Clone, Copy)]
pub struct RelationSpec {
    /// 人に見せる語。
    pub label: &'static str,
    /// 始点の役。
    pub from: &'static str,
    /// 終点の役。
    pub to: &'static str,
    /// 許す向きと文の形（ここに無い向きは検査で断る）。
    pub forms: &'static [RelationForm],
    /// 似た種類との違い。
    pub note: &'static str,
}

impl RelationSpec {
    /// その向きの文の形。許さない向きなら `None`。
    pub fn form(&self, direction: Direction) -> Option<&'static RelationForm> {
        self.forms.iter().find(|f| f.direction == direction)
    }

    /// 許す向きの符号を並べたもの。
    pub(crate) fn directions(&self) -> String {
        let codes: Vec<&str> = self.forms.iter().map(|f| f.direction.code()).collect();
        codes.join("・")
    }
}

impl Row for RelationSpec {
    fn label(&self) -> &'static str {
        self.label
    }

    fn describe(&self) -> String {
        format!(
            "始点={}、終点={}。向き={}。{}",
            self.from,
            self.to,
            self.directions(),
            self.note
        )
    }
}

use Direction::{OneWay, TwoWay, Undirected};

vocabulary! {
    /// 関係の種類。
    RelationKind: RelationSpec,
    "関係の種類。始点（from）と終点（to）の役を取り違えない。1 本の線に関係は 1 つ（2 つあれば線を 2 本にする）。" {
        Spouse = "spouse" => RelationSpec {
            label: "夫婦",
            from: "夫婦の一方",
            to: "もう一方",
            forms: &[form(Undirected, "と", "は夫婦")],
            note: "元夫婦・内縁も含め、違いは text に書く。",
        },
        ParentChild = "parent_child" => RelationSpec {
            label: "親子",
            from: "親",
            to: "子",
            forms: &[form(OneWay, "は", "の親")],
            note: "養親子も含む。祖父母と孫は relative。会社どうしの親子は ownership。",
        },
        Sibling = "sibling" => RelationSpec {
            label: "兄弟姉妹",
            from: "兄弟姉妹の一方",
            to: "もう一方",
            forms: &[form(Undirected, "と", "は兄弟姉妹")],
            note: "義理の兄弟姉妹は relative。",
        },
        Relative = "relative" => RelationSpec {
            label: "その他の親族",
            from: "親族の一方",
            to: "もう一方",
            forms: &[form(Undirected, "と", "は親族")],
            note: "夫婦・親子・兄弟姉妹以外の親族。text には、誰から見た続柄かが分かるように書く（「叔父と甥」ではなく「始点が叔父」）。",
        },
        Acquaintance = "acquaintance" => RelationSpec {
            label: "知人",
            from: "知人の一方",
            to: "もう一方",
            forms: &[form(Undirected, "と", "は知人")],
            note: "友人・同級生・近所など。夫婦・親族は入れない。同じ組織にいるだけなら、それぞれを membership にする。",
        },
        Membership = "membership" => RelationSpec {
            label: "所属",
            from: "属する側",
            to: "組織",
            forms: &[form(OneWay, "は", "に所属")],
            note: "社員・役員・会員・部署など。役職は text に書く。人どうしの上下は hierarchy。",
        },
        Hierarchy = "hierarchy" => RelationSpec {
            label: "上下関係",
            from: "指示する側",
            to: "指示を受ける側",
            forms: &[form(OneWay, "は", "に指示する立場")],
            note: "上司と部下、発注の指揮など。組織に属するだけなら membership、株や資金による支配は ownership。",
        },
        Ownership = "ownership" => RelationSpec {
            label: "所有・出資",
            from: "持つ側・出資した側",
            to: "持たれる物・出資を受けた組織",
            forms: &[form(OneWay, "は", "の所有者または出資者")],
            note: "今持っている状態。渡した出来事は transfer。互いに持ち合うなら線を 2 本にする。",
        },
        Lending = "lending" => RelationSpec {
            label: "貸し借り",
            from: "貸した側",
            to: "借りた側",
            forms: &[form(OneWay, "が", "に貸した")],
            note: "返す約束のある金や物。返済は payment。返す約束が無ければ payment か transfer。",
        },
        Payment = "payment" => RelationSpec {
            label: "支払い",
            from: "支払った側",
            to: "受け取った側",
            forms: &[form(OneWay, "が", "に支払った")],
            note: "代金・報酬・返済・送金など、金が動いたこと。貸した金は lending、出資は ownership。",
        },
        Transfer = "transfer" => RelationSpec {
            label: "譲渡・売買",
            from: "渡した側・売った側",
            to: "受け取った側・買った側",
            forms: &[form(OneWay, "が", "に譲渡または売却した")],
            note: "物や権利が移ったこと。代金の動きは payment。",
        },
        Trade = "trade" => RelationSpec {
            label: "取引",
            from: "取引の一方",
            to: "もう一方",
            forms: &[form(Undirected, "と", "は取引関係")],
            note: "継続した取引や契約の間柄。誰が渡した・払ったかが分かるなら transfer・payment。",
        },
        Introduction = "introduction" => RelationSpec {
            label: "紹介",
            from: "紹介した側",
            to: "引き合わされた本人",
            forms: &[form(OneWay, "が", "を紹介した")],
            note: "「始点が終点を紹介した」と読む。紹介を受けた相手は text に書く。",
        },
        Contact = "contact" => RelationSpec {
            label: "連絡",
            from: "連絡した側",
            to: "連絡を受けた側",
            forms: &[
                form(OneWay, "が", "に連絡した"),
                form(TwoWay, "と", "は互いに連絡した"),
            ],
            note: "電話・メール・面会など。間柄が分かるだけなら acquaintance。",
        },
        Location = "location" => RelationSpec {
            label: "所在",
            from: "そこにいる人・ある物や組織",
            to: "場所",
            forms: &[form(OneWay, "の所在は", "")],
            note: "住所・所在地・保管場所など。持ち主であることは ownership。",
        },
        Other = "other" => RelationSpec {
            label: "その他",
            from: "関係の元になる側（向きが無ければどちらでもよい）",
            to: "関係の先になる側",
            forms: &[
                form(OneWay, "から", "への関係"),
                form(TwoWay, "と", "の互いの関係"),
                form(Undirected, "と", "の関係"),
            ],
            note: "上のどれにも当たらないときだけ使い、何の関係かを必ず text に書く。",
        },
    }
}

/// 線を 1 文にする。例: `「甲」が「乙」に貸した：開業資金`。種類が許さない向きなら `None`。
///
/// 名前は「」で囲み、名前と文の中の「」は『』に替える。だから文の中の「」は必ず 2 組で、名前に文が書かれて
/// いても、1 組目が始点・2 組目が終点と読める。結果は必ず 1 行。
pub fn relation_sentence(
    kind: RelationKind,
    direction: Direction,
    from: &str,
    to: &str,
    text: &str,
) -> Option<String> {
    let form = kind.spec().form(direction)?;
    let mut sentence = format!(
        "{}{}{}{}",
        quoted(from),
        form.after_from,
        quoted(to),
        form.after_to
    );
    if !is_blank(text) {
        sentence.push('：');
        sentence.push_str(&inner_quotes(&clean(text)));
    }
    Some(sentence)
}
