"""スクリーンショットを撮るために、トレイのメニューを開く口を足す（一時的なもの）。"""
import pathlib
p = pathlib.Path("desktop/app/src/e2e.rs"); s = p.read_text(encoding="utf-8")
s = s.replace("    Exit,\n}", "    Exit,\n    TrayMenu,\n}", 1)
s = s.replace("        Command::Exit => {", "        Command::TrayMenu => {\n            if let Some(tray) = app.tray_by_id(\"shiki\") { println!(\"{:?} {:?}\", tray.rect(), tray.show_menu()); }\n            json!({})\n        }\n        Command::Exit => {", 1)
p.write_text(s, encoding="utf-8")
