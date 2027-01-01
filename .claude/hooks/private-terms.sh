#!/bin/sh
# Claude Code の PreToolUse のフック。push・コミット・GitHub への投稿の前に、顧客が分かる言葉を調べる。
# 判定は scripts/check-private-terms.py。ここは、関係の無い呼び出しを Python を起こさずに通すことと、
# 検査そのものが動かなかったときに黙って通さないことだけを受け持つ。
input=$(cat)
case "$input" in
  *'"tool_name":"mcp__'* | *'"tool_name": "mcp__'*) ;;
  *git*push* | *git*commit* | *gh\ *) ;;
  *) exit 0 ;;
esac

script="$(dirname "$0")/../../scripts/check-private-terms.py"
if command -v python3 >/dev/null 2>&1 && [ -f "$script" ]; then
  printf '%s' "$input" | python3 -I "$script" hook
  code=$?
  [ "$code" -eq 0 ] || [ "$code" -eq 2 ] && exit "$code"
fi

# ここに来るのは、Python か検査のスクリプトが無い・途中で落ちたとき。辞書を持つ人の手元では止める。
message="check-private-terms: 検査を動かせなかった（python3 か scripts/check-private-terms.py を確かめる）。具体名は調べていない"
# 辞書のファイルは、「無い」と分かったときだけ無いとみなす（権限が無くてたどれないときは、あるものとして止める）。
if [ -z "$FACTORY_DENYLIST_B64" ]; then
  file="${SHIKI_PRIVATE_TERMS_FILE:-$HOME/.config/shiki/private-terms.txt}"
  found=$(LC_ALL=C ls -d "$file" 2>&1)
  # 途中のリンクが切れているのは、置いたつもりの壊れた設定なので、無いとはみなさない。
  while [ "$file" != "$(dirname "$file")" ]; do
    [ -L "$file" ] && [ ! -e "$file" ] && found=broken
    file=$(dirname "$file")
  done
  case "$found" in
    *"No such file"*)
      printf '{"systemMessage":"%s"}\n' "$message"
      exit 0
      ;;
  esac
fi
echo "$message" >&2
exit 2
