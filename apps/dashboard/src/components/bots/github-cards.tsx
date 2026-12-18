import { GitBranchPlus, Lock, Search } from "lucide-react";
import { useEffect, useRef, useState, type CSSProperties } from "react";
import { useDismiss, walkArrows } from "@/components/menu-keys";
import type { GithubRepoChoice } from "@/lib/code-api";
import type { BotRequest, GithubCard } from "@/lib/bots-api";
import { ImportProgress } from "./import-progress";
import { leaveFor } from "@/lib/github-trip";
import { errorText } from "@/lib/error-text";
import { Busy } from "./session-parts";
import { submitAnswer, type Answering } from "./request-answer";

/**
 * A bot's cards about its person's GitHub sign-in (docs/code/bots.md §4.6, §8.7): Connect GitHub (the
 * person's own browser trip; coming back answers the card and wakes the bot), Import, one yes that
 * imports the repository and gives the bot access, then follows the import live, and Pick, where the
 * person chooses one of their own repositories for an org's bot, which never sees the list.
 */

type Carded = BotRequest & { github: GithubCard };
const card = "pop-in ml-9 rounded-xl border border-line bg-fg/[0.02] px-3.5 py-2.5";
const rising = { "--pop-from": "4px" } as CSSProperties;
const button = "inline-flex h-7 items-center rounded-lg px-2.5 text-[12.5px] font-medium transition outline-none focus-visible:ring-2 focus-visible:ring-accent/70 disabled:opacity-50 max-sm:min-h-9";
const quiet = `${button} border border-line text-fg/85 hover:border-line-2 hover:text-fg`;
const solid = `${button} bg-fg text-bg hover:opacity-90`;

