//! Windows（UI Automation）。
//!
//! 部品を 1 つずつ尋ねると、そのたびに相手のアプリとの往復が要る。窓の全部を 1 回でまとめて取る方が速いが、
//! こちらが時間切れで諦めても、相手は頼まれた分を最後まで作り続ける。部品が 1 万個ある画面では、相手のアプリが
//! 20 秒ほど固まる（測った値は docs/desktop/ui-reader.md）。
//!
//! そこで、初めて読む窓は 1 つずつ読み、最後まで読めて部品が少ないと分かった窓だけ、次からまとめて取る。
//!
//! # `unsafe` について
//! `windows` クレートは、Win32 と COM の関数をすべて `unsafe` として出している。ここで呼ぶものは、
//! 渡す参照が呼び出しの間だけ生きていればよく、COM のオブジェクトは作ったスレッド（MTA）から出さない。
//! 生のポインタを読むのは `runtime_id` と `ints`（配列の中身）、`text_of`（文字列）、`integrity`（トークンの情報）で、
//! 理由をそこに書く。
#![allow(unsafe_code)]
// UI Automation の定数の名前は、Microsoft のまま使う。
#![allow(non_upper_case_globals)]

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::PWSTR;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, E_ACCESSDENIED, HANDLE, HWND, RECT,
};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, SAFEARRAY,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayGetLBound, SafeArrayGetUBound, SafeArrayUnaccessData,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken,
    QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Variant::{VARIANT, VT_ARRAY, VT_BOOL, VT_BSTR, VT_I4, VT_R8};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetAncestor, GetClassNameW, GetWindowTextW, GetWindowThreadProcessId,
    IsHungAppWindow, IsIconic, IsWindow, IsWindowVisible, GA_ROOT,
};

use crate::snapshot::{Actions, Checked, Kind, Rect};
use crate::tree::{Batch, Next, Node, Raw, StepError};
use crate::watch::Bell;
use crate::{BlockReason, Blocklist, Depth, Error, Window};

mod events;

/// 前に読んだときの部品がこの数以下の窓だけ、まとめて取る。
const BULK_NODES: usize = 400;
/// 覚えておく窓の数。
const KNOWN_WINDOWS: usize = 32;
/// 残り時間のうち、まとめて取る試みに使ってよい割合。残りは、1 つずつ読む形のために取っておく。
const BULK_SHARE: f32 = 0.45;
/// 文と値を読む長さ。返すときの上限（`tree`）より少し長く取り、切れたことが分かるようにする。
const TEXT_CHARS: i32 = 2_100;

/// UI Automation が、相手の応答を待ちきれなかったときの番号（`UIA_E_TIMEOUT`）。
const TIMED_OUT: i32 = 0x8013_1505_u32.cast_signed();
/// 部品がもう無い（`UIA_E_ELEMENTNOTAVAILABLE`）。
const NOT_AVAILABLE: i32 = 0x8004_0201_u32.cast_signed();

/// 1 つの部品について、まとめて取る項目。値（`ValueValue`）は入れない: パスワードの欄の値まで取ってしまう。
const PROPERTIES: &[UIA_PROPERTY_ID] = &[
    UIA_ControlTypePropertyId,
    UIA_NamePropertyId,
    UIA_IsEnabledPropertyId,
    UIA_IsOffscreenPropertyId,
    UIA_IsPasswordPropertyId,
    UIA_BoundingRectanglePropertyId,
    UIA_ProcessIdPropertyId,
    UIA_RuntimeIdPropertyId,
    UIA_IsInvokePatternAvailablePropertyId,
    UIA_ToggleToggleStatePropertyId,
    UIA_ExpandCollapseExpandCollapseStatePropertyId,
    UIA_SelectionItemIsSelectedPropertyId,
    UIA_ValueIsReadOnlyPropertyId,
    UIA_IsGridItemPatternAvailablePropertyId,
];

pub(crate) enum Cursor {
    /// 中を全部まとめて。
    All(IUIAutomationElement),
    /// 最初の子。
    First(IUIAutomationElement),
    /// 次の兄弟（と、その順番）。
    Next(IUIAutomationElement, usize),
}

/// 深さごとに、尋ね方を 1 度だけ作っておく。
struct Plan {
    all: IUIAutomationCacheRequest,
    one: IUIAutomationCacheRequest,
    walker: IUIAutomationTreeWalker,
}

