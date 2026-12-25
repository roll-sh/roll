import { memo, useCallback, useDeferredValue, useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type KeyboardEvent, type RefObject } from "react";
import { ChevronRight, ChevronsDownUp, ChevronsUpDown, Ellipsis, Folder, Lock, Plus, Search, X } from "lucide-react";
import { Menu, MenuCheckboxItem, MenuItem, MenuPopup, MenuSeparator, MenuTrigger } from "@/components/agents/ui/menu";
import { lastInputWasKeyboard } from "@/lib/input-modality";
import type { Environment } from "@/lib/secrets-api";
import { usePageAddress } from "../address";
import { Unread } from "../values";
import { itsOwn, useCame, type Came } from "./came";
import { folderOf, lacks, lastChange, runs, type Project, type Run, type Secret } from "./data";
import { InOthers } from "./everywhere";
import { Download, FolderMenu, NewFolder } from "./folder";
import { Picked, type Room } from "./several";
import { useWho } from "./who";
import { listed, when } from "./words";

type Pick = (id: string, env?: string) => void;
/** Picks one, or everything from the last one picked up to it. */
type Tick = (id: string, through: boolean) => void;

const DAY = 86_400_000;
/** One value as a bar over the environments that share it; a gap where there's none. */
function Bar({ s, run: { envs, cell }, all, may, came, pick, reads }: { s: Secret; reads?: string; run: Run; all: number; may: Project["may"]; came: Came; /** Not while several are being picked: then a click anywhere in the row picks it. */ pick?: Pick }) {
  const where = listed(envs.map((e) => e.name));
  const style = { gridColumn: "span " + envs.length };
  if (cell === undefined)
    return (
      <span className="sk-blank" style={style} title={`You can't see what's in ${where}`}>
        <Lock aria-label={`You can't see what's in ${where}`} />
      </span>
    );
  if (!cell) {
    const word = reads ? `${reads}'s` : s.required ? "Missing" : "Not set";
    const to = envs.filter((e) => may(e.slug));
    return (
      <button
        className="sk-gap"
        style={style}
        data-bad={s.required || undefined}
        disabled={!to.length}
        title={to.length && pick ? `${reads ? "Give it its own" : "Add it"} in ${listed(to.map((e) => e.name))}` : `${word} in ${where}`}
        onClick={(e) => {
          if (!pick) return;
          e.stopPropagation();
          pick(s.id, to[0].slug);
        }}
      >
        <span>{word}</span>
        {to.length > 0 && pick && <Plus />}
      </button>
    );
  }
  const ends = cell.expires_at && cell.expires_at < Date.now() + 14 * DAY ? cell.expires_at : 0;
  const late = ends > 0 && ends < Date.now();
  const from = cell.link && came.name(cell.link);
  const says = from
    ? `${where}: from ${from}`
    : cell.source === "import"
      ? `${where}: kept in another folder and used here too`
      : envs.length > 1
        ? "The same value in " + where
        : "Set in " + where;
  return (
    <span className="sk-bar" style={style} title={[says, cell.misfit].filter(Boolean).join(". ")} data-bad={!!cell.misfit || late || undefined}>
      {cell.link ? (
        <>
          <span className="sk-of">
            {came.mark(cell.link)}
            <b>{from}</b>
          </span>
          {cell.link.mode !== "live" && <small>{cell.link.mode === "dynamic" ? "new each time" : itsOwn(cell.link)}</small>}
        </>
      ) : (
        <span>{cell.misfit ? "Doesn't fit" : ends ? late ? "Ended" : `Ends ${when(ends)}` : cell.source === "import" ? "Imported" : envs.length === all && all > 1 ? "Same everywhere" : envs.length > 1 ? `Same in ${envs.length}` : "Set"}</span>
      )}
    </span>
  );
}

