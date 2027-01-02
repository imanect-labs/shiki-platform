#!/usr/bin/env bash
# 出来上がった .app か .dmg を調べる。dmg は、開いて一時フォルダへ写したものを調べる（PC には入れないし、起動もしない）。
#
#   bash installer/check-macos.sh [--signed] <Shiki….app | Shiki….dmg>
#
# --signed は、Developer ID の署名・タイムスタンプ・公証（staple）と Gatekeeper の判定も求める。
set -euo pipefail

signed=0
if [ "${1:-}" = "--signed" ]; then
  signed=1
  shift
fi
target="${1:?使い方: check-macos.sh [--signed] <.app か .dmg>}"
desktop="$(cd "$(dirname "$0")/.." && pwd)"

work="$(mktemp -d)"
mounted=""
cleanup() {
  [ -z "$mounted" ] || hdiutil detach "$mounted" -quiet || true
  rm -rf "$work"
}
trap cleanup EXIT

problems=0
fail() {
  echo "NG: $1" >&2
  problems=$((problems + 1))
}

app="$target"
case "$target" in
  *.dmg)
    mkdir "$work/mnt" "$work/Applications"
    hdiutil attach -nobrowse -readonly -noautoopen -mountpoint "$work/mnt" "$target" >/dev/null
    mounted="$work/mnt"
    [ -L "$mounted/Applications" ] || fail "dmg に「アプリケーション」へのリンクがありません"
    apps=("$mounted"/*.app)
    [ "${#apps[@]}" = 1 ] || fail "dmg に入っているアプリが 1 つではありません（${#apps[@]} 個）"
    app="$work/Applications/$(basename "${apps[0]}")"
    ditto "${apps[0]}" "$app"
    hdiutil detach "$mounted" -quiet
    mounted=""
    ;;
esac
[ -f "$app/Contents/Info.plist" ] || {
  echo "NG: アプリが見つかりません: $app" >&2
  exit 1
}

# 正本（tauri.conf.json と Cargo.toml）の値。
expected() { plutil -extract "$1" raw -o - "$desktop/app/tauri.conf.json"; }
version="$(sed -n '/^\[workspace\.package\]/,/^\[workspace\.dependencies\]/s/^version = "\(.*\)"/\1/p' "$desktop/Cargo.toml")"
minimum="$(expected bundle.macOS.minimumSystemVersion)"
info() { /usr/libexec/PlistBuddy -c "Print :$1" "$app/Contents/Info.plist" 2>/dev/null || true; }
same() { [ "$2" = "$3" ] || fail "$1 が違います（期待: $2、実際: $3）"; }

same "CFBundleIdentifier" "$(expected identifier)" "$(info CFBundleIdentifier)"
same "版" "$version" "$(info CFBundleShortVersionString)"
same "最小の macOS" "$minimum" "$(info LSMinimumSystemVersion)"
same "CFBundleDevelopmentRegion" "ja" "$(info CFBundleDevelopmentRegion)"
for key in NSDownloadsFolderUsageDescription NSDesktopFolderUsageDescription \
  NSDocumentsFolderUsageDescription NSRemovableVolumesUsageDescription; do
  [ -n "$(info "$key")" ] || fail "Info.plist に $key がありません"
done

binary="$app/Contents/MacOS/$(info CFBundleExecutable)"
same "アーキテクチャ" "arm64" "$(lipo -archs "$binary")"
same "実行ファイルの最小の macOS" "$minimum" \
  "$(otool -l "$binary" | awk '/LC_BUILD_VERSION/ { in_build = 1 } in_build && $1 == "minos" { print $2; exit }')"
# 中の実行ファイルは 1 つだけ。増やすときは、その署名と entitlements もここで調べる。
machos="$(find "$app" -type f -exec file {} + | grep -c 'Mach-O' || true)"
same "Mach-O の数" "1" "$machos"

codesign --verify --deep --strict "$app" || fail "codesign --verify が通りません"
details="$(codesign -d --verbose=4 "$app" 2>&1)"
echo "$details" | grep -Eq '^CodeDirectory .*flags=0x[0-9a-f]+\([a-z,-]*runtime' || fail "hardened runtime ではありません"
entitlements="$(codesign -d --entitlements - --xml "$app" 2>/dev/null || true)"
if [ -n "$entitlements" ]; then
  same "entitlements（何も持たないこと）" "{}" "$(printf '%s' "$entitlements" | plutil -convert json -o - -)"
fi

# テスト用の口（e2e フィーチャ）と、WebView の開発者ツール（devtools フィーチャ・debug ビルド）が入っていないこと。
! LC_ALL=C grep -aq 'SHIKI_DESKTOP_E2E' "$binary" || fail "e2e フィーチャが入っています"
! LC_ALL=C grep -aq 'developerExtrasEnabled' "$binary" || fail "WebView の開発者ツールが有効です"

# ビルドした PC の利用者の名前が分かるパスが残っていないこと。
paths="$({ LC_ALL=C grep -rahoE '/(Users|home)/[^/"[:cntrl:]]+/' "$app" || true; } | grep -v '^/Users/Shared/$' | sort -u || true)"
[ -z "$paths" ] || fail "利用者のフォルダのパスが残っています: $(echo "$paths" | head -5 | tr '\n' ' ')"

licenses="$app/Contents/Resources/THIRD-PARTY-LICENSES.txt"
if [ -f "$licenses" ]; then
  grep -q '^tauri ' "$licenses" || fail "第三者ライセンスの一覧に tauri がありません"
else
  fail "第三者ライセンスの一覧が同梱されていません"
fi

if [ "$signed" = 1 ]; then
  echo "$details" | grep -q '^Authority=Developer ID Application' || fail "Developer ID の署名ではありません"
  echo "$details" | grep -q '^Timestamp=' || fail "署名にタイムスタンプがありません"
  xcrun stapler validate "$app" || fail "アプリに公証の結果が staple されていません"
  spctl --assess --type execute -vv "$app" || fail "Gatekeeper がアプリを通しません"
  case "$target" in
    *.dmg)
      xcrun stapler validate "$target" || fail "dmg に公証の結果が staple されていません"
      spctl --assess --type open --context context:primary-signature -vv "$target" || fail "Gatekeeper が dmg を通しません"
      ;;
  esac
fi

if [ "$problems" -gt 0 ]; then
  echo "$problems 件の問題があります: $target" >&2
  exit 1
fi
echo "OK: $target"
