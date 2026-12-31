import { CiPrice } from "../ci-price";
import { End } from "./end";
import { Hero } from "./hero";
import { Night } from "./night";
import { Preview } from "./preview";
import { Price } from "./price";
import { Shop } from "./shop/shop";
import "./next.css";

/** The proposal for the home page, beside today's at `/` (routes/next.tsx). One shop goes through it: built, changed, broken at night, paid for. */
export function NextHome() {
  return (
    <>
      <Hero />
      <Shop />
      <Preview />
      <Night />
      <Price />
      <CiPrice />
      <End />
    </>
  );
}