const Row = memo(function Row({ s, envs, reads, depth = 0, folder, open, may, came, pick, on, choosing, tick }: { s: Secret; envs: readonly Environment[]; reads?: string; depth?: number; /** Its folder is named too: the row isn't under it. */ folder?: boolean; open: boolean; may: Project["may"]; came: Came; pick: Pick; on: boolean; choosing: boolean; /** Nothing can be done with several, so none is picked. */ tick?: Tick }) {
  const last = lastChange(s, envs);
  const by = useWho();
  const mine = envs.filter((e) => s.cells[e.slug]?.personal);
  return (
    <div className="sk-row pressable" role="row" data-id={s.id} data-open={open || undefined} data-on={on || undefined} style={{ "--depth": depth } as CSSProperties} onClick={(e) => (choosing && tick ? tick(s.id, e.shiftKey) : pick(s.id))}>
      <span role="cell" className="sk-cell">
        {tick && (
          <input
            type="checkbox"
            className="sk-tick"
            aria-label={`Pick ${s.key}`}
            checked={on}
            onChange={() => {}}
            onClick={(e) => {
              e.stopPropagation();
              tick(s.id, e.shiftKey);
            }}
          />
        )}
        <button className="sk-name" aria-expanded={open}>
          {folder && s.path !== "/" && <i>{folderOf(s)}/</i>}
          <code title={s.key}>{s.key}</code>
          {mine.length > 0 && <small title={`You have your own value in ${listed(mine.map((e) => e.name))}`}>yours</small>}
        </button>
      </span>
      {runs(s, envs).map((run) => (
        <Bar key={run.envs[0].slug} s={s} reads={reads} run={run} all={envs.length} may={may} came={came} pick={choosing ? undefined : pick} />
      ))}
      <span role="cell" className="sk-last" title={last && `Changed in ${last.envs}${last.by ? ` by ${by(last.by)}` : ""}, ${new Date(last.at).toLocaleString()}`}>
        {last && when(last.at)}
      </span>
    </div>
  );
});

type Branch = { path: string; name: string; depth: number; secrets: Secret[]; count: number; missing: Record<string, number> };
/** The folders in folders, each with how many names are in it and under it. */
function branches(folders: readonly string[], secrets: readonly Secret[], envs: readonly Environment[]): Branch[] {
  const out = new Map<string, Branch>();
  for (const folder of [...folders].sort())
    folder.slice(1).split("/").forEach((name, depth, parts) => {
      const path = "/" + parts.slice(0, depth + 1).join("/");
      if (!out.has(path)) out.set(path, { path, name, depth, secrets: [], count: 0, missing: {} });
    });
  for (const s of secrets) {
    if (s.path === "/") continue;
    out.get(s.path)?.secrets.push(s);
    for (let at = s.path; at; at = at.slice(0, at.lastIndexOf("/"))) {
      const b = out.get(at);
      if (!b) continue;
      b.count++;
      if (s.required) for (const e of envs) if (s.cells[e.slug] === null) b.missing[e.slug] = (b.missing[e.slug] ?? 0) + 1;
    }
  }
  return [...out.values()].sort((a, b) => (a.path < b.path ? -1 : 1));
}
const above = (path: string) => path.split("/").slice(1, -1).map((_, i, parts) => "/" + parts.slice(0, i + 1).join("/"));

const filters = { own: "Its own", gaps: "Not everywhere", unread: "Not used in 90 days", differs: "Not the same everywhere" };
type Only = keyof typeof filters;
const none: readonly string[] = [];