/** Connect GitHub (or install roll's app on it): the trip comes back to this chat and the bot carries on. */
export function useGithubTrip(r: Carded) {
  const [leaving, setLeaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const install = r.github.action === "install";
  const go = async () => {
    setLeaving(true);
    setError(null);
    try {
      const { codeApi } = await import("@/lib/code-api");
      const back = `${window.location.pathname}${window.location.search}`;
      const { url } = await (install ? codeApi.githubInstall : codeApi.githubAuthorize)(r.github.owner, back, r.id);
      leaveFor(url);
    } catch (e) {
      setError(errorText(e));
      setLeaving(false);
    }
  };
  return { leaving, error, install, go };
}

/** The trip's button alone, for Needs you. */
export function ConnectGithubButton({ request: r }: { request: Carded }) {
  const t = useGithubTrip(r);
  return (
    <>
      <button type="button" disabled={t.leaving} onClick={() => void t.go()} className={solid}>
        {t.leaving ? <Busy on>Opening GitHub</Busy> : t.install ? "Install on GitHub" : "Connect GitHub"}
      </button>
      {t.error && <span role="alert" className="text-[12px] text-danger">{t.error}</span>}
    </>
  );
}

export function GithubConnectCard({ request: r, handle, answering: x }: { request: Carded; handle: string; answering: Answering }) {
  const { leaving, error, install, go } = useGithubTrip(r);
  const done = r.options.find((o) => o.id === "done");
  const no = r.options.find((o) => o.id === "decline");
  const line = install ? `Install roll on GitHub so @${handle} can reach ${r.github.repo ?? "the repository"}` : r.github.reason === "expired" ? `Your GitHub sign-in ran out. Connect it again so @${handle} can carry on` : `Connect GitHub so @${handle} can import your repositories`;
  return (
    <div role="group" aria-label={`@${handle} asks: ${line}`} style={rising} className={card}>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
        <p className="flex min-w-0 flex-1 basis-60 items-baseline gap-2 text-[13.5px] text-fg/90">
          <GitBranchPlus aria-hidden strokeWidth={1.5} className="size-3.5 shrink-0 translate-y-[2px] text-subtle" />
          <span className="min-w-0 text-pretty">{line}</span>
        </p>
        <div className="ml-auto flex shrink-0 items-center gap-1.5">
          {no && (
            <button type="button" disabled={x.busy !== null || leaving} onClick={() => void x.answer(no.id, no.label)} className={quiet}>
              {no.label}
            </button>
          )}
          <button type="button" disabled={leaving || x.busy !== null} onClick={() => void go()} className={solid}>
            {leaving ? <Busy on>Opening GitHub</Busy> : install ? "Install on GitHub" : "Connect GitHub"}
          </button>
        </div>
      </div>
      {done && (
        <p className="mt-1 pl-[22px] text-[12px] text-subtle">
          Signed in another way?{" "}
          <button type="button" disabled={x.busy !== null} onClick={() => void x.answer(done.id, done.label)} className="text-muted underline-offset-2 hover:text-fg hover:underline">
            {done.label}
          </button>
        </p>
      )}
      {(error ?? x.error) && (
        <p role="alert" className="mt-1.5 pl-[22px] text-[12px] text-danger">
          {error ?? x.error}
        </p>
      )}
    </div>
  );
}

/** Import this repository and give the bot access: the server's one line, Import and Decline. */
export function GithubImportCard({ request: r, handle, answering: x }: { request: Carded; handle: string; answering: Answering }) {
  const yes = r.options.find((o) => o.id === "approve");
  const no = r.options.find((o) => o.id === "decline");
  return (
    <div role="group" aria-label={`@${handle} asks: ${r.title}`} style={rising} className={card}>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
        <p className="flex min-w-0 flex-1 basis-60 items-baseline gap-2 text-[13.5px] text-fg/90">
          <GitBranchPlus aria-hidden strokeWidth={1.5} className="size-3.5 shrink-0 translate-y-[2px] text-subtle" />
          <span className="min-w-0 text-pretty wrap-anywhere">
            {r.title}
            {r.github.visibility === "public" && <span className="ml-1.5 rounded border border-line px-1 py-px text-[11px] text-muted">Public: anyone can read it</span>}
          </span>
        </p>
        <div className="ml-auto flex shrink-0 items-center gap-1.5">
          {no && (
            <button type="button" disabled={x.busy !== null} onClick={() => void x.answer(no.id, no.label)} className={quiet}>
              {x.busy === no.id ? <Busy on>{no.label}</Busy> : no.label}
            </button>
          )}
          {yes && (
            <button type="button" disabled={x.busy !== null} onClick={() => void x.answer(yes.id, yes.label)} className={solid}>
              {x.busy === yes.id ? <Busy on>Importing</Busy> : yes.label}
            </button>
          )}
        </div>
      </div>
      {x.error && (
        <p role="alert" className="mt-1.5 pl-[22px] text-[12px] text-danger">
          {x.error}
        </p>
      )}
    </div>
  );
}

/** Pick a repository for the bot: the line, Not now, and Choose, which opens the person's own list. */
export function GithubPickCard({ request: r, handle, owner, answering: x, onPicked }: { request: Carded; handle: string; owner: string; answering: Answering; onPicked?: (saved: BotRequest) => void }) {
  const no = r.options.find((o) => o.id === "decline");
  const [picking, setPicking] = useState(false);
  return (
    <div role="group" aria-label={`@${handle} asks: Pick a GitHub repository`} style={rising} className={card}>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
        <p className="flex min-w-0 flex-1 basis-60 items-baseline gap-2 text-[13.5px] text-fg/90">
          <GitBranchPlus aria-hidden strokeWidth={1.5} className="size-3.5 shrink-0 translate-y-[2px] text-subtle" />
          <span className="min-w-0 text-pretty">Pick a GitHub repository for @{handle}</span>
        </p>
        <div className="ml-auto flex shrink-0 items-center gap-1.5">
          {no && (
            <button type="button" disabled={x.busy !== null || picking} onClick={() => void x.answer(no.id, no.label)} className={quiet}>
              {x.busy === no.id ? <Busy on>{no.label}</Busy> : no.label}
            </button>
          )}
          {x.busy === null && <RepoPicker request={r} owner={owner} onPicked={onPicked} onBusy={setPicking} />}
        </div>
      </div>
      <p className="mt-1 pl-[22px] text-[12px] text-subtle">Only you see your repositories. @{handle} gets the one you pick.</p>
      {x.error && (
        <p role="alert" className="mt-1.5 pl-[22px] text-[12px] text-danger">
          {x.error}
        </p>
      )}
    </div>
  );
}

/**
 * Choose…, and the person's own repositories they can push to, in a floating `pop` list with a
 * search: read in their session, never shown to the bot. A pick answers the card with its name.
 * Escape closes it (and only it: the panel around stays), the arrows walk it, and leaving it with
 * Tab closes it. A list GitHub cut short says so, and the search then asks GitHub.
 */
export function RepoPicker({ request: r, owner, onPicked, onBusy }: { request: Carded; owner: string; onPicked?: (saved: BotRequest) => void; onBusy?: (busy: boolean) => void }) {
  const [open, setOpen] = useState(false);
  const [list, setList] = useState<{ q: string; repos: GithubRepoChoice[]; truncated: boolean } | null>(null);
  const [q, setQ] = useState("");
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const close = (focus: boolean) => {
    setOpen(false);
    if (focus) trigger.current?.focus();
  };
  useDismiss(open, () => close(false), root, trigger);
  // The whole list once; a cut-short one is searched on GitHub's side as the person types.
  const ask = list?.truncated ? q.trim() : "";
  useEffect(() => {
    if (!open || (list && list.q === ask)) return;
    let gone = false;
    const t = window.setTimeout(
      () =>
        void (async () => {
          try {
            const { codeApi } = await import("@/lib/code-api");
            const got = await codeApi.githubRepos(r.github.owner, ask || undefined);
            if (!gone) setList({ q: ask, repos: got.repos.filter((x) => x.can_import), truncated: got.truncated });
          } catch (e) {
            if (!gone) setError(errorText(e));
          }
        })(),
      list ? 250 : 0,
    );
    return () => {
      gone = true;
      window.clearTimeout(t);
    };
  }, [open, ask, list, r.github.owner]);
  const pick = async (full: string) => {
    if (busy) return;
    setBusy(full);
    onBusy?.(true);
    setError(null);
    try {
      const saved = await submitAnswer(owner, r, { option: "pick", text: full });
      setOpen(false);
      onPicked?.(saved);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(null);
      onBusy?.(false);
    }
  };
  const words = q.trim().toLowerCase();
  const repos = list?.repos ?? null;
  const shown = (repos ?? []).filter((x) => !words || x.full_name.toLowerCase().includes(words));
  return (
    <div
      ref={root}
      className="relative"
      onKeyDown={(e) => {
        if (e.key === "Escape" && open) {
          e.preventDefault();
          e.stopPropagation();
          close(true);
        }
      }}
      onBlur={(e) => {
        if (open && !root.current?.contains(e.relatedTarget as Node | null) && e.relatedTarget) close(false);
      }}
    >
      <button ref={trigger} type="button" aria-expanded={open} onClick={() => setOpen((o) => !o)} className={solid}>
        Choose…
      </button>
      {open && (
        <div onKeyDown={walkArrows} className="pop pop-in absolute top-full right-0 z-30 mt-1.5 w-[min(22rem,80vw)] origin-top-right overflow-hidden rounded-xl">
          <label className="flex items-center gap-2 border-b border-line px-3">
            <Search aria-hidden strokeWidth={1.5} className="size-3.5 shrink-0 text-subtle" />
            <input autoFocus value={q} onChange={(e) => setQ(e.target.value)} placeholder="Find a repository" aria-label="Find a repository" className="h-9 min-w-0 flex-1 bg-transparent text-[13px] outline-none placeholder:text-subtle" />
          </label>
          {list?.truncated && <p className="border-b border-line px-3 py-1.5 text-[11.5px] text-subtle">Showing the first {list.repos.length}; search to narrow.</p>}
          <ul aria-label="Your GitHub repositories" className="max-h-64 overflow-y-auto p-1">
            {repos === null && !error && <li className="px-2.5 py-2 text-[12.5px] text-subtle">Reading your repositories…</li>}
            {repos && !shown.length && <li className="px-2.5 py-2 text-[12.5px] text-subtle">{words ? "None match." : "None you can push to."}</li>}
            {shown.map((x) => (
              <li key={x.full_name}>
                <button type="button" disabled={busy !== null} onClick={() => void pick(x.full_name)} className="flex w-full min-w-0 items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[13px] outline-none hover:bg-fg/[0.06] focus-visible:bg-fg/[0.06] disabled:opacity-50">
                  <span className="min-w-0 flex-1 truncate font-mono text-[12.5px]">{x.full_name}</span>
                  {x.private && <Lock aria-label="Private" strokeWidth={1.5} className="size-3.5 shrink-0 text-subtle" />}
                  {busy === x.full_name && <Busy on>Picking</Busy>}
                </button>
              </li>
            ))}
          </ul>
          {error && (
            <p role="alert" className="border-t border-line px-3 py-2 text-[12px] text-danger">
              {error}
            </p>
          )}
        </div>
      )}
    </div>
  );
}

/** An answered import card, kept where it was: what was imported and how it's going, or why it didn't. */
export function ImportOutcome({ request: r }: { request: Carded }) {
  if (r.github.action !== "import" || r.state === "open") return null;
  const g = r.answer?.github;
  const declined = r.answer?.option === "decline";
  return (
    <div role="status" className="bot-arrive ml-9 flex min-w-0 flex-wrap items-center gap-x-2 border-l-2 border-line-2 pl-3 text-[13px]">
      <span className="min-w-0 truncate text-muted">{r.title}</span>
      <span className="text-[12px]">
        {declined ? <span className="text-subtle">Declined. Nothing was imported.</span> : g && "error" in g ? <span className="text-danger">{g.error}</span> : g?.import ? <ImportProgress imp={g.import} /> : <span className="text-subtle">{r.state === "expired" ? "Nobody answered in time." : "Imported"}</span>}
      </span>
    </div>
  );
}
