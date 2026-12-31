type Input = { items: { name: string; price: number }[]; rate?: number };
const DEFAULT_RATE = 0.1;
function total(items: Input["items"], rate: number): number {
  return items.reduce((sum, { price }) => sum + price * (1 + rate), 0);
}
function main(input: Input) {
  const rate = input.rate ?? DEFAULT_RATE;
  const names = input.items.map((i) => `${i.name}: ${i.price}`);
  try {
    return { names, total: total(input.items, rate) as number };
  } catch (e) {
    return { error: String(e) };
  }
}
