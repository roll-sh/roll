import { Check, ChevronsUpDown, Pin, PinOff, Plus, Settings2, UserRound } from "lucide-react";
import { useCallback, useRef, useState, type KeyboardEvent } from "react";
import { Link } from "@/components/link";
import { useSession } from "@/lib/accounts-session";
import { managesOrg } from "@/lib/orgs-api";
import { scopedOrg, setScope, useOrgs, type Scope } from "@/lib/org-scope";
import { noticeFailed } from "@/lib/notice";
import { isPinned, pin, unpin, useShortcuts } from "@/lib/shortcuts";
import { Portrait } from "../repo/avatar";
import { useDismiss, walkArrows } from "../menu-keys";

const row = "flex h-7 w-full items-center gap-2 rounded-md px-2 text-left text-[12.5px] transition-colors hover:bg-fg/[0.05]";

/**
 * The app's context, atop the sidebar (Vercel's team switcher, Linear's workspace menu): you or
 * one of your orgs. Picking one scopes `/dashboard`'s lists to it (lib/org-scope.ts); the menu also
 * makes an org and opens the current one's settings. The menu spans the row it sits in (the
 * sidebar's top row is `relative`), so it never runs past the sidebar.
 */
export function OrgSwitcher() {
  const s = useOrgs();
  const session = useSession();
  const user = session.status === "signed_in" ? session.user : null;
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  useDismiss(open, useCallback(() => setOpen(false), []), ref, trigger);
  const org = scopedOrg(s);
  const kept = useShortcuts();
  const inView = !!org && isPinned(kept, "org", org.id);
  const me = user?.handle || "Personal";
  const name = org ? org.display_name || org.name : me;

  const keys = (e: KeyboardEvent<HTMLDivElement>) => {
    if (!open && e.target === trigger.current && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
      e.preventDefault();
      setOpen(true);
      return;
    }
    walkArrows(e);
  };
  const pick = (scope: Scope) => {
    setScope(scope);
    setOpen(false);
  };

  return (
    <div ref={ref} className="min-w-0 flex-1" onKeyDown={keys}>
      <button
        ref={trigger}
        type="button"
        onClick={() => setOpen((o) => !o)}
        aria-expanded={open}
        aria-haspopup="menu"
        aria-label={`Context: ${name}. Switch`}
        className={`flex h-7 w-full min-w-0 items-center gap-2 rounded-md px-1.5 text-left transition-colors hover:bg-fg/[0.04] ${open ? "bg-fg/[0.05]" : ""}`}
      >
        <Portrait name={org ? org.name : me} size={18} org={!!org} />
        <span title={name} className="min-w-0 flex-1 truncate text-[12.5px] font-medium">
          {name}
        </span>
        <ChevronsUpDown className="size-3.5 shrink-0 text-subtle" strokeWidth={1.5} />
      </button>

      <div
        role="menu"
        aria-label="Switch context"
        inert={!open}
        className={`absolute top-[calc(100%-4px)] inset-x-0 z-30 origin-top rounded-xl border border-line-2 bg-popover p-1 shadow-pop inset-shadow-highlight transition-[opacity,scale] duration-150 ease-out-soft motion-reduce:transition-none ${
          open ? "scale-100 opacity-100" : "pointer-events-none scale-95 opacity-0"
        }`}
      >
        <button type="button" role="menuitemradio" aria-checked={!org} onClick={() => pick("personal")} className={row}>
          <Portrait name={me} size={18} />
          <span className="min-w-0 flex-1 truncate">{me}</span>
          <span className="text-[10.5px] text-subtle">personal</span>
          <Check className={`size-3.5 text-accent ${org ? "invisible" : ""}`} strokeWidth={1.5} />
        </button>
        {s.orgs.length > 0 && <p className="px-2 pt-2 pb-1 text-[10.5px] font-medium text-subtle">Organisations</p>}
        <div className="max-h-56 overflow-y-auto [scrollbar-width:none]">
          {s.orgs.map((o) => (
            <button key={o.id} type="button" role="menuitemradio" aria-checked={org?.id === o.id} onClick={() => pick(o.id as Scope)} className={row}>
              <Portrait name={o.name} size={18} org />
              <span title={o.name} className="min-w-0 flex-1 truncate">
                {o.display_name || o.name}
                {/* Two orgs can share a display name: their handles tell them apart. */}
                {o.display_name && o.display_name !== o.name && s.orgs.some((x) => x.id !== o.id && (x.display_name || x.name) === o.display_name) && (
                  <span className="ml-1.5 font-mono text-[10.5px] text-subtle">
                    <span className="sr-only">, </span>
                    {o.name}
                  </span>
                )}
              </span>
              {o.role && <span className="text-[10.5px] text-subtle">{o.role}</span>}
              <Check className={`size-3.5 text-accent ${org?.id === o.id ? "" : "invisible"}`} strokeWidth={1.5} />
            </button>
          ))}
        </div>
        <div className="my-1 h-px bg-line" />
        {org ? (
          <Link href={`/${org.name}${managesOrg(org.role) ? "?tab=settings" : "?tab=people"}`} onClick={() => setOpen(false)} className={`${row} text-muted hover:text-fg`}>
            <Settings2 className="size-3.5" strokeWidth={1.5} /> {managesOrg(org.role) ? "Organisation settings" : "People"}
          </Link>
        ) : (
          user && (
            <Link href={`/${user.handle}`} onClick={() => setOpen(false)} className={`${row} text-muted hover:text-fg`}>
              <UserRound className="size-3.5" strokeWidth={1.5} /> Your profile
            </Link>
          )
        )}
        {org && user && kept.status === "ready" && (
          <button
            type="button"
            role="menuitemcheckbox"
            aria-checked={inView}
            title="Its projects in your own view, new ones too. They stay the organisation's."
            onClick={() => void (inView ? unpin("org", org.id) : pin("org", org.id)).catch((e) => noticeFailed("Couldn't change your view", e))}
            className={`${row} text-muted hover:text-fg`}
          >
            {inView ? <PinOff className="size-3.5" strokeWidth={1.5} /> : <Pin className="size-3.5" strokeWidth={1.5} />}
            <span className="min-w-0 truncate">{inView ? `Hide from ${me}'s view` : `Show in ${me}'s view`}</span>
          </button>
        )}
        <Link href="/dashboard/orgs/new" onClick={() => setOpen(false)} className={`${row} text-muted hover:text-fg`}>
          <Plus className="size-3.5" strokeWidth={1.5} /> New organisation
        </Link>
      </div>
    </div>
  );
}
