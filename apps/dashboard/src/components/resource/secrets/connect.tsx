import { useDeferredValue, useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { ArrowLeft, ExternalLink, Search, X } from "lucide-react";
import { useInstallLine } from "@/lib/install-line";
import { useKnown } from "@/lib/known";
import { sourceOf } from "@/lib/own-stars";
import { callQuiet, ROLL_API, type Info } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import type { PageProps } from "../page";
import { AskAdmins } from "../people";
import { Choice, Pick as Choose } from "../settings";
import { CopyText } from "../values";
import { useFolder, type Project } from "./data";
import { LetIn, NewKey, reaches, useIdentities, type Letting } from "./let-in";
import { MarkOf } from "./marks";
import { signs } from "./signs";
import { blank, find, groups, outOfReach, reacher, ways, type At, type Step, type Way } from "./ways";

/** Every way to get them where they're needed, and what to do for the one that's picked. */
export function Connect({ of, project, can }: Omit<PageProps, "card"> & { of: Project }) {
  const { asked, go } = usePageAddress();
  const [query, setQuery] = useState("");
  const typed = useDeferredValue(query);
  const found = useMemo(() => find(typed), [typed]);
  const list = useRef<HTMLElement>(null);
  const steps = useRef<HTMLDivElement>(null);
  const picked = ways.find((w) => w.id === asked.item);
  const way = picked ?? ways[0];
  const show = (id: string) => go({ item: id, who: null }, !!asked.item);
  useEffect(() => {
    steps.current?.scrollTo({ top: 0 });
    list.current?.querySelector("[aria-current]")?.scrollIntoView({ block: "nearest" });
  }, [way.id]);
  const move = (e: KeyboardEvent) => {
    const step = { ArrowDown: 1, ArrowUp: -1 }[e.key];
    if (!step) return;
    e.preventDefault();
    const all = [...e.currentTarget.querySelectorAll<HTMLElement>("input, section > button")];
    all[all.indexOf(document.activeElement as HTMLElement) + step]?.focus();
  };
  return (
    <div className="sk-connect" data-picked={picked ? "" : undefined}>
      <nav ref={list} onKeyDown={move} aria-label="Where they're needed">
        <label className="sk-find">
          <Search />
          <input
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && found[0]) show(found[0].id);
              if (e.key !== "Escape" || !query) return;
              e.preventDefault();
              e.stopPropagation();
              setQuery("");
            }}
            placeholder="Find"
            aria-label="Find where they're needed"
            autoComplete="off"
            spellCheck={false}
          />
          {query && (
            <button type="button" aria-label="Clear" onClick={() => setQuery("")}>
              <X />
            </button>
          )}
        </label>
        {groups.map((g) => {
          const of = found.filter((w) => w.group === g);
          return (
            of.length > 0 && (
              <section key={g}>
                <h2>{g}</h2>
                {of.map((w) => (
                  <button key={w.id} aria-current={w === way || undefined} onClick={() => show(w.id)}>
                    <MarkOf mark={w.mark} />
                    {w.name}
                  </button>
                ))}
              </section>
            )
          );
        })}
        {can.manage && !query && (
          <button className="sk-link" onClick={() => go({ place: "machines" })}>
            What's let in now
          </button>
        )}
        {!found.length && (
          <p className="sk-note">
            Nothing by that name.{" "}
            <button className="sk-link" onClick={() => (setQuery(""), show("ci"))}>
              Use a key
            </button>
          </p>
        )}
      </nav>
      <div className="sk-steps" ref={steps}>
        <Steps key={way.id} way={way} of={of} project={project} can={can} back={() => go({ item: null, who: null })} />
      </div>
    </div>
  );
}

