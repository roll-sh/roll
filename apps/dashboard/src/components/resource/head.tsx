import { Activity, useContext, useEffect, useMemo, useRef, useState, type CSSProperties, type ReactNode, type RefObject } from "react";
import { Check, Ellipsis, Link2 } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuTrigger } from "@/components/agents/ui/menu";
import { Looking } from "@/lib/known";
import { offer } from "@/lib/opened";
import { usePageAddress } from "./address";
import { Apart } from "./apart";
import { colourOf } from "./face";
import { PlaceBody } from "./named";
import { useOpenCard } from "./open";
import { Outline } from "./outline";
import type { Action, Environment, Place, Right } from "./page";
import { AskAdmins } from "./people";
import { placesOf } from "./places";
import { Lost } from "./states";
import { TopRow, useCopied, useWhere, type Says } from "./top-row";

type Props = Says & {
  /**
   * What each of its places shows, by its id in `<kind>/places.ts`; one that isn't here isn't offered.
   * A page of its own that only some have (`some`) is named here too, with `null`.
   * A place that was opened stays as it was left, with what was typed in it, until the project is left.
   * Left out while the page itself is still coming: all of them stand there, each with the shape of what comes.
   */
  places?: Readonly<Record<string, ReactNode>>;
  actions?: readonly Action[];
  /** The page's own button, and the right it takes. */
  main?: ReactNode;
  mainNeeds?: Right;
  /** The environment that's open, for what `needs` takes. Production when it's left out. */
  environment?: Environment;
  /** Over every place, as `<Lost>` for a branch that isn't here. */
  notice?: ReactNode;
  /** A `<Beside>` next to whichever place is open, which gets narrower for it. */
  beside?: ReactNode;
  /** Whatever isn't part of a place: a dialog. */
  children?: ReactNode;
};

/** Every page: its top row, and under it the place somebody is at. */
export function ResourcePage({ places: shows, actions = [], main, mainNeeds, environment, notice, beside, children, ...says }: Props) {
  const { card, can: may, actions: always } = useOpenCard();
  const can = may.in(environment);
  const { asked, go, link } = usePageAddress();
  // One that isn't there has none, those with a page of their own neither.
  const bare = shows && !Object.keys(shows).length;
  const places = placesOf(card.kind, can).filter((p) => (p.href && !p.some ? !bare : shows ? shows[p.id] !== undefined : !p.some || p.id === asked.place));
  const { place, visit } = useWhere(places);
  // Asked for by its address, and this person may not.
  const kept = placesOf(card.kind).find((p) => p.id === asked.place && p.needs && !can[p.needs]);
  const [linked, copyLink] = useCopied();
  const shared: Action = {
    id: "link",
    name: linked ? "Copied" : "Copy link",
    icon: linked ? Check : Link2,
    also: "share address url",
    // The same window tomorrow: "24h" would be another day by then.
    run: () => copyLink(location.origin + link({ to: asked.to ?? (asked.range ? String(Math.floor(Date.now() / 1000)) : null) })),
  };
  const all = [...actions, shared, ...always].filter((a) => !a.needs || can[a.needs]);
  useOffers(
    card.key,
    says.name || card.name,
    [...places.map((p, i) => ({ id: "place:" + p.id, name: p.name, also: p.also, letter: i < 9 ? String(i + 1) : undefined, here: p === place, run: () => visit(p) })), ...all],
  );

  const room = useRef<HTMLDivElement>(null);
  const { last, told } = useKeyboard(room, place);
  const been = useRef(new Set<string>());
  if (place) been.current.add(place.id);
  const tucked = places.filter((p) => p.more);
  return (
    <>
      <TopRow {...says} places={places}>
        {main && (!mainNeeds || can[mainNeeds]) && <div className="rp-main">{main}</div>}
        <Menu>
          <MenuTrigger className="rp-place rp-more" aria-label="More" data-here={place?.more || undefined} aria-current={place?.more ? "page" : undefined}>
            <Ellipsis />
          </MenuTrigger>
          <MenuPopup align="end">
            {tucked.map((p) => (
              <Item key={p.id} name={p.name} icon={p.icon} here={p === place} run={() => visit(p)} className="rp-tucked" />
            ))}
            {tucked.length > 0 && <MenuSeparator className="rp-tucked" />}
            {all.filter((a) => a.shown !== false).map((a) => (
              <Item key={a.id} {...a} stay={a === shared} />
            ))}
          </MenuPopup>
        </Menu>
      </TopRow>
      {!!asked.place && places.length > 0 && place.id !== asked.place && (
        <Lost clear={() => go({ place: null }, true)}>
          {kept ? (
            <>
              You can&apos;t open {kept.name}. <AskAdmins />
            </>
          ) : (
            `This page has no such place. This is its ${place.name.toLowerCase()}.`
          )}
        </Lost>
      )}
      {notice}
      <span className="sr-only" role="status">
        {told}
      </span>
      <div ref={room} className="rp-room" onFocus={(e) => e.currentTarget.contains(e.target) && (last.current = e.target)} style={{ "--kind": colourOf(card.kind) } as CSSProperties}>
        {places.map(
          (p) =>
            been.current.has(p.id) && (
              <Activity key={p.id} mode={p === place ? "visible" : "hidden"}>
                <PlaceBody place={p}>
                  <Apart>{shows ? shows[p.id] : <Outline />}</Apart>
                </PlaceBody>
              </Activity>
            ),
        )}
        {beside}
      </div>
      {children}
    </>
  );
}

