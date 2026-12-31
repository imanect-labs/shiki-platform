fn main() {
    // 自前のコマンドも権限（capabilities/）の対象にする。ここに書かないと、同梱画面からの呼び出しは
    // 検査なしで通ってしまう。
    let attributes =
        tauri_build::Attributes::new().app_manifest(tauri_build::AppManifest::new().commands(&[
            "setup_state",
            "connect",
            "cancel_setup",
        ]));
    if let Err(error) = tauri_build::try_build(attributes) {
        println!("cargo::error={error:#}");
    }
}
