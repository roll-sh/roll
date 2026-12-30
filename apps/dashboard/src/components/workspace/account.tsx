import { Bell, Cable, ChartNoAxesColumn, ChevronsUpDown, CircleUserRound, Globe, KeyRound, LogOut, Plus, Settings, UserRound, Users } from "lucide-react";
import { useLocation } from "@tanstack/react-router";
import { Suspense, useCallback, useRef, useState, type KeyboardEvent } from "react";
import { useSession } from "@/lib/accounts-session";
import { useOperatorToken } from "@/lib/code-token";
import { Link } from "@/components/link";
import { scopedOrg, useOrgs } from "@/lib/org-scope";
import { notificationsPage } from "@/lib/notifications-api";
import { openNewOrg, openOrg } from "../orgs/org-sheet-open";
import { Portrait } from "../repo/avatar";
import { useSigninHref } from "@/lib/signin-href";
import { showAgents } from "@/lib/agents-surface";
import { useShownOwner } from "../agents/use-connection";
import { openGatewayMe } from "../agents/gateway/popup-state";
import { useDismiss, walkArrows } from "@/components/menu-keys";
import { signOutHere } from "../sign-out-here";
import { onDemand } from "../on-demand";
import { formatUsd } from "@/lib/billing-api";
import { useContextBilling } from "@/lib/billing-summary";

const DownloadApp = onDemand(() => import("./download-app").then((m) => m.DownloadApp));
const item = "flex w-full items-center gap-2.5 rounded-md px-2 py-1.5 text-left text-[12.5px] transition-colors hover:bg-fg/[0.05]";

/**
 * Who's signed in, at the foot of the sidebar (Linear's account row): a menu that opens upward
 * with their profile and organisations, Connections (tokens, approvals, the audit log; Home's
 * "Connect an agent" makes a new one), the agents' settings and signing out. Whose things show is the
 * space's (docs/desks.md), never picked here.
 */
