import { useCallback, useEffect, useRef, useState } from "react";
import { storageApi, type FileMove, type MoveAsk, type MoveLeft, type MovePlan } from "@/lib/storage-api";
import { asked } from "../data";
import { nameOf, within } from "../folder";
import { some } from "./words";

export type Moves = {
  /** The last week's, newest first; `null`: this roll doesn't move folders, or not for this person. */
  all: readonly FileMove[] | null;
  going?: FileMove;
  start: (ask: MoveAsk) => Promise<void>;
  /** `open`: its files may be anyone's again. */
  undo: (id: string, open?: boolean) => Promise<void>;
  stop: (id: string) => Promise<void>;
};
/**
 * What has moved, and what's moving, whoever began it. Names of folders are what somebody stored, so like
 * the lists they're gone with the page. `ended` hears of those begun here, `changed` of every one.
 */
export function useMoves(bucket: string, here: boolean, changed: (still: boolean) => void, ended: (m: FileMove, undid?: FileMove) => void): Moves {
  const [all, set] = useState<Moves["all"]>(null);
  const [turn, next] = useState(0);
  const mine = useRef(new Set<string>());
  const was = useRef<readonly FileMove[]>([]);
  const tell = useRef({ changed, ended });
  tell.current = { changed, ended };
  useEffect(() => {
    if (!here) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let gone = false;
    let quick = 0;
    const read = async () => {
      let wait = 20_000;
      try {
        const { moves } = document.visibilityState === "visible" ? await asked(storageApi.moves(bucket)) : { moves: was.current };
        if (gone) return;
        const before = new Map(was.current.map((m) => [m.id, m]));
        was.current = moves;
        set(moves);
        const going = moves.some((m) => m.state === "running");
        if (moves.some((m) => (before.get(m.id)?.state ?? "running") === "running" && (m.state !== "running" || m.done !== before.get(m.id)?.done) && (before.has(m.id) || mine.current.has(m.id)))) tell.current.changed(going);
        for (const m of moves) if (m.state !== "running" && mine.current.delete(m.id)) tell.current.ended(m, moves.find((o) => o.id === m.undoes));
        if (going) wait = Math.min(2000, 300 * ++quick);
      } catch (e) {
        if (gone) return;
        // An older roll, or a role that may not: nothing is offered then.
        if ([401, 403, 404].includes((e as { status?: number }).status ?? 0)) return set(null);
      }
      timer = setTimeout(read, wait);
    };
    void read();
    return () => {
      gone = true;
      clearTimeout(timer);
    };
  }, [bucket, here, turn]);
  const begun = useCallback((m: FileMove) => {
    mine.current.add(m.id);
    next((n) => n + 1);
  }, []);
  return {
    all,
    going: all?.find((m) => m.state === "running"),
    start: async (ask) => begun(await asked(storageApi.startMove(bucket, ask))),
    undo: async (id, open) => begun(await asked(storageApi.undoMove(bucket, id, open))),
    stop: async (id) => {
      await asked(storageApi.stopMove(bucket, id));
      next((n) => n + 1);
    },
  };
}

const isDir = (path: string) => path.endsWith("/");
/** "archive/reviews", as it's said. */
export const said = (path: string) => path.replace(/\/$/, "");
/** Whether only its name changed, and not where it is. */
const renamed = (m: { from: string; to: string }) => within(m.from) === within(m.to);

