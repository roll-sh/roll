import { useEffect, useState } from "react";
import { X } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { usePeople } from "@/components/secrets/people";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import type { Suggestion } from "@/lib/secrets-api";
import { usePageAddress } from "../address";
import type { PageProps } from "../page";
import { AskAdmins } from "../people";
import { CopyText, useNamed } from "../values";
import { certOf, useCame } from "./came";
import { AskLine, forYou, waiting } from "./asks";
import { idOf, linkedNow, useApi, useSuggestions, versionOf, type Project } from "./data";
import { replaces } from "./round";
import { wordFor } from "./where";
import { useAbout } from "./raw";
import { listed, many, saying, type Trouble } from "./words";
import { useWrite } from "./write";

/** Findings about one of the names in the list; the rest are about an environment, a sync, a certificate. */
const named = (of: Project, t: Trouble) => !!t.key && (t.issue === "missing" || (of.half && of.look(t.path) === undefined) || of.secrets.some((s) => s.id === idOf(t.path, t.key)));

/** Beside the list while nothing's opened: what needs somebody, what one click links, how code gets them. */
export function Side({ of, project, can, pick }: Pick<PageProps, "project" | "can"> & { of: Project; pick: (id: string, env?: string) => void }) {
  return (
    <div className="sk-rest">
      <Asks of={of} project={project} />
      <ToFix of={of} project={project} can={can} pick={pick} />
      {can.manage && !of.reads && <Unlinked of={of} project={project} />}
      {of.envs.some((e) => of.opens(e.slug)) && <Yours of={of} />}
    </div>
  );
}

/** Only while something waits for somebody. */
function Asks({ of, project }: Pick<Parameters<typeof Side>[0], "of" | "project">) {
  const { go } = usePageAddress();
  const live = (of.asks.value ?? []).filter(waiting).sort((a, b) => Number(forYou(b)) - Number(forYou(a)));
  if (!live.length) return null;
  return (
    <section className="sk-urgent">
      <h2>
        Approvals <small>{live.length}</small>
      </h2>
      {live.slice(0, 3).map((a) => (
        <AskLine key={a.env + a.id} of={of} project={project.id} a={a} pick={(ask) => go({ ask })} />
      ))}
      {live.length > 3 && (
        <button className="sk-button sk-more" onClick={() => go({ place: "approvals" })}>
          {live.length - 3} more
        </button>
      )}
    </section>
  );
}

