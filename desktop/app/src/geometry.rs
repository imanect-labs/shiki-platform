//! 本体の窓の大きさ・場所・最大化を覚え、次に開くときに戻す。

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{
    AppHandle, LogicalPosition, LogicalSize, Manager, Monitor, PhysicalPosition, Position,
    WebviewWindow,
};

use crate::settings;
use crate::state::AppState;
use crate::windows::{Builder, WEB};

pub const DEFAULT_SIZE: (f64, f64) = (1280.0, 860.0);
pub const MIN_SIZE: (f64, f64) = (400.0, 480.0);
/// 窓の枠とタイトルバー（Windows はメニューも）の分。画面いっぱいの窓が下へはみ出さないように引く。
const FRAME_HEIGHT: f64 = 64.0;
/// つかんで動かすために見えていてほしい、窓の上の端の高さと幅。
const GRIP: (f64, f64) = (32.0, 120.0);
/// 動かしているあいだに何度も書かないように待つ時間。最大化の途中の半端な値も、これで避ける。
const SETTLE: Duration = Duration::from_millis(500);

/// 場所は OS が画面を並べる座標（Windows は画素、macOS はポイント）、大きさは画面の拡大率に依らない値。
/// 大きさを画素で覚えると、拡大率の違う画面で開いたときに変わってしまう。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Geometry {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    #[serde(default)]
    maximized: bool,
}

#[derive(Default)]
pub struct Store {
    path: Option<PathBuf>,
    saved: Option<Geometry>,
    /// 落ち着くのを待って覚える予定があるか。
    pending: bool,
    /// 待っているあいだに、また動いたか。
    moved: bool,
}

impl Store {
    pub fn load(app: &AppHandle) -> Self {
        let path = settings::dir(app).map(|dir| dir.join("window.json"));
        let saved = path.as_deref().and_then(read);
        Self {
            path,
            saved,
            pending: false,
            moved: false,
        }
    }

    fn set(&mut self, geometry: Geometry) -> io::Result<()> {
        if self.saved == Some(geometry) {
            return Ok(());
        }
        self.saved = Some(geometry);
        match &self.path {
            Some(path) => settings::write_file(path, &serde_json::to_vec_pretty(&geometry)?),
            None => Ok(()),
        }
    }
}

/// 読めない・壊れているなら、覚えていなかったことにする。
fn read(path: &Path) -> Option<Geometry> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// 画面 1 枚の、窓を置ける範囲（タスクバーやメニューバーを除く）。
#[derive(Debug, Clone, Copy)]
struct Area {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    /// 大きさの 1 が、座標でいくつにあたるか。
    unit: f64,
}

impl Area {
    fn of(monitor: &Monitor) -> Self {
        let (work, scale) = (monitor.work_area(), monitor.scale_factor());
        let per = pixels_per_coordinate(scale);
        Self {
            x: f64::from(work.position.x) / per,
            y: f64::from(work.position.y) / per,
            width: f64::from(work.size.width) / per,
            height: f64::from(work.size.height) / per,
            unit: scale / per,
        }
    }

    /// 窓の上の端のうち、この画面に見えている広さ。つかめるほど見えていなければ 0。
    fn visible_grip(&self, at: &Geometry) -> f64 {
        let across = (at.x + at.width * self.unit).min(self.x + self.width) - at.x.max(self.x);
        let down = (at.y + GRIP.0 * self.unit).min(self.y + self.height) - at.y.max(self.y);
        if across >= GRIP.1 * self.unit && down > 0.0 {
            across * down
        } else {
            0.0
        }
    }
}

fn pixels_per_coordinate(scale: f64) -> f64 {
    if cfg!(target_os = "macos") {
        scale
    } else {
        1.0
    }
}

/// 覚えた場所を、今つながっている画面に合わせる。`areas` は主な画面から順に並べる。
fn fit(saved: Geometry, areas: &[Area]) -> Option<Geometry> {
    let mut found: Option<(&Area, f64)> = None;
    for area in areas {
        let grip = area.visible_grip(&saved);
        if grip > found.map_or(0.0, |(_, best)| best) {
            found = Some((area, grip));
        }
    }
    let area = found.map(|(area, _)| area).or_else(|| areas.first())?;
    let (most_width, most_height) = (
        area.width / area.unit,
        area.height / area.unit - FRAME_HEIGHT,
    );
    let placed = Geometry {
        y: saved.y.max(area.y),
        width: saved.width.min(most_width).max(MIN_SIZE.0),
        height: saved.height.min(most_height).max(MIN_SIZE.1),
        ..saved
    };
    // 縮めると、見えていた右の端が画面の外へ出ることがある。縮めた後の大きさで、つかめるかを見る。
    if found.is_some() && area.visible_grip(&placed) > 0.0 {
        return Some(placed);
    }
    Some(Geometry {
        maximized: saved.maximized,
        ..centered(placed.width, placed.height, area)
    })
}

