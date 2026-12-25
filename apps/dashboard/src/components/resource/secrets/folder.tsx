import { useState } from "react";
import { Ellipsis, X } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuTrigger } from "@/components/agents/ui/menu";
import { confirmAction } from "@/components/confirm-dialog";
import { saveText } from "@/components/secrets/ui";
import { useKnown } from "@/lib/known";
import { unlessHeld } from "@/lib/held-key";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { SecretsError, type Environment, type Export, type ExportFormat, type FolderPolicy } from "@/lib/secrets-api";
import { useWorkspace } from "@/lib/workspace-store";
import { usePageAddress } from "../address";
import { Pick } from "../settings";
import { Fact, Panel, Unread } from "../values";
import { useWhoCould } from "./approvers";
import { seeing } from "./ask-first";
import { folderPath, folderWrong, useApi, type Project } from "./data";
import { Typing, type Room } from "./several";
import { readers, useServices } from "./used";
import { TakenIn, useTaken } from "./in-folder";
import { listed, many, places, upper } from "./words";
import { askWhere } from "./where";
import { useWrite, type Part } from "./write";

const nameOf = (path: string) => (path === "/" ? "what's in no folder" : path.slice(1));
/** What a folder that isn't in this environment has: nothing. */
const orNone = <T,>(read: Promise<T[]>) => read.catch((e): T[] => {
  if (e instanceof SecretsError && e.status === 404) return [];
  throw e;
});
const inside = (path: string, folder: string) => path === folder || folder === "/" || path.startsWith(folder + "/");

/** A folder is there in every environment this person can change. */
export function NewFolder({ of, project, can, at, close, done }: Room & { at: string; close: () => void; done: (path: string) => void }) {
  const api = useApi(project.id);
  const full = (v: string) => (at === "/" ? "" : at) + folderPath(v);
  const make = async (path: string) => {
    const made: Environment[] = [];
    let wrong: unknown;
    let there = 0;
    for (const e of of.mine) {
      try {
        await api.createFolder(e.slug, path);
        made.push(e);
      } catch (x) {
        // It may be there already in one of them, and that's what was asked for.
        if (x instanceof SecretsError && x.code === "conflict") there++;
        else wrong ??= x;
      }
    }
    of.changed();
    const name = nameOf(path);
    if (made.length) {
      const undo = () => Promise.all(made.map((e) => api.deleteFolder(e.slug, path))).then(() => showNotice({ text: "Undone" }), (e) => noticeFailed("Couldn't undo it", e)).finally(of.changed);
      showNotice({ text: `Made ${name} in ${places(made, of.envs.length)}${wrong ? `, and not in the others: ${wrong instanceof Error ? wrong.message : wrong}` : ""}`, error: !!wrong, ...(can.manage && { action: { label: "Undo", run: () => void undo() } }) });
    } else if (wrong) return noticeFailed(`Couldn't make ${name}`, wrong);
    if (made.length || there) done(path);
  };
  return (
    <Typing name="New folder" placeholder={at === "/" ? "New folder" : `New folder in ${nameOf(at)}`} wrong={(v) => folderWrong(full(v)) ?? (of.folders.includes(full(v)) ? "There's one with that name" : undefined)} close={close} submit={(v) => void make(full(v))}>
      {(_, ok) => (
        <button className="sk-button sk-outline" disabled={!ok}>
          Make it
        </button>
      )}
    </Typing>
  );
}

const formats: readonly (readonly [ExportFormat, string, string])[] = [
  ["dotenv", ".env", ".env"],
  ["json", "JSON", ".json"],
  ["yaml", "YAML", ".yaml"],
  ["shell", "Shell script", ".sh"],
  ["docker", "Docker env file", ".docker.env"],
  ["kubernetes", "Kubernetes Secret", ".secret.yaml"],
];
/** One folder of one environment as a file, written by the server. */
export function Download({ of, project, at, close }: Omit<Room, "can"> & { at: string; close: () => void }) {
  const api = useApi(project.id);
  const { go } = usePageAddress();
  const may = of.envs.filter((e) => of.opens(e.slug));
  const [env, setEnv] = useState(may[0]?.slug);
  const [format, setFormat] = useState<ExportFormat>("dotenv");
  const [busy, setBusy] = useState(false);
  const deeper = of.folders.some((f) => f !== at && (at === "/" || f.startsWith(at + "/")));
  const get = async () => {
    setBusy(true);
    try {
      const where = [project.name, env, ...at.split("/").filter(Boolean)].join(".");
      saveText(where + formats.find(([f]) => f === format)![2], await toDo(`Download ${of.envs.find((e) => e.slug === env)?.name ?? env}'s values`, () => api.exportText(env, format, at)));
      close();
    } catch (e) {
      if (e instanceof SecretsError && e.code === "reveal_approval_required") go({ see: seeing(env, at) });
      else noticeFailed("Couldn't download it", e);
    }
    setBusy(false);
  };
  return (
    <div className="sk-tools sk-asking" role="group" aria-label="Download">
      <span className="sk-quiet">{at === "/" ? (deeper ? "What's in no folder, from" : "Everything, from") : `What's in ${nameOf(at)}, from`}</span>
      <Pick label="Environment" value={env} options={may.map((e) => [e.slug, e.name] as const)} onChange={setEnv} />
      <span className="sk-quiet">as</span>
      <Pick label="Kind of file" value={format} options={formats.map(([f, name]) => [f, name] as const)} onChange={setFormat} />
      <button className="sk-button sk-outline" autoFocus onKeyDown={unlessHeld} disabled={busy} onClick={() => void get()}>
        Download
      </button>
      <button className="sk-button" onClick={close}>
        Cancel
      </button>
    </div>
  );
}

