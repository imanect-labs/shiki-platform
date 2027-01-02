/// ノートの見出し。StarterKit の heading を置き換える（StarterKit 側は `heading: false`）。
///
/// 以前のサーバーは段（level）を BigInt で書いた（#886）。今のサーバーは Number で配るが、
/// 古い値を同期済みの Y.Doc は再接続しても古い値のままなので、描くときに Number として読む。
/// 文書には書き込まない（オフラインで行われた段の変更と競合させない）。

import { Heading } from "@tiptap/extension-heading";
import { mergeAttributes } from "@tiptap/core";

export const NoteHeading = Heading.extend({
  renderHTML({ node, HTMLAttributes }) {
    const { levels, HTMLAttributes: base } = this.options;
    const level = levels.find((l) => l === Number(node.attrs.level)) ?? levels[0];
    return [`h${level}`, mergeAttributes(base, HTMLAttributes), 0];
  },
});
