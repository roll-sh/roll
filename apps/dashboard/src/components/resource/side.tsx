import { useEffect, useSyncExternalStore } from "react";
import { cardAsks } from "@/lib/first-asks";
import { useKnown } from "@/lib/known";
import { useOpened, type Opened } from "@/lib/opened";
import type { Repo } from "@/lib/code-api";
import { useProjectCan } from "@/lib/project-can";
import { openedFrom } from "@/lib/repo-in-project-keep";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { KIND_LABEL } from "@/lib/workspace-resources";
import { Sidebar } from "../workspace/sidebar";
import { Places, type Inside, type SideRow } from "../workspace/side-places";
import { askedOf, changed, type Address } from "./address";
import { cardOfAddress } from "./coming";
import { canOf, type CardKind, type PageCard, type Place } from "./page";
import { placesOf } from "./places";

/** What a repository's rows count. */
export const countsOf = (repo: Repo | undefined): Readonly<Record<string, number>> => ({ changes: repo?.stats.open_changes ?? 0, issues: repo?.stats.open_work ?? 0, queue: repo?.stats.queue_depth ?? 0 });

/** Its places as the sidebar has them: those somebody comes for, and under them the ones it also has. */
export const rowsOf = (places: readonly Place[], row: (p: Place) => Pick<SideRow, "href" | "here" | "count" | "go">): Inside["groups"] =>
  [places.filter((p) => !p.more), places.filter((p) => p.more)].map((some) => some.map((p) => ({ id: p.id, name: p.name, icon: p.icon, ...row(p) })));

/** Some of a kind's places depend on the thing itself: its page says which it has once that's known. */
const offers = (page: Opened | null, key: string) => (page?.card === key ? new Set(page.offers.map((o) => o.id)) : undefined);

const nobody = { id: "", name: "", resources: [] } as unknown as WorkspaceProject;
/**
 * The sidebar of whoever has a card open: its places in place of everywhere else to go, and the way back
 * to the canvas. It follows the page's address, so it moves in the click that opened the card.
 */
export function CardSidebar({ address, id, project, cards }: { address: Address; id: string; project?: WorkspaceProject; /** What can be opened here, once that's known. */ cards?: ReadonlyMap<string, PageCard> }) {
  const search = useSyncExternalStore(address.subscribe, address.get, address.get);
  const key = address.card();
  const card = cardOfAddress(key, id);
  const open = card && (!cards || cards.has(key!)) ? card : undefined;
  const { said } = useProjectCan(project ?? nobody);
  const page = useOpened();
  const { value: repo } = useKnown<Repo>(open?.kind === "repo" ? cardAsks("repo", open.ref)[0] : null);
  const counts = countsOf(repo);
  // Its own pages stay in this project from here on.
  const [ref, full] = open?.kind === "repo" ? [open.ref, repo?.full_name ?? open.ref] : [];
  const from = project && (address.only ? "" : project.id);
  const called = project?.name;
  useEffect(() => {
    if (ref && full && from !== undefined) openedFrom({ repo: full, card: ref, id: from, name: from ? called! : "" });
  }, [ref, full, from, called]);
  return <Sidebar inside={open && <Places {...inside()} />} />;

  function inside(): Inside {
    const { kind, ref } = open!;
    const asked = askedOf(search);
    // Nobody has said yet what this person may do: every place stands there, so nothing moves for most.
    const has = offers(page, key!);
    const places = placesOf(kind, project && said ? canOf(kind, project.role, said, key) : undefined).filter((p) => (has ? has.has("place:" + p.id) : !p.some || p.id === asked.place));
    const now = places.find((p) => !p.href && p.id === asked.place) ?? places[0];
    return {
      label: labelOf(kind),
      back: address.only ? { name: "Home", href: "/dashboard", go: address.close } : { name: project?.name ?? "", href: address.path, go: address.close },
      groups: rowsOf(places, (p) => {
        const href = p.href?.(ref) ?? address.href(changed(asked, { place: p === places[0] ? null : p.id }));
        return { href, here: p === now, count: counts[p.id], go: () => address.visit({ href }) };
      }),
    };
  }
}
const labelOf = (kind: CardKind) => (kind === "secrets" ? "Secrets" : KIND_LABEL[kind]);
