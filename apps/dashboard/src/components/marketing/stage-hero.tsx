import { useReducedMotion } from "@roll/brand";
import { Pause, Play } from "lucide-react";
import { useEffect, useRef, useState, type CSSProperties } from "react";
import { GitHubMark, type Glyph } from "@/components/agents/brand-icons";
import { GeminiLogo, GrokLogo, MuseLogo } from "@/components/agents/provider-logos";
import { ClaudeLogo, OpenAILogo } from "@/components/agents/provider-marks";
import { Link } from "@/components/link";
import { useMarkActions, useMarkState } from "@/components/mark-state";
import type { Activity } from "@/lib/bot-activity";
import { SANDBOX_RATE } from "@/lib/marketing";
import { shown } from "@/lib/shown";
import { AgentSetup } from "./agent-setup";
import { CREW, CrewBot, CrewLand } from "./crew";
import { SCENES, Screen } from "./deploy-demo";
import { useInView } from "./in-view";
import { WRAP } from "./layout";
import { FOCUS } from "./nav-panels";
import { OTHER_SANDBOXES, timesOurs } from "./other-sandboxes";
import { OwnSystemMark, OwnSystemName } from "./system-marks";

const IDLE = SCENES.length - 1;
const LIVE = IDLE - 1;

/** The lower two logos stay outside the row of buttons, however narrow the page (`--low`, in `Sky`, is their height). */
const BESIDE = "min(20%, calc(50% - 23.5rem))";

/**
 * Subscriptions the model gateway signs in to (docs/code/gateway.md, "Subscriptions"), and where
 * each floats around the words on a wide screen: from the left or right edge, from the top, its
 * size in rem and its tilt. Narrower screens line them up above the headline.
 */
const PLANS: { name: string; Icon: Glyph; ink: string; side: "left" | "right"; x: string; y: string; size: number; tilt: number }[] = [
  { name: "Meta", Icon: MuseLogo, ink: "text-(--logo-meta)", side: "left", x: "1%", y: "-14%", size: 3.5, tilt: 7 },
  { name: "Claude", Icon: ClaudeLogo, ink: "text-(--logo-claude)", side: "left", x: "6.5%", y: "46%", size: 5.25, tilt: -8 },
  { name: "Gemini", Icon: GeminiLogo, ink: "text-(--logo-google) [&_path]:fill-current", side: "left", x: BESIDE, y: "var(--low)", size: 4, tilt: 6 },
  { name: "GitHub Copilot", Icon: GitHubMark, ink: "text-fg", side: "right", x: BESIDE, y: "var(--low)", size: 4, tilt: -6 },
  { name: "ChatGPT", Icon: OpenAILogo, ink: "text-(--logo-chatgpt)", side: "right", x: "6.5%", y: "46%", size: 5.25, tilt: 8 },
  { name: "Grok", Icon: GrokLogo, ink: "text-fg", side: "right", x: "1%", y: "-14%", size: 3.5, tilt: -7 },
];

/** The logos in the sky, each drifting on its own time. They pause with the demo. */
function Sky() {
  return (
    <ul aria-label="Subscriptions you can bring" className="mb-8 flex items-center justify-center gap-[2.4vw] sm:gap-5 lg:pointer-events-none lg:absolute lg:inset-0 lg:mb-0 lg:block lg:[--low:94%] xl:[--low:80%]">
      {PLANS.map(({ name, Icon, ink, side, x, y, size, tilt }, i) => (
        <li
          key={name}
          className="max-lg:odd:translate-y-1.5 max-lg:even:-translate-y-1.5 lg:absolute lg:top-(--y) lg:right-(--right) lg:left-(--left)"
          style={{ "--y": y, "--left": side === "left" ? x : "auto", "--right": side === "right" ? x : "auto", "--size": `${size}rem` } as CSSProperties}
        >
          <span data-a="" className="stage-drift block" style={{ animationDuration: `${6.5 + i * 0.7}s`, animationDelay: `${-i * 1.9}s` }}>
            <span
              role="img" aria-label={name}
              className="grid size-[min(11.5vw,3.25rem)] place-items-center rounded-[24%] border border-line-2 bg-panel lg:size-(--size)"
              style={{ rotate: `${tilt}deg` }}
            >
              <Icon className={`size-1/2 ${ink}`} />
            </span>
          </span>
        </li>
      ))}
    </ul>
  );
}

/** The actions are the same height, so they read as one row. */
const BUTTON = `inline-flex h-11 items-center justify-center rounded-lg text-[14px] sm:h-12 sm:text-[15px] font-medium transition motion-safe:active:scale-[0.98] ${FOCUS}`;

const AWAKE = `$${SANDBOX_RATE.running.price_usd.toFixed(4)}`;

