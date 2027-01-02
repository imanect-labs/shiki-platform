"use client";

/// スライドへの画像の挿入（#1605）。ドライブから選ぶか、コンピュータの画像をドライブへ上げてから入れる。
///
/// スライドに入るのはファイルの id だけ（`<img data-shiki-node>`）。画像を見られるのはそのファイルを
/// 読める人だけで、読めない人には代わりの印が出る（lib/slides/drive-images.ts）。アップロードした画像は
/// スライドと同じフォルダに置く（フォルダで共有しているデッキなら、見る人も画像を読める）。そこへ
/// 置けなければ（閲覧だけの共有フォルダなど）自分のドライブの最上位に置く。

import * as React from "react";

import { DrivePicker } from "@/components/chat/drive-picker";
import { NodeIcon } from "@/components/drive/primitives";
import type { ImagePlace } from "@/components/slides/editor-bridge";
import { toast } from "@/components/ui/use-toast";
import { sniffImageType } from "@/lib/slides/drive-image-load";
import { isDriveImageId, useDriveImage } from "@/lib/slides/drive-images";
import { DRIVE_TOP } from "@/lib/save-destination";
import { StorageApiError, uploadNewFile, type NodeResponse } from "@/lib/storage";
import { storageScopeGeneration } from "@/lib/user-storage";

/// スライドに入れられる画像の形式（描画面・pptx の両方で扱えるもの）。
const IMAGE_TYPES = ["image/png", "image/jpeg", "image/gif", "image/webp", "image/svg+xml"];
/// アップロードする画像の上限（読み込み側の上限と同じ）。
const MAX_UPLOAD_BYTES = 25 * 1024 * 1024;
/// 貼り付け・ドロップの順番待ちの上限と、短い間に入れられる数の上限。
const DROP_MAX_PENDING = 5;
const DROP_MAX_RECENT = 10;
const DROP_WINDOW_MS = 30_000;

const isImageNode = (n: NodeResponse) => IMAGE_TYPES.includes((n.content_type ?? "").toLowerCase());

const EXTENSIONS: Record<string, string> = {
  "image/png": "png",
  "image/jpeg": "jpg",
  "image/gif": "gif",
  "image/webp": "webp",
  "image/svg+xml": "svg",
};

/// 貼り付け・ドロップで届いたファイル（砂箱から来る未検証の中身）を、アップロードする画像にする。形式は
/// 先頭のバイトで決め、名前の拡張子もそれに合わせる。スクリーンショットのような名前の無い画像
/// （image.png）には日時の名前を付ける（ドライブに image (12).png が並ばないように）。入れられなければ
/// その理由を返す。
export async function droppedImageFile(
  blob: Blob,
  name: string,
  now = new Date(),
): Promise<File | "too-large" | "not-image"> {
  if (blob.size > MAX_UPLOAD_BYTES) return "too-large";
  if (blob.size === 0) return "not-image";
  const mime = sniffImageType(new Uint8Array(await blob.slice(0, 4096).arrayBuffer()));
  if (!mime) return "not-image";
  const ext = EXTENSIONS[mime];
  // パスの区切り・制御文字・書式文字（右から左への切り替えで拡張子を偽る U+202E など）を外す。
  const base = name
    .replace(/[\p{Cc}\p{Cf}/\\]/gu, "")
    .replace(/\.[a-z0-9]{1,5}$/i, "")
    .trim()
    .slice(0, 120);
  const pad = (n: number) => String(n).padStart(2, "0");
  const stamp = `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())} ${pad(now.getHours())}.${pad(now.getMinutes())}.${pad(now.getSeconds())}`;
  const named = base && base.toLowerCase() !== "image" ? base : `貼り付けた画像 ${stamp}`;
  return new File([blob], `${named}.${ext}`, { type: mime });
}

/// 選んだ画像の使い道。差し替えは、選ぶ操作を始めたときに選んでいた画像に掛ける（`target` はその画像の
/// 参照、`token` はエディタがその部品を覚えた合札。同じ画像を 2 か所に入れていても選んだ方だけを替える）。
/// 新しく入れるときの `at` は、エディタが入れる位置（ドロップした先など）を覚えた合札。
/// `slot` は空の画像の枠に入れる（`token` はエディタがその枠を覚えた合札。枠が消えていれば選択の位置に入る）。
export type ImagePickMode =
  | { kind: "insert"; at?: string }
  | { kind: "replace"; target: string; token: string }
  | { kind: "slot"; token: string; at?: string };
const INSERT: ImagePickMode = { kind: "insert" };

/// 砂箱の知らせで選ぶ一覧を開き直せるまでの間（閉じてから）。
const SLOT_PICK_COOLDOWN_MS = 1500;

