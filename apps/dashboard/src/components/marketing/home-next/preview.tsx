import { useReducedMotion } from "@roll/brand";
import { ArrowRight, ArrowUp, Check, GitPullRequest, Lock, RotateCcw, RotateCw } from "lucide-react";
import { useEffect, useRef, useState, type CSSProperties } from "react";
import toolbar from "@/assets/marketing/shop/toolbar.webp";
import { BotAvatar } from "@/components/bots/bot-avatar";
import { BotChip } from "@/components/bots/bot-chip";
import { Link } from "@/components/link";
import { useMarkActions } from "@/components/mark-state";
import type { Activity } from "@/lib/bot-activity";
import { colorVars } from "@/lib/bot-color";
import { productHref } from "@/lib/marketing";
import { BOTS } from "../bots";
import { Peek } from "../crew-sides";
import { DitherShore } from "../dither-shore";
import { useInView, useSeen } from "../in-view";
import { H2, WRAP } from "../layout";
import { FOCUS } from "../nav-panels";
import "../preview-chat.css";

// Today's preview (preview-chat.tsx) with the shop of the first screen in it: the same windows and asks, less above them.
// A shop's product page with each set of the asks below done, and roll's own toolbar for a preview, both
// taken by scripts/marketing-shots/previews.mjs. `101` is the first and the third done.
const pages = import.meta.glob<string>("../../../assets/marketing/shop/*.webp", { eager: true, import: "default" });
const page = (size: "wide" | "phone", done: readonly number[]) =>
  pages[`../../../assets/marketing/shop/${size}-${ASKS.map((_, i) => Number(done.includes(i))).join("")}.webp`];

type Box = readonly [x: number, y: number, w: number, h: number];

/** What you can ask Juno for, the file it changes and where that shows on the page (percent of each picture). */
const ASKS: readonly { ask: string; file: string; reply: string; wide: Box; phone: Box }[] = [
  { ask: "Show the lamp lit, on a real desk.", file: "gallery.tsx", reply: "The first photo is the lamp at work on a desk now.", wide: [3.5, 20.7, 47.9, 60.4], phone: [1, 9, 98, 38] },
  { ask: "Make green the default color.", file: "product.ts", reply: "Fern is picked first, in every photo.", wide: [53.5, 42.6, 44.5, 11.4], phone: [2.5, 59.5, 95, 7.5] },
  { ask: "Offer the matching tray and cup, and say what they save.", file: "bundle.tsx", reply: "There’s a bundle under the button, with the saving on it.", wide: [55.1, 70.2, 41.4, 21.5], phone: [4.5, 77.7, 91, 19.3] },
];

/** What Juno does with an ask, a line at a time. The page changes once the push is out. */
const WORK: readonly { text: (file: string) => string; activity: Activity; seconds: number }[] = [
  { text: (file) => `Reading ${file}`, activity: "reading", seconds: 0.9 },
  { text: (file) => `Editing ${file}`, activity: "editing", seconds: 1.5 },
  { text: () => "Pushing to the branch", activity: "running", seconds: 1.1 },
];

type Demo = {
  /** The asks so far, in order. The last one is in the works while `step` is a number. */
  asked: readonly number[];
  step: number | null;
  landed: boolean;
  /** Someone clicked: it waits for them from here on. */
  manual: boolean;
};
const START: Demo = { asked: [], step: null, landed: false, manual: false };

const doneOf = ({ asked, step }: Demo) => (step === null ? asked : asked.slice(0, -1));
const nextAsk = ({ asked }: Demo) => ASKS.findIndex((_, i) => !asked.includes(i));

function advance(was: Demo): Demo {
  if (was.step !== null) return { ...was, step: was.step + 1 < WORK.length ? was.step + 1 : null };
  if (was.landed) return START;
  const next = nextAsk(was);
  return next < 0 ? { ...was, landed: true } : { ...was, asked: [...was.asked, next], step: 0 };
}

const JUNO = BOTS.juno;

