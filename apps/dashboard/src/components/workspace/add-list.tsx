import { ClipboardPaste, KeyRound, LayoutTemplate } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { walkArrows } from "@/components/menu-keys";
import type { ResourceKind, WorkspaceProject } from "@/lib/workspace-api";
import { TEMPLATES } from "@/lib/templates";
import { CREATABLE, KIND_BLURB, KIND_LABEL, resourceKey, type ResourceView } from "@/lib/workspace-resources";
import type { WorkspaceState } from "@/lib/workspace-store";
import { KindTile } from "./kind";
import { Group, PickRow, SearchField, Tile } from "./pick-row";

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
  onTemplate,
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
  /** Opens New service on its templates. */
  onTemplate: () => void;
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
  // Templates deploy through the deploy page; a database one (MySQL, MongoDB, RabbitMQ) is offered with the
  // databases. The apps are one row (their list is New service's), each by its name once it's searched for.
  const fromTemplates = ws.kinds.has("service") ? TEMPLATES.filter((t) => match(`${t.name} ${t.blurb} template${t.database ? " database" : ""}`)) : [];
  const searched = !!q.trim();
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
      <div className="h-3 shrink-0" />
      <SearchField
        ref={input}
        value={q}
        onChange={setQ}
        onEnter={() => {
          if (kinds[0]) onNew(kinds[0]);
          else if (repo) onRepo();
          else if (secrets && onSecret) onSecret("secret");
          else if (mcp) onMcp!();
          else if (loose[0]) onAttach(loose[0]);
        }}
        placeholder={`Add to ${project.name}`}
        label={`Add to ${project.name}`}
      />
      <div className={`overflow-y-auto px-1.5 pb-1.5 [scrollbar-width:none] ${inline ? "" : "max-h-[400px]"}`}>
        {(repo || deploy.length + templates.length > 0) && <Group>Code</Group>}
        {deploy.map((k) => (
          <Option key={k} icon={<KindTile kind={k} />} title={KIND_LABEL[k]} sub="Repository, image or folder" onClick={() => onNew(k)} />
        ))}
        {repo && <Option icon={<KindTile kind="repo" />} title={KIND_LABEL.repo} sub={KIND_BLURB.repo} onClick={onRepo} />}
        {templates.length > 0 &&
          (searched ? (
            templates.map((t) => <Option key={t.id} icon={<TemplateTile />} title={t.name} sub={t.blurb} href={templateHref(t.id)} />)
          ) : (
            <Option icon={<TemplateTile />} title="Template" sub={`${templates.slice(0, 3).map((t) => t.name).join(", ")}…`} onClick={onTemplate} />
          ))}
        {data.length + dbTemplates.length > 0 && <Group>Databases and storage</Group>}
        {data.map((k) => (
          <Option key={k} icon={<KindTile kind={k} />} title={KIND_LABEL[k]} sub={KIND_BLURB[k]} onClick={() => onNew(k)} />
        ))}
        {dbTemplates.map((t) => (
          <Option key={t.id} icon={<KindTile kind="service" />} title={t.name} sub="As a service" tip={`${t.blurb}, with ${t.with}`} href={templateHref(t.id)} />
        ))}
        {secrets && (
          <>
            <Group>Configuration</Group>
            {onSecret ? (
              <>
                <Option icon={<Tile><KeyRound className="size-3.5" /></Tile>} title="Secret or variable" sub="Per environment" onClick={() => onSecret("secret")} />
                <Option icon={<Tile><ClipboardPaste className="size-3.5" /></Tile>} title="Paste a .env" sub="Many at once" onClick={() => onSecret("paste")} />
              </>
            ) : (
              <Option icon={<Tile><KeyRound className="size-3.5" /></Tile>} title="Secrets and variables" sub="Per environment" href={`/dashboard/projects/${project.id}/secrets`} />
            )}
          </>
        )}
        {mcp && (
          <>
            <Group>For your agents</Group>
            <Option icon={<KindTile kind="mcp_upstream" />} title={KIND_LABEL.mcp_upstream} sub="Another server's tools" onClick={onMcp} />
          </>
        )}
        {loose.length > 0 && <Group>Not in a project</Group>}
        {loose.map((v) => (
          <Option key={resourceKey(v)} icon={<KindTile kind={v.kind} />} title={v.name} sub={KIND_LABEL[v.kind]} tip={`${KIND_LABEL[v.kind]} · ${v.sub}`} onClick={() => onAttach(v)} />
        ))}
        {nothing && <p className="px-2 py-3 text-[12.5px] text-muted">Nothing matches.</p>}
      </div>
    </div>
  );
}

const TemplateTile = () => (
  <Tile>
    <LayoutTemplate className="size-3.5" />
  </Tile>
);

/** A row: what it is, and a phrase about it. */
export function Option({ icon, title, sub, tip, onClick, href }: { icon: React.ReactNode; title: string; sub: string; tip?: string; onClick?: () => void; href?: string }) {
  return <PickRow mark={icon} title={<span className="font-medium">{title}</span>} sub={sub} tip={tip ?? sub} onClick={onClick} href={href} />;
}
