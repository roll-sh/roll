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

export function parseTable(text: string, path: string): Table {
  const sep = /\.tsv$/i.test(path) ? "\t" : ",";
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
    rows.push(row);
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
      if (rows.length >= TABLE_ROWS) {
        truncated = i + 1 < text.length;
        return { rows, truncated };
      }
    } else cell += c;
  }
  if (cell !== "" || row.length) endRow();
  return { rows, truncated };
}
