import { useState } from "react";
import { ArrowUp, X } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { useKnown } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";
import { saveMine } from "@/lib/only-mine";
import { toDo } from "@/lib/reauth";
import type { Import } from "@/lib/secrets-api";
import { useWorkspace } from "@/lib/workspace-store";
import { usePageAddress } from "../address";
import { Pick } from "../settings";
import { Unread } from "../values";
import { pathOf, read, useApi, useFolder, type Project } from "./data";
import { startsIn } from "./into";
import { InForm, Labelled, type In } from "./ways-in";
import { many } from "./words";

const same = (a: Import, b: Import) => a.environment === b.environment && a.path === b.path && (a.project ?? null) === (b.project ?? null);
const plain = ({ project, environment, path }: Import): Import => ({ ...(project && { project }), environment, path });
const folderName = (path: string) => (path === "/" ? "No folder" : path.slice(1));

/** What a folder takes in from others, first come first: read, and changed one at a time. */
export function useTaken(project: string, of: Project, env: string | undefined, path: string) {
  const api = useApi(project);
  const { projects } = useWorkspace();
  const at = env ? `${pathOf(project)}/environments/${encodeURIComponent(env)}/imports?path=${encodeURIComponent(path)}` : null;
  const heard = useKnown<Import[]>(at, { every: 60_000, read: () => read(at!) });
  const nameOf = (slug: string) => of.envs.find((e) => e.slug === slug)?.name ?? slug;
  const said = (i: Import) => {
    const folder = i.path === "/" ? "" : i.path.slice(1);
    const from = i.project ? (projects.find((p) => p.id === i.project)?.name ?? "A project you're not in") : folder || "What's in no folder";
    return { name: from, more: [i.project ? i.environment : nameOf(i.environment), i.project && folder].filter(Boolean).join(", ") };
  };
  const put = async (say: string, done: string, change: (now: Import[]) => Import[]) => {
    const whole = {
      at: at!,
      read: async () => ({ list: (await api.imports(env!, path)).map(plain) }),
      write: async (list: Import[]) => (await api.setImports(env!, path, list)).map(plain),
    };
    try {
      const back = await toDo(say, () => saveMine(whole, (now) => change([...now])));
      showNotice({ text: done, action: { label: "Undo", run: () => void toDo(`Undo: ${say.charAt(0).toLowerCase()}${say.slice(1)}`, back).then(() => showNotice({ text: "Undone" }), (e) => noticeFailed("Couldn't undo it", e)).finally(() => (of.changed(), void heard.again())) } });
      return true;
    } catch (e) {
      noticeFailed(`Couldn't ${say.charAt(0).toLowerCase()}${say.slice(1)}`, e);
      return false;
    } finally {
      of.changed();
      void heard.again();
    }
  };
  /** In a sentence. */
  const inWords = (i: Import) => {
    const where = i.project ? `${said(i).name}'s ${i.environment}` : nameOf(i.environment);
    return i.path === "/" ? `what's in no folder in ${where}` : `${i.path.slice(1)} from ${where}`;
  };
  return { heard, said, inWords, put };
}
type Taken = ReturnType<typeof useTaken>;

/** What it takes in now, each with a way out. The first one counts where two have the same name. */
export function TakenIn({ taken: { heard, said, inWords, put }, title, may = true }: { taken: Taken; title: string; may?: boolean }) {
  if (heard.error && !heard.value) return <Unread what="what it takes in" error={heard.error} again={heard.again} />;
  if (!heard.value?.length) return null;
  const all = heard.value;
  return (
    <section className="sk-sent">
      <h3 title={all.length > 1 ? "Where two have the same name, the first one counts" : undefined}>{title}</h3>
      {all.map((i, n) => {
        const { name, more } = said(i);
        return (
          <div key={(i.project ?? "") + i.environment + i.path} className="sk-offer">
            <div>
              <b>{name}</b>
              <p>{more}</p>
            </div>
            {may && n > 0 && (
              <button type="button" className="sk-button sk-icon" title="Counts before the one above" aria-label={`Move ${name} up`} onClick={() => void put(`Move ${name} up`, `${name} counts before ${said(all[n - 1]).name}`, (now) => {
                const k = now.findIndex((x) => same(x, i));
                return k > 0 ? [...now.slice(0, k - 1), now[k], now[k - 1], ...now.slice(k + 1)] : now;
              })}>
                <ArrowUp />
              </button>
            )}
            {may && (
              <button type="button" className="sk-button sk-icon" title="Stop taking it" aria-label={`Stop taking ${name}`} onClick={async () => {
                if (await confirmAction(`Stop taking ${inWords(i)}? What reads it here doesn't get it any more.`, { action: "Stop", danger: false })) void put(`Stop taking ${inWords(i)}`, `Stopped taking ${inWords(i)}`, (now) => now.filter((x) => !same(x, i)));
              }}>
                <X />
              </button>
            )}
          </div>
        );
      })}
    </section>
  );
}

