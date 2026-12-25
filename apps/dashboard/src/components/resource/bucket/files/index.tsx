import { useCallback, useEffect, useMemo, useRef, useState, type DragEvent, type ReactNode } from "react";
import { Download, FolderInput, FolderOpen, FolderPlus, Globe, Image, LayoutGrid, Link2, Lock, PanelRight, PenLine, Rows3, Search, Trash2, Upload, X } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuShortcut, MenuTrigger } from "@/components/agents/ui/menu";
import { useKept } from "@/components/agents/ui/kept";
import { copyPlain } from "@/lib/copy-plain";
import { formatBytes } from "@/lib/roll-api";
import { agoMs } from "@/lib/time";
import { enqueue } from "@/lib/upload-queue";
import { usePageAddress } from "../../address";
import { useOpenCard } from "../../open";
import { AskAdmins } from "../../people";
import { Button, Failed, Say, Wait } from "../../states";
import { BranchMenu } from "../branches";
import { isOlder, useBranches, useHere, why } from "../data";
import { sealed } from "@/lib/storage-buckets";
import { nameOf, trail, useFolder, within } from "../folder";
import { objects } from "../older";
import { Ask, type Question } from "./ask";
import { ADMINS_DELETE, addressOf, Details, FolderDetails, GoneDetails, unseen } from "./details";
import { already, anyone, type Back, bringBack, download, downloads, goes, Halfway, keeps, openInBranches, plain, privateOver, remove, setOpen, signedStay, walk, type Dropped } from "./doing";
import { allOf, List, nobody, type Choice } from "./list";
import { clean, Path } from "./path";
import { MoveIt, MovingNow, type Moving } from "./move";
import { ending, said, useMoves, wentTo } from "./moves";
import { Chips, type Only, onlyOf } from "./only";
import { compare, Shelf, useListing, type Ask as Asking, type Item, type Listing, type Sort } from "./shelf";
import { Trash } from "./trash";
import { inside, Tree } from "./tree";
import { Uploads, useGoing } from "./uploads";
import { rowTall } from "./view";
import { nearly, some } from "./words";
import "./files.css";

type View = "folder" | "all" | "search";
const first: Record<View, Sort> = { folder: { by: "name", desc: false }, all: { by: "size", desc: true }, search: { by: "name", desc: false } };
const named = (s: Sort) => s.by === "name" && !s.desc;
const open = ":is([role=dialog], [role=alertdialog], [role=menu]):not([inert], [inert] *, [aria-hidden=true] *)";

/**
 * A folder in an order of its own is sorted here when all of it is known, and by the server when it isn't.
 * Everything else is asked for as it is.
 */
function useWanted(shelf: Shelf, ask: Asking | null): Listing {
  const local = !!ask && !ask.q && !ask.deep;
  const byName = useListing(shelf, local ? inside(ask.dir) : null);
  const other = useListing(shelf, !ask || (local && (named(ask.sort) || !byName.heard || byName.whole)) ? null : ask);
  const { by, desc } = ask?.sort ?? first.folder;
  return useMemo(() => {
    if (!local) return other;
    if (byName.whole) return { ...byName, items: [...byName.items].sort(compare({ by, desc })) };
    // What isn't this person's to see is only counted in the order of names.
    return (by === "name" && !desc) || !byName.heard ? byName : { ...other, size: byName.size, hidden: byName.hidden, counting: byName.counting };
  }, [local, byName, other, by, desc]);
}

export function Files() {
  const { bucket } = useHere();
  // Another bucket (a branch) has files of its own.
  return <Room key={bucket.id} />;
}

