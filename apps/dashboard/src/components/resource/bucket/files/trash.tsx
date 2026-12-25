import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ChevronRight, FolderInput, Undo2 } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { formatBytes } from "@/lib/roll-api";
import { storageApi, type Bucket, type FileMove, type Hidden } from "@/lib/storage-api";
import { useOpenCard } from "../../open";
import { Failed, Say, Wait } from "../../states";
import { asked, isOlder, why } from "../data";
import { nameOf, within } from "../folder";
import { bringBack, Halfway, type Window } from "./doing";
import { together, type Gone, type Together } from "./gone";
import { Name, Sign } from "./look";
import { said, stayed } from "./moves";
import { some, when } from "./words";

type Bin = { gone: Gone[]; hidden: Hidden; cursor: string | null; /** Where the look for deleted ones among the versions is. */ versions: string | null };
/** Looks among the versions at a time: a bucket can have any number. */
const looks = 5;
/** Folders asked about at a time, for the name they were deleted under. */
const named = 12;
/** Files of one folder shown when it's opened. */
const shown = 200;

/** One file, the way a server from before does it. Gives back what to say, or nothing when it was left. */
async function takeBack(b: Bucket, g: Gone): Promise<string | undefined> {
  const [name, folder] = [nameOf(g.path), nameOf(within(g.path)) || b.name];
  if (g.until === undefined) {
    // Only the note that it was deleted goes: what's under it is the file again.
    await asked(storageApi.deleteObject(b.name, g.path, g.key.slice(g.path.length + 1)));
    return `${name} is back in ${folder}`;
  }
  if (!b.versioning) {
    const newer = await asked(storageApi.object(b.name, g.path)).catch((e) => ((e as { status?: number }).status === 404 ? null : Promise.reject(e)));
    if (newer && !(await confirmAction(`Bring back ${name}? A newer file has that name now, and ${b.recover_days ? "goes to the trash" : "is gone for good"}.`, { action: "Bring it back", keep: "Leave it", danger: !b.recover_days }))) return undefined;
  }
  await asked(storageApi.restore(b.name, g.path, g.at));
  return b.versioning ? `${name} is back among its versions` : `${name} is back in ${folder}`;
}

