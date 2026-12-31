import { productBySlug } from "@/lib/marketing";
import { Look, Opening, PlainPage } from "../kit";
import { Game } from "./game";
import { Jump } from "./jump";
import { River } from "./river";
import { Say } from "./say";
import "./streams.css";

const p = productBySlug("streams")!;

/** The Streams page: a river of what happens in a shop that every bot reads for itself, and nothing in it is ever used up. */
export function StreamsPage() {
  return (
    <PlainPage colour="var(--fg)">
      <Opening
        title="Write it once. Everyone reads it."
        lede="A stream keeps what happens, in the order it happened. Every bot reads all of it, each at its own place and in its own time."
        note={p.status}
      >
        <River />
      </Opening>
      <Game />
      <Say />
      <Look shot="streams" title="See who’s behind, and how far." />
      <Jump />
    </PlainPage>
  );
}
