//! 右クリックのメニューから、ブラウザの項目（戻る・再読み込み・検証など）を外す。
//!
//! WebView が出すメニューの中身だけを変える。ページが独自のメニューを出したときは、WebView がここを呼ばない。

/// メニューの 1 項目。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item {
    Keep,
    Drop,
    Separator,
}

/// 外す項目の番号を、後ろから順に返す（前から外すと番号がずれる）。余った区切り線も外す。
pub fn removals(items: &[Item]) -> Vec<usize> {
    let mut removed = Vec::new();
    // 後ろから見て、残す項目に出会ってからの区切り線だけを、続けて 1 本まで残す。
    let mut after_item = false;
    let mut pending = None;
    for (index, item) in items.iter().enumerate().rev() {
        match item {
            Item::Drop => removed.push(index),
            Item::Keep => {
                after_item = true;
                pending = None;
            }
            Item::Separator if after_item && pending.is_none() => pending = Some(index),
            Item::Separator => removed.push(index),
        }
    }
    // 先頭に残った区切り線。
    removed.extend(pending);
    removed.sort_unstable_by(|a, b| b.cmp(a));
    removed
}

/// WebView2 の項目の名前（英語の表示名を lowerCamelCase にしたもの）。
/// 版を上げて増える項目がブラウザのものでも出ないよう、残すものだけを挙げる。
#[cfg(any(windows, test))]
pub fn keep_on_windows(name: &str) -> bool {
    matches!(
        name,
        "undo"
            | "redo"
            | "cut"
            | "copy"
            | "paste"
            | "pasteAsPlainText"
            | "pasteAndMatchStyle"
            | "selectAll"
            | "emoji"
            | "spellCheck"
            | "copyLink"
            | "copyLinkLocation"
            | "copyEmailAddress"
            | "saveLinkAs"
            | "copyImage"
            | "copyImageLocation"
            | "copyImageLink"
            | "saveImageAs"
            | "copyVideoFrame"
            | "saveVideoFrameAs"
            | "copyVideoLink"
            | "copyAudioLink"
            | "saveVideoAs"
            | "saveAudioAs"
            | "saveMediaAs"
    )
}

/// WebKit の項目の識別子。macOS のメニューには、OS やほかのアプリが足す名前の無い項目（辞書・サービスなど）も
/// 混じるので、ブラウザのものだけを挙げて外す。
#[cfg(any(target_os = "macos", test))]
pub fn drop_on_macos(identifier: &str) -> bool {
    matches!(
        identifier.trim_start_matches('_'),
        "WKMenuItemIdentifierGoBack"
            | "WKMenuItemIdentifierGoForward"
            | "WKMenuItemIdentifierReload"
            | "WKMenuItemIdentifierInspectElement"
            | "WKMenuItemIdentifierOpenLink"
            | "WKMenuItemIdentifierOpenLinkInNewWindow"
            | "WKMenuItemIdentifierOpenImageInNewWindow"
            | "WKMenuItemIdentifierOpenFrameInNewWindow"
            | "WKMenuItemIdentifierOpenMediaInNewWindow"
            | "WKMenuItemIdentifierSearchWeb"
    )
}

