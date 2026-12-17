import { Check, CircleAlert, GitBranchPlus } from "lucide-react";
import { useState, type CSSProperties } from "react";
import type { BotRequest, GithubCard, RepoImport } from "@/lib/bots-api";
import { leaveFor } from "@/lib/github-trip";
import { errorText } from "./app-ui";
import { Busy } from "./session-parts";
import type { Answering } from "./request-answer";

/**
 * A bot's cards about its person's GitHub sign-in (docs/code/bots.md §4.5): Connect GitHub (the
 * person's own browser trip; coming back answers the card and wakes the bot), and Import, one yes
 * that imports the repository and gives the bot access, then follows the import live.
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
          <GitBranchPlus aria-hidden className="size-3.5 shrink-0 translate-y-[2px] text-subtle" />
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
          <GitBranchPlus aria-hidden className="size-3.5 shrink-0 translate-y-[2px] text-subtle" />
          <span className="min-w-0 text-pretty wrap-anywhere">{r.title}</span>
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

/** How an import is going, as the stream says it: importing (commits so far), imported, or why it failed. */
export function ImportProgress({ imp }: { imp: RepoImport }) {
  if (imp.state === "error")
    return (
      <span className="inline-flex min-w-0 items-center gap-1 text-danger">
        <CircleAlert aria-hidden className="size-3 shrink-0" />
        <span className="truncate">{imp.error ?? "The import failed"}</span>
      </span>
    );
  if (imp.state === "done")
    return (
      <span className="inline-flex items-center gap-1 text-muted">
        <Check aria-hidden className="size-3" />
        Imported
      </span>
    );
  return <span className="shimmer tabular-nums">{imp.total ? `Importing ${imp.commits.toLocaleString()} of ${imp.total.toLocaleString()} commits` : imp.commits ? `Importing · ${imp.commits.toLocaleString()} commits` : "Importing"}</span>;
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
