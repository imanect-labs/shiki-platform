//! 「読んでいる間に外へ移し、戻す」を、決まった時点で起こして確かめる。
//!
//! 公開の関数だけでは、読んでいる最中に割り込めない。`guarded` に渡す処理の中で動かす。

#![allow(clippy::panic)]

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::thread::sleep;

use super::*;

struct Sandbox {
    _dir: tempfile::TempDir,
    allowed: PathBuf,
    outside: PathBuf,
}

impl Sandbox {
    /// `upper/allowed/a/b/f` と、空の `outside`。
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("一時フォルダ");
        let allowed = dir.path().join("upper").join("allowed");
        let outside = dir.path().join("outside");
        fs::create_dir_all(allowed.join("a").join("b")).expect("a/b");
        fs::create_dir(&outside).expect("outside");
        fs::write(allowed.join("a").join("b").join("f"), "INSIDE").expect("f");
        Self {
            _dir: dir,
            allowed,
            outside,
        }
    }

    fn root(&self) -> Root {
        let root = Root::open(&self.allowed, Limits::default()).expect("開く");
        sleep(SETTLE * 2);
        root
    }
}

fn changed(path: &Path) -> i128 {
    let parent = sys::open_root(path.parent().expect("親")).expect("親を開く");
    let name = path.file_name().and_then(|n| n.to_str()).expect("名前");
    sys::probe(&parent, name).expect("調べる").changed
}

/// `trail` の前提。成り立たないファイルシステムでは、移動を見逃す（docs/outpost-fs-evidence.md §1.1）。
#[test]
fn moving_changes_the_stamp_of_both_the_item_and_its_parent() {
    let sb = Sandbox::new();
    for (item, parent) in [("a/b", "a"), ("a/b/f", "a/b"), ("a", "")] {
        let item = sb.allowed.join(item.split('/').collect::<PathBuf>());
        let parent = if parent.is_empty() {
            sb.allowed.clone()
        } else {
            sb.allowed.join(parent.split('/').collect::<PathBuf>())
        };
        sleep(SETTLE * 2);
        let before = (changed(&item), changed(&parent));
        let away = sb.outside.join("away");
        fs::rename(&item, &away).expect("外へ移す");
        fs::rename(&away, &item).expect("戻す");
        let after = (changed(&item), changed(&parent));
        assert_ne!(before.0, after.0, "移動したものの変更時刻が変わらない");
        assert_ne!(before.1, after.1, "親の変更時刻が変わらない");
    }
}

#[test]
fn moved_out_and_back_while_reading_is_discarded() {
    let path = RelPath::parse("a/b/f").expect("parse");
    for item in ["upper", "allowed", "a", "b", "f"] {
        let sb = Sandbox::new();
        let root = sb.root();
        let real = match item {
            "upper" => sb.allowed.parent().expect("上").to_path_buf(),
            "allowed" => sb.allowed.clone(),
            "a" => sb.allowed.join("a"),
            "b" => sb.allowed.join("a").join("b"),
            _ => sb.allowed.join("a").join("b").join("f"),
        };
        let away = sb.outside.join("away");
        let calls = Cell::new(0);
        let result = root.inner.guarded(&path, None, Repeat::Yes, |_| {
            calls.set(calls.get() + 1);
            // Windows は、中を開いているフォルダの移動を断る。そのときは外の中身を読みようが無い。
            match fs::rename(&real, &away) {
                Ok(()) => fs::rename(&away, &real).expect("戻す"),
                Err(_) if cfg!(windows) => return Ok("移せなかった"),
                Err(e) => panic!("{item} を移せない: {e}"),
            }
            Ok("外にある間に読んだ")
        });
        if result != Ok("移せなかった") {
            assert_eq!(result, Err(Error::Changed), "{item}");
            assert!(calls.get() > 1, "{item}: やり直していない");
        }
        // 動きが止まれば、同じ道筋で読める。
        assert!(root.metadata(&path).is_ok(), "{item}");
    }
}

/// 許可したフォルダそのものが対象のとき（一覧など）。下の段が無いので、上の段だけで見分ける。
#[test]
fn root_moved_out_and_back_is_discarded() {
    let sb = Sandbox::new();
    let root = sb.root();
    let away = sb.outside.join("away");
    let result = root
        .inner
        .guarded(&RelPath::root(), None, Repeat::Yes, |_| {
            fs::rename(&sb.allowed, &away).expect("外へ移す");
            fs::rename(&away, &sb.allowed).expect("戻す");
            Ok(())
        });
    assert_eq!(result, Err(Error::Changed));
    assert!(root.metadata(&RelPath::root()).is_ok());
}

