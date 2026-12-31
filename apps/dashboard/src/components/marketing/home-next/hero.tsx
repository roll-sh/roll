import { ArrowUp, MousePointer2, Pause, Play } from "lucide-react";
import { useState, type CSSProperties } from "react";
import { Link } from "@/components/link";
import { useMarkState } from "@/components/mark-state";
import { SANDBOX_RATE } from "@/lib/marketing";
import { AgentSetup } from "../agent-setup";
import { CREW, CrewBot, CrewLand } from "../crew";
import { WRAP } from "../layout";
import { FOCUS } from "../nav-panels";
import { OTHER_SANDBOXES, timesOurs } from "../other-sandboxes";
import { OwnSystemMark, OwnSystemName } from "../system-marks";
import { ASLEEP, FIRST, frame, LIVE, ORDERS, VIEW, type Order } from "./orders";
import { Site } from "./sites";
import { Sky } from "./sky";
import { useOrders } from "./use-orders";

/** The actions are the same height, so they read as one row. */
const BUTTON = `inline-flex h-11 items-center justify-center rounded-lg text-[14px] sm:h-12 sm:text-[15px] font-medium transition motion-safe:active:scale-[0.98] ${FOCUS}`;
const AWAKE = `$${SANDBOX_RATE.running.price_usd.toFixed(4)}`;

type Playing = ReturnType<typeof useOrders>;

/** A bot at its laptop, and on the front of its box what it would build for you. */
function Seat({ seat, playing }: { seat: number; playing: Playing }) {
  const other = OTHER_SANDBOXES[seat];
  const times = `${timesOurs(other.hourly)}×`;
  const { order, step, running } = playing;
  const asleep = step === ASLEEP;
  const on = seat === order;
  const activity = ORDERS[order].steps[step].motion[seat];
  return (
    <li className="stage-box hn-seat" style={{ animationDelay: `${250 + seat * 160}ms` }}>
      <div aria-hidden className="relative mx-auto -mb-px aspect-[100/88] w-[72%] [clip-path:inset(-30%_-30%_0)] sm:w-[62%] xl:w-[54%]">
        <CrewBot seat={seat} delay={650 + seat * 160} state={activity ? "working" : "done"} activity={activity} asleep={asleep} paused={!running} />
      </div>
      <button type="button" aria-pressed={on} onClick={() => playing.pick(seat)} className={`hn-box ${FOCUS}`}>
        <span className="min-w-0 flex-1">
          <span className="hn-ask">{ORDERS[seat].ask}</span>
          <span className="hn-rate">
            {asleep ? "Free asleep" : <>{AWAKE}/hour</>}
            <span className={`block font-medium text-fg max-sm:text-[10px] max-sm:tracking-[-0.02em] max-[379px]:hidden ${asleep ? "invisible" : ""}`}>
              <span className="sm:hidden">{other.name}: {times} more</span>
              <span className="max-sm:hidden">{times} less than {other.name}</span>
            </span>
          </span>
        </span>
        <span aria-hidden className="hn-go"><ArrowUp className="size-3.5" strokeWidth={2} /></span>
      </button>
    </li>
  );
}

/** The dashboard, a picture for each step. The next one is fetched ahead, in the browser's own colour scheme. */
function Screen({ playing }: { playing: Playing }) {
  const { order, step, running, reduced } = playing;
  const [loaded, setLoaded] = useState<ReadonlySet<string>>(() => new Set());
  const now = ORDERS[order];
  const [fx, fy] = now.steps[step].focus;
  const [x, y] = now.steps[step].cursor;
  const next = step === ASLEEP ? [(order + 1) % ORDERS.length, 0] : [order, step + 1];
  return (
    <div className="deploy-window relative isolate overflow-hidden bg-canvas">
      <div className="deploy-camera absolute" style={{ "--focus-x": fx / VIEW.width, "--focus-y": fy / VIEW.height } as CSSProperties}>
        {ORDERS.flatMap((o, i) =>
          o.steps.map(({ label }, s) => {
            const key = `${o.id}-${s}`;
            const here = i === order && s === step;
            if (!here && !loaded.has(key) && !(running && i === next[0] && s === next[1])) return null;
            return (
              <picture key={key} aria-hidden={!here} className={`absolute inset-0 motion-safe:transition-opacity motion-safe:duration-300 ${here ? "z-10" : "opacity-0"}`}>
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
        {!reduced && (
          <div aria-hidden className="deploy-pointer pointer-events-none absolute z-20" style={{ left: `${(100 * x) / VIEW.width}%`, top: `${(100 * y) / VIEW.height}%` }}>
            <span key={`${order}-${step}`} data-a="" className="absolute -top-2 -left-2 size-5 rounded-full border border-accent motion-safe:animate-[replay-click_900ms_ease-out_650ms_both]" />
            <MousePointer2 className="absolute -top-1 -left-1 size-6 fill-accent text-bg" strokeWidth={1.5} />
          </div>
        )}
      </div>
      <Built key={`${order}-${step === LIVE}`} order={now} open={step === LIVE} playing={playing} />
    </div>
  );
}

/** What was built, opened over the dashboard at its own address. */
function Built({ order, open, playing }: { order: Order; open: boolean; playing: Playing }) {
  if (!open) return null;
  return (
    <div className="hn-built" onPointerDownCapture={playing.hold} onFocusCapture={playing.hold}>
      <Site id={order.id} address={order.address} close={playing.close} />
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
  const Icon = paused ? Play : Pause;
  return (
    <section ref={playing.scene} className="sandbox-demo relative isolate overflow-hidden" data-live={running}>
      <div className={`${WRAP} pt-9 pb-12 text-center sm:pt-[clamp(2.5rem,8svh,6rem)] sm:pb-14`}>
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

        <figure id="tour" className="relative mt-8 scroll-mt-20 sm:mt-9">
          <CrewLand state={state} className="-top-64 sm:-top-40" />
          <p className="hn-invite"><b>Pick one.</b> <span>They build it, you watch.</span></p>
          <ul aria-label="Have the bots build something" className="hn-seats">
            {CREW.map((bot, seat) => <Seat key={bot.name} seat={seat} playing={playing} />)}
          </ul>
          <div className="overflow-hidden rounded-xl border border-line-2 text-left sm:rounded-2xl">
            <Screen playing={playing} />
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
