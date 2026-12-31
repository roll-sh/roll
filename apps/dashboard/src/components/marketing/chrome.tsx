import { RollLogo } from "@roll/brand";
import { useLocation } from "@tanstack/react-router";
import { ArrowUpRight, ChevronDown } from "lucide-react";
import { useCallback, useEffect, useRef, useState, type KeyboardEvent, type MouseEvent, type PointerEvent, type ReactNode } from "react";
import { Link } from "@/components/link";
import { COMPANY_LINE } from "@/lib/company";
import { api } from "@/lib/roll-api";
import { useSignedInHere } from "@/lib/signed-in-here";
import { GROUPS, PRODUCTS, productHref } from "@/lib/marketing";
import { ACTION_GO, ACTION_QUIET } from "../header-actions";
import { useMarkState } from "../mark-state";
import { InstallCommand } from "./install";
import { EYEBROW, WRAP } from "./layout";
import { Doors, DoorsSheet } from "./menus/doors";
import { stopsIn, toward, type MenuId } from "./menus/menu";
import { FOOTER, LEGAL_LINKS, PINNED, revisitSection } from "./nav";
import { FOCUS } from "./nav-panels";
import { SourceLinks, useOwnStars } from "./source-links";
import { OwnSystemMark } from "./system-marks";

export { InstallCommand };

const MENUS: { id: MenuId; label: string }[] = [
  { id: "products", label: "Products" },
  { id: "developers", label: "Developers" },
];

/** Ms the pointer may be outside the header before its menu closes. */
const LINGER = 140;
/** Ms the pointer may cross the other menu's name on its way into the open one. */
const CROSSING = 90;

const NAV_ITEM = `flex h-9 items-center gap-1 rounded-md px-3 text-[14px] transition-colors duration-150 ${FOCUS}`;

/**
 * The marketing pages' header, the same on every one of them: Horizon, the Products and
 * Developers menus, the two products asked for by name, the desktop app, roll's own code on roll and
 * on GitHub with its stars, and the ways in (one for someone signed in: the dashboard).
 *
 * - At the top of a page it's clear, so the hero's backdrop runs under it; once the page has
 *   moved it takes a hairline and a blurred backdrop.
 * - A menu opens on hover, a click or the keyboard (Enter, Space or the down arrow), in a
 *   panel under the bar that changes height between menus instead of closing and opening again. Tab
 *   goes from a trigger into its menu and out the other end; Escape closes it and gives the
 *   focus back.
 * - Below `lg` the menus are one sheet under the bar.
 * - `night` is for a page that's dark in both themes: the bar and its menus are too.
 */
