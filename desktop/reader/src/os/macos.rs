//! macOS（アクセシビリティ・AX）。
//!
//! AX には、窓の全部を 1 回で取る口が無い。部品 1 つにつき、要る項目をまとめて 1 回で尋ねる。
//!
//! # `unsafe` について
//! `objc2-application-services` は、AX の関数をすべて `unsafe` として出している。渡す参照は呼び出しの間だけ
//! 生きていればよい。返ってくる CF のオブジェクトは「Copy」の決まりで持ち主がこちらに移るので、`owned` で
//! 1 度だけ受け取り、中身の型は `downcast` で確かめてから使う。オブジェクトは作ったスレッドから出さない。
#![allow(unsafe_code)]

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ptr::NonNull;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use objc2_app_kit::NSRunningApplication;
use objc2_application_services::{
    AXCopyMultipleAttributeOptions, AXError, AXIsProcessTrusted, AXUIElement, AXValue, AXValueType,
};
use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGPoint, CGSize,
};
use objc2_core_graphics::{
    kCGWindowBounds, kCGWindowIsOnscreen, kCGWindowOwnerPID, CGWindowListCopyWindowInfo,
    CGWindowListOption,
};

use crate::snapshot::{Actions, Checked, Kind, Rect};
use crate::tree::{Batch, Next, Node, Raw, StepError};
use crate::watch::Bell;
use crate::{BlockReason, Blocklist, Depth, Error, Window};

mod events;

/// 部品 1 つについて、まとめて尋ねる項目。値（`AXValue`）は入れない: パスワードの欄の値まで取ってしまう。
const ATTRIBUTES: [&str; 12] = [
    "AXRole",
    "AXSubrole",
    "AXRoleDescription",
    "AXTitle",
    "AXDescription",
    "AXEnabled",
    "AXSelected",
    "AXExpanded",
    "AXPosition",
    "AXSize",
    "AXHidden",
    "AXChildren",
];

/// 相手の応答を待つ時間（秒）。
///
/// AX では、プロセス全体の待ち時間も決められるが、使わない。同時に動くほかの読み取りや監視、アプリのほかの所の
/// 待ち時間まで変えてしまう。部品（の取っ手）1 つずつに決める。
#[derive(Clone, Copy)]
struct Wait(f32);

impl Wait {
    fn until(deadline: Instant) -> Self {
        let left = deadline.saturating_duration_since(Instant::now());
        // 0 は「全体の設定に従う」の意味なので避ける。
        Self(left.as_secs_f32().max(0.01))
    }

    /// この取っ手で尋ねるときの待ち時間を決める。相手には問い合わせない。
    fn hold(self, element: &AXUIElement) {
        // 決められなくても、呼ぶ側は自分の時計で戻る。
        let _ = unsafe { element.set_messaging_timeout(self.0) };
    }
}

type Kids = CFRetained<CFArray<CFType>>;

/// 子の並びと、次に読む番号。
pub(crate) struct Cursor {
    kids: Kids,
    at: usize,
    /// 並びの親の役割。中の部品の種類が、これで決まることがある。
    parent: Parent,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Parent {
    Tabs,
    List,
    Other,
}

pub(crate) struct Backend {
    attributes: CFRetained<CFArray<CFString>>,
    /// 相手の応答を待つ時間。尋ねる部品ごとに設定する（下の `hold`）。
    wait: Wait,
    depth: Depth,
    window: Option<Window>,
    element: Option<CFRetained<AXUIElement>>,
    blocked: Blocklist,
    /// 部品の持ち主のプロセスごとの、読んでよいかの答え。
    owners: HashMap<i32, Result<(), Error>>,
    /// 読んでいる窓の位置。外にはみ出した（送って隠れた）部品を見分ける。
    frame: Rect,
}

impl super::Backend for Backend {
    /// 部品と、読んだときの親の役割。
    type Handle = (CFRetained<AXUIElement>, Parent);
    type Cursor = Cursor;

    fn new() -> Result<Self, Error> {
        permitted()?;
        let names: Vec<_> = ATTRIBUTES.map(CFString::from_static_str).into();
        Ok(Self {
            attributes: CFArray::from_retained_objects(&names),
            wait: Wait::until(Instant::now()),
            depth: Depth::Names,
            window: None,
            element: None,
            blocked: Blocklist::default(),
            owners: HashMap::new(),
            frame: Rect {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            },
        })
    }