function Head({ size, className = "", activity, paused }: { size: number; className?: string; activity: Activity | null; paused: boolean }) {
  return (
    <BotAvatar
      owner="roll" handle={JUNO.seed} avatar={{ kind: "generated", seed: JUNO.seed, color: JUNO.color }} size={size}
      className={className} state={activity ? "working" : "done"} activity={activity} paused={paused}
    />
  );
}

/** The browser: the preview's own address, and the page as the branch has it. */
function Browser({ demo, near, paused }: { demo: Demo; near: boolean; paused: boolean }) {
  const done = doneOf(demo);
  const at = done.join();
  const [loaded, setLoaded] = useState<readonly string[]>([]);
  // The pages an ask away are fetched once the section is near, so the change shows at once.
  const sets = near && !demo.landed ? [done, ...ASKS.map((_, i) => i).filter((i) => !done.includes(i)).map((i) => [...done, i])] : [done];
  const shown = [...new Map([...sets, ...loaded.map((key) => key.split(",").filter(Boolean).map(Number))].map((set) => [[...set].sort().join(), set])).entries()].sort(([a], [b]) => a.localeCompare(b));
  const now = [...done].sort().join();
  const working = demo.step === null ? null : ASKS[demo.asked[demo.asked.length - 1]];
  const editing = demo.step === 1 || demo.step === 2;
  return (
    <div className="preview-browser relative min-w-0 overflow-hidden rounded-xl border border-line-2 bg-panel shadow-pop">
      <div className="flex h-11 items-center gap-3 border-b border-line px-3.5">
        <span aria-hidden className="flex gap-1.5 max-sm:hidden">
          {[0, 1, 2].map((i) => <span key={i} className="size-2.5 rounded-full bg-fg/15" />)}
        </span>
        <p className="mx-auto flex h-7 min-w-0 flex-1 items-center justify-center gap-2 rounded-lg bg-fg/[0.06] px-3 text-[12px] text-muted sm:max-w-md">
          <Lock aria-hidden className="size-3 shrink-0" strokeWidth={1.5} />
          <span className="truncate">{demo.landed ? "web-shop.up.roll.site" : "web-pr1271-shop.preview.roll.site"}</span>
        </p>
        <RotateCw key={at} aria-hidden className={`size-3.5 shrink-0 text-muted ${done.length ? "preview-reload" : ""}`} strokeWidth={1.5} />
      </div>
      <div className="preview-page relative overflow-hidden bg-canvas">
        {shown.map(([key, set]) => (
          <picture key={key} aria-hidden={key !== now} className={`absolute inset-0 motion-safe:transition-opacity motion-safe:duration-300 ${key === now ? "z-10" : "opacity-0"}`}>
            <source media="(width < 640px)" srcSet={page("phone", set)} />
            <img
              src={page("wide", set)} width={960} height={680} draggable={false} loading="lazy" className="block size-full object-cover object-top"
              alt={key === now ? `The shop’s lamp page${set.length ? `, changed: ${set.map((i) => ASKS[i].ask).join(" ")}` : ", as the pull request has it"}` : ""}
              onLoad={() => setLoaded((was) => (was.includes(key) ? was : [...was, key]))}
            />
          </picture>
        ))}
        {!demo.landed && <img src={toolbar} alt="" width={192} height={72} loading="lazy" draggable={false} className="absolute right-0 bottom-0 z-10 h-auto w-1/5 max-sm:hidden" />}
        {done.length > 0 && <span key={at} aria-hidden data-a="" className="preview-loading absolute inset-x-0 top-0 z-20 h-0.5 bg-(--bot)" />}
        {working && editing && (
          <div
            key={working.file} aria-hidden
            className="preview-mark absolute z-20 rounded-lg border-2 border-(--bot)"
            style={Object.fromEntries((["wide", "phone"] as const).flatMap((size) => working[size].map((n, i) => [`--${size}-${"xywh"[i]}`, `${n}%`]))) as CSSProperties}
          >
            <span className="absolute -top-8 right-3"><Head size={56} className="size-11 sm:size-14" activity={WORK[demo.step ?? 0].activity} paused={paused} /></span>
          </div>
        )}
      </div>
    </div>
  );
}