export function MarketingHeader({ night = false }: { night?: boolean }) {
  const stars = useOwnStars();
  const inside = useSignedInHere();
  const { state } = useMarkState();
  const pathname = useLocation({ select: (l) => l.pathname });
  /** `pressed` was opened by a click or a key: one opened by hover stays open through the click that follows. */
  const [{ open, pressed }, setMenu] = useState<{ open: MenuId | null; pressed: boolean }>({ open: null, pressed: false });
  const [sheet, setSheet] = useState(false);
  const [scrolled, setScrolled] = useState(false);
  const linger = useRef<ReturnType<typeof setTimeout>>(undefined);
  const bar = useRef<HTMLElement>(null);

  const stay = () => clearTimeout(linger.current);
  const close = useCallback(() => {
    clearTimeout(linger.current);
    setMenu((was) => (was.open ? { open: null, pressed: false } : was));
  }, []);
  const leave = () => {
    clearTimeout(linger.current);
    linger.current = setTimeout(close, LINGER);
  };

  useEffect(() => {
    const onScroll = () => setScrolled(window.scrollY > 8);
    onScroll();
    window.addEventListener("scroll", onScroll, { passive: true });
    return () => window.removeEventListener("scroll", onScroll);
  }, []);

  // A new page closes whatever was open.
  useEffect(() => {
    close();
    setSheet(false);
  }, [pathname, close]);

  useEffect(() => {
    if (!open && !sheet) return;
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented) return;
      const inside = bar.current?.contains(document.activeElement);
      if (open && inside) bar.current?.querySelector<HTMLElement>(`[data-nav-trigger="${open}"]`)?.focus();
      if (sheet) bar.current?.querySelector<HTMLElement>("[data-nav-toggle]")?.focus();
      close();
      setSheet(false);
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [open, sheet, close]);

  // The sheet covers the page: the page under it doesn't scroll, and a window made wide closes it.
  useEffect(() => {
    if (!sheet) return;
    const root = document.documentElement;
    const was = root.style.overflow;
    root.style.overflow = "hidden";
    const wide = window.matchMedia("(min-width: 64rem)");
    const onWide = () => wide.matches && setSheet(false);
    wide.addEventListener("change", onWide);
    return () => {
      root.style.overflow = was;
      wide.removeEventListener("change", onWide);
    };
  }, [sheet]);

  const links = (id: MenuId) => stopsIn(document.getElementById(`nav-${id}`));
  const trigger = (id: MenuId) => bar.current?.querySelector<HTMLElement>(`[data-nav-trigger="${id}"]`);
  const items = () => Array.from(bar.current?.querySelectorAll<HTMLElement>("[data-nav-item]") ?? []);

  const onTrigger = (id: MenuId) => ({
    onPointerEnter: (e: PointerEvent) => {
      if (e.pointerType !== "mouse") return;
      stay();
      const show = () => setMenu((was) => (was.open === id ? was : { open: id, pressed: false }));
      if (open && open !== id) linger.current = setTimeout(show, CROSSING);
      else show();
    },
    onClick: () => {
      stay();
      setMenu(open === id && pressed ? { open: null, pressed: false } : { open: id, pressed: true });
    },
    onKeyDown: (e: KeyboardEvent) => {
      if (e.key === "ArrowLeft" || e.key === "ArrowRight") {
        const to = MENUS[MENUS.findIndex((m) => m.id === id) + (e.key === "ArrowRight" ? 1 : -1)];
        if (!to) return;
        e.preventDefault();
        trigger(to.id)?.focus();
        if (open) setMenu({ open: to.id, pressed: true });
        return;
      }
      const into = e.key === "ArrowDown" || (e.key === "Tab" && !e.shiftKey && open === id);
      if (!into) return;
      e.preventDefault();
      setMenu({ open: id, pressed: true });
      // The menu is inert (and so can't take the focus) until it has rendered open.
      requestAnimationFrame(() => links(id)[0]?.focus());
    },
  });

  /** Tab runs off either end of a menu back into the bar: before it to its name, after it to what follows. The arrows go to the link that way. */
  const onMenuKey = (id: MenuId) => (e: KeyboardEvent) => {
    const all = links(id);
    const from = document.activeElement as HTMLElement;
    if (e.key.startsWith("Arrow") && !e.defaultPrevented) {
      e.preventDefault();
      (toward(from, all, e.key) ?? (e.key === "ArrowUp" ? trigger(id) : undefined))?.focus();
    }
    if (e.key !== "Tab") return;
    if (e.shiftKey && from === all[0]) {
      e.preventDefault();
      trigger(id)?.focus();
    } else if (!e.shiftKey && from === all.at(-1)) {
      e.preventDefault();
      const bar = items();
      bar[bar.indexOf(trigger(id)!) + 1]?.focus();
      close();
    }
  };

  const box = (id: MenuId) => ({
    id: `nav-${id}`,
    inert: open !== id,
    onKeyDown: onMenuKey(id),
    onClick: (e: MouseEvent) => {
      if ((e.target as HTMLElement).closest("a")) close();
    },
  });

  const surface = sheet ? "border-line bg-bg" : scrolled ? "border-line bg-bg/80 backdrop-blur-xl" : "border-transparent bg-transparent";

  return (
    <>
      <header
        ref={bar}
        onPointerEnter={stay}
        onPointerLeave={(e) => e.pointerType === "mouse" && leave()}
        onBlur={(e) => e.relatedTarget && !e.currentTarget.contains(e.relatedTarget) && close()}
        className={`sticky top-0 z-50 border-b transition-[background-color,border-color] duration-200 ${surface} ${night ? "night" : ""}`}
      >
        <div data-titlebar="page" className={`${WRAP} flex h-16 items-center`}>
          <Link href="/" aria-label="roll home" className={`-ml-1 shrink-0 rounded-md p-1 ${FOCUS}`} onPointerEnter={leave}>
            <RollLogo state={state} size={20} />
          </Link>

          <nav aria-label="Site" className="ml-8 hidden items-center lg:flex">
            {MENUS.map((m) => {
              const on = open === m.id;
              const here = m.id === "products" && pathname.startsWith("/products");
              return (
                <button
                  key={m.id}
                  type="button"
                  data-nav-item
                  data-nav-trigger={m.id}
                  aria-expanded={on}
                  aria-controls={`nav-${m.id}`}
                  className={`${NAV_ITEM} ${on || here ? "text-fg" : "text-muted hover:text-fg"}`}
                  {...onTrigger(m.id)}
                >
                  {m.label}
                  <ChevronDown className={`size-3.5 text-subtle transition-transform duration-200 motion-reduce:transition-none ${on ? "rotate-180" : ""}`} strokeWidth={1.5} />
                </button>
              );
            })}
            {PINNED.map((p) => (
              <Link
                key={p.slug}
                href={productHref(p.slug)}
                data-nav-item
                onPointerEnter={leave}
                className={`${NAV_ITEM} ${pathname === productHref(p.slug) ? "text-fg" : "text-muted hover:text-fg"}`}
              >
                {p.name}
              </Link>
            ))}
            {/* Not in the app itself: whoever sees it there has it. */}
            <Link
              href="/download"
              data-nav-item
              onPointerEnter={leave}
              className={`${NAV_ITEM} desktop:hidden ${pathname === "/download" ? "text-fg" : "text-muted hover:text-fg"}`}
            >
              <OwnSystemMark className="mr-0.5 size-3.5" />
              Download
            </Link>
          </nav>

          <div className="ml-auto flex items-center gap-2" onPointerEnter={leave}>
            <SourceLinks stars={stars} className="max-sm:hidden" />
            {!inside && (
              <Link href="/signin" data-nav-item className={`${ACTION_QUIET} max-lg:hidden`}>
                Sign in
              </Link>
            )}
            <Link href="/dashboard" data-nav-item className={ACTION_GO}>
              {inside ? "Dashboard" : "Get started"}
            </Link>
            <button
              type="button"
              data-nav-toggle
              aria-expanded={sheet}
              aria-controls="nav-sheet"
              aria-label={sheet ? "Close the menu" : "Open the menu"}
              onClick={() => setSheet((v) => !v)}
              className={`-mr-2 grid size-10 place-items-center rounded-md text-fg lg:hidden ${FOCUS}`}
            >
              <span aria-hidden className="relative block h-3 w-[18px]">
                <span className={`absolute inset-x-0 top-0 h-px bg-current transition-transform duration-200 motion-reduce:transition-none ${sheet ? "translate-y-[5.5px] rotate-45" : ""}`} />
                <span className={`absolute inset-x-0 bottom-0 h-px bg-current transition-transform duration-200 motion-reduce:transition-none ${sheet ? "-translate-y-[5.5px] -rotate-45" : ""}`} />
              </span>
            </button>
          </div>
        </div>

        <div className="hidden lg:block" onPointerEnter={stay}>
          <Doors open={open} box={box} />
        </div>
      </header>

      {/* The page steps back while a menu is open; a click on it closes the menu. */}
      <div className={night ? "night contents" : "contents"}>
        <div
          aria-hidden
          onClick={close}
          className={`fixed inset-0 z-40 hidden bg-bg/60 transition-opacity duration-200 motion-reduce:transition-none lg:block ${open ? "opacity-100" : "pointer-events-none opacity-0"}`}
        />
        <DoorsSheet open={sheet} id="nav-sheet" stars={stars} onNavigate={() => setSheet(false)} />
      </div>
    </>
  );
}

