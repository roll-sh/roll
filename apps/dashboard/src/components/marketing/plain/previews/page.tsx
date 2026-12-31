import { Opening, PlainPage } from "../kit";
import { Curtain } from "./curtain";
import { PointAtIt } from "./notes";
import { Slide } from "./slide";
import { Tickets } from "./tickets";
import "./previews.css";

/** The Previews page: a cinema's website with a change in it, from the first look to the last yes. */
export function PreviewsPage() {
  return (
    <PlainPage colour="var(--fg)">
      <Opening
        title="See the change before it’s live."
        lede="Your website runs a second time, at an address of its own, with the change in it and a copy of your data. It’s private until you share it."
      >
        <Slide />
      </Opening>
      <Tickets />
      <PointAtIt />
      <Curtain />
    </PlainPage>
  );
}
