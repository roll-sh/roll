import type { ReactNode } from "react";

/** One small gelato shop's website, in the five versions its bots put online. The ice cream is the only colour in them. */

function Cone({ scoops }: { scoops: readonly string[] }) {
  return (
    <svg viewBox="0 0 100 170" className="pl-cone">
      <path d="M22 82h56L50 166Z" fill="var(--wafer)" />
      <path d="m30 100 32 32M41 86l28 28M70 100l-32 32M59 86l-28 28" stroke="var(--wafer-line)" strokeWidth="2.5" />
      {scoops.map((s, i) => (
        <g key={i} fill={s} transform={`translate(${[0, -13, 13][scoops.length === 1 ? 0 : i] ?? 0} ${i === 2 ? 0 : i === 0 && scoops.length === 3 ? -24 : 0})`}>
          <circle cx="50" cy="56" r="27" />
          <path d="M22 60q3 24 12 13 6 14 15 3 8 11 14-1 12 10 15-15Z" />
        </g>
      ))}
    </svg>
  );
}

const Dot = ({ c }: { c: string }) => <i className="pl-dot" style={{ background: c }} />;
const [MINT, CREAM, BERRY, LEMON, PISTACHIO] = ["#9fdcc4", "#f8e6bd", "#d9447a", "#f5dc5a", "#b5cf72"];

export const SITES: readonly { bot: "bit" | "juno" | "otto" | "zed" | "rex"; day: string; name: string; page: ReactNode }[] = [
  { bot: "bit", day: "Mon", name: "First try", page: (
    <div className="pl-g pl-g1">
      <h4>gelato</h4>
      <p>we have: lemon, mint, pistachio, berry</p>
      <p><u>where we are</u> &nbsp; <u>call us</u></p>
    </div>
  ) },
  { bot: "juno", day: "Tue", name: "A menu", page: (
    <div className="pl-g pl-g2">
      <h4>Today’s flavours</h4>
      <ul>
        <li><Dot c={LEMON} />Lemon<b>€2.50</b></li>
        <li><Dot c={MINT} />Mint<b>€2.50</b></li>
        <li><Dot c={PISTACHIO} />Pistachio<b>€3.00</b></li>
        <li><Dot c={BERRY} />Berry<b>€3.00</b></li>
      </ul>
    </div>
  ) },
  { bot: "otto", day: "Wed", name: "Mint", page: (
    <div className="pl-g pl-g3">
      <div><h4>Eat it before it melts.</h4><p>Four flavours, made this morning.</p><span>See the flavours</span></div>
      <Cone scoops={[MINT]} />
    </div>
  ) },
  { bot: "zed", day: "Thu", name: "Berry week", page: (
    <div className="pl-g pl-g4">
      <Cone scoops={[CREAM, BERRY, "#f08bb0"]} />
      <div><h4>Berry week.</h4><p>Three scoops for the price of two, until Sunday.</p><span>Find us</span></div>
      <Cone scoops={["#f08bb0", CREAM, BERRY]} />
    </div>
  ) },
  { bot: "rex", day: "Fri", name: "SALE!!!", page: (
    <div className="pl-g pl-g5">
      <h4>SALE</h4><h4>SALE</h4><h4>SALE</h4>
      <Cone scoops={[BERRY]} />
      <p>everything €900</p>
    </div>
  ) },
];
