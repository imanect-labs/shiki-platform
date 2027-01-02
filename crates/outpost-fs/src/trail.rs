//! ボリュームの最上位から、許可したフォルダを通って、対象までの道筋と、その間に移動が無かったことの確かめ方。
//!
//! 道筋の 1 段（親の中に子がある）は、次の**どちらか**が前後で変わっていなければ、その間ずっと保たれていた。
//! - **親**の変更時刻: 中の名前が動くと、必ず変わる
//! - **子**の変更時刻: 自分の名前が動くと変わる
//!
//! 片方でよいので、ほかのファイルが盛んに増える親フォルダの下でも、書き込み中のファイルでも読める。
//! ここで使うのは、利用者が書き換えられる更新日時ではなく、OS が付ける変更時刻（`ctime`・`ChangeTime`）。
//! 移動で変わることは、`root/tests.rs` が、それぞれの OS の上で確かめる。

use std::fs::File;
use std::time::{Duration, SystemTime};

use crate::error::Result;
use crate::policy::Facts;

/// 変更時刻は、OS の時計の刻み（粗い所で 10〜16 ミリ秒）でしか進まない。変わったばかりだと、次の変更が同じ
/// 時刻になって見分けられないので、これだけ過ぎてから使う。
pub(crate) const SETTLE: Duration = Duration::from_millis(40);

/// 落ち着くのを待つ・動きがあってやり直す回数。使い切ったら、動き続けているとみなして断る。
pub(crate) const ATTEMPTS: usize = 5;

struct Step {
    facts: Facts,
    /// `facts` を調べる直前の時刻（1970 年からのナノ秒）。
    asked_at: i128,
}

impl Step {
    fn take(facts: impl FnOnce() -> Result<Facts>) -> Result<Self> {
        let asked_at = now();
        Ok(Self {
            facts: facts()?,
            asked_at,
        })
    }

    /// 次に変われば、必ず違う時刻になるか。
    ///
    /// 調べ始めるより十分に前の時刻だけを使う。後の時刻は、調べている間に変わったばかりのものと見分けられない。
    fn is_settled(&self) -> bool {
        const SECOND: i128 = 1_000_000_000;
        // 1 秒単位でしか時刻を持てないもの（古い形式の ext4 など）は、次の秒まで待つ。
        let tick = if self.facts.changed % SECOND == 0 {
            SECOND
        } else {
            0
        };
        self.asked_at - self.facts.changed > tick + SETTLE.as_nanos().cast_signed()
    }

    fn unchanged_until(&self, later: &Self) -> bool {
        self.is_settled() && self.facts.changed == later.facts.changed
    }
}

fn now() -> i128 {
    match SystemTime::now().duration_since(SystemTime::UNIX_EPOCH) {
        Ok(after) => after.as_nanos().cast_signed(),
        Err(before) => -before.duration().as_nanos().cast_signed(),
    }
}

/// 許可したフォルダの上のフォルダ → 許可したフォルダ → 途中のフォルダ → 対象。
///
/// 開いたままにするのは、対象のすぐ上のフォルダだけ。通り過ぎた段は、番号と時刻だけを覚える（深いパスで、
/// 開けるファイルの数を使い切らないため）。
pub(crate) struct Trail {
    parent: Option<File>,
    steps: Vec<Step>,
    leaf: Step,
}

impl Trail {
    pub(crate) fn start(top: impl FnOnce() -> Result<Facts>) -> Result<Self> {
        Ok(Self {
            parent: None,
            steps: Vec::new(),
            leaf: Step::take(top)?,
        })
    }

    /// 許可したフォルダまでの 1 段。
    pub(crate) fn pass(&mut self, facts: impl FnOnce() -> Result<Facts>) -> Result<()> {
        let step = Step::take(facts)?;
        self.push(step);
        Ok(())
    }

    fn push(&mut self, step: Step) {
        self.steps.push(std::mem::replace(&mut self.leaf, step));
    }

    /// 途中のフォルダへ 1 段進む。
    pub(crate) fn enter(
        &mut self,
        dir: File,
        facts: impl FnOnce(&File) -> Result<Facts>,
    ) -> Result<()> {
        let step = Step::take(|| facts(&dir))?;
        self.push(step);
        self.parent = Some(dir);
        Ok(())
    }