/** The keyboard goes along to another place: what was pressed is hidden with the one it was in. Back there, it's where it was. */
function useKeyboard(room: RefObject<HTMLDivElement | null>, now: Place | undefined) {
  const [place, name] = [now?.id, now?.name ?? ""];
  /** Said to whoever hears the page, where the keyboard stays on what was pressed. */
  const [told, tell] = useState("");
  const last = useRef<Element>(null);
  const left = useRef(new Map<string, Element | null>());
  const was = useRef(place);
  useEffect(() => {
    if (was.current === place) return;
    if (was.current) left.current.set(was.current, last.current);
    was.current = place;
    const body = room.current!.querySelector<HTMLElement>(`[data-place="${CSS.escape(place ?? "")}"]`);
    const all = body?.closest<HTMLElement>(".rp-at") ?? body;
    const at = document.activeElement;
    const free = !at || at === document.body || !!at.closest(".rp-at, .rp-body");
    // A tab keeps it, and so does a field the place opens with.
    if (!body || !free || all!.contains(at)) return tell(name);
    tell("");
    const before = left.current.get(place!) as HTMLElement | undefined;
    if (before && all!.contains(before)) before.focus({ preventScroll: true });
    if (document.activeElement === before) return;
    body.tabIndex = -1;
    body.focus({ preventScroll: true });
  }, [room, place, name]);
  return { last, told };
}

function Item({ name, icon: Icon, run, danger, here, stay, className }: Partial<Action> & { name: string; run: () => void; className?: string; here?: boolean; /** The menu says it's done. */ stay?: boolean }) {
  return (
    <MenuItem className={className} onClick={run} closeOnClick={!stay} variant={danger ? "destructive" : "default"}>
      {Icon && <Icon />}
      {name}
      {here && <Check className="ml-auto" />}
    </MenuItem>
  );
}

type Offers = Parameters<typeof offer>[1]["offers"];
/** Says what the page offers while it's the one open. What each does is always the latest. */
function useOffers(card: string, name: string, offers: Offers) {
  const look = useContext(Looking);
  const latest = useRef(offers);
  latest.current = offers;
  const listed = JSON.stringify(offers.map(({ id, name, also, letter, here }) => ({ id, name, also, letter, here })));
  const page = useMemo(() => {
    const all = JSON.parse(listed) as Omit<Offers[number], "run">[];
    return { card, name, offers: all.map((o) => ({ ...o, run: () => latest.current.find((l) => l.id === o.id)?.run() })) };
  }, [card, name, listed]);
  useEffect(() => {
    let off = () => {};
    const say = () => {
      off();
      off = look.now ? offer("page", page) : () => {};
    };
    say();
    const stop = look.subscribe(say);
    return () => {
      stop();
      off();
    };
  }, [look, page]);
}
