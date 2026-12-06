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
import { uploadNewFile, type NodeResponse } from "@/lib/storage";

/// スライドに入れられる画像の形式（描画面・pptx の両方で扱えるもの）。
const IMAGE_TYPES = ["image/png", "image/jpeg", "image/gif", "image/webp", "image/svg+xml"];
/// アップロードする画像の上限（読み込み側の上限と同じ）。
const MAX_UPLOAD_BYTES = 25 * 1024 * 1024;

const isImageNode = (n: NodeResponse) => IMAGE_TYPES.includes((n.content_type ?? "").toLowerCase());
/// 代替テキストの初期値（拡張子を除いたファイル名）。
const altOf = (name: string) => name.replace(/\.[^.]+$/, "").slice(0, 200);

export function useSlideImageInsert({
  insert,
  folder,
  currentSlide,
}: {
  /// 画像（ファイルの id）を選択位置に入れる。
  insert: (node: string, alt: string) => void;
  /// アップロード先のフォルダ（スライドと同じフォルダ。分からなければ undefined＝ドライブの最上位）。
  folder?: () => Promise<string | undefined>;
  /// いま開いているスライドの id（アップロード中に別のスライドへ移ったら、そこへは入れない）。
  currentSlide?: () => string | null;
}) {
  const [pickerOpen, setPickerOpen] = React.useState(false);
  const inputRef = React.useRef<HTMLInputElement>(null);
  const [uploading, setUploading] = React.useState(false);

  const put = React.useCallback(
    (node: NodeResponse, name = node.name) => {
      if (isDriveImageId(node.id)) insert(node.id, altOf(name));
    },
    [insert],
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
      const slide = currentSlide?.() ?? null;
      try {
        const parentId = folder ? await folder().catch(() => undefined) : undefined;
        let node: NodeResponse;
        try {
          node = await uploadNewFile({ file, parentId });
        } catch (e) {
          if (parentId === undefined) throw e;
          node = await uploadNewFile({ file });
        }
        if ((currentSlide?.() ?? null) !== slide) {
          toast({
            title: "画像はドライブに保存しました",
            description: "アップロード中に別のスライドへ移ったため、スライドには入れていません。ドライブから選んで入れられます。",
          });
          return;
        }
        // 同じ名前があると連番の名前で保存される。代替テキストは元のファイル名から作る。
        put(node, file.name);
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
        title="画像を選ぶ"
        description="スライドに入れる画像を選んでください。"
        accept={isImageNode}
        onSelect={(node) => {
          setPickerOpen(false);
          put(node);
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
    pickFromDrive: () => setPickerOpen(true),
    pickFromComputer: () => inputRef.current?.click(),
  };
}
