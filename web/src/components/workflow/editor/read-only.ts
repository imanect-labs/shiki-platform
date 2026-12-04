import * as React from "react";

/// キャンバスを見るだけにするか（ストアの見本・#1482）。ブロック・枠・線は、追加の＋・削除・大きさの変更を出さない。
export const CanvasReadOnly = React.createContext(false);

export function useCanvasReadOnly(): boolean {
  return React.useContext(CanvasReadOnly);
}