/** What another project shares, or another folder here has: kept there, and used here too. */
export function FromFolder({ of, whole, project, can, path: opened, back, close }: In) {
  const { asked } = usePageAddress();
  const at = `${pathOf(project.id)}/shared`;
  const shared = useKnown<Import[]>(at, { every: 60_000, read: () => read(at) });
  const [env, setEnv] = useState(startsIn(project.id, of.mine, asked.env)[0] ?? of.mine[0]?.slug);
  const [path, setPath] = useState(opened);
  const taken = useTaken(project.id, whole, env, path);
  const has = (i: Import) => !!taken.heard.value?.some((x) => same(x, i));
  const offered = can.manage ? (shared.value ?? []).filter((i) => i.project) : [];
  // One's own needs the right to open it there.
  const from = whole.envs.filter((e) => whole.opens(e.slug));
  const [picked, pick] = useState<string>();
  const start = offered.findIndex((i) => !has(i));
  const which = picked ?? (start >= 0 ? String(start) : "own");
  const [ownEnv, setOwnEnv] = useState<string>();
  const [ownPath, setOwnPath] = useState("/");
  // Production's values are never the first thing offered to another environment.
  const others = from.filter((e) => e.slug !== env).sort((a, b) => Number(a.protected) - Number(b.protected));
  const fromEnv = ownEnv ?? (others.find((e) => !e.protected && !has({ environment: e.slug, path: ownPath })) ?? others[0] ?? from[0])?.slug;
  const it: Import | undefined = which === "own" ? (fromEnv ? { environment: fromEnv, path: ownPath } : undefined) : offered[+which];
  const itself = !!it && !it.project && it.environment === env && it.path === path;
  const known = useFolder(whole, it && !it.project ? it.path : "/");
  const count = it && !it.project && known ? whole.secrets.filter((s) => s.path === it.path && s.cells[it.environment]?.source === "own").length : undefined;
  const where = whole.envs.find((e) => e.slug === env)?.name;

  const take = async () => {
    if (!it || itself || has(it)) return;
    const from = taken.inWords(it);
    if (await taken.put(`Take ${from} into ${where}`, `${where} has ${from} too. Changes there come along`, (now) => [...now, plain(it)])) close();
  };
  const folders = ["/", ...of.folders];
  return (
    <InForm back={back} save={take}>
      {(busy) => (
        <>
          <Labelled label="Take">
            <Pick
              label="Take"
              value={which}
              options={[...offered.map((i, n) => [String(n), `${taken.said(i).name}: ${taken.said(i).more}`] as const), ["own", `A folder of ${project.name}`] as const]}
              onChange={pick}
            />
            {which === "own" && fromEnv && (
              <div className="sk-where">
                <Pick label="Its environment" value={fromEnv} options={from.map((e) => [e.slug, e.name] as const)} onChange={setOwnEnv} />
                <Pick label="Its folder" value={ownPath} options={folders.map((f) => [f, folderName(f)] as const)} onChange={setOwnPath} />
              </div>
            )}
          </Labelled>
          <Labelled label="Into">
            <div className="sk-where">
              <Pick label="Into" value={env} options={of.mine.map((e) => [e.slug, e.name] as const)} onChange={setEnv} />
              <Pick label="Into the folder" value={path} options={folders.map((f) => [f, folderName(f)] as const)} onChange={setPath} />
            </div>
          </Labelled>
          <p className="sk-note">{itself ? "That's the same folder." : it && has(it) ? "It's taken in there already." : `${count === undefined ? "What's in it" : many(count, "secret")} can be read here too. ${count === undefined || count === 1 ? "It's" : "They're"} still changed there, and what's set here counts first.`}</p>
          {can.manage && shared.value && !offered.length && <p className="sk-note">No other project shares a folder with {project.name}. An admin there can, in the folder's menu under Approval and sharing.</p>}
          <div className="sk-actions">
            <button className="sk-button sk-primary" disabled={busy || !it || itself || has(it) || !env}>
              {busy ? "One moment…" : "Take it in"}
            </button>
          </div>
          <TakenIn taken={taken} title={`Taken into ${where}${path === "/" ? "" : `, ${folderName(path)}`}`} />
        </>
      )}
    </InForm>
  );
}