/// まとめて取ると相手に作らせてしまう部品を、返さなかった中身も含めて数える途中。
struct Tally {
    key: (Window, Depth),
    seen: usize,
    left: Vec<Cursor>,
}

pub(crate) struct Backend {
    uia: IUIAutomation2,
    names: Plan,
    contents: Plan,
    depth: Depth,
    blocked: Blocklist,
    /// 部品の持ち主のプロセスごとの、読んでよいかの答え。
    owners: HashMap<i32, Result<(), Error>>,
    /// 窓ごとの、まとめて取ってよいか。分からない窓は入っていない。
    small: HashMap<(Window, Depth), bool>,
    window: Option<(Window, HWND)>,
    /// 今の読み取りで受け取った部品の数と、中を読まなかった部品。
    seen: usize,
    unread: Vec<IUIAutomationElement>,
    tally: Option<Tally>,
}

impl super::Backend for Backend {
    type Handle = IUIAutomationElement;
    type Cursor = Cursor;

    fn new() -> Result<Self, Error> {
        let uia = automation()?;
        Ok(Self {
            names: plan(&uia, Depth::Names).map_err(os)?,
            contents: plan(&uia, Depth::Contents).map_err(os)?,
            uia,
            depth: Depth::Names,
            blocked: Blocklist::default(),
            owners: HashMap::new(),
            small: HashMap::new(),
            window: None,
            seen: 0,
            unread: Vec::new(),
            tally: None,
        })
    }

    fn open(
        &mut self,
        window: Window,
        depth: Depth,
        blocked: &Blocklist,
        deadline: Instant,
    ) -> Result<(String, Cursor), Error> {
        let hwnd = allowed(window, blocked)?;
        self.depth = depth;
        self.blocked = blocked.clone();
        self.owners.clear();
        self.patience(deadline, 1.0);
        let root = unsafe { self.uia.ElementFromHandle(hwnd) }.map_err(|e| match failure(&e) {
            StepError::Gone => Error::WindowClosed,
            StepError::TimedOut => Error::NotResponding,
            StepError::Fatal(error) => error,
        })?;
        self.window = Some((window, hwnd));
        self.seen = 0;
        self.unread.clear();
        if self
            .tally
            .as_ref()
            .is_some_and(|t| t.key != (window, depth))
        {
            self.tally = None;
        }
        let cursor = if self.small.get(&(window, depth)) == Some(&true) {
            Cursor::All(root)
        } else {
            Cursor::First(root)
        };
        Ok((title(hwnd), cursor))
    }

    fn title(&mut self) -> Option<String> {
        self.window.map(|(_, hwnd)| title(hwnd))
    }

    fn finished(&mut self, complete: bool) {
        let Some((window, _)) = self.window else {
            return;
        };
        let key = (window, self.depth);
        let unread = std::mem::take(&mut self.unread);
        if self.seen > BULK_NODES {
            self.remember(key, false);
        } else if complete && !self.small.contains_key(&key) && self.tally.is_none() {
            // 返さなかった一覧や文書の中は、まだ数えていない。手の空いたときに数えてから決める。
            self.tally = Some(Tally {
                key,
                seen: self.seen,
                left: unread.into_iter().map(Cursor::First).collect(),
            });
        }
    }

    fn idle(&mut self) -> bool {
        let Some(mut tally) = self.tally.take() else {
            return false;
        };
        let Some(cursor) = tally.left.pop() else {
            self.remember(tally.key, true);
            return false;
        };
        self.patience(Instant::now() + Duration::from_millis(200), 1.0);
        let Plan { walker, one, .. } = match tally.key.1 {
            Depth::Names => &self.names,
            Depth::Contents => &self.contents,
        };
        let found = match &cursor {
            Cursor::First(from) => unsafe { walker.GetFirstChildElementBuildCache(from, one) },
            Cursor::Next(from, _) => unsafe { walker.GetNextSiblingElementBuildCache(from, one) },
            Cursor::All(_) => return false,
        };
        match present(found) {
            Ok(Some(element)) => {
                tally.seen += 1;
                tally.left.push(Cursor::Next(element.clone(), 0));
                tally.left.push(Cursor::First(element));
            }
            Ok(None) | Err(StepError::Gone) => {}
            // 数えきれない窓は、大きいものとして扱う。
            Err(_) => tally.seen = usize::MAX,
        }
        if tally.seen > BULK_NODES {
            self.remember(tally.key, false);
            return false;
        }
        self.tally = Some(tally);
        true
    }