#[cfg(windows)]
pub use windows_menu::trim;

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows_menu {
    use tauri::webview::PlatformWebview;
    use webview2_com::ContextMenuRequestedEventHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2ContextMenuItemCollection, ICoreWebView2ContextMenuRequestedEventArgs,
        ICoreWebView2_11, COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND,
        COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR,
    };
    use windows::core::{Interface, Result, PWSTR};

    use super::{keep_on_windows, removals, Item};

    /// 窓の WebView に付ける。古い WebView2 でできなければ、もとのメニューのままにする。
    pub fn trim(webview: &PlatformWebview) {
        // SAFETY: Tauri が渡す、生きている窓の WebView2 を主スレッドで使う。
        let added = unsafe {
            webview
                .controller()
                .CoreWebView2()
                .and_then(|core| core.cast::<ICoreWebView2_11>())
                .and_then(|core| {
                    let handler =
                        ContextMenuRequestedEventHandler::create(Box::new(|_, args| match args {
                            Some(args) => edit(&args),
                            None => Ok(()),
                        }));
                    core.add_ContextMenuRequested(&handler, &mut 0)
                })
        };
        if let Err(error) = added {
            eprintln!("右クリックのメニューを変えられませんでした: {error}");
        }
    }

    /// SAFETY: 呼ぶ側は、WebView2 が渡した引数を、その場で主スレッドから渡す。
    unsafe fn edit(args: &ICoreWebView2ContextMenuRequestedEventArgs) -> Result<()> {
        let menu = args.MenuItems()?;
        let items = read(&menu)?;
        let kinds: Vec<_> = items.iter().map(|(kind, _)| *kind).collect();
        let removed = removals(&kinds);
        for index in &removed {
            menu.RemoveValueAtIndex(u32::try_from(*index)?)?;
        }
        if removed.len() == items.len() {
            // 何も残らないなら、空のメニューを出さない。
            args.SetHandled(true)?;
        }
        #[cfg(feature = "e2e")]
        {
            let names = |items: Vec<(Item, String)>| {
                let names: Vec<_> = items.into_iter().map(|(_, name)| name).collect();
                names.join(",")
            };
            crate::e2e::log("context-menu-before", &names(items));
            crate::e2e::log("context-menu", &names(read(&menu)?));
            // 出したままだと、テストを進められない。
            args.SetHandled(true)?;
        }
        Ok(())
    }

    unsafe fn read(menu: &ICoreWebView2ContextMenuItemCollection) -> Result<Vec<(Item, String)>> {
        let mut count = 0;
        menu.Count(&mut count)?;
        (0..count)
            .map(|index| {
                let item = menu.GetValueAtIndex(index)?;
                let mut kind = COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND::default();
                item.Kind(&mut kind)?;
                let mut name = PWSTR::null();
                item.Name(&mut name)?;
                let name = webview2_com::take_pwstr(name);
                let kind = if kind == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR {
                    Item::Separator
                } else if keep_on_windows(&name) {
                    Item::Keep
                } else {
                    Item::Drop
                };
                Ok((kind, name))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::Item::{Drop, Keep, Separator};
    use super::*;

    fn left(items: &[Item]) -> Vec<Item> {
        let mut left = items.to_vec();
        for index in removals(items) {
            left.remove(index);
        }
        left
    }

    #[test]
    fn no_stray_separators_are_left() {
        assert_eq!(left(&[Drop, Drop, Separator, Drop]), []);
        assert_eq!(left(&[Drop, Separator, Keep, Separator, Drop]), [Keep]);
        assert_eq!(
            left(&[Keep, Separator, Drop, Separator, Separator, Keep]),
            [Keep, Separator, Keep]
        );
        assert_eq!(left(&[Keep, Separator, Keep]), [Keep, Separator, Keep]);
        assert_eq!(left(&[]), []);
    }

    #[test]
    fn browser_items_are_dropped_and_text_items_kept() {
        for name in [
            "back",
            "forward",
            "reload",
            "saveAs",
            "print",
            "inspectElement",
            "other",
        ] {
            assert!(!keep_on_windows(name), "{name}");
        }
        for name in ["copy", "paste", "selectAll", "saveLinkAs", "saveImageAs"] {
            assert!(keep_on_windows(name), "{name}");
        }
        assert!(drop_on_macos("WKMenuItemIdentifierReload"));
        assert!(drop_on_macos("WKMenuItemIdentifierGoBack"));
        assert!(!drop_on_macos("WKMenuItemIdentifierCopy"));
        assert!(!drop_on_macos("WKMenuItemIdentifierDownloadImage"));
        assert!(!drop_on_macos(""));
    }
}