function FooterColumn({ title, children }: { title: string; children: ReactNode }) {
  return (
    <div>
      <p className={EYEBROW}>{title}</p>
      <ul className="mt-4 space-y-2.5 text-[13.5px]">{children}</ul>
    </div>
  );
}

const FOOT_LINK = `rounded-sm text-muted transition-colors duration-150 hover:text-fg ${FOCUS}`;

/** What's live: the commit the API's node runs and when that node started (`GET /v1/info`). */
function Deployed() {
  const [info, setInfo] = useState<{ commit: string; since?: string } | null>(null);
  useEffect(() => {
    let live = true;
    api
      .info()
      .then((i) => live && i.commit && setInfo({ commit: i.commit, since: i.started_at }))
      .catch(() => {});
    return () => {
      live = false;
    };
  }, []);
  if (!info) return null;
  const since = info.since ? new Date(info.since) : null;
  return (
    <span className="font-mono text-[11px] tracking-wide">
      live{" "}
      <a href={`https://github.com/roll-sh/roll/commit/${info.commit}`} target="_blank" rel="noreferrer" className={FOOT_LINK}>
        {info.commit.slice(0, 7)}
      </a>
      {since && !Number.isNaN(since.getTime()) && <> · since {since.toISOString().slice(0, 16).replace("T", " ")} UTC</>}
    </span>
  );
}

