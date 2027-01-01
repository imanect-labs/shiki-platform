# Shiki Desktop の配布物

[設計書](../shiki-desktop.md) §9〜§11 のうち、インストーラー、署名、公証の作り方。自動更新はまだ無い。
今作れるのは署名の無い試作で、名前は「Shiki Desktop Preview」。

| OS | 配布物 | 使う人 |
| --- | --- | --- |
| Windows（x64） | `…-setup.exe`（NSIS） | 利用者が自分の分を入れる。管理者の権限は要らない |
| Windows（x64） | `….msi` | 管理者が PC の全利用者へ配る |
| macOS（Apple シリコン・12.0 以降） | `….dmg` | 利用者が「アプリケーション」へ写す |

## 作り方

`desktop/` で実行する（Rust と Node が要る）。出来上がりは `target/release/bundle/`。

```bash
node installer/build.mjs
```

第三者ライセンスの一覧を作って同梱し、ビルドした PC のパスを実行ファイルに残さないように置き換える。
`npx tauri build` を直に使うと、この 2 つが抜ける。

## Windows

### 利用者ごとのインストーラー

```text
無人で入れる    "Shiki Desktop Preview_<版>_x64-setup.exe" /S
無人で消す      "%LOCALAPPDATA%\Shiki Desktop Preview\uninstall.exe" /S
データも消す    "%LOCALAPPDATA%\Shiki Desktop Preview\uninstall.exe" /S /DELETEAPPDATA
```