#[test]
fn one_time_move_is_retried_with_a_fresh_result() {
    let sb = Sandbox::new();
    let root = sb.root();
    let path = RelPath::parse("a/b/f").expect("parse");
    let file = sb.allowed.join("a").join("b").join("f");
    let calls = Cell::new(0);
    let result = root.inner.guarded(&path, None, Repeat::Yes, |_| {
        calls.set(calls.get() + 1);
        if calls.get() == 1 {
            fs::rename(&file, sb.outside.join("f")).expect("外へ移す");
            fs::rename(sb.outside.join("f"), &file).expect("戻す");
        }
        Ok(calls.get())
    });
    assert_eq!(result, Ok(2), "1 回目の結果を返した");
}

/// 一覧は読み進めた分を戻せないので、やり直さずに失敗する。
#[test]
fn work_that_cannot_repeat_fails_at_once() {
    let sb = Sandbox::new();
    let root = sb.root();
    let path = RelPath::parse("a/b/f").expect("parse");
    let file = sb.allowed.join("a").join("b").join("f");
    let calls = Cell::new(0);
    let result = root.inner.guarded(&path, None, Repeat::No, |_| {
        calls.set(calls.get() + 1);
        fs::rename(&file, sb.outside.join("f")).expect("外へ移す");
        fs::rename(sb.outside.join("f"), &file).expect("戻す");
        Ok(())
    });
    assert_eq!((result, calls.get()), (Err(Error::Changed), 1));
}

/// 移動が無ければ、周りや中身がどれだけ変わっていても読める。
#[test]
fn busy_neighbours_and_growing_file_do_not_fail() {
    let sb = Sandbox::new();
    let root = sb.root();
    let path = RelPath::parse("a/b/f").expect("parse");
    let dir = sb.allowed.join("a").join("b");
    let calls = Cell::new(0);
    let result = root.inner.guarded(&path, None, Repeat::Yes, |_| {
        calls.set(calls.get() + 1);
        fs::write(dir.join("neighbour"), "x").expect("隣に作る");
        Ok(())
    });
    assert_eq!((result, calls.get()), (Ok(()), 1), "隣のファイル");

    sleep(SETTLE * 2);
    let result = root.inner.guarded(&path, None, Repeat::Yes, |_| {
        calls.set(calls.get() + 1);
        fs::write(dir.join("f"), "書き足した").expect("書く");
        Ok(())
    });
    assert_eq!((result, calls.get()), (Ok(()), 2), "書き込み中のファイル");
}

type Hook = Box<dyn FnMut()>;

thread_local! {
    /// 許可したフォルダまでの、段と段の間で呼ぶもの。
    static BETWEEN_STEPS: RefCell<Option<Hook>> = const { RefCell::new(None) };
}

pub(super) fn between_steps() {
    BETWEEN_STEPS.with_borrow_mut(|hook| {
        if let Some(hook) = hook {
            hook();
        }
    });
}

struct Swap {
    upper: PathBuf,
    away: PathBuf,
    decoy: PathBuf,
    kind: Decoy,
    out: bool,
}

/// 上のフォルダを外へ移している間、元の場所に置くもの。
#[derive(Debug, Clone, Copy, PartialEq)]
enum Decoy {
    Nothing,
    /// 移した先へのリンク。たどると、同じ実体に着く。
    #[cfg(unix)]
    Link,
    /// 同じ名前の子を持つ、別のフォルダ。
    Other,
}

impl Swap {
    fn toggle(&mut self) {
        if self.out {
            match self.kind {
                Decoy::Nothing => {}
                #[cfg(unix)]
                Decoy::Link => fs::remove_file(&self.upper).expect("リンクを消す"),
                Decoy::Other => fs::rename(&self.upper, &self.decoy).expect("どける"),
            }
            fs::rename(&self.away, &self.upper).expect("戻す");
        } else {
            match fs::rename(&self.upper, &self.away) {
                Ok(()) => {}
                // Windows は、中を開いているフォルダの移動を断る。
                Err(_) if cfg!(windows) => return,
                Err(e) => panic!("移せない: {e}"),
            }
            match self.kind {
                Decoy::Nothing => {}
                #[cfg(unix)]
                Decoy::Link => {
                    std::os::unix::fs::symlink(&self.away, &self.upper).expect("リンク");
                }
                Decoy::Other => fs::rename(&self.decoy, &self.upper).expect("別のフォルダ"),
            }
        }
        self.out = !self.out;
    }
}