/** The chat with Juno: what you asked for, what it's doing, and the asks left. */
function Chat({ demo, paused, ask, land, again }: { demo: Demo; paused: boolean; ask: (i: number) => void; land: () => void; again: () => void }) {
  const log = useRef<HTMLDivElement>(null);
  const { asked, step, landed } = demo;
  useEffect(() => {
    if (log.current) log.current.scrollTop = log.current.scrollHeight;
  }, [asked.length, step, landed]);
  const left = ASKS.map((_, i) => i).filter((i) => !asked.includes(i));
  const working = step !== null;
  return (
    <div role="group" aria-label="Chat with Juno" className="preview-chat relative flex min-w-0 flex-col rounded-xl border border-line-2 bg-panel shadow-pop">
      <div className="flex items-center gap-3 border-b border-line px-4 py-3">
        <Head size={44} className="size-11 shrink-0" activity={working ? WORK[step].activity : null} paused={paused} />
        <div className="min-w-0">
          <p className="flex items-center gap-1.5 text-[14px] font-medium">Juno <BotChip /></p>
          <p className="mt-0.5 flex items-center gap-1.5 text-[12px] text-muted">
            <GitPullRequest aria-hidden className={`size-3.5 shrink-0 ${landed ? "text-accent" : "text-ok"}`} strokeWidth={1.5} />
            <span className="truncate">#1271 New lamp page</span>
          </p>
        </div>
      </div>
      <div ref={log} role="log" aria-label="Messages" className="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto px-4 py-4 text-[13.5px] leading-relaxed [scrollbar-width:none]">
        <p className="text-fg/90">The shop has a new lamp page. What should I change before it goes live?</p>
        {asked.map((i, n) => {
          const going = working && n === asked.length - 1;
          return (
            <div key={i} className="flex flex-col gap-3">
              <p className="rise max-w-[88%] self-end rounded-2xl rounded-br-md bg-fg/[0.08] px-3.5 py-2">{ASKS[i].ask}</p>
              {going ? (
                <p className="flex items-center gap-2 text-[13px] text-muted">
                  <span aria-hidden className="size-1.5 shrink-0 rounded-full bg-accent" />
                  <span key={step} className="rise min-w-0"><span className="shimmer">{WORK[step].text(ASKS[i].file)}</span></span>
                </p>
              ) : (
                <div className="rise">
                  <p className="text-fg/90">{ASKS[i].reply}</p>
                  <p className="mt-1 flex items-center gap-1.5 text-[12px] text-muted">
                    <Check aria-hidden className="size-3.5 text-ok" strokeWidth={2} /> Pushed, and the preview has it
                  </p>
                </div>
              )}
            </div>
          );
        })}
        {landed && <p className="rise text-fg/90">Landed. It’s going live on web-shop.up.roll.site.</p>}
      </div>
      <div className="flex flex-col gap-1.5 border-t border-line p-3">
        {!landed && left.map((i) => (
          <button
            key={i} type="button" disabled={working} onClick={() => ask(i)}
            className={`flex min-h-10 items-center gap-3 rounded-xl border border-line-2 bg-canvas py-1.5 pr-1.5 pl-3.5 text-left text-[13px] leading-snug transition-colors enabled:hover:border-subtle disabled:text-muted ${FOCUS}`}
          >
            <span className="min-w-0 flex-1">{ASKS[i].ask}</span>
            <span aria-hidden className={`grid size-7 shrink-0 place-items-center rounded-lg transition-colors ${working ? "bg-fg/10" : "bg-fg text-bg"}`}>
              <ArrowUp className="size-3.5" strokeWidth={2} />
            </span>
          </button>
        ))}
        {landed ? (
          <button type="button" onClick={again} className={`flex h-10 items-center justify-center gap-2 rounded-xl border border-line-2 text-[13px] font-medium transition-colors hover:border-subtle ${FOCUS}`}>
            <RotateCcw aria-hidden className="size-3.5" strokeWidth={1.5} /> Start over
          </button>
        ) : (
          <button
            type="button" disabled={working || !asked.length} onClick={land}
            className={`h-10 rounded-xl bg-fg text-[13px] font-medium text-bg transition enabled:hover:bg-fg/85 disabled:bg-fg/10 disabled:text-muted motion-safe:enabled:active:scale-[0.99] ${FOCUS}`}
          >
            Approve and land
          </button>
        )}
      </div>
    </div>
  );
}