function Steps({ way, of, project, can, back }: Omit<PageProps, "card"> & { way: Way; of: Project; back: () => void }) {
  const { asked, go } = usePageAddress();
  const install = useInstallLine();
  // Never production by itself: that one is chosen.
  const usual = of.envs.find((e) => !e.protected);
  const env = (of.envs.find((e) => e.slug === asked.env) ?? usual ?? of.envs[0])?.slug;
  const path = of.folders.find((f) => f === "/" + asked.folder) ?? "/";
  useFolder(of, path);
  const sign = useMemo(() => way.steps(blank).find((s) => s.sign)?.sign, [way]);
  const kind = sign && sign !== "token" && sign !== "scan" ? signs[sign] : undefined;
  const all = useIdentities(project.id, can.manage && !!kind);
  const { value: running } = useKnown<string | null>(way.id === "github" ? "/v1/info#commit" : null, { read: async () => (await callQuiet<Info>("/v1/info")).commit ?? null });
  if (!env) return null;
  const fit = kind ? (all.value ?? []).filter((i) => kind.mine(i) && reaches(i, env, path)) : [];
  const one = fit.find((i) => i.id === asked.who) ?? fit[0];
  const here = of.secrets.filter((s) => s.path === path && s.cells[env]);
  const at: At = {
    api: ROLL_API,
    // A key or a machine may only read secrets: it can't look a project up by its name.
    project: sign ? project.id : project.name,
    env,
    path,
    who: one,
    key: (here.find((s) => s.key === "DATABASE_URL") ?? here[0])?.key ?? "DATABASE_URL",
    install,
    windows: `irm ${install.match(/https?:\/\/[^/\s]+/)?.[0]}/install.ps1 | iex`,
    commit: running,
  };
  const letting: Letting = { of, project, can, env, path };
  return (
    <article>
      <header>
        <button className="sk-button sk-icon sk-back" aria-label="All of them" title="All of them" onClick={back}>
          <ArrowLeft />
        </button>
        <MarkOf mark={way.mark} size={24} />
        <h1>{way.name}</h1>
        {of.folders.length > 0 && <Choose label="Folder" value={path} options={[["/", "Not in a folder"], ...of.folders.map((f) => [f, f.slice(1)] as const)]} onChange={(f) => go({ folder: f === "/" ? null : f.slice(1) }, true)} />}
        <Choose label="Environment" value={env} options={of.envs.map((e) => [e.slug, e.name] as const)} onChange={(e) => go({ env: e }, true)} />
      </header>
      {outOfReach(way, ROLL_API) && <p className="sk-unreached">Only this computer can reach this roll, at {ROLL_API.replace(/^https?:\/\//, "")}. It needs an address that {reacher(way)} can reach first.</p>}
      {way.group === "Your computer" && !of.opens(env) && (
        <p className="sk-unreached">
          You can't see {of.envs.find((e) => e.slug === env)?.name}'s values, so they don't come to your computer either. <AskAdmins environment={of.envs.find((e) => e.slug === env)} />
        </p>
      )}
      <ol>
        {way.steps(at).map((s, i) => (
          <li key={i}>
            <Say step={s} />
            {s.sign === "token" || s.sign === "scan" ? <NewKey key={env + path} at={letting} scan={s.sign === "scan"} called={way.id === "ci" ? "CI" : way.name} /> : s.sign && <LetIn sign={s.sign} at={letting} who={one} pick={(i) => go({ who: i.id }, true)} />}
          </li>
        ))}
      </ol>
    </article>
  );
}

export function Code({ children }: { children: string }) {
  return (
    <div className="sk-code">
      <pre>{children}</pre>
      <CopyText text={children} />
    </div>
  );
}

function Say({ step: { say, code, source, note } }: { step: Step }) {
  const several = typeof code === "object" ? code : undefined;
  const [name, pick] = useState(() => (several && /Win/.test(navigator.userAgent) ? several.find(([n]) => n === "Windows")?.[0] : undefined) ?? several?.[0][0] ?? "");
  const text = several ? (several.find(([n]) => n === name) ?? several[0])[1] : (code as string | undefined);
  return (
    <>
      <div className="sk-say">
        <h3>{say}</h3>
        {several && several.length > 1 && <Choice label={say} value={name} options={several.map(([n]) => [n, n] as const)} onChange={pick} />}
      </div>
      {text && <Code>{text}</Code>}
      {note && <p className="sk-note">{note}</p>}
      {source && (
        <a className="sk-link" href={sourceOf(source)} target="_blank" rel="noreferrer">
          Not published yet, install it from roll's repository
          <ExternalLink />
        </a>
      )}
    </>
  );
}
