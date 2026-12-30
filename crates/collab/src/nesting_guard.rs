//! ドキュメントの変更を、要素の入れ子の段数に見合う作業領域で実行する。
//!
//! 段数を上から見積もり、ふつうの段数ならその場で、それより深ければ段数に比例した大きさの
//! スレッドで実行する。[`MAX_DEPTH`] を超えるものは受け付けない。
//!
//! 見積もりは「前に数えた段数 ＋ その後に足された共有型の数」。文字の入力では増えないので、
//! 数え直し（文書の大きさに比例する）はまれにしか起きない。

use std::sync::{Arc, Mutex, PoisonError};

use yrs::block::ClientID;
use yrs::branch::{Branch, BranchPtr};
use yrs::encoding::read::{Error, Read};
use yrs::types::text::YChange;
use yrs::updates::decoder::{Decode, Decoder, DecoderV1};
use yrs::{Any, Array, ArrayRef, Doc, Map, MapRef, Out, ReadTxn, Text, Transact, Update, ID};

use crate::error::CollabError;

/// 別スレッドでの実行がこの回数続いたら数え直す（消して浅くなった分を見積もりに反映する）。
const RECOUNT_EVERY: u32 = 64;
/// その場で実行する段数の上限。
const INLINE_DEPTH: usize = 256;
/// 受け付ける段数の上限（見積もり）。見積もりは共有型の数まで膨らむので、浅くて大きい表の
/// ノート（1 行で十数個）も通る大きさにする。
const MAX_DEPTH: usize = 4 * 1024 * 1024;
/// 作業領域: 1 段あたり（ビルドごとの実測の 2 倍前後）と、段数に依らない分。確保するのは
/// アドレスだけで、実際に使った分しかメモリは減らない。
const BYTES_PER_LEVEL: usize = if cfg!(debug_assertions) {
    3 * 1024
} else {
    1024
};
const BASE_BYTES: usize = 2 * 1024 * 1024;

/// ドキュメント 1 件の、入れ子の段数の見積もり。
#[derive(Default)]
pub(crate) struct NestingGuard(Mutex<Estimate>);

#[derive(Default)]
struct Estimate {
    /// いまの段数はこれ以下。
    upper: usize,
    /// 最後に数えた段数。
    counted: usize,
    /// 数え直してから、別スレッドで実行した回数。
    threaded: u32,
}