/** Deletes it where it's asked to; where that takes a yes, its secrets are asked about one by one. */
export function useDeleteFolder({ of, project }: Its) {
  const api = useApi(project.id);
  const services = useServices(project).value ?? [];
  const { write } = useWrite(project.id, of);
  const { projects } = useWorkspace();
  const { asked } = usePageAddress();
  const usersOf = (shared: readonly { to: string[] }[]) => [...new Set(shared.flatMap((f) => f.to))].map((id) => projects.find((p) => p.id === id)?.name ?? "(one you're not in)");
  return async (path: string) => {
    const name = nameOf(path);
    const its = of.secrets.filter((s) => inside(s.path, path));
    try {
      const deeper = (of.made ?? of.folders).filter((f) => f !== path && inside(f, path));
      // The server forgets both with the folder, and going back brings only the secrets.
      const there = (
        await Promise.all(
          of.envs.map(async ({ slug }) => {
            const { folders } = await api.folders(slug, path.slice(0, path.lastIndexOf("/")) || "/");
            if (!folders.some((f) => f.path === path)) return [];
            return Promise.all([path, ...deeper].map(async (at) => ({ env: slug, at, to: (await orNone(api.exports(slug, at))).map((x) => x.project), from: await orNone(api.imports(slug, at)) })));
          }),
        )
      ).flat();
      const rules = new Map(await Promise.all(of.envs.map(async (e) => [e.slug, await api.folderPolicies(e.slug)] as const)));
      // A folder's own rule holds in a protected environment too.
      const ruled = (env: string) => rules.get(env)!.some((p) => inside(path, p.path) || inside(p.path, path));
      const syncs = (await api.listSyncs()).syncs.filter((s) => inside(s.path, path) && !s.paused_at);
      const says = (envs: readonly Environment[]) => {
        const here = (env: string) => envs.some((e) => e.slug === env);
        const holds = envs.filter((e) => its.some((s) => s.cells[e.slug]));
        const goes = its.filter((s) => holds.some((e) => s.cells[e.slug]));
        const waits = holds.filter((e) => (e.protected && e.approvals > 0) || ruled(e.slug));
        const stays = envs.some((e) => rules.get(e.slug)!.some((p) => inside(p.path, path)));
        const users = usersOf(there.filter((f) => here(f.env) && !waits.some((e) => e.slug === f.env)));
        const who = [...new Set(goes.flatMap((s) => readers(services, s.path, holds.map((e) => e.slug)).map((u) => u.name)))];
        const stop = syncs.filter((s) => here(s.environment)).length;
        return [
          goes.length ? `${goes.length === 1 ? goes[0].key : many(goes.length, "secret")} ${goes.length === 1 ? "goes" : "go"} with it, from ${places(holds, of.envs.length)}.` : "There's nothing in it.",
          deeper.length > 0 && `So ${deeper.length === 1 ? "does" : "do"} ${listed(deeper.map(nameOf))}.`,
          waits.length > 0 && `In ${listed(waits.map((e) => e.name))} that takes an approval first, and ${name} stays there, empty.`,
          users.length > 0 && `The ${users.length === 1 ? "project" : "projects"} ${listed(users)} can't use it any more.`,
          who.length > 0 && `${listed(who)} won't have them after the next deploy.`,
          stays && `Its rule for approvals stays, for when ${name} is made again.`,
          stop > 0 && `Its ${stop === 1 ? "sync stops" : "syncs stop"}, and stays off after an undo.`,
        ]
          .filter(Boolean)
          .join(" ");
      };
      const envs = of.envs.filter((e) => there.some((f) => f.env === e.slug));
      if (!envs.length) return showNotice({ text: `${name} is ${of.reads?.name ?? "another project"}'s, not made here` }), false;
      const from = await askWhere({ title: `Delete ${name}?`, envs, open: asked.env, says, action: "Delete", danger: true, name });
      if (!from) return false;
      const parts: Part[] = [];
      const gone = new Set<string>();
      for (const e of of.envs) {
        if (!from.includes(e.slug)) continue;
        const ops = its.filter((s) => s.cells[e.slug]?.source === "own").map((s) => ({ op: "delete" as const, key: s.key, path: s.path }));
        parts.push({ env: e.slug, path, ops, by: () => api.deleteFolder(e.slug, path).then((x) => (gone.add(e.slug), x)) });
      }
      const share = async () => {
        try {
          for (const f of there.filter((f) => gone.has(f.env))) {
            if (f.from.length) await toDo(`Take the same into ${nameOf(f.at)} again`, () => api.setImports(f.env, f.at, f.from));
            if (f.to.length) await toDo(`Give ${nameOf(f.at)} to ${listed(usersOf([f]))} again`, () => api.setExports(f.env, f.at, f.to));
          }
        } catch (e) {
          noticeFailed(`${name} is back, but not everything it shared`, e);
        }
        of.changed();
      };
      return await write(parts, { done: `Deleted ${name}${from.length < envs.length ? ` in ${listed(envs.filter((e) => from.includes(e.slug)).map((e) => e.name))}` : ""}`, failed: `Couldn't delete ${name}`, message: `deleted ${name}`, undone: () => void share() });
    } catch (e) {
      noticeFailed(`Couldn't delete ${name}`, e);
      return false;
    }
  };
}
type Its = Omit<Room, "can">;

