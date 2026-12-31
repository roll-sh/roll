import { ArrowRight, ChevronDown } from "lucide-react";
import { useState, type CSSProperties, type ReactNode } from "react";
import { ClaudeLogo, CursorLogo, OpenAILogo } from "@/components/agents/provider-marks";
import { Link } from "@/components/link";
import { productBySlug, productHref, type Product } from "@/lib/marketing";
import { ART } from "../art/all";
import { useCopyLine } from "../copy-line";
import { WRAP } from "../layout";
import { SETUP, type SetupLine } from "../nav";
import { SheetFrame, SheetTail } from "../nav-panels";
import { inkOf, Mark } from "./mark";
import type { MenuProps, SheetProps } from "./menu";
import "./doors.css";

const of = (...slugs: string[]) => slugs.map((s) => productBySlug(s)!);

/** What people come for, side by side: five doors with three products each. */
const DOORS: { title: string; products: Product[] }[] = [
  { title: "Run my code", products: of("apps", "previews", "code") },
  { title: "Store data", products: of("postgres", "redis", "nosql") },
  { title: "Keep and find things", products: of("storage", "search", "secrets") },
  { title: "Background work", products: of("tasks", "queues", "streams") },
  { title: "Put agents to work", products: of("agents", "access", "gateway") },
];

/** What a product is, in the few words there's room for on a narrow screen. */
const SHORT: Record<string, string> = {
  postgres: "a database",
  redis: "a cache",
  nosql: "one huge table",
  search: "text, logs, vectors",
  storage: "files and uploads",
  streams: "live events",
  queues: "messages",
  tasks: "cron and jobs",
  apps: "hosting",
  previews: "try a change first",
  code: "git",
  agents: "Claude Code, Codex",
  secrets: "keys and .env files",
  access: "who can do what",
  gateway: "one address for models",
};

/**
 * The header's two menus, in one panel that floats under the bar. The door you're at opens wide and
 * shows its products working, the others make room, and all fifteen names stay on screen. The
 * Developers menu is three doors of the same kind, each a line to copy.
 */
export function Doors({ open, box }: MenuProps) {
  const [door, setDoor] = useState(0);
  const [line, setLine] = useState(0);
  const [last, setLast] = useState(open);
  if (open && open !== last) setLast(open);
  const shown = open ?? last;
  return (
    <div className="do-root do-wrap" inert={!open}>
      <div className={WRAP}>
        <div className="pop pop-fold do-panel" inert={!open} data-shown={shown}>
          <div {...box("products")} className="do-row" data-on={shown === "products"}>
            {DOORS.map((d, i) => (
              <Door key={d.title} {...d} open={door === i} live={open === "products" && door === i} onOpen={() => setDoor(i)} />
            ))}
            <Link href="/products" className="do-all">
              All products <ArrowRight className="size-3.5" strokeWidth={1.5} />
            </Link>
          </div>
          <div {...box("developers")} className="do-row" data-on={shown === "developers"}>
            {SETUP.map((l, i) => (
              <CopyDoor key={l.id} line={l} open={line === i} onOpen={() => setLine(i)} />
            ))}
          </div>
        </div>
      </div>
    </div>
  );
}

function Door({ title, products, open, live, onOpen }: { title: string; products: Product[]; open: boolean; live: boolean; onOpen: () => void }) {
  const [pointed, setPointed] = useState(products[0]);
  const Drawing = ART[pointed.slug];
  return (
    <section className="do-door" data-open={open || undefined} style={{ "--ink": inkOf(pointed.slug) } as CSSProperties} onPointerEnter={onOpen} onFocus={onOpen}>
      <h3>{title}</h3>
      <Link href={productHref(pointed.slug)} tabIndex={-1} aria-hidden data-live={live} className="art do-art">
        <span key={pointed.slug} className={open ? "nav-swap" : undefined}>
          <Drawing />
        </span>
      </Link>
      <ul>
        {products.map((e) => (
          <li key={e.slug}>
            <Link href={productHref(e.slug)} data-on={open && e === pointed ? true : undefined} onPointerEnter={() => setPointed(e)} onFocus={() => setPointed(e)}>
              <Mark slug={e.slug} size={20} />
              <span className="do-name">{e.name}</span>
              <span className="do-what">
                <span className="max-xl:hidden">{e.what}</span>
                <span className="xl:hidden">{SHORT[e.slug]}</span>
              </span>
            </Link>
          </li>
        ))}
      </ul>
    </section>
  );
}