function Room() {
  const { bucket: b, again: readBucket } = useHere();
  const branches = useBranches(b).value;
  const { can } = useOpenCard();
  const { asked, go: to, link } = usePageAddress();
  const { folder, visit } = useFolder();
  const [shelf] = useState(() => new Shelf(b.name));
  const here = asked.place === "files";
  const trashed = asked.show === "trash";
  const mayChange = can.change;
  /** Deleting is an admin's, and so is whatever takes a name away: moving, renaming, undoing either. */
  const mayDelete = can.manage;
  const maySee = !!can.contents;

  const [mode, setMode] = useState<"folder" | "all">("folder");
  const [text, setText] = useState("");
  const [typed, setTyped] = useState("");
  const [narrow, setNarrow] = useState(false);
  const [sorts, setSorts] = useState(first);
  const [only, setOnly] = useState<Only>({});
  useEffect(() => {
    if (!text.trim()) return setTyped("");
    const id = setTimeout(() => setTyped(text.trim()), 200);
    return () => clearTimeout(id);
  }, [text]);
  const searching = !!text.trim() && !trashed;
  const view: View = searching ? "search" : mode;
  const sort = sorts[view];

  // ── what's listed ──
  const ask = useMemo((): Asking | null => {
    if (!here || trashed) return null;
    if (view === "search") return typed ? { dir: narrow ? folder : "", q: typed, deep: false, sort, only: onlyOf(only) } : null;
    return view === "all" ? { dir: folder, q: "", deep: true, sort, only: onlyOf(only) } : { dir: folder, q: "", deep: false, sort };
  }, [here, trashed, view, typed, narrow, folder, sort, only]);
  const now = useWanted(shelf, ask);
  // While another word is looked for, what the last one found stays.
  const last = useRef(now);
  if (now.heard || !searching) last.current = now;
  const list = searching ? last.current : now;
  const parent = useListing(shelf, here && !trashed ? inside(folder) : null);
  const top = useListing(shelf, here && searching ? inside("") : null);

  /** Folders somebody made here. A bucket has no empty folders, so they're only on this page until a file is in them. */
  const [made, setMade] = useState<ReadonlySet<string>>(new Set());
  const landed = useCallback(() => {
    shelf.again();
    void readBucket();
  }, [shelf, readBucket]);
  const { all: uploads, going } = useGoing(b.name, landed);
  const moves = useMoves(
    b.name,
    here && !isOlder(),
    (still) => (still ? shelf.glance() : landed()),
    (m, undid) => {
      const [from, now] = [m.from ?? "", m.to ?? ""];
      setMade((old) => (old.has(from) ? new Set([...old].filter((f) => !f.startsWith(from))) : old));
      setToast(
        m.state === "failed"
          ? { say: ending(m), bad: true, does: "Go on", undo: () => moves.start({ from, to: now, copy: m.copy, on_taken: m.on_taken }).catch(failed) }
          : { say: ending(m, undid), undo: m.undo_until && mayDelete ? () => moveBack(m.id) : undefined, does: m.state === "stopped" ? "Move back" : undefined },
      );
      if (m.state !== "done" || m.copy) return;
      // Whoever stood in it goes along, and what was chosen stays chosen under its new name.
      if (from.endsWith("/") && folder.startsWith(from)) return visit(now + folder.slice(from.length), true);
      if (chosen.at === from) choose(within(from) === within(now) ? just({ path: now }) : nobody);
      if (within(from) !== within(now)) setSide(false);
    },
  );
  const moveBack = async (id: string, open?: boolean): Promise<void> => {
    try {
      await moves.undo(id, open);
    } catch (e) {
      if (open || (e as { status?: number }).status !== 409 || !/public: true/.test(why(e))) return failed(e);
      put({ title: "Move it back?", says: "Anyone could open some of these files where they were. Now only people and apps with access can.", does: "Move back", danger: true, run: () => moveBack(id, true) });
    }
  };
  const [moving, move] = useState<Moving | null>(null);
  const movingKept = useKept(moving);
  /** One at a time, and only somebody who sees the names. What's empty here has nothing to move yet. */
  const mayMove = (i?: Item | null) => !!i && mayChange && maySee && !!moves.all && !(i.dir && made.has(i.path) && !i.count);
  const folderOpen = !sealed(b) && anyone(b, folder);
  const items = useMemo((): readonly Item[] => {
    if (view !== "folder" || !list.heard) return list.items;
    const there = new Set(list.items.map((i) => i.path));
    const extra = new Map<string, Item>();
    for (const m of made) if (within(m) === folder && !there.has(m)) extra.set(m, { path: m, name: nameOf(m), dir: true, count: 0, bytes: 0, open: folderOpen });
    for (const u of uploads) {
      if (u.state === "error" || u.state === "cancelled" || !u.key.startsWith(folder)) continue;
      const rest = u.key.slice(folder.length);
      const path = rest.includes("/") ? folder + rest.slice(0, rest.indexOf("/") + 1) : u.key;
      if (!there.has(path)) extra.set(path, path.endsWith("/") ? { path, name: nameOf(path), dir: true, open: folderOpen } : { path, name: rest, dir: false, bytes: u.total, type: u.file.type, open: folderOpen });
    }
    return extra.size ? [...list.items, ...extra.values()].sort(compare(sort)) : list.items;
  }, [view, list, made, uploads, folder, folderOpen, sort]);
  const most = useMemo(() => items.reduce((n, i) => (view === "folder" && !i.dir ? n : Math.max(n, i.bytes ?? 0)), 0), [items, view]);
  const total = list.size ?? parent.size;
  const more = useCallback(() => ask && now.more && !now.asking && !now.error && named(ask.sort) && shelf.more(ask), [shelf, ask, now]);

  // ── what's chosen ──
  const [chosen, choose] = useState<Choice>(nobody);
  const [side, setSide] = useState(false);
  const [found, setFound] = useState<Item | null>(null);
  /** The deleted file whose older versions are looked at, and how often one of them was deleted here. */
  const [past, setPast] = useState<string | null>(null);
  const [ended, end] = useState(0);
  const [pictures, setPictures] = useState(false);
  const [tiles, setTiles] = useState(false);
  const [over, setOver] = useState<string | null>(null);
  const [menu, setMenu] = useState<{ of: readonly Item[]; x: number; y: number; shown: boolean } | null>(null);
  const [naming, setNaming] = useState<string | null>(null);
  const [question, put] = useState<Question | null>(null);
  const kept = useKept(question);
  const [toast, setToast] = useState<{ say: string; undo?: () => Promise<void>; /** What its button says, where that isn't "Undo". */ does?: string; bad?: boolean } | null>(null);
  const scroller = useRef<HTMLDivElement>(null);
  const perRow = useRef(1);
  const field = useRef<HTMLInputElement>(null);
  const picker = useRef<HTMLInputElement>(null);
  const folderPicker = useRef<HTMLInputElement>(null);
  const targets = useMemo(() => (chosen.all.size ? items.filter((i) => chosen.all.has(i.path)) : []), [items, chosen.all]);
  const one = (chosen.at !== null && chosen.all.has(chosen.at) && (targets.find((i) => i.path === chosen.at) ?? (found?.path === chosen.at ? found : undefined))) || undefined;
  const just = (i: { path: string }): Choice => ({ all: new Set([i.path]), at: i.path, from: i.path });
  const clear = () => (choose(nobody), setSide(false));

  useEffect(() => {
    if (!trashed) setPast(null);
  }, [trashed]);
  useEffect(() => {
    if (!toast || toast.bad) return;
    const id = setTimeout(() => setToast(null), 8000);
    return () => clearTimeout(id);
  }, [toast]);
  const failed = useCallback((e: unknown) => setToast({ say: why(e), bad: true }), []);
  // Somebody else may have put something here.
  useEffect(() => {
    if (!here) return;
    const id = setInterval(() => document.visibilityState === "visible" && shelf.glance(), 20_000);
    return () => clearInterval(id);
  }, [here, shelf]);

  // Another folder starts with nothing chosen, but for the one that was come out of.
  const came = useRef(folder);
  useEffect(() => {
    const from = came.current;
    if (from === folder) return;
    came.current = folder;
    if (found && within(found.path) === folder) return;
    const up = from.startsWith(folder) ? trail(from.slice(folder.length)).at(0) : undefined;
    choose(up ? { all: new Set(), at: folder + up, from: folder + up } : nobody);
    setSide(false);
  }, [folder, found]);

  // ── going ──
  const go = (path: string) => {
    setText("");
    setFound(null);
    if (trashed) {
      to({ show: null });
      visit(path, true);
    } else visit(path);
  };
  const enter = (i: Item) => {
    if (!i.dir) return choose(just(i)), setSide(true);
    setMode("folder");
    go(i.path);
  };
  const show = (path: string) => {
    const el = scroller.current;
    const n = items.findIndex((i) => i.path === path);
    if (!el || n < 0) return;
    const [tall, head, bar] = tiles && pictures ? [176, 12, 0] : [rowTall(), 0, 32];
    const y = head + Math.floor(n / perRow.current) * tall;
    const height = el.clientHeight - bar;
    if (y < el.scrollTop) el.scrollTop = y;
    else if (y + tall > el.scrollTop + height) el.scrollTop = y + tall - height;
  };
  /** A path that was typed or pasted: a folder, or a file in one. */
  const lead = async (said: string) => {
    const path = clean(said, b.name, [b.public_url, b.url, b.virtual_host_url].filter((u) => !!u) as string[]);
    if (!path) return go(""), true;
    try {
      const p = await objects(b.name, { prefix: path, delimiter: "/", limit: 50 });
      const dir = path.endsWith("/") ? path : p.prefixes.includes(path + "/") ? path + "/" : null;
      const file = p.objects.find((o) => o.key === path);
      if (file && !path.endsWith("/")) {
        const it: Item = { path, name: nameOf(path), dir: false, bytes: file.size, at: file.last_modified, type: file.content_type, open: !!file.public };
        setMode("folder");
        go(within(path));
        setFound(it);
        choose(just(it));
        setSide(true);
        return true;
      }
      if (!dir || (path.endsWith("/") && !p.objects.length && !p.prefixes.length && !p.hidden.objects && !p.hidden.prefixes)) return false;
      setMode("folder");
      go(dir);
      return true;
    } catch (e) {
      // A private folder says so itself, and can still be uploaded to.
      if ((e as { status?: number }).status !== 403 || !path.endsWith("/")) return false;
      setMode("folder");
      go(path);
      return true;
    }
  };
  // The one that was named in a path comes into sight once its folder is listed.
  const seen = found && items.some((i) => i.path === found.path);
  useEffect(() => {
    if (seen) show(found.path);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- once, when it's there
  }, [seen]);

  // ── doing ──
  const what = (of: readonly Item[]) => (of.length === 1 ? of[0].name : some(of.length, "item"));
  const undo = (run: () => Promise<string | void>) => async () => {
    try {
      setToast({ say: (await run()) ?? "Undone" });
    } catch (e) {
      failed(e);
    }
    landed();
  };
  const drop = async (of: readonly Item[]) => {
    const gone = new Set(of.map((i) => i.path));
    const n = items.findIndex((i) => gone.has(i.path));
    const next = n < 0 ? undefined : (items.slice(n).find((i) => !gone.has(i.path)) ?? items[n - 1]);
    if (next && of.length === 1 && side) choose(just(next));
    else {
      clear();
      // The keys keep their place, with nothing chosen: a second Delete takes nothing.
      if (next) choose({ all: new Set(), at: next.path, from: next.path });
    }
    shelf.drop(gone);
    try {
      const was = await remove(b, of);
      const files = of.reduce((n, i) => n + (i.dir ? (i.count ?? 0) : 1), 0);
      const far = (n: number) => `${n.toLocaleString("en-US")} of ${files.toLocaleString("en-US")} files are back`;
      const back = async (run: () => Promise<Back>): Promise<void> => {
        try {
          const { taken } = await run();
          setToast({ say: taken ? `${what(of)} ${of.length === 1 ? "is" : "are"} back. ${some(taken, "newer file")} ${taken === 1 ? "has the same name and stays" : "have the same names and stay"}.` : "Undone" });
        } catch (e) {
          if (!(e instanceof Halfway)) return failed(e);
          setToast({ say: `${e.so.restored ? `${far(e.so.restored)}, then it stopped` : "Nothing is back yet"}. ${e.message}`, bad: true, does: e.so.restored ? "Go on" : "Try again", undo: () => back(e.on) });
        }
        landed();
      };
      setToast({ say: `${what(of)} deleted`, undo: keeps(b) && !isOlder() ? () => back(() => bringBack(b, was, files > 1000 ? (n) => setToast({ say: far(n) }) : undefined)) : undefined });
    } finally {
      landed();
    }
  };
  const takeAway = (of: readonly Item[]) => {
    if (!of.length) return;
    if (!mayDelete) return setToast({ say: `${ADMINS_DELETE}.` });
    // Always, Undo or not.
    put({ title: `Delete ${what(of)}?`, says: goes(b, of), does: "Delete", danger: true, run: () => drop(of) });
  };
  /** Whether these are folders whose files can be made public or private from here, and what they'd become. */
  const turns = (of: readonly Item[]) => (can.manage && maySee && b.folders && of.length > 0 && of.every((i) => i.dir && !privateOver(b, i.path)) ? { to: !of.every((i) => i.open) } : null);
  const share = (of: readonly Item[], anyoneMay: boolean) => {
    const run = async () => {
      const back = await setOpen(b, of.map((i) => i.path), anyoneMay);
      setToast({ say: `${what(of)} ${of.length === 1 ? "is" : "are"} ${anyoneMay ? "public" : "private"} now`, undo: undo(back) });
      landed();
    };
    const still = !anyoneMay && of.map((i) => openInBranches(branches, i.path)).find(Boolean);
    if (still) return put({ title: `Make ${what(of)} private?`, says: `${still}. ${signedStay(b)}`, does: "Make private", run });
    if (!anyoneMay) return void run().catch(failed);
    const files = of.reduce((n, i) => n + (i.count ?? 0), 0);
    put({ title: `Make ${what(of)} public?`, says: `Anyone who has or guesses an address can then open ${files === 1 ? "its file" : `any of its ${files.toLocaleString("en-US")} files`}, and every file put there later.`, does: "Make public", run });
  };
  const fetchAll = (of: readonly Item[]) => {
    if (of.every((i) => !i.dir) && of.length <= downloads) return void download(b.name, of.map((i) => i.path), failed);
    const dirs = of.filter((i) => i.dir);
    const from = dirs.length ? dirs.map((i) => i.path) : [folder];
    put({
      title: `Download ${what(of)}`,
      says: `A browser takes files one by one. For ${dirs.length ? "a whole folder" : `more than ${downloads}`} run this where the files should go:`,
      does: "",
      command: from.slice(0, 5).map((p) => `roll storage cp -r ${quoted(`${b.name}/${p}`)} ${quoted("./" + (nameOf(p) || b.name))}`).join("\n"),
    });
  };
  const send = async (files: Dropped[], into: string) => {
    if (!files.length || !mayChange) return;
    setMode("folder");
    if (into !== folder || searching) go(into);
    const start = async (of: readonly Dropped[]) => enqueue(b.name, of.map((f) => ({ file: f.file, key: into + f.path })));
    try {
      const there = await already(b, into, files.map((f) => f.path));
      const fresh = files.filter((f) => !there.has(into + f.path));
      if (!there.size) return void start(files);
      const many = there.size > 1;
      put({
        title: many ? `Replace ${there.size.toLocaleString("en-US")} files?` : `Replace ${nameOf([...there][0])}?`,
        says: `${many ? "Files with these names are" : "A file with this name is"} here already. ${many ? "The ones that are there now" : "The one that's there now"} ${b.versioning === "Enabled" ? `${many ? "stay as older versions" : "stays as an older version"}` : b.recover_days ? `${many ? "go" : "goes"} to the trash for ${some(b.recover_days, "day")}` : `${many ? "are" : "is"} gone for good then`}.${fresh.length ? ` ${some(fresh.length, "other")} ${fresh.length === 1 ? "is" : "are"} new.` : ""}`,
        does: "Replace",
        run: () => start(files),
        or: fresh.length ? { does: fresh.length === 1 ? "Only the new one" : `Only the ${fresh.length.toLocaleString("en-US")} new ones`, run: () => start(fresh) } : undefined,
      });
    } catch (e) {
      failed(e);
    }
  };
  const create = (name: string | null) => {
    setNaming(null);
    const clear = name?.trim().replace(/^\/+|\/+$/g, "");
    if (!clear) return;
    const path = `${folder}${clear}/`;
    setMade((old) => new Set([...old, ...trail(path)].filter((p) => p !== folder && !folder.startsWith(p))));
    setMode("folder");
    go(path);
  };

  // ── files from the desktop ──
  const holds = (e: DragEvent) => mayChange && !trashed && !list.error && e.dataTransfer.types.includes("Files");
  const under = (e: DragEvent) => (e.target as HTMLElement).closest<HTMLElement>("[data-folder]")?.dataset.folder ?? folder;

  // ── keys ──
  /** The list has the keys from here on, also for whoever hears the page. */
  const held = () => scroller.current?.contains(document.activeElement) || scroller.current?.focus({ preventScroll: true });
  const step = (by: number, add: boolean) => {
    const at = chosen.at === null ? -1 : items.findIndex((i) => i.path === chosen.at);
    const n = at < 0 ? (by > 0 ? 0 : items.length - 1) : Math.max(0, Math.min(items.length - 1, at + by));
    const it = items[n] as Item | undefined;
    if (!it) return;
    if (add) {
      const from = chosen.from ?? it.path;
      const a = items.findIndex((i) => i.path === from);
      choose({ all: new Set(items.slice(Math.min(a, n), Math.max(a, n) + 1).map((i) => i.path)), at: it.path, from });
    } else choose(just(it));
    show(it.path);
    held();
  };
  const key = (e: KeyboardEvent) => {
    if (!here || e.defaultPrevented || e.altKey || document.querySelector(open)) return;
    const el = e.target as HTMLElement;
    const inField = el === field.current;
    const typing = !!el.closest("input, textarea, select, [contenteditable]");
    const mod = e.metaKey || e.ctrlKey;
    const yes = () => e.preventDefault();
    if (e.key === "Escape") {
      if (typing && !inField) return;
      if (text) return yes(), setText(""), field.current?.blur();
      if (inField) return yes(), field.current?.blur();
      if (chosen.all.size > 1) return yes(), clear();
      if (side) return yes(), setSide(false);
      if (chosen.all.size) return yes(), clear();
      if (trashed && past) return yes(), setPast(null);
      if (trashed) return yes(), to({ show: null });
      return;
    }
    if (inField && (e.key === "ArrowDown" || e.key === "Enter")) {
      yes();
      if (!items.length || !searching) return;
      held();
      choose(just(items[0]));
      return show(items[0].path);
    }
    if (typing) return;
    if ((e.key === "/" && !mod) || (mod && e.key === "f")) return yes(), field.current?.focus();
    if (trashed || list.error) return;
    const per = perRow.current;
    const up = () => (folder ? go(within(folder)) : undefined);
    if (mod && e.key === "ArrowUp") return yes(), up();
    if (mod && e.key === "a") return yes(), choose(allOf(items, chosen.at));
    if (e.key === "F2" && mayDelete && mayMove(targets[0]) && targets.length === 1) return yes(), move({ item: targets[0], how: "name" });
    if (e.key === "Delete" || (mod && e.key === "Backspace")) return yes(), takeAway(targets);
    if (mod) return;
    const steps: Record<string, number> = { ArrowDown: per, ArrowUp: -per, PageDown: 20 * per, PageUp: -20 * per, Home: -items.length, End: items.length, ...(per > 1 || side ? { ArrowRight: 1, ArrowLeft: -1 } : {}) };
    // The folders on the left have the arrows' usual meaning for a tree.
    if (steps[e.key] && !el.closest("[role=tree]")) return yes(), step(steps[e.key], e.shiftKey);
    if (e.key === "Backspace") return yes(), up();
    if (el.closest("button, a, [role=switch], summary") && (!el.closest(".bx-list") || el.closest(".bx-columns"))) return;
    const at = items.find((i) => i.path === chosen.at);
    if (at && (e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey))) {
      const r = scroller.current?.querySelector("[data-at]")?.getBoundingClientRect();
      return r && (yes(), menuAt(at, r.left + 60, r.bottom));
    }
    if (e.key === "Enter" && at) return yes(), enter(at);
    if (e.key === " " && at) return yes(), choose(chosen.all.size ? chosen : just(at)), setSide(!side || !chosen.all.size);
  };
  const latest = useRef(key);
  latest.current = key;
  useEffect(() => {
    // Before the page's own Escape, which goes back.
    const run = (e: KeyboardEvent) => latest.current(e);
    document.addEventListener("keydown", run);
    return () => document.removeEventListener("keydown", run);
  }, []);

  const menuAt = (i: Item, x: number, y: number) => {
    const among = chosen.all.has(i.path) && targets.length > 0;
    if (!among && items.includes(i)) choose(just(i));
    setMenu({ of: among ? targets : [i], x, y, shown: true });
  };
  const of = menu?.of ?? [];
  const lone = of.length === 1 ? of[0] : null;
  const turn = turns(of);
  const turnAll = turns(targets);
  const look = (i: Item) => (setFound(i), choose(just(i)), setSide(true));
  const sided = side && !!one && !trashed;
  const setSort = (s: Sort) => setSorts((old) => ({ ...old, [view]: s }));
  const seenAll = list.heard && !list.more && !list.asking;
  const hiddenHere = list.hidden.objects + list.hidden.prefixes;
  // What somebody puts in a folder they can't see into is out of their sight at once.
  const refused = [401, 403].includes((parent.error as { status?: number } | undefined)?.status ?? 0);
  const seesHere = !refused && (maySee || folderOpen);
  const outOfSight = mayChange && !seesHere;
  const filtered = !!onlyOf(only);

  const went = wentTo(folder, moves.all);
  const other = searching && list.heard && !items.length ? nearly(typed, [...top.items, ...parent.items].filter((i) => i.dir).map((i) => i.name)) : undefined;
  let instead: ReactNode = null;
  if (list.error && !list.heard) {
    const { status } = list.error as { status?: number };
    instead =
      status === 403 || status === 401 ? (
        <Say title={folder && !searching ? `You can't see what's in ${nameOf(folder)}` : "You can't see these files"} action={folder ? <Button onClick={() => go("")}>Go to the top</Button> : undefined}>
          {folder && !searching ? "It's private, or there's no such folder." : "They're private."} <AskAdmins />
          {outOfSight && !searching && " You can upload to it, but you won't see the files afterwards, and one with the same name is replaced."}
        </Say>
      ) : (
        <Failed what={searching ? "the names" : "this folder"} error={list.error} again={async () => void (ask && shelf.more(ask))} />
      );
  } else if (!list.heard) instead = <Wait />;
  else if (!items.length && seenAll) {
    if (filtered && (searching || mode === "all"))
      instead = (
        <Say title="Nothing like that" action={<Button onClick={() => setOnly({})}>Show every file</Button>}>
          {searching ? `No file with “${typed}” in its name is like that.` : `No file in ${nameOf(folder) || b.name} is like that.`}
        </Say>
      );
    else if (searching)
      instead = (
        <Say title="Nothing found" action={narrow && folder ? <Button onClick={() => setNarrow(false)}>Search all of {b.name}</Button> : other && <Button onClick={() => (setText(other), field.current?.focus())}>Look for “{other}”</Button>}>
          {narrow && folder ? `Only ${nameOf(folder)} was searched.` : `No name has “${typed}” in it.`}
        </Say>
      );
    else if (hiddenHere && total)
      instead = (
        <Say title={`${nameOf(folder) || b.name} is private`}>
          {some(total.objects, "file")}, {formatBytes(total.bytes)}. You can see how much it holds, but not what. <AskAdmins />
          {outOfSight && " You can upload to it, but you won't see the files afterwards, and one with the same name is replaced."}
        </Say>
      );
    else if (folder && !made.has(folder) && !total?.objects && went)
      instead = (
        <Say title={`${nameOf(folder)} was moved`} action={<Button onClick={() => go(went.path)}>Go there</Button>}>
          {went.move.by.person ?? went.move.by.name} moved it to {said(went.path)}, {agoMs(went.move.ended_at ?? went.move.made_at)}.
        </Say>
      );
    else if (folder && !made.has(folder) && !total?.objects)
      instead = (
        <Say title={`There's no ${nameOf(folder)} here`} action={<Button onClick={() => go(within(folder))}>Go one up</Button>}>
          A folder is there for as long as something is in it.
        </Say>
      );
    else
      instead = (
        <Say title={folder ? "Nothing in this folder yet" : "No files yet"} action={mayChange ? <Button onClick={() => picker.current?.click()}>Choose files</Button> : undefined}>
          {mayChange ? (folder ? "Drop files here. A folder is kept once something is in it." : "Drop files or whole folders here.") : undefined}
        </Say>
      );
  }

  return (
    <div
      className="bx"
      onDragOver={(e) => {
        if (!holds(e)) return;
        e.preventDefault();
        setOver(under(e));
      }}
      onDragLeave={(e) => !e.currentTarget.contains(e.relatedTarget as Node) && setOver(null)}
      onDrop={(e) => {
        if (!holds(e)) return;
        e.preventDefault();
        const into = under(e);
        setOver(null);
        void walk(e.dataTransfer.items).then((files) => send(files, into), failed);
      }}
    >
      <Tree
        bucket={b.name}
        size={b.bytes}
        open={!sealed(b) && anyone(b, "")}
        shelf={shelf}
        here={list.error ? null : folder}
        trashed={trashed}
        trashBytes={b.trash_bytes}
        trash={() => {
          setText("");
          clear();
          to({ show: "trash" });
        }}
        made={made}
        over={over}
        go={go}
        menu={menuAt}
      />
      <div className="bx-middle">
        <div className="bx-bar">
          <BranchMenu />
          <Path shelf={shelf} bucket={b.name} folder={folder} trashed={trashed} all={maySee} go={go} visit={lead} />
          <label className="bx-search">
            <Search />
            <input
              ref={field}
              value={text}
              onChange={(e) => {
                if (!searching) clear();
                setText(e.target.value);
              }}
              placeholder={trashed ? "Find in the trash" : "Find a file or folder"}
              aria-label={trashed ? "Find in the trash" : "Find a file or folder"}
              spellCheck={false}
              autoComplete="off"
            />
            {text ? (
              <button aria-label="Clear" onMouseDown={(e) => e.preventDefault()} onClick={() => setText("")}>
                <X />
              </button>
            ) : (
              <kbd>/</kbd>
            )}
          </label>
          {mayChange && !trashed && (
            <>
              {seesHere && (
                <button className="rp-place rp-more" aria-label="New folder" title="New folder" onClick={() => setNaming("")}>
                  <FolderPlus />
                </button>
              )}
              <Menu>
                <MenuTrigger className="rp-button" data-main>
                  <Upload />
                  <span>Upload</span>
                </MenuTrigger>
                <MenuPopup align="end">
                  <MenuItem onClick={() => picker.current?.click()}>Files</MenuItem>
                  <MenuItem onClick={() => folderPicker.current?.click()}>A folder</MenuItem>
                </MenuPopup>
              </Menu>
            </>
          )}
          {[picker, folderPicker].map((ref, i) => (
            <input
              key={i}
              ref={ref}
              type="file"
              multiple
              hidden
              {...(i ? { webkitdirectory: "" } : {})}
              onChange={(e) => {
                send(plain(e.target.files!), folder);
                e.target.value = "";
              }}
            />
          ))}
        </div>

        {trashed ? (
          <Trash
            bucket={b}
            find={text.trim()}
            look={setPast}
            looked={past}
            ended={ended}
            moves={moves.all}
            moveBack={mayDelete && maySee && !moves.going ? moveBack : undefined}
            back={(say) => {
              setToast({ say });
              landed();
            }}
          />
        ) : (
          <>
            <div className="bx-sub">
              {targets.length > 1 || (targets.length === 1 && !sided) ? (
                <>
                  <button className="rp-place rp-more" aria-label="Select none" title="Select none" onClick={clear}>
                    <X />
                  </button>
                  <b>{targets.length.toLocaleString("en-US")} selected</b>
                  <span>
                    {targets.every((i) => i.bytes !== undefined) && formatBytes(targets.reduce((n, i) => n + (i.bytes ?? 0), 0))}
                    {targets.length === items.length && (list.more || list.cut) && ". There are more files than the list has read so far."}
                  </span>
                  {targets.length < items.length && (
                    <button className="rp-place" onClick={() => choose(allOf(items, chosen.at))}>
                      Select all {items.length.toLocaleString("en-US")}
                    </button>
                  )}
                  <div className="bx-do">
                    <button className="rp-place" onClick={() => fetchAll(targets)}>
                      <Download />
                      Download
                    </button>
                    {turnAll && (
                      <button className="rp-place" onClick={() => share(targets, turnAll.to)}>
                        {turnAll.to ? <Globe /> : <Lock />}
                        {turnAll.to ? "Make public" : "Make private"}
                      </button>
                    )}
                    {targets.length === 1 && mayMove(targets[0]) && (
                      <button className="rp-place" onClick={() => move({ item: targets[0], how: mayDelete ? "place" : "copy" })}>
                        <FolderInput />
                        {mayDelete ? "Move" : "Copy"}
                      </button>
                    )}
                    {mayDelete ? (
                      <button className="rp-place" data-danger onClick={() => takeAway(targets)}>
                        <Trash2 />
                        Delete
                      </button>
                    ) : (
                      <small>{ADMINS_DELETE}</small>
                    )}
                  </div>
                </>
              ) : searching ? (
                <>
                  {folder && (
                    <div className="bx-swap" role="group" aria-label="Where to search">
                      <button aria-pressed={!narrow} onMouseDown={(e) => e.preventDefault()} onClick={() => setNarrow(false)}>
                        Everywhere
                      </button>
                      <button aria-pressed={narrow} onMouseDown={(e) => e.preventDefault()} onClick={() => setNarrow(true)}>
                        In {nameOf(folder)}
                      </button>
                    </div>
                  )}
                  <Chips only={only} set={setOnly} />
                  <span role="status">
                    {list.heard && (list.cut ? `The first ${items.length.toLocaleString("en-US")} in this order` : `${items.length.toLocaleString("en-US")}${list.more ? " so far" : ""} found`)}
                    {now.asking && `${list.heard ? ". " : ""}Looking${now.looked ? `, ${now.looked.toLocaleString("en-US")} names so far` : ""}`}
                  </span>
                </>
              ) : (
                <>
                  <div className="bx-swap" role="group" aria-label="What's listed">
                    <button aria-pressed={mode === "folder"} onClick={() => setMode("folder")}>
                      By folder
                    </button>
                    <button
                      aria-pressed={mode === "all"}
                      onClick={() => {
                        setMode("all");
                        clear();
                      }}
                    >
                      All files
                    </button>
                  </div>
                  <span>
                    {!folderOpen && total && !list.error && (
                      <>
                        <Lock />
                        <span>Private.</span>
                      </>
                    )}
                    {filtered && mode === "all"
                      ? list.heard && `${items.length.toLocaleString("en-US")}${list.more || list.cut ? " or more" : ""} found`
                      : total && (
                          <span>
                            {some(total.objects, "file")}
                            <span>, {formatBytes(total.bytes)}</span>
                          </span>
                        )}
                    {parent.counting && (total ? " counted so far" : "Still counting")}
                  </span>
                  <i />
                  {mode === "all" && <Chips only={only} set={setOnly} />}
                  {mode === "all" &&
                    (
                      [
                        ["size", "Largest"],
                        ["modified", "Newest"],
                      ] as const
                    ).map(([by, label]) => (
                      <button key={by} className="rp-place" aria-pressed={sort.by === by && sort.desc} onClick={() => setSort({ by, desc: true })}>
                        {label}
                      </button>
                    ))}
                  {/* On a phone there's no tree to have it. */}
                  <button className="rp-place rp-more bx-totrash" aria-label="Trash" title="Trash" onClick={() => (clear(), to({ show: "trash" }))}>
                    <Trash2 />
                  </button>
                  {pictures && (
                    <button className="rp-place rp-more" aria-label={tiles ? "Show as a list" : "Show as tiles"} title={tiles ? "List" : "Tiles"} onClick={() => setTiles(!tiles)}>
                      {tiles ? <Rows3 /> : <LayoutGrid />}
                    </button>
                  )}
                  {(pictures || items.some((i) => !i.dir)) && (
                    <button className="rp-place bx-pics" aria-pressed={pictures} title="Only for you, and only what's public" onClick={() => setPictures(!pictures)}>
                      <Image />
                      <span>{pictures ? "Hide pictures" : "Show pictures"}</span>
                    </button>
                  )}
                </>
              )}
            </div>
            {((searching || mode === "all") && list.blind) || (hiddenHere > 0 && !instead) ? (
              <p className="bx-hint">
                <Lock />
                {searching ? "Private files weren't searched." : mode === "all" ? "Private files aren't listed." : `${unseen(list)}.`} <AskAdmins />
                {outOfSight && !searching && mode === "folder" && " What you upload here is private too, so you won't see it afterwards, and a file with the same name is replaced."}
              </p>
            ) : null}
            {instead ? (
              <div className="bx-list">{instead}</div>
            ) : (
              <List
                bucket={b.name}
                items={items}
                id={view === "search" ? "search" : `${view}:${folder}`}
                far={view !== "folder"}
                find={searching ? typed : ""}
                sort={sort}
                setSort={setSort}
                chosen={chosen}
                choose={choose}
                open={enter}
                click={(i) => !i.dir && setSide(true)}
                goto={(path) => {
                  setMode("folder");
                  go(path);
                }}
                menu={menuAt}
                over={over}
                shut={view === "folder" && !folderOpen}
                pictures={pictures}
                tiles={tiles && pictures}
                most={most}
                going={going}
                end={more}
                scroller={scroller}
                perRow={perRow}
              >
                {(list.more || list.cut) && (
                  <p className="bx-after">
                    {now.error ? "Couldn't read further." : list.cut && !list.more ? `The first ${items.length.toLocaleString("en-US")} in this order are here.` : now.asking || (ask && named(ask.sort)) ? "Reading on" : `The best of ${list.looked.toLocaleString("en-US")} names so far.`}
                    {ask && !now.asking && now.more && (now.error || !named(ask.sort)) && (
                      <button className="rp-place" onClick={() => shelf.more(ask)}>
                        {now.error ? "Try again" : "Keep looking"}
                      </button>
                    )}
                  </p>
                )}
              </List>
            )}
          </>
        )}
        <MovingNow moves={moves} failed={failed} />
        <Uploads bucket={b.name} />
        {(toast || over !== null) && (
          <div className="bx-toast" role="status" data-bad={toast?.bad || undefined}>
            <span>{over !== null ? `Drop into ${nameOf(over) || b.name}` : toast!.say}</span>
            {over === null && toast!.undo && (
              <button
                className="rp-place"
                onClick={() => {
                  setToast(null);
                  void toast!.undo!();
                }}
              >
                {toast!.does ?? "Undo"}
              </button>
            )}
            {over === null && toast!.bad && (
              <button className="rp-place rp-more" aria-label="Close" onClick={() => setToast(null)}>
                <X />
              </button>
            )}
          </div>
        )}
      </div>
      {trashed && past && <GoneDetails key={past} bucket={b} path={past} mayDelete={mayDelete} close={() => setPast(null)} changed={() => (end((n) => n + 1), landed())} />}
      {sided &&
        (one.dir ? (
          <FolderDetails key={one.path} bucket={b} shelf={shelf} item={one} close={() => setSide(false)} go={(i) => (i.dir ? enter(i) : (setMode("folder"), go(within(i.path)), look(i)))} move={mayMove(one) ? (how) => move({ item: one, how }) : undefined} remove={mayDelete ? () => takeAway([one]) : undefined} />
        ) : (
          <Details key={one.path} bucket={b} item={one} pictures={pictures} close={() => setSide(false)} move={mayMove(one) ? (how) => move({ item: one, how }) : undefined} remove={mayDelete ? () => takeAway([one]) : undefined} changed={landed} />
        ))}

      <Menu open={!!menu?.shown} onOpenChange={(v) => !v && setMenu((old) => old && { ...old, shown: false })}>
        {menu && (
          <MenuPopup className="min-w-52" anchor={{ getBoundingClientRect: () => new DOMRect(menu.x, menu.y, 0, 0) }}>
            {lone?.dir && (
              <MenuItem onClick={() => enter(lone)}>
                <FolderOpen />
                Open
              </MenuItem>
            )}
            {lone && (
              <MenuItem onClick={() => look(lone)}>
                <PanelRight />
                Details
                <MenuShortcut>Space</MenuShortcut>
              </MenuItem>
            )}
            {lone?.dir && (
              <MenuItem onClick={() => void copyPlain(window.location.origin + link({ place: "files", show: null, folder: lone.path })).then(() => setToast({ say: `Link to ${lone.name} copied. It has the folder's name in it.` }), failed)}>
                <Link2 />
                Copy link to this folder
              </MenuItem>
            )}
            {lone && !lone.dir && lone.open && (
              <MenuItem onClick={() => void copyPlain(addressOf(b, lone.path)).then(() => setToast({ say: "Address copied" }), failed)}>
                <Link2 />
                Copy address
              </MenuItem>
            )}
            <MenuItem onClick={() => fetchAll(of)}>
              <Download />
              Download
            </MenuItem>
            {mayMove(lone) && (
              <>
                {mayDelete && (
                  <MenuItem onClick={() => move({ item: lone!, how: "name" })}>
                    <PenLine />
                    Rename
                    <MenuShortcut>F2</MenuShortcut>
                  </MenuItem>
                )}
                <MenuItem onClick={() => move({ item: lone!, how: mayDelete ? "place" : "copy" })}>
                  <FolderInput />
                  {mayDelete ? "Move or copy" : "Copy"}
                </MenuItem>
              </>
            )}
            {turn && (
              <MenuItem onClick={() => share(of, turn.to)}>
                {turn.to ? <Globe /> : <Lock />}
                {turn.to ? "Make public" : "Make private"}
              </MenuItem>
            )}
            <MenuSeparator />
            {mayDelete ? (
              <MenuItem variant="destructive" onClick={() => takeAway(of)}>
                <Trash2 />
                Delete
                <MenuShortcut>⌘⌫</MenuShortcut>
              </MenuItem>
            ) : (
              <MenuItem disabled>
                <Trash2 />
                {ADMINS_DELETE}
              </MenuItem>
            )}
          </MenuPopup>
        )}
      </Menu>
      {naming !== null && (
        <form
          className="bx-naming"
          onSubmit={(e) => {
            e.preventDefault();
            create(new FormData(e.currentTarget).get("name") as string);
          }}
        >
          <input name="name" autoFocus placeholder="Name of the folder" aria-label="Name of the folder" spellCheck={false} autoComplete="off" onBlur={() => setNaming(null)} onKeyDown={(e) => e.key === "Escape" && (e.preventDefault(), e.stopPropagation(), setNaming(null))} />
          <small>In {nameOf(folder) || b.name}. It&apos;s kept once a file is in it.</small>
        </form>
      )}
      {movingKept.value && <MoveIt key={movingKept.key} of={movingKept.value} bucket={b} shelf={shelf} moves={moves} open={movingKept.open} close={() => move(null)} gone={movingKept.onExited} />}
      {kept.value && <Ask key={kept.key} of={kept.value} open={kept.open} close={() => put(null)} gone={kept.onExited} />}
    </div>
  );
}
/** For a shell. */
const quoted = (s: string) => (/^[\w./-]+$/.test(s) ? s : `'${s.replaceAll("'", `'\\''`)}'`);