/** What was deleted, for as long as the bucket keeps it. */
export function Trash({ bucket: b, find, look, looked, ended, back, moves, moveBack }: { bucket: Bucket; find: string; /** Opens the older versions of one that has them. */ look: (path: string) => void; looked: string | null; /** Goes up when some of those were deleted. */ ended: number; back: (say: string) => void; moves: readonly FileMove[] | null; /** Not while something is being moved. */ moveBack?: (id: string) => Promise<void> }) {
  const { can } = useOpenCard();
  const [bin, set] = useState<Bin | null>(null);
  const [state, say] = useState<{ asking?: boolean; error?: Error; wrong?: string }>({});
  const [going, setGoing] = useState<{ of: unknown; n: number } | null>(null);
  const [open, setOpen] = useState<ReadonlySet<string>>(new Set());
  const versioned = !!b.versioning;
  const turn = useRef(0);

  const read = useCallback(
    async (was: Bin | null) => {
      const mine = ++turn.current;
      say({ asking: true });
      const next: Bin = was ? { ...was, gone: [...was.gone] } : { gone: [], hidden: { objects: 0, prefixes: 0 }, cursor: "", versions: versioned ? "" : null };
      try {
        if (next.cursor !== null) {
          const p = await asked(storageApi.trash(b.name, { cursor: next.cursor || null, limit: 500 }));
          next.gone.push(...p.objects.map((t): Gone => ({ key: `${t.key}\n${t.deleted_at}`, path: t.key, bytes: t.size, at: t.deleted_at, until: t.expires_at, replaced: t.replaced })));
          next.hidden = { objects: next.hidden.objects + p.hidden.objects, prefixes: 0 };
          next.cursor = p.next_cursor;
        }
        for (let n = 0; n < looks && next.versions !== null; n++) {
          const p = await asked(storageApi.versions(b.name, { cursor: next.versions || null, limit: 1000 }));
          p.versions.forEach((v, i) => {
            if (!v.delete_marker || !v.is_latest) return;
            const last = p.versions[i + 1];
            next.gone.push({ key: `${v.key}\n${v.version_id}`, path: v.key, bytes: last?.key === v.key ? last.size : undefined, at: v.last_modified });
          });
          next.versions = p.next_cursor;
        }
        next.gone.sort((x, y) => y.at - x.at);
        if (mine !== turn.current) return;
        set(next);
        say({});
      } catch (error) {
        if (mine === turn.current) say({ error: error as Error });
      }
    },
    [b.name, versioned],
  );
  useEffect(() => {
    set(null);
    void read(null);
    return () => void turn.current++;
  }, [read]);
  useEffect(() => {
    if (ended) void read(null);
  }, [ended, read]);

  const wanted = find.toLowerCase();
  const list = useMemo(() => (wanted ? (bin?.gone.filter((g) => g.path.toLowerCase().includes(wanted)) ?? []) : together(bin?.gone ?? [])), [bin, wanted]);
  // Files all deeper in a deleted folder say only the deepest one they share. It's called what the topmost
  // folder is that isn't there any more, which is the one somebody deleted.
  const [homes, setHomes] = useState<ReadonlyMap<string, string>>(new Map());
  const groups = list.filter((g): g is Together => "files" in g).slice(0, named);
  const unasked = groups.filter((g) => !homes.has(g.folder)).map((g) => g.folder);
  const ask = unasked.join("\n");
  useEffect(() => {
    if (!ask) return;
    let on = true;
    const there = async (folder: string) => {
      const p = await asked(storageApi.objects(b.name, { prefix: folder, limit: 1 }));
      return p.objects.length > 0 || p.hidden.objects > 0;
    };
    const home = async (folder: string) => {
      let top = folder;
      for (let up = within(top.slice(0, -1)); up && !(await there(up)); up = within(up.slice(0, -1))) top = up;
      return top;
    };
    void Promise.all(ask.split("\n").map(async (f) => [f, await home(f).catch(() => f)] as const)).then((all) => on && setHomes((old) => new Map([...old, ...all])));
    return () => void (on = false);
  }, [ask, b.name]);
  if (!bin) return state.error ? <Failed what="the trash" error={state.error} again={() => read(null)} /> : <Wait />;
  const more = bin.cursor !== null || bin.versions !== null;
  const out = (files: readonly Gone[]) => {
    const gone = new Set(files);
    set((old) => old && { ...old, gone: old.gone.filter((g) => !gone.has(g)) });
  };
  const one = (g: Gone) => {
    say({});
    if (isOlder())
      return void takeBack(b, g).then(
        async (said) => said && (await read(null), back(said)),
        (e) => say({ wrong: why(e) }),
      );
    // One that was written over takes the place of the newer one, which is here then.
    const is = `${nameOf(g.path)} is back in ${nameOf(within(g.path)) || b.name}`;
    const run = g.replaced
      ? asked(storageApi.restore(b.name, g.path, g.at)).then(() => read(null)).then(() => is)
      : bringBack(b, [{ keys: [g.path], since: g.at, until: g.at }]).then(async ({ restored, taken }) => {
          if (restored) return out([g]), is;
          await read(null);
          return taken ? `${nameOf(g.path)} didn't come back. A newer file has that name` : `${nameOf(g.path)} isn't in the trash any more`;
        });
    run.then(
      back,
      (e) => say({ wrong: why(e) }),
    );
  };
  const many = async (of: unknown, name: string, files: readonly Gone[], windows: Window[]) => {
    say({});
    setGoing({ of, n: 0 });
    try {
      const { restored, taken } = await bringBack(b, windows, (n) => setGoing({ of, n }));
      out(files);
      back(`${restored ? `${some(restored, "file")} ${restored === 1 ? "is" : "are"} back in ${name}` : "Nothing came back"}${taken ? `. ${some(taken, "newer file")} ${taken === 1 ? "has the same name and stays" : "have the same names and stay"}` : ""}`);
    } catch (e) {
      // Some of it may be back already.
      await read(null);
      const n = e instanceof Halfway ? e.so.restored : 0;
      say({ wrong: n ? `${some(n, "file")} ${n === 1 ? "is" : "are"} back, then it stopped: ${why(e).replace(/\.$/, "")}. The rest is still here.` : why(e) });
    } finally {
      setGoing(null);
    }
  };
  const row = (g: Gone, inside = false) => (
    <div className="bx-row bx-gone" key={g.key} data-inside={inside || undefined} data-chosen={(g.until === undefined && looked === g.path) || undefined}>
      <Sign of={{ path: g.path, name: g.path, dir: false, open: false }} />
      {g.until === undefined ? (
        <button className="bx-name" title={g.path} aria-pressed={looked === g.path} onClick={() => look(g.path)}>
          <Name text={nameOf(g.path)} find={find} />
        </button>
      ) : (
        <span className="bx-name" title={g.path}>
          <Name text={nameOf(g.path)} find={find} />
        </span>
      )}
      <span className="bx-place">{within(g.path).slice(0, -1) || b.name}</span>
      <span className="bx-size">{g.bytes !== undefined && formatBytes(g.bytes)}</span>
      <span className="bx-changed">
        {g.replaced ? "Replaced" : "Deleted"} {when(g.at)}
      </span>
      <span className="bx-until">{g.until !== undefined && `Gone ${when(g.until)}`}</span>
      {(isOlder() && g.until === undefined ? can.manage : can.change) && (
        <button className="rp-place" disabled={!!going} onClick={() => one(g)} title={g.replaced ? "The file that has this name now goes to the trash" : undefined}>
          <Undo2 />
          Bring back
        </button>
      )}
    </div>
  );
  const group = (t: Together) => {
    const id = `${t.folder}\n${t.to}`;
    const home = homes.get(t.folder) ?? t.folder;
    const is = open.has(id);
    const last = t.files.reduce((n, f) => Math.min(n, f.until ?? Infinity), Infinity);
    const toggle = () => setOpen((old) => new Set(is ? [...old].filter((x) => x !== id) : [...old, id]));
    return (
      <div key={id}>
        <div className="bx-row bx-gone" data-folder>
          <Sign of={{ path: t.folder, name: t.folder, dir: true, open: false }} />
          <button className="bx-name" aria-expanded={is} title={home} onClick={toggle}>
            <Name text={nameOf(home)} find="" />
            <small>
              {some(t.files.length, "file")}
              {more && " so far"}
            </small>
            <ChevronRight />
          </button>
          <span className="bx-place">{within(home.slice(0, -1)).slice(0, -1) || b.name}</span>
          <span className="bx-size">{formatBytes(t.bytes)}</span>
          <span className="bx-changed">Deleted {when(t.to)}</span>
          <span className="bx-until">{last < Infinity && `Gone ${when(last)}`}</span>
          {can.change && !isOlder() && (
            <button className="rp-place" disabled={!!going} onClick={() => void many(t.files, nameOf(home), t.files, [{ prefix: t.folder, since: t.from, until: t.to }])}>
              <Undo2 />
              {going?.of === t.files ? `${going.n.toLocaleString("en-US")} back` : "Bring back"}
            </button>
          )}
        </div>
        {is && t.files.slice(0, shown).map((g) => row(g, true))}
        {is && t.files.length > shown && <p className="bx-after">{some(t.files.length - shown, "more file")}. Find one by its name.</p>}
      </div>
    );
  };
  // What a search found and nothing took the place of.
  const all = wanted ? (list as Gone[]).filter((g) => !g.replaced) : [];
  return (
    <>
      <p className="bx-hint">
        <span>
          {b.recover_days ? `Kept for ${some(b.recover_days, "day")}, then gone for good.` : versioned ? "" : "Deleted files aren't kept here."}
          {versioned && " A file whose older versions are still there stays until those are deleted too. Press its name to see them."}
          {bin.hidden.objects > 0 && ` ${some(bin.hidden.objects, "file")} from private folders ${bin.hidden.objects === 1 ? "isn't" : "aren't"} listed.`}
        </span>
        {can.change && all.length > 1 && !isOlder() && (
          <button
            className="rp-place"
            disabled={!!going}
            onClick={() => void many(find, b.name, all, chunks(all).map((of) => ({ keys: of.map((g) => g.path), since: of.at(-1)!.at, until: of[0].at })))}
          >
            <Undo2 />
            {going?.of === find ? `${going.n.toLocaleString("en-US")} back` : `Bring back all ${all.length.toLocaleString("en-US")}`}
          </button>
        )}
      </p>
      {state.wrong && <p className="bx-hint bx-wrong">{state.wrong}</p>}
      <div className="bx-list">
        <Moved moves={moves} find={wanted} back={moveBack} top={b.name} more={list.length > 0} />
        {list.map((g) => ("files" in g ? group(g) : row(g)))}
        {more ? (
          <p className="bx-after">
            <button className="rp-place" disabled={state.asking} onClick={() => void read(bin)}>
              {state.asking ? "Looking" : "Look further"}
            </button>
          </p>
        ) : (
          !list.length &&
          !moves?.some((m) => listed(m, wanted)) && (
            <Say title={wanted ? "Nothing deleted has that name" : "Nothing in the trash"}>{!wanted && b.recover_days ? `A deleted file is here for ${some(b.recover_days, "day")}.` : undefined}</Say>
          )
        )}
      </div>
    </>
  );
}