/** The marketing pages' footer: Horizon and the install line, every product by family, and the rest of the site. */
export function MarketingFooter({ showInstall = true }: { showInstall?: boolean }) {
  const { state } = useMarkState();
  return (
    <footer className="border-t border-line">
      <div className={`${WRAP} grid grid-cols-[minmax(0,1fr)] gap-x-8 gap-y-14 py-16 sm:py-20 xl:grid-cols-[minmax(0,26rem)_minmax(0,1fr)] xl:gap-x-20`}>
        <div>
          <Link href="/" aria-label="roll home" className={`-ml-1 inline-block rounded-md p-1 ${FOCUS}`}>
            <RollLogo state={state} size={20} />
          </Link>
          <p className="mt-4 max-w-sm text-[13.5px] leading-relaxed text-muted text-pretty">
            Databases, hosting, git and sandboxes in one place, for you and your agents.
          </p>
          {showInstall && <InstallCommand className="mt-6 max-w-[26rem]" />}
        </div>
        <div className="grid grid-cols-2 gap-x-6 gap-y-12 sm:grid-cols-3 lg:grid-cols-5">
          {GROUPS.map((g) => (
            <FooterColumn key={g.id} title={g.name}>
              {PRODUCTS.filter((p) => p.group === g.id).map((p) => (
                <li key={p.slug}>
                  <Link href={productHref(p.slug)} className={FOOT_LINK}>
                    {p.name}
                  </Link>
                </li>
              ))}
            </FooterColumn>
          ))}
          <FooterColumn title="More">
            {FOOTER.map((l) => (
              <li key={l.title}>
                {l.external ? (
                  <a href={l.href} target="_blank" rel="noreferrer" className={`inline-flex items-center gap-1 ${FOOT_LINK}`}>
                    {l.title}
                    <ArrowUpRight className="size-3 text-subtle" strokeWidth={1.5} />
                  </a>
                ) : (
                  <Link href={l.href} onClick={revisitSection} className={FOOT_LINK}>
                    {l.title}
                  </Link>
                )}
              </li>
            ))}
          </FooterColumn>
        </div>
      </div>
      <div className="border-t border-line">
        <div className={`${WRAP} space-y-4 py-6 text-[12.5px] text-subtle`}>
          <div className="flex flex-wrap items-center justify-between gap-x-6 gap-y-3">
            <nav aria-label="Legal" className="flex flex-wrap gap-x-5 gap-y-2">
              {LEGAL_LINKS.map((l) => (
                <Link key={l.href} href={l.href} className={FOOT_LINK}>
                  {l.title}
                </Link>
              ))}
            </nav>
            <span className="font-mono text-[11px] tracking-wide">keep the code rolling</span>
          </div>
          <div className="flex flex-wrap items-baseline justify-between gap-x-6 gap-y-2">
            <p className="leading-relaxed">
              © {new Date().getFullYear()} {COMPANY_LINE}
            </p>
            <Deployed />
          </div>
        </div>
      </div>
    </footer>
  );
}