/** Why a new name can't be; nothing where it can. */
export function wrongName(from: string, to: string, copy: boolean) {
  const name = nameOf(to);
  if (!name) return "It needs a name";
  if (/\/\//.test(to)) return "A folder in it has no name";
  if (new TextEncoder().encode(to).length > 1024) return "That's too long";
  if (to === from) return copy ? "It's there already. Give the copy another name" : "";
  if (isDir(from) && to.startsWith(from)) return "A folder can't go into itself";
  if (isDir(from) && from.startsWith(to)) return "It's in that folder. Give it another name";
}

export type Said = { text: string; bad?: boolean };
/** What somebody should know before it starts, the most important last. */
export function about(plan: MovePlan, { from, to, copy }: MoveAsk): Said[] {
  const dir = isDir(from);
  const out: Said[] = [];
  const say = (text: string, bad?: boolean) => out.push({ text, bad });
  if (!copy) {
    const live = plan.links ? ` That includes ${plan.links === 1 ? "a link" : `${plan.links.toLocaleString("en-US")} links`} somebody shared, which still ${plan.links === 1 ? "works" : "work"} now.` : "";
    say(`Links, addresses and apps that use the old name${dir ? "s" : ""} stop finding ${dir ? "these files" : "this file"}.${live}`);
  }
  if (plan.joins) say(`There's a folder called ${nameOf(to)} there already. ${plan.files === 1 ? "This file joins" : "These files join"} it.`);
  const { goes, stays } = plan.rules;
  const own = goes[to];
  if (own === "private") say(`It stays private.${stays.includes(from) ? " The old name stays private too." : ""}`);
  if (own === "public") say("It stays public, by its own rule.");
  const inner = Object.keys(goes).filter((f) => f !== to).length;
  const left = stays.filter((f) => f !== from).length;
  if (inner) say(`${some(inner, "folder")} in it ${inner === 1 ? "keeps its" : "keep their"} own rule${left ? `, and ${left === 1 ? "an old name stays" : "their old names stay"} private too` : ""}.`);
  if (!plan.undo) say("It can't be undone: these are more files than roll remembers.", true);
  const [it, they] = dir ? ["these files", "them"] : ["this file", "it"];
  if (plan.opens) say(`Anyone could open ${it} there. Now only people and apps with access can.`, true);
  if (plan.opens === null) say(`roll can't tell whether anyone could open ${it} there. Go on only if anyone may open ${they}.`, true);
  return out;
}

const REASONS: Record<MoveLeft, [string, string]> = {
  taken: ["its name is taken there", "their names are taken there"],
  newer: ["it was written meanwhile", "they were written meanwhile"],
  locked: ["it's locked", "they're locked"],
  too_long: ["its new name would be too long", "their new names would be too long"],
  refused: ["the bucket's limits refuse it there", "the bucket's limits refuse them there"],
  changed: ["it was changed since", "they were changed since"],
};
/** "12 files stayed: their names are taken there". */
export function stayed({ left: { count } }: Pick<FileMove, "left">) {
  const all = Object.entries(count) as [MoveLeft, number][];
  const n = all.reduce((sum, [, k]) => sum + k, 0);
  if (!n) return "";
  return `${some(n, "file")} stayed: ${all.length === 1 ? REASONS[all[0][0]][n === 1 ? 0 : 1] : all.map(([why, k]) => `${k.toLocaleString("en-US")} because ${REASONS[why][k === 1 ? 0 : 1]}`).join(", ")}`;
}
/** How one ended, for whoever began it. `undid`: what it undoes, where it does. */
export function ending(m: FileMove, undid?: FileMove): string {
  const [from, to] = [m.from ?? "", m.to ?? ""];
  const rest = stayed(m);
  if (m.state !== "done") {
    const far = m.of === null ? some(m.done, "file") : `${m.done.toLocaleString("en-US")} of ${some(m.of, "file")}`;
    return `${m.state === "failed" ? `It stopped by itself${m.error ? `: ${m.error}` : ""}` : "Stopped"}. ${far} ${m.copy ? (m.done === 1 ? "is" : "are") + " copied" : "moved, the rest is where it was"}`;
  }
  const what = m.undoes ? (undid?.copy ? `The copy of ${nameOf(to)} is gone` : `${nameOf(to)} is back`) : m.copy ? `${nameOf(from)} is copied to ${said(to)}` : renamed({ from, to }) ? `${nameOf(from)} is called ${nameOf(to)} now` : `${nameOf(from)} is in ${said(within(to)) || "the top"} now`;
  return what + (rest ? `. ${rest}` : "");
}
/** Where something went that isn't at `path` any more. */
export function wentTo(path: string, moves: readonly FileMove[] | null) {
  const m = moves?.find((m) => m.from !== null && m.to !== null && !m.copy && m.done > 0 && !m.undone_by && (path === m.from || (isDir(m.from) && path.startsWith(m.from))));
  return m && { path: m.to! + path.slice(m.from!.length), move: m };
}