    fn step(
        &mut self,
        cursor: Cursor,
        deadline: Instant,
    ) -> Result<Batch<IUIAutomationElement, Cursor>, StepError> {
        let (found, order) = match cursor {
            Cursor::All(root) => {
                self.patience(deadline, BULK_SHARE);
                let whole = unsafe { root.BuildUpdatedCache(&self.plan().all) };
                return match whole.map_err(|e| failure(&e)) {
                    Ok(whole) => {
                        self.patience(deadline, 1.0);
                        self.flatten(&whole, deadline)
                    }
                    Err(StepError::TimedOut) => {
                        // 前より大きくなったのかもしれない。この窓は、もうまとめて取らない。
                        if let Some((window, _)) = self.window {
                            self.remember((window, self.depth), false);
                        }
                        Ok(Batch {
                            nodes: Vec::new(),
                            next: vec![Next::Beside(Cursor::First(root))],
                            late: false,
                            missing: false,
                        })
                    }
                    Err(error) => Err(error),
                };
            }
            Cursor::First(parent) => {
                self.patience(deadline, 1.0);
                let Plan { walker, one, .. } = self.plan();
                let found = unsafe { walker.GetFirstChildElementBuildCache(&parent, one) };
                (found, 0)
            }
            Cursor::Next(before, order) => {
                self.patience(deadline, 1.0);
                let Plan { walker, one, .. } = self.plan();
                let found = unsafe { walker.GetNextSiblingElementBuildCache(&before, one) };
                (found, order)
            }
        };
        let mut batch = Batch {
            nodes: Vec::new(),
            next: Vec::new(),
            late: false,
            missing: false,
        };
        let Some(element) = present(found)? else {
            return Ok(batch);
        };
        let raw = self.describe(&element, deadline, &mut batch.late)?;
        batch
            .next
            .push(Next::Beside(Cursor::Next(element.clone(), order + 1)));
        self.seen += 1;
        if self.enters(&raw) {
            batch
                .next
                .push(Next::Inside(0, Cursor::First(element.clone())));
        } else if self.seen <= BULK_NODES {
            self.unread.push(element.clone());
        }
        batch.nodes.push(Node {
            parent: None,
            order,
            raw,
            handle: element,
        });
        Ok(batch)
    }

