/**
 * A CSV or TSV file as a table (GitHub shows them so): RFC 4180's quoting (a quoted field holds
 * commas, line breaks and doubled quotes), bounded to what a page shows.
 */

export const TABLE = /\.(csv|tsv)$/i;
export const TABLE_ROWS = 1000;
export const TABLE_COLS = 50;
const CELL = 500;

export interface Table {
  rows: string[][];
  /** More rows or columns than shown. */
  truncated: boolean;
}

/** The file as a table, or null when it isn't one: a quote opened and never closed (the rest of
 *  the file would be one cell), so it's read as text. */
export function parseTable(text: string, path: string): Table | null {
  const sep = /\.tsv$/i.test(path) ? "\t" : separator(text);
  const rows: string[][] = [];
  let row: string[] = [];
  let cell = "";
  let quoted = false;
  let truncated = false;
  let i = text.charCodeAt(0) === 0xfeff ? 1 : 0;
  const endCell = () => {
    if (row.length < TABLE_COLS) row.push(cell.length > CELL ? `${cell.slice(0, CELL)}…` : cell);
    else truncated = true;
    cell = "";
  };
  const endRow = () => {
    endCell();
    // A blank line isn't a row.
    if (row.length > 1 || row[0] !== "") rows.push(row);
    row = [];
  };
  for (; i < text.length; i++) {
    const c = text[i];
    if (quoted) {
      if (c === '"' && text[i + 1] === '"') (cell += '"'), i++;
      else if (c === '"') quoted = false;
      else cell += c;
    } else if (c === '"' && cell === "") quoted = true;
    else if (c === sep) endCell();
    else if (c === "\n" || c === "\r") {
      if (c === "\r" && text[i + 1] === "\n") i++;
      endRow();
      if (rows.length >= TABLE_ROWS) return { rows, truncated: truncated || i + 1 < text.length };
    } else cell += c;
  }
  if (quoted) return null;
  if (cell !== "" || row.length) endRow();
  return { rows, truncated };
}

/**
 * A `.csv`'s separator: a comma, or a semicolon where its first line has more of them outside
 * quotes (the CSV a spreadsheet writes where a comma is the decimal point).
 */
function separator(text: string): "," | ";" {
  let [commas, semis, quoted] = [0, 0, false];
  for (let i = 0; i < Math.min(text.length, 65536); i++) {
    const c = text[i];
    if (c === '"') quoted = !quoted;
    else if (quoted) continue;
    else if (c === "\n" || c === "\r") break;
    else if (c === ",") commas++;
    else if (c === ";") semis++;
  }
  return semis > commas ? ";" : ",";
}