| 書くもの | 消すとき |
| --- | --- |
| `%LOCALAPPDATA%\Shiki Desktop Preview\`（`shiki-desktop.exe`・`uninstall.exe`・`THIRD-PARTY-LICENSES.txt`） | 消す |
| スタートメニューとデスクトップのショートカット | 消す |
| `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\Shiki Desktop Preview` | 消す |

### 管理者が配る MSI

管理者の権限で実行する。画面と文は日本語。

```text
無人で入れる・上げる  msiexec /i "Shiki Desktop Preview_<版>_x64_ja-JP.msi" /qn /norestart /l*v install.log
無人で消す            msiexec /x "<入れた版の .msi>" /qn /norestart /l*v uninstall.log
```

| 書くもの | 消すとき |
| --- | --- |
| `C:\Program Files\Shiki Desktop Preview\`（`shiki-desktop.exe`・`THIRD-PARTY-LICENSES.txt`・アンインストールのショートカット） | 消す |
| 全利用者のスタートメニューとパブリックのデスクトップのショートカット | 消す |
| `HKLM\SOFTWARE\Imanect Labs\Shiki Desktop Preview`（入れ先など） | 消す |
| Windows Installer のアンインストールの登録（`HKLM`） | 消す |

- 新しい版は古い版を置き換える。古い版は断る（終了コード 0 以外）。版は `x.y.z` の 3 つで比べる。
- 置き換えは upgrade code（`tauri.conf.json` の `bundle.windows.wix.upgradeCode`）で見分ける。**この値は変えない。**
- 利用者ごとの版も、無人では古い版を断る。画面で古い版を開くと、今の版を先に消してから入れる選択肢が出る。
- 利用者ごとの版を画面で上げるとき、最初から選ばれている「インストールする前にアンインストールする」のままだと、
  ログイン時の起動の登録も消える（Tauri のインストーラーの作り）。残すには「アンインストールしない」を選ぶ。
- 利用者ごとの版と MSI を両方入れると、2 つのアプリになる。MSI で配る PC では、利用者ごとの版を先に消す。

### ログイン時の起動、リンク、利用者のデータ

- ログイン時の起動（本人がトレイのメニューで入れる）は、アンインストールで消す。利用者ごとの版は `HKCU` の Run と
  StartupApproved の値。MSI は、サインイン中の利用者の値のうち、自分が入れた実行ファイルを指すものを消す。
  サインインしていない利用者の分は、指す先の無い値が残る（Windows は何もしない）。
- リンク（独自の URL）は登録していないので、消すものは無い。
- **利用者のデータは残す。** 場所は次の 2 つ。
  - `%APPDATA%\app.imanect.shiki.desktop.preview`（設定、窓の位置）
  - `%LOCALAPPDATA%\app.imanect.shiki.desktop.preview`（WebView2 のログインの状態やキャッシュ）
- 消すのは、本人が選んだときだけ。利用者ごとの版は、アンインストールの画面の「アプリケーションデータを削除する」か
  `/DELETEAPPDATA`。MSI は消さないので、要るときは利用者ごとに上の 2 つを削除する。
- WebView2 を入れた場合も、アンインストールでは消さない（ほかのアプリと共有する）。

## インターネットの無い PC の WebView2

Windows 11 と、ほとんどの Windows 10 には WebView2 が入っている。無い PC への入れ方を比べた。

| 方式 | 配る大きさ | ネット | 更新 |
| --- | --- | --- | --- |
| ブートストラッパー（今の既定） | 約 2 MB | 要る | WebView2 が自分で更新する |
| Evergreen のスタンドアロン | 約 280 MB | 要らない | 閉域では、管理者が新しいものを配り直す |
| 固定版を同梱 | 250 MB を超える（Microsoft の文書） | 要らない | このアプリが版を上げて配り直す。安全の修正もこちらの責任 |

**Evergreen のスタンドアロンを使う。** 固定版は、脆弱性の修正のたびにアプリを配り直すことになるので使わない。

- すすめ: 管理者が Microsoft の「Evergreen Standalone Installer（x64）」を一度配る
  （`MicrosoftEdgeWebView2RuntimeInstallerX64.exe /silent /install`）。アプリは、ふだんの MSI でよい。
- 1 つの配布物にしたいとき: GitHub の Actions →「Desktop」→ Run workflow で `webview2_offline` を入れる。
  `shiki-desktop-preview-windows-offline` に、同梱版のインストーラーと MSI ができる。手元では、`build.mjs` の後に
  次を実行する。約 280 MB をダウンロードし、出来上がりも同じだけ大きくなるので、毎回の CI では作らない。

```bash
npx --yes @tauri-apps/cli@2.13.1 bundle --bundles nsis,msi --config app/tauri.dist.conf.json --config app/tauri.offline.conf.json
```

## macOS

- **hardened runtime** を有効にして署名する（試作は、その場限りの ad-hoc 署名）。
- **entitlements は 1 つも持たない**（`app/Entitlements.plist` は空）。

| 機能 | 要らない理由 |
| --- | --- |
| Web の画面の JavaScript | WKWebView は Apple の別のプロセスで動く。JIT の例外は要らない |
| カメラ、マイク、位置情報 | 使っていない |
| 選んだファイルやフォルダ | サンドボックスにしていない。保護されたフォルダは、OS が下の理由を示して本人に尋ねる |
| 画面の取り込み、選択中のテキスト（予定） | OS の「画面収録」「アクセシビリティ」の許可で、entitlement ではない |
| 通知、ログイン項目 | entitlement は要らない |

端末の鍵を Secure Enclave に置くなら `keychain-access-groups` が要る。端末の登録（DT.1）を作るときに見直す。

- `Info.plist` に、ダウンロード、デスクトップ、書類、取り外せるディスクを使う理由を日本語で書いている。
- 最小の OS は 12.0。ログイン時の起動は 13 以降。
- 消すときは、先にメニューの「PC にログインしたら起動する」を切り、アプリをゴミ箱へ入れる。利用者のデータは残る。
  消すなら、次も削除する（どれも `~/Library/` の下。名前が `app.imanect.shiki.desktop.preview` で始まるもの）。
  - `Application Support`（設定、窓の位置）
  - `WebKit`・`HTTPStorages`（ログインの状態と Cookie）
  - `Caches`、`Preferences`（`.plist`）

出来上がりは、次で調べる。dmg は開いて一時フォルダへ写し、アプリは起動しない。

```bash
bash installer/check-macos.sh target/release/bundle/dmg/*.dmg
```

調べること: アーキテクチャ、`Info.plist` の値と版、署名と hardened runtime、entitlements が空、テスト用の口
（e2e フィーチャ）と WebView の開発者ツールが無い、利用者のフォルダのパスが残っていない、ライセンスの一覧がある。

## 署名と公証

### 用意するもの（持ち主が行う）

- macOS: Apple Developer Program の「Developer ID Application」の証明書と、公証に使う App Store Connect の API キー
  （または Apple ID とアプリ用パスワード）。
- Windows: コード署名の証明書。今の証明書は鍵を取り出せない形（HSM や署名サービス）で渡される。
  タイムスタンプのサーバー。

### 環境変数

`installer/sign.mjs` は、鍵と合言葉を環境変数だけから読む。何も無ければ、何も作らずに止まる。

| 変数 | 中身 |
| --- | --- |
| `SHIKI_MAC_SIGNING_IDENTITY` | 証明書の名前（`Developer ID Application: …`） |
| `APPLE_CERTIFICATE`・`APPLE_CERTIFICATE_PASSWORD` | 証明書（.p12 の base64）と合言葉。キーチェーンに入っていれば要らない |
| `APPLE_API_KEY`・`APPLE_API_ISSUER`・`APPLE_API_KEY_PATH` | 公証の API キー |
| `APPLE_ID`・`APPLE_PASSWORD`・`APPLE_TEAM_ID` | 公証の API キーを使わないとき |
| `SHIKI_WIN_SIGN_COMMAND` | 署名サービスのコマンド。JSON の配列で、署名するファイルを `"%1"` と書く。タイムスタンプも付けること |
| `SHIKI_WIN_CERTIFICATE_THUMBPRINT`・`SHIKI_WIN_TIMESTAMP_URL` | 証明書が Windows の証明書ストアから使えるとき（上のコマンドと、どちらか一方） |

```bash
node installer/sign.mjs
```

### 順番

1. 実行ファイルを作る。依存クレートのコードが動くので、署名の設定は渡さない。ただし、後の段と同じ PC で動くので、
   悪意のある依存がファイルや環境を書き換えて後で鍵を読むことまでは防げない。依存は `cargo deny` とレビューで見る。
2. 内側から署名する。macOS は中の実行ファイル → アプリ、Windows は実行ファイルと DLL → インストーラーと MSI。
   Windows はすべてタイムスタンプを付ける。
3. macOS は、アプリを公証して staple してから dmg に入れ、dmg も署名、公証、staple する。
4. 確かめる。macOS は `check-macos.sh --signed`、Windows は署名が有効でタイムスタンプがあること。

DLL をリソースとして足すと、この順では署名されない。足すときは `sign.mjs` を直す。

### CI で署名を有効にする（持ち主が手で行う）

`desktop.yml` の `sign` ジョブは、今は動かない。次の順で行う。順を変えると、守りの無い環境が自動で作られる。

1. Settings → Environments で `desktop-signing` を作り、承認者を決め、使えるブランチを `main` だけにする。
2. その**環境の** secret に入れる（リポジトリ全体の secret にはしない）。macOS は
   `DESKTOP_MAC_SIGNING_IDENTITY`・`DESKTOP_APPLE_CERTIFICATE`・`DESKTOP_APPLE_CERTIFICATE_PASSWORD`・
   `DESKTOP_APPLE_API_KEY_ID`・`DESKTOP_APPLE_API_ISSUER`・`DESKTOP_APPLE_API_KEY_P8`（.p8 の中身）。Windows は
   `DESKTOP_WIN_SIGN_COMMAND`、または `DESKTOP_WIN_CERTIFICATE_THUMBPRINT` と `DESKTOP_WIN_TIMESTAMP_URL`。
3. 署名サービスの道具が要る場合は、`sign` ジョブに入れる手順を足す（版とハッシュを固定する）。
4. Settings → Secrets and variables → Actions の Variables に `DESKTOP_SIGNING` = `enabled` を入れる。
5. Actions →「Desktop」→ Run workflow を `main` で実行し、承認する。

このリポジトリは公開なので、出来上がり（artifact）は GitHub にログインした誰でも取れる。署名したものを置いてよいかを、
有効にする前に決める。PR とマージキューの実行は、`sign` の条件に合わないので secret に届かない。

## 第三者ライセンス

`installer/licenses.mjs` が `cargo metadata` から、その OS の配布物に入るクレートの一覧と本文を作る。
`THIRD-PARTY-LICENSES.txt` として、Windows は入れ先、macOS は `Contents/Resources/` に入る。

- ライセンスの指定が無いクレートがあると失敗する。
- パッケージに本文の無いクレートには、`installer/licenses/` の本文を添える。当てはまる本文が無ければ失敗する。
- Cargo のクレートでないもの（Rust の標準ライブラリ、WebView2 のローダー）は、道具の中で足している。

## CI が確かめること

`desktop.yml` は、Windows と macOS のランナーで、作った配布物をそのまま確かめる。アプリは起動しない。

- Windows（`installer/test-windows.mjs`）: 両方のインストーラーで、無人で入れる → ファイル、登録、版 → 同じ版を
  上書き → 新しい版 → 古い版は断る → 消す → 利用者のデータだけが残る。ログイン時の起動は、値を書いて消えることを見る。
  入れた実行ファイルに、テスト用の口と利用者のフォルダのパスが無いことも見る。
  この道具は PC にアプリを入れて消すので、CI の外では `SHIKI_ALLOW_INSTALL_TEST=1` が要る。
- macOS: `check-macos.sh`。
- どちらの OS でもない場所: 道具の単体テスト（`node --test installer/*.test.mjs`）と、ライセンスの一覧を作れること。