    fn open(
        &mut self,
        window: Window,
        depth: Depth,
        blocked: &Blocklist,
        deadline: Instant,
    ) -> Result<(String, Cursor), Error> {
        permitted()?;
        self.wait = Wait::until(deadline);
        let (_, element, frame) = find(window, blocked, self.wait)?;
        self.depth = depth;
        self.frame = frame;
        self.window = Some(window);
        self.blocked = blocked.clone();
        self.owners.clear();
        let title = string(&element, "AXTitle", self.wait).map_err(fatal)?;
        let kids = attribute(&element, "AXChildren", self.wait)
            .map_err(fatal)?
            .and_then(list)
            .unwrap_or_else(CFArray::empty);
        self.element = Some(element);
        let cursor = Cursor {
            kids,
            at: 0,
            parent: Parent::Other,
        };
        Ok((title.unwrap_or_default(), cursor))
    }

    fn title(&mut self) -> Option<String> {
        let element = self.element.as_ref()?;
        string(element, "AXTitle", self.wait).ok().flatten()
    }

    fn step(
        &mut self,
        Cursor {
            kids,
            at: order,
            parent,
        }: Cursor,
        deadline: Instant,
    ) -> Result<Batch<Self::Handle, Cursor>, StepError> {
        let mut batch = Batch {
            nodes: Vec::new(),
            next: Vec::new(),
            late: false,
            missing: false,
        };
        let Some(element) = kids.get(order) else {
            return Ok(batch);
        };
        self.wait = Wait::until(deadline);
        batch.next.push(Next::Beside(Cursor {
            kids,
            at: order + 1,
            parent,
        }));
        let Ok(element) = element.downcast::<AXUIElement>() else {
            return Ok(batch);
        };
        let (raw, inside) = match self.describe(&element, parent) {
            Ok(found) => found,
            // 1 つが消えていても、並びの残りは読む。
            Err(StepError::Gone) => {
                batch.missing = true;
                return Ok(batch);
            }
            Err(error) => return Err(error),
        };
        if let Some(inside) = inside {
            if !raw.sealed && (self.depth == Depth::Contents || !raw.content) {
                batch.next.push(Next::Inside(0, inside));
            }
        }
        batch.nodes.push(Node {
            parent: None,
            order,
            raw,
            handle: (element, parent),
        });
        Ok(batch)
    }

    fn refresh(&mut self, handle: &Self::Handle, depth: Depth) -> Result<Raw, StepError> {
        self.depth = depth;
        self.wait = Wait::until(Instant::now() + Duration::from_millis(500));
        // 窓が動いたり、しまわれたりしているかもしれない。
        let window = self.window.ok_or(StepError::Gone)?;
        self.frame = information(window)
            .and_then(|(_, frame)| frame)
            .map_err(|_| StepError::Gone)?;
        self.describe(&handle.0, handle.1).map(|(raw, _)| raw)
    }

    fn watch(
        window: Window,
        blocked: &Blocklist,
        bell: &Arc<Bell>,
        ready: &Sender<Result<(), Error>>,
        stop: &Receiver<()>,
    ) {
        events::watch(window, blocked, bell, ready, stop);
    }
}

impl Backend {
    /// 窓の中に、別のプロセスの部品が埋め込まれていることがある。
    fn owner(&mut self, element: &AXUIElement) -> Result<(), Error> {
        let mut pid = 0;
        if unsafe { element.pid(NonNull::from(&mut pid)) } != AXError::Success {
            return Err(Error::Elevated);
        }
        if let Some(answer) = self.owners.get(&pid) {
            return *answer;
        }
        let answer = app_allowed(pid, &self.blocked);
        self.owners.insert(pid, answer);
        answer
    }

