// 初回の画面の絵。ロゴの 4 つの点を進み具合に使い、灯した点に春夏秋冬の紋（桜、若葉、紅葉、雪）を入れる。
// 使い方の絵は、ファイルの置き場所の違いを示す。どちらも文を補う絵なので、読み上げからは外す。
"use strict";

import { svg } from "./dom.js";

const SEASONS = ["spring", "summer", "autumn", "winter"];
const AT = [
  [25, 25],
  [75, 25],
  [75, 75],
  [25, 75],
];

const turn = (times, build) =>
  Array.from({ length: times }, (_, i) => svg("g", { transform: `rotate(${(360 / times) * i})` }, ...build()));
const shape = (d) => svg("path", { d, class: "crest-fill" });
const cut = (d, width) => svg("path", { d, class: "crest-cut", "stroke-width": width });
const line = (d, width) => svg("path", { d, class: "crest-line", "stroke-width": width });

const CRESTS = [
  () => [
    ...turn(5, () => [shape("M0 -4C-15 -11 -18 -29 -8 -37L0 -31L8 -37C18 -29 15 -11 0 -4Z")]),
    ...turn(5, () => [cut("M0 -5V-15", 1.6)]),
  ],
  () =>
    turn(3, () => [
      shape("M0 -3C-19 -11 -19 -28 0 -40C19 -28 19 -11 0 -3Z"),
      cut("M0 -7V-32M0 -14L-7 -20M0 -14L7 -20M0 -22L-6 -27M0 -22L6 -27", 1.6),
    ]),
  () => [
    svg(
      "g",
      { transform: "translate(0 4)" },
      shape(
        "M0 7Q-8.5 11.2 -20.4 12.7Q-13.8 2.8 -12.8 2.3Q-20.2 2.5 -34.2 -7.3Q-17.5 -10.5 -16.1 -10.1Q-18.7 -13.3 -24.6 -31.5Q-8.3 -21.4 -6.8 -19.9Q-6.6 -23.7 0 -43Q6.6 -23.7 6.8 -19.9Q8.3 -21.4 24.6 -31.5Q18.7 -13.3 16.1 -10.1Q17.5 -10.5 34.2 -7.3Q20.2 2.5 12.8 2.3Q13.8 2.8 20.4 12.7Q8.5 11.2 0 7Z",
      ),
      line("M0 5V31", 2.6),
    ),
  ],
  () => turn(6, () => [line("M0 0V-37M-8 -33L0 -25L8 -33M-7 -21L0 -14L7 -21", 3.2)]),
];

/** @param {number} lit 灯っている紋の数（1〜4） */
export function crest(lit) {
  const dots = SEASONS.map((season, i) => {
    const on = i < lit;
    const inner = svg("g", i === lit - 1 ? { class: "crest-new" } : {}, svg("circle", { r: 50, class: "crest-disc" }));
    if (on) for (const child of CRESTS[i]()) inner.appendChild(child);
    return svg(
      "g",
      { transform: `translate(${AT[i]}) scale(0.39)`, class: `season-${season}${on ? " on" : ""}` },
      inner,
    );
  });
  return svg("svg", { class: "crest", viewBox: "0 0 100 100", "aria-hidden": "true", focusable: "false" }, ...dots);
}

/** @param {"keep" | "sync"} use */
export function placement(use) {
  const sync = use === "sync";
  const files = (x) =>
    [0, 1, 2].map((i) => svg("rect", { x, y: 17 + i * 9, width: [26, 19, 23][i], height: 4, rx: 2, class: "place-file" }));
  const box = (x, empty) =>
    svg("rect", { x, y: 7, width: 40, height: 42, rx: 6, class: empty ? "place-box place-empty" : "place-box" });
  const label = (x, text) => {
    const element = svg("text", { x, y: 62, class: "place-label" });
    element.textContent = text;
    return element;
  };
  return svg(
    "svg",
    { class: "place", viewBox: "0 0 120 66", "aria-hidden": "true", focusable: "false" },
    box(4, false),
    box(76, !sync),
    ...files(11),
    ...(sync ? files(83) : []),
    // 左向きは「Shiki が読みに来る」、右向きは「Drive へ送る」。
    svg("path", { d: sync ? "M50 28h18M62 22l6 6-6 6" : "M70 28H52M58 22l-6 6 6 6", class: "place-arrow" }),
    label(24, "PC"),
    label(96, "Drive"),
  );
}
