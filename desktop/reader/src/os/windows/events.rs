//! 画面の変化の知らせ。相手のプロセスから、UI Automation のスレッドを通じて届く。

use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;

use windows::core::{implement, Ref};
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::*;

use super::{allowed, automation, os};
use crate::watch::Bell;
use crate::{Blocklist, Error, Window};

/// 知らせを受ける項目。値そのもの（`ValueValue`）は受け取らず、文の変化は下の `TextChanged` で知る。
const PROPERTIES: &[UIA_PROPERTY_ID] = &[
    UIA_NamePropertyId,
    UIA_IsEnabledPropertyId,
    UIA_IsOffscreenPropertyId,
    UIA_ToggleToggleStatePropertyId,
    UIA_ExpandCollapseExpandCollapseStatePropertyId,
    UIA_SelectionItemIsSelectedPropertyId,
];

const EVENTS: &[UIA_EVENT_ID] = &[
    UIA_MenuOpenedEventId,
    UIA_MenuClosedEventId,
    UIA_Text_TextChangedEventId,
    UIA_SelectionItem_ElementSelectedEventId,
];

/// 何が届いても、中身を見ずに鳴らすだけ。
#[implement(
    IUIAutomationEventHandler,
    IUIAutomationPropertyChangedEventHandler,
    IUIAutomationStructureChangedEventHandler
)]
struct Ringer(Arc<Bell>);

impl IUIAutomationEventHandler_Impl for Ringer_Impl {
    fn HandleAutomationEvent(
        &self,
        _: Ref<IUIAutomationElement>,
        _: UIA_EVENT_ID,
    ) -> windows::core::Result<()> {
        self.0.ring();
        Ok(())
    }
}

impl IUIAutomationPropertyChangedEventHandler_Impl for Ringer_Impl {
    fn HandlePropertyChangedEvent(
        &self,
        _: Ref<IUIAutomationElement>,
        _: UIA_PROPERTY_ID,
        _: &VARIANT,
    ) -> windows::core::Result<()> {
        self.0.ring();
        Ok(())
    }
}

impl IUIAutomationStructureChangedEventHandler_Impl for Ringer_Impl {
    fn HandleStructureChangedEvent(
        &self,
        _: Ref<IUIAutomationElement>,
        _: StructureChangeType,
        _: *const SAFEARRAY,
    ) -> windows::core::Result<()> {
        self.0.ring();
        Ok(())
    }
}

pub(super) fn watch(
    window: Window,
    blocked: &Blocklist,
    bell: &Arc<Bell>,
    ready: &Sender<Result<(), Error>>,
    stop: &Receiver<()>,
) {
    let begun = begin(window, blocked, bell);
    // 受け手がもう待っていなければ、下の `recv` がすぐに戻って片付ける。
    ready.send(begun.as_ref().map(|_| ()).map_err(|e| *e)).ok();
    if let Ok(uia) = begun {
        stop.recv().ok();
        // 相手が応答しないと戻らないことがあるが、待つのはこのスレッドだけ。
        unsafe { uia.RemoveAllEventHandlers() }.ok();
    }
}

fn begin(window: Window, blocked: &Blocklist, bell: &Arc<Bell>) -> Result<IUIAutomation2, Error> {
    let hwnd = allowed(window, blocked)?;
    let uia = automation()?;
    unsafe {
        let root = uia.ElementFromHandle(hwnd).map_err(os)?;
        let ringer: IUIAutomationStructureChangedEventHandler = Ringer(Arc::clone(bell)).into();
        uia.AddStructureChangedEventHandler(&root, TreeScope_Subtree, None, &ringer)
            .map_err(os)?;
        let ringer: IUIAutomationPropertyChangedEventHandler = Ringer(Arc::clone(bell)).into();
        uia.AddPropertyChangedEventHandlerNativeArray(
            &root,
            TreeScope_Subtree,
            None,
            &ringer,
            PROPERTIES,
        )
        .map_err(os)?;
        let ringer: IUIAutomationEventHandler = Ringer(Arc::clone(bell)).into();
        for event in EVENTS {
            uia.AddAutomationEventHandler(*event, &root, TreeScope_Subtree, None, &ringer)
                .map_err(os)?;
        }
    }
    Ok(uia)
}