    fn refresh(&mut self, handle: &IUIAutomationElement, depth: Depth) -> Result<Raw, StepError> {
        self.depth = depth;
        let deadline = Instant::now() + Duration::from_millis(500);
        self.patience(deadline, 1.0);
        let element = unsafe { handle.BuildUpdatedCache(&self.plan().one) };
        self.describe(&element.map_err(|e| failure(&e))?, deadline, &mut false)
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
    fn plan(&self) -> &Plan {
        match self.depth {
            Depth::Names => &self.names,
            Depth::Contents => &self.contents,
        }
    }

    /// 相手の応答を待つ時間を、残り時間の `share` にする。
    fn patience(&self, deadline: Instant, share: f32) {
        let left = deadline
            .saturating_duration_since(Instant::now())
            .mul_f32(share);
        let ms = u32::try_from(left.as_millis()).unwrap_or(u32::MAX).max(10);
        // 設定できなくても、呼ぶ側は自分の時計で戻る。
        unsafe {
            self.uia.SetConnectionTimeout(ms).ok();
            self.uia.SetTransactionTimeout(ms).ok();
        }
    }

    fn remember(&mut self, key: (Window, Depth), small: bool) {
        if self.small.len() >= KNOWN_WINDOWS {
            self.small.clear();
        }
        self.small.insert(key, small);
        self.tally = None;
    }

    /// 中を読む意味があるか。「名前だけ」で中を返さないものと、パスワードの欄の中は、読まない。
    fn enters(&self, raw: &Raw) -> bool {
        raw.kind != Kind::Password && (self.depth == Depth::Contents || !raw.content)
    }

    /// まとめて取った木を、親が先に来る並びにする。相手が作る木なので、再帰はしない。
    fn flatten(
        &mut self,
        root: &IUIAutomationElement,
        deadline: Instant,
    ) -> Result<Batch<IUIAutomationElement, Cursor>, StepError> {
        let mut batch = Batch {
            nodes: Vec::new(),
            next: Vec::new(),
            late: false,
            missing: false,
        };
        // （親, 部品, 中を返すか）。返さない中身も、相手に作らせた数として数える。
        let mut waiting = vec![(None, root.clone(), true)];
        while let Some((parent, element, wanted)) = waiting.pop() {
            let Some(children) = present(unsafe { element.GetCachedChildren() })? else {
                continue;
            };
            let count = unsafe { children.Length() }.map_err(|e| failure(&e))?;
            for n in 0..count {
                let child = unsafe { children.GetElement(n) }.map_err(|e| failure(&e))?;
                self.seen += 1;
                if !wanted {
                    waiting.push((None, child, false));
                    continue;
                }
                let raw = self.describe(&child, deadline, &mut batch.late)?;
                waiting.push((Some(batch.nodes.len()), child.clone(), self.enters(&raw)));
                batch.nodes.push(Node {
                    parent,
                    order: usize::try_from(n).unwrap_or_default(),
                    raw,
                    handle: child,
                });
            }
        }
        Ok(batch)
    }

    fn describe(
        &mut self,
        element: &IUIAutomationElement,
        deadline: Instant,
        late: &mut bool,
    ) -> Result<Raw, StepError> {
        self.owner(element).map_err(StepError::Fatal)?;
        let control = unsafe { element.CachedControlType() }.map_err(|e| failure(&e))?;
        let mut kind = kind(control);
        let grid = flag(element, UIA_IsGridItemPatternAvailablePropertyId) == Some(true);
        if grid && kind != Kind::ColumnHeader {
            kind = Kind::Cell;
        }
        // 分からないときは、パスワードの欄として扱う。
        let password =
            unsafe { element.CachedIsPassword() }.map_or(kind == Kind::TextBox, |b| b.into());
        if password {
            kind = Kind::Password;
        }
        let content = match kind {
            Kind::Document => !is_web(element, late),
            Kind::Other => control == UIA_ScrollBarControlTypeId,
            Kind::TextBox | Kind::Password | Kind::ComboBox | Kind::ColumnHeader | Kind::Link => {
                true
            }
            _ => kind.is_item(),
        };
        let toggle = number(element, UIA_ToggleToggleStatePropertyId);
        let expand = number(element, UIA_ExpandCollapseExpandCollapseStatePropertyId)
            .filter(|state| *state != ExpandCollapseState_LeafNode.0);
        let selected = flag(element, UIA_SelectionItemIsSelectedPropertyId);
        let read_only = flag(element, UIA_ValueIsReadOnlyPropertyId);
        let rect = unsafe { element.CachedBoundingRectangle() }
            .ok()
            .and_then(rect);
        let offscreen = unsafe { element.CachedIsOffscreen() }.is_ok_and(|b| b.into());

        let has_value = matches!(kind, Kind::TextBox | Kind::ComboBox | Kind::Slider)
            || (kind == Kind::Document && content);
        let mut value = None;
        if self.depth == Depth::Contents && has_value && !offscreen {
            if Instant::now() < deadline {
                value = if kind == Kind::Slider {
                    number_of(element, late).or_else(|| text_of(element, kind, late))
                } else {
                    text_of(element, kind, late)
                };
            } else {
                *late = true;
            }
        }
        Ok(Raw {
            kind,
            name: unsafe { element.CachedName() }.map_or_else(|_| String::new(), |s| s.to_string()),
            value,
            enabled: unsafe { element.CachedIsEnabled() }.is_ok_and(|b| b.into()),
            visible: !offscreen && rect.is_some(),
            checked: toggle.map(|state| match ToggleState(state) {
                ToggleState_On => Checked::On,
                ToggleState_Off => Checked::Off,
                _ => Checked::Mixed,
            }),
            selected,
            expanded: expand.map(|state| state != ExpandCollapseState_Collapsed.0),
            rect,
            actions: Actions {
                press: flag(element, UIA_IsInvokePatternAvailablePropertyId) == Some(true),
                toggle: toggle.is_some(),
                select: selected.is_some(),
                expand: expand.is_some(),
                // 数値のつまみは、文字列の値を持たないことが多い。
                set_value: read_only == Some(false)
                    || (kind == Kind::Slider && range_is_writable(element, late)),
            },
            content,
            identity: runtime_id(element),
        })
    }

    /// 窓の中に埋め込まれた、別のアプリの部品も確かめる。
    fn owner(&mut self, element: &IUIAutomationElement) -> Result<(), Error> {
        // 持ち主の分からない部品は読まない。
        let pid = unsafe { element.CachedProcessId() }.map_err(|_| Error::Elevated)?;
        if let Some(answer) = self.owners.get(&pid) {
            return *answer;
        }
        let answer = process_allowed(pid.cast_unsigned(), &self.blocked);
        self.owners.insert(pid, answer);
        answer
    }
}

/// このスレッドで UI Automation を使えるようにする。
fn automation() -> Result<IUIAutomation2, Error> {
    unsafe {
        // 座標を、拡大率で直されていない実際の画素で受け取る（このスレッドだけに効く）。
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .map_err(os)?;
        CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).map_err(os)
    }
}