export function FolderMenu({ room, path, pick, bar, open }: { room: Room; path: string; pick?: () => void; bar: (what: "folder" | "download", at: string) => void; open: (add: boolean) => void }) {
  const { can } = room, of = room.of.within?.(path) ?? room.of;
  const remove = useDeleteFolder(room);
  const reads = of.envs.some((e) => of.opens(e.slug));
  const may = of.mine.length > 0;
  if (!may && !reads) return null;
  return (
    <Menu>
      <MenuTrigger className="sk-button sk-icon sk-its" aria-label={`More for ${nameOf(path)}`}>
        <Ellipsis />
      </MenuTrigger>
      <MenuPopup>
        {may && <MenuItem onClick={() => open(true)}>Add a secret here</MenuItem>}
        {may && <MenuItem onClick={() => bar("folder", path)}>New folder in it</MenuItem>}
        {pick && <MenuItem onClick={pick}>Pick what's in it</MenuItem>}
        {reads && <MenuItem onClick={() => bar("download", path)}>Download</MenuItem>}
        {can.manage && !of.reads && <MenuItem onClick={() => open(false)}>Approval and sharing</MenuItem>}
        {/* What goes with it can only be said once every folder is known. */}
        {can.manage && !of.half && (
          <>
            <MenuSeparator />
            <MenuItem variant="destructive" onClick={() => void remove(path)}>
              Delete it and what's in it
            </MenuItem>
          </>
        )}
      </MenuPopup>
    </Menu>
  );
}

function Takes({ of, project, env, path }: Its & { env: Environment; path: string }) {
  return <TakenIn taken={useTaken(project.id, of, env.slug, path)} title={`Taken into ${env.name} from elsewhere`} />;
}
const needs = (n: number) => (n ? many(n, "approval") : "No approval");
/** What holds for one folder: who has to approve a change in it, and which projects take it in too. */
export function FolderPanel({ of, project, path, close }: Its & { path: string; close: () => void }) {
  const api = useApi(project.id);
  const could = useWhoCould(project.id);
  const { projects } = useWorkspace();
  const others = projects.filter((p) => p.id !== project.id);
  const base = `/v1/secrets/projects/${encodeURIComponent(project.id)}/folder${path === "/" ? "" : path}`;
  const read = useKnown<Record<string, { policies: FolderPolicy[]; shared: Export[] }>>(base, {
    read: async () => Object.fromEntries(await Promise.all(of.envs.map(async (e) => [e.slug, { policies: await api.folderPolicies(e.slug), shared: await api.exports(e.slug, path) }] as const))),
  });
  const save = async (run: () => Promise<unknown>, says: string, back?: () => Promise<unknown>) => {
    const again = () => void read.again();
    try {
      await run();
      showNotice({ text: says, ...(back && { action: { label: "Undo", run: () => void back().then(() => showNotice({ text: "Undone" }), (e) => noticeFailed("Couldn't undo it", e)).finally(again) } }) });
    } catch (e) {
      noticeFailed("Couldn't save that", e);
    }
    again();
  };
  const name = nameOf(path);
  const projectName = (id: string) => projects.find((p) => p.id === id)?.name ?? "A project you're not in";

  /** The list is saved whole, so it's read right before: who was taken out of it a moment ago stays out. */
  const given = async (e: Environment, to: string, on: boolean) => {
    const now = (await api.exports(e.slug, path)).map((x) => x.project);
    if (now.includes(to) !== on) await api.setExports(e.slug, path, on ? [...now, to] : now.filter((p) => p !== to));
  };
  const share = async (e: Environment, to: string) => {
    if (!(await confirmAction(`Give ${name} to ${projectName(to)}? Whoever can see values in ${projectName(to)} can then use what's in ${name} in ${e.name}, now and later.`, { action: "Give it", danger: false }))) return;
    await save(() => toDo(`Give ${name} to ${projectName(to)}`, () => given(e, to, true)), `${projectName(to)} can use ${name} from ${e.name}`, () => given(e, to, false));
  };
  return (
    <Panel title={path === "/" ? upper(name) : name} close={close}>
      <div className="sk-scroll">
        {!read.value ? (
          read.error && <Unread what="what's set for it" error={read.error} again={read.again} />
        ) : (
          <>
            <section>
              <h3>A change in it needs</h3>
              {of.envs.map((e) => {
                const covering = read.value![e.slug]?.policies.filter((p) => inside(path, p.path)).sort((a, b) => b.path.length - a.path.length)[0];
                const own = covering?.path === path ? covering : undefined;
                return (
                  <Fact key={e.slug} name={e.name}>
                    {e.protected ? (
                      <b title={covering ? `Set for all of ${e.name}, and for ${nameOf(covering.path)} in its settings` : `${e.name} is protected, and that's set for all of it`}>{needs(Math.max(e.approvals, covering?.approvals ?? 0))}</b>
                    ) : covering && !own ? (
                      <b title={`Set for ${nameOf(covering.path)}`}>{needs(covering.approvals)}</b>
                    ) : (
                      <Pick
                        label={`Approval in ${e.name}`}
                        value={own?.approvals ?? 0}
                        options={[...new Set([0, 1, 2, 3].filter((n) => n <= (could(e.slug, own?.approvers)?.most ?? 3)).concat(own?.approvals ?? 0))].sort((a, b) => a - b).map((n) => [n, needs(n)] as const)}
                        onChange={(n) => {
                          const put = (p?: Partial<FolderPolicy>) => (p?.approvals ? api.setFolderPolicy(e.slug, path, { approvals: p.approvals, approvers: p.approvers, approval_ttl_days: p.approval_ttl_days }) : api.deleteFolderPolicy(e.slug, path));
                          void save(() => put({ ...own, approvals: n }), n ? `A change in ${name} needs ${needs(n)} in ${e.name}` : `Changes in ${name} save right away in ${e.name}`, () => put(own));
                        }}
                      />
                    )}
                  </Fact>
                );
              })}
            </section>
            <section>
              <h3>Other projects that use it</h3>
              {of.envs.map((e) => {
                const shared = read.value![e.slug]?.shared ?? [];
                const left = others.filter((p) => !shared.some((x) => x.project === p.id));
                return (
                  <div key={e.slug} className="sk-given">
                    <Fact name={e.name}>
                      <Menu>
                        <MenuTrigger className="ls-pick" disabled={!left.length}>
                          {shared.length ? "Give it to another" : left.length ? "Nobody" : "No other project"}
                        </MenuTrigger>
                        <MenuPopup align="end">
                          {left.map((p) => (
                            <MenuItem key={p.id} onClick={() => void share(e, p.id)}>
                              {p.name}
                            </MenuItem>
                          ))}
                        </MenuPopup>
                      </Menu>
                    </Fact>
                    {shared.map((x) => (
                      <div key={x.project} className="sk-fact">
                        <b>{projectName(x.project)}</b>
                        <button
                          className="sk-button sk-icon"
                          title="Stop"
                          aria-label={`Stop giving it to ${projectName(x.project)} from ${e.name}`}
                          onClick={async () => {
                            if (await confirmAction(`Stop giving ${name} to ${projectName(x.project)}? What it runs with these secrets stops working once it reads them again.`, { action: "Stop", danger: false })) void save(() => given(e, x.project, false), `${projectName(x.project)} doesn't get ${name} from ${e.name} any more`, () => toDo(`Give ${name} to ${projectName(x.project)}`, () => given(e, x.project, true)));
                          }}
                        >
                          <X />
                        </button>
                      </div>
                    ))}
                  </div>
                );
              })}
            </section>
            {of.envs.map((e) => (
              <Takes key={e.slug} of={of} project={project} env={e} path={path} />
            ))}
          </>
        )}
      </div>
    </Panel>
  );
}
