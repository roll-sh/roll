import { useCallback, useState } from "react";
import { Look, Opening, PlainPage } from "../kit";
import { Anything } from "./anything";
import { Podium } from "./podium";
import { Shop } from "./shop";
import { Teach } from "./teach";
import "./search.css";

/** The Search page: a shop with one big search box, which puts up with mistakes and learns words. */
export function SearchPage() {
  // What it's taught further down, the box at the top knows.
  const [taught, setTaught] = useState<Readonly<Record<string, string>>>({});
  const teach = useCallback((word: string, means: string) => setTaught((was) => ({ ...was, [word]: means })), []);
  return (
    <PlainPage colour="var(--fg)">
      <Opening title="It knows what you meant." lede="A search box for your shop, your app or your docs. People type fast and spell badly, and the right thing still comes first.">
        <Shop taught={taught} />
      </Opening>
      <Podium />
      <Look shot="search" title="See what they never found." lede="What people look for, how fast they get it, and the words that brought up nothing at all." />
      <Teach taught={taught} teach={teach} />
      <Anything />
    </PlainPage>
  );
}