fn plan(uia: &IUIAutomation2, depth: Depth) -> windows::core::Result<Plan> {
    unsafe {
        let mut filter = uia.ControlViewCondition()?;
        if depth == Depth::Names {
            // 返さない種類のうち、数が多いものは、はじめから受け取らない。
            for skip in [
                UIA_TextControlTypeId,
                UIA_ImageControlTypeId,
                UIA_SeparatorControlTypeId,
            ] {
                let is =
                    uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(skip.0))?;
                filter = uia.CreateAndCondition(&filter, &uia.CreateNotCondition(&is)?)?;
            }
        }
        let request = |scope| -> windows::core::Result<_> {
            let request = uia.CreateCacheRequest()?;
            for property in PROPERTIES {
                request.AddProperty(*property)?;
            }
            request.SetTreeFilter(&filter)?;
            request.SetTreeScope(scope)?;
            Ok(request)
        };
        Ok(Plan {
            all: request(TreeScope_Subtree)?,
            one: request(TreeScope_Element)?,
            walker: uia.CreateTreeWalker(&filter)?,
        })
    }
}

/// 読んでよい窓なら、一番外の窓を返す。
fn allowed(window: Window, blocked: &Blocklist) -> Result<HWND, Error> {
    let given = HWND(window.raw().cast_signed() as *mut _);
    unsafe {
        if !IsWindow(Some(given)).as_bool() {
            return Err(Error::WindowClosed);
        }
        let root = GetAncestor(given, GA_ROOT);
        let hwnd = if root.is_invalid() { given } else { root };
        for hwnd in [given, hwnd] {
            let mut class = [0; 256];
            let length = GetClassNameW(hwnd, &mut class);
            if let Some(reason) = Blocklist::class(&wide(&class, length)) {
                return Err(Error::Blocked(reason));
            }
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&raw mut pid));
            process_allowed(pid, blocked)?;
        }
        // ストアのアプリの窓は、外枠だけが別のプロセスのもの。中のアプリを確かめる。
        let inner = FindWindowExW(
            Some(hwnd),
            None,
            windows::core::w!("Windows.UI.Core.CoreWindow"),
            None,
        );
        if let Ok(inner) = inner {
            let mut pid = 0;
            GetWindowThreadProcessId(inner, Some(&raw mut pid));
            process_allowed(pid, blocked)?;
        }
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return Err(Error::NotVisible);
        }
        if IsHungAppWindow(hwnd).as_bool() {
            return Err(Error::NotResponding);
        }
        Ok(hwnd)
    }
}

/// 使い終わったら閉じる。
struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        // 閉じられなくても、できることは無い。
        unsafe { CloseHandle(self.0) }.ok();
    }
}

fn process_allowed(pid: u32, blocked: &Blocklist) -> Result<(), Error> {
    unsafe {
        if pid == GetCurrentProcessId() {
            return Err(Error::Blocked(BlockReason::Shiki));
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).map_err(|e| {
            if e.code() == ERROR_INVALID_PARAMETER.to_hresult() {
                Error::WindowClosed
            } else {
                Error::Elevated
            }
        })?;
        let process = Owned(process);
        let mut path = [0; 1024];
        let mut length = path.len() as u32;
        QueryFullProcessImageNameW(
            process.0,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &raw mut length,
        )
        .map_err(os)?;
        let path = wide(&path, length.cast_signed());
        if let Some(reason) = blocked.app(path.rsplit('\\').next().unwrap_or(&path)) {
            return Err(Error::Blocked(reason));
        }
        // 強い権限のアプリは、読めたとしても一部だけになる。何も出ない画面と区別が付くように、先に断る。
        match (integrity(process.0), integrity(GetCurrentProcess())) {
            (Some(theirs), Some(ours)) if theirs <= ours => Ok(()),
            _ => Err(Error::Elevated),
        }
    }
}

