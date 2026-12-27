import { createContext, useCallback, useContext, useEffect, useRef, useSyncExternalStore } from "react";
import { subscribeToken } from "./code-token";
import { forgetAsks } from "./html-asks";
import { inTime, lookAgain, looks } from "./in-time";
import { ApiError, call, callQuiet } from "./roll-api";

/**
 * What an opened card's page last heard, by the path it asked: a page shows that in its first frame
 * and asks again behind it. In memory only, and gone with whoever it was for: signing out, another
 * person or organisation (but for what's about the person in any of them), a role taken away, or an
 * answer that says no.
 *
 * Never for what's stored in a resource (rows, values, messages) or a password. What was opened lives
 * in the component that shows it, and an answer that also holds a password is read without it (`read`).
 */
export type Known<T> = { value?: T; /** Why the last try failed; `value` is then from before. */ error?: Error; /** When it was last heard (ms), 0 for never. */ at: number };
export type Heard<T> = Known<T> & { again: () => Promise<void> };
type Entry = Known<unknown> & { readers: Set<() => void> };
type Read = () => Promise<unknown>;

const entries = new Map<string, Entry>();
const running = new Map<string, Promise<void>>();
/** How often each was changed here: an answer that was asked for before a change doesn't know of it. */
const changes = new Map<string, number>();
/** How many changes of each are on their way to the server. */
const saves = new Map<string, number>();
const nothing: Known<never> = { at: 0 };
/** More pages than anybody goes back and forth between. */
const most = 400;
/** One more each time everything is dropped: an answer still on its way then isn't for whoever looks now. */
let era = 0;

const refused = (e: unknown) => e instanceof ApiError && [401, 403, 404, 410].includes(e.status);

/** Whether it's been heard. One that failed after an answer leaves that one standing. */
export type Answer = "coming" | "here" | "lost";
/** A no, as from a product this roll doesn't run or a list that isn't theirs to read: an answer like any other. */
export function isNo(e: unknown): boolean {
  const status = (e as { status?: unknown } | null | undefined)?.status;
  return typeof status === "number" && status >= 400 && status < 500 && status !== 408 && status !== 429;
}
export const answerOf = ({ value, error }: Known<unknown>): Answer => (value !== undefined || isNo(error) ? "here" : error ? "lost" : "coming");
/** Of several, as one. */
export const allOf = (...each: Answer[]): Answer => (each.includes("coming") ? "coming" : each.includes("lost") ? "lost" : "here");

function put(path: string, next: Known<unknown>) {
  const readers = entries.get(path)?.readers ?? new Set();
  entries.delete(path);
  entries.set(path, { ...next, readers });
  for (const [old, e] of entries) {
    if (entries.size <= most) break;
    if (!e.readers.size) entries.delete(old);
  }
  readers.forEach((read) => read());
}

function hear(path: string, read: Read, long?: boolean) {
  const mine = listen(path, read, long).finally(() => running.get(path) === mine && running.delete(path));
  running.set(path, mine);
  return mine;
}
async function listen(path: string, read: Read, long?: boolean) {
  const asked = era;
  const before = changes.get(path);
  try {
    const value = await inTime(read, long);
    // Whoever changed it asks again once that's saved.
    if (asked === era && before === changes.get(path) && !saves.get(path)) put(path, { value, at: Date.now() });
  } catch (e) {
    if (asked !== era) return;
    const was = entries.get(path);
    put(path, { value: refused(e) ? undefined : was?.value, error: e instanceof Error ? e : new Error(String(e)), at: was?.at ?? 0 });
  }
}

function drop() {
  era++;
  waiting.length = 0;
  running.clear();
  changes.clear();
  for (const [path, { readers }] of [...entries]) {
    if (readers.size) put(path, nothing);
    else entries.delete(path);
  }
}
// Somebody else may look now.
if (typeof window !== "undefined") subscribeToken(drop);
/** Everything heard so far is dropped, also what's still on its way, and what's on screen is asked for again at once. */
export function forgetKnown() {
  forgetAsks();
  drop();
  // Once the page is drawn for whoever looks now: what goes with it isn't asked for. A hidden tab asks when somebody comes back to it.
  if (looks.size) setTimeout(() => document.hidden || lookAgain());
}
/** What's about the person, whichever organisation they look at (`person`). */
const theirs = new Set<string>();
/** The same person looks at another organisation: all of that is dropped but what's about them, which stands until it's heard anew. */
export function forgetScope() {
  const kept = [...entries].filter(([path]) => theirs.has(path));
  forgetKnown();
  for (const [path, { value, error, at }] of kept) put(path, { value, error, at });
}

const changed = (path: string) => void changes.set(path, (changes.get(path) ?? 0) + 1);
/** Sends a change that's shown already. What's asked for in the meantime may not know of it, and isn't shown over it: ask again after. */
export async function saving<T>(path: string, run: () => Promise<T>): Promise<T> {
  saves.set(path, (saves.get(path) ?? 0) + 1);
  try {
    return await run();
  } finally {
    saves.set(path, saves.get(path)! - 1);
    changed(path);
  }
}
/** What's known of it already. Asks nothing. */
export const knownNow = <T>(path: string) => entries.get(path)?.value as T | undefined;
/** What a change just made: shown at once, and heard again after. `part`: the change doesn't know all of it, so whoever looks next asks at once. */
export function setKnown<T>(path: string, change: (was: T) => T, part = false) {
  const e = entries.get(path);
  if (e?.value === undefined) return;
  changed(path);
  put(path, { value: change(e.value as T), error: e.error, at: part ? 0 : e.at });
}