/** Every name in the project, by folder, with a bar for each value over the environments that have it. */
export function List({ room, find, pick, escape }: { room: Room; find: RefObject<HTMLInputElement | null>; pick: Pick; /** What Escape does here before it closes anything. */ escape: RefObject<(() => void) | null> }) {
  const { of, project, can } = room;
  const { envs, secrets, folders, look, half, open: read } = of;
  const may = of.mine.length > 0;
  const reads = envs.some((e) => of.opens(e.slug));
  const { asked, go } = usePageAddress();
  const came = useCame(project.id, secrets);
  const [query, setQuery] = useState("");
  // A preview has a few of its own among everything it reads.
  const [filter, setOnly] = useState<Only | undefined>(of.reads && "own");
  // Which ones aren't everywhere is only said once all of them are known.
  const only = half ? undefined : filter;
  const first: Only = of.reads ? "own" : "gaps";
  const [ids, setIds] = useState(none);
  const [choosing, choose] = useState(false);
  const [bar, setBar] = useState<{ what: "folder" | "download"; at: string }>();
  const since = useRef("");
  const [unfolded, unfold] = useState<Readonly<Record<string, boolean>>>({});
  const body = useRef<HTMLDivElement>(null);
  const open = asked.item ?? "";
  const text = useDeferredValue(query).trim().toLowerCase();
  const searching = !!text || !!only;
  const found = useMemo((): Record<Only, Secret[]> => {
    const unused = new Set((of.health.value ?? []).filter((f) => f.issue === "unread" && !f.dismissed).map((f) => (f.path === "/" ? "" : f.path) + "/" + f.key));
    return {
      own: of.reads ? secrets.filter((s) => envs.some((e) => s.cells[e.slug])) : [],
      gaps: envs.length > 1 ? secrets.filter((s) => lacks(s, envs)) : [],
      unread: secrets.filter((s) => unused.has(s.id)),
      differs: secrets.filter((s) => runs(s, envs.filter((e) => of.opens(e.slug) && s.cells[e.slug])).length > 1),
    };
  }, [secrets, envs, of.reads, of.health.value, of.opens]);
  const shown = useMemo(() => {
    const words = text.split(/\s+/);
    // Whoever types a name looks for it among all of them.
    return (only && !(only === "own" && text) ? found[only] : secrets).filter((s) => words.every((w) => s.id.toLowerCase().includes(w)));
  }, [only, found, secrets, text]);
  const tree = useMemo(() => branches(folders, secrets, envs), [folders, secrets, envs]);
  const picked = useMemo(() => new Set(ids), [ids]);
  const chosen = useMemo(() => secrets.filter((s) => picked.has(s.id)), [secrets, picked]);
  const several = choosing || chosen.length > 0;
  const tick = useCallback<Tick>((id, through) => {
    const all = [...body.current!.querySelectorAll<HTMLElement>(".sk-row")].map((r) => r.dataset.id!);
    const [a, b] = [all.indexOf(since.current), all.indexOf(id)].sort((x, y) => x - y);
    since.current = id;
    setBar(undefined);
    setIds((old) => (through && a >= 0 ? [...new Set([...old, ...all.slice(a, b + 1)])] : old.includes(id) ? old.filter((x) => x !== id) : [...old, id]));
  }, []);
  // Where the keys go on from once what they were in is gone: a new folder, the row that was picked last, or the menu.
  const land = useRef("");
  const shut = useCallback((at = "[data-more]") => {
    land.current = at;
    setBar(undefined);
  }, []);
  const clear = useCallback(() => {
    land.current = `.sk-row[data-id="${CSS.escape(since.current)}"] .sk-name`;
    setIds(none);
    choose(false);
  }, []);
  useLayoutEffect(() => {
    if (!land.current || several || bar) return;
    const list = body.current!.parentElement!;
    const more = list.querySelector<HTMLElement>("[data-more]");
    const to = list.querySelector<HTMLElement>(land.current);
    const on = document.activeElement;
    // Somebody who went on elsewhere is left alone. A new folder is there once it has been read.
    if (on && on !== document.body && on !== more) land.current = "";
    else {
      if (lastInputWasKeyboard()) (to ?? more)?.focus({ preventScroll: true });
      if (to) land.current = "";
    }
  });
  useEffect(() => {
    escape.current = several ? clear : bar ? () => shut() : null;
    return () => void (escape.current = null);
  }, [escape, several, bar, clear, shut]);
  const ask = (what: "folder" | "download", at: string) => {
    clear();
    setBar({ what, at });
  };
  // The folder of what's open is open too, unless somebody closed it.
  const inside = open.slice(0, open.lastIndexOf("/"));
  const isOpen = (path: string) => unfolded[path] ?? (inside === path || inside.startsWith(path + "/"));
  const visible = tree.filter((b) => above(b.path).every(isOpen));
  const all = tree.length > 0 && tree.every((b) => isOpen(b.path));
  const unread = useMemo(() => (half ? tree.map((b) => b.path).filter((p) => look(p) === undefined) : none), [half, tree, look]);
  /** Everything in it and under it was read, so it can be counted. */
  const whole = (path: string) => !unread.some((p) => p === path || p.startsWith(path + "/"));
  const wanted = visible.filter((b) => isOpen(b.path) && unread.includes(b.path)).map((b) => b.path).join();
  useEffect(() => {
    if (wanted) wanted.split(",").forEach((f) => read(f));
  }, [wanted, read]);
  const row = (s: Secret, depth = 0, folder = false) => <Row key={s.id} s={s} envs={envs} reads={of.reads?.name} depth={depth} folder={folder} open={open === s.id} may={of.may} came={came} pick={pick} on={picked.has(s.id)} choosing={choosing} tick={may || reads ? tick : undefined} />;

  // Up and down go through the list, and what's beside it follows.
  const keys = (e: KeyboardEvent) => {
    const at = e.target as HTMLElement;
    if (e.key === "x" && !e.metaKey && !e.ctrlKey && !e.altKey && at.matches(".sk-name, .sk-tick")) {
      const id = at.closest<HTMLElement>(".sk-row")?.dataset.id;
      if (id && (may || reads)) {
        e.preventDefault();
        e.stopPropagation();
        tick(id, false);
      }
      return;
    }
    if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
    const rows = [...body.current!.querySelectorAll<HTMLElement>(".sk-name")];
    const from = at.closest(".sk-row")?.querySelector(".sk-name") ?? at;
    const to = rows[rows.findIndex((r) => r === from) + (e.key === "ArrowDown" ? 1 : -1)];
    if (!to) return;
    e.preventDefault();
    to.focus({ preventScroll: true });
    const line = to.closest<HTMLElement>(".sk-row, .sk-folder")!;
    line.scrollIntoView({ block: "nearest" });
    if (line.dataset.id && open && open !== line.dataset.id) pick(line.dataset.id);
  };

  return (
    <section className="sk-list" aria-label="All secrets" onKeyDown={keys}>
      {several ? (
        <Picked {...room} list={chosen} clear={clear} />
      ) : bar?.what === "folder" ? (
        <NewFolder key={bar.at} {...room} at={bar.at} close={() => shut()} done={(path) => (shut(`.sk-folder[data-path="${CSS.escape(path)}"] .sk-name`), unfold({ ...unfolded, ...Object.fromEntries([...above(path), path].map((p) => [p, true])) }))} />
      ) : bar ? (
        <Download key={bar.at} of={of} project={project} at={bar.at} close={() => shut()} />
      ) : (
        <div className="sk-tools">
          <label className="sk-find">
            <Search />
            <input
              ref={find}
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder={half ? "Find a secret" : `Find in ${secrets.length}`}
              aria-label="Find a secret"
              spellCheck={false}
              autoComplete="off"
              onKeyDown={(e) => {
                if (e.key !== "Escape") return;
                // The first takes the words away, the next leaves the field.
                e.preventDefault();
                if (query) setQuery("");
                else e.currentTarget.blur();
              }}
            />
            {query ? (
              <button onClick={() => setQuery("")} aria-label="Clear">
                <X />
              </button>
            ) : (
              <kbd>/</kbd>
            )}
          </label>
          {!half && (found[first].length > 0 || only) && (
            <button className="sk-button" aria-pressed={!!only} onClick={() => setOnly(only ? undefined : first)}>
              {filters[only ?? first]} {only && only !== first ? <X aria-label="Show all" /> : <small>{found[first].length}</small>}
            </button>
          )}
          <span className="sk-end" />
          {tree.length > 0 && !searching && !half && (
            <button className="sk-button" onClick={() => unfold(Object.fromEntries(tree.map((b) => [b.path, !all])))}>
              {all ? <ChevronsDownUp /> : <ChevronsUpDown />}
              <span>{all ? "Close all" : "Open all"}</span>
            </button>
          )}
          <Menu>
            <MenuTrigger className="sk-button sk-icon" aria-label="More for the list" data-more="">
              <Ellipsis />
            </MenuTrigger>
            <MenuPopup align="end">
              {!half && (Object.keys(filters) as Only[]).filter((f) => (f === "own") === !!of.reads).map((f) => (
                <MenuCheckboxItem key={f} checked={only === f} disabled={!found[f].length && only !== f} onCheckedChange={(on) => setOnly(on ? f : undefined)}>
                  {filters[f]}
                </MenuCheckboxItem>
              ))}
              {!half && (may || reads) && <MenuSeparator />}
              {(may || reads) && <MenuItem onClick={() => choose(true)}>Pick several</MenuItem>}
              {may && <MenuItem onClick={() => ask("folder", "/")}>New folder</MenuItem>}
              {reads && <MenuItem onClick={() => ask("download", "/")}>Download</MenuItem>}
              {room.can.manage && !of.reads && <MenuItem onClick={() => go({ folder: "/", item: null, add: null, ask: null })}>Approval and sharing</MenuItem>}
              {envs.length > 1 && !half && <MenuItem onClick={() => go({ place: "compare" })}>Compare environments</MenuItem>}
            </MenuPopup>
          </Menu>
        </div>
      )}
      <div className="sk-table" role="table" aria-label="Secrets by environment" data-picks={may || reads || undefined} data-choosing={choosing || undefined} data-any={chosen.length > 0 || undefined} data-wide={envs.length > 4 || undefined} style={{ "--envs": envs.length } as CSSProperties} ref={body}>
        <div className="sk-columns" role="row">
          <span role="columnheader">Name</span>
          {envs.map((e) => (
            <span key={e.slug} role="columnheader" data-asked={asked.env === e.slug || undefined}>
              <span title={e.name}>{e.name}</span>
              {e.protected && <Lock aria-label="Protected" />}
            </span>
          ))}
          <span role="columnheader">Changed</span>
        </div>
        {searching ? (
          shown.map((s) => row(s, 0, true))
        ) : (
          <>
            {visible.map((b) => (
              <div key={b.path} className="sk-under" role="rowgroup">
                <div
                  className="sk-folder"
                  role="row"
                  data-path={b.path}
                  style={{ "--depth": b.depth } as CSSProperties}
                  onClick={(e) => {
                    // Its own menu, and what's picked in there, isn't a click on the folder.
                    const at = e.target as Element;
                    if (e.currentTarget.contains(at) && !at.closest(".sk-its")) unfold({ ...unfolded, [b.path]: !isOpen(b.path) });
                  }}
                >
                  <span role="cell" className="sk-cell">
                    <button className="sk-name" aria-expanded={isOpen(b.path)}>
                      <ChevronRight />
                      <Folder />
                      <b>{b.name}</b>
                      {look(b.path) === "closed" && !b.count ? <Lock className="sk-shut" aria-label="You can't look in here" /> : whole(b.path) && look(b.path) && <small>{b.count || "Empty"}</small>}
                    </button>
                    {look(b.path) !== "closed" && (
                      <FolderMenu
                        room={room}
                        path={b.path}
                        bar={ask}
                        open={(add) => go({ add: add ? "one" : null, folder: b.path.slice(1), item: null, ask: null })}
                        pick={
                          b.count > 0 && whole(b.path)
                            ? () => {
                                setBar(undefined);
                                unfold({ ...unfolded, ...Object.fromEntries(tree.filter((t) => t.path === b.path || t.path.startsWith(b.path + "/")).map((t) => [t.path, true])) });
                                setIds([...new Set([...ids, ...secrets.filter((s) => s.path === b.path || s.path.startsWith(b.path + "/")).map((s) => s.id)])]);
                              }
                            : undefined
                        }
                      />
                    )}
                  </span>
                  {envs.map((e) => (
                    <span key={e.slug} role="cell" className="sk-holes">
                      {b.missing[e.slug] && whole(b.path) ? `${b.missing[e.slug]} missing` : ""}
                    </span>
                  ))}
                </div>
                {isOpen(b.path) && b.secrets.map((s) => row(s, b.depth + 1))}
                {isOpen(b.path) &&
                  unread.includes(b.path) &&
                  (of.missed ? (
                    <Unread what={`what's in ${b.name}`} error={of.missed} again={of.grids.again} />
                  ) : (
                    <p className="sk-none" role="status">
                      Reading…
                    </p>
                  ))}
              </div>
            ))}
            {secrets.filter((s) => s.path === "/").map((s) => row(s))}
            {half && <p className="sk-none">Not every folder was read. Open one to see what's in it, or type a name.</p>}
          </>
        )}
        {text ? <InOthers query={query} of={of} project={project.id} none={!shown.length} /> : searching && !shown.length && <p className="sk-none">{only === "own" ? `Nothing of its own. It reads everything from ${of.reads?.name}` : "Nothing matches"}</p>}
      </div>
    </section>
  );
}