/// 上のフォルダを、段と段の間（読む前・読んだ後のどちらの確かめでも）で外へ移し、別の時点で戻す。
/// 外にある間に得た結果は、どの組み合わせでも返さない。
#[test]
fn ancestor_swapped_between_steps_never_yields_a_result_taken_outside() {
    let path = RelPath::parse("a/b/f").expect("parse");
    let kinds = [
        Decoy::Nothing,
        #[cfg(unix)]
        Decoy::Link,
        Decoy::Other,
    ];
    let steps = Sandbox::new().root().inner.names.len();
    // 下の 3 つの間（一時フォルダ → upper → allowed の前後）を、読む前と読んだ後のそれぞれで。
    let near = |walk: usize| (steps.saturating_sub(3)..steps).map(move |i| walk * (steps + 1) + i);
    let points: Vec<usize> = near(0).chain([steps]).chain(near(1)).collect();
    let mut taken_outside = 0;
    for kind in kinds {
        for (n, out_at) in points.iter().enumerate() {
            for back_at in &points[n..] {
                let sb = Sandbox::new();
                let decoy = sb.outside.join("decoy");
                fs::create_dir_all(decoy.join("allowed/a/b")).expect("decoy");
                fs::write(decoy.join("allowed/a/b/f"), "OUTSIDE").expect("f");
                let root = sb.root();
                let swap = Rc::new(RefCell::new(Swap {
                    upper: sb.allowed.parent().expect("上").to_path_buf(),
                    away: sb.outside.join("away"),
                    decoy,
                    kind,
                    out: false,
                }));
                let at = Rc::new(Cell::new(0));
                let tick = {
                    let (swap, at, out_at, back_at) =
                        (Rc::clone(&swap), Rc::clone(&at), *out_at, *back_at);
                    move || {
                        let now = at.replace(at.get() + 1);
                        if now == out_at {
                            swap.borrow_mut().toggle();
                        }
                        if now == back_at && swap.borrow().out {
                            swap.borrow_mut().toggle();
                        }
                    }
                };
                BETWEEN_STEPS.set(Some(Box::new(tick.clone())));
                let was_out = Cell::new(false);
                let result = root.inner.guarded(&path, None, Repeat::No, |_| {
                    tick();
                    was_out.set(swap.borrow().out);
                    Ok(())
                });
                BETWEEN_STEPS.set(None);
                if was_out.get() {
                    taken_outside += 1;
                    assert!(result.is_err(), "{kind:?} {out_at}→{back_at}");
                }
            }
        }
    }
    assert!(
        taken_outside > 0 || cfg!(windows),
        "外にある間に読めていない"
    );
}

/// 段と段の間で上のフォルダが別のものに替わっても、続きは、調べた段の中を見る。絶対パスで調べ直すと、
/// 替わった方の中を見てしまう。
#[test]
fn steps_stay_on_the_opened_parent_when_it_is_replaced() {
    let sb = Sandbox::new();
    let root = sb.root();
    let upper = sb.allowed.parent().expect("上").to_path_buf();
    let decoy = sb.outside.join("decoy");
    fs::create_dir_all(decoy.join("allowed")).expect("decoy");
    let away = sb.outside.join("away");
    let last = root.inner.names.len() - 1;
    let mut at = 0;
    // 許可したフォルダの直前（`upper` を開いた後）で替える。
    BETWEEN_STEPS.set(Some(Box::new(move || {
        if at == last {
            match fs::rename(&upper, &away) {
                Ok(()) => fs::rename(&decoy, &upper).expect("別のフォルダ"),
                Err(_) if cfg!(windows) => {}
                Err(e) => panic!("移せない: {e}"),
            }
        }
        at += 1;
    })));
    let mut ids = Vec::new();
    let result = root.inner.each_step(|dir| {
        ids.push(sys::facts(dir)?.id);
        Ok(())
    });
    BETWEEN_STEPS.set(None);
    assert_eq!(result, Ok(()));
    assert_eq!(ids.last(), Some(&root.inner.id));
}