    fn describe(
        &mut self,
        element: &AXUIElement,
        parent: Parent,
    ) -> Result<(Raw, Option<Cursor>), StepError> {
        self.owner(element).map_err(StepError::Fatal)?;
        self.wait.hold(element);
        let mut out = std::ptr::null();
        check(unsafe {
            element.copy_multiple_attribute_values(
                self.attributes.as_ref(),
                AXCopyMultipleAttributeOptions(0),
                NonNull::from(&mut out),
            )
        })?;
        // SAFETY: 成功したので、持ち主がこちらに移った CFArray を指す。中身の型は、使うときに確かめる。
        let values = unsafe { owned(out) }.ok_or(StepError::Gone)?;
        let values = unsafe { CFRetained::cast_unchecked::<CFArray<CFType>>(values) };
        // 相手が対応していない項目は、AXError を包んだ AXValue か null 相当のものになり、下の型の確かめで落ちる。
        let get = |name: &str| {
            let at = ATTRIBUTES.iter().position(|a| *a == name)?;
            values.get(at)
        };
        let text = |name: &str| get(name).and_then(as_string).filter(|s| !s.is_empty());

        let role = text("AXRole").unwrap_or_default();
        let subrole = text("AXSubrole").unwrap_or_default();
        let kind = match (kind(&role, &subrole), parent) {
            // 種類の細かい所が読めなかった入力欄は、パスワードの欄として扱う。
            (Kind::TextBox, _) if get("AXSubrole").is_some_and(|v| unreadable(&v)) => {
                Kind::Password
            }
            (Kind::Radio, Parent::Tabs) => Kind::Tab,
            (Kind::Other | Kind::Text, Parent::List) if role != "AXScrollBar" => Kind::ListItem,
            (kind, _) => kind,
        };
        let content = match kind {
            Kind::Document => role != "AXWebArea",
            Kind::Other => role == "AXScrollBar",
            Kind::TextBox | Kind::Password | Kind::ComboBox | Kind::ColumnHeader | Kind::Link => {
                true
            }
            _ => kind.is_item(),
        };
        let wanted = kind.is_control() || (self.depth == Depth::Contents && kind != Kind::Other);

        let mut name = text("AXTitle").or_else(|| text("AXDescription"));
        // 窓を閉じる・しまう・広げるボタンには名前が無い。OS が付けた役割の説明（「閉じるボタン」など）を使う。
        let window_button = matches!(
            subrole.as_str(),
            "AXCloseButton" | "AXMinimizeButton" | "AXZoomButton" | "AXFullScreenButton"
        );
        if name.is_none() && window_button {
            name = text("AXRoleDescription");
        }
        let mut value = None;
        let mut sealed = kind == Kind::Password;
        let mut checked = None;
        let mut selected = get("AXSelected").as_deref().and_then(as_bool);
        let mut actions = Actions::default();
        if wanted {
            if name.is_none() {
                // Finder のアイコンは、ファイルの名前を別の項目に持つ（絵は「中身も」でだけ返す）。
                name = if role == "AXImage" {
                    string(element, "AXFilename", self.wait)?
                } else {
                    label(element, self.wait)?
                };
            }
            // 値を尋ねるのは、値が状態を表すものと、「中身も」のときの入力欄と文だけ。入力欄では、ふつうの欄だと
            // 確かめられたときだけ尋ね、中を読む（入れた文字を、中の文の部品として出すアプリがありうる）。
            if self.depth == Depth::Contents && is_field(kind) {
                sealed = !is_plain(element, &role, get("AXSubrole").as_deref())?;
            }
            let state = matches!(kind, Kind::Checkbox | Kind::Radio | Kind::Tab);
            let reads = self.depth == Depth::Contents
                && matches!(
                    kind,
                    Kind::TextBox | Kind::ComboBox | Kind::Slider | Kind::Text
                );
            let asks = state || (reads && !sealed);
            let raw = if asks {
                attribute(element, "AXValue", self.wait)?
            } else {
                None
            };
            if state {
                let number = raw.as_deref().and_then(as_number);
                if kind == Kind::Checkbox {
                    checked = number.map(|n| match n {
                        0 => Checked::Off,
                        1 => Checked::On,
                        _ => Checked::Mixed,
                    });
                } else {
                    selected = number.map(|n| n != 0);
                }
            } else if let Some(raw) = raw {
                let shown = shown(&raw);
                if kind == Kind::Text {
                    // 見出しの値は段の番号で、絵には値が無いので、名前の方を使う。
                    name = if role != "AXStaticText" {
                        name
                    } else {
                        shown.or(name)
                    };
                } else {
                    value = shown;
                }
            }
            actions = self.actions(element, kind)?;
        }

        let rect = place(get("AXPosition"), get("AXSize"));
        let hidden = get("AXHidden").as_deref().and_then(as_bool) == Some(true);
        let mut hasher = DefaultHasher::new();
        element.hash(&mut hasher);
        let id = hasher.finish();
        let raw = Raw {
            kind,
            name: name.unwrap_or_default(),
            value,
            enabled: get("AXEnabled")
                .as_deref()
                .and_then(as_bool)
                .unwrap_or(true),
            visible: !hidden && rect.is_some_and(|rect| overlaps(rect, self.frame)),
            checked,
            selected,
            expanded: get("AXExpanded").as_deref().and_then(as_bool),
            rect,
            actions,
            content,
            sealed,
            identity: vec![id as i32, (id >> 32) as i32],
        };
        let inside = get("AXChildren").and_then(list).map(|kids| Cursor {
            kids,
            at: 0,
            parent: match role.as_str() {
                "AXTabGroup" => Parent::Tabs,
                "AXList" => Parent::List,
                _ => Parent::Other,
            },
        });
        Ok((raw, inside))
    }

