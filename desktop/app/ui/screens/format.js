// 数・大きさ・時刻・場所の書き方。
"use strict";

const number = new Intl.NumberFormat("ja-JP");
const clock = new Intl.DateTimeFormat("ja-JP", { hour: "numeric", minute: "2-digit" });
const day = new Intl.DateTimeFormat("ja-JP", { month: "long", day: "numeric", hour: "numeric", minute: "2-digit" });

export const count = (value) => number.format(value);
export const dateTime = (iso) => day.format(new Date(iso));
/** 今日なら時刻だけ。前の日の確認を、今日のものと読ませないように、ほかの日は日付も出す。 */
export const time = (iso, now = new Date()) =>
  new Date(iso).toDateString() === now.toDateString() ? clock.format(new Date(iso)) : dateTime(iso);

export function bytes(value) {
  const units = ["バイト", "KB", "MB", "GB", "TB"];
  let size = value;
  let unit = 0;
  while (size >= 1000 && unit < units.length - 1) {
    size /= 1000;
    unit += 1;
  }
  const digits = unit > 0 && size < 10 ? 1 : 0;
  // 数と単位の間では折らない。
  return `${size.toFixed(digits)}\u00a0${units[unit]}`;
}

/** @param {string[]} segments */
export const path = (segments) => segments.join(" › ");
