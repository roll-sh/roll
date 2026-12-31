import { Opening, PlainPage } from "../kit";
import { Corridor } from "./corridor";
import { Drawers } from "./drawers";
import { Goodbye } from "./goodbye";
import { Peephole } from "./peephole";
import "./access.css";

/** The Access & MCP page: doors. Which ones open for an agent, who knocks, and how to shut one again. */
export function AccessPage() {
  return (
    <PlainPage colour="var(--fg)">
      <Opening title="Let agents in. Not everywhere." lede="An agent connects with one yes from you. You pick how far it gets, and change your mind whenever you like.">
        <Corridor />
      </Opening>
      <Peephole />
      <Drawers />
      <Goodbye />
    </PlainPage>
  );
}
