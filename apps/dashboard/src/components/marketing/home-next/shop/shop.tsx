import { useReducedMotion } from "@roll/brand";
import { ArrowRight, Pause, Play, Search } from "lucide-react";
import { useEffect, useRef, useState, useSyncExternalStore, type CSSProperties, type ReactNode } from "react";
import { Link } from "@/components/link";
import { APP_HOUR, APPS_FREE_USD, productBySlug, productHref } from "@/lib/marketing";
import type { Bot } from "../../bots";
import { fit, paint, play, still } from "../../building/ticker";
import { H2, WRAP } from "../../layout";
import { FOCUS } from "../../nav-panels";
import { copies, inksOf, people, pile, race, shelf, type Draw } from "./charts";
import { Evening, FULL, LOOKED_FOR, MOST, time } from "./evening";
import "./shop.css";

/** The three that built the shop on the first screen. */
const BUILDERS: readonly Bot[] = [
  { name: "Nova", seed: "shape_screen_dot", color: "blue" },
  { name: "Pip", seed: "shape_sprout_dot", color: "teal" },
  { name: "Kit", seed: "shape_lynx_dot", color: "violet" },
];
/** What no panel is about. */
const REST = ["postgres", "storage", "nosql", "secrets", "access", "gateway"];

/** Something about the evening, as it is now. */
function useNow<T extends string | number>(evening: Evening, of: (e: Evening) => T): T {
  const read = () => of(evening);
  return useSyncExternalStore((f) => evening.hear(f), read, read);
}

function Graph({ evening, draw, className }: { evening: Evening; draw: () => Draw; className: string }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const [how] = useState(draw);
  useEffect(() => {
    const el = canvas.current!;
    const box = el.parentElement!;
    let at = 0;
    return play(box, (now, dt) => {
      const w = box.clientWidth;
      const h = box.clientHeight;
      const c = w && h ? fit(el, w, h) : null;
      if (!c) return;
      if (!evening.paused) at = now;
      c.clearRect(0, 0, w, h);
      how(c, w, h, evening, inksOf(el), at, evening.paused ? 0 : dt);
    });
  }, [evening, how]);
  return <div aria-hidden className={`hs-graph ${className}`}><canvas ref={canvas} /></div>;
}

/** The product a panel is about and what people use for it today. */
function Names({ slugs, children }: { slugs: readonly string[]; children?: ReactNode }) {
  return (
    <div className="hs-names">
      <ul>
        {slugs.map((slug) => {
          const p = productBySlug(slug)!;
          return (
            <li key={slug}>
              <Link href={productHref(slug)} className={FOCUS}>
                <b>{p.name}</b> <span>instead of {p.insteadOf}</span>{p.status && <> <small>not yet</small></>}
              </Link>
            </li>
          );
        })}
      </ul>
      {children}
    </div>
  );
}

/** The one thing to do here: how many people are in the shop. It stays under the header as long as its graphs are on screen. */
function Door({ evening }: { evening: Evening }) {
  const here = useNow(evening, (e) => e.now.people);
  const stands = useNow(evening, (e) => e.let);
  const reduced = useReducedMotion();
  const [paused, setPaused] = useState(false);
  const full = stands > 0;
  const letIn = (n: number) => {
    evening.paused = false;
    setPaused(false);
    if (still()) evening.settle(n);
    else evening.wanted = n;
    evening.tell();
    paint();
  };
  const Icon = paused ? Play : Pause;
  return (
    <div role="group" aria-label="Let people into the shop" className="hs-door pop">
      <p><b>{here}</b> <span>{here === 1 ? "person" : "people"}<span className="max-sm:hidden"> in the shop</span></span></p>
      <div className="hs-crowd" style={{ "--in": stands / FULL } as CSSProperties}>
        <input
          type="range" min={0} max={FULL} step={5} value={stands} aria-label="People in the shop" aria-valuetext={`${stands} people`}
          onChange={(e) => letIn(e.currentTarget.valueAsNumber)}
        />
      </div>
      <button type="button" onClick={() => letIn(full ? 0 : FULL)} className={`hs-let ${FOCUS}`}>{full ? "Send them home" : `Let ${FULL} in`}</button>
      {!reduced && (
        <button type="button" aria-label={paused ? "Go on" : "Pause"} onClick={() => setPaused((evening.paused = !paused))} className={`hs-hold ${FOCUS}`}>
          <Icon className="size-3.5" strokeWidth={1.5} />
        </button>
      )}
    </div>
  );
}

function Site({ evening }: { evening: Evening }) {
  const here = useNow(evening, (e) => e.now.people);
  const running = useNow(evening, (e) => e.now.copies);
  const cost = useNow(evening, (e) => e.cost.toFixed(2));
  const clock = useNow(evening, (e) => time(e.clock));
  return (
    <article className="hs-panel hs-wide">
      <h3>Your site is online, and it grows when people come.</h3>
      <div className="hs-plot">
        <Graph evening={evening} draw={() => people} className="hs-people" />
        <p className="hs-figure"><b>{here}</b> <span>people in the shop at {clock}</span></p>
      </div>
      <h3>When everybody’s gone it sleeps, and costs nothing.</h3>
      <div className="hs-plot">
        <Graph evening={evening} draw={() => copies} className="hs-copies" />
        <p className="hs-figure hs-figure-low">
          <span className="hs-running">{running ? `${running} ${running === 1 ? "copy" : "copies"} of your app` : "Asleep until the next visit"}</span>
          <b>${cost}</b> <span>for this hour and a half</span>
        </p>
      </div>
      <Names slugs={["apps"]}>
        <p>
          Every bar is a copy that’s running, at ${APP_HOUR.toFixed(4)} an hour. You say how many there may be, here it’s {MOST}. Waking up takes about 25 seconds. There’s no bill for apps yet: every account has ${APPS_FREE_USD} of them a month for free.
        </p>
      </Names>
    </article>
  );
}

