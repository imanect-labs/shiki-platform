// 開発用の入口。fixtures.js の全部の状態を並べる。
"use strict";

import { h } from "./dom.js";
import { FIXTURES } from "./fixtures.js";

const groups = new Map();
for (const fixture of FIXTURES) {
  if (!groups.has(fixture.group)) groups.set(fixture.group, []);
  groups.get(fixture.group).push(fixture);
}

/** @type {HTMLElement} */ (document.getElementById("groups")).append(
  ...Array.from(groups, ([group, fixtures]) =>
    h(
      "section",
      {},
      h("h2", {}, group),
      h(
        "ul",
        { class: "panel" },
        ...fixtures.map((fixture) =>
          h(
            "li",
            {},
            h(
              "a",
              { href: `preview.html?state=${fixture.id}` },
              h("span", {}, fixture.label),
              h("span", { class: "kind" }, fixture.id),
            ),
          ),
        ),
      ),
    ),
  ),
);
