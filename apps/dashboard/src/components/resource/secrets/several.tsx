import { usePageAddress } from "../address";
import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { CopyPlus, Ellipsis, Folder, Tag, X } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuSub, MenuSubPopup, MenuSubTrigger, MenuTrigger } from "@/components/agents/ui/menu";
import { confirmAction } from "@/components/confirm-dialog";
import { saveText } from "@/components/secrets/ui";
import { lastInputWasKeyboard } from "@/lib/input-modality";
import { copyOrSay, noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { SecretsError, TAG, type Environment, type Op, type PromotePlan, type Secret as Written } from "@/lib/secrets-api";
import type { PageProps } from "../page";
import { dotenvLine } from "../pasted";
import { ours } from "./about";
import { useCame } from "./came";
import { folderOf, folderPath, folderWrong, idOf, useApi, type Project, type Secret } from "./data";
import { Why } from "./takes";
import { readers, useServices } from "./used";
import { askWhere } from "./where";
import { listed, many, places } from "./words";
import { useWrite, type Part } from "./write";

export type Room = Pick<PageProps, "project" | "can"> & { of: Project };

/** Something to type where the search stood, and what it's for. */
export function Typing({ name, placeholder, options = [], wrong, why, close, children, submit }: { name: string; placeholder: string; options?: readonly string[]; wrong?: (v: string) => string | undefined; why?: ReactNode; close: () => void; children: (v: string, ok: boolean) => ReactNode; submit: (v: string) => void }) {
  const [v, set] = useState("");
  const no = v.trim() ? wrong?.(v) : undefined;
  const ok = !!v.trim() && !no;
  return (
    <form
      className="sk-tools sk-asking"
      onSubmit={(e) => {
        e.preventDefault();
        if (ok) submit(v);
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        close();
      }}
    >
      <label className="sk-find" title={no}>
        <input autoFocus list="sk-asking" value={v} placeholder={placeholder} aria-label={name} aria-invalid={!!no || undefined} aria-describedby={no ? "sk-asking-wrong" : undefined} autoComplete="off" autoCapitalize="off" spellCheck={false} onChange={(e) => set(e.target.value)} />
      </label>
      <datalist id="sk-asking">
        {options.map((o) => (
          <option key={o} value={o} />
        ))}
      </datalist>
      {why}
      {children(v, ok)}
      <button type="button" className="sk-button" onClick={close}>
        Cancel
      </button>
      {no && (
        <span id="sk-asking-wrong" className="sk-bad" role="status">
          {no}
        </span>
      )}
    </form>
  );
}

type Row = { env: string; r: Written };
type Copying = { to: Environment; plans: { from: string; plan: PromotePlan }[]; keys: number };
const words = (v: string) => v.toLowerCase().split(/[\s,]+/).filter(Boolean);
const tagsWrong = (v: string) => (words(v).some(ours) ? "That one is set on the secret itself, under Details" : words(v).every((t) => TAG.test(t)) ? undefined : "Small letters, digits and -");

/** What can be done with all that's picked. It stands where the search was. */
export function Picked({ of, project, can, list, clear }: Room & { list: readonly Secret[]; clear: () => void }) {
  const api = useApi(project.id);
  const { name: named } = useCame(project.id, of.secrets);
  const { write, busy } = useWrite(project.id, of);
  const services = useServices(project).value ?? [];
  const { asked, go } = usePageAddress();
  const [form, ask] = useState<"tag" | "move" | Copying>();
  const [why, setWhy] = useState("");
  const [have, setHave] = useState<Row[]>();
  const what = list.length === 1 ? list[0].key : many(list.length, "secret");
  const it = list.length === 1 ? "it" : "them";
  const folders = [...new Set(list.map((s) => s.path))];
  const nameOf = (slug: string) => of.envs.find((e) => e.slug === slug)?.name ?? slug;

  /** The project's own ones as they stand now: nobody's own value, and nothing that's only taken in here. */
  const rows = async (): Promise<Row[]> => {
    const all = await Promise.all(
      of.envs.flatMap((e) =>
        folders
          .filter((path) => list.some((s) => s.path === path && s.cells[e.slug]))
          .map(async (path) => (await api.secrets(e.slug, path)).filter((r) => r.type === "shared" && r.source.kind === "own" && list.some((s) => s.path === path && s.key === r.key)).map((r) => ({ env: e.slug, r }))),
      ),
    );
    return all.flat();
  };
  /** One change in each environment, whatever folders it's about. */
  const parts = (from: readonly Row[], op: (r: Written) => Op | undefined): Part[] =>
    of.mine.flatMap((e) => {
      const ops = from.filter((x) => x.env === e.slug).flatMap((x) => op(x.r) ?? []);
      return ops.length ? [{ env: e.slug, path: folders.length === 1 ? folders[0] : "/", ops }] : [];
    });
  const run = async (failed: string, go: () => Promise<unknown>) => {
    try {
      if (await go()) clear();
    } catch (e) {
      noticeFailed(failed, e);
    }
  };

  const tag = (typed: string, add: boolean) =>
    run(`Couldn't tag ${what}`, async () => {
      const tags = words(typed);
      const all = parts(await rows(), (r) => {
        const next = add ? [...new Set([...r.tags, ...tags])] : r.tags.filter((t) => !tags.includes(t));
        return next.length === r.tags.length ? undefined : { op: "set", key: r.key, path: r.path, tags: next, if_version: r.version };
      });
      if (!all.length) return void showNotice({ text: add ? "They have it already" : "None of them has it" });
      return write(all, add ? { done: `Tagged ${what} ${listed(tags)}`, failed: `Couldn't tag ${what}`, message: why.trim() || `tagged ${what} ${listed(tags)}` } : { done: `Took ${listed(tags)} off ${what}`, failed: `Couldn't take it off`, message: why.trim() || `untagged ${what} ${listed(tags)}` });
    });

  const move = (typed: string) =>
    run(`Couldn't move ${what}`, async () => {
      const to = folderPath(typed);
      const place = to === "/" ? "the top" : to.slice(1);
      const going = list.filter((s) => s.path !== to);
      if (!going.length) return void showNotice({ text: `Already in ${place}` });
      const twice = going.find((s) => going.some((o) => o !== s && o.key === s.key));
      if (twice) return void showNotice({ text: `Two of them are called ${twice.key}, and only one fits in ${place}`, error: true });
      const there = going.filter((s) => of.secrets.some((o) => o.id === idOf(to, s.key) && of.envs.some((e) => o.cells[e.slug]?.source === "own" && s.cells[e.slug])));
      if (there.length && !(await confirmAction(`Replace ${listed(there.map((s) => s.key))} in ${place}? What's there now goes, and what you move takes its place.`, { action: "Replace and move", danger: true }))) return;
      const all = parts((await rows()).filter((x) => x.r.path !== to), (r) => ({ op: "move", key: r.key, path: r.path, to, if_version: r.version, ...(there.some((s) => s.key === r.key) && { replace: true }) }));
      return write(all, { done: `Moved ${what} to ${place}`, failed: `Couldn't move ${what}`, message: why.trim() || `moved ${what} to ${to}` });
    });

  const remove = () =>
    run(`Couldn't delete ${what}`, async () => {
      const now = await rows();
      const from = of.mine.filter((e) => now.some((x) => x.env === e.slug));
      if (!from.length) return void showNotice({ text: `${what} ${list.length === 1 ? "has" : "have"} no value of ${list.length === 1 ? "its" : "their"} own to delete` });
      const names = list.length > 1 && list.length <= 6 ? `${listed(list.map((s) => s.key))}. ` : "";
      const chosen = await askWhere({
        title: `Delete ${what}?`,
        envs: from,
        open: asked.env,
        says: (envs) => {
          const who = [...new Set(folders.flatMap((path) => readers(services, path, envs.map((e) => e.slug)).map((u) => u.name)))];
          return `${names}${list.length === 1 ? "It goes" : "They go"} from ${places(envs, of.envs.length)}.${who.length ? ` ${listed(who)} won't have ${it} after the next deploy.` : ""}`;
        },
        action: "Delete",
        danger: true,
        name: list.length === 1 ? list[0].key : undefined,
      });
      if (!chosen) return;
      return write(parts(now.filter((x) => chosen.includes(x.env)), (r) => ({ op: "delete", key: r.key, path: r.path, if_version: r.version })), { done: `Deleted ${what}`, failed: `Couldn't delete ${what}`, message: `deleted ${what}` });
    });

  /** Where its value comes from: the nearest environment that has one, and a protected one only when there's no other. */
  const donor = (s: Secret, to: Environment) => of.envs.filter((e) => e !== to && of.opens(e.slug) && !e.reveal_approval && s.cells[e.slug]?.source === "own").sort((a, b) => Number(a.protected) - Number(b.protected) || Math.abs(a.position - to.position) - Math.abs(b.position - to.position))[0];
  const put = ({ to, plans }: Copying) =>
    run(`Couldn't copy ${what}`, () => {
      const n = plans.flatMap((p) => p.plan.rows).length;
      const says = `${n === 1 ? plans[0].plan.rows[0].key : many(n, "secret")}`;
      return write(
        plans.map(({ from, plan }) => ({
          env: to.slug,
          path: plan.path,
          ops: [],
          by: () => api.promote(to.slug, from, { path: plan.path, keys: plan.rows.map((r) => r.key), message: why.trim() || `copied ${says} from ${nameOf(from)}`, expect: Object.fromEntries(plan.rows.map((r) => [r.key, r.source_stamp])) }),
        })),
        { done: `Copied ${says} to ${to.name}`, failed: `Couldn't copy to ${to.name}` },
      );
    });
  const copy = (to: Environment) =>
    run(`Couldn't copy ${what}`, async () => {
      const groups = new Map<string, { from: Environment; path: string; keys: string[] }>();
      for (const s of list) {
        const from = s.cells[to.slug] === null && donor(s, to);
        if (!from) continue;
        const id = from.slug + s.path;
        groups.set(id, { from, path: s.path, keys: [...(groups.get(id)?.keys ?? []), s.key] });
      }
      // The server says what it would do, and does only that.
      const plans = (await Promise.all([...groups.values()].map(async ({ from, path, keys }) => ({ from: from.slug, plan: await api.promotePlan(to.slug, from.slug, { path, keys }) })))).filter((p) => p.plan.rows.length);
      if (!plans.length) return void showNotice({ text: `There's nothing to copy to ${to.name}` });
      const out = plans.filter((p) => of.envs.find((e) => e.slug === p.from)!.protected && !to.protected);
      const same = plans.flatMap((p) => p.plan.rows.flatMap((r) => {
        const link = r.per_environment && list.find((s) => s.path === p.plan.path && s.key === r.key)?.cells[p.from]?.link;
        return link ? [`${r.key} is from ${named(link)}, so ${to.name} would use the same one as ${nameOf(p.from)}.`] : [];
      }));
      const n = plans.flatMap((p) => p.plan.rows).length;
      const one = out.flatMap((p) => p.plan.rows).length === 1;
      const warns = [out.length && `The ${one ? "value comes" : "values come"} from ${listed([...new Set(out.map((p) => nameOf(p.from)))])}, and ${to.name} isn't protected: developers, checks and previews can read ${one ? "it" : "them"} there.`, ...same].filter(Boolean);
      if (warns.length && !(await confirmAction(`Copy ${n === 1 ? plans[0].plan.rows[0].key : many(n, "secret")} to ${to.name}? ${warns.join(" ")}`, { action: "Copy" }))) return;
      const next = { to, plans, keys: n };
      if (plans.some((p) => p.plan.request)) return void ask(next);
      await put(next);
    });

  const download = async (env: Environment) => {
    try {
      const out: string[] = [];
      const left: string[] = [];
      const all = list.filter((s) => s.cells[env.slug]);
      const never = (await Promise.all(folders.map((path) => api.secrets(env.slug, path)))).flat().filter((r) => r.tags.includes("sensitive")).map((r) => idOf(r.path, r.key));
      // Each is asked for by its name, so Activity says exactly which were taken.
      for (let i = 0; i < all.length; i += 6)
        for (const [s, value] of await Promise.all(
          all.slice(i, i + 6).map(async (s) => {
            // Nobody reads the first, and reading the second would make a new login.
            if (never.includes(s.id) || s.cells[env.slug]!.link?.mode === "dynamic") return [s] as const;
            try {
              return [s, (await toDo(`Download ${many(all.length, "value")} from ${env.name}`, () => api.value(env.slug, s.key, s.path))).value] as const;
            } catch (e) {
              if (e instanceof SecretsError && e.code === "unresolved") return [s] as const;
              throw e;
            }
          }),
        ))
          if (value === undefined) left.push(s.key);
          else out.push(dotenvLine(s.key, value));
      if (out.length) saveText(`${project.name}.${env.slug}.env`, out.join("\n") + "\n");
      showNotice({ text: [out.length ? `Downloaded ${many(out.length, "value")} from ${env.name}` : "Nothing to download", left.length && `${listed(left)} can't be read, so ${left.length === 1 ? "it isn't" : "they aren't"} in it`].filter(Boolean).join(". ") });
    } catch (e) {
      noticeFailed("Couldn't download them", e);
    }
  };

  // What tags they have, so one can be picked instead of typed, and taken off.
  const tagging = form === "tag";
  useEffect(() => {
    if (!tagging) return;
    let gone = false;
    rows().then((r) => gone || setHave(r), () => {});
    return () => void (gone = true);
  }, [tagging]);
  const known = [...new Set((have ?? []).flatMap((x) => x.r.tags.filter((t) => !ours(t))))].sort();
  const bar = useRef<HTMLDivElement>(null);
  const from = useRef<string>(undefined);
  const back = () => {
    from.current = typeof form === "string" ? form : "copy";
    ask(undefined);
    setWhy("");
  };
  // The keys go on from the button that asked.
  useLayoutEffect(() => {
    if (form || !from.current) return;
    if (lastInputWasKeyboard()) bar.current?.querySelector<HTMLElement>(`[data-asks="${from.current}"]`)?.focus();
    from.current = undefined;
  }, [form]);
  const into = of.mine.filter((e) => list.some((s) => s.cells[e.slug])).map((e) => e.slug);
  const reason = <Why envs={of.envs} into={into} value={why} set={setWhy} />;

  if (form === "tag")
    return (
      <Typing key="tag" name="Tag" placeholder={known.length ? `A tag, like ${known[0]}` : "A tag"} options={known} wrong={tagsWrong} why={reason} close={back} submit={(v) => void tag(v, true)}>
        {(v, ok) => (
          <>
            {ok && known.some((t) => words(v).includes(t)) && (
              <button type="button" className="sk-button" disabled={busy} onClick={() => void tag(v, false)}>
                Take it off
              </button>
            )}
            <button className="sk-button sk-outline" disabled={!ok || busy}>
              Tag {list.length}
            </button>
          </>
        )}
      </Typing>
    );
  if (form === "move")
    return (
      <Typing key="move" name="Folder" placeholder="Folder, or / for the top" options={["/", ...of.folders.map((f) => folderOf({ path: f }))]} wrong={folderWrong} why={reason} close={back} submit={(v) => void move(v)}>
        {(_, ok) => (
          <button className="sk-button sk-outline" disabled={!ok || busy}>
            Move {list.length}
          </button>
        )}
      </Typing>
    );
  if (form)
    return (
      <form
        className="sk-tools sk-asking"
        onSubmit={(e) => {
          e.preventDefault();
          void put(form);
        }}
        onKeyDown={(e) => {
          if (e.key !== "Escape") return;
          e.preventDefault();
          e.stopPropagation();
          back();
        }}
      >
        <label className="sk-find sk-long">
          <input autoFocus aria-label="Why" value={why} maxLength={500} placeholder={`Why, for whoever approves it in ${form.to.name}`} onChange={(e) => setWhy(e.target.value)} />
        </label>
        <button className="sk-button sk-outline" disabled={busy}>
          Ask to copy {form.keys}
        </button>
        <button type="button" className="sk-button" onClick={back}>
          Cancel
        </button>
      </form>
    );

  /** Where any of them is missing that can be copied there, and how many. */
  const goes = of.mine.flatMap((e) => {
    const n = list.filter((s) => s.cells[e.slug] === null && donor(s, e)).length;
    return n ? [{ e, n }] : [];
  });
  const none = !list.length;
  return (
    <div ref={bar} className="sk-tools sk-picked" role="toolbar" aria-label="For the ones you picked">
      <b aria-live="polite">{none ? "Pick some" : `${list.length} picked`}</b>
      {of.mine.length > 0 && (
        <>
          {of.envs.length > 1 && (
            <Menu>
              <MenuTrigger className="sk-button" data-asks="copy" disabled={!goes.length || busy} title={!none && !goes.length ? "Nothing's missing that you can copy" : undefined}>
                <CopyPlus />
                Copy to
              </MenuTrigger>
              <MenuPopup>
                {goes.map(({ e, n }) => (
                  <MenuItem key={e.slug} onClick={() => void copy(e)}>
                    {e.name}
                    <small className="ml-auto pl-6 text-[12px] text-muted">{n} missing</small>
                  </MenuItem>
                ))}
              </MenuPopup>
            </Menu>
          )}
          {/* Which names are taken where they'd go has to be known. */}
          {can.manage && !of.half && (
            <button className="sk-button" data-asks="move" disabled={none || busy} onClick={() => ask("move")}>
              <Folder />
              Move
            </button>
          )}
          <button className="sk-button" data-asks="tag" disabled={none || busy} onClick={() => ask("tag")}>
            <Tag />
            Tag
          </button>
        </>
      )}
      <Menu>
        <MenuTrigger className="sk-button sk-icon" aria-label="More for the ones you picked" disabled={none || busy}>
          <Ellipsis />
        </MenuTrigger>
        <MenuPopup>
          {of.envs.some((e) => of.opens(e.slug)) && (
            <MenuSub>
              <MenuSubTrigger>Download as .env</MenuSubTrigger>
              <MenuSubPopup>
                {of.envs
                  .filter((e) => of.opens(e.slug))
                  .map((e) => (
                    <MenuItem key={e.slug} disabled={e.reveal_approval || !list.some((s) => s.cells[e.slug])} onClick={() => void download(e)}>
                      {e.name}
                      {e.reveal_approval && <small className="ml-auto pl-6 text-[12px] text-muted">One at a time</small>}
                    </MenuItem>
                  ))}
              </MenuSubPopup>
            </MenuSub>
          )}
          <MenuItem onClick={() => void copyOrSay(list.map((s) => s.key).join("\n")).then((ok) => ok && showNotice({ text: `Copied ${many(list.length, "name")}` }))}>Copy the names</MenuItem>
          {of.envs.length > 1 && <MenuItem onClick={() => go({ place: "compare", only: list.map((s) => s.id).join() })}>Compare environments</MenuItem>}
          {can.manage && (
            <>
              <MenuSeparator />
              <MenuItem variant="destructive" onClick={() => void remove()}>
                Delete
              </MenuItem>
            </>
          )}
        </MenuPopup>
      </Menu>
      <button className="sk-button sk-icon sk-end" title="Done (Esc)" aria-label="Done picking" onClick={clear}>
        <X />
      </button>
    </div>
  );
}
