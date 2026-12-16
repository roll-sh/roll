/**
 * A Jupyter notebook (nbformat 4) read for its file page, GitHub's way: text cells as markdown,
 * code cells with what they printed. Nothing in it runs or renders as a page: an output's HTML is
 * left out (its plain text shows, when it has one), a picture is a `data:` address of an image
 * type checked to be base64, and an error's colour codes are taken out.
 */

export type NotebookOutput = { kind: "text"; text: string; error?: boolean } | { kind: "image"; src: string };
export type NotebookCell =
  | { kind: "markdown"; source: string }
  | { kind: "code"; source: string; count: number | null; outputs: NotebookOutput[] }
  | { kind: "raw"; source: string };
export interface Notebook {
  /** The kernel's language as notebooks name it (`python`), when it says. */
  lang: string | null;
  cells: NotebookCell[];
  /** It has more cells than are shown (`NOTEBOOK_MAX_CELLS`). */
  truncated: boolean;
}

/** Cells past this aren't shown (the file is a download away). */
export const NOTEBOOK_MAX_CELLS = 2000;

const IMAGE_TYPES = ["image/png", "image/jpeg", "image/gif", "image/webp"];
const BASE64 = /^[A-Za-z0-9+/]+={0,2}$/;
// Terminal colours in a traceback (`\x1b[0;31m`).
const ANSI = /\x1b\[[0-9;]*[A-Za-z]/g;

/** What a terminal shows of printed text: its colour codes out, and a line rewritten with `\r`
 *  (a progress bar) as it was left. */
const terminal = (t: string) =>
  t
    .replace(ANSI, "")
    .split("\n")
    .map((l) => {
      const line = l.replace(/\r$/, "");
      return line.slice(line.lastIndexOf("\r") + 1);
    })
    .join("\n");

/** A notebook field that's a string or a list of lines. */
const text = (v: unknown): string => (typeof v === "string" ? v : Array.isArray(v) ? v.filter((x) => typeof x === "string").join("") : "");

function output(o: Record<string, unknown>): NotebookOutput | null {
  if (o.output_type === "stream") return { kind: "text", text: terminal(text(o.text)), error: o.name === "stderr" };
  if (o.output_type === "error") {
    const trace = text(Array.isArray(o.traceback) ? (o.traceback as unknown[]).map((l) => `${l}\n`) : "");
    return { kind: "text", text: terminal(trace || `${text(o.ename)}: ${text(o.evalue)}`), error: true };
  }
  if (o.output_type === "execute_result" || o.output_type === "display_data") {
    const data = (o.data && typeof o.data === "object" ? o.data : {}) as Record<string, unknown>;
    for (const type of IMAGE_TYPES) {
      const b64 = text(data[type]).replace(/\s/g, "");
      if (b64 && BASE64.test(b64)) return { kind: "image", src: `data:${type};base64,${b64}` };
    }
    const plain = terminal(text(data["text/plain"]));
    return plain ? { kind: "text", text: plain } : null;
  }
  return null;
}

/** The notebook in `source`, or null when it isn't one (the page shows its source instead). */
export function parseNotebook(source: string): Notebook | null {
  let nb: unknown;
  try {
    nb = JSON.parse(source);
  } catch {
    return null;
  }
  if (!nb || typeof nb !== "object" || !Array.isArray((nb as { cells?: unknown }).cells)) return null;
  const { cells, metadata } = nb as { cells: unknown[]; metadata?: { kernelspec?: { language?: unknown }; language_info?: { name?: unknown } } };
  const lang = metadata?.language_info?.name ?? metadata?.kernelspec?.language;
  const out: NotebookCell[] = [];
  for (const c of cells.slice(0, NOTEBOOK_MAX_CELLS)) {
    if (!c || typeof c !== "object") continue;
    const cell = c as Record<string, unknown>;
    const src = text(cell.source);
    if (cell.cell_type === "markdown") out.push({ kind: "markdown", source: src });
    else if (cell.cell_type === "code") {
      const outputs = Array.isArray(cell.outputs) ? cell.outputs.flatMap((o) => (o && typeof o === "object" ? (output(o as Record<string, unknown>) ?? []) : [])) : [];
      out.push({ kind: "code", source: src.replace(/\n$/, ""), count: typeof cell.execution_count === "number" ? cell.execution_count : null, outputs });
    } else out.push({ kind: "raw", source: src });
  }
  return { lang: typeof lang === "string" ? lang : null, cells: out, truncated: cells.length > NOTEBOOK_MAX_CELLS };
}

/** A notebook language's file extension, for the highlighter. */
export function notebookExtension(lang: string | null): string | null {
  if (!lang) return null;
  const l = lang.toLowerCase();
  return ({ python: "py", python3: "py", r: "r", julia: "jl", javascript: "js", typescript: "ts", scala: "scala", ruby: "rb", go: "go", rust: "rs", bash: "sh", sql: "sql" } as Record<string, string>)[l] ?? l;
}
