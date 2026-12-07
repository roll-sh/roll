import { useRouter } from "@tanstack/react-router";
import { Building2, LayoutGrid, LogOut, Plus, Settings, UserRound } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { Link } from "@/components/link";
import { signOut } from "@/lib/accounts-session";
import { appHref } from "@/lib/app-path";
import { getToken, setToken } from "@/lib/code-token";
import type { Org } from "@/lib/orgs-api";
import { useViewer, type Viewer } from "@/lib/viewer";
import { useDismiss, walkArrows } from "../menu-keys";
import { Monogram } from "./avatar";

const FOCUS = "outline-none focus-visible:ring-2 focus-visible:ring-accent/70";
const NAV = `flex h-9 items-center rounded-md px-3 text-[14px] transition-colors duration-150 ${FOCUS}`;
const item = `flex w-full items-center gap-2.5 rounded-md px-2.5 py-1.5 text-left text-[13px] text-muted transition-colors duration-150 hover:bg-fg/[0.05] hover:text-fg ${FOCUS}`;

/**
 * The public header's right end, as the marketing header has it: Sign in and Start rolling for
 * someone signed out; Dashboard and their avatar's menu (profile, organisations, the app, settings,
 * sign out) once signed in. While the browser's hint says someone's there and the API hasn't
 * answered, the avatar keeps its place (no shift when it arrives).
 */
export function HeaderAccount() {
  const viewer = useViewer();
  if (viewer.status === "anonymous") {
    return (
      <>
        <Link href="/signin" className={`${NAV} text-muted hover:text-fg max-sm:hidden`}>
          Sign in
        </Link>
        <Link href={appHref()} className={`flex h-9 items-center rounded-lg bg-fg px-3.5 text-[14px] font-medium text-bg transition duration-150 hover:opacity-85 active:scale-[0.98] ${FOCUS}`}>
          <span className="sm:hidden">Sign in</span>
          <span className="max-sm:hidden">Start rolling</span>
        </Link>
      </>
    );
  }
  return (
    <>
      <Link href={appHref()} className={`${NAV} text-muted hover:text-fg max-sm:hidden`}>
        Dashboard
      </Link>
      {viewer.status === "signed_in" ? <AvatarMenu viewer={viewer} /> : <span aria-hidden className="ml-1 size-8 rounded-full border border-line bg-panel-2" />}
    </>
  );
}

function AvatarMenu({ viewer }: { viewer: Extract<Viewer, { status: "signed_in" }> }) {
  const router = useRouter();
  const [open, setOpen] = useState(false);
  const [orgs, setOrgs] = useState<Org[] | null>(null);
  const ref = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  useDismiss(open, useCallback(() => setOpen(false), []), ref, trigger);
  const { user, handle } = viewer;
  useEffect(() => {
    // The orgs (and what reads them) load when the menu first opens, not with every page.
    if (open && orgs === null)
      import("@/lib/orgs-seam").then((m) => m.yourOrgs(viewer)).then(setOrgs, () => setOrgs([]));
  }, [open, orgs, viewer]);

  const name = user?.name || handle || "Operator";
  const close = () => setOpen(false);
  return (
    <div ref={ref} className="relative ml-1" onKeyDown={walkArrows}>
      <button
        ref={trigger}
        type="button"
        onClick={() => setOpen((o) => !o)}
        aria-expanded={open}
        aria-haspopup="menu"
        aria-label={`${name}'s menu`}
        className={`grid size-8 place-items-center rounded-full transition-opacity hover:opacity-85 ${FOCUS}`}
      >
        <Monogram name={handle ?? name} size={32} />
      </button>
      <div
        role="menu"
        inert={!open}
        className={`absolute top-[calc(100%+8px)] right-0 z-50 w-64 origin-top-right rounded-xl border border-line-2 bg-panel p-1.5 transition-[opacity,transform] duration-150 ease-out-soft motion-reduce:transition-none ${
          open ? "scale-100 opacity-100" : "pointer-events-none scale-95 opacity-0"
        }`}
      >
        <div className="px-2.5 pt-1.5 pb-2.5">
          <p className="truncate text-[13px] font-medium">{name}</p>
          <p className="truncate font-mono text-[11.5px] text-subtle">{handle ? `@${handle}` : user?.email ?? "operator token"}</p>
        </div>
        <div className="my-1 h-px bg-line" />
        {handle && (
          <Link href={`/${handle}`} onClick={close} className={item}>
            <UserRound className="size-3.5" /> Your profile
          </Link>
        )}
        <p className="flex items-center gap-2 px-2.5 pt-2 pb-1 text-[11.5px] text-subtle">
          <Building2 className="size-3.5" /> Your organisations
        </p>
        {orgs === null ? (
          <span role="status" aria-label="Loading your organisations" className="mx-2.5 my-1.5 block h-3 w-28 rounded bg-panel-2" />
        ) : orgs.length === 0 ? (
          <p className="px-2.5 py-1 text-[12px] text-subtle">None yet.</p>
        ) : (
          <div className="max-h-48 overflow-y-auto [scrollbar-width:none]">
            {orgs.map((o) => (
              <Link key={o.name} href={`/${o.name}`} onClick={close} className={item}>
                <Monogram name={o.name} size={18} org />
                <span className="min-w-0 flex-1 truncate">{o.display_name || o.name}</span>
                {o.role && <span className="text-[11px] text-subtle">{o.role}</span>}
              </Link>
            ))}
          </div>
        )}
        {(user || viewer.admin) && (
          <Link href={appHref("/orgs/new")} onClick={close} className={item}>
            <Plus className="size-3.5" /> New organisation
          </Link>
        )}
        <div className="my-1 h-px bg-line" />
        <Link href={appHref()} onClick={close} className={item}>
          <LayoutGrid className="size-3.5" /> Dashboard
        </Link>
        <Link href={appHref("/account")} onClick={close} className={item}>
          <Settings className="size-3.5" /> Settings
        </Link>
        <button
          type="button"
          onClick={async () => {
            close();
            if (getToken()) setToken(null);
            await signOut();
            // What was read as them (a private repo, their actions) goes with them.
            await router.invalidate();
          }}
          className={item}
        >
          <LogOut className="size-3.5" /> Sign out
        </button>
      </div>
    </div>
  );
}
