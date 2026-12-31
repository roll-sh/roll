import { CiPrice } from "../ci-price";
import { End } from "./end";
import { Grid } from "./grid";
import { Hero } from "./hero";
import { Night } from "./night";
import { Preview } from "./preview";
import { Price } from "./price";
import "./home.css";

/** The home page. One shop goes through it: built, changed, broken at night, paid for. */
export function Home() {
  return (
    <>
      <Hero />
      <Grid />
      <Preview />
      <Night />
      <Price />
      <CiPrice />
      <End />
    </>
  );
}
