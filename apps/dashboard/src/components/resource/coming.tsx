import { useCallback, useEffect, useLayoutEffect, useMemo, useState, useSyncExternalStore, type CSSProperties } from "react";
import { createPortal } from "react-dom";
import { useRouter } from "@tanstack/react-router";
import { Ellipsis } from "lucide-react";
import { askNow } from "@/lib/known";
import { keyTaken, useLetters } from "@/lib/opened";
import { canAhead, useProjectCan } from "@/lib/project-can";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { manages } from "@/lib/workspace-members";
import { askedOf, Here, type Address } from "./address";
import { colourOf } from "./face";
import { OpenCard } from "./open";
import { PlaceBody } from "./named";
import { Outline } from "./outline";
import { canOf, comes, opensPage, type Can, type CardKind, type PageCard } from "./page";
import { placesOf } from "./places";
import { TopRow } from "./top-row";
import codeOf from "virtual:card-code";
import "./resource.css";

/** The card an address asks for, before the canvas has it: what it's of and whose. `undefined` when it opens no page. */
export function cardOfAddress(key: string | undefined, project: string): PageCard | undefined {
  const [kind, ...rest] = (key ?? "").split(":") as [CardKind, ...string[]];
  const ref = kind === "secrets" ? project : rest.join(":");
  if (!key || !ref || !opensPage(kind)) return;
  return { kind, key, ref, name: kind === "secrets" ? "Secrets" : "", sub: "", state: "idle", stateLabel: "", meta: "", stats: [], facts: [] };
}

/** The whole panel, the project's own bar too: where a card's page stands. `find` goes on anything inside `main`. */
export function usePanel() {
  const [panel, set] = useState<Element | null>(null);
  const find = useCallback((el: HTMLElement | null) => set(el?.closest("main")?.parentElement ?? null), []);
  return [panel, find] as const;
}

/** Nobody can see the project's bar under a page, so nothing there takes the keyboard while one is up. The canvas is `Behind`'s. */
export function useCovers(panel: Element | null, up: boolean) {
  useLayoutEffect(() => {
    if (!panel || !up) return;
    const bar = [...panel.children].filter((el) => !el.matches("main, .rp-page, .rp-lost, [inert]"));
    bar.forEach((el) => el.setAttribute("inert", ""));
    return () => bar.forEach((el) => el.removeAttribute("inert"));
  }, [panel, up]);
}

/** Nobody has said yet what this person may do: every place has its name, so nothing moves for most. */
const all = { change: true, manage: true, contents: true };
const anything: Can = { ...all, in: () => anything, anywhere: all, ask: { change: false, manage: false, contents: false } };
const unknown = { id: "", name: "", resources: [] } as unknown as WorkspaceProject;

/**
 * Its page's code comes with the HTML's own, not after it. Only the server knows the files, and only its HTML names
 * them, no more urgent than the rest of the code: styles, letters and the page's data go first.
 */
function CodeAhead({ kind }: { kind: string }) {
  const router = useRouter({ warn: false });
  if (!import.meta.env.SSR) return null;
  return (codeOf[kind] ?? []).map((href) =>
    href.endsWith(".css") ? (
      <link key={href} rel="preload" as="style" href={href} fetchPriority="low" />
    ) : (
      // With this response's nonce (start.ts): the policy lets no code in without it.
      <link key={href} rel="modulepreload" href={href} nonce={router?.options.ssr?.nonce} fetchPriority="low" />
    ),
  );
}

type Props = { address: Address; id: string; project?: WorkspaceProject };
/**
 * The page an address asks for, from its first byte on: its frame, with the shape of what comes in it,
 * until the project is known and the page's code is here. Drawn on the server too.
 */
export function Coming({ address, id, project }: Props) {
  const search = useSyncExternalStore(address.subscribe, address.get, address.get);
  const key = address.card();
  const card = useMemo(() => cardOfAddress(key, id), [key, id]);
  const here = useMemo(() => ({ address, search }), [address, search]);
  const { said } = useProjectCan(project ?? unknown);
  const open = useMemo(
    () => card && { card, project: project ?? unknown, can: project && (said || manages(project.role)) ? canOf(card.kind, project.role, said, card.key) : anything, usedBy: [], actions: [], close: address.close },
    [card, project, said, address],
  );
  // Its code, and what its overview shows, come at the same time as the project.
  useEffect(() => {
    if (card) void comes(card.kind, card.ref).then(({ before }) => askNow(() => before?.(card.ref, askedOf(address.get()))), () => {});
  }, [card, address]);
  useEffect(() => {
    if (id) askNow(() => canAhead(id));
  }, [id]);
  useEffect(() => {
    if (!card) return;
    const key = (e: KeyboardEvent) => e.key === "Escape" && !keyTaken(e) && address.close();
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, [card, address]);
  if (!open) return null;
  const asked = askedOf(search);
  const places = placesOf(open.card.kind, open.can).filter((p) => !p.some || p.id === asked.place);
  return (
    <div className="rp-page rp-coming" aria-busy="true">
      <CodeAhead kind={open.card.kind} />
      <div className="rp-ground" />
      <Here value={here}>
        <OpenCard value={open}>
          <TopRow places={places}>
            <button className="rp-place rp-more" aria-label="More" disabled>
              <Ellipsis />
            </button>
          </TopRow>
          <div className="rp-room" style={{ "--kind": colourOf(open.card.kind) } as CSSProperties}>
            <PlaceBody place={places.find((p) => p.id === asked.place) ?? places[0]}>
              <Outline />
            </PlaceBody>
          </div>
        </OpenCard>
      </Here>
    </div>
  );
}

/** The same over a canvas that's already there. */
export function ComingOver(props: Props) {
  const { address, id } = props;
  const [panel, find] = usePanel();
  useLetters();
  useSyncExternalStore(address.subscribe, address.get, address.get);
  useCovers(panel, !!cardOfAddress(address.card(), id));
  return (
    <>
      <i hidden ref={find} />
      {panel && createPortal(<Coming {...props} />, panel)}
    </>
  );
}
