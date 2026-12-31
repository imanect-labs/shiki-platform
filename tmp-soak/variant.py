"""切り分けの版を作る（一時的なもの）。"""
import pathlib, sys
v = sys.argv[1]
def edit(path, *pairs):
    p = pathlib.Path(path); s = p.read_text()
    for a, b in pairs:
        assert a in s, (path, a); s = s.replace(a, b)
    p.write_text(s)
if v == "notray":
    edit("desktop/app/src/main.rs", ("tray::build(app.handle())", "Ok::<(), tauri::Error>(())"), (".menu(menu::build)", ""))
if v == "nomenu":
    edit("desktop/app/src/windows.rs", ("window.with_webview(|webview| crate::macos::trim_context_menu(&webview))?;", ""))
if v == "oldclose":
    edit("desktop/app/src/windows.rs", ("    setup.hide()?;\n    let setup = setup.clone();", "    if true { return setup.close(); }\n    let setup = setup.clone();"))