export function AccountMenu() {
  const shown = useShownOwner();
  const session = useSession();
  const user = session.status === "signed_in" ? session.user : null;
  const operator = useOperatorToken();
  const billing = useContextBilling();
  const context = useOrgs();
  const { orgs } = context;
  const org = scopedOrg(context);
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const signin = useSigninHref();
  const home = user?.handle ? `/${user.handle}` : null;
  const here = useLocation({ select: (l) => l.pathname }) === home;
  useDismiss(open, useCallback(() => setOpen(false), []), ref, trigger);
  // Up or Down on the closed menu's button opens it; then the arrows walk its items.
  const keys = (e: KeyboardEvent<HTMLDivElement>) => {
    if (!open && e.target === trigger.current && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
      e.preventDefault();
      setOpen(true);
      return;
    }
    walkArrows(e);
  };

  if (shown === undefined && !user) return <div className="h-9" />;
  if (!shown?.owner && !user)
    return (
      <Link href={signin} className={`${item} mt-1 text-muted hover:text-fg`}>
        <LogOut className="size-3.5 rotate-180" />
        Sign in
      </Link>
    );

  const owner = shown?.owner ?? user?.handle ?? "";
  const admin = Boolean(user?.admin || shown?.admin);
  return (
    <div ref={ref} className="relative mt-1" onKeyDown={keys}>
      <button
        ref={trigger}
        onPointerEnter={DownloadApp.warm}
        onFocus={DownloadApp.warm}
        onClick={() => setOpen((o) => !o)}
        aria-expanded={open}
        data-account
        aria-current={here ? "page" : undefined}
        className={`flex w-full items-center gap-2.5 rounded-lg px-2 py-1.5 text-left transition-colors hover:bg-fg/[0.04] ${open ? "bg-fg/[0.05]" : here ? "bg-fg/[0.06]" : ""}`}
      >
        <Portrait name={user?.handle || user?.name || owner} size={22} />
        <span title={user?.email} className="min-w-0 flex-1 truncate text-[13px] font-medium">
          {user?.name || owner}
          {!user && admin && <span className="font-normal text-subtle"> · admin token</span>}
        </span>
        <ChevronsUpDown className="size-3.5 text-subtle" />
      </button>

      <div
        className={`absolute bottom-[calc(100%+6px)] left-0 z-30 w-full origin-bottom-left rounded-[13px] bg-popover [--pop-from:8px] p-1 shadow-pop inset-shadow-highlight pop-fold`}
        inert={!open}
      >
        {home && (
          <Link href={home} onClick={() => setOpen(false)} className={`${item} text-muted hover:text-fg`}>
            <CircleUserRound className="size-3.5" /> Your profile
          </Link>
        )}
        {user && (
          <Link href="/dashboard/account" onClick={() => setOpen(false)} className={`${item} text-muted hover:text-fg`}>
            <UserRound className="size-3.5" /> Account
          </Link>
        )}
        {user && (
          <>
            <div className="max-h-40 overflow-y-auto [scrollbar-width:none]">
              {orgs.map((o) => (
                <button key={o.id} onClick={() => (setOpen(false), openOrg(o.id))} className={`${item} text-muted hover:text-fg`}>
                  <Portrait name={o.name} size={14} org />
                  <span className="min-w-0 flex-1 truncate">{o.display_name || o.name}</span>
                  <span className="text-[10.5px] text-subtle">{o.role ?? ""}</span>
                </button>
              ))}
            </div>
            <button onClick={() => (setOpen(false), openNewOrg())} className={`${item} text-muted hover:text-fg`}>
              <Plus className="size-3.5" /> New organisation
            </button>
            <div className="my-1 h-px bg-line" />
          </>
        )}
        {!user && operator && (
          // The admin token isn't a person: become the one who holds this owner (docs/accounts.md, "Claiming an owner").
          <Link href="/dashboard/people?yourself=1" onClick={() => setOpen(false)} className={`${item} text-accent`}>
            <UserRound className="size-3.5" /> Sign in as yourself
          </Link>
        )}
        <Link href={billing.status === "ready" ? billing.href : "/dashboard#usage"} onClick={() => setOpen(false)} className={`${item} text-muted hover:text-fg`}>
          <ChartNoAxesColumn className="size-3.5" /> Usage
          {billing.status === "ready" && <span className="ml-auto font-mono text-[11px] text-subtle tabular-nums">{formatUsd(billing.summary.usage_usd)}</span>}
        </Link>
        <Link href="/dashboard/access" onClick={() => setOpen(false)} className={`${item} text-muted hover:text-fg`}>
          <KeyRound className="size-3.5" /> Connections
        </Link>
        {user && (
          <Link href={notificationsPage(org ? { org: org.name } : "me")} onClick={() => setOpen(false)} className={`${item} text-muted hover:text-fg`}>
            <Bell className="size-3.5" /> Notifications
          </Link>
        )}
        <button
          onClick={() => {
            setOpen(false);
            openGatewayMe();
          }}
          className={`${item} text-muted hover:text-fg`}
        >
          <Cable className="size-3.5" /> Your model access
        </button>
        {(user?.admin || operator) && (
          <Link href="/dashboard/people" onClick={() => setOpen(false)} className={`${item} text-muted hover:text-fg`}>
            <Users className="size-3.5" /> People
          </Link>
        )}
        <button
          onClick={() => {
            setOpen(false);
            showAgents({ kind: "settings", target: "owner" });
          }}
          className={`${item} text-muted hover:text-fg`}
        >
          <Settings className="size-3.5" /> Agent settings
        </button>
        {/* What roll.sh shows everyone; typed, that address comes here. The app has no use for it. */}
        <Link href="/" onClick={() => setOpen(false)} className={`${item} text-muted hover:text-fg desktop:hidden`}>
          <Globe className="size-3.5" /> Homepage
        </Link>
        {/* Not on a phone, nor in the app itself. Its place is kept while its code comes. */}
        <div className="hidden min-h-[48.75px] computer:flow-root">
          <Suspense>{(open || DownloadApp.here()) && <DownloadApp onPick={() => setOpen(false)} className={`${item} text-muted hover:text-fg`} />}</Suspense>
        </div>
        <button
          onClick={() => {
            setOpen(false);
            void signOutHere("/signin");
          }}
          className={`${item} text-muted hover:text-fg`}
        >
          <LogOut className="size-3.5" /> Sign out
        </button>
      </div>
    </div>
  );
}
