import type { CSSProperties, ReactNode } from "react";
import { FOCUS } from "../../nav-panels";
import { words } from "./engine";
import { Drawn, THINGS, type ThingId } from "./things";

/** Where a thing stands: from the left, from the ground, and how wide it is, all in hundredths of the shelf's width. */
export interface Spot {
  x: number;
  y: number;
  s: number;
}
export interface Place {
  wide: Spot;
  phone: Spot;
  /** Whether its name is under it: everywhere, only where there's room, or nowhere. */
  named: "all" | "wide" | "no";
  dim?: boolean;
}
export type Places = Partial<Record<ThingId, Place>>;

const UNIT = 10;
const at = ({ wide, phone }: Place) =>
  ({
    "--x": `${wide.x}cqw`, "--y": `${-wide.y}cqw`, "--s": wide.s / UNIT, "--w": `${wide.s}cqw`,
    "--px": `${phone.x}cqw`, "--py": `${-phone.y}cqw`, "--ps": phone.s / UNIT, "--pw": `${phone.s}cqw`,
  }) as CSSProperties;

/** Things that walk to their places. Each stays where it is in the page, so only its position moves. */
export function Things({ places, under, words: hit, pick, label }: { places: Places; under: (id: ThingId) => ReactNode; words?: (id: ThingId) => ReadonlySet<string> | undefined; pick?: { name: (name: string) => string; to: (id: ThingId) => void }; label: string }) {
  return (
    <ul aria-label={label} className="pl-se-things">
      {THINGS.map(({ id, name }) => {
        const place = places[id];
        const picture = <Drawn id={id} />;
        return (
          <li key={id} style={place && at(place)} data-dim={place?.dim || undefined} data-named={place?.named ?? "no"} hidden={!place}>
            {pick ? <button type="button" aria-label={pick.name(name)} onClick={() => pick.to(id)} className={FOCUS}>{picture}</button> : <span>{picture}</span>}
            <p aria-hidden={place?.dim || undefined}>
              <b>{name.split(" ").map((w, i) => <span key={i} data-hit={hit?.(id)?.has(words(w)[0]) || undefined}>{w} </span>)}</b>
              <small>{under(id)}</small>
            </p>
          </li>
        );
      })}
    </ul>
  );
}

/** Everything in the shop, all alike: one shelf, or three on a phone. */
export function everything(): Places {
  const wide = 100 / THINGS.length;
  return Object.fromEntries(
    THINGS.map(({ id }, i): [string, Place] => [
      id,
      { wide: { x: i * wide + 0.4, y: 0, s: wide - 0.8 }, phone: { x: (i % 5) * 20 + 2 + (i > 9 ? 10 : 0), y: 48 - Math.floor(i / 5) * 24, s: 16 }, named: "no" },
    ]),
  );
}

/** What was found, the best of it first and biggest, and the rest small at the far end. */
export function ranked(found: readonly ThingId[]): Places {
  const rest = THINGS.map((t) => t.id).filter((id) => !found.includes(id));
  const small = 2.9;
  const row = (sizes: number[], room: number, gap: number) => {
    const wanted = sizes.reduce((a, b) => a + b + gap, 0);
    const k = Math.min(1, room / wanted);
    let x = 0;
    return sizes.map((s) => {
      const spot = { x, y: 0, s: s * k };
      x += (s + gap) * k;
      return spot;
    });
  };
  const wide = row(found.map((_, i) => [17.5, 14.5, 12, 10][i] ?? 8.5), 97 - rest.length * (small + 0.5), 2.5);
  const phone = row(found.map((_, i) => [36, 26, 20][i] ?? 12), 100, 3);
  const places: Places = {};
  found.forEach((id, i) => (places[id] = { wide: wide[i], phone: phone[i], named: i < 3 ? "all" : "wide" }));
  rest.forEach((id, i) => (places[id] = { wide: { x: 100 - (rest.length - i) * (small + 0.5), y: 0, s: small }, phone: { x: 100 - (rest.length - i) * 7, y: 52, s: 5.6 }, named: "no", dim: true }));
  return places;
}
