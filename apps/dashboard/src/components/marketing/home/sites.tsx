import { Lock, X } from "lucide-react";
import { useState, type FormEvent } from "react";
import blue from "../../../assets/marketing/orders/front-blue.webp";
import green from "../../../assets/marketing/orders/front-green.webp";
import { FOCUS } from "../nav-panels";
import type { OrderId } from "./orders";

// The three websites the bots build. They're the customers' own, so they have colours of their own (home.css).

/** A website in a browser window, at its own address. */
export function Site({ id, address, close }: { id: OrderId; address: string; close: () => void }) {
  const Page = PAGES[id];
  return (
    <div role="group" aria-label={address} className="hn-site">
      <div className="hn-bar">
        <span aria-hidden className="size-6" />
        <p><Lock aria-hidden className="size-3 shrink-0" strokeWidth={1.5} /><span className="truncate">{address}</span></p>
        <button type="button" aria-label="Close the website" onClick={close} className={FOCUS}><X className="size-3.5" strokeWidth={1.5} /></button>
      </div>
      <Page />
    </div>
  );
}

const LAMPS = [{ name: "Cobalt", photo: blue }, { name: "Fern", photo: green }];

/** The lamp shop's front page. The lamp's own page is in the preview (preview.tsx). */
function Shop() {
  const [lamp, setLamp] = useState(0);
  const [bag, setBag] = useState(0);
  return (
    <div className="hn-page hn-shop" data-lamp={lamp}>
      <div className="hn-photo">
        {LAMPS.map(({ name, photo }, i) => <img key={name} src={photo} width={616} height={820} draggable={false} alt={i === lamp ? `The Arc Desk Lamp in ${name}, switched on` : ""} data-on={i === lamp || undefined} />)}
      </div>
      <div className="hn-counter">
        <p className="hn-shop-top"><b>Acme<sup>®</sup></b><span role="status">Bag ({bag})</span></p>
        <p className="hn-big">A lamp for late nights.</p>
        <div role="group" aria-label="Color" className="hn-colors">
          {LAMPS.map(({ name }, i) => <button key={name} type="button" aria-label={name} aria-pressed={i === lamp} onClick={() => setLamp(i)} />)}
          <span>{LAMPS[lamp].name}, $185</span>
        </div>
        <button type="button" onClick={() => setBag(bag + 1)} className="hn-buy">{bag ? "Another one" : "Add to bag"}</button>
      </div>
    </div>
  );
}

const WAITING = 312;

function Loaf() {
  return (
    <svg aria-hidden viewBox="0 0 240 130" className="hn-loaf">
      <path d="M22 104C-2 96 6 50 44 32 88 8 152 8 196 32c38 18 46 64 22 72-10 8-186 8-196 0Z" fill="#c9823a" />
      <path d="M30 92C18 76 28 50 58 38c40-18 90-16 128 2 24 12 34 34 26 48-40 12-142 14-182 4Z" fill="#dd9b50" />
      {[62, 104, 146].map((x) => <path key={x} d={`M${x} 78c4-20 14-36 30-46 6 10 4 34-10 50-6 4-16 2-20-4Z`} fill="#f7dfb2" />)}
    </svg>
  );
}

/** A bakery that isn't open yet, and the names of those who wait for it. */
function Bakery() {
  const [name, setName] = useState("");
  const [mine, setMine] = useState<string | null>(null);
  const sign = (e: FormEvent) => {
    e.preventDefault();
    setMine(name.trim() || "Somebody hungry");
  };
  const names = [["Marta", WAITING - 2], ["Jonas", WAITING - 1], ["Pip", WAITING]] as const;
  return (
    <div className="hn-page hn-bakery">
      <div>
        <b>Aldo’s</b>
        <Loaf />
        <p className="hn-big">Bread from Sunday.</p>
        {mine === null ? (
          <form onSubmit={sign}>
            <input value={name} onChange={(e) => setName(e.target.value)} aria-label="Your name" placeholder="Your name" maxLength={24} autoComplete="off" />
            <button type="submit">Save me a loaf</button>
          </form>
        ) : (
          <p role="status" className="hn-thanks">See you on Sunday, {mine}.</p>
        )}
      </div>
      <ol aria-label="Who’s waiting" className="hn-names">
        {names.slice(mine === null ? 0 : 1).map(([who, n]) => <li key={who}><span>{n}</span>{who}</li>)}
        {mine === null ? <li className="hn-you"><span>{WAITING + 1}</span>You?</li> : <li className="hn-you rise"><span>{WAITING + 1}</span>{mine}</li>}
      </ol>
    </div>
  );
}

const ANSWERS = ["Mercury", "Venus", "Mars", "Jupiter"];
const RIGHT = 1;
const TABLES = [["Table 2", 300], ["Table 5", 260], ["The Regulars", 240]] as const;

/** Friday's quiz: a question, and the scores that change once you answer. */
function Quiz() {
  const [picked, setPicked] = useState<number | null>(null);
  const you = 200 + (picked === RIGHT ? 100 : 0);
  const scores = [...TABLES.map(([who, points]) => ({ who, points: points as number })), { who: "You", points: you }].sort((a, b) => b.points - a.points || (a.who === "You" ? -1 : 1));
  return (
    <div className="hn-page hn-quiz">
      <div>
        <b>Question 4</b>
        <p className="hn-big">Which planet is the hottest?</p>
        <div className="hn-answers">
          {ANSWERS.map((a, i) => (
            <button key={a} type="button" disabled={picked !== null} data-is={picked === null ? undefined : i === RIGHT ? "right" : i === picked ? "wrong" : "other"} onClick={() => setPicked(i)}>{a}</button>
          ))}
        </div>
        <p role="status" className="hn-why">{picked !== null && `${picked === RIGHT ? "Right" : "Venus"}. Mercury is closer to the sun, but Venus keeps its heat in.`}</p>
      </div>
      <ol aria-label="Scores" className="hn-scores">
        {scores.map(({ who, points }) => <li key={who} className={who === "You" ? "hn-you" : ""} data-last={who === TABLES[2][0] || undefined}><span>{who}</span>{points}</li>)}
      </ol>
    </div>
  );
}

const PAGES = { shop: Shop, list: Bakery, quiz: Quiz };
