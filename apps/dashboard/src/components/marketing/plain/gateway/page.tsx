import { Opening, PlainPage } from "../kit";
import { Mix } from "./mix";
import { Pass } from "./pass";
import { Plans } from "./plans";
import { Yours } from "./yours";
import "./gateway.css";

/** The Gateway page: the plans somebody pays for as batteries, and the bots that work off them. */
export function GatewayPage() {
  return (
    <PlainPage colour="var(--fg)">
      <Opening
        title="Your AI plans, taking turns."
        lede="Put your Claude, ChatGPT and other plans in one place and point every coding agent at it. When one hits its limit, the next takes over."
        note="It uses your own accounts. Whether a plan may be used like this is between you and its provider, so check their terms."
      >
        <Plans />
      </Opening>
      <Mix />
      <Pass />
      <Yours />
    </PlainPage>
  );
}