impl NestingGuard {
    /// `doc` を変える処理 `f` を実行する。`added` は `f` が足しうる段数。
    ///
    /// `doc` のトランザクションは `f` の中で開いて閉じること。
    pub(crate) fn run<R: Send>(
        &self,
        doc: &Doc,
        added: usize,
        f: impl FnOnce() -> R + Send,
    ) -> Result<R, CollabError> {
        // 実行が終わるまで持つ（並行する変更が見積もりを追い越さない）。値は見積もりだけなので、
        // 前の実行が途中で終わっていてもそのまま使える。
        let mut est = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut depth = est.upper.saturating_add(added);
        if depth > INLINE_DEPTH && depth > est.counted.saturating_mul(2) + INLINE_DEPTH {
            if let Some(counted) = count_depth(doc) {
                est.counted = counted;
                depth = counted.saturating_add(added);
            }
        }
        if depth > MAX_DEPTH {
            return Err(CollabError::InvalidUpdate(
                "入れ子の段数が上限を超えている".into(),
            ));
        }
        est.upper = depth;
        if depth <= INLINE_DEPTH {
            return Ok(f());
        }
        let result = std::thread::scope(|scope| -> Result<R, CollabError> {
            let worker = std::thread::Builder::new()
                .name("collab-nesting".into())
                .stack_size(BASE_BYTES + depth * BYTES_PER_LEVEL)
                .spawn_scoped(scope, f)
                .map_err(|e| CollabError::InvalidUpdate(format!("作業領域を確保できない: {e}")))?;
            match worker.join() {
                Ok(result) => Ok(result),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        })?;
        // 浅い文書に要素をまとめて足しただけなら、ここで数え直して、次からその場での実行に戻す。
        est.threaded += 1;
        if est.counted <= INLINE_DEPTH || est.threaded >= RECOUNT_EVERY {
            if let Some(counted) = count_depth(doc) {
                *est = Estimate {
                    upper: counted,
                    counted,
                    threaded: 0,
                };
            }
        }
        Ok(result)
    }

    /// 浅くなったはずなので、次に必要になったら数え直す。
    pub(crate) fn recount(&self) {
        let mut est = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        est.counted = 0;
    }
}

/// 共有型の入れ子の段数を数える。適用待ちの update が残っている間は、それが後で足す分が
/// 分からないので数えない（それまでの見積もりを使い続ける）。
fn count_depth(doc: &Doc) -> Option<usize> {
    let txn = doc.transact();
    if txn.store().pending_update().is_some() {
        return None;
    }
    let mut deepest = 0;
    let mut stack: Vec<(Out, usize)> = txn.root_refs().map(|(_, root)| (root, 1)).collect();
    while let Some((value, depth)) = stack.pop() {
        let branch = match &value {
            // 文字の並びは 1 文字ずつ見ず、かたまりで読む。
            Out::YText(t) => {
                push_embedded(&txn, t, depth, &mut stack);
                ptr(t.as_ref())
            }
            Out::YXmlText(t) => {
                push_embedded(&txn, t, depth, &mut stack);
                ptr(t.as_ref())
            }
            Out::YArray(v) => push_items(&txn, ptr(v.as_ref()), depth, &mut stack),
            Out::YMap(v) => ptr(v.as_ref()),
            Out::YXmlElement(v) => push_items(&txn, ptr(v.as_ref()), depth, &mut stack),
            Out::YXmlFragment(v) => push_items(&txn, ptr(v.as_ref()), depth, &mut stack),
            // まだ型を決めていない最上位の共有型。
            Out::UndefinedRef(v) => push_items(&txn, *v, depth, &mut stack),
            _ => continue,
        };
        deepest = deepest.max(depth);
        stack.extend(
            MapRef::from(branch)
                .iter(&txn)
                .filter(|(_, v)| is_shared(v))
                .map(|(_, v)| (v, depth + 1)),
        );
    }
    Some(deepest)
}

fn ptr(branch: &Branch) -> BranchPtr {
    BranchPtr::from(branch)
}

fn push_items<T: ReadTxn>(
    txn: &T,
    branch: BranchPtr,
    depth: usize,
    stack: &mut Vec<(Out, usize)>,
) -> BranchPtr {
    stack.extend(
        ArrayRef::from(branch)
            .iter(txn)
            .filter(is_shared)
            .map(|v| (v, depth + 1)),
    );
    branch
}

fn push_embedded<T: ReadTxn>(
    txn: &T,
    text: &impl Text,
    depth: usize,
    stack: &mut Vec<(Out, usize)>,
) {
    stack.extend(
        text.diff(txn, YChange::identity)
            .into_iter()
            .map(|d| d.insert)
            .filter(is_shared)
            .map(|v| (v, depth + 1)),
    );
}

fn is_shared(value: &Out) -> bool {
    !matches!(value, Out::Any(_) | Out::YDoc(_))
}

/// update v1 を読み、中の共有型の数（= 足しうる段数の上限）と一緒に返す（不正入力は拒否）。
pub(crate) fn decode_update(payload: &[u8]) -> Result<(Update, usize), CollabError> {
    let mut decoder = CountingDecoder {
        inner: DecoderV1::from(payload),
        types: 0,
    };
    let update =
        Update::decode(&mut decoder).map_err(|e| CollabError::InvalidUpdate(e.to_string()))?;
    Ok((update, decoder.types))
}

/// 読んだ共有型の数を数えるデコーダ（読み方は [`DecoderV1`] のまま）。
struct CountingDecoder<'a> {
    inner: DecoderV1<'a>,
    types: usize,
}

impl Read for CountingDecoder<'_> {
    fn read_exact(&mut self, len: usize) -> Result<&[u8], Error> {
        self.inner.read_exact(len)
    }
    fn read_u8(&mut self) -> Result<u8, Error> {
        self.inner.read_u8()
    }
}