/// プロセスの権限の強さ（整合性レベル）。
fn integrity(process: HANDLE) -> Option<u32> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &raw mut token).ok()?;
        let token = Owned(token);
        // 中に SID が続くので、大きめに取る。先頭の構造体に合わせて 8 バイトの区切りに置く。
        let mut buffer = [0_u64; 16];
        let mut length = 0;
        GetTokenInformation(
            token.0,
            TokenIntegrityLevel,
            Some(buffer.as_mut_ptr().cast()),
            size_of_val(&buffer) as u32,
            &raw mut length,
        )
        .ok()?;
        // SAFETY: 成功したので、先頭に TOKEN_MANDATORY_LABEL があり、その SID は同じ buffer の中を指す。
        let label = &*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>();
        let sid = label.Label.Sid;
        let last = (*GetSidSubAuthorityCount(sid)).checked_sub(1)?;
        Some(*GetSidSubAuthority(sid, u32::from(last)))
    }
}

fn kind(control: UIA_CONTROLTYPE_ID) -> Kind {
    match control {
        UIA_ButtonControlTypeId | UIA_SplitButtonControlTypeId => Kind::Button,
        UIA_MenuItemControlTypeId => Kind::MenuItem,
        UIA_TabItemControlTypeId => Kind::Tab,
        UIA_CheckBoxControlTypeId => Kind::Checkbox,
        UIA_RadioButtonControlTypeId => Kind::Radio,
        UIA_EditControlTypeId => Kind::TextBox,
        UIA_ComboBoxControlTypeId => Kind::ComboBox,
        UIA_SliderControlTypeId | UIA_SpinnerControlTypeId => Kind::Slider,
        UIA_HyperlinkControlTypeId => Kind::Link,
        UIA_ListItemControlTypeId => Kind::ListItem,
        UIA_TreeItemControlTypeId => Kind::TreeItem,
        UIA_HeaderItemControlTypeId => Kind::ColumnHeader,
        UIA_DataItemControlTypeId => Kind::Cell,
        UIA_TextControlTypeId => Kind::Text,
        UIA_DocumentControlTypeId => Kind::Document,
        _ => Kind::Other,
    }
}

/// Web の画面か。Web では画面全体が「文書」になるので、中のボタンを読む。それ以外の文書の中は、人の書いた本文。
fn is_web(element: &IUIAutomationElement, late: &mut bool) -> bool {
    match unsafe { element.CurrentFrameworkId() } {
        Ok(id) => id == "Chrome" || id == "Gecko" || id == "InternetExplorer",
        Err(error) => {
            *late |= timed_out(&error);
            false
        }
    }
}

/// 入力欄の値か、文書の文。パスワードの欄では呼ばない。
fn text_of(element: &IUIAutomationElement, kind: Kind, late: &mut bool) -> Option<String> {
    unsafe {
        if matches!(kind, Kind::TextBox | Kind::Document) {
            // 長い文書でも、先頭だけを受け取れる。
            let text = element
                .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                .and_then(|pattern| pattern.DocumentRange())
                .and_then(|range| range.GetText(TEXT_CHARS));
            match text {
                Ok(text) => return Some(text.to_string()),
                Err(error) if timed_out(&error) => {
                    *late = true;
                    return None;
                }
                Err(_) => {}
            }
        }
        let value = element.GetCurrentPropertyValue(UIA_ValueValuePropertyId);
        let value = value.map_err(|error| *late |= timed_out(&error)).ok()?;
        // SAFETY: 型が文字列なので、bstrVal は value が生きている間、有効な文字列を指す。
        (value.vt() == VT_BSTR).then(|| value.Anonymous.Anonymous.Anonymous.bstrVal.to_string())
    }
}

/// 数値のつまみの値。対応していなければ `None`（既定の 0 で埋めさせない）。
fn number_of(element: &IUIAutomationElement, late: &mut bool) -> Option<String> {
    let value = live(element, UIA_RangeValueValuePropertyId, late)?;
    (value.vt() == VT_R8)
        .then(|| f64::try_from(&value).ok())
        .flatten()
        .map(|n| n.to_string())
}

