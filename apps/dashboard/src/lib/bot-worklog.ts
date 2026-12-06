/**
 * A bot turn's work log as the session screen folds it (docs/code/bots.md §10.2.6, T3 Code's work
 * groups): runs of the same kind of step (reads, edits, searches) become one sentence that opens to
 * every step; anything else is its own row. And what a stopped turn kept, said in a line.
 */

import type { LiveStep } from "./bots-api";
import { VERBS } from "./bot-state";

export type LogEntry = { kind: "step"; step: LiveStep } | { kind: "group"; id: string; steps: LiveStep[]; text: string; running: boolean; failed: boolean };

const GROUPS = new Set<LiveStep["kind"]>(["read", "edit", "search", "web"]);

const files = (steps: LiveStep[]) => steps.reduce((n, s) => n + (s.count && s.count > 1 ? s.count : 1), 0);

/** The sentence for a run of steps: "Read 4 files", "Editing 3 files", "Searched 5 times". */
export function groupText(steps: LiveStep[]): string {
  const k = steps[0].kind;
  const running = steps.some((s) => s.status === "running");
  const v = VERBS[k];
  const verb = running ? v.present : v.past;
  if (k === "search") return `${verb} ${steps.length} times`;
  if (k === "web") return `${verb} ${steps.length} pages`;
  const n = files(steps);
  return `${verb} ${n} ${v.unit ?? "file"}${n === 1 ? "" : "s"}`;
}

/** Steps (oldest first) folded into entries: two or more of a groupable kind in a row are one group. */
export function foldSteps(steps: readonly LiveStep[]): LogEntry[] {
  const out: LogEntry[] = [];
  let run: LiveStep[] = [];
  const flush = () => {
    if (run.length > 1) out.push({ kind: "group", id: run[0].id, steps: run, text: groupText(run), running: run.some((s) => s.status === "running"), failed: run.some((s) => s.status === "failed") });
    else if (run.length === 1) out.push({ kind: "step", step: run[0] });
    run = [];
  };
  for (const s of steps) {
    if (GROUPS.has(s.kind) && (!run.length || run[0].kind === s.kind)) run.push(s);
    else {
      flush();
      if (GROUPS.has(s.kind)) run.push(s);
      else out.push({ kind: "step", step: s });
    }
  }
  flush();
  return out;
}

/** What a stopped turn kept, as a sentence: what it pushed and edited (pushed work stays on its branch). */
export function keptLine(steps: readonly LiveStep[], branch: string | null): string {
  const pushes = steps.filter((s) => s.kind === "push" && s.status === "done");
  const edited = new Set(steps.filter((s) => s.kind === "edit" && s.status === "done").map((s) => s.arg)).size;
  if (pushes.length) {
    const to = pushes.at(-1)!.arg || branch || "its branch";
    return `It kept what it pushed to ${to}${edited ? ` (${edited} ${edited === 1 ? "file" : "files"} edited)` : ""}. Nothing after its last push was kept.`;
  }
  if (edited === 1) return "It hadn't pushed: the file it edited wasn't kept.";
  if (edited) return `It hadn't pushed: the ${edited} files it edited weren't kept.`;
  return "It hadn't changed anything.";
}

/** The files its edits touched, newest change last, with the lines they changed when known. */
export function changedFiles(steps: readonly LiveStep[]): { path: string; added: number; removed: number; known: boolean; at: number }[] {
  const by = new Map<string, { path: string; added: number; removed: number; known: boolean; at: number }>();
  for (const s of steps) {
    if (s.kind !== "edit" || s.status === "failed") continue;
    const f = by.get(s.arg) ?? { path: s.arg, added: 0, removed: 0, known: false, at: s.started_at };
    if (s.lines) {
      f.added += s.lines.added;
      f.removed += s.lines.removed;
      f.known = true;
    }
    f.at = s.started_at;
    by.set(s.arg, f);
  }
  return [...by.values()].sort((a, b) => a.at - b.at);
}
