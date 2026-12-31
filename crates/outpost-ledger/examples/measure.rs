//! 1 件の記録にかかる時間と、件数ごとの大きさを測る（docs/outpost-ledger-evidence.md の値の出し方）。
//!
//! `cargo run --release -p shiki-outpost-ledger --example measure -- <台帳を作るフォルダ> [件数]`
#![allow(clippy::print_stdout, clippy::cast_precision_loss)]

use std::path::Path;
use std::time::{Duration, Instant};

use outpost_ledger::{Begin, Binding, Digest, Error, Kind, Ledger, Limits, OperationId, Outcome};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let dir = args.next().ok_or("台帳を作るフォルダを渡してください")?;
    let count: usize = args.next().map_or(Ok(10_000), |n| n.parse())?;
    let path = Path::new(&dir).join("measure.ledger");
    let binding = Binding::new("measure", "env", "device", None)?;
    let kind = Kind::new("file.replace")?;
    let id = |n: usize| OperationId::new(&format!("00000000-0000-4000-8000-{n:012}"));
    let size = || std::fs::metadata(&path).map(|m| m.len() as f64 / 1024.0 / 1024.0);

    let ledger = Ledger::create(&path, &binding, Limits::default())?;
    println!("作った直後: {:.2} MiB", size()?);
    let (mut begins, mut finishes) = (Vec::new(), Vec::new());
    for n in 0..count {
        let (id, digest) = (id(n)?, Digest::of(&n.to_le_bytes()));
        let at = Instant::now();
        if ledger.begin(&id, &kind, &digest)? != Begin::New {
            return Err("新しい操作のはず".into());
        }
        begins.push(at.elapsed());
        let at = Instant::now();
        ledger.finish(&id, Outcome::Done, Some(&digest))?;
        finishes.push(at.elapsed());
    }
    report("始める", begins);
    report("終わる", finishes);
    println!("{count} 件の後: {:.2} MiB / {:?}", size()?, ledger.usage()?);
    ledger.close()?;
    println!("閉じた後: {:.2} MiB", size()?);

    let at = Instant::now();
    let ledger = Ledger::open(&path, &binding, Limits::default())?;
    println!("開く（全体の検査を含む）: {:?}", at.elapsed());
    ledger.close()?;

    // 期間を過ぎた記録を消し、同じ件数を足し直す。空いた所が使い回されるかを見る。
    let limits = Limits {
        keep_settled: Duration::ZERO,
        ..Limits::default()
    };
    let ledger = Ledger::open(&path, &binding, limits)?;
    println!("全部消した後: {:.2} MiB / {:?}", size()?, ledger.usage()?);
    ledger.update(|tx| {
        for n in count..count * 2 {
            let _ = tx.begin(&id(n)?, &kind, &Digest::of(b""))?;
            tx.finish(&id(n)?, Outcome::Done, None)?;
        }
        Ok::<_, Error>(())
    })?;
    println!("足し直した後: {:.2} MiB", size()?);
    ledger.close()?;
    std::fs::remove_file(&path)?;
    Ok(())
}

fn report(name: &str, mut times: Vec<Duration>) {
    times.sort();
    let at = |percent: usize| times[(times.len() - 1) * percent / 100];
    println!(
        "{name}: 中央値 {:?}・95% {:?}・最大 {:?}",
        at(50),
        at(95),
        at(100)
    );
}
