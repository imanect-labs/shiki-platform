/// ファイルを作る・上げる API へ、保存先を付けて送る。

import { apiFetch } from "./api";

/// 保存先にドライブのトップを選んだことを表す `parent_id`。作成・アップロードの API では、`null` と省略は「指定なし」
/// になるので、トップと決まっているときはこれを送る（一覧・移動・フォルダの作成では、トップは従来どおり `null`）。
export const DRIVE_TOP = "root";

/// 保存先（`parent_id`）の付いた作成の要求を POST する。
///
/// `DRIVE_TOP` を知らない前の版のサーバー（更新・切り戻しの途中）は、本文を読む段階で「UUID の形でない」と 400 で断り、
/// 何も作らない。その版では `null` がトップなので、`null` で送り直す。今の版のサーバーは `DRIVE_TOP` を UUID の誤りに
/// しないので、送り直さない。
export async function postToDestination(
  path: string,
  body: { parent_id: string | null } & Record<string, unknown>,
): Promise<Response> {
  const send = (b: Record<string, unknown>) =>
    apiFetch(path, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(b),
    });
  const res = await send(body);
  if (body.parent_id !== DRIVE_TOP || res.status !== 400) return res;
  const error = (await res
    .clone()
    .json()
    .catch(() => null)) as { code?: string; message?: string } | null;
  const unknownTop = error?.code === "invalid_input" && error.message?.includes("UUID");
  return unknownTop ? send({ ...body, parent_id: null }) : res;
}