/** The rest of the crew, looking over the top of the windows: at the page while Juno works on it, and up when it lands. */
function Watchers({ up, working, landed, paused }: { up: boolean; working: boolean; landed: boolean; paused: boolean }) {
  return (
    <div aria-hidden className="preview-watchers" data-up={up || undefined} data-landed={landed || undefined}>
      {[BOTS.bit, BOTS.clam, BOTS.otto].map(({ seed, color }) => (
        <BotAvatar key={seed} owner="roll" handle={seed} avatar={{ kind: "generated", seed, color }} size={150} className="size-(--watcher)" state={working ? "working" : "done"} activity={working ? "reading" : null} look paused={paused} />
      ))}
    </div>
  );
}

/**
 * A pull request's preview open in a browser, with the bot that's changing it beside it. It asks for
 * things by itself until someone clicks, then waits for them. Reduced motion only moves on clicks.
 */
export function Preview() {
  const scene = useRef<HTMLDivElement>(null);
  const inView = useInView(scene);
  const near = useInView(scene, "600px");
  const seen = useSeen(scene);
  const reduced = useReducedMotion();
  const { play } = useMarkActions();
  const [demo, setDemo] = useState(START);
  const { asked, step, landed, manual } = demo;

  // An ask someone made is worked on wherever they've scrolled to.
  const running = step !== null ? manual || inView : inView && !manual && !reduced;
  useEffect(() => {
    if (!running) return;
    const seconds = step !== null ? (reduced ? 0.4 : WORK[step].seconds) : landed ? 5 : asked.length ? 3.2 : 2.4;
    const timer = setTimeout(() => setDemo(advance), seconds * 1000);
    return () => clearTimeout(timer);
  }, [running, reduced, asked, step, landed]);
  useEffect(() => {
    if (landed) play([["success", 1500]]);
  }, [landed, play]);

  return (
    <section id="previews" className="relative scroll-mt-16 overflow-hidden border-t border-line">
      <Peek bot={BOTS.zed} side="left" activity="writing" className="bottom-40 max-[106rem]:hidden" />
      <Peek bot={BOTS.rex} side="right" className="bottom-80 max-[106rem]:hidden" />
      <div className={`${WRAP} py-20 sm:py-24`}>
        <div className="grid items-end gap-5 lg:grid-cols-2 lg:gap-16">
          <h2 className={H2}>Open the preview. Tell your bot what to change.</h2>
          <div>
            <p className="max-w-xl text-[16px] leading-relaxed text-pretty text-muted sm:text-[18px]">
              Here’s the lamp shop again, with a change that isn’t live yet. It has an address of its own, so you can try it and have your bot fix what you don’t like.
            </p>
            <Link href={productHref("previews")} className="mt-4 inline-flex items-center gap-2 text-[14px] font-medium hover:text-accent">
              How previews work <ArrowRight className="size-4" strokeWidth={1.5} />
            </Link>
          </div>
        </div>
        <div ref={scene} className="preview-scene relative mt-20 sm:mt-36" style={{ "--bot": colorVars(JUNO.color).fill } as CSSProperties}>
          <DitherShore pushes={doneOf(demo).length + Number(landed)} />
          <Watchers up={seen || reduced} working={step !== null} landed={landed} paused={!inView} />
          <Browser demo={demo} near={near} paused={!inView} />
          <Chat
            demo={demo} paused={!inView}
            ask={(i) => setDemo((was) => ({ ...was, asked: [...was.asked, i], step: 0, manual: true }))}
            land={() => setDemo((was) => ({ ...was, landed: true, manual: true }))}
            again={() => setDemo({ ...START, manual: true })}
          />
        </div>
      </div>
    </section>
  );
}