/// 画面の真ん中に置く。大きさは、画面に収まるまで縮める。
fn centered(width: f64, height: f64, area: &Area) -> Geometry {
    let width = width.min(area.width / area.unit);
    let height = height.min(area.height / area.unit - FRAME_HEIGHT);
    let outer = (height + FRAME_HEIGHT) * area.unit;
    Geometry {
        x: area.x + ((area.width - width * area.unit) / 2.0).max(0.0),
        y: area.y + ((area.height - outer) / 2.0).max(0.0),
        width,
        height,
        maximized: false,
    }
}

fn placement(app: &AppHandle) -> tauri::Result<Option<Geometry>> {
    let saved = app.state::<AppState>().lock().geometry.saved;
    let areas = areas(app)?;
    Ok(match saved {
        Some(saved) => fit(saved, &areas),
        // 決まった大きさより小さい画面では、左の端（閉じるボタン）が外に出ないように縮める。
        None => areas
            .first()
            .map(|area| centered(DEFAULT_SIZE.0, DEFAULT_SIZE.1, area)),
    })
}

/// 覚えた所に窓を作り、見せる。覚えていなければ、決まった大きさで真ん中に出す。
///
/// 大きさは置いた先の画面の拡大率で決まるので、置いてから大きさを変え、それから見せる。
pub fn build(app: &AppHandle, builder: Builder<'_>) -> tauri::Result<WebviewWindow> {
    let builder = builder.inner_size(DEFAULT_SIZE.0, DEFAULT_SIZE.1).center();
    let Some(at) = placement(app)? else {
        return builder.build();
    };
    let window = builder.visible(false).build()?;
    let position = if cfg!(target_os = "macos") {
        Position::Logical(LogicalPosition::new(at.x, at.y))
    } else {
        #[allow(clippy::cast_possible_truncation)]
        Position::Physical(PhysicalPosition::new(at.x as i32, at.y as i32))
    };
    window.set_position(position)?;
    let size = LogicalSize::new(at.width, at.height);
    window.set_size(size)?;
    window.show()?;
    // 拡大率の違う画面に出ると、見せた時点で OS に大きさを変えられることがある。
    window.set_size(size)?;
    if at.maximized {
        window.maximize()?;
    }
    Ok(window)
}

fn areas(app: &AppHandle) -> tauri::Result<Vec<Area>> {
    let mut areas: Vec<_> = app.primary_monitor()?.iter().map(Area::of).collect();
    areas.extend(app.available_monitors()?.iter().map(Area::of));
    Ok(areas)
}

/// 窓が動いたか、大きさが変わった。落ち着いたら覚える。
pub fn changed(app: &AppHandle) {
    {
        let state = app.state::<AppState>();
        let store = &mut state.lock().geometry;
        store.moved = true;
        if std::mem::replace(&mut store.pending, true) {
            return;
        }
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        while std::mem::take(&mut app.state::<AppState>().lock().geometry.moved) {
            tokio::time::sleep(SETTLE).await;
        }
        app.state::<AppState>().lock().geometry.pending = false;
        remember(&app);
    });
}

/// 今の大きさと場所を覚える。覚えられなくても、次に開く場所が変わるだけなので先へ進む。
pub fn remember(app: &AppHandle) {
    let Some(window) = app.get_webview_window(WEB) else {
        return;
    };
    let result = look(app, &window).and_then(|geometry| match geometry {
        Some(geometry) => Ok(app.state::<AppState>().lock().geometry.set(geometry)?),
        None => Ok(()),
    });
    if let Err(error) = result {
        eprintln!("窓の大きさと場所を覚えられませんでした: {error}");
    }
}

