import { productBySlug } from "@/lib/marketing";
import { Opening, PlainPage } from "../kit";
import { Endless } from "./endless";
import { Keys } from "./keys";
import { Known } from "./known";
import { Start } from "./start";
import "./nosql.css";

const p = productBySlug("nosql")!;

/** The NoSQL page: one table of messages from here to the horizon, and at the end an empty one. */
export function NosqlPage() {
  return (
    <PlainPage colour="var(--fg)">
      <Opening
        title="A table that never ends."
        lede="For the things you have millions of, like messages, clicks or readings. Write a row, pour a million more on top, and yours still comes back at once."
        note={p.status}
      >
        <Endless />
      </Opening>
      <Keys />
      <Known />
      <Start />
    </PlainPage>
  );
}
