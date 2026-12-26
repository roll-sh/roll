import { Activity, memo, startTransition, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, Suspense, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { FolderPlus, Pin, PinOff, Unplug } from "lucide-react";
import { useReducedMotion } from "@roll/brand";
import { AgentsLayer } from "@/components/agents/ui/layer";
import { useSession } from "@/lib/accounts-session";
import { askFirst, Look, Looking } from "@/lib/known";
import { noticeFailed } from "@/lib/notice";
import { useProjectCan } from "@/lib/project-can";
import { keyTaken, offerAt } from "@/lib/opened";
import { isPinned, pin, unpin, useShortcuts } from "@/lib/shortcuts";
import { useTitle } from "@/lib/use-title";
import type { Service } from "@/lib/apps-api";
import type { ProjectCan, WorkspaceProject } from "@/lib/workspace-api";
import { mainEnvironment } from "@/lib/apps-services";
import { Here, type Address } from "./address";
import { Apart } from "./apart";
import { calm, canvasOf, cardAt, cardOf, inView } from "./calm";
import { ResourcePage } from "./head";
import { useCovers, usePanel } from "./coming";
import { OpenCard, type User } from "./open";
import { losesOnce } from "./once";
import { Opened } from "./opening";
import { canOf, comes, loadPage, opensIn, opensPage, pageOf, type Action, type PageCard } from "./page";
import { Closed, Gone, Off } from "./states";
import { ADD, labelOf } from "./top-row";
import { onDemand } from "../on-demand";
import { asksSettings } from "../workspace/settings/open";
import "./resource.css";

type Sheet = {
  card: PageCard;
  search: string;
  address: Address;
  project: WorkspaceProject;
  said?: ProjectCan;
  usedBy: readonly User[];
  /** Its page is drawn, and not just its top row. */
  drawn: boolean;
  up: boolean;
  close: () => void;
  remove?: (card: PageCard) => void;
  add?: () => void;
};
const nowhere = {};
/** What stands where its page would be, when there's nothing to ask about it. */
const LostCard = onDemand(() => import("../workspace/lost-card").then((m) => m.LostCard));
const instead = { missing: <Gone />, off: <Off />, closed: <Closed /> };
const alone = (said: ReactNode) => <ResourcePage places={nowhere}>{said}</ResourcePage>;
const nobody: readonly User[] = [];
/** One more each time they lose the right to open what's in it, or in one of its environments. */
function useNoLonger(opens: ReadonlyMap<string, boolean>) {
  const [was, set] = useState({ opens, lost: 0 });
  const less = [...was.opens].some(([e, may]) => may && !(opens.get(e) ?? opens.get("")));
  if (was.opens !== opens) set({ opens, lost: was.lost + Number(less) });
  return was.lost + Number(less);
}
/** One page, drawn again only when something it shows changed. */
const Sheet = memo(function Sheet({ card, search, address, project, said, usedBy, drawn, up, close, remove, add }: Sheet) {
  const [look] = useState(() => new Look());
  useEffect(() => {
    look.set(up);
    // Hidden behind another page, or gone.
    return () => look.set(false);
  }, [look, up]);
  const here = useMemo(() => ({ address, search }), [address, search]);
  const can = useMemo(() => canOf(card.kind, project.role, said, card.key), [card.kind, card.key, project.role, said]);
  // What was open closes with the right to it, and nothing opens by itself when that's back: the page starts anew.
  const lost = useNoLonger(useMemo(() => opensIn(can, said, card.key), [can, said, card.key]));
  const off = useMemo(() => (remove && card.kind !== "secrets" && card.state !== "off" ? () => remove(card) : undefined), [remove, card]);
  const actions = useCardActions(card, project, off, add);
  const open = useMemo(() => ({ card, project, can, usedBy, actions, close, remove: off }), [card, project, can, usedBy, actions, close, off]);
  const Page = drawn && !(card.state in instead) ? pageOf(card.kind)?.Page : undefined;
  return (
    <Here value={here}>
      <OpenCard value={open}>
        <Looking value={look}>
          <AgentsLayer>{Page ? <Apart key={lost} around={alone}><Page card={card} project={project} can={can} /></Apart> : card.state in instead ? <ResourcePage places={nowhere}>{instead[card.state as keyof typeof instead]}</ResourcePage> : <ResourcePage />}</AgentsLayer>
        </Looking>
      </OpenCard>
    </Here>
  );
});

/** What any card's page can do besides its own. */
function useCardActions(card: PageCard, project: WorkspaceProject, remove?: () => void, add?: () => void): readonly Action[] {
  const session = useSession();
  const shortcuts = useShortcuts();
  const { ref, name } = card;
  const kind = card.kind === "secrets" ? null : card.kind;
  // Something on an organisation's canvas can be pinned to the person's own view (docs/workspace.md, "Shortcuts").
  const pinnable = !!kind && !!project.owner?.startsWith("org_") && session.status === "signed_in" && shortcuts.status !== "none";
  const pinned = !!kind && isPinned(shortcuts, kind, ref);
  return useMemo(() => {
    const all: Action[] = [];
    if (pinnable && kind)
      all.push({
        id: "pin",
        name: pinned ? "Unpin from your view" : "Pin to your view",
        icon: pinned ? PinOff : Pin,
        run: () => void (pinned ? unpin(kind, ref) : pin(kind, ref)).catch((e) => noticeFailed(`Couldn't ${pinned ? "unpin" : "pin"} ${name}`, e)),
      });
    if (add) all.push({ id: ADD, name: "Add to a project", icon: FolderPlus, also: "put on a canvas move", run: add });
    if (remove) all.push({ id: "remove", name: "Take off the canvas", icon: Unplug, also: "remove from project", run: remove });
    return all;
  }, [pinnable, pinned, kind, ref, name, remove, add]);
}

/** A card the address names and the canvas doesn't have. One that was just added gets a moment to arrive. */
function useLost(id: string) {
  const [lost, set] = useState("");
  useEffect(() => {
    const t = setTimeout(() => set(id), id ? 1200 : 0);
    return () => clearTimeout(t);
  }, [id]);
  return !!id && lost === id;
}

/** The keys that scroll. A browser gives them to what has the focus: on an opened page that's nothing, or a button over the place. */
const scrolls = new Set([" ", "PageUp", "PageDown", "Home", "End", "ArrowUp", "ArrowDown"]);
const overIt = "body, .rp-page, .rp-body, .rp-page :is(a, button):not(.rp-body *)";
/** Gives the keyboard to the part of an open page that scrolls: its place, or the largest in it. */
function toScroll(id: string) {
  const all = document.querySelectorAll<HTMLElement>(`.rp-page[data-page="${CSS.escape(id)}"] .rp-body, .rp-page[data-page="${CSS.escape(id)}"] .rp-body *`);
  const size = (el: HTMLElement) => el.clientWidth * el.clientHeight;
  const [to] = [...all].filter((el) => el.scrollHeight > el.clientHeight + 1 && /auto|scroll/.test(getComputedStyle(el).overflowY)).sort((a, z) => size(z) - size(a));
  if (!to) return;
  if (!to.hasAttribute("tabindex")) {
    to.tabIndex = -1;
    to.style.outline = "none";
  }
  to.focus({ preventScroll: true });
}

/** So many pages are drawn before anybody points at their cards: each asks its product a few things, and stays in memory. */
const mostDrawn = 16;

type Props = {
  address: Address;
  project: WorkspaceProject;
  /** The canvas's cards, by key. */
  cards: ReadonlyMap<string, PageCard>;
  /** The project's services, which say what they use. */
  services?: readonly Service[] | null;
  /** Takes a card off the canvas, for whoever may. */
  remove?: (card: PageCard) => void;
  /** Of what's in no project: puts it into one. */
  add?: () => void;
};
/**
 * The page of whichever card is open, over the canvas and its bar. Every page in view is drawn out of
 * sight while nothing else happens, so opening one only moves things.
 */
export function ResourcePages({ address, project, cards, services, remove, add }: Props) {
  const reduce = useReducedMotion();
  const { said: may } = useProjectCan(project);
  const search = useSyncExternalStore(address.subscribe, address.get, address.get);
  const nodes = useMemo(() => new Map([...cards].filter(([, c]) => opensPage(c.kind))), [cards]);
  const asked = address.card() ?? "";
  const open = nodes.has(asked) ? asked : "";
  const away = !!asked && !cards.has(asked);
  const lost = useLost(away ? asked : "");

  // The services are read again and again: this is only new when what it says is.
  const said = JSON.stringify((services ?? []).flatMap((s) => (s.links ?? []).map((l) => [`${l.kind}:${l.ref}`, { id: s.id, name: s.name, environment: mainEnvironment(s)?.name ?? "production" }])));
  const users = useMemo(() => {
    const by = new Map<string, User[]>();
    for (const [key, user] of JSON.parse(said) as [string, User][]) by.set(key, [...(by.get(key) ?? []), user]);
    return by;
  }, [said]);

  const [shown, setShown] = useState({ id: "", closing: false, still: false, anew: false });
  // Came with the address, so there was no card to grow out of.
  const came = useRef(!!asked);
  if (open ? shown.id !== open || shown.closing : shown.id && !shown.closing) {
    setShown(open ? { id: open, closing: false, still: came.current, anew: shown.closing ? shown.id !== open : !shown.id } : { ...shown, closing: true, still: false });
    came.current = false;
  }
  const close = useCallback(() => address.close(), [address]);
  const at = nodes.get(open);
  // What somebody had open when somebody else deleted it, or took it off.
  const had = useRef({ id: "", name: "" });
  if (at) had.current = { id: open, name: at.name || labelOf(at.kind) };
  // The project's settings, over the canvas, say so themselves.
  useTitle(at ? (at.name || labelOf(at.kind)) + (address.only ? "" : ` · ${project.name}`) : asksSettings(search) ? null : project.name);

  const [drawn, setDrawn] = useState<readonly string[]>([]);
  const drawnNow = useRef(drawn);
  drawnNow.current = drawn;
  const [near, setNear] = useState("");
  const draw = useCallback(async (card: PageCard, ask: "" | "near" | "first" = "near") => {
    const there = !(card.state in instead);
    const { before } = await (there && !ask ? comes(card.kind, card.ref) : loadPage(card.kind));
    if (before && ask && there) ask === "first" ? askFirst(() => before(card.ref)) : before(card.ref);
    startTransition(() => setDrawn((all) => (all.includes(card.key) ? all : [...all, card.key])));
  }, []);
  useEffect(() => {
    const card = nodes.get(shown.id);
    if (card && !drawn.includes(card.key)) void draw(card, "");
  }, [shown.id, nodes, drawn, draw]);

  // Over the project's own bar too, so what's open has the whole panel.
  const [panel, find] = usePanel();
  useCovers(panel, !!shown.id && !shown.closing);
  // The keyboard goes along: into the page, and back to its card.
  const done = useCallback(() => {
    setShown((s) => {
      address.rest(s.id);
      return { id: "", closing: false, still: false, anew: false };
    });
  }, [address]);
  // Its card went away while it closed, and with it the page that would have said so.
  const gone = shown.closing && !nodes.has(shown.id);
  useEffect(() => {
    if (gone) done();
  }, [gone, done]);
  const left = useRef("");
  useEffect(() => {
    const at = document.activeElement;
    const free = !at || at === document.body || !!at.closest(".rp-page, [data-canvas], [inert], [role=menu]");
    if (shown.id) {
      left.current = shown.id;
      const page = document.querySelector<HTMLElement>(`.rp-page[data-page="${CSS.escape(shown.id)}"]`);
      // A form it opened with has the keyboard already.
      if (!shown.closing && free && !page?.contains(at)) page?.focus({ preventScroll: true });
      return;
    }
    if (left.current && free) cardOf(left.current)?.focus({ preventScroll: true });
    left.current = "";
  }, [shown.id, shown.closing]);
  // A page that came with the address stands before the canvas does.
  const [canvas, setCanvas] = useState<HTMLElement | null>(null);
  useLayoutEffect(() => {
    const now = canvasOf();
    // Set again as it is, it can draw the page anew without an end.
    if (now !== canvas) setCanvas(now);
  });
  useLayoutEffect(() => {
    if (!canvas || !shown.id || shown.closing) return;
    canvas.dataset.covered = "";
    // Free of work, and back without being laid out again.
    const id = setTimeout(() => (canvas.style.contentVisibility = "hidden"), 400);
    return () => {
      clearTimeout(id);
      delete canvas.dataset.covered;
      // A frame after the page has set off, so neither waits for the other.
      requestAnimationFrame(() => canvas.style.removeProperty("content-visibility"));
    };
  }, [canvas, shown.id, shown.closing]);

  // Escape goes back, unless something on the page had a use for it; on the way out it turns round.
  useEffect(() => {
    const { id, closing } = shown;
    const key = (e: KeyboardEvent) => {
      // Sent to the window or the document, it's in nothing on the page.
      const at = e.target instanceof Element ? e.target : document.body;
      // A field that had no use for Escape is left first; what was typed stays in it.
      const field = id && e.key === "Escape" && !e.defaultPrevented && at.closest<HTMLElement>(".rp-room :is(input, textarea, select, [contenteditable])");
      if (field) return e.preventDefault(), field.blur();
      if (keyTaken(e)) return;
      if (e.key === "Escape") {
        if (!id) return;
        if (closing) address.visit({ href: address.path + address.of(id) });
        else if (!losesOnce(e, document.querySelector(`.rp-page[data-page="${CSS.escape(id)}"]`))) close();
      } else {
        const offer = !e.repeat && !closing && offerAt(e.key);
        // The browser does the rest, as on any page.
        if (!offer && id && scrolls.has(e.key) && at.matches(e.key === " " ? "body, .rp-page, .rp-body" : overIt)) toScroll(id);
        if (!offer) return;
        offer.run();
      }
      e.preventDefault();
    };
    // After the page's own keys, which say so when they took one.
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, [shown, address, close]);

  // Pointing at a card draws its page, if that wasn't done yet, and a press lays it out before the click that opens it.
  useEffect(() => {
    let at = "";
    const over = (e: PointerEvent) => {
      const id = cardAt(e) ?? "";
      if (id === at) return;
      at = id;
      const card = nodes.get(id);
      if (card) void draw(card, "first");
    };
    const down = (e: PointerEvent) => {
      const id = cardAt(e);
      if (id && nodes.has(id)) startTransition(() => setNear(id));
    };
    const free = () => startTransition(() => setNear(""));
    window.addEventListener("pointerover", over);
    window.addEventListener("pointerdown", down);
    window.addEventListener("click", free);
    window.addEventListener("pointercancel", free);
    return () => {
      window.removeEventListener("pointerover", over);
      window.removeEventListener("pointerdown", down);
      window.removeEventListener("click", free);
      window.removeEventListener("pointercancel", free);
    };
  }, [nodes, draw]);

  // While nobody does anything: the pages of the cards in view, one by one, and no more than `mostDrawn` of a big canvas.
  useEffect(() => {
    let stop = false;
    void (async () => {
      for (;;) {
        await calm();
        if (stop) return;
        if (drawnNow.current.length >= mostDrawn) return;
        const next = inView().find((id) => nodes.has(id) && !drawnNow.current.includes(id));
        if (!next) {
          await new Promise((r) => setTimeout(r, 1000));
          continue;
        }
        // A page whose code doesn't come is asked for again when it's opened.
        if (!(await draw(nodes.get(next)!).then(() => true, () => false))) return;
        // Laid out once, so the first time it's opened is like every other.
        await calm();
        if (stop) return;
        startTransition(() => setNear(next));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        await calm();
        startTransition(() => setNear((id) => (id === next ? "" : id)));
      }
    })();
    return () => {
      stop = true;
    };
  }, [nodes, draw]);

  const ids = shown.id && !drawn.includes(shown.id) ? [...drawn, shown.id] : drawn;
  return (
    <>
      <i hidden ref={find} />
      {panel &&
        createPortal(
          ids.map((id) => {
            const card = nodes.get(id);
            const up = id === shown.id;
            if (!card) return null;
            // With nothing to open out of, it's drawn at once.
            const there = drawn.includes(id) || (up && shown.still && !!pageOf(card.kind));
            return (
              <Activity key={id} mode={up || id === near ? "visible" : "hidden"}>
                <Opened id={id} up={up} closing={up && shown.closing} still={up && (shown.still || reduce)} anew={up && shown.anew} drawn={there} done={done}>
                  <Sheet card={card} search={address.of(id)} address={address} project={project} said={may} usedBy={users.get(id) ?? nobody} drawn={there} up={up && !shown.closing} close={close} remove={remove} add={add} />
                </Opened>
              </Activity>
            );
          }),
          panel,
        )}
      {/* It asks what became of it before it says anything. */}
      {panel && away && (lost || had.current.id === asked) && createPortal(<Suspense><LostCard key={asked} id={asked} name={had.current.id === asked ? had.current.name : undefined} project={project} address={address} up={lost} /></Suspense>, panel)}
    </>
  );
}
