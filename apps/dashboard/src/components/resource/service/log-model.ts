import type { AccessLine, DrainStop, LogDrain, LogLine } from "@/lib/apps-api";
import { matchesTerms, splitFilter, wordsMatch } from "@/lib/log-where";
import type { Crash } from "./model";

/** What's read: what the app prints, what it's asked, how it was built, or its errors put together. */
export type Kind = "output" | "requests" | "build" | "errors";
/** What's left of it: one word in the address, and what it asks of the server. The most used first; `apart` begins the other group. */
export const only = {
  output: {
    warnings: { name: "Warnings and errors", ask: { level: "warn" } },
    errors: { name: "Only errors", ask: { level: "error" } },
    info: { name: "Info and worse", ask: { level: "info" } },
    debug: { name: "Debug and worse", ask: { level: "debug" } },
    stdout: { name: "Only stdout", ask: { stream: "stdout" }, apart: true },
    stderr: { name: "Only stderr", ask: { stream: "stderr" } },
    roll: { name: "What roll says", ask: { stream: "system" } },
  },
  requests: {
    failed: { name: "Failed, 5xx", ask: { status: "5xx" } },
    refused: { name: "Refused, 4xx", ask: { status: "4xx" } },
    fine: { name: "Answered, 2xx", ask: { status: "2xx" } },
    turned: { name: "Turned away by roll", ask: { by: "any" } },
    over500ms: { name: "Slower than 500 ms", ask: { min_ms: 500 }, apart: true },
    slow: { name: "Slower than 1 s", ask: { min_ms: 1000 } },
    over5s: { name: "Slower than 5 s", ask: { min_ms: 5000 } },
  },
} as const;
export type Narrow = { level?: "warn" | "error" | "info" | "debug"; stream?: string; status?: string; min_ms?: number; by?: string };
export const narrowOf = (kind: Kind, word: string | undefined): Narrow => (word && (only as Record<string, Record<string, { ask: Narrow }>>)[kind]?.[word]?.ask) || {};

const sourceOf = { output: "runtime", requests: "http", build: "build", errors: "runtime" } as const;
/** Where these lines would be copied to if that were still the project's. */
export const stoppedCopies = (drains: readonly LogDrain[], kind: Kind, service: string, env: string) =>
  drains.filter((d) => d.stopped && d.sources.includes(sourceOf[kind]) && (!d.services.length || d.services.includes(service)) && (d.environments.length ? d.environments.includes(env) : d.previews || !env.startsWith("pv-")));
const nowThat: Record<DrainStop, string> = { elsewhere: "belongs to another project now", not_ours: "isn't this project's any more", off_canvas: "isn't in this project any more", gone: "isn't there any more" };
/** Why, in a sentence. `search`: the name of one the project knows. */
export function whyStopped(copies: readonly LogDrain[], search: (ref: string) => string | undefined): string {
  if (copies.length > 1) return `${copies.length} copies of these lines have stopped. What they went to isn't this project's any more.`;
  const [{ cluster, format, stopped }] = copies;
  const name = cluster && search(cluster);
  return `These lines aren't copied any more. The ${format === "search" ? "search" : "bucket"} ${name || "they went to"} ${nowThat[stopped!] ?? nowThat.not_ours}.`;
}

/** A line with what belongs to it: the rest of its stack trace, the request it stands for, or how a process ended. */
export type Entry = { key: string; line: LogLine; more: LogLine[]; request?: AccessLine; ended?: boolean };

export function requestOf(l: LogLine): AccessLine | undefined {
  if (l.stream !== "http") return undefined;
  try {
    return JSON.parse(l.text) as AccessLine;
  } catch {
    return undefined;
  }
}

/** The stream can't be asked for these, so its lines are looked at here. */
export function fits({ status, min_ms, by }: Narrow, l: LogLine) {
  if (!status && !min_ms && !by) return true;
  const r = requestOf(l);
  return !!r && (!status || String(r.status)[0] === status[0]) && (!min_ms || r.ms >= min_ms) && (!by || !!r.by);
}

/** Older lines before newer ones. Where both have the same, it's there once. */
export function joined(older: LogLine[], newer: LogLine[]): LogLine[] {
  if (!older.length || !newer.length) return older.length ? older : newer.slice();
  const [from, to] = [newer[0].t, older[older.length - 1].t];
  const name = (l: LogLine) => `${l.t}|${l.instance}|${l.stream}|${l.text}`;
  const both = new Set<string>();
  for (const l of newer) if (l.t <= to) both.add(name(l));
  return [...(both.size ? older.filter((l) => l.t < from || !both.has(name(l))) : older), ...newer];
}

