import { MousePointer2, Pause, Play } from "lucide-react";
import { Component, useCallback, useEffect, useLayoutEffect, useRef, useState, type ComponentType, type CSSProperties, type ReactNode, type RefObject } from "react";
import { Link } from "@/components/link";
import { useMarkState } from "@/components/mark-state";
import { SANDBOX_RATE } from "@/lib/marketing";
import { formatMonthly } from "@/lib/sandbox-sizes";
import { AgentSetup } from "../agent-setup";
import { CREW, CrewBot, CrewLand } from "../crew";
import { WRAP } from "../layout";
import type { LiveProps } from "../live-canvas/stage";
import { FOCUS } from "../nav-panels";
import { OwnSystemMark, OwnSystemName } from "../system-marks";
import { ASLEEP, FIRST, frame, LIVE, ORDERS, VIEW, type Order, type OrderId } from "./orders";
import { Site } from "./sites";
import { Sky } from "./sky";
import { useOrders } from "./use-orders";

/** The actions are the same height, so they read as one row. */
const BUTTON = `inline-flex h-11 items-center justify-center rounded-lg text-[14px] sm:h-12 sm:text-[15px] font-medium transition motion-safe:active:scale-[0.98] ${FOCUS}`;
const MONTH = formatMonthly(SANDBOX_RATE.running.price_usd);

type Playing = ReturnType<typeof useOrders>;
/** As wide as the page's product cards. */
const WIDE = "mx-auto w-full max-w-[116rem] px-5 sm:px-8 lg:px-12";

/** A bot at its laptop, and on the front of its box what it would build for you. */
function Seat({ seat, playing, leans }: { seat: number; playing: Playing; leans: boolean }) {
  const { order, step, running } = playing;
  const asleep = step === ASLEEP;
  const on = seat === order;
  const activity = leans ? "reading" : ORDERS[order].steps[step].motion[seat];
  return (
    <li className="stage-box hn-seat" style={{ animationDelay: `${250 + seat * 160}ms` }}>
      <div aria-hidden className="relative mx-auto -mb-px aspect-[100/88] w-[72%] [clip-path:inset(-30%_-30%_0)] sm:w-[62%] xl:w-[54%]">
        <div className="hn-bot" data-leans={leans || undefined}>
          <CrewBot seat={seat} delay={650 + seat * 160} state={activity ? "working" : "done"} activity={activity} asleep={asleep} paused={!running} />
        </div>
      </div>
      <button type="button" aria-pressed={on} onClick={() => playing.pick(seat)} className={`hn-box ${FOCUS}`}>
        <span className="hn-line">
          <b>{ORDERS[seat].ask}</b>
          <span>2 vCPU · 4 GB<span className="max-sm:hidden"> RAM</span></span>
        </span>
        <span className="hn-line">
          <span><b>{asleep ? "Free" : MONTH}</b>{asleep ? " asleep" : "/mo if 24/7"}</span>
          <span className={asleep ? "invisible" : undefined}>free asleep</span>
        </span>
      </button>
    </li>
  );
}

