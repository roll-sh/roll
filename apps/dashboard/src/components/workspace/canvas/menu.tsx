import { ArrowRightLeft, ArrowUpRight, Cable, Check, CircleArrowUp, Copy, Layers, PanelRight, Pin, PinOff, Plus, Share2, Unplug, Users } from "lucide-react";
import { useRef, useState } from "react";
import { useSession } from "@/lib/accounts-session";
import { copyPlain, copySecret } from "@/lib/clipboard";
import { noticeFailed } from "@/lib/notice";
import { api } from "@/lib/roll-api";
import { isPinned, pin, unpin, useShortcuts } from "@/lib/shortcuts";
import { useWorkspace } from "@/lib/workspace-store";
import type { ResourceView } from "@/lib/workspace-resources";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuSub, MenuSubPopup, MenuSubTrigger } from "../../agents/ui/menu";
import { opensPage } from "../../resource/page";
import { placesOf } from "../../resource/places";
import type { Point } from "./geometry";
import { address, type Says } from "./facts";
import type { May } from "../may";

export type MenuAt = { key: string; at: Element | Point };
/** What a card's "…" leads to. What isn't there, this person may not do, or this card hasn't got. */
export type CardMenu = {
  /** A place they may not open isn't listed, nor a deploy they may not make. */
  may: May;
  open: (key: string, at?: { place?: string; item?: string; env?: string }) => void;
  connect?: (key: string) => void;
  deploy?: (key: string) => void;
  addSecret?: () => void;
  takeOff?: (key: string) => (() => void) | undefined;
  /** The projects it could go to instead of this one. */
  goesTo?: (key: string) => readonly WorkspaceProject[];
  move?: (key: string, to: WorkspaceProject) => void;
  /** Shares it with another project. `with`: how many have it already. */
  share?: (key: string) => { with: number; run: () => void } | undefined;
  /** Opens it to the project's people, where they can't open it yet. */
  letIn?: (key: string) => (() => void) | undefined;
};

/** A connection string with its password, as its page copies it: asked for the moment it's copied, and kept nowhere. */
const logins: { [kind in ResourceView["kind"]]?: (ref: string) => Promise<string> } = {
  postgres: async (ref) => {
    const { mainOf, uriOf } = await import("../../resource/postgres/data");
    return uriOf(ref, mainOf(await api.project(ref))!.id);
  },
  redis: async (ref) => (await (await import("../../resource/redis/data")).accessOf(ref)).url,
};
/** What Copy says and does. Whoever may not see the password gets the address, never one that doesn't work. */
function copyOf(view: ResourceView, reveals: boolean): { name: string; copy: () => Promise<void> } {
  const login = reveals && logins[view.kind];
  if (login) return { name: "Copy connection", copy: () => copySecret(login(view.ref)) };
  if (view.kind === "repo") return { name: "Copy clone command", copy: () => copyPlain(view.copy ?? view.connect!) };
  const at = view.connect!;
  return { name: "Copy address", copy: () => copyPlain(/^https?:/.test(at) ? at : address(at).split("?")[0]) };
}