    fn actions(&self, element: &AXUIElement, kind: Kind) -> Result<Actions, StepError> {
        let mut out = std::ptr::null();
        let names = match check(unsafe { element.copy_action_names(NonNull::from(&mut out)) }) {
            // SAFETY: 成功したので、持ち主がこちらに移った CFArray を指す。
            Ok(()) => unsafe { owned(out) }
                .map(|names| unsafe { CFRetained::cast_unchecked::<CFArray<CFType>>(names) })
                .map(|names| names.iter().filter_map(as_string).collect::<Vec<_>>())
                .unwrap_or_default(),
            Err(StepError::Gone) => Vec::new(),
            Err(error) => return Err(error),
        };
        let has = |name: &str| names.iter().any(|n| n == name);
        let press = has("AXPress");
        let field = matches!(
            kind,
            Kind::TextBox | Kind::Password | Kind::ComboBox | Kind::Slider
        );
        Ok(Actions {
            press: press && !matches!(kind, Kind::Checkbox | Kind::Radio | Kind::Tab),
            toggle: press && kind == Kind::Checkbox,
            select: press && matches!(kind, Kind::Radio | Kind::Tab),
            expand: has("AXShowMenu") && matches!(kind, Kind::ComboBox),
            set_value: field && settable(element),
        })
    }
}

fn settable(element: &AXUIElement) -> bool {
    let mut out = 0;
    let name = CFString::from_static_str("AXValue");
    // 書ける欄かを尋ねるだけで、値は受け取らない。
    let error = unsafe { element.is_attribute_settable(&name, NonNull::from(&mut out)) };
    error == AXError::Success && out != 0
}

/// 欄の横に置かれた見出しの文。
fn label(element: &AXUIElement, wait: Wait) -> Result<Option<String>, StepError> {
    let title = attribute(element, "AXTitleUIElement", wait)?;
    let Some(Ok(title)) = title.map(CFRetained::downcast::<AXUIElement>) else {
        return Ok(None);
    };
    // 見出しは文の部品のはず。入力欄を指していたら、その値を名前として出してしまうので使わない。
    if string(&title, "AXRole", wait)?.as_deref() != Some("AXStaticText") {
        return Ok(None);
    }
    Ok(string(&title, "AXValue", wait)?.or(string(&title, "AXTitle", wait)?))
}

fn kind(role: &str, subrole: &str) -> Kind {
    match (role, subrole) {
        (_, "AXSecureTextField") => Kind::Password,
        (_, "AXTabButton") => Kind::Tab,
        (_, "AXSwitch" | "AXToggle") => Kind::Checkbox,
        (_, "AXSortButton") => Kind::ColumnHeader,
        ("AXButton" | "AXMenuButton" | "AXDisclosureTriangle" | "AXColorWell", _) => Kind::Button,
        ("AXPopUpButton" | "AXComboBox", _) => Kind::ComboBox,
        ("AXMenuItem" | "AXMenuBarItem", _) => Kind::MenuItem,
        ("AXCheckBox", _) => Kind::Checkbox,
        ("AXRadioButton", _) => Kind::Radio,
        ("AXTextField" | "AXTextArea" | "AXSearchField" | "AXDateTimeArea", _) => Kind::TextBox,
        ("AXSlider" | "AXIncrementor", _) => Kind::Slider,
        ("AXLink", _) => Kind::Link,
        ("AXRow", "AXOutlineRow") => Kind::TreeItem,
        ("AXRow", _) => Kind::ListItem,
        ("AXCell", _) => Kind::Cell,
        ("AXStaticText" | "AXHeading" | "AXImage", _) => Kind::Text,
        ("AXWebArea", _) => Kind::Document,
        _ => Kind::Other,
    }
}

/// 許可を確かめる。ここでは求めない（求める画面を出すのは `AXIsProcessTrustedWithOptions` に頼んだとき）。
/// 許可の無いまま AX のほかの関数を呼ぶと、OS が画面を出すおそれがあるので、必ず先に呼ぶ。
fn permitted() -> Result<(), Error> {
    if unsafe { AXIsProcessTrusted() } {
        Ok(())
    } else {
        Err(Error::PermissionRequired)
    }
}

/// 窓の持ち主のプロセスと、位置（見えていなければエラー）。
fn information(window: Window) -> Result<(i32, Result<Rect, Error>), Error> {
    let id = u32::try_from(window.raw()).map_err(|_| Error::WindowClosed)?;
    let info = CGWindowListCopyWindowInfo(CGWindowListOption::OptionIncludingWindow, id)
        // SAFETY: この関数は、辞書の配列を返す。
        .map(|info| unsafe { CFRetained::cast_unchecked::<CFArray<CFType>>(info) })
        .and_then(|info| info.get(0))
        .and_then(dictionary)
        .ok_or(Error::WindowClosed)?;
    let (pid_key, bounds_key, shown_key) =
        unsafe { (kCGWindowOwnerPID, kCGWindowBounds, kCGWindowIsOnscreen) };
    let pid = info.get(pid_key).as_deref().and_then(as_number);
    let pid = pid
        .and_then(|pid| i32::try_from(pid).ok())
        .ok_or(Error::WindowClosed)?;
    let shown = info.get(shown_key).as_deref().and_then(as_bool) == Some(true);
    let bounds = info.get(bounds_key).and_then(dictionary).filter(|_| shown);
    let side = |name: &'static str| {
        let value = bounds.as_ref()?.get(&CFString::from_static_str(name))?;
        as_number(&value).and_then(|n| i32::try_from(n).ok())
    };
    let frame = (|| {
        Some(Rect {
            x: side("X")?,
            y: side("Y")?,
            width: side("Width")?,
            height: side("Height")?,
        })
    })();
    Ok((pid, frame.ok_or(Error::NotVisible)))
}

