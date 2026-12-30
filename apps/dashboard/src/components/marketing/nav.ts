/**
 * What the marketing header's menus, its phone sheet and the footer link to, beside the products
 * (those come from lib/marketing.ts). Every link here is a route or an anchor that exists: add a
 * page before adding its link.
 */
import { Calculator, Download, Eye, FolderGit2, GitBranch, KeyRound, LayoutGrid, LogIn, Palette, Play, Plug, Route, Waypoints, type LucideIcon } from "lucide-react";
import type { MouseEvent } from "react";
import { LEGAL, legalHref } from "@/lib/company";
import { productBySlug, productHref, type Scene } from "@/lib/marketing";
import { GITHUB_REPO, ROLL_REPO } from "@/lib/own-stars";

/** The router skips scrolling when the visitor follows the same section link again. */
export function revisitSection(event: MouseEvent<HTMLAnchorElement>) {
  const link = event.currentTarget;
  if (!link.hash || link.href !== window.location.href || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
  event.preventDefault();
  document.getElementById(link.hash.slice(1))?.scrollIntoView();
}

/** Where the CLI's releases live (the installer in `public/install.sh` downloads from it). */
export const GITHUB = `https://github.com/${GITHUB_REPO}`;

/** roll's own code, on roll. */
export const SOURCE = `/${ROLL_REPO}`;

export type NavLink = { title: string; body: string; href: string; icon: LucideIcon; external?: boolean };

export const DEVELOPERS: { name: string; links: NavLink[] }[] = [
  {
    name: "Get started",
    links: [
      { title: "Dashboard", body: "A project's products on one canvas.", href: "/dashboard", icon: LayoutGrid },
      { title: "Desktop app", body: "For macOS, Windows and Linux.", href: "/download", icon: Download },
      { title: "Sandbox pricing", body: "Estimate a month of usage.", href: "/#pricing", icon: Calculator },
      { title: "Sign in", body: "Google, GitHub or a link by email.", href: "/signin", icon: LogIn },
    ],
  },
  {
    name: "Learn",
    links: [
      { title: "Deploy demo", body: "Watch an agent ship a storefront.", href: "/#tour", icon: Play },
      { title: "Bots at work", body: "They monitor traffic, catch errors and do DevOps.", href: "/#how", icon: Waypoints },
      { title: "Preview demo", body: "Start a preview and ask for a fix.", href: "/#previews", icon: Eye },
    ],
  },
  {
    name: "Integrate",
    links: [
      { title: "MCP server", body: "About 500 tools, one per route.", href: productHref("access"), icon: Plug },
      { title: "Secrets SDKs", body: "TypeScript, Go, Python, Java, .NET, Ruby.", href: productHref("secrets"), icon: KeyRound },
      { title: "Model gateway", body: "Your model keys behind one endpoint.", href: productHref("gateway"), icon: Route },
    ],
  },
  {
    name: "Resources",
    links: [
      { title: "Brand", body: "Horizon, the dot globe and their states.", href: "/brand", icon: Palette },
      { title: "Source", body: "roll's own code, hosted on roll.", href: SOURCE, icon: FolderGit2 },
      { title: "GitHub", body: "Releases of the roll CLI.", href: GITHUB, icon: GitBranch, external: true },
    ],
  },
];

/** The footer's last two columns: the same links, dealt by what they're for. */
export const FOOTER: { name: string; links: { title: string; href: string; external?: boolean }[] }[] = [
  { name: "Developers", links: [...DEVELOPERS[0].links, ...DEVELOPERS[2].links] },
  { name: "Resources", links: [{ title: "All products", href: "/products" }, ...DEVELOPERS[1].links, ...DEVELOPERS[3].links] },
];

/** The footer's bottom line: the legal pages, and where to report something or complain. */
export const LEGAL_LINKS = [...LEGAL.map((l) => ({ title: l.short, href: legalHref(l.slug) })), { title: "Company", href: "/legal" }, { title: "Report something", href: "/legal#report" }];

/** The product the Products menu shows until another is pointed at, and whether it's marked new. */
export const FEATURED = { slug: "previews", fresh: true };

/** The header's plain links: the two products people ask for by name. */
export const PINNED = ["code", "agents"].map((slug) => productBySlug(slug)!);

/**
 * The Developers menu's terminal: the short `roll` commands of a product's first scene, each with
 * the line it answers with. They're the catalogue's own lines, so they can't drift from the CLI's.
 */
export function transcript(slug: string, width = 38): { cmd: string; out: string }[] {
  const scene: Scene | undefined = productBySlug(slug)?.scenes[0];
  const pairs: { cmd: string; out: string }[] = [];
  scene?.lines.forEach((line, i) => {
    const next = scene.lines[i + 1];
    if (line.cmd?.startsWith("roll ") && line.cmd.length <= width && next?.out) pairs.push({ cmd: line.cmd, out: next.out });
  });
  return pairs;
}