export function useSlideImageInsert({
  insert,
  replace,
  folder,
  currentSlide,
}: {
  /// 画像（ファイルの id）を入れる。`place` はエディタが覚えた入れる位置・空の画像の枠の合札
  /// （無ければ選択の位置）。
  insert: (node: string, alt: string, place?: ImagePlace) => void;
  /// 選び始めたときの画像（参照 `target`・合札 `token`）を別のファイル（`node`）に差し替える。
  replace?: (node: string, target: string, token: string) => void;
  /// アップロード先のフォルダ（スライドと同じ場所。トップなら `DRIVE_TOP`。分からなければ undefined＝指定なし）。
  folder?: () => Promise<string | undefined>;
  /// いま開いているスライドの id（アップロード中に別のスライドへ移ったら、そこへは入れない）。
  currentSlide?: () => string | null;
}) {
  const [pickerOpen, setPickerOpen] = React.useState(false);
  /// 選ぶ一覧を閉じた時刻（砂箱からの知らせで、閉じた直後に開き直させない）。
  const pickerClosedAt = React.useRef(0);
  // 選んだ画像をどう使うか（新しく入れる・選んでいる画像を差し替える）。選ぶ操作を始めた時点で決める。
  const [mode, setMode] = React.useState<ImagePickMode>(INSERT);
  const modeRef = React.useRef(mode);
  modeRef.current = mode;
  const inputRef = React.useRef<HTMLInputElement>(null);
  const [uploading, setUploading] = React.useState(false);
  // 画面を離れたら、順番待ちの画像は上げない。
  const alive = React.useRef(true);
  React.useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);

  // 代替テキストは空で入れる（ファイル名を入れると、画像を読めない人にも保存した HTML から名前が渡る）。
  // 説明は利用者が「代替テキスト」で書く（slide-image-alt.tsx）。
  const put = React.useCallback(
    (node: NodeResponse, as: ImagePickMode) => {
      if (!isDriveImageId(node.id)) return;
      if (as.kind === "replace") replace?.(node.id, as.target, as.token);
      else if (as.kind === "slot") insert(node.id, "", { slot: as.token, ...(as.at ? { at: as.at } : {}) });
      else insert(node.id, "", as.at ? { at: as.at } : undefined);
    },
    [insert, replace],
  );

  const upload = React.useCallback(
    /// `scope` はアップロードを受け付けた時点のユーザー世代（ログインし直したら上げない）。
    async (file: File, as: ImagePickMode, from?: string | null, scope = storageScopeGeneration()) => {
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
      // 入れる先のスライド（貼り付け・ドロップは、順番待ちに入った時点のスライド）。
      const slide = from !== undefined ? from : (currentSlide?.() ?? null);
      try {
        const parentId = folder ? await folder().catch(() => undefined) : undefined;
        let node: NodeResponse;
        try {
          node = await uploadNewFile({ file, parentId, expectedScopeGeneration: scope });
        } catch (e) {
          // フォルダへ置けない（閲覧だけの共有・消えたフォルダ）ときだけ最上位へ置き直す。ログインし直しでの
          // 中断などは置き直さない（置き直すと、別の人のドライブへ上げてしまう）。
          const denied = e instanceof StorageApiError && (e.status === 403 || e.status === 404);
          if (parentId === undefined || parentId === DRIVE_TOP || !denied) throw e;
          node = await uploadNewFile({ file, parentId: DRIVE_TOP, expectedScopeGeneration: scope });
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

  // 貼り付け・ドロップした画像は 1 枚ずつ順に上げて入れる（並べた順に入り、アップロード中の表示も崩れない）。
  const dropQueue = React.useRef<Promise<void>>(Promise.resolve());
  const dropPending = React.useRef(0);
  const dropTimes = React.useRef<number[]>([]);
  /// 貼り付け・ドロップした画像（中身は未検証）を、ドライブへ上げてから入れる（`place` はエディタが覚えた
  /// 入れる位置・空の画像の枠の合札）。入れる先のスライドとユーザー世代は、順番待ちに入った時点で決める（待っている間に
  /// 別の人としてログインし直されても、その人のドライブへは上げない）。
  /// 届く数は砂箱の言うままにしない（砂箱が乗っ取られても利用者のドライブへ次々に上げさせない）: 順番待ちは
  /// DROP_MAX_PENDING 枚まで、DROP_WINDOW_MS の間に DROP_MAX_RECENT 枚まで。超えた分は入れずに知らせる。
  const uploadDropped = React.useCallback(
    (blob: Blob, name: string, place: ImagePlace = {}) => {
      const now = Date.now();
      dropTimes.current = dropTimes.current.filter((t) => now - t < DROP_WINDOW_MS);
      if (dropPending.current >= DROP_MAX_PENDING || dropTimes.current.length >= DROP_MAX_RECENT) {
        toast({ title: "画像は少しずつ入れてください", description: `一度に入れられる画像は ${DROP_MAX_PENDING} 枚までです。` });
        return Promise.resolve();
      }
      dropTimes.current.push(now);
      dropPending.current += 1;
      const slide = currentSlide?.() ?? null;
      const scope = storageScopeGeneration();
      const next = dropQueue.current
        .then(async () => {
          if (!alive.current || storageScopeGeneration() !== scope) return;
          const file = await droppedImageFile(blob, name);
          if (file === "too-large") {
            toast({ variant: "destructive", title: "画像が大きすぎます", description: "25MB までの画像を選んでください。" });
            return;
          }
          if (file === "not-image") {
            toast({ variant: "destructive", title: "この形式の画像は入れられません", description: "PNG・JPEG・GIF・WebP・SVG の画像を選んでください。" });
            return;
          }
          // 枠へ入れる 1 枚目にもドロップ位置の合札を渡す（続く画像の入れ先を、枠に入った画像へ付け替える）。
          const as: ImagePickMode = place.slot
            ? { kind: "slot", token: place.slot, ...(place.at ? { at: place.at } : {}) }
            : place.at
              ? { kind: "insert", at: place.at }
              : INSERT;
          await upload(file, as, slide, scope);
        })
        .finally(() => {
          dropPending.current -= 1;
        });
      dropQueue.current = next.catch(() => undefined);
      return next;
    },
    [upload, currentSlide],
  );

  const elements = (
    <>
      <DrivePicker
        open={pickerOpen}
        onOpenChange={(open) => {
          if (!open) pickerClosedAt.current = Date.now();
          setPickerOpen(open);
        }}
        title={mode.kind === "replace" ? "差し替える画像を選ぶ" : "画像を選ぶ"}
        description={mode.kind === "replace" ? "選んでいる画像と入れ替える画像を選んでください。" : "スライドに入れる画像を選んでください。"}
        accept={isImageNode}
        renderPreview={(node) => <DriveImagePreview node={node} />}
        onSelect={(node) => {
          pickerClosedAt.current = Date.now();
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
          if (file) void upload(file, modeRef.current);
        }}
      />
    </>
  );

  return {
    elements,
    uploading,
    uploadDropped,
    pickFromDrive: (as: ImagePickMode = INSERT) => {
      setMode(as);
      setPickerOpen(true);
    },
    /// 空の画像の枠をダブルクリックしたとき（砂箱からの知らせ）。選ぶ操作の途中・アップロード中・閉じた
    /// 直後は開き直さない（差し替えの選択を枠への挿入に変えたり、閉じた一覧を開き続けたりさせない）。
    pickForSlot: (token: string) => {
      if (pickerOpen || uploading || Date.now() - pickerClosedAt.current < SLOT_PICK_COOLDOWN_MS) return;
      setMode({ kind: "slot", token });
      setPickerOpen(true);
    },
    pickFromComputer: (as: ImagePickMode = INSERT) => {
      setMode(as);
      modeRef.current = as;
      inputRef.current?.click();
    },
  };
}


/// ピッカーのタイルに出す画像のサムネイル。画面に入っている（入りかけの）タイルだけを読み、外れたら使用を外す
/// （大きなフォルダを開いて流し見しても、全部の画像を読みに行かない・覚え続けない）。読めなければファイルの記号を出す。
function DriveImagePreview({ node }: { node: NodeResponse }) {
  const ref = React.useRef<HTMLSpanElement>(null);
  const [visible, setVisible] = React.useState(false);
  React.useEffect(() => {
    const el = ref.current;
    if (!el) return;
    // 一覧のスクロールの箱を基準にし、少し先の行まで読んでおく（スクロールで灰色の枠が続かない）。
    const io = new IntersectionObserver((entries) => setVisible(entries.some((e) => e.isIntersecting)), {
      root: el.closest("[data-picker-scroll]"),
      rootMargin: "240px 0px",
    });
    io.observe(el);
    return () => io.disconnect();
  }, []);
  const image = useDriveImage(visible ? node.id : null, "thumb");
  return (
    <span ref={ref} className="absolute inset-0 flex items-center justify-center" data-testid="picker-preview">
      {image.state === "ok" ? (
        // eslint-disable-next-line @next/next/no-img-element -- data URL（本人の権限で読んで縮めた画像）
        <img src={image.url} alt="" className="size-full object-cover" draggable={false} />
      ) : image.state === "error" ? (
        <NodeIcon kind={node.kind} name={node.name} contentType={node.content_type} className="size-9 opacity-70" />
      ) : (
        <span className="size-full animate-pulse bg-muted" aria-hidden />
      )}
    </span>
  );
}