/// 窓の番号から、読んでよいかを確かめて、AX の窓を探す。
fn find(
    window: Window,
    blocked: &Blocklist,
    wait: Wait,
) -> Result<(i32, CFRetained<AXUIElement>, Rect), Error> {
    permitted()?;
    let (pid, frame) = information(window)?;
    app_allowed(pid, blocked)?;
    let frame = frame?;

    // 窓の番号から AX の窓を引く公開の口は無いので、位置と大きさで探す。
    let app = unsafe { AXUIElement::new_application(pid) };
    let windows = attribute(&app, "AXWindows", wait)
        .map_err(fatal)?
        .and_then(list);
    let mut same = Vec::new();
    for candidate in windows.iter().flat_map(|windows| windows.iter()) {
        let Ok(candidate) = candidate.downcast::<AXUIElement>() else {
            continue;
        };
        let position = attribute(&candidate, "AXPosition", wait).map_err(fatal)?;
        let size = attribute(&candidate, "AXSize", wait).map_err(fatal)?;
        if place(position, size).is_some_and(|rect| near(rect, frame)) {
            same.push(candidate);
        }
    }
    match (same.pop(), same.is_empty()) {
        (Some(found), true) => Ok((pid, found, frame)),
        (Some(_), false) => Err(Error::Ambiguous),
        (None, _) => Err(Error::NotVisible),
    }
}

