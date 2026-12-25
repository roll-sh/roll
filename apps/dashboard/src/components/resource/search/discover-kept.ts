/** The columns somebody chose for an index or a pattern, in this browser: names of fields, never what's in them. */
const KEY = "roll.search.discover.columns.";
/** So many views of a cluster are kept, the last ones used. */
const MOST = 50;
type Kept = [view: string, columns: string[]][];

function read(cluster: string): Kept {
  try {
    const all: unknown = JSON.parse(localStorage.getItem(KEY + cluster) ?? "[]");
    return Array.isArray(all) ? all.filter((k): k is Kept[number] => Array.isArray(k) && typeof k[0] === "string" && Array.isArray(k[1]) && k[1].every((n) => typeof n === "string")) : [];
  } catch {
    // Storage blocked, or something else wrote there: the usual columns.
    return [];
  }
}
export const keptColumns = (cluster: string, view: string) => read(cluster).find(([v]) => v === view)?.[1] ?? [];
/** None: back to the usual ones. */
export function keepColumns(cluster: string, view: string, columns: string[]) {
  const all: Kept = [...(columns.length ? [[view, columns] as Kept[number]] : []), ...read(cluster).filter(([v]) => v !== view)].slice(0, MOST);
  try {
    if (all.length) localStorage.setItem(KEY + cluster, JSON.stringify(all));
    else localStorage.removeItem(KEY + cluster);
  } catch {
    // Storage blocked: they last until the page is left.
  }
}