/** The dashboard: a picture for each step until its live canvas is there, which goes on from the picture it finds. */
function Screen({ playing, seats, onLeans }: { playing: Playing; seats: RefObject<HTMLUListElement | null>; onLeans: (seat: number | null) => void }) {
  const { order, step, running, reduced, live, ready, fail } = playing;
  const frames = useRef<HTMLDivElement>(null);
  const camera = useRef<HTMLDivElement>(null);
  const app = useRef<(() => DOMRect | null) | null>(null);
  const Live = useLive(running);
  const [shows, setShows] = useState(false);
  const [opened, setOpened] = useState(false);
  const [loaded, setLoaded] = useState<ReadonlySet<string>>(() => new Set());
  // Under the live canvas the last picture stays as it was.
  const [last, setLast] = useState({ order, step });
  if (!live && (last.order !== order || last.step !== step)) setLast({ order, step });
  const now = ORDERS[last.order];
  const [fx, fy] = now.steps[last.step].focus;
  const [x, y] = now.steps[last.step].cursor;
  const next = last.step === ASLEEP ? [(last.order + 1) % ORDERS.length, 0] : [last.order, last.step + 1];
  const onReady = useCallback(() => {
    setShows(true);
    ready();
  }, [ready]);
  const onScene = useCallback((leans: number | null, open: boolean) => {
    onLeans(leans);
    setOpened(open);
  }, [onLeans]);
  return (
    <div ref={frames} className="deploy-window relative isolate overflow-hidden bg-canvas">
      <div ref={camera} className="deploy-camera hn-camera absolute" style={{ "--focus-x": fx / VIEW.width, "--focus-y": fy / VIEW.height } as CSSProperties}>
        {ORDERS.flatMap((o, i) =>
          o.steps.map(({ label }, s) => {
            const key = `${o.id}-${s}`;
            const here = i === last.order && s === last.step;
            if (!here && !loaded.has(key) && !(running && !live && i === next[0] && s === next[1])) return null;
            return (
              // The next one comes over the last, which goes once it's covered: nothing shows through them.
              <picture key={key} aria-hidden={!here} className={`absolute inset-0 ${here ? "z-10 motion-safe:transition-opacity motion-safe:duration-300" : "opacity-0 motion-safe:transition-opacity motion-safe:delay-300 motion-safe:duration-0"}`}>
                <source media="(prefers-color-scheme: light)" srcSet={frame("light", o.id, s)} />
                <img
                  width={VIEW.width} height={VIEW.height} draggable={false} src={frame("dark", o.id, s)}
                  fetchPriority={i === FIRST && s === 0 ? "high" : "low"} className="block w-full" alt={here ? label : ""}
                  onLoad={() => setLoaded((was) => (was.has(key) ? was : new Set(was).add(key)))}
                />
              </picture>
            );
          }),
        )}
        {!reduced && !shows && (
          <div aria-hidden className="deploy-pointer pointer-events-none absolute z-20" style={{ left: `${(100 * x) / VIEW.width}%`, top: `${(100 * y) / VIEW.height}%` }}>
            <MousePointer2 className="absolute -top-1 -left-1 size-6 fill-accent text-bg" strokeWidth={1.5} />
          </div>
        )}
      </div>
      {Live && !reduced && (
        <Fallback onFail={() => { setShows(false); setOpened(false); onLeans(null); fail(); }}>
          <div className="hn-live" data-on={shows || undefined}>
            <Live
              id={ORDERS[order].id} run={playing.run} step={step} theirs={playing.theirs} visit={playing.visit}
              waits={!live} playing={running} held={playing.touched} picture={pictureOf}
              window={frames} app={app}
              from={() => ({ x: camera.current!.offsetLeft, y: camera.current!.offsetTop })}
              seats={() => {
                const from = frames.current!.getBoundingClientRect().left;
                return [...seats.current!.children].map((li) => { const r = li.getBoundingClientRect(); return r.left + r.width / 2 - from; });
              }}
              onReady={onReady} onEnd={playing.next} onTouch={playing.touch} onOpen={playing.open} onScene={onScene}
            />
          </div>
        </Fallback>
      )}
      <Built order={ORDERS[order]} open={step === LIVE && (!live || opened)} playing={playing} app={app} />
    </div>
  );
}

const pictureOf = (id: OrderId, step: number) => frame(matchMedia("(prefers-color-scheme: light)").matches ? "light" : "dark", id, step);

/** The live canvas (live-canvas/stage.tsx), fetched once the page is quiet and this is on screen. Where it can't be, there are the pictures. */
function useLive(running: boolean) {
  const [Live, setLive] = useState<ComponentType<LiveProps> | null>(null);
  useEffect(() => {
    if (!running || Live || (navigator as { connection?: { saveData?: boolean } }).connection?.saveData) return;
    let here = true;
    const load = () => void import("../live-canvas/stage").then((m) => here && setLive(() => m.default), () => {});
    const quiet = () => (typeof requestIdleCallback === "function" ? requestIdleCallback(load, { timeout: 2500 }) : setTimeout(load, 600));
    const loaded = document.readyState === "complete";
    if (loaded) quiet();
    else addEventListener("load", quiet, { once: true });
    return () => {
      here = false;
      removeEventListener("load", quiet);
    };
  }, [running, Live]);
  return Live;
}
class Fallback extends Component<{ onFail: () => void; children: ReactNode }, { failed: boolean }> {
  state = { failed: false };
  static getDerivedStateFromError = () => ({ failed: true });
  componentDidCatch() {
    this.props.onFail();
  }
  render() {
    return this.state.failed ? null : this.props.children;
  }
}

/** What was built, opened out of its card on the dashboard at its own address, and closed back into it. */
function Built({ order, open, playing, app }: { order: Order; open: boolean; playing: Playing; app: RefObject<(() => DOMRect | null) | null> }) {
  const box = useRef<HTMLDivElement>(null);
  const [shown, setShown] = useState<Order | null>(open ? order : null);
  if (open && shown !== order) setShown(order);
  const { reduced } = playing;
  useLayoutEffect(() => {
    const el = box.current;
    if (!el || !shown) return;
    const card = app.current?.();
    if (reduced || !el.animate) {
      if (!open) setShown(null);
      return;
    }
    const to = el.getBoundingClientRect();
    const k = card ? card.width / to.width : 0.86;
    const small = {
      transform: card ? `translate(${card.left - to.left}px, ${card.top - to.top}px) scale(${k})` : "translate(6%, 5%) scale(0.86)",
      clipPath: `inset(0 0 ${card ? Math.max(0, to.height - card.height / k) : 0}px 0 round ${card ? 12 / k : 10}px)`,
    };
    const whole = { transform: "none", clipPath: "inset(-60px -60px -90px -60px round 10px)" };
    const moves = el.animate(open ? [{ ...small, opacity: 0 }, { opacity: 1, offset: 0.3 }, { ...whole, opacity: 1 }] : [{ ...whole, opacity: 1 }, { opacity: 1, offset: 0.7 }, { ...small, opacity: 0 }], {
      duration: open ? 520 : 420, easing: "cubic-bezier(0.32, 0.72, 0, 1)", fill: open ? "backwards" : "both",
    });
    if (!open) moves.onfinish = () => setShown(null);
    return () => moves.cancel();
  }, [open, shown, reduced, app]);
  if (!shown) return null;
  return (
    <div ref={box} className="hn-built" inert={!open} onPointerDownCapture={playing.hold} onFocusCapture={playing.hold}>
      <Site key={shown.id} id={shown.id} address={shown.address} close={playing.close} />
    </div>
  );
}

