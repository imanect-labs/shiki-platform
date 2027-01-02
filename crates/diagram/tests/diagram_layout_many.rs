//! 機械で作った多数の図で、配置の条件を確かめる。種は固定で、いつも同じ図になる。
//!
//! つながりの多さ・固まりの数・枠・名前と線の文の長さ・箱の大きさ（文字より小さい箱を含む）・間隔を変える
//! （`figures::random`）。並行に走るよう、種の範囲で分ける。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_precision_loss,
    clippy::many_single_char_names
)]

#[path = "common/figures.rs"]
mod figures;
#[path = "common/inspect.rs"]
mod inspect;

use diagram::{Arrangement, LayoutOptions, Size};

fn check(seeds: std::ops::Range<u64>) {
    for seed in seeds {
        let (f, sizes, gap) = figures::random(seed);
        let d = f.checked();
        for a in [
            Arrangement::TopToBottom,
            Arrangement::LeftToRight,
            Arrangement::Free,
        ] {
            let mut options = LayoutOptions::new(a, gap);
            // 極端な大きさの組み合わせでも、版面の上限では止めない。
            options.max = Size {
                width: 1e6,
                height: 1e6,
            };
            options.center = (seed % 3 == 0).then(|| "n1".into());
            let l = d
                .layout(&sizes, &options)
                .unwrap_or_else(|e| panic!("種 {seed} {a:?}: {e}"));
            let bad = inspect::problems(&d, &sizes, &options, &l);
            assert!(bad.is_empty(), "種 {seed} {a:?}: {bad:?}");
            // 版面に余裕があれば、枠の名前に線は重ならない。
            assert_eq!(inspect::looks(&l).name_hits, 0, "種 {seed} {a:?}");
        }
    }
}

#[test]
fn generated_figures_meet_every_condition_1() {
    check(0..150);
}

#[test]
fn generated_figures_meet_every_condition_2() {
    check(150..300);
}

#[test]
fn generated_figures_meet_every_condition_3() {
    check(300..450);
}

#[test]
fn generated_figures_meet_every_condition_4() {
    check(450..600);
}
