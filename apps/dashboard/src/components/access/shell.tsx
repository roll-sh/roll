import { KeyRound, Plus } from "lucide-react";
import { useEffect, useRef, type ReactNode } from "react";
import { agoMs } from "@/lib/time";
import { AppShell } from "../app-shell";
import { Link } from "../link";
import { LoadError, primary } from "../ui";
import { useWaiting } from "./use-waiting";
import { useIsAdmin } from "./use-admin";
import "./access.css";

export { usePoll } from "./use-access";

export type AccessTab = "overview" | "site" | "approvals" | "audit" | "policy" | "new";

const TABS: { id: AccessTab; label: string; href: string; admin?: boolean }[] = [
  { id: "overview", label: "Connect & tokens", href: "/dashboard/access" },
  { id: "site", label: "Connect a site", href: "/dashboard/access/site" },
  { id: "approvals", label: "Approvals", href: "/dashboard/access/approvals" },
  { id: "audit", label: "Audit log", href: "/dashboard/access/audit" },
  // What holds for everyone, who can do what, and companies' sign-in: an admin's.
  { id: "policy", label: "Policy", href: "/dashboard/access/policy", admin: true },
];

/** The "MCP & access" frame: its tabs, and a "New token" button on every view but the builder. */
export function AccessShell({ tab, children }: { tab: AccessTab; children: ReactNode }) {
  const { count: pending } = useWaiting();
  const admin = useIsAdmin();
  // On a phone the tabs scroll: the one that's open is in view.
  const tabs = useRef<HTMLElement>(null);
  useEffect(() => {
    const open = tabs.current?.querySelector<HTMLElement>("[aria-current]");
    if (tabs.current && open) tabs.current.scrollLeft = open.offsetLeft + open.offsetWidth - tabs.current.clientWidth;
  }, [tab, admin, pending]);
  const crumb = (
    <>
      <KeyRound className="size-3.5 text-muted" />
      <Link href="/dashboard/access" className={tab === "overview" ? "" : "text-muted hover:text-fg"}>
        MCP &amp; access
      </Link>
      {tab === "new" && (
        <>
          <span className="text-subtle">/</span> New token
        </>
      )}
    </>
  );
  const actions =
    tab === "new" ? undefined : (
      <Link href="/dashboard/access/new" className={primary}>
        <Plus className="size-3.5" /> New token
      </Link>
    );
  return (
    <AppShell crumb={crumb} actions={actions}>
      <div className="access wrap-break-word">
      {tab !== "new" && (
        <nav ref={tabs} className="relative mb-6 flex gap-1 overflow-x-auto [scrollbar-width:none] shadow-[inset_0_-1px_0_var(--line)]" aria-label="MCP and access">
          {TABS.filter((t) => !t.admin || admin || t.id === tab).map((t) => (
            <Link
              key={t.id}
              href={t.href}
              activeOptions={{ exact: true }}
              aria-current={t.id === tab ? "page" : undefined}
              className={`flex shrink-0 items-center gap-1.5 whitespace-nowrap border-b px-3 py-2 text-[13px] transition-colors duration-150 ${
                t.id === tab ? "border-fg text-fg" : "border-transparent text-muted hover:text-fg"
              }`}
            >
              {t.label}
              {t.id === "approvals" && pending > 0 && (
                <span className="rounded-full bg-accent px-1.5 font-mono text-[11px] font-semibold text-white tabular-nums">{pending}</span>
              )}
            </Link>
          ))}
        </nav>
      )}
      {children}
      </div>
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
