"use client";

/// スライドへの画像の挿入（#1605）。ドライブから選ぶか、コンピュータの画像をドライブへ上げてから入れる。
///
/// スライドに入るのはファイルの id だけ（`<img data-shiki-node>`）。画像を見られるのはそのファイルを
/// 読める人だけで、読めない人には代わりの印が出る（lib/slides/drive-images.ts）。アップロードした画像は
/// スライドと同じフォルダに置く（フォルダで共有しているデッキなら、見る人も画像を読める）。そこへ
/// 置けなければ（閲覧だけの共有フォルダなど）自分のドライブの最上位に置く。

import * as React from "react";

import { DrivePicker } from "@/components/chat/drive-picker";
import { toast } from "@/components/ui/use-toast";
import { isDriveImageId } from "@/lib/slides/drive-images";
import { StorageApiError, uploadNewFile, type NodeResponse } from "@/lib/storage";

/// スライドに入れられる画像の形式（描画面・pptx の両方で扱えるもの）。
const IMAGE_TYPES = ["image/png", "image/jpeg", "image/gif", "image/webp", "image/svg+xml"];
/// アップロードする画像の上限（読み込み側の上限と同じ）。
const MAX_UPLOAD_BYTES = 25 * 1024 * 1024;

const isImageNode = (n: NodeResponse) => IMAGE_TYPES.includes((n.content_type ?? "").toLowerCase());

/// 選んだ画像の使い道。差し替えは、選ぶ操作を始めたときに選んでいた画像に掛ける（`target` はその画像の
/// 参照、`token` はエディタがその部品を覚えた合札。同じ画像を 2 か所に入れていても選んだ方だけを替える）。
export type ImagePickMode = { kind: "insert" } | { kind: "replace"; target: string; token: string };
const INSERT: ImagePickMode = { kind: "insert" };

export function useSlideImageInsert({
  insert,
  replace,
  folder,
  currentSlide,
}: {
  /// 画像（ファイルの id）を選択位置に入れる。
  insert: (node: string, alt: string) => void;
  /// 選び始めたときの画像（参照 `target`・合札 `token`）を別のファイル（`node`）に差し替える。
  replace?: (node: string, target: string, token: string) => void;
  /// アップロード先のフォルダ（スライドと同じフォルダ。分からなければ undefined＝ドライブの最上位）。
  folder?: () => Promise<string | undefined>;
  /// いま開いているスライドの id（アップロード中に別のスライドへ移ったら、そこへは入れない）。
  currentSlide?: () => string | null;
}) {
  const [pickerOpen, setPickerOpen] = React.useState(false);
  // 選んだ画像をどう使うか（新しく入れる・選んでいる画像を差し替える）。選ぶ操作を始めた時点で決める。
  const [mode, setMode] = React.useState<ImagePickMode>(INSERT);
  const modeRef = React.useRef(mode);
  modeRef.current = mode;
  const inputRef = React.useRef<HTMLInputElement>(null);
  const [uploading, setUploading] = React.useState(false);

  // 代替テキストは空で入れる（ファイル名を入れると、画像を読めない人にも保存した HTML から名前が渡る）。
  // 説明は利用者が「代替テキスト」で書く（slide-image-alt.tsx）。
  const put = React.useCallback(
    (node: NodeResponse, as: ImagePickMode) => {
      if (!isDriveImageId(node.id)) return;
      if (as.kind === "replace") replace?.(node.id, as.target, as.token);
      else insert(node.id, "");
    },
    [insert, replace],
  );

  const upload = React.useCallback(
    async (file: File) => {
      if (!IMAGE_TYPES.includes(file.type)) {
        toast({ variant: "destructive", title: "この形式の画像は入れられません", description: "PNG・JPEG・GIF・WebP・SVG の画像を選んでください。" });
        return;
      }
      if (file.size > MAX_UPLOAD_BYTES) {
        toast({ variant: "destructive", title: "画像が大きすぎます", description: "25MB までの画像を選んでください。" });
        return;
      }
      setUploading(true);
      const progress = toast({ title: "画像をアップロードしています…", duration: Number.POSITIVE_INFINITY });
      const as = modeRef.current;
      const slide = currentSlide?.() ?? null;
      try {
        const parentId = folder ? await folder().catch(() => undefined) : undefined;
        let node: NodeResponse;
        try {
          node = await uploadNewFile({ file, parentId });
        } catch (e) {
          // フォルダへ置けない（閲覧だけの共有・消えたフォルダ）ときだけ最上位へ置き直す。ログインし直しでの
          // 中断などは置き直さない（置き直すと、別の人のドライブへ上げてしまう）。
          const denied = e instanceof StorageApiError && (e.status === 403 || e.status === 404);
          if (parentId === undefined || !denied) throw e;
          node = await uploadNewFile({ file });
        }
        if ((currentSlide?.() ?? null) !== slide) {
          toast({
            title: "画像はドライブに保存しました",
            description: "アップロード中に別のスライドへ移ったため、スライドには入れていません。ドライブから選んで入れられます。",
          });
          return;
        }
        put(node, as);
      } catch (e) {
        toast({
          variant: "destructive",
          title: "画像をアップロードできませんでした",
          description: e instanceof Error ? e.message : String(e),
        });
      } finally {
        progress.dismiss();
        setUploading(false);
      }
    },
    [folder, currentSlide, put],
  );

  const elements = (
    <>
      <DrivePicker
        open={pickerOpen}
        onOpenChange={setPickerOpen}
        title={mode.kind === "replace" ? "差し替える画像を選ぶ" : "画像を選ぶ"}
        description={mode.kind === "replace" ? "選んでいる画像と入れ替える画像を選んでください。" : "スライドに入れる画像を選んでください。"}
        accept={isImageNode}
        onSelect={(node) => {
          setPickerOpen(false);
          put(node, mode);
        }}
      />
      <input
        ref={inputRef}
        type="file"
        accept={IMAGE_TYPES.join(",")}
        className="hidden"
        tabIndex={-1}
        aria-hidden
        data-testid="slide-image-file"
        onChange={(e) => {
          const file = e.currentTarget.files?.[0];
          // 同じファイルを続けて選んでも change が来るよう空にする。
          e.currentTarget.value = "";
          if (file) void upload(file);
        }}
      />
    </>
  );

  return {
    elements,
    uploading,
    pickFromDrive: (as: ImagePickMode = INSERT) => {
      setMode(as);
      setPickerOpen(true);
    },
    pickFromComputer: (as: ImagePickMode = INSERT) => {
      setMode(as);
      modeRef.current = as;
      inputRef.current?.click();
    },
  };
}
