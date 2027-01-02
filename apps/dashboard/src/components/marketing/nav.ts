/**
 * What the marketing header's menus, its phone sheet and the footer link to, beside the products
 * (those come from lib/marketing.ts). Every link here is a route or an anchor that exists: add a
 * page before adding its link.
 */
import { Bot, Plug, Terminal, type LucideIcon } from "lucide-react";
import type { MouseEvent } from "react";
import { LEGAL, legalHref } from "@/lib/company";
import { AGENT_PROMPT, INSTALL, MCP_URL, productBySlug } from "@/lib/marketing";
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

/** One thing the Developers menu hands over: a line to copy, and what happens with it. */
export type SetupLine = { id: "agent" | "cli" | "mcp"; title: string; body: string; text: string; /** What a Windows computer gets instead. */ win?: string; done: string; icon: LucideIcon };

/**
 * The Developers menu: what a developer opens a menu for and can't get from the bar or from
 * Products. Three lines to copy, no links: a page belongs in the bar, in Products or in the footer.
 */
export const SETUP: SetupLine[] = [
  { id: "agent", title: "Set up with your agent", body: "Paste this into Claude Code, Codex or Cursor. It gives you a link to sign in and sets up roll.", text: AGENT_PROMPT, done: "Copied. Paste it into your agent.", icon: Bot },
  { id: "cli", title: "Install the command line", body: "Then run roll login.", text: INSTALL, win: "irm https://roll.sh/install.ps1 | iex", done: "Copied. Paste it into your terminal.", icon: Terminal },
  { id: "mcp", title: "Connect over MCP", body: "Add this address to any agent, then press Allow in the browser.", text: MCP_URL, done: "Copied. Add it to your agent.", icon: Plug },
];

/** The footer's last column: what isn't a product. */
export const FOOTER: { title: string; href: string; external?: boolean }[] = [
  { title: "All products", href: "/products" },
  { title: "Docs", href: "/docs" },
  { title: "Pricing", href: "/pricing" },
  { title: "Compare", href: "/compare" },
  { title: "Free tools", href: "/tools" },
  { title: "Desktop app", href: "/download" },
  { title: "Brand", href: "/brand" },
  { title: "Source", href: SOURCE },
  { title: "GitHub", href: GITHUB, external: true },
];

/** The footer's bottom line: the legal pages, and where to report something or complain. */
export const LEGAL_LINKS = [...LEGAL.map((l) => ({ title: l.short, href: legalHref(l.slug) })), { title: "Company", href: "/legal" }, { title: "Report something", href: "/legal#report" }];

/** The header's plain links: the two products people ask for by name. */
export const PINNED = ["code", "agents"].map((slug) => productBySlug(slug)!);
