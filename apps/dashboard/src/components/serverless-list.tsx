import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import { Plus, Search } from "lucide-react";
import { useNavigate } from "@tanstack/react-router";
import { AppShell } from "@/components/app-shell";
import { errorText, inWords } from "@/lib/error-text";
import { useKnown } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";
import { notOpen } from "@/lib/not-open";
import { api, call, formatBytes } from "@/lib/roll-api";
import { makeDatabase, type ServerlessDb } from "@/lib/serverless-api";
import { serverlessApi, serverlessPath, type ServerlessKind } from "@/lib/serverless-databases";
import { agoMs, momentMs } from "@/lib/time";
import { keepUp, useWorkspace } from "@/lib/workspace-store";
import { Link } from "./link";
import { LoadFailed } from "./loading";
import { cardHref, openHref } from "./resource/address";
import { btn, Connecting, input, primary } from "./ui";

const NAME: Record<ServerlessKind, string> = { sqlite: "SQLite", mysql: "MySQL" };
type Listed = { rows: readonly ServerlessDb[]; next: string | null };

/** `/dashboard/sqlite` and `/dashboard/mysql`: every database this person sees, a page at a time, and the deleted ones that can still be brought back. */
export function ServerlessList({ kind }: { kind: ServerlessKind }) {
  const name = NAME[kind];
  const info = useKnown("/v1/info", { read: api.info });
  const runs = info.value ? info.value.products.includes(kind) : undefined;
  return (
    <AppShell crumb={`${name} databases`}>
      {runs === false ? (
        <p className="mx-auto max-w-md py-20 text-center text-[13px] text-muted">This roll doesn&apos;t run {name}.</p>
      ) : runs === undefined && !info.error ? (
        <Connecting label="Loading databases" />
      ) : (
        <Databases key={kind} kind={kind} />
      )}
    </AppShell>
  );
}

