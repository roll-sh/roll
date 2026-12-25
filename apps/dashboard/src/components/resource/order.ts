import type { GridSort } from "./grid";

/** Columns that rows are put in the order of at once. The server that reads a service's tables takes no more. */
const MOST = 3;

/** The order an address asks for: `status,-created_at` is by status, and the newest first where that's the same. A column there isn't is left out. */
export function orderOf(asked: string | undefined, has: (column: string) => boolean): GridSort[] {
  const all = (asked ?? "").split(",").flatMap((one) => {
    const desc = one.startsWith("-");
    try {
      const column = decodeURIComponent(desc ? one.slice(1) : one);
      return has(column) ? [{ column, desc }] : [];
    } catch {
      return [];
    }
  });
  return all.slice(0, MOST);
}
/** As an address says it, or nothing. A name can hold a comma, or start with a minus. */
export const orderIn = (order: readonly GridSort[]) => order.map(({ column, desc }) => (desc ? "-" : "") + column.replace(/^-|[%,]/g, (c) => "%" + c.charCodeAt(0).toString(16))).join(",") || null;

/** What Shift does: the column after the others, then from its other end, then out again. Where there's no room left it takes the last one's place. */
export function beside(order: readonly GridSort[], column: string): GridSort[] {
  const was = order.find((s) => s.column === column);
  if (!was) return [...order.slice(0, MOST - 1), { column, desc: false }];
  return order.flatMap((s) => (s !== was ? [s] : s.desc ? [] : [{ column, desc: true }]));
}
