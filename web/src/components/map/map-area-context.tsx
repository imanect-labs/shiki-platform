// 地図の範囲選択を、置き場所（会話）につなぐ文脈。
"use client";

import * as React from "react";

import type { MapArea } from "@/lib/map-area";

/// 選んだ範囲で聞く（会話の入力欄に文を入れる）。聞く先の無い置き場所（ノート・ミニアプリ）では null で、
/// 地図に「範囲を選ぶ」を出さない。
export const MapAskContext = React.createContext<((area: MapArea) => void) | null>(null);

/// この回答の直前の発話にあった範囲（答えの地図に円を重ねる）。
export const AskedAreaContext = React.createContext<MapArea | null>(null);