function Stock({ evening }: { evening: Evening }) {
  const left = useNow(evening, (e) => e.lamps);
  return (
    <article className="hs-panel">
      <h3>It keeps count, so the last lamp is never sold twice.</h3>
      <p className="hs-count"><b>{left}</b> <span>{left ? "lamps left" : "lamps left. More are on their way."}</span></p>
      <Graph evening={evening} draw={shelf} className="hs-shelf" />
      <Names slugs={["redis"]} />
    </article>
  );
}

function Finding({ evening }: { evening: Evening }) {
  const text = useNow(evening, (e) => e.typed?.text ?? "");
  const is = useNow(evening, (e) => e.typed?.is ?? -1);
  const counts = useNow(evening, (e) => e.searches.join()).split(",").map(Number);
  const most = Math.max(80, ...counts);
  return (
    <article className="hs-panel">
      <h3>People find it, even when they can’t spell.</h3>
      <p className="hs-box-search">
        <Search aria-hidden className="size-6 shrink-0 text-muted" strokeWidth={1.5} />
        {text ? <span key={text + is} className="hs-typed" style={{ "--letters": text.length } as CSSProperties}>{text}</span> : <span className="text-muted">Nobody’s looking</span>}
        {text && <span key={`${text}${is}found`} className="hs-found"><ArrowRight aria-hidden className="size-5 text-muted" strokeWidth={1.5} /> {LOOKED_FOR[is].name}</span>}
      </p>
      <dl className="hs-bars">
        {LOOKED_FOR.map(({ name }, i) => (
          <div key={name} data-on={i === is || undefined}>
            <dt>{name}</dt>
            <dd><span aria-hidden style={{ "--long": counts[i] / most } as CSSProperties} /><b>{counts[i]}</b></dd>
          </div>
        ))}
      </dl>
      <p className="hs-under">Searches in the last hour</p>
      <Names slugs={["search"]} />
    </article>
  );
}

function Writing({ evening }: { evening: Evening }) {
  const live = useNow(evening, (e) => e.now.live.join()).split(",");
  return (
    <article className="hs-panel">
      <h3>Bots write the code. You say when it goes live.</h3>
      <p className="hs-under">Changes live today</p>
      <Graph evening={evening} draw={() => race(BUILDERS)} className="hs-race" />
      <ul className="sr-only">{BUILDERS.map((b, i) => <li key={b.name}>{b.name}: {live[i]}</li>)}</ul>
      <Names slugs={["agents", "code", "previews"]} />
    </article>
  );
}

function Back({ evening }: { evening: Evening }) {
  const waiting = useNow(evening, (e) => e.now.waiting);
  return (
    <article className="hs-panel">
      <h3>Slow work is done in the back. Nobody waits for it.</h3>
      <p className="hs-count"><b>{waiting}</b> <span>{waiting === 1 ? "mail or packing slip" : "mails and packing slips"} to go</span></p>
      <Graph evening={evening} draw={pile} className="hs-pile" />
      <Names slugs={["tasks", "queues", "streams"]}>
        <p>We’re trying these three out ourselves first. Until you can have them, your app’s own workers do this.</p>
      </Names>
    </article>
  );
}

/**
 * What roll does, on one example shop: people come in, and everything it's made of answers in graphs of
 * the page's own. They come and go by themselves until somebody takes the door.
 */
export function Shop() {
  const board = useRef<HTMLDivElement>(null);
  const [evening] = useState(() => new Evening());
  useEffect(() => play(board.current!, (_, dt) => {
    if (!evening.paused && !still()) evening.go(dt);
  }), [evening]);

  return (
    <section id="products" className="relative scroll-mt-16 border-t border-line">
      <div className={`${WRAP} py-20 sm:py-24`}>
        <div className="grid items-end gap-5 lg:grid-cols-2 lg:gap-16">
          <h2 className={H2}>Give roll your app. It runs all of it.</h2>
          <p className="max-w-xl text-[16px] leading-relaxed text-pretty text-muted sm:text-[18px]">
            The website, what it has to remember, the slow work in the back, and the bots that write it. Here’s a lamp shop, as an example. Let people in and see what happens.
          </p>
        </div>
        <div ref={board} className="hs-shop">
          <Door evening={evening} />
          <Site evening={evening} />
          <Stock evening={evening} />
          <Finding evening={evening} />
          <Writing evening={evening} />
          <Back evening={evening} />
        </div>
        <Rest />
      </div>
    </section>
  );
}

function Rest() {
  return (
    <div className="hs-rest">
      <div>
        <h3>And what else it needs.</h3>
        <p>“Not yet” means we’re still trying it out ourselves.</p>
        <Link href="/products" className={`inline-flex items-center gap-2 rounded-sm text-[15px] font-medium hover:text-accent ${FOCUS}`}>
          All products <ArrowRight className="size-4" strokeWidth={1.5} />
        </Link>
      </div>
      <ul>
        {REST.map((slug) => {
          const p = productBySlug(slug)!;
          return (
            <li key={slug}>
              <Link href={productHref(slug)} className={FOCUS}>
                <b>{p.name}{p.status && <> <small>not yet</small></>}</b>
                <span>{p.what}</span>
                <span className="text-muted">Instead of {p.insteadOf}.</span>
              </Link>
            </li>
          );
        })}
      </ul>
    </div>
  );
}