/** Colours and moves an app writes for a terminal. */
const plain = (text: string) => (text.includes("\u001b") ? text.replace(/\u001b\[[0-9;?]*[ -/]*[@-~]/g, "") : text);

/** Lines as they're read: the newest first, a stack trace under its first line. */
export function entriesOf(lines: readonly LogLine[]): Entry[] {
  const all: Entry[] = [];
  const open = new Map<string, Entry>();
  const seen = new Map<string, number>();
  for (const l of lines) {
    const from = `${l.instance}|${l.stream}`;
    const over = l.trace === "more" ? open.get(from) : undefined;
    if (over) {
      over.more.push({ ...l, text: plain(l.text) });
      continue;
    }
    // Two lines can say the same at the same time: they're numbered.
    const same = `${l.t}|${from}|${l.text.length}`;
    const n = seen.get(same) ?? 0;
    seen.set(same, n + 1);
    const entry: Entry = { key: `${same}|${n}`, line: { ...l, text: plain(l.text) }, more: [], request: requestOf(l) };
    all.push(entry);
    if (l.trace === "start") open.set(from, entry);
    else open.delete(from);
  }
  return all.reverse();
}

/** How each process ended, as a line where it happened: after the last thing it said. */
export function withEnds(entries: readonly Entry[], crashes: readonly Crash[]): Entry[] {
  const all = [...entries];
  for (const c of crashes) {
    const ended: Entry = {
      key: `end|${c.at}|${c.instance}`,
      line: { t: c.at, stream: "system", instance: c.instance, deployment: c.deployment, text: c.reason.replace(/^It /, "The process "), level: "fatal" },
      more: [],
      ended: true,
    };
    // Roll notices a moment after the last line was printed, or a moment before it was written down.
    const last = all.findIndex((e) => !e.ended && e.line.instance === c.instance && Math.abs(e.line.t - c.at) < 3000);
    const at = last >= 0 ? last : all.findIndex((e) => e.line.t <= c.at);
    all.splice(at < 0 ? all.length : at, 0, ended);
  }
  return all;
}

/** What's shown as a file, the oldest first and without colours: as a terminal has it, or each line as the API answers it, one object a line. How a process ended is this page's own, so it isn't in the second. */
export const asText = (entries: readonly Entry[]) => [...entries].reverse().flatMap((e) => [`${new Date(e.line.t).toISOString()} ${e.line.instance ?? "-"} ${e.line.text}`, ...e.more.map((m) => m.text)]).join("\n") + "\n";
export const asJson = (entries: readonly Entry[]) => [...entries].reverse().flatMap((e) => (e.ended ? [] : [e.line, ...e.more])).map((l) => JSON.stringify(l) + "\n").join("");

/** Whether what somebody types is in it: every word, `"a phrase"`, `-without`, or a field as `user:42`. */
export function finds(typed: string): (e: Entry) => boolean {
  if (!typed.trim()) return () => true;
  const { words, terms } = splitFilter(typed);
  return (e) => {
    const text = e.ended ? `${e.line.text} exit crash` : e.more.length ? [e.line.text, ...e.more.map((m) => m.text)].join("\n") : e.line.text;
    return wordsMatch(words, text) && matchesTerms(terms, e.line.text);
  };
}

/** How many there were at each time, and how many of them went wrong. */
export function spread(entries: readonly Entry[], from: number, to: number, n = 60) {
  const bars = Array.from({ length: n }, () => ({ all: 0, bad: 0 }));
  for (const e of entries) {
    const bar = bars[Math.min(n - 1, Math.max(0, Math.floor(((e.line.t - from) / Math.max(1, to - from)) * n)))];
    bar.all++;
    if (isBad(e)) bar.bad++;
  }
  return bars;
}
export const isBad = (e: Entry) => !!e.ended || (e.request ? e.request.status >= 500 : e.line.level === "error" || e.line.level === "fatal");

/** Keys that say so by how they begin, roll's own too, and an address with a password in it. */
const BEGINS = /\b((sk|pk|rk)[-_]|whsec_|gh[opsur]_|github_pat_|glpat-|xox[a-z]-|npg_|hf_|rl[a-z]{1,2}_|AKIA|ASIA|AIza|eyJ)[\w-]{8,}|-----BEGIN|:\/\/[^\s/:@]*:[^\s/@]+@/;
const SAID = /(password|passwd|secret|token|api[-_]?key)\w*["']?\s*[:=]\s*["']?[^\s"']{4,}|\b(bearer|basic)\s+\S{8,}/i;
const sortOf = (c: string) => (/\d/.test(c) ? 0 : /[a-z]/.test(c) ? 1 : 2);
/** Letters and digits in no order, as nobody writes a name. What people do look for isn't one: a commit, a trace, a request's id. */
function random(run: string) {
  if (/^[\da-f-]+$/i.test(run)) return run.length > 40;
  const turns = [...run].filter((c, i) => i && sortOf(c) !== sortOf(run[i - 1])).length / run.length;
  return /\d/.test(run) && (/[a-z]/.test(run) && /[A-Z]/.test(run) ? run.length >= 16 && turns > 0.4 : run.length >= 32 && turns > 0.25);
}
/** Whether what somebody looks for could be a password or a key: then it stays out of the address, which people send around. */
export const looksLikeAKey = (typed: string) => BEGINS.test(typed) || SAID.test(typed) || (typed.match(/[A-Za-z\d+-]{16,}/g) ?? []).some(random);