fn app_allowed(pid: i32, blocked: &Blocklist) -> Result<(), Error> {
    if u32::try_from(pid) == Ok(std::process::id()) {
        return Err(Error::Blocked(BlockReason::Shiki));
    }
    let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid);
    let bundle = app.as_ref().and_then(|app| app.bundleIdentifier());
    let bundle = bundle.map(|s| s.to_string());
    let file = program(pid);
    if bundle.is_none() && file.is_none() {
        // どのアプリか分からないものは読まない。
        return Err(Error::Elevated);
    }
    let reason = bundle.iter().chain(&file).find_map(|n| blocked.app(n));
    reason.map_or(Ok(()), |reason| Err(Error::Blocked(reason)))
}

/// プロセスの実行ファイルの名前。
fn program(pid: i32) -> Option<String> {
    let mut path = [0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: 書き込む先と、その大きさを渡している。返るのは書いた長さ。
    let length = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    let path = path.get(..usize::try_from(length).ok()?)?;
    let name = path
        .rsplit(|b| *b == b'/')
        .next()
        .filter(|n| !n.is_empty())?;
    Some(String::from_utf8_lossy(name).into_owned())
}

fn near(a: Rect, b: Rect) -> bool {
    [
        (a.x, b.x),
        (a.y, b.y),
        (a.width, b.width),
        (a.height, b.height),
    ]
    .iter()
    .all(|(a, b)| (a - b).abs() <= 1)
}

fn overlaps(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
}

fn place(position: Option<CFRetained<CFType>>, size: Option<CFRetained<CFType>>) -> Option<Rect> {
    let position = position?.downcast::<AXValue>().ok()?;
    let size = size?.downcast::<AXValue>().ok()?;
    let (mut at, mut extent) = (CGPoint::ZERO, CGSize::ZERO);
    // SAFETY: 型の番号と、受け取る変数の型を合わせてある。中身の型が違えば false が返り、何も書かれない。
    let known = unsafe {
        position.value(AXValueType::CGPoint, NonNull::from(&mut at).cast())
            && size.value(AXValueType::CGSize, NonNull::from(&mut extent).cast())
    };
    let rect = Rect {
        x: at.x.round() as i32,
        y: at.y.round() as i32,
        width: extent.width.round() as i32,
        height: extent.height.round() as i32,
    };
    (known && rect.width > 0 && rect.height > 0).then_some(rect)
}

/// 1 つの項目を尋ねる。相手が対応していなければ `None`。
fn attribute(
    element: &AXUIElement,
    name: &'static str,
    wait: Wait,
) -> Result<Option<CFRetained<CFType>>, StepError> {
    wait.hold(element);
    let mut out = std::ptr::null();
    let name = CFString::from_static_str(name);
    match unsafe { element.copy_attribute_value(&name, NonNull::from(&mut out)) } {
        // SAFETY: 成功したので、持ち主がこちらに移ったオブジェクトを指す（null のこともある）。
        AXError::Success => Ok(unsafe { owned(out) }),
        AXError::NoValue | AXError::AttributeUnsupported | AXError::Failure => Ok(None),
        error => check(error).map(|()| None),
    }
}

fn string(
    element: &AXUIElement,
    name: &'static str,
    wait: Wait,
) -> Result<Option<String>, StepError> {
    Ok(attribute(element, name, wait)?
        .and_then(as_string)
        .filter(|s| !s.is_empty()))
}

/// 「Copy」の関数が返したものを受け取る。
///
/// # Safety
/// `pointer` は null か、持ち主がこちらに移った、有効な CF のオブジェクトを指すこと。1 つにつき 1 度だけ呼ぶ。
unsafe fn owned<T: objc2_core_foundation::Type>(pointer: *const T) -> Option<CFRetained<T>> {
    NonNull::new(pointer.cast_mut()).map(|p| unsafe { CFRetained::from_raw(p) })
}

fn as_string(value: CFRetained<CFType>) -> Option<String> {
    value.downcast_ref::<CFString>().map(ToString::to_string)
}

/// 値を文字にする。
fn shown(value: &CFType) -> Option<String> {
    if let Some(text) = value.downcast_ref::<CFString>() {
        return Some(text.to_string());
    }
    // つまみの位置などは小数なので、整数に丸めない（丸めると、動いたことが分からない）。
    let number = value.downcast_ref::<CFNumber>().and_then(CFNumber::as_f64);
    number.map(|n| n.to_string())
}

/// 文字を入れる欄か。
fn is_field(kind: Kind) -> bool {
    matches!(kind, Kind::TextBox | Kind::ComboBox)
}

/// パスワードの欄ではないと確かめられるか。`subrole` は、まとめて尋ねたときの答え。
fn is_plain(
    element: &AXUIElement,
    role: &str,
    subrole: Option<&CFType>,
) -> Result<bool, StepError> {
    // 何行も書ける欄と、選ぶだけの欄には、伏せ字の形が無い。
    if matches!(role, "AXTextArea" | "AXPopUpButton") {
        return Ok(true);
    }
    let known = subrole.is_some_and(|value| {
        value.downcast_ref::<CFString>().is_some() || failure(value) == Some(AXError::NoValue)
    });
    // 「対応していない」だけでは、印が無いのか、答えられないのか分からない。項目の一覧に載せていれば、無いと読む。
    Ok(known || names(element)?.iter().any(|name| name == "AXSubrole"))
}

/// 部品が持つ項目の名前。中身は尋ねない。
fn names(element: &AXUIElement) -> Result<Vec<String>, StepError> {
    let mut out = std::ptr::null();
    check(unsafe { element.copy_attribute_names(NonNull::from(&mut out)) })?;
    // SAFETY: 成功したので、持ち主がこちらに移った CFArray を指す。
    let names = unsafe { owned(out) }
        .map(|names| unsafe { CFRetained::cast_unchecked::<CFArray<CFType>>(names) });
    Ok(names
        .map(|names| names.iter().filter_map(as_string).collect())
        .unwrap_or_default())
}

/// 項目の代わりに失敗が入っているか。「無い」「対応していない」は失敗に数えない。
fn unreadable(value: &CFType) -> bool {
    failure(value)
        .is_some_and(|error| !matches!(error, AXError::NoValue | AXError::AttributeUnsupported))
}

/// まとめて尋ねたときに、項目の代わりに入っている失敗。
fn failure(value: &CFType) -> Option<AXError> {
    let value = value.downcast_ref::<AXValue>()?;
    let mut error = AXError::Success;
    // SAFETY: 型の番号と、受け取る変数の型を合わせてある。中身の型が違えば false が返り、何も書かれない。
    let failed = unsafe { value.value(AXValueType::AXError, NonNull::from(&mut error).cast()) };
    failed.then_some(error)
}

fn as_bool(value: &CFType) -> Option<bool> {
    value.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool)
}