/** A bot at its laptop in its own sandbox: an open box that stands on the dashboard's top edge. */
function Seat({ seat, activity, asleep, paused }: { seat: number; activity: Activity | null; asleep: boolean; paused: boolean }) {
  const { name } = CREW[seat];
  const other = OTHER_SANDBOXES[seat];
  const times = `${timesOurs(other.hourly)}×`;
  return (
    <li className="stage-box relative min-w-0 flex-1 sm:w-[10rem] sm:flex-none xl:w-[15.5rem]" style={{ animationDelay: `${250 + seat * 160}ms` }}>
      <div aria-hidden className="relative mx-auto -mb-px aspect-[100/88] w-[72%] [clip-path:inset(-30%_-30%_0)] sm:w-[68%] xl:w-[58%]">
        <CrewBot seat={seat} delay={650 + seat * 160} state={activity ? "working" : "done"} activity={activity} asleep={asleep} paused={paused} />
      </div>
      <div className="relative rounded-t-[10px] border border-b-0 border-line-2 bg-panel px-1.5 py-2 text-left text-[10.5px] leading-[1.5] whitespace-nowrap text-muted min-[380px]:px-2 sm:rounded-t-xl sm:px-3.5 sm:text-[12px]">
        <p className="items-baseline justify-between xl:flex">
          <span className="block text-[11px] font-medium text-fg sm:text-[13px]">
            <span className="max-[379px]:hidden">{name}’s sandbox</span>
            <span className="min-[380px]:hidden">Sandbox</span>
          </span>
          <span>2 vCPU · 4 GB<span className="max-sm:hidden"> RAM</span></span>
        </p>
        <p className="items-baseline justify-between xl:flex">
          <span>
            <span className="text-[12px] font-medium text-fg tabular-nums sm:text-[13px]">{asleep ? "Free" : AWAKE}</span>
            {asleep ? " asleep" : <>/h<span className="max-[379px]:hidden">ou</span>r</>}
          </span>
          <span className={`block font-medium text-fg max-[379px]:hidden ${asleep ? "invisible" : ""}`}>
            <span className="sm:hidden">{other.name}: {times} more</span>
            <span className="max-sm:hidden">{times} less than {other.name}</span>
          </span>
        </p>
      </div>
    </li>
  );
}

/** The demo runs on screen, in a visible tab, until it's paused. Never with reduced motion. */
function useDemo() {
  const scene = useRef<HTMLElement>(null);
  const inView = useInView(scene);
  const reduced = useReducedMotion();
  const [visible, setVisible] = useState(true);
  const [paused, setPaused] = useState(false);
  useEffect(() => {
    const change = () => setVisible(shown());
    change();
    document.addEventListener("visibilitychange", change);
    return () => document.removeEventListener("visibilitychange", change);
  }, []);
  return { scene, running: inView && visible && !paused && !reduced, reduced, paused, toggle: () => setPaused((was) => !was) };
}

function DemoPause({ demo }: { demo: ReturnType<typeof useDemo> }) {
  if (demo.reduced) return null;
  const Icon = demo.paused ? Play : Pause;
  return (
    <button
      type="button"
      aria-label={demo.paused ? "Resume demo" : "Pause demo"}
      onClick={demo.toggle}
      className={`grid size-8 shrink-0 place-items-center rounded-full border border-line-2 text-muted transition-colors hover:border-subtle hover:text-fg ${FOCUS}`}
    >
      <Icon className="size-3.5" strokeWidth={1.5} />
    </button>
  );
}

/**
 * The home page's hero: one line, and under it the real dashboard on autopilot with the three bots
 * from its sidebar on its top edge, each in a sandbox with its size, its price and how
 * far that is below another's on the front.
 */
export function StageHero() {
  const demo = useDemo();
  const { play } = useMarkActions();
  const { state } = useMarkState();
  const [at, setAt] = useState(0);
  const { running } = demo;
  const scene = SCENES[at];

  // Reduced motion shows the shop once it's live.
  useEffect(() => {
    if (demo.reduced) setAt(LIVE);
  }, [demo.reduced]);

  useEffect(() => {
    if (!running) return;
    const timer = setTimeout(() => {
      const to = (at + 1) % SCENES.length;
      setAt(to);
      if (SCENES[to].title === "Deploy") play([["deploying", 2400]]);
      if (to === LIVE) play([["success", 1500]]);
    }, scene.seconds * 1000);
    return () => clearTimeout(timer);
  }, [at, running, scene.seconds, play]);

  return (
    <section ref={demo.scene} className="sandbox-demo relative isolate overflow-hidden" data-live={running}>
      <div className={`${WRAP} pt-9 pb-12 text-center sm:pt-[clamp(2.5rem,8svh,6rem)] sm:pb-16`}>
      <div className="relative">
      <Sky />
      <h1 className="mx-auto max-w-[20ch] text-[clamp(2.5rem,11vw,4.25rem)] leading-[1.03] font-semibold tracking-[-0.05em] text-balance lg:max-w-none lg:text-[min(5.4vw,5rem)]">
        The cloud your agents ship to.
      </h1>
      <p className="mx-auto mt-5 max-w-[38rem] text-[16px] leading-[1.55] text-balance text-muted sm:text-[18px]">
        Bring your own machines, subscriptions and GitHub repos. <br className="max-sm:hidden" />
        Get sandboxes, code hosting, CI and serverless infrastructure.
      </p>
      {/* On a computer the app leads, with its system's logo; on a phone, which has none, starting does. */}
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
        <ul aria-label="Bots at work" className="flex items-end justify-center gap-1.5 px-2.5 [clip-path:inset(-30%_-30%_0)] sm:gap-6 lg:gap-9">
          {CREW.map((bot, seat) => (
            <Seat key={bot.name} seat={seat} activity={scene.motion[seat]} asleep={at === IDLE} paused={!running} />
          ))}
        </ul>
        <div className="overflow-hidden rounded-xl border border-line-2 text-left sm:rounded-2xl">
          <Screen at={at} running={running} reduced={demo.reduced} />
        </div>
        <figcaption className="mt-3 flex min-h-8 items-center justify-between gap-4 text-left text-[13px] text-muted sm:text-[14px]">
          <span key={at} className="rise" aria-live={running ? "off" : "polite"}>{scene.label}</span>
          <DemoPause demo={demo} />
        </figcaption>
      </figure>
      </div>
    </section>
  );
}