    /// 最後の要素を調べて、道筋を閉じる。引数は親（`None` は許可したフォルダ）。
    pub(crate) fn finish(
        &mut self,
        facts: impl FnOnce(Option<&File>) -> Result<Facts>,
    ) -> Result<()> {
        let step = Step::take(|| facts(self.parent.as_ref()))?;
        self.push(step);
        Ok(())
    }

    /// 対象の親。対象が直下にあるとき・許可したフォルダそのもののときは `root`。
    pub(crate) fn parent<'a>(&'a self, root: &'a File) -> &'a File {
        self.parent.as_ref().unwrap_or(root)
    }

    pub(crate) fn leaf(&self) -> &Facts {
        &self.leaf.facts
    }

    fn all(&self) -> impl Iterator<Item = &Step> {
        self.steps.iter().chain([&self.leaf])
    }

    /// 1 段ごとの（親, 子）。
    fn links(&self) -> impl Iterator<Item = (&Step, &Step)> {
        self.all().zip(self.all().skip(1))
    }

    /// どの段にも、移動を見分けるのに使える時刻があるか。
    pub(crate) fn is_settled(&self) -> bool {
        self.links()
            .all(|(parent, child)| parent.is_settled() || child.is_settled())
    }

    pub(crate) fn same_items(&self, later: &Self) -> bool {
        self.steps.len() == later.steps.len()
            && self
                .all()
                .zip(later.all())
                .all(|(a, b)| a.facts.id == b.facts.id)
    }

    /// `self` をたどってから `later` をたどるまで、どの段も動かなかったと言えるか。
    pub(crate) fn unmoved_until(&self, later: &Self) -> bool {
        self.links()
            .zip(later.links())
            .all(|((parent, child), (later_parent, later_child))| {
                parent.unchanged_until(later_parent) || child.unchanged_until(later_child)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{Class, FileId};

    const OLD: i128 = 1_001;

    fn facts(file: u128, changed: i128) -> Facts {
        Facts {
            class: Class::Dir,
            id: FileId { volume: 1, file },
            links: 1,
            size: 0,
            modified: None,
            changed,
            not_downloaded: false,
        }
    }

    /// 許可したフォルダ（1）→ 対象（2）。引数はそれぞれの変更時刻。
    fn trail(root: i128, leaf: i128) -> Trail {
        let mut trail = Trail::start(|| Ok(facts(1, root))).expect("start");
        trail.finish(|_| Ok(facts(2, leaf))).expect("finish");
        trail
    }

    #[test]
    fn 親か子のどちらかが変わっていなければ動いていない() {
        let before = trail(OLD, OLD);
        assert!(before.is_settled());
        for (root, leaf, want) in [
            (OLD, OLD, true),
            (OLD + 1, OLD, true),
            (OLD, OLD + 1, true),
            (OLD + 1, OLD + 1, false),
        ] {
            assert_eq!(before.unmoved_until(&trail(root, leaf)), want);
        }
    }

    #[test]
    fn 変わったばかりの時刻は使わない() {
        let recent = now();
        assert!(!trail(recent, recent).is_settled());
        assert!(trail(recent, OLD).is_settled());
        // 使えるのは子だけ。子が変わったら、親が同じ時刻でも動いていないとは言えない。
        let before = trail(recent, OLD);
        assert!(before.unmoved_until(&trail(recent, OLD)));
        assert!(!before.unmoved_until(&trail(recent, OLD + 1)));
        // 調べ始めた後の時刻。調べるのが遅れた間に動いたのか、時計が戻されたのかは分からない。
        let later = recent + 3_600_000_000_000;
        assert!(!trail(later, later).is_settled());
    }

    #[test]
    fn 秒単位の時刻は次の秒まで使わない() {
        const SECOND: i128 = 1_000_000_000;
        let this_second = now() / SECOND * SECOND;
        assert!(!trail(this_second, this_second).is_settled());
        let before = this_second - 2 * SECOND;
        assert!(trail(before, before).is_settled());
    }

    #[test]
    fn 番号が違えば同じ道筋ではない() {
        let mut other = Trail::start(|| Ok(facts(1, OLD))).expect("start");
        assert!(!trail(OLD, OLD).same_items(&other));
        other.finish(|_| Ok(facts(3, OLD))).expect("finish");
        assert!(!trail(OLD, OLD).same_items(&other));
        assert!(trail(OLD, OLD).same_items(&trail(OLD, OLD + 1)));
    }
}