fn look(app: &AppHandle, window: &WebviewWindow) -> tauri::Result<Option<Geometry>> {
    // しまった窓や全画面の大きさは、開き直すときの大きさではない。隠した窓は、隠す前に覚えてある。
    if !window.is_visible()? || window.is_minimized()? || window.is_fullscreen()? {
        return Ok(None);
    }
    let maximized = window.is_maximized()?;
    let saved = app.state::<AppState>().lock().geometry.saved;
    if let (true, Some(saved)) = (maximized, saved) {
        // 元に戻したときの大きさは、最大化する前のもの。別の画面へ移ってから最大化したなら、場所はその画面にする。
        let here = window.current_monitor()?.as_ref().map(Area::of);
        let saved = here.and_then(|here| fit(saved, &[here])).unwrap_or(saved);
        return Ok(Some(Geometry { maximized, ..saved }));
    }
    let scale = window.scale_factor()?;
    let per = pixels_per_coordinate(scale);
    let position = window.outer_position()?;
    let size = window.inner_size()?.to_logical::<f64>(scale);
    let (width, height) = if maximized {
        DEFAULT_SIZE
    } else {
        (size.width, size.height)
    };
    Ok(Some(Geometry {
        x: f64::from(position.x) / per,
        y: f64::from(position.y) / per,
        width,
        height,
        maximized,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAPTOP: Area = Area {
        x: 0.0,
        y: 0.0,
        width: 1920.0,
        height: 1040.0,
        unit: 1.0,
    };
    /// 左にある、拡大率 200% の画面。
    const LEFT: Area = Area {
        x: -3840.0,
        y: 0.0,
        width: 3840.0,
        height: 2100.0,
        unit: 2.0,
    };

    fn at(x: f64, y: f64, width: f64, height: f64) -> Geometry {
        Geometry {
            x,
            y,
            width,
            height,
            maximized: false,
        }
    }

    #[test]
    fn a_visible_place_is_kept_on_any_screen() {
        for saved in [
            at(100.0, 80.0, 1280.0, 860.0),
            // 画面の端に少しかかっている窓も、つかめるなら動かさない。
            at(-600.0, 80.0, 1280.0, 860.0),
            at(-3000.0, 200.0, 1000.0, 700.0),
        ] {
            assert_eq!(fit(saved, &[LAPTOP, LEFT]), Some(saved));
        }
    }

    #[test]
    fn a_window_on_a_removed_screen_comes_back() {
        let saved = Geometry {
            maximized: true,
            ..at(-3000.0, 200.0, 1000.0, 700.0)
        };
        let back = fit(saved, &[LAPTOP]).unwrap();
        assert_eq!((back.x, back.y), (460.0, 138.0));
        assert_eq!((back.width, back.height), (1000.0, 700.0));
        assert!(back.maximized);
        // 画面の下や、右の端の先に隠れているとき。
        for hidden in [
            at(100.0, 1100.0, 900.0, 600.0),
            at(1900.0, 0.0, 900.0, 600.0),
        ] {
            let back = fit(hidden, &[LAPTOP]).unwrap();
            assert!(LAPTOP.visible_grip(&back) > 0.0, "{back:?}");
        }
    }

    #[test]
    fn the_title_bar_never_hides_above_the_screen() {
        let back = fit(at(100.0, -20.0, 900.0, 600.0), &[LAPTOP]).unwrap();
        assert_eq!((back.x, back.y), (100.0, 0.0));
    }

    #[test]
    fn a_window_larger_than_the_screen_is_reduced() {
        let back = fit(at(10.0, 10.0, 5000.0, 4000.0), &[LAPTOP]).unwrap();
        assert_eq!((back.width, back.height), (1920.0, 976.0));
        // 大きさは拡大率で割った、その画面での値に収める。
        let back = fit(at(-3000.0, 10.0, 5000.0, 4000.0), &[LEFT]).unwrap();
        assert_eq!((back.width, back.height), (1920.0, 986.0));
        let back = fit(at(10.0, 10.0, -5.0, 0.0), &[LAPTOP]).unwrap();
        assert_eq!((back.width, back.height), MIN_SIZE);
        assert_eq!(fit(back, &[]), None);
    }

    #[test]
    fn a_wide_window_is_still_on_the_screen_after_it_is_reduced() {
        // 縮める前は右の端が見えているが、縮めると左の画面の外に出てしまう。
        let back = fit(at(-2000.0, 80.0, 3000.0, 700.0), &[LAPTOP]).unwrap();
        assert!(LAPTOP.visible_grip(&back) > 0.0, "{back:?}");
        assert_eq!((back.x, back.width), (0.0, 1920.0));
    }

    #[test]
    fn the_first_window_fits_a_small_screen() {
        let small = Area {
            x: 0.0,
            y: 31.0,
            width: 1024.0,
            height: 677.0,
            unit: 1.0,
        };
        let at = centered(DEFAULT_SIZE.0, DEFAULT_SIZE.1, &small);
        assert_eq!((at.x, at.y), (0.0, 31.0));
        assert_eq!((at.width, at.height), (1024.0, 613.0));
        let at = centered(DEFAULT_SIZE.0, DEFAULT_SIZE.1, &LAPTOP);
        assert_eq!((at.width, at.height), DEFAULT_SIZE);
    }

    #[test]
    fn a_broken_file_is_ignored() {
        let file = std::env::temp_dir().join(format!("shiki-window-{}", std::process::id()));
        for broken in [
            "",
            "{",
            "[]",
            r#"{"x":1}"#,
            r#"{"x":"a","y":0,"width":1,"height":1}"#,
        ] {
            std::fs::write(&file, broken).unwrap();
            assert_eq!(read(&file), None, "{broken}");
        }
        std::fs::remove_file(&file).unwrap();
        assert_eq!(read(&file), None);
    }
}