/** A card's own menu, at its "…" or where it was right-clicked. */
export function CardMenuAt({ on, of, connects, does, close }: { on: MenuAt | undefined; of: (key: string) => { says: Says; view?: ResourceView } | undefined; connects: (key: string) => boolean; does: CardMenu; /** The event, where somebody closed it. */ close: (by?: Event) => void }) {
  const [copied, setCopied] = useState(false);
  // Kept while it fades out.
  const [last, setLast] = useState(on);
  /** What it opens (a page, a question, Add's field) has the keyboard, and gives it back to the card. */
  const gave = useRef(false);
  if (on && on !== last) {
    gave.current = false;
    setLast(on);
  }
  const { at, key = "" } = on ?? last ?? {};
  const { says, view } = of(key) ?? {};
  const el = at && "nodeType" in at ? at : undefined;
  // Deleted, its product is off here, or not open to this person: nothing in it to reach.
  const gone = view?.state === "missing" || view?.state === "off" || view?.state === "closed";
  const places = says && !gone && opensPage(says.kind) ? placesOf(says.kind, does.may.card(says.kind, key)).filter((p) => !p.more).slice(1) : [];
  const to = (!gone && view && does.goesTo?.(key)) || [];
  const owners = new Set(to.map((p) => p.owner ?? "")).size;
  const deploys = !!does.deploy && !!view?.toDeploy?.some((env) => does.may.deploys(key, env));
  const off = does.takeOff?.(key);
  const lets = !gone && view ? does.letIn?.(key) : undefined;
  const shares = !gone && view ? does.share?.(key) : undefined;
  const adds = !!does.addSecret && says?.kind === "secrets";
  const joins = !!does.connect && connects(key);
  const copy = view?.connect && !gone ? copyOf(view, does.may.on(key, "reveal")) : undefined;
  const card = () => document.querySelector<HTMLElement>(`[data-card-key="${CSS.escape(key)}"] button`);
  const opens = (run: () => void) => () => {
    gave.current = true;
    card()?.focus({ preventScroll: true });
    run();
  };
  return (
    <Menu open={!!on && !!says} onOpenChange={(open, { event }) => !open && close(event)}>
      <MenuPopup
        className="w-52"
        align={el ? "end" : "start"}
        sideOffset={el ? 6 : 0}
        anchor={el ?? (at && { getBoundingClientRect: () => DOMRect.fromRect({ ...(at as Point), width: 0, height: 0 }) })}
        finalFocus={() => (gave.current ? false : card())}
      >
        <MenuItem onClick={opens(() => does.open(key))}>
          <PanelRight strokeWidth={1.5} /> Open
        </MenuItem>
        {places.map((p) => (
          <MenuItem key={p.id} onClick={opens(() => does.open(key, { place: p.id }))}>
            <ArrowUpRight strokeWidth={1.5} /> {p.name}
          </MenuItem>
        ))}
        {!!says?.envs?.length && (
          <MenuSub>
            <MenuSubTrigger>
              <Layers strokeWidth={1.5} /> Open an environment
            </MenuSubTrigger>
            <MenuSubPopup>
              {says.envs.map((e) => (
                <MenuItem key={e.slug} onClick={opens(() => does.open(key, { env: e.slug }))}>
                  {e.name} <span className="ml-auto pl-4 text-muted">{e.secrets}</span>
                </MenuItem>
              ))}
            </MenuSubPopup>
          </MenuSub>
        )}
        {(deploys || adds || joins || copy) && <MenuSeparator />}
        {deploys && (
          <MenuItem onClick={opens(() => does.deploy!(key))}>
            <CircleArrowUp strokeWidth={1.5} /> Deploy its changes
          </MenuItem>
        )}
        {adds && (
          <MenuItem onClick={opens(does.addSecret!)}>
            <Plus strokeWidth={1.5} /> Add a secret
          </MenuItem>
        )}
        {joins && (
          <MenuItem onClick={opens(() => does.connect!(key))}>
            <Cable strokeWidth={1.5} /> {says?.kind === "repo" ? "Deploy…" : "Connect to…"}
          </MenuItem>
        )}
        {copy && (
          <MenuItem
            closeOnClick={false}
            onClick={() =>
              void copy.copy().then(() => {
                setCopied(true);
                setTimeout(() => {
                  setCopied(false);
                  close();
                }, 700);
              }, (e) => {
                close();
                noticeFailed("Couldn't copy it", e);
              })
            }
          >
            {copied ? <Check strokeWidth={1.5} /> : <Copy strokeWidth={1.5} />} {copied ? "Copied" : copy.name}
          </MenuItem>
        )}
        {view && !gone && <Pinned view={view} />}
        {off && says?.kind !== "secrets" && (
          <>
            <MenuSeparator />
            {lets && (
              <MenuItem onClick={opens(lets)}>
                <Users strokeWidth={1.5} /> Let the members in…
              </MenuItem>
            )}
            {shares && (
              <MenuItem onClick={opens(shares.run)}>
                <Share2 strokeWidth={1.5} /> {shares.with ? `Shared with ${shares.with} ${shares.with === 1 ? "project" : "projects"}…` : "Share…"}
              </MenuItem>
            )}
            {/* An app's own settings say what goes along with it, and what doesn't. */}
            {says?.kind === "service" && to.length > 0 && (
              <MenuItem onClick={opens(() => does.open(key, { place: "settings", item: "about" }))}>
                <ArrowRightLeft strokeWidth={1.5} /> Move to another project…
              </MenuItem>
            )}
            {says?.kind !== "service" && to.length === 1 && (
              <MenuItem onClick={opens(() => does.move!(key, to[0]))}>
                <ArrowRightLeft strokeWidth={1.5} /> Move to {to[0].name}…
              </MenuItem>
            )}
            {says?.kind !== "service" && to.length > 1 && (
              <MenuSub>
                <MenuSubTrigger>
                  <ArrowRightLeft strokeWidth={1.5} /> Move to
                </MenuSubTrigger>
                <MenuSubPopup>
                  {to.map((p) => (
                    <MenuItem key={p.id} onClick={opens(() => does.move!(key, p))}>
                      <span className="truncate">{p.name}</span>
                      {owners > 1 && p.org && <span className="ml-auto truncate pl-4 text-muted">{p.org.display_name || p.org.name}</span>}
                    </MenuItem>
                  ))}
                </MenuSubPopup>
              </MenuSub>
            )}
            <MenuItem onClick={opens(off)}>
              <Unplug strokeWidth={1.5} /> Take off the canvas
            </MenuItem>
          </>
        )}
      </MenuPopup>
    </Menu>
  );
}

/** What's on an organisation's canvas, in a person's own view too (docs/workspace.md, "Shortcuts"). */
function Pinned({ view: { kind, ref, name } }: { view: ResourceView }) {
  const ws = useWorkspace();
  const session = useSession();
  const shortcuts = useShortcuts();
  if (session.status !== "signed_in" || shortcuts.status === "none" || !ws.projects.some((p) => p.owner?.startsWith("org_") && p.resources.some((r) => r.kind === kind && r.ref === ref && !r.shared_from))) return null;
  const on = isPinned(shortcuts, kind, ref);
  return (
    <MenuItem onClick={() => void (on ? unpin(kind, ref) : pin(kind, ref)).catch((e) => noticeFailed(`Couldn't ${on ? "unpin" : "pin"} ${name}`, e))}>
      {on ? <PinOff strokeWidth={1.5} /> : <Pin strokeWidth={1.5} />} {on ? "Unpin from your view" : "Pin to your view"}
    </MenuItem>
  );
}
