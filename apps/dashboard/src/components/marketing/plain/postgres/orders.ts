/** The sock shop whose orders the page is about. */
export interface Order {
  id: number;
  item: string;
  who: string;
  total: string;
}

const ITEMS = [
  ["Socks with ducks", "$16.00"],
  ["Striped socks", "$14.00"],
  ["Wool socks", "$19.00"],
  ["One odd sock", "$6.00"],
  ["Knee socks", "$21.00"],
  ["Football socks", "$17.00"],
  ["Slipper socks", "$24.00"],
] as const;
const PEOPLE = ["Ines", "Tom", "Yuki", "Farah", "Ola", "Luca", "Mei", "Sam", "Priya"];

/** How many there were when the copies were made. */
export const ORDERS = 4821;

export function order(id: number): Order {
  const [item, total] = ITEMS[id % ITEMS.length];
  return { id, item, total, who: PEOPLE[(id * 5) % PEOPLE.length] };
}

/** The newest `n` orders of a table whose last one is `last`. */
export const newest = (last: number, n: number) => Array.from({ length: n }, (_, i) => order(last - i));

export const said = (n: number) => `${n.toLocaleString("en-US")} ${n === 1 ? "order" : "orders"}`;