const PICTURES: Record<SetupLine["id"], ReactNode> = {
  agent: (
    <>
      <ClaudeLogo className="text-(--logo-claude)" />
      <OpenAILogo className="text-fg" />
      <CursorLogo className="text-fg" />
    </>
  ),
  cli: <span>$</span>,
  mcp: <Mark slug="access" />,
};

function CopyDoor({ line, open, onOpen }: { line: SetupLine; open: boolean; onOpen: () => void }) {
  const { copied, copy } = useCopyLine(line);
  return (
    <button type="button" onClick={copy} className="do-door do-copy" data-open={open || undefined} style={{ "--ink": "var(--subtle)" } as CSSProperties} onPointerEnter={onOpen} onFocus={onOpen}>
      <span className="do-title">{line.title}</span>
      <span aria-hidden className="do-picture">
        {PICTURES[line.id]}
      </span>
      <code>
        <span className={line.win ? "os-win:hidden" : undefined}>{line.text}</span>
        {line.win && <span className="hidden os-win:inline">{line.win}</span>}
      </code>
      <span className="do-body">
        <span aria-live="polite">{copied ? line.done : line.body}</span>
        <span className="do-pill">{copied ? "Copied" : "Copy"}</span>
      </span>
    </button>
  );
}

/** On a phone the doors are above each other, and one is open at a time. */
export function DoorsSheet(props: SheetProps) {
  const [door, setDoor] = useState<number | null>(0);
  return (
    <SheetFrame {...props} className="do-root px-3 pt-2 pb-6 sm:px-6">
      {[...DOORS, null].map((d, i) => {
        const on = door === i;
        return (
          <section key={d?.title ?? "setup"} className="do-slide" data-open={on || undefined} style={{ "--ink": d ? inkOf(d.products[0].slug) : "var(--subtle)" } as CSSProperties}>
            <button type="button" aria-expanded={on} onClick={() => setDoor(on ? null : i)}>
              <span className="min-w-0 flex-1">
                <span className="block text-[17px] font-semibold tracking-[-0.025em] text-fg">{d?.title ?? "Set it up"}</span>
                <span className="mt-0.5 block truncate text-[13px] text-muted">{d ? d.products.map((e) => e.name).join(", ") : "With your agent, in a terminal, over MCP"}</span>
              </span>
              {d && (
                <span aria-hidden className="do-marks">
                  {d.products.map((e) => (
                    <Mark key={e.slug} slug={e.slug} size={18} />
                  ))}
                </span>
              )}
              <ChevronDown aria-hidden className={`size-4 shrink-0 text-subtle transition-transform duration-200 ${on ? "rotate-180" : ""}`} strokeWidth={1.5} />
            </button>
            <div className="do-fold" inert={!on}>
              <div>
                {d
                  ? d.products.map((e) => (
                      <Link key={e.slug} href={productHref(e.slug)} className="do-link">
                        <Mark slug={e.slug} size={24} />
                        <span className="min-w-0 flex-1">
                          <span className="block text-[15px] font-medium text-fg">{e.name}</span>
                          <span className="block text-[13px] leading-snug text-muted">{e.what}</span>
                        </span>
                        <ArrowRight aria-hidden className="size-4 shrink-0 text-subtle" strokeWidth={1.5} />
                      </Link>
                    ))
                  : SETUP.map((l) => <PhoneLine key={l.id} line={l} />)}
              </div>
            </div>
          </section>
        );
      })}
      <div className="px-3">
        <SheetTail stars={props.stars} />
      </div>
    </SheetFrame>
  );
}

function PhoneLine({ line }: { line: SetupLine }) {
  const { copied, copy } = useCopyLine(line);
  return (
    <button type="button" onClick={copy} className="do-link w-full text-left">
      <line.icon className="size-5 shrink-0 text-muted" strokeWidth={1.5} />
      <span className="min-w-0 flex-1" aria-live="polite">
        <span className="block text-[15px] font-medium text-fg">{line.title}</span>
        <span className={`block text-[13px] leading-snug ${copied ? "text-ok" : "text-muted"}`}>{copied ? line.done : line.body}</span>
      </span>
      <span className="do-pill">{copied ? "Copied" : "Copy"}</span>
    </button>
  );
}
