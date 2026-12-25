import { ENTRIES, type FunctionFile } from "@/lib/apps-function";
import { diffLines } from "@/lib/diff";
import type { LogLine, SentAnswer } from "@/lib/apps-api";
import type { Deploy } from "./data";

/** What somebody has open of a function: its files as they were deployed, and as they are now. */
export type Held = { /** Nothing was deployed yet when it's empty. */ base: readonly FunctionFile[]; /** The upload they're from. */ from: string | null; files: readonly FunctionFile[]; open: string };

export const same = (a: readonly FunctionFile[], b: readonly FunctionFile[]) => a.length === b.length && a.every((f) => b.some((o) => o.path === f.path && o.text === f.text));
export const isDirty = (h: Held) => !same(h.base, h.files);
/** The one that runs first, then its other code by name, and what roll or a tool wrote last. */
export const inOrder = (files: readonly FunctionFile[]) => {
  const rank = (f: FunctionFile) => (ENTRIES.includes(f.path) ? 0 : f.path === "package.json" ? 2 : 1);
  return [...files].sort((a, b) => rank(a) - rank(b) || a.path.localeCompare(b.path));
};
/** "New", "Changed", or nothing. */
export const markOf = (h: Held, f: FunctionFile) => {
  const was = h.base.find((b) => b.path === f.path);
  return !was ? (h.base.length ? "New" : undefined) : was.text === f.text ? undefined : "Changed";
};
/** "2 files changed", counting the ones that are gone. */
export function sayChanged(h: Held): string {
  const n = h.files.filter((f) => markOf(h, f)).length + h.base.filter((b) => !h.files.some((f) => f.path === b.path)).length;
  return n === 1 ? "1 file changed" : `${n} files changed`;
}
/** One file's change, told apart from the next one's: "index.ts line 3 changed", "index.ts changed, +4 −2". Never what the lines say: a key can be typed there, and whoever sees the list reads this. */
function oneChanged(h: Held, path: string): string {
  const text = (files: readonly FunctionFile[]) => files.find((f) => f.path === path)?.text ?? "";
  const rows = diffLines(text(h.base), text(h.files));
  const added = rows.filter((r) => r.kind === "add"), gone = rows.filter((r) => r.kind === "del").length;
  return added.length === 1 && gone === 1 ? `${path} line ${added[0].new} changed` : `${path} changed, +${added.length} −${gone}`;
}
/** What its deployment is called: "index.ts line 3 changed", "index.ts and tax.ts changed, vat.ts added". */
export function titleFor(h: Held): string {
  if (!h.base.length) return "Its first version";
  const names = (paths: string[], did: string) => (!paths.length ? [] : paths.length > 2 ? [`${paths.length} files ${did}`] : [`${paths.join(" and ")} ${did}`]);
  const of = (mark: string) => h.files.filter((f) => markOf(h, f) === mark).map((f) => f.path);
  const gone = h.base.filter((b) => !h.files.some((f) => f.path === b.path)).map((b) => b.path);
  const changed = of("Changed");
  return [...(changed.length === 1 ? [oneChanged(h, changed[0])] : names(changed, "changed")), ...names(of("New"), "added"), ...names(gone, "removed")].join(", ") || "The same files again";
}
export type Changed = { path: string; is?: "New" | "Gone"; rows: { kind: "add" | "del" | "ctx" | "gap"; text: string }[] };
/** File by file what isn't the same, each change with the two lines around it. */
export function changesOf(was: readonly FunctionFile[], will: readonly FunctionFile[]): Changed[] {
  const all = inOrder([...will, ...was.filter((w) => !will.some((f) => f.path === w.path))]);
  return all.flatMap(({ path }): Changed[] => {
    const a = was.find((f) => f.path === path), b = will.find((f) => f.path === path);
    if (a?.text === b?.text) return [];
    const lines = diffLines(a?.text ?? "", b?.text ?? "").filter((l) => (a && b) || l.kind !== (a ? "add" : "del"));
    const near = lines.map((_, i) => lines.slice(Math.max(0, i - 2), i + 3).some((l) => l.kind !== "ctx"));
    const rows = lines.flatMap((l, i): Changed["rows"] => (near[i] ? [...(i && !near[i - 1] ? [{ kind: "gap" as const, text: "" }] : []), { kind: l.kind as "add" | "del" | "ctx", text: l.text }] : []));
    return [{ path, ...(!a ? { is: "New" as const } : !b ? { is: "Gone" as const } : {}), rows }];
  });
}
/** The package.json roll writes for what the files import, and writes again at each deploy. */
export const isWritten = (f: FunctionFile) => f.path === "package.json" && /"roll":\s*\{\s*"written":\s*"imports"/.test(f.text);
const over = new Set(["failed", "canceled", "superseded"]);
/**
 * A newer upload than the one these files are from, which somebody else made. Newest first, as `deploys` is.
 * `now`: the list was read just now, so an upload that isn't in it is older than all of them, never still to come.
 */
export function theirsOf(deploys: readonly Deploy[], from: string | null, now = false): Deploy | undefined {
  const at = deploys.findIndex((d) => d.id === from);
  if (from && at < 0 && !now) return undefined;
  return deploys.slice(0, at < 0 ? undefined : at).find((d) => d.trigger === "upload" && !over.has(d.status));
}
/** How long an upload takes to be live, from the middle one of the last few. */
export function takesOf(deploys: readonly Deploy[]): number | undefined {
  const took = deploys.flatMap((d) => (d.trigger === "upload" && d.finished_at && (d.status === "active" || d.status === "inactive") ? [d.finished_at - d.created_at] : [])).slice(0, 7);
  return took.sort((a, b) => a - b)[took.length >> 1];
}

export type Spot = { path: string; line: number };
/** What went wrong, and where in these files, when it says so. */
export type Trouble = { why: string; at?: Spot; t?: number };
/** The first of these files a line names: "/app/index.ts:3", "file:///app/index.ts:4:26". Never a package's file of the same name. */
function spotIn(text: string, files: readonly FunctionFile[]): Spot | undefined {
  for (const [, path, line] of text.matchAll(/([\w@./-]+\.\w+):(\d+)/g)) {
    const name = path.replace(/^\/*(app\/)?/, "");
    const file = files.find((f) => f.path === name);
    if (file && +line > 0 && +line <= file.text.split("\n").length) return { path: file.path, line: +line };
  }
  return undefined;
}
const ERROR = /^(?:Uncaught )?(?:[A-Z]\w*)?(?:Error|Exception)(?: \[\w+\])?: (.+)/;
/**
 * The last error it printed. A function's code is first read when it's asked something, so a typo is
 * no failed build: it's live, and says this. Node names the line before the error for a typo, and under it for the rest.
 */
export function printedError(lines: readonly Pick<LogLine, "t" | "text" | "stream">[], files: readonly FunctionFile[]): Trouble | undefined {
  for (let i = lines.length - 1; i >= 0; i--) {
    const why = lines[i].stream === "stderr" && ERROR.exec(lines[i].text)?.[1];
    if (!why) continue;
    let at = spotIn(lines[i].text, files);
    for (let n = i + 1; !at && n < lines.length && /^\s+at /.test(lines[n].text); n++) at = spotIn(lines[n].text, files);
    for (let n = i - 1; !at && n >= Math.max(0, i - 8) && !/^\s+at /.test(lines[n].text); n--) at = spotIn(lines[n].text, files);
    return { why, at, t: lines[i].t };
  }
  return undefined;
}
/** Why a build failed, in what npm said. The deployment itself only knows that it did. */
export function buildError(lines: readonly Pick<LogLine, "text">[], files: readonly FunctionFile[]): Trouble | undefined {
  const where = (name: string): Spot | undefined => {
    const asks = [`"${name}"`, `'${name}'`, `"${name}/`, `'${name}/`];
    for (const f of inOrder(files)) {
      const line = f.text.split("\n").findIndex((l) => asks.some((a) => l.includes(a)));
      if (line >= 0) return { path: f.path, line: line + 1 };
    }
    return undefined;
  };
  for (const { text } of lines) {
    const none = /npm error 404\s+'?(@?[^@'\s]+)@[^'\s]*'? is not in this registry/.exec(text);
    if (none) return { why: `There's no npm package called ${none[1]}`, at: where(none[1]) };
    const version = /npm error notarget No matching version found for (@?[^@\s]+)@(\S+?)\.?$/.exec(text);
    if (version) return { why: `There's no ${version[1]} ${version[2]} on npm`, at: where(version[1]) };
  }
  const said = lines.find((l) => /npm error (?!code |404\s*$|A complete log)\S/.test(l.text));
  return said && { why: said.text.replace(/^.*?npm error\s+/, "") };
}
export type Spoken = "json" | "text";
/** An answer's body as it's read, and as what. Cut short it isn't JSON any more. */
export function bodyOf({ headers, body, truncated }: Pick<SentAnswer, "headers" | "body" | "truncated">): { text: string; is: Spoken } {
  if (truncated || !/\bjson\b/i.test(headers["content-type"] ?? "")) return { text: body, is: "text" };
  try {
    return { text: JSON.stringify(JSON.parse(body), null, 2), is: "json" };
  } catch {
    return { text: body, is: "text" };
  }
}