/**
 * The page's first screen: today's line, and three bots that each have something they'd build. Pick
 * one and it's built in the real dashboard underneath, and opened when it's online.
 */
export function Hero() {
  const playing = useOrders();
  const { state } = useMarkState();
  const { order, step, running, paused, reduced, theirs } = playing;
  const seats = useRef<HTMLUListElement>(null);
  const [leans, setLeans] = useState<number | null>(null);
  const Icon = paused ? Play : Pause;
  return (
    <section ref={playing.scene} className="sandbox-demo relative isolate overflow-hidden" data-live={running}>
      <div className={`${WRAP} pt-9 text-center sm:pt-[clamp(2.5rem,8svh,6rem)]`}>
        <div className="relative">
          <Sky />
          <h1 className="mx-auto max-w-[20ch] text-[clamp(2.5rem,11vw,4.25rem)] leading-[1.03] font-semibold tracking-[-0.05em] text-balance lg:max-w-none lg:text-[min(5.4vw,5rem)]">
            The cloud your agents ship to.
          </h1>
          <p className="mx-auto mt-5 max-w-[38rem] text-[16px] leading-[1.55] text-balance text-muted sm:text-[18px]">
            Bring your own machines, subscriptions and GitHub repos. <br className="max-sm:hidden" />
            Get sandboxes, code hosting, CI and serverless infrastructure.
          </p>
          <div className="mt-7 flex flex-wrap justify-center gap-2.5">
            <Link href="/download" className={`${BUTTON} hidden! gap-2.5 bg-fg pr-6 pl-5 text-bg computer:inline-flex! hover:bg-fg/85`}>
              <OwnSystemMark className="size-[18px]" />
              <span>Download for <OwnSystemName /></span>
            </Link>
            <Link href="/dashboard" className={`${BUTTON} border border-transparent bg-fg px-6 text-bg hover:bg-fg/85 computer:border-line-2 computer:bg-panel computer:text-fg computer:hover:border-subtle computer:hover:bg-panel`}>Get started</Link>
            <AgentSetup className={`${BUTTON} border border-line-2 bg-panel pr-4 pl-2.5 hover:border-subtle`} />
          </div>
        </div>
      </div>

      <div className={`${WIDE} pt-8 pb-12 text-center sm:pt-9 sm:pb-14`}>
        <figure id="tour" className="relative scroll-mt-20">
          <CrewLand state={state} className="-top-64 sm:-top-40" />
          <p className="hn-invite"><b>Pick one.</b> <span>They build it, you watch.</span></p>
          <ul ref={seats} aria-label="Have the bots build something" className="hn-seats">
            {CREW.map((bot, seat) => <Seat key={bot.name} seat={seat} playing={playing} leans={leans === seat} />)}
          </ul>
          <div className="overflow-hidden rounded-xl border border-line-2 text-left sm:rounded-2xl">
            <Screen playing={playing} seats={seats} onLeans={setLeans} />
          </div>
          <figcaption className="mt-3 flex min-h-8 items-center justify-between gap-4 text-left text-[13px] text-muted sm:text-[14px]">
            <span key={`${order}-${step}`} className="rise" aria-live={running && !theirs ? "off" : "polite"}>
              {ORDERS[order].steps[step].label}
              {step === ASLEEP && theirs && <button type="button" onClick={playing.open} className={`ml-2 rounded-sm font-medium text-fg hover:text-accent ${FOCUS}`}>Visit it</button>}
            </span>
            {!reduced && (
              <button
                type="button" aria-label={paused ? "Resume demo" : "Pause demo"} onClick={playing.toggle}
                className={`grid size-8 shrink-0 place-items-center rounded-full border border-line-2 text-muted transition-colors hover:border-subtle hover:text-fg ${FOCUS}`}
              >
                <Icon className="size-3.5" strokeWidth={1.5} />
              </button>
            )}
          </figcaption>
        </figure>
      </div>
    </section>
  );
}
