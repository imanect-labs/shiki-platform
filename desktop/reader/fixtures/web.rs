//! 試験用の WebView2 の画面。
#![allow(dead_code)]

use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::windows::EventLoopBuilderExtWindows;
use tao::window::WindowBuilder;

const PAGE: &str = r#"<!doctype html><meta charset=utf-8><title>PAGE-MARK</title>
<nav role=menubar><span role=menuitem tabindex=0>File</span></nav>
<button>Save</button> <button disabled>Locked</button>
<label><input type=checkbox checked>Auto save</label>
<label>Your name <input value="VALUE-MARK"></label>
<label>Secret code <input value="HIDDEN-MARK" type=password></label>
<div role=tablist><button role=tab aria-selected=true>General</button><button role=tab>Detail</button></div>
<ul><li>ITEM-MARK <button>Remove ITEM-MARK</button></ul>
<table border=1><tr><th>COLUMN-MARK<tr><td>CELL-MARK</table>
<p>BODY-MARK</p><a href="https://example.com/">LINK-MARK</a>"#;

pub fn run() -> ! {
    let events = EventLoopBuilder::new().with_any_thread(true).build();
    let window = WindowBuilder::new()
        .with_title("TITLE-MARK - Web")
        .build(&events)
        .unwrap();
    let data = std::env::temp_dir().join(format!("reader-fixture-{}", std::process::id()));
    let mut context = wry::WebContext::new(Some(data));
    let view = wry::WebViewBuilder::new_with_web_context(&mut context)
        .with_html(PAGE)
        .build(&window)
        .unwrap();
    events.run(move |event, _, flow| {
        let _ = &view;
        *flow = ControlFlow::Wait;
        if let Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } = event
        {
            *flow = ControlFlow::Exit;
        }
    })
}