function ToFix({ of, project, can, pick }: Parameters<typeof Side>[0]) {
  const api = useApi(project.id);
  const { go } = usePageAddress();
  const [all, setAll] = useState(false);
  const [later, setLater] = useState(false);
  const [busy, setBusy] = useState("");
  const { write } = useWrite(project.id, of);
  const { dir } = usePeople();
  const aboutIt = useAbout(project.id, of);
  const nameOf = (slug: string) => of.envs.find((e) => e.slug === slug)?.name ?? slug;
  const { bad, rest } = of;
  if (of.health.error && !of.health.value) return <p className="sk-quiet">Couldn't check these secrets. This page tries again by itself.</p>;
  if (!bad.length && !rest.length) return null;
  const most = bad.length > 5 ? 4 : 5;
  const first = all ? bad : bad.slice(0, most);

  const idFor = (t: Trouble) => t.issue + t.envs.join() + t.path + t.key;
  const run = (t: Trouble, what: () => Promise<unknown>, done: Parameters<typeof showNotice>[0], failed: string) => {
    setBusy(idFor(t));
    void what()
      .then(() => (showNotice(done), of.changed()), (e) => noticeFailed(failed, e))
      .finally(() => setBusy(""));
  };
  const help = (t: Trouble): [string, () => void] | undefined => {
    if (t.issue === "production_unprotected") {
      const env = t.envs[0];
      return can.manage
        ? ["Protect", () => run(t, () => api.policy(env, { protected: true, approvals: 0 }), { text: `${nameOf(env)} is protected`, action: { label: "Undo", run: () => void api.policy(env, { protected: false }).then(of.changed, (e) => noticeFailed("Couldn't undo it", e)) } }, `Couldn't protect ${nameOf(env)}`)]
        : undefined;
    }
    if (t.other) {
      const { adopt, name, go: to, does = "Look" } = t.other;
      if (!can.manage) return undefined;
      if (adopt) return ["Make it yours", () => run(t, () => toDo(`Make ${name} yours`, () => api.adopt(adopt, t.key)), { text: `${name} is yours now, and works as long as you may do what it does` }, `Couldn't make ${name} yours`)];
      return to && [does, () => go({ add: null, ask: null, item: null, everywhere: null, ...to })];
    }
    if (t.sync) return ["Look", () => go({ place: "syncs", item: t.key })];
    if (t.source) return ["Look", () => go({ place: "sources", item: t.key })];
    if (t.cert) return ["Look", () => go({ place: "keys", item: t.cert!.item })];
    if (!named(of, t)) return undefined;
    const id = idOf(t.path, t.key);
    // There's nothing to change yet: whoever opens it sees whether it's still needed.
    if (["unread", "unreferenced", "public", "decoy_used"].includes(t.issue)) return ["Look", () => pick(id)];
    const env = t.envs.find(of.may);
    if (!env) return undefined;
    const cell = of.secrets.find((s) => s.id === id)?.cells[env];
    const link = cell?.link;
    if (t.issue === "link_lapsed") return can.manage ? ["Look", () => pick(id, env)] : undefined;
    if (t.issue === "unplaced") return can.manage ? ["Look", () => pick(id)] : undefined;
    if (t.issue === "revoke_failing") return ["Look", () => go({ place: "rotation", item: id, env })];
    if (t.issue === "rotation_failing" && link?.kind === "public_cert") return ["Look", () => go({ place: "keys", item: link.ref })];
    if (t.issue === "rotation_failing") return ["Look", () => go({ place: "rotation", item: id, env })];
    if (t.issue === "missing") return ["Add", () => pick(id, env)];
    if (t.issue === "leaked" && t.first.leak?.rotatable)
      return [
        "Rotate",
        () =>
          void confirmAction(`Rotate ${t.key} in ${nameOf(env)}? roll makes a new one, and what runs with it reads that. The leaked one stops working.`, { action: "Rotate", danger: false, word: wordFor(of.envs.filter((e) => e.slug === env), t.key) }).then((yes) => {
            if (yes) run(t, () => toDo(`Rotate ${t.key} in ${nameOf(env)}`, () => api.rotate(env, t.key, t.path)), { text: `${t.key} in ${nameOf(env)} was rotated` }, `Couldn't rotate ${t.key}`);
          }),
      ];
    if (t.issue === "leaked") return ["Replace", () => go({ item: id, everywhere: t.key, add: null, ask: null, folder: null })];
    if (["expired", "exposed", "weak", "expiring", "stale"].includes(t.issue)) return ["Change", () => pick(id, env)];
    return undefined;
  };

  /** Its new value was asked for and isn't in yet. */
  const coming = (t: Trouble) => {
    const c = t.issue === "leaked" ? (of.asks.value ?? []).find((a) => a.change && replaces(a.change) === t.key && t.envs.includes(a.env) && a.change.items[0].path === t.path)?.change : undefined;
    return c && ({ open: "Leaked. Its new value waits for approval", approved: "Leaked. Its new value is approved, but not applied yet", rejected: "Leaked. Its new value was turned down" } as Record<string, string>)[c.state];
  };
  const row = (t: Trouble) => {
    const [word, act]: [string?, (() => void)?] = coming(t) && can.anywhere.change ? ["Look", () => go({ item: idOf(t.path, t.key), everywhere: t.key, add: null, ask: null, folder: null })] : (help(t) ?? []);
    const text = t.sync ? `${t.sync.says}, in ${nameOf(t.envs[0])}` : (t.other?.says ?? coming(t) ?? t.source ?? t.cert?.says ?? saying(t, nameOf, aboutIt));
    const what = t.issue === "production_unprotected" ? <b>{nameOf(t.envs[0])} isn't protected</b> : t.sync ? <b>{t.sync.name}</b> : t.other ? <b title={t.other.name}>{(t.other.person && dir?.people.get(t.other.person)?.name) || t.other.name}</b> : t.source || t.cert ? <b>{t.key}</b> : <code title={t.key}>{t.key || nameOf(t.envs[0])}</code>;
    return (
      <div className="sk-fix" key={idFor(t)} data-bad={bad.includes(t) || undefined}>
        <i />
        <div>
          {named(of, t) && t.issue !== "missing" ? <button onClick={() => pick(idOf(t.path, t.key))}>{what}</button> : what}
          <p>{text}</p>
        </div>
        {act && (
          <button className="sk-button sk-outline" disabled={busy === idFor(t)} onClick={act}>
            {word}
          </button>
        )}
      </div>
    );
  };
  // Right under the ones it's about, and once: what can wait says it only when nothing above has.
  const asks = (list: readonly Trouble[]) => {
    const not = list.filter((t) => !help(t) && t.issue !== "syncs_faked");
    if (!not.length) return null;
    return (
      <p className="sk-quiet">
        {list.every((t) => !help(t)) ? "An admin can do that. " : "An admin can do the others. "}
        <AskAdmins environment={{ name: not[0].envs[0] ?? "" }} />
      </p>
    );
  };
  // What's counted is what's listed under it, here, in the header and on the canvas. What can wait is counted by itself.
  return (
    <section className="sk-urgent">
      {bad.length > 0 && (
        <h2>
          To fix <small>{bad.length}</small>
        </h2>
      )}
      {first.map(row)}
      {bad.length > most && (
        <button className="sk-button sk-more" aria-expanded={all} onClick={() => setAll(!all)}>
          {all ? "Show less" : `${bad.length - most} more`}
        </button>
      )}
      {asks(first)}
      {rest.length > 0 && (
        <button className="sk-button sk-more" aria-expanded={later} onClick={() => setLater(!later)}>
          {later ? "Hide what can wait" : `${many(rest.length, "thing")} can wait`}
        </button>
      )}
      {later && rest.map(row)}
      {later && !asks(first) && asks(rest)}
    </section>
  );
}