fn as_number(value: &CFType) -> Option<i64> {
    let number = value.downcast_ref::<CFNumber>();
    let number = number.and_then(|n| n.as_i64().or_else(|| n.as_f64().map(|n| n as i64)));
    number.or_else(|| as_bool(value).map(i64::from))
}

fn list(value: CFRetained<CFType>) -> Option<Kids> {
    let array = value.downcast::<CFArray>().ok()?;
    // SAFETY: AX が返す配列の中身は、すべて CF のオブジェクト。
    Some(unsafe { CFRetained::cast_unchecked(array) })
}

fn dictionary(value: CFRetained<CFType>) -> Option<CFRetained<CFDictionary<CFString, CFType>>> {
    let found = value.downcast::<CFDictionary>().ok()?;
    // SAFETY: 窓の情報の辞書は、鍵が CFString、中身が CF のオブジェクト。
    Some(unsafe { CFRetained::cast_unchecked(found) })
}

fn check(error: AXError) -> Result<(), StepError> {
    match error {
        AXError::Success => Ok(()),
        AXError::CannotComplete => Err(StepError::TimedOut),
        AXError::APIDisabled => Err(StepError::Fatal(Error::PermissionRequired)),
        AXError::IllegalArgument => Err(StepError::Fatal(Error::Os(error.0))),
        // 部品が消えたか、尋ねた項目に答えられない。
        _ => Err(StepError::Gone),
    }
}

fn fatal(error: StepError) -> Error {
    match error {
        StepError::Gone => Error::WindowClosed,
        StepError::TimedOut => Error::NotResponding,
        StepError::Fatal(error) => error,
    }
}
