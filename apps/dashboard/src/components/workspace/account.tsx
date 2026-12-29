import { Cable, ChartNoAxesColumn, Check, ChevronsUpDown, CircleUserRound, KeyRound, LogOut, Plus, Settings, UserRound, Users } from "lucide-react";
import { useLocation } from "@tanstack/react-router";
import { useCallback, useEffect, useRef, useState, type KeyboardEvent } from "react";
import type { Owner } from "@/lib/code-api";
import { codeShell } from "@/lib/code-shell";
import { useSession } from "@/lib/accounts-session";
import { useOperatorToken } from "@/lib/code-token";
import { Link } from "@/components/link";
import { useOrgs } from "@/lib/org-scope";
import { openNewOrg, openOrg } from "../orgs/org-sheet-open";
import { Portrait } from "../repo/avatar";
import { useSigninHref } from "@/lib/signin-href";
import { seedColor } from "@/lib/agents-identity";
import { showAgents } from "@/lib/agents-surface";
import { tint } from "../agents/identity";
import { chooseOwner, useShownOwner } from "../agents/use-connection";
import { openGatewayMe } from "../agents/gateway/popup-state";
import { useDismiss, walkArrows } from "@/components/menu-keys";
import { signOutHere } from "../sign-out-here";
import { formatUsd } from "@/lib/billing-api";
import { useContextBilling } from "@/lib/billing-summary";

const item = "flex w-full items-center gap-2.5 rounded-md px-2 py-1.5 text-left text-[12.5px] transition-colors hover:bg-fg/[0.05]";

/** A person: their initial on their own colour. */
export function PersonAvatar({ name, size = 22 }: { name: string; size?: number }) {
  return (
    <span
      aria-hidden
      style={{ ...tint(seedColor(name)), width: size, height: size, fontSize: Math.max(10, Math.round(size * 0.45)) }}
      className="grid shrink-0 place-items-center rounded-full bg-(--tint)/20 font-semibold text-(--tint) uppercase"
    >
      {name[0]}
    </span>
  );
}

/**
 * Who's signed in, at the foot of the sidebar (Linear's account row): a menu that opens upward
 * with the owner to work as (admins can be any), Connections (tokens, approvals, the audit log;
 * Home's "Connect an agent" makes a new one), the agents' settings and signing out.
 */
export function AccountMenu() {
  const shown = useShownOwner();
  const session = useSession();
  const user = session.status === "signed_in" ? session.user : null;
  const operator = useOperatorToken();
  const billing = useContextBilling();
  const { orgs } = useOrgs();
  const [open, setOpen] = useState(false);
  const [owners, setOwners] = useState<readonly Owner[] | null>(null);
  const [q, setQ] = useState("");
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

  useEffect(() => {
    if (!open || !(shown?.admin || (session.status === "signed_in" && session.user.admin)) || owners) return;
    codeShell.owners().then(setOwners, () => setOwners([]));
  }, [open, shown?.admin, session, owners]);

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
  const list = (owners ?? []).filter((o) => o.name.includes(q.trim().toLowerCase()));
  return (
    <div ref={ref} className="relative mt-1" onKeyDown={keys}>
      <button
        ref={trigger}
        onClick={() => setOpen((o) => !o)}
        aria-expanded={open}
        data-account
        aria-current={here ? "page" : undefined}
        className={`flex w-full items-center gap-2.5 rounded-lg px-2 py-1.5 text-left transition-colors hover:bg-fg/[0.04] ${open ? "bg-fg/[0.05]" : here ? "bg-fg/[0.06]" : ""}`}
      >
        <PersonAvatar name={user?.name || owner} />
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
        {admin && (
          <>
            <div className="flex items-center gap-1.5 px-2 pt-1.5 pb-1 text-[10.5px] font-medium text-subtle">
              <Users className="size-3.5" /> Work as
            </div>
            {owners && owners.length > 6 && (
              <input
                value={q}
                onChange={(e) => setQ(e.target.value)}
                placeholder="Find an owner…"
                className="mx-1 mb-1 h-7 w-[calc(100%-0.5rem)] rounded-md border border-line-2 bg-canvas px-2 text-[12px] outline-none focus:border-accent/60"
              />
            )}
            <div className="max-h-56 overflow-y-auto [scrollbar-width:none]">
              {(owners ? list : [{ name: owner } as Owner]).map((o) => (
                <button
                  key={o.name}
                  onClick={() => {
                    if (o.name !== owner) chooseOwner(o.name);
                    setOpen(false);
                  }}
                  className={item}
                >
                  <PersonAvatar name={o.name} size={18} />
                  <span title={o.name} className="min-w-0 flex-1 truncate">{o.name}</span>
                  {o.kind === "org" && <span className="text-[10.5px] text-subtle">team</span>}
                  {o.name === owner && <Check className="size-3.5 text-accent" />}
                </button>
              ))}
            </div>
            <div className="my-1 h-px bg-line" />
          </>
        )}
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