/** What's on the canvas and no secret names yet: one click, and it's in every environment it's missing from. A certificate says what it's for first, where it is. */
export function Unlinked({ of, project, title = "Not linked yet" }: { of: Project; project: PageProps["project"]; title?: string }) {
  const { write } = useWrite(project.id, of);
  const list = useSuggestions(project.id, true);
  const name = useNamed();
  const came = useCame(project.id, of.secrets);
  const { go } = usePageAddress();
  const [busy, setBusy] = useState("");
  const [hidden, hide] = useState<readonly string[]>([]);
  const nameOf = (slug: string) => of.envs.find((e) => e.slug === slug)?.name ?? slug;
  // Only offered where none of its names is taken: one that was linked somewhere else on this page is gone at once.
  const taken = new Set(of.secrets.filter((x) => x.path === "/").flatMap((x) => Object.keys(x.cells).filter((env) => x.cells[env]).map((env) => `${env}/${x.key}`)));
  const rows = (list.value ?? [])
    .filter((s) => !hidden.includes(s.kind + s.ref))
    .map((s) => ({ ...s, environments: s.environments.filter((env) => !s.links.some((l) => taken.has(`${env}/${l.key}`))) }))
    .filter((s) => s.environments.length > 0);
  const names = [...taken].sort().join();
  const [seen, see] = useState(names);
  useEffect(() => {
    if (names === seen) return;
    see(names);
    void list.again();
  }, [names, seen, list]);
  if (!rows.length) return null;

  const link = async (s: Suggestion) => {
    const called = s.name ?? name(s);
    setBusy(s.kind + s.ref);
    // It's only offered where none of these names is taken, and 0 keeps it that way if somebody was faster.
    const ops = s.links.map((l) => ({ op: "set" as const, key: l.key, link: { kind: s.kind, ref: s.ref, field: l.field, mode: l.mode }, if_version: 0 }));
    if (await write(s.environments.map((env) => ({ env, path: "/", ops })), { done: `Linked ${called}`, failed: `Couldn't link ${called}`, message: `linked ${called}`, undone: () => void list.again() })) linkedNow(project.id, s);
    setBusy("");
    void list.again();
  };

  return (
    <section>
      <h2>{title}</h2>
      {rows.map((s) => (
        <div className="sk-offer" key={s.kind + s.ref}>
          {came.mark(s, 22)}
          <div>
            <b>{s.name ?? name(s)}</b>
            <p title={`As ${listed(s.links.map((l) => l.key))} in ${listed(s.environments.map(nameOf))}`}>{s.links.length > 2 ? `${s.links[0].key} and ${s.links.length - 1} more` : listed(s.links.map((l) => l.key))}</p>
          </div>
          <button className="sk-button sk-icon" aria-label={`Not now: ${s.name ?? name(s)}`} title="Not now" onClick={() => hide([...hidden, s.kind + s.ref])}>
            <X />
          </button>
          <button className="sk-button sk-outline" disabled={!!busy} onClick={() => (certOf(s.kind) ? go({ place: "keys", item: s.ref }) : void link(s))}>
            {busy === s.kind + s.ref ? "Linking…" : s.environments.length < of.envs.length ? `Link in ${s.environments.length === 1 ? nameOf(s.environments[0]) : s.environments.length}` : "Link"}
          </button>
        </div>
      ))}
    </section>
  );
}

function Yours({ of }: { of: Project }) {
  const { asked } = usePageAddress();
  // It's copied into a terminal, and anybody can write an address: only an environment that's here gets in.
  const env = of.envs.find((e) => e.slug === asked.env)?.slug;
  const line = `roll run ${env ? `-e ${env} ` : ""}-- npm start`;
  return (
    <section>
      <h2>On your machine</h2>
      <div className="sk-line">
        <code>{line}</code>
        <CopyText text={line} />
      </div>
    </section>
  );
}