function Databases({ kind }: { kind: ServerlessKind }) {
  const [typed, type] = useState("");
  const [q, ask] = useState("");
  const [deleted, show] = useState(false);
  const [list, set] = useState<Listed>();
  const [failed, fail] = useState<unknown>();
  const [more, setMore] = useState(false);
  const [busy, setBusy] = useState("");
  const { projects } = useWorkspace();
  const turn = useRef(0);
  useEffect(() => {
    const id = setTimeout(() => ask(typed.trim()), 250);
    return () => clearTimeout(id);
  }, [typed]);
  const read = useCallback(
    async (after?: string) => {
      const mine = ++turn.current;
      try {
        const { page, next } = await serverlessApi.page(kind, { q, deleted, after, limit: 100 });
        if (mine !== turn.current) return;
        set((was) => ({ rows: after ? [...(was?.rows ?? []), ...page] : page, next }));
        fail(undefined);
      } catch (e) {
        if (mine === turn.current) fail(e);
      }
    },
    [kind, q, deleted],
  );
  useEffect(() => {
    set(undefined);
    void read();
    return () => void turn.current++;
  }, [read]);
  const back = async (d: ServerlessDb) => {
    setBusy(d.id);
    try {
      await call("POST", `${serverlessPath(kind, d.id)}/undelete`);
      showNotice({ text: `${d.name} is back` });
      await Promise.all([read(), keepUp()]);
    } catch (e) {
      noticeFailed(`Couldn't bring ${d.name} back`, e);
    }
    setBusy("");
  };
  const homeOf = (d: ServerlessDb) => projects.find((p) => p.resources.some((r) => r.kind === kind && (r.ref === d.id || r.ref === d.parent_id)));
  const tab = (on: boolean, says: string) => (
    <button key={says} type="button" aria-pressed={deleted === on} onClick={() => show(on)} className={`h-8 rounded-lg px-3 text-[13px] transition-colors ${deleted === on ? "bg-fg/[0.08] text-fg" : "text-muted hover:text-fg"}`}>
      {says}
    </button>
  );
  return (
    <div className="mx-auto w-full max-w-4xl">
      <div className="flex flex-wrap items-center gap-2">
        <div className="mr-auto flex gap-0.5 sm:mr-0" role="group" aria-label="Which">
          {tab(false, "All")}
          {tab(true, "Deleted")}
        </div>
        <label className={`flex h-8 min-w-0 flex-1 basis-full items-center gap-2 max-sm:order-last sm:ml-auto sm:max-w-64 sm:basis-0 ${input}`}>
          <Search className="size-3.5 shrink-0 text-muted" strokeWidth={1.5} />
          <input aria-label="Find a database" placeholder="Name or id" value={typed} onChange={(e) => type(e.target.value)} spellCheck={false} autoComplete="off" className="min-w-0 flex-1 outline-none placeholder:text-subtle" />
        </label>
        <New kind={kind} />
      </div>
      {failed ? (
        notOpen(failed) ? (
          <p className="py-16 text-center text-[13px] text-muted">For now only the people who run this roll can see these.</p>
        ) : (
          <LoadFailed className="mt-6" what="Databases" error={inWords(errorText(failed))} onRetry={() => void read()} />
        )
      ) : !list ? (
        <Connecting label="Loading databases" />
      ) : !list.rows.length ? (
        <p className="py-16 text-center text-[13px] text-muted">{q ? "None has that name or id" : deleted ? "Nothing to bring back. A deleted database stays here for some days." : "No databases yet"}</p>
      ) : (
        <ul className="mt-4 divide-y divide-line border-y border-line text-[13px]">
          {list.rows.map((d) => {
            const project = homeOf(d);
            const card = `${kind}:${d.id}`;
            return (
              <li key={d.id} className="flex min-h-14 flex-wrap items-center gap-x-5 gap-y-1 py-2.5">
                <span className="min-w-0 flex-1 basis-52">
                  {deleted ? (
                    <span className="block truncate font-medium">{d.name}</span>
                  ) : (
                    <Link href={project && !d.parent_id ? cardHref(project.id, card) : openHref(card)} className="block truncate font-medium hover:underline">
                      {d.name}
                    </Link>
                  )}
                  <span className="block truncate font-mono text-[12px] text-subtle">{d.id}</span>
                </span>
                <span className="text-muted sm:w-40">{deleted ? d.purge_ms && `Gone for good ${momentMs(d.purge_ms)}` : (project?.name ?? "")}</span>
                <span className="text-muted tabular-nums sm:w-20 sm:text-right">{formatBytes(d.size_bytes)}</span>
                {deleted ? (
                  <button type="button" className={btn} disabled={!!busy} onClick={() => void back(d)}>
                    {busy === d.id ? "One moment" : "Bring it back"}
                  </button>
                ) : (
                  <span className="text-muted sm:w-28 sm:text-right">{d.last_used_ms ? `Used ${agoMs(d.last_used_ms)}` : "Not used yet"}</span>
                )}
              </li>
            );
          })}
        </ul>
      )}
      {list?.next && !failed && (
        <button
          type="button"
          className={`${btn} mt-4`}
          disabled={more}
          onClick={() => {
            setMore(true);
            void read(list.next!).finally(() => setMore(false));
          }}
        >
          {more ? "One moment" : "Show more"}
        </button>
      )}
    </div>
  );
}

/** Made from a name, in no project. On a canvas it's Add. */
function New({ kind }: { kind: ServerlessKind }) {
  const navigate = useNavigate();
  const [open, show] = useState(false);
  const [name, call] = useState("");
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  if (!open)
    return (
      <button type="button" className={primary} onClick={() => show(true)}>
        <Plus className="size-3.5" strokeWidth={1.5} />
        New database
      </button>
    );
  const make = async (e: FormEvent) => {
    e.preventDefault();
    if (!name || busy) return;
    work(true);
    say("");
    try {
      const made = await makeDatabase(kind, name);
      await navigate({ href: openHref(`${kind}:${made.id}`) });
    } catch (e) {
      say(inWords(errorText(e)));
      work(false);
    }
  };
  return (
    <form onSubmit={make} className="flex flex-wrap items-center gap-2" onKeyDown={(e) => e.key === "Escape" && !busy && show(false)}>
      <input autoFocus aria-label="Name" aria-invalid={!!wrong} aria-describedby={wrong ? "new-database-wrong" : undefined} placeholder="Name" value={name} maxLength={63} spellCheck={false} autoComplete="off" onChange={(e) => call(e.target.value.replace(/[^A-Za-z0-9_-]+/g, "-"))} className={`h-8 w-44 ${input}`} />
      <button type="submit" className={primary} disabled={!name || busy}>
        {busy ? "Making it" : "Create"}
      </button>
      {wrong && (
        <p id="new-database-wrong" role="alert" className="basis-full text-[12px] text-danger">
          {wrong}
        </p>
      )}
    </form>
  );
}
