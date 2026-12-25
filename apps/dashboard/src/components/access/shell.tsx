import { Plug } from "lucide-react";
import type { ReactNode } from "react";
import { agoMs } from "@/lib/time";
import { AppShell } from "../app-shell";
import { Link } from "../link";
import { LoadError } from "../ui";
import { ConnectAgent } from "../workspace/connect-agent";
import "./access.css";

export { usePoll } from "./use-access";

export type AccessTab = "overview" | "site" | "approvals" | "audit" | "policy" | "new";

/** What each page beside the list is, after "Connections /". */
const PAGES: Partial<Record<AccessTab, string>> = { new: "New key", site: "Connect a website", approvals: "What you allowed", audit: "Everything they did", policy: "Rules for your team" };

/** The pages that are lists: they have the whole width of the screen. The others are forms, on the usual column. */
const WHOLE_WIDTH = new Set<AccessTab>(["overview", "audit", "approvals"]);

/** The pages with no title of their own: a phone shows where they are in place of the logo. */
const UNTITLED = new Set<AccessTab>(["audit", "approvals", "policy"]);

/** The Connections frame: where you are, and on the list itself Home's "Connect an agent". `at`: one connection's name, on its page. */
export function AccessShell({ tab, at, children }: { tab: AccessTab; at?: string; children: ReactNode }) {
  const here = at ?? PAGES[tab];
  const crumb = (
    <>
      <Plug className="size-3.5 text-muted" />
      <Link href="/dashboard/access" className={here ? "text-muted hover:text-fg" : ""}>
        Connections
      </Link>
      {here && (
        <>
          <span className="text-subtle">/</span> <span className="truncate">{here}</span>
        </>
      )}
    </>
  );
  const actions = here ? undefined : <ConnectAgent prominent footer={false} />;
  return (
    <AppShell crumb={crumb} actions={actions} full={WHOLE_WIDTH.has(tab)} crumbOnPhone={UNTITLED.has(tab)}>
      <div className="access wrap-break-word">{children}</div>
    </AppShell>
  );
}

/** A list this page reads: what it's called, what went wrong last time, and how to read it again. */
export type Read = { what: string; error: string | null; refresh: () => Promise<unknown>; shown?: boolean };

/**
 * What couldn't be read, in words and in one place, with one Retry for all of it. `shown`: what an
 * earlier read brought is still on the page, so it's said to be old rather than missing.
 */
export function Unread({ reads }: { reads: Read[] }) {
  const failed = reads.filter((r) => r.error);
  if (failed.length === 0) return null;
  const old = failed.every((r) => r.shown);
  return (
    <LoadError
      what={`${LISTS.format(failed.map((r) => r.what))}${old ? " again, so what's shown may be old" : ""}`}
      error={failed[0].error!}
      onRetry={() => void Promise.all(failed.map((r) => r.refresh()))}
      className="rounded-xl border border-line-2 bg-sheet px-5 py-3"
    />
  );
}
const LISTS = new Intl.ListFormat("en-US");

/** "06:33": the 24-hour clock the charts have, as wide at any hour. */
const hours = new Intl.DateTimeFormat("en-US", { hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
export const clock = (ms: number) => hours.format(ms);

/** "in 3d", "2h ago", "never". */
export function relative(ms: number | null, now = Date.now()): string {
  if (ms === null) return "never";
  const d = ms - now;
  if (d < 0) return agoMs(ms, now);
  const a = d / 1000;
  return `in ${a < 60 ? `${Math.round(a)}s` : a < 3600 ? `${Math.round(a / 60)}m` : a < 86400 ? `${Math.round(a / 3600)}h` : `${Math.round(a / 86400)}d`}`;
}
