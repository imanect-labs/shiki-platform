/** Reveal the active option without scrolling the page or any ancestor of the list. */
export function revealInScrollContainer(list: HTMLElement, option: HTMLElement) {
  if (!list.contains(option) || !list.clientHeight) return;

  const top = list.getBoundingClientRect().top + list.clientTop;
  const bottom = top + list.clientHeight;
  const rect = option.getBoundingClientRect();
  const style = getComputedStyle(option);
  // ModelList leaves room for its sticky group heading using scroll-margin-top.
  const start = rect.top - (Number.parseFloat(style.scrollMarginTop) || 0);
  const end = rect.bottom + (Number.parseFloat(style.scrollMarginBottom) || 0);
  const largerThanList = end - start > list.clientHeight;

  if (start < top && end > bottom) return;
  if (start < top || end > bottom) {
    const alignStart = start < top ? !largerThanList : largerThanList;
    const delta = alignStart ? start - top : end - bottom;
    list.scrollTo({ top: list.scrollTop + delta, behavior: "instant" });
  }
}