impl Decoder for CountingDecoder<'_> {
    fn reset_ds_cur_val(&mut self) {
        self.inner.reset_ds_cur_val();
    }
    fn read_ds_clock(&mut self) -> Result<u32, Error> {
        self.inner.read_ds_clock()
    }
    fn read_ds_len(&mut self) -> Result<u32, Error> {
        self.inner.read_ds_len()
    }
    fn read_left_id(&mut self) -> Result<ID, Error> {
        self.inner.read_left_id()
    }
    fn read_right_id(&mut self) -> Result<ID, Error> {
        self.inner.read_right_id()
    }
    fn read_client(&mut self) -> Result<ClientID, Error> {
        self.inner.read_client()
    }
    fn read_info(&mut self) -> Result<u8, Error> {
        self.inner.read_info()
    }
    fn read_parent_info(&mut self) -> Result<bool, Error> {
        self.inner.read_parent_info()
    }
    fn read_type_ref(&mut self) -> Result<u8, Error> {
        self.types += 1;
        self.inner.read_type_ref()
    }
    fn read_len(&mut self) -> Result<u32, Error> {
        self.inner.read_len()
    }
    fn read_any(&mut self) -> Result<Any, Error> {
        self.inner.read_any()
    }
    fn read_json(&mut self) -> Result<Any, Error> {
        self.inner.read_json()
    }
    fn read_key(&mut self) -> Result<Arc<str>, Error> {
        self.inner.read_key()
    }
    fn read_to_end(&mut self) -> Result<&[u8], Error> {
        self.inner.read_to_end()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use yrs::types::text::TextPrelim;
    use yrs::{ArrayPrelim, MapPrelim, StateVector, XmlElementPrelim, XmlFragment, XmlTextPrelim};

    use super::*;

    fn quotes(levels: usize) -> Doc {
        let doc = Doc::new();
        let fragment = doc.get_or_insert_xml_fragment("default");
        let mut txn = doc.transact_mut();
        let mut cur = fragment.push_back(&mut txn, XmlElementPrelim::empty("blockquote"));
        for _ in 1..levels {
            cur = cur.push_back(&mut txn, XmlElementPrelim::empty("blockquote"));
        }
        drop(txn);
        doc
    }

    fn state(doc: &Doc) -> Vec<u8> {
        doc.transact()
            .encode_state_as_update_v1(&StateVector::default())
    }

    #[test]
    fn depth_counts_every_kind_of_shared_type() {
        let doc = quotes(3);
        assert_eq!(count_depth(&doc), Some(4), "最上位も 1 段と数える");
        let map = doc.get_or_insert_map("meta");
        let text = doc.get_or_insert_text("text");
        {
            let mut txn = doc.transact_mut();
            let list = map.insert(&mut txn, "a", ArrayPrelim::default());
            let inner = list.push_back(&mut txn, MapPrelim::default());
            let body = inner.insert(&mut txn, "b", TextPrelim::new("x"));
            body.insert_embed(&mut txn, 0, MapPrelim::default());
            text.insert(&mut txn, 0, "y");
        }
        assert_eq!(count_depth(&doc), Some(5));
        // 型を決めていない写しでも同じに数える。
        let copy = Doc::new();
        let (update, types) = decode_update(&state(&doc)).unwrap();
        assert_eq!(types, 3 + 4, "足した共有型の数");
        copy.transact_mut().apply_update(update).unwrap();
        assert_eq!(count_depth(&copy), Some(5));
    }

    #[test]
    fn deeper_changes_run_on_their_own_thread() {
        let doc = quotes(INLINE_DEPTH + 10);
        let guard = NestingGuard::default();
        let here = std::thread::current().id();
        let at = |added| {
            guard
                .run(&doc, added, || std::thread::current().id())
                .unwrap()
        };
        assert_ne!(at(INLINE_DEPTH + 10), here);
        assert_ne!(at(0), here);
        // 浅くしたあとに数え直すと、その場での実行に戻る。
        guard
            .run(&doc, 0, || {
                let fragment = doc.get_or_insert_xml_fragment("default");
                fragment.remove_range(&mut doc.transact_mut(), 0, 1);
            })
            .unwrap();
        guard.recount();
        assert_eq!(at(0), here);
    }

    /// 浅い文書に要素をまとめて足したあとの、文字だけの変更はその場で実行する。
    #[test]
    fn text_changes_after_a_large_shallow_change_run_in_place() {
        let doc = Doc::new();
        let guard = NestingGuard::default();
        let fragment = doc.get_or_insert_xml_fragment("default");
        let here = std::thread::current().id();
        for _ in 0..2 {
            let ran = guard
                .run(&doc, INLINE_DEPTH + 1, || {
                    let mut txn = doc.transact_mut();
                    for _ in 0..=INLINE_DEPTH {
                        fragment.push_back(&mut txn, XmlElementPrelim::empty("paragraph"));
                    }
                    std::thread::current().id()
                })
                .unwrap();
            assert_ne!(ran, here);
            for _ in 0..3 {
                let ran = guard.run(&doc, 0, || std::thread::current().id()).unwrap();
                assert_eq!(ran, here);
            }
        }
    }

    /// 深い所を消したあとも、しばらくすればその場での実行に戻る。
    #[test]
    fn the_estimate_follows_removals() {
        let doc = quotes(INLINE_DEPTH * 2);
        let guard = NestingGuard::default();
        let fragment = doc.get_or_insert_xml_fragment("default");
        guard.run(&doc, INLINE_DEPTH * 2, || ()).unwrap();
        guard
            .run(&doc, 0, || {
                fragment.remove_range(&mut doc.transact_mut(), 0, 1);
            })
            .unwrap();
        for _ in 0..RECOUNT_EVERY {
            guard.run(&doc, 0, || ()).unwrap();
        }
        let here = std::thread::current().id();
        assert_eq!(
            guard.run(&doc, 0, || std::thread::current().id()).unwrap(),
            here
        );
    }

    #[test]
    fn depth_over_the_maximum_is_rejected_before_running() {
        let doc = Doc::new();
        let guard = NestingGuard::default();
        let mut ran = false;
        assert!(guard.run(&doc, MAX_DEPTH + 1, || ran = true).is_err());
        assert!(!ran);
        guard.run(&doc, 1, || ran = true).unwrap();
        assert!(ran, "拒否したあとも使える");
    }

    /// 適用待ちの update がある間は数え直さず、見積もりを下げない。
    #[test]
    fn pending_updates_keep_the_estimate() {
        let source = quotes(1);
        let first = source.transact().state_vector();
        {
            let fragment = source.get_or_insert_xml_fragment("default");
            fragment.push_back(&mut source.transact_mut(), XmlTextPrelim::new("後"));
        }
        let later = source.transact().encode_state_as_update_v1(&first);
        let doc = Doc::new();
        let (update, _) = decode_update(&later).unwrap();
        doc.transact_mut().apply_update(update).unwrap();
        assert_eq!(count_depth(&doc), None);
        let (update, _) = decode_update(&state(&source)).unwrap();
        doc.transact_mut().apply_update(update).unwrap();
        assert!(count_depth(&doc).is_some());
    }
}
