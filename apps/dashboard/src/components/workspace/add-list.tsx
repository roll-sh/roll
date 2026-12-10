import { ChevronRight, ClipboardPaste, KeyRound, Search } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { Link } from "@/components/link";
import { walkArrows } from "@/components/menu-keys";
import type { ResourceKind, WorkspaceProject } from "@/lib/workspace-api";
import { TEMPLATES } from "@/lib/templates";
import { CREATABLE, KIND_BLURB, KIND_LABEL, resourceKey, type ResourceView } from "@/lib/workspace-resources";
import type { WorkspaceState } from "@/lib/workspace-store";
import { KindTile } from "./kind";

/**
 * Everything a project can take, as one searchable list (Railway's "What can we help with?", Linear's
 * command menu): deploy your code (a service, a template), a repository (from GitHub, or a new
 * one on roll), a database or storage, a secret or a pasted .env, an MCP server for its agents
 * (its admins), or (in the menu) something already made that's in no project yet. The empty
 * project shows it inline; "Add", a right-click or a double-click on the canvas opens it as a menu.
 */
export function AddList({
  ws,
  project,
  open = true,
  inline = false,
  onNew,
  onAttach,
  onRepo,
  onMcp,
  onSecret,
}: {
  ws: WorkspaceState;
  project: WorkspaceProject;
  /** Shown (the menu's state): the search clears and takes focus each time it opens. */
  open?: boolean;
  /** On the empty canvas: templates as well, and no height limit of a menu. */
  inline?: boolean;
  onNew: (k: ResourceKind) => void;
  onAttach: (v: ResourceView) => void;
  /** Opens the repository sheet: one from GitHub, a new one, or one roll already has. */
  onRepo: () => void;
  /** Registers an MCP server in the project: only for its admins (absent otherwise). */
  onMcp?: () => void;
  /** Adds a secret, or pastes a .env, on the canvas (absent where the canvas can't read the project's secrets: the list links to their page). */
  onSecret?: (how: "secret" | "paste") => void;
}) {
  const [q, setQ] = useState("");
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (!open) return;
    setQ("");
    if (!inline) requestAnimationFrame(() => input.current?.focus());
  }, [open, inline]);

  const match = (s: string) => s.toLowerCase().includes(q.trim().toLowerCase());
  const placed = new Set(ws.projects.flatMap((p) => p.resources.map(resourceKey)));
  const kinds = CREATABLE.filter((k) => ws.kinds.has(k) && match(KIND_LABEL[k] + KIND_BLURB[k]));
  const deploy = kinds.filter((k) => k === "service");
  const data = kinds.filter((k) => k !== "service");
  // Templates deploy through the deploy page; a database one (MySQL, MongoDB, RabbitMQ) is offered with the databases,
  // the apps as a line under Service. Both whatever the canvas holds: they were on the empty one only.
  const fromTemplates = ws.kinds.has("service") ? TEMPLATES.filter((t) => match(`${t.name} ${t.blurb} template${t.database ? " database" : ""}`)) : [];
  const templates = fromTemplates.filter((t) => !t.database);
  const dbTemplates = fromTemplates.filter((t) => t.database);
  const templateHref = (id: string) => `/dashboard/deploy?template=${encodeURIComponent(id)}&project=${encodeURIComponent(project.id)}`;
  const repo = ws.kinds.has("repo") && match(`${KIND_LABEL.repo} ${KIND_BLURB.repo} git github code source connect import`);
  const secrets = match("secrets environment variables env config keys");
  const mcp = !!onMcp && match(`${KIND_LABEL.mcp_upstream} agents tools gateway`);
  // Something already made in no project: the menu's (an empty canvas starts from what's new).
  const loose = inline ? [] : [...ws.inventory.values()].filter((v) => !placed.has(resourceKey(v)) && match(v.name + KIND_LABEL[v.kind]));
  const nothing = !kinds.length && !fromTemplates.length && !repo && !secrets && !mcp && !loose.length;

  // Arrows walk the search and the options (Linear's command menu): down from the search into the
  // list, up from the first option back to the search. Enter or Space on an option picks it.
  return (
    <div className="contents" onKeyDown={walkArrows}>
      <div className="flex items-center gap-2 border-b border-line px-3 py-2.5 text-subtle">
        <Search className="size-3.5 shrink-0" />
        <input
          ref={input}
          value={q}
          onChange={(e) => setQ(e.target.value)}
          onKeyDown={(e) => {
            if (e.key !== "Enter") return;
            if (kinds[0]) onNew(kinds[0]);
            else if (repo) onRepo();
            else if (secrets && onSecret) onSecret("secret");
            else if (mcp) onMcp!();
            else if (loose[0]) onAttach(loose[0]);
          }}
          placeholder={`Add to ${project.name}…`}
          aria-label={`Add to ${project.name}`}
          className="min-w-0 flex-1 bg-transparent text-[12.5px] text-fg outline-none placeholder:text-subtle"
        />
      </div>
      <div className={`overflow-y-auto p-1 [scrollbar-width:none] ${inline ? "" : "max-h-[360px]"}`}>
        {deploy.length + templates.length > 0 && <Group>Deploy your code</Group>}
        {deploy.map((k) => (
          <Option key={k} icon={<KindTile kind={k} />} title={KIND_LABEL[k]} sub="From a repository, an image or a folder" right="$0 idle" onClick={() => onNew(k)} />
        ))}
        {templates.length > 0 && (
          <div className="flex flex-wrap items-center gap-1 px-2 pt-0.5 pb-1.5 pl-[2.625rem]">
            <span className="mr-0.5 text-[11px] text-subtle">or a template:</span>
            {templates.map((t) => (
              <Link
                key={t.id}
                href={templateHref(t.id)}
                title={`${t.blurb} · ${t.with}`}
                className="inline-flex items-center min-h-6 rounded-md border border-line-2 px-1.5 py-0.5 text-[11.5px] text-muted transition-colors hover:border-line-3 hover:text-fg"
              >
                {t.name}
              </Link>
            ))}
          </div>
        )}
        {repo && (
          <>
            <Group>Code</Group>
            <Option icon={<KindTile kind="repo" />} title={KIND_LABEL.repo} sub={KIND_BLURB.repo} onClick={onRepo} />
          </>
        )}
        {data.length + dbTemplates.length > 0 && <Group>Databases and storage</Group>}
        <div className={inline ? "grid sm:grid-cols-2" : ""}>
          {data.map((k) => (
            <Option key={k} icon={<KindTile kind={k} />} title={KIND_LABEL[k]} sub={KIND_BLURB[k]} right={inline ? undefined : "$0 idle"} onClick={() => onNew(k)} />
          ))}
          {dbTemplates.map((t) => (
            <Option key={t.id} icon={<KindTile kind="service" />} title={t.name} sub={`${t.blurb} · runs as a service, with ${t.with}`} href={templateHref(t.id)} />
          ))}
        </div>
        {secrets && (
          <>
            <Group>Configuration</Group>
            {onSecret ? (
              <div className={inline ? "grid sm:grid-cols-2" : ""}>
                <Option icon={<Tile><KeyRound className="size-3.5" /></Tile>} title="Secret or variable" sub="One value per environment, sealed" onClick={() => onSecret("secret")} />
                <Option icon={<Tile><ClipboardPaste className="size-3.5" /></Tile>} title="Paste a .env" sub="Many at once, or a Doppler export" onClick={() => onSecret("paste")} />
              </div>
            ) : (
              <Option icon={<Tile><KeyRound className="size-3.5" /></Tile>} title="Secrets and variables" sub="Per environment: development, staging, production" href={`/dashboard/projects/${project.id}/secrets`} />
            )}
          </>
        )}
        {mcp && (
          <>
            <Group>For your agents</Group>
            <Option icon={<KindTile kind="mcp_upstream" />} title={KIND_LABEL.mcp_upstream} sub="Another MCP server's tools, through roll's gateway" onClick={onMcp} />
          </>
        )}
        {loose.length > 0 && <Group>Not in a project</Group>}
        {loose.map((v) => (
          <Option key={resourceKey(v)} icon={<KindTile kind={v.kind} />} title={v.name} sub={`${KIND_LABEL[v.kind]} · ${v.sub}`} onClick={() => onAttach(v)} />
        ))}
        {nothing && <p className="px-2 py-3 text-[12px] text-subtle">Nothing matches.</p>}
      </div>
    </div>
  );
}

