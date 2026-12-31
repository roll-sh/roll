import { productBySlug } from "@/lib/marketing";
import { Opening, PlainPage } from "../kit";
import { Aside } from "./aside";
import { Night } from "./night";
import { Ways } from "./ways";
import { Work } from "./work";
import "./queues.css";

const p = productBySlug("queues")!;

/** The Queues page: parcels on a belt, each carried off by one bot, until there are none left. */
export function QueuesPage() {
  return (
    <PlainPage colour="var(--fg)">
      <Opening
        title="Whoever’s free takes the next one."
        lede="A queue keeps your jobs in line and hands each one to a single bot. Once it’s done, it’s gone. If the bot quits halfway, another one gets it."
        note={p.status}
      >
        <Work />
      </Opening>
      <Ways />
      <Aside />
      <Night />
    </PlainPage>
  );
}