const listed = (m: FileMove, find: string) => m.state !== "running" && !m.undoes && (m.done > 0 || !!stayed(m)) && (!find || !!(m.from?.toLowerCase().includes(find) || m.to?.toLowerCase().includes(find)));
/** The last week's moves, each with its way back. Somebody whose folder isn't there any more looks here. */
function Moved({ moves, find, back, top, more }: { moves: readonly FileMove[] | null; find: string; back?: (id: string) => Promise<void>; top: string; /** Deleted ones follow. */ more: boolean }) {
  const all = moves?.filter((m) => listed(m, find)) ?? [];
  if (!all.length) return null;
  return (
    <>
      <h3 className="bx-kindof">Moved and copied</h3>
      {all.map((m) => {
        const rest = stayed(m);
        const names = m.left.named.map((n) => nameOf(n.key));
        return (
          <div className="bx-row bx-gone" key={m.id}>
            <FolderInput />
            <span className="bx-name" title={m.from ?? undefined}>
              {m.from === null ? "Private files" : <Name text={nameOf(m.from)} find={find} />}
            </span>
            <span className="bx-place" title={m.to ?? undefined}>
              {m.to !== null && `${m.copy ? "copied" : "moved"} to ${said(within(m.from!) === within(m.to) ? nameOf(m.to) : m.to) || top}`}
            </span>
            <span className="bx-size">{some(m.done, "file")}</span>
            <span className="bx-changed" title={`by ${m.by.person ?? m.by.name}`}>
              {m.by.person ?? m.by.name}, {when(m.ended_at ?? m.made_at)}
            </span>
            <span className="bx-until">{m.undo_until !== null && `Until ${when(m.undo_until)}`}</span>
            {m.undone_by ? (
              <span className="bx-undone">{m.copy ? "Taken away" : "Moved back"}</span>
            ) : (
              m.undo_until !== null &&
              back && (
                <button className="rp-place" onClick={() => void back(m.id)}>
                  <Undo2 />
                  {m.copy ? "Undo" : "Move back"}
                </button>
              )
            )}
            {rest && (
              <small className="bx-rest" title={names.join("\n") || undefined}>
                {rest}
              </small>
            )}
          </div>
        );
      })}
      {more && <h3 className="bx-kindof">Deleted</h3>}
    </>
  );
}

const chunks = (all: readonly Gone[], of = 1000) => Array.from({ length: Math.ceil(all.length / of) }, (_, n) => all.slice(n * of, (n + 1) * of));