export const Tile = ({ children }: { children: ReactNode }) => <span className="grid size-6 shrink-0 place-items-center rounded-md border border-line-2 bg-raised text-fg inset-shadow-highlight">{children}</span>;

export const Group = ({ children }: { children: ReactNode }) => <div className="px-2 pt-2 pb-1 text-[10.5px] font-medium text-subtle first:pt-1">{children}</div>;

/** A row: a button, or a link when it goes to another page (`href`). */
export function Option({ icon, title, sub, right, onClick, href }: { icon: ReactNode; title: string; sub: string; right?: string; onClick?: () => void; href?: string }) {
  const body = (
    <>
      {icon}
      <span className="min-w-0 flex-1 leading-tight">
        <span title={title} className="block truncate text-[12.5px] font-medium">{title}</span>
        <span title={sub} className="block truncate text-[11px] text-subtle">{sub}</span>
      </span>
      {right && <span className="font-mono text-[10.5px] text-subtle">{right}</span>}
      {href && <ChevronRight className="size-3.5 text-subtle" />}
    </>
  );
  const cls = "flex w-full items-center gap-2.5 rounded-lg px-2 py-1.5 text-left transition-colors hover:bg-fg/[0.05] focus-visible:bg-fg/[0.07]";
  return href ? (
    <Link href={href} className={cls}>
      {body}
    </Link>
  ) : (
    <button type="button" onClick={onClick} className={cls}>
      {body}
    </button>
  );
}
