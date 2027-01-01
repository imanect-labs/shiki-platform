// ページの中で動かす検査。render.mjs（Chromium）と render-webkit.swift（WebKit）が、同じものを使う。
/** 横にはみ出す・文が切れる・読めない色、を画面の中で調べる。 */
export function inspect() {
  const found = [];
  const root = document.documentElement;
  if (root.scrollWidth > root.clientWidth) found.push(`横スクロール ${root.scrollWidth} > ${root.clientWidth}`);

  const canvas = document.createElement("canvas");
  canvas.width = canvas.height = 1;
  const draw = canvas.getContext("2d", { willReadFrequently: true });
  const pixel = (colors) => {
    draw.clearRect(0, 0, 1, 1);
    for (const color of colors) {
      draw.fillStyle = color;
      draw.fillRect(0, 0, 1, 1);
    }
    return draw.getImageData(0, 0, 1, 1).data;
  };
  const luminance = (data) => {
    const [r, g, b] = [...data].slice(0, 3).map((v) => {
      const c = v / 255;
      return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
    });
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  /** 下から順に塗る背景の色。 */
  const backgrounds = (element) => {
    const colors = [];
    for (let node = element; node; node = node.parentElement) colors.unshift(getComputedStyle(node).backgroundColor);
    return colors;
  };

  let lowest = 21;
  const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const element = node.parentElement;
    const style = getComputedStyle(element);
    if (!node.textContent.trim() || element.closest(".visually-hidden, [hidden]")) continue;
    const range = document.createRange();
    range.selectNodeContents(node);
    const rects = [...range.getClientRects()];
    if (rects.length === 0 || style.visibility === "hidden") continue;
    const text = node.textContent.trim().slice(0, 24);
    for (const rect of rects) {
      if (rect.left < -0.5 || rect.right > root.clientWidth + 0.5) found.push(`画面の外: ${text}`);
      // 高さを決めた枠や、あふれを隠す祖先から、文がはみ出していないか。
      for (let box = element; box && box !== document.body; box = box.parentElement) {
        const clips = box.matches(".status") || getComputedStyle(box).overflow !== "visible";
        if (!clips || box instanceof SVGElement) continue;
        const bounds = box.getBoundingClientRect();
        if (rect.bottom > bounds.bottom + 0.5 || rect.right > bounds.right + 0.5) found.push(`枠で切れる: ${text}`);
      }
    }
    const color = element instanceof SVGElement ? style.fill : style.color;
    const back = backgrounds(element);
    const [a, b] = [luminance(pixel([...back, color])), luminance(pixel(back.length ? back : ["white"]))];
    const ratio = (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
    lowest = Math.min(lowest, ratio);
    if (ratio < 4.5) found.push(`コントラスト ${ratio.toFixed(2)}: ${text}`);
  }

  for (const control of document.querySelectorAll("button, input, a")) {
    const labelled = (control.getAttribute("aria-labelledby") ?? "")
      .split(" ")
      .map((id) => document.getElementById(id)?.textContent ?? "")
      .join("");
    const label = labelled || [...(control.labels ?? [])].map((l) => l.textContent).join("") || control.textContent;
    if (!label.trim()) found.push(`名前の無い操作: ${control.outerHTML.slice(0, 80)}`);
  }
  return { found, lowest };
}