type Ask<T> = {
  /** Asked again this often (ms) while somebody looks; once when left out. */
  every?: number;
  /** The product's own client, where that isn't a plain GET of `path`. */
  read?: () => Promise<T>;
  /** Only what's known already, as while asking would wake something. */
  still?: boolean;
  /** It may take a minute, as going through a whole log does. Else it's given up after 15 seconds without an answer. */
  long?: boolean;
  /** It's about the person, so it stays when they look at another organisation. */
  person?: boolean;
};

/** The answer at `path`, live while it's on screen. `null` asks nothing. */
export function useKnown<T>(path: string | null, { every = 0, read, still, long, person }: Ask<T> = {}): Heard<T> {
  if (path && person) theirs.add(path);
  const latest = useRef(read);
  latest.current = read;
  const subscribe = useCallback(
    (reader: () => void) => {
      if (!path) return () => {};
      if (!entries.has(path)) entries.set(path, { at: 0, readers: new Set() });
      const { readers } = entries.get(path)!;
      readers.add(reader);
      return () => void readers.delete(reader);
    },
    [path],
  );
  const get = () => ((path && entries.get(path)) || nothing) as Known<T>;
  const now = useSyncExternalStore(subscribe, get, () => nothing as Known<T>);
  const again = useCallback(() => (path ? hear(path, latest.current ?? (() => call<T>("GET", path)), long) : Promise.resolve()), [path, long]);
  const look = useContext(Looking);
  useEffect(() => {
    if (!path || still) return;
    let timer: ReturnType<typeof setTimeout>;
    let gone = false;
    const round = async () => {
      clearTimeout(timer);
      if (gone || !look.now || document.hidden) return;
      // Nothing is read over a page on its way in or out.
      if (document.querySelector(".rp-page[data-moving]")) return void (timer = setTimeout(round, 60));
      const heard = entries.get(path)?.at ?? 0;
      if (running.has(path)) await running.get(path);
      else if (Date.now() - heard > (every ? every / 2 : 2000)) await again();
      clearTimeout(timer);
      // What nobody could read yet is tried again sooner: a page says that it's missing.
      if (every && !gone) timer = setTimeout(round, answerOf(entries.get(path) ?? nothing) === "lost" ? Math.min(every, 30_000) : every);
    };
    void round();
    const see = () => void (!gone && look.now && !running.has(path) && again());
    looks.add(see);
    const off = look.subscribe(round);
    document.addEventListener("visibilitychange", round);
    return () => {
      gone = true;
      clearTimeout(timer);
      looks.delete(see);
      off();
      document.removeEventListener("visibilitychange", round);
    };
  }, [path, every, still, again, look]);
  return { value: now.value, error: now.error, at: now.at, again };
}

/** Whether somebody looks at what's in it. A page that's only drawn ahead asks nothing. */
export class Look {
  private readers = new Set<() => void>();
  constructor(public now = false) {}
  set(now: boolean) {
    if (now === this.now) return;
    this.now = now;
    this.readers.forEach((read) => read());
  }
  subscribe = (read: () => void) => {
    this.readers.add(read);
    return () => void this.readers.delete(read);
  };
}
export const Looking = createContext(new Look(true));

/** What's asked before anybody needs it: a few at once, and only what isn't known yet. */
const atOnce = 2;
const fresh = 30_000;
const waiting: { path: string; read: Read }[] = [];
let busy = 0;
let needed = false;
let pointed = false;
/** Answers whether it's still the same person looking, for an answer that's kept somewhere else than where it was asked. */
export function sameEyes(): () => boolean {
  const asked = era;
  return () => asked === era;
}
/** What `run` asks ahead for is needed already, as when an address opens a page: all of it goes out at once. */
export function askNow(run: () => void) {
  needed = true;
  try {
    run();
  } finally {
    needed = false;
  }
}
/** What `run` asks ahead for is somebody's next guess, as the card they point at: it goes before what's only near. */
export function askFirst(run: () => void) {
  pointed = true;
  try {
    run();
  } finally {
    pointed = false;
  }
}
const known = (path: string) => {
  const e = entries.get(path);
  return running.has(path) || (!!e && Date.now() - e.at < fresh);
};
/**
 * Asks ahead, for a card somebody points at or while nothing else happens. Only for reads that wake
 * nothing, open nothing stored and leave no line in an audit log.
 */
export function ahead<T>(path: string, read: () => Promise<T> = () => callQuiet<T>(path)) {
  if (known(path) || entries.get(path)?.readers.size) return;
  if (needed) return void hear(path, read);
  const at = waiting.findIndex((w) => w.path === path);
  if (at >= 0 && !pointed) return;
  if (at >= 0) waiting.splice(at, 1);
  if (pointed) waiting.unshift({ path, read });
  else waiting.push({ path, read });
  next();
}
function next() {
  while (busy < atOnce && waiting.length) {
    const { path, read } = waiting.shift()!;
    // Its page was opened in the meantime, and asked itself.
    if (known(path)) continue;
    busy++;
    void hear(path, read).finally(() => {
      busy--;
      next();
    });
  }
}