fn range_is_writable(element: &IUIAutomationElement, late: &mut bool) -> bool {
    live(element, UIA_RangeValueIsReadOnlyPropertyId, late)
        .is_some_and(|value| value.vt() == VT_BOOL && bool::try_from(&value) == Ok(false))
}

/// 1 つの項目を、いま尋ねる。
fn live(element: &IUIAutomationElement, id: UIA_PROPERTY_ID, late: &mut bool) -> Option<VARIANT> {
    unsafe { element.GetCurrentPropertyValueEx(id, true) }
        .map_err(|error| *late |= timed_out(&error))
        .ok()
}

/// まとめて取った項目。相手が対応していなければ `None`（既定の値で埋めさせない）。
fn cached(element: &IUIAutomationElement, id: UIA_PROPERTY_ID) -> Option<VARIANT> {
    unsafe { element.GetCachedPropertyValueEx(id, true) }.ok()
}

fn flag(element: &IUIAutomationElement, id: UIA_PROPERTY_ID) -> Option<bool> {
    let value = cached(element, id)?;
    (value.vt() == VT_BOOL)
        .then(|| bool::try_from(&value).ok())
        .flatten()
}

fn number(element: &IUIAutomationElement, id: UIA_PROPERTY_ID) -> Option<i32> {
    let value = cached(element, id)?;
    (value.vt() == VT_I4)
        .then(|| i32::try_from(&value).ok())
        .flatten()
}

fn runtime_id(element: &IUIAutomationElement) -> Vec<i32> {
    cached(element, UIA_RuntimeIdPropertyId)
        .filter(|value| value.vt().0 == VT_ARRAY.0 | VT_I4.0)
        // SAFETY: 型が「i32 の配列」なので、parray は value が生きている間、有効な配列を指す。
        .and_then(|value| unsafe { ints(value.Anonymous.Anonymous.Anonymous.parray) })
        .unwrap_or_default()
}

/// i32 の 1 次元の配列を写す。
///
/// # Safety
/// `array` は、呼び出しの間ずっと有効な、i32 の配列を指すこと。
unsafe fn ints(array: *const SAFEARRAY) -> Option<Vec<i32>> {
    unsafe {
        let count = SafeArrayGetUBound(array, 1).ok()? - SafeArrayGetLBound(array, 1).ok()? + 1;
        let count = usize::try_from(count).ok()?;
        let mut data = std::ptr::null_mut();
        SafeArrayAccessData(array, &raw mut data).ok()?;
        // SAFETY: 鍵を掛けている間、data は count 個の i32 を指す。
        let out = std::slice::from_raw_parts(data.cast::<i32>(), count).to_vec();
        SafeArrayUnaccessData(array).ok()?;
        Some(out)
    }
}

fn rect(rect: RECT) -> Option<Rect> {
    let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
    (width > 0 && height > 0).then_some(Rect {
        x: rect.left,
        y: rect.top,
        width,
        height,
    })
}

/// 窓の題名。別のプロセスの窓でも、相手の応答を待たない。
fn title(hwnd: HWND) -> String {
    let mut title = vec![0; 8_192];
    let length = unsafe { GetWindowTextW(hwnd, &mut title) };
    wide(&title, length)
}

fn wide(buffer: &[u16], length: i32) -> String {
    let length = usize::try_from(length).unwrap_or(0).min(buffer.len());
    String::from_utf16_lossy(&buffer[..length])
}

/// 「無い」は、成功の番号の付いた失敗として返ってくる。
fn present<T>(found: windows::core::Result<T>) -> Result<Option<T>, StepError> {
    match found {
        Ok(found) => Ok(Some(found)),
        Err(e) if e.code().is_ok() => Ok(None),
        Err(e) => Err(failure(&e)),
    }
}

fn timed_out(error: &windows::core::Error) -> bool {
    error.code().0 == TIMED_OUT
}

fn failure(error: &windows::core::Error) -> StepError {
    match error.code() {
        code if code.0 == NOT_AVAILABLE => StepError::Gone,
        code if code.0 == TIMED_OUT => StepError::TimedOut,
        E_ACCESSDENIED => StepError::Fatal(Error::Elevated),
        code => StepError::Fatal(Error::Os(code.0)),
    }
}

#[allow(clippy::needless_pass_by_value)] // `map_err(os)` と書くため。
fn os(error: windows::core::Error) -> Error {
    Error::Os(error.code().0)
}
