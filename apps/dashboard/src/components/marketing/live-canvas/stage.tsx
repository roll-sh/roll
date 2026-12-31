import "../../workspace/canvas/canvas.css";
import "./live.css";
import { Check, Image as Photo, LampDesk, LucideProvider, Maximize2, MoreHorizontal, MousePointer2, PenLine, Search, ShoppingCart, X, type LucideIcon } from "lucide-react";
import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type PointerEvent as Press, type RefObject } from "react";
import { MarkStateProvider } from "@/components/mark-state";
import { activityOf } from "@/lib/bot-activity";
import { colorVars } from "@/lib/bot-color";
import { activeTurn, planOf, stepLine } from "@/lib/bot-state";
import type { Chat } from "@/lib/bots-api";
import type { TeamRow } from "@/lib/bots-team";
import { BotAvatar } from "../../bots/bot-avatar";
import { ChatTranscript, Composer } from "../../bots/chat";
import { headButton, PanelHead, StateLine } from "../../bots/panel-head";
import type { BoardField } from "../../workspace/board-field";
import { Node, type Asks, type Linked } from "../../workspace/canvas/card";
import type { Says } from "../../workspace/canvas/facts";
import { FindButton, FitButton, TidyButton } from "../../workspace/canvas/foot";
import { Ground } from "../../workspace/canvas/ground";
import { linesOf } from "../../workspace/canvas/lines";
import { Wire } from "../../workspace/canvas/wire";
import { BOTS } from "../bots";
import { CREW } from "../crew";
import { Motion, SETTLED } from "./motion";
import { sceneAt, secondsOf, type Scene, type Send } from "./scene";
import { CANVAS, DEPLOY, FRAME, LIVE, type StoryId } from "./story";

/** What's being built: which of the three, for the how manyth time, and how far it is. */
export type Playing = { id: StoryId; run: number; step: number; theirs: boolean; /** Straight to the website, which is there already. */ visit: boolean };
export type LiveProps = Playing & {
  /** The picture's still on: this is where it stands, and what comes next sets it off. */
  waits: boolean;
  playing: boolean;
  /** Somebody is at it: it goes on once they've let it be. */
  held: boolean;
  /** Whether to look at `step`'s picture for what isn't live. */
  picture: (id: StoryId, step: number) => string;
  /** The window it's in, and where its camera stands in there now. */
  window: RefObject<HTMLDivElement | null>;
  from: () => { x: number; y: number };
  /** The middle of each bot's box, from the window's left. */
  seats: () => number[];
  onReady: () => void;
  onEnd: () => void;
  onTouch: () => void;
  onOpen: () => void;
  /** Who leans over, and whether the website is open. */
  onScene: (leans: number | null, opened: boolean) => void;
  /** Where the app's card is. */
  app: RefObject<(() => DOMRect | null) | null>;
};

const HERE = Object.values(BOTS);
const noAsks: Omit<Asks, "open"> = { rest() {}, menu() {}, connect() {}, make() {}, drop() {} };
const SIZE = { w: 308, h: 140 };
const sizes = () => SIZE;
const nobody: Linked[] = [];
const GLYPH: Record<Send["what"], LucideIcon> = { order: LampDesk, cart: ShoppingCart, search: Search, photo: Photo, name: PenLine, answer: Check };
const bodyOf = (who: number) => (who < 0 ? null : HERE[who % HERE.length]);

/** The value from last time while it says the same, so what's drawn from it isn't drawn again. */
function useSame<T>(value: T): T {
  const kept = useRef<{ said: string; value: T }>(undefined);
  const said = JSON.stringify(value);
  if (kept.current?.said !== said) kept.current = { said, value };
  return kept.current.value;
}

const Card = memo(function Card({ says, linked, at, look, asks }: { says: Says; linked: readonly Linked[]; at: { x: number; y: number }; look: string; asks: Asks }) {
  const same = useSame(says);
  return <Node says={same} linked={linked} spent={null} at={at} size={SIZE} look={look} current={false} removes={false} connects={false} bare asks={asks} />;
});

/** The project's canvas: the dashboard's own cards and lines, and over them what the crew does. */
function World({ scene, hovered, asks, run }: { scene: Scene; hovered: string; asks: Asks; run: RefObject<HTMLDivElement | null> }) {
  const { cards, at, lines, story } = scene;
  const drawn = useMemo(() => linesOf(lines, at, sizes), [lines.map((l) => l.join()).join(" "), at]); // eslint-disable-line react-hooks/exhaustive-deps -- by what's in it
  const names = cards.map((c) => c.key).join() + drawn.length;
  const linked = useMemo(() => {
    const by = new Map<string, Linked[]>();
    const add = (key: string, other: string) => by.set(key, [...(by.get(key) ?? []), cards.find((c) => c.key === other)!]);
    for (const { edge: [a, b] } of drawn) {
      if (a.startsWith("service:")) add(a, b);
      if (!b.startsWith("service:")) add(b, a);
    }
    return by;
  }, [names]); // eslint-disable-line react-hooks/exhaustive-deps -- by who's there
  const busy = new Set(scene.sends.map((s) => s.edge));
  const seats = scene.ropes;
  return (
    <div ref={run} className="lc-run absolute inset-0">
      <div className="pc-world">
        <svg width="1" height="1" className="pc-edges" aria-hidden="true">
          {drawn.map((l) => (
            <Wire key={l.key} line={l} to={cards.find((c) => c.key === l.edge[1])?.kind} look={busy.has(l.key) || l.edge.includes(hovered) ? "hot" : scene.dims ? "quiet" : undefined} data-line={l.key} />
          ))}
        </svg>
        {scene.visitors.map((v) => (
          <div key={v.id} data-visitor={v.id} className="lc-visitor">
            <Head who={v.who} seat={story.seat} />
          </div>
        ))}
        <svg width="1" height="1" className="lc-over" aria-hidden="true">
          {scene.sends.map((s) => {
            const Glyph = GLYPH[s.what];
            const { fill, ink } = colorVars(bodyOf(s.who)?.color ?? CREW[story.seat].color);
            return (
              <g key={s.id} data-send={s.id} style={{ color: ink }}>
                <circle r="15" style={{ fill }} />
                <Glyph x={-8.5} y={-8.5} width={17} height={17} strokeWidth={1.75} />
              </g>
            );
          })}
        </svg>
        <div className="pc-cards">
          {cards.map((s) => (
            <Card key={s.key} says={s} linked={linked.get(s.key) ?? nobody} at={at[s.key]} look={hovered === s.key ? "active" : scene.dims ? "quiet" : ""} asks={asks} />
          ))}
        </div>
        <svg width="1" height="1" className="lc-over lc-ropes" aria-hidden="true">
          {seats.map((r) => (
            <g key={r.key} data-rope={r.key} style={{ color: colorVars(CREW[r.by].color).fill, "--px": 1 / story.view.k } as CSSProperties}>
              <path />
              <circle r={5 / story.view.k} />
            </g>
          ))}
        </svg>
      </div>
    </div>
  );
}

const Head = memo(function Head({ who, seat }: { who: number; seat: number }) {
  const b = bodyOf(who) ?? CREW[seat];
  return <BotAvatar owner="roll" handle={b.seed} avatar={{ kind: "generated", seed: b.seed, color: b.color }} size={64} />;
});

/** Its bot's chat, beside it: the dashboard's own panel. */
const Talk = memo(function Talk({ scene, now, grew }: { scene: Pick<Scene, "story" | "chat" | "typed" | "id">; now: number; grew: (by: number) => void }) {
  const { story, chat } = scene;
  const crew = CREW[story.seat];
  const bot = useMemo(() => ({ owner: "acme", handle: story.bot, display_name: crew.name, avatar: { kind: "generated" as const, seed: crew.seed, color: crew.color } }), [story, crew]);
  const turn = chat && activeTurn(chat.turns);
  const step = chat?.live?.step ?? null;
  const said = step && stepLine(step);
  const row = {
    kind: turn ? "working" : "idle", state: step ? "working" : turn ? "thinking" : undefined, activity: activityOf(step), asleep: false,
    line: said ? said.verb : turn ? "Thinking" : null, arg: said?.arg || null, code: !!said?.code, tone: turn ? "accent" : "muted", since: turn?.started_at ?? null, until: null,
  } as unknown as TeamRow;
  const inner = useRef<HTMLDivElement>(null);
  const tall = useRef(0);
  useLayoutEffect(() => {
    const now = inner.current?.offsetHeight ?? 0;
    if (tall.current && now > tall.current) grew(now - tall.current);
    tall.current = now;
  }, [chat, grew]);
  const fill = useMemo(() => (scene.typed || chat ? { text: scene.typed, at: scene.typed.length } : null), [scene.typed, !chat]); // eslint-disable-line react-hooks/exhaustive-deps
  return (
    <div className="lc-run absolute inset-0 flex flex-col">
      <PanelHead bot={bot} row={row} line={<StateLine row={row} about="Builds and deploys apps" blocker={null} busy={false} onFix={() => {}} now={now} />}>
        {[MoreHorizontal, Maximize2, X].map((Icon, i) => <button key={i} type="button" tabIndex={-1} className={headButton}><Icon className="size-4" /></button>)}
      </PanelHead>
      <div className="lc-talk min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto flex min-h-full w-full flex-col justify-end px-4 pt-6 pb-4">
          <div ref={inner}>
            {chat && <Said chat={chat} bot={bot} />}
          </div>
        </div>
      </div>
      <div className="mx-auto w-full shrink-0 px-4 pb-3">
        <Composer running={!!turn} fill={fill} label={`Message ${crew.name}`} placeholder={turn ? "Tell it something while it works" : `Message ${crew.name}`} here={{ name: story.project, what: story.project, href: "/" } as never} onSend={() => {}} onStop={() => {}} />
      </div>
    </div>
  );
});
function Said({ chat, bot }: { chat: Chat; bot: { owner: string; handle: string; display_name: string; avatar: object } }) {
  const ctx = { owner: bot.owner, handle: bot.handle, avatar: bot.avatar, chat, plan: { turn: activeTurn(chat.turns)?.id ?? null, items: planOf(chat) }, routine: () => null, landed: null, question: null } as unknown as Parameters<typeof ChatTranscript>[0]["ctx"];
  return <ChatTranscript ctx={ctx} fresh={chat.fresh} empty={null} start={<p className="pb-6 text-center text-[11.5px] text-subtle">The start of your chat with {bot.display_name}</p>} />;
}

/** One time something is built, from its first card to its sleep. The one before it fades as it comes. */
function useScene(p: LiveProps, t: number) {
  const [now] = useState(() => Math.floor(Date.now() / 1000));
  const scene = sceneAt(p.id, p.step, p.waits ? Infinity : t, p.theirs, now);
  const chat = useSame(scene.chat);
  return { scene: { ...scene, chat }, now };
}

export default function Stage(p: LiveProps) {
  const camera = useRef<HTMLDivElement>(null);
  const stage = useRef<HTMLDivElement>(null);
  const cursor = useRef<HTMLDivElement>(null);
  const talk = useRef<HTMLDivElement>(null);
  const host = useRef<HTMLDivElement>(null);
  const world = useRef<HTMLDivElement>(null);
  const field = useRef<BoardField>(null);
  const motion = useRef<Motion>(null);
  const [moment, setMoment] = useState({ of: "", t: 0 });
  const [hovered, setHovered] = useState("");
  const [dragging, setDragging] = useState("");
  const of = `${p.run}:${p.step}`;
  // Back at what was built, everybody has been there.
  const starts = p.visit && p.step === LIVE ? SETTLED : 0;
  const t = moment.of === of ? moment.t : starts;
  const { scene, now } = useScene(p, t);
  const say = useRef(p);
  say.current = p;

  // The run before this one, on its way out.
  const [gone, setGone] = useState<{ run: number; scene: Scene; now: number } | null>(null);
  const last = useRef({ run: p.run, scene, now });
  if (last.current.run !== p.run) {
    const was = last.current;
    last.current = { run: p.run, scene, now };
    setGone(was);
  } else last.current = { run: p.run, scene, now };
  useEffect(() => {
    if (!gone) return;
    const timer = setTimeout(() => setGone(null), 520);
    return () => clearTimeout(timer);
  }, [gone]);

  useLayoutEffect(() => {
    const m = (motion.current = new Motion(
      { camera: camera.current!, stage: stage.current!, cursor: cursor.current!, talk },
      { tick: (t) => setMoment({ of: `${say.current.run}:${say.current.step}`, t }), end: () => say.current.onEnd() },
    ));
    say.current.app.current = () => m.app();
    const el = say.current.window.current!;
    let first = true;
    const fit = () => {
      const w = el.clientWidth, h = el.clientHeight;
      m.seats = say.current.seats();
      m.fit(w, h, camera.current!.offsetWidth, first ? say.current.from() : undefined);
      first = false;
    };
    fit();
    const ro = new ResizeObserver(fit);
    ro.observe(el);
    return () => {
      ro.disconnect();
      m.destroy();
      say.current.app.current = null;
    };
  }, []);

  // A new step starts from its beginning, before anything of it is on the page.
  const begun = useRef("");
  useLayoutEffect(() => {
    const m = motion.current!;
    if (begun.current !== of) {
      begun.current = of;
      m.t = starts;
    }
    m.ends = p.theirs && p.step >= LIVE ? Infinity : secondsOf(p.id, p.step, p.theirs);
    m.rate = p.theirs && p.step < LIVE ? 1.25 : 1;
    m.playing = p.playing && !p.waits;
    m.held = p.held;
    if (p.playing && !p.held) m.back();
    m.sync(scene, world.current!);
  });
  const { onReady, onScene } = p;
  useEffect(() => {
    // Its pictures and its letters are there too.
    let here = true;
    void Promise.all([document.fonts?.ready, ...[...stage.current!.querySelectorAll("img")].map((i) => i.decode().catch(() => null))]).then(() => requestAnimationFrame(() => here && onReady()));
    return () => void (here = false);
  }, [onReady]);
  useEffect(() => onScene(scene.leans, scene.opened), [onScene, scene.leans, scene.opened]);

  // ── hands ──
  const hand = useRef<{ x: number; y: number; id: number; key: string; to: ReturnType<Motion["grab"]> | null } | null>(null);
  const moved = useRef(false);
  const keyOf = (e: Press) => (e.target as Element).closest<HTMLElement>("[data-card-key]")?.dataset.cardKey ?? "";
  const asks = useMemo<Asks>(() => ({ ...noAsks, open: (key) => !moved.current && key === "service:svc_web" && say.current.step >= LIVE && say.current.onOpen() }), []);
  const put = () => {
    hand.current?.to?.drop();
    hand.current = null;
    setDragging("");
  };
  const hover = (key: string) => {
    if (key === hovered || hand.current?.to) return;
    setHovered(key);
    motion.current!.hover(key);
  };
  const touch = (e: Press) => e.pointerType === "touch";
  const dots = useCallback(() => {
    if (!motion.current) return;
    motion.current.field = field.current;
    motion.current.wake();
  }, []);
  const grew = useCallback((by: number) => motion.current?.grew(by), []);

  const asleep = scene.step >= LIVE;
  return (
    <div className="lc absolute inset-0 overflow-hidden" data-held={p.held || undefined}>
      <div ref={camera} className="lc-camera">
        <div ref={stage} className="lc-stage" style={{ width: FRAME.width, height: FRAME.height }} data-agents="" aria-hidden="true">
          <LucideProvider strokeWidth={1.5}>
            {/* The project's name and its bar over the canvas are the picture's. */}
            {[...(gone ? [{ id: gone.scene.id, on: gone.scene.step >= LIVE, run: gone.run, out: true }] : []), { id: p.id, on: asleep, run: p.run, out: false }].map((r) => (
              <div key={r.run} className={r.out ? "lc-out" : "lc-in"}>
                {[DEPLOY, LIVE].map((step) => <img key={step} src={p.picture(r.id, step)} alt="" draggable={false} className="lc-bar" data-on={r.on === (step === LIVE) || undefined} />)}
              </div>
            ))}
            <div className="pc bg-canvas" data-whole="" data-canvas="" data-drag={dragging ? (dragging === "ground" ? "pan" : "card") : undefined} style={{ inset: "auto", left: CANVAS.x, top: CANVAS.y, width: CANVAS.w, height: CANVAS.h, "--cover": "0px" } as CSSProperties}>
              <div
                className="pc-stage"
                data-hangs={scene.letting.length > 0 || undefined}
                ref={host}
                onPointerOver={(e) => !touch(e) && hover(keyOf(e))}
                onPointerLeave={() => hover("")}
                onPointerDown={(e) => {
                  moved.current = false;
                  if (e.button === 0) hand.current = { x: e.clientX, y: e.clientY, id: e.pointerId, key: keyOf(e), to: null };
                }}
                onPointerMove={(e) => {
                  const h = hand.current;
                  if (!h) return;
                  const dx = e.clientX - h.x, dy = e.clientY - h.y;
                  if (!h.to) {
                    if (Math.hypot(dx, dy) < (touch(e) ? 8 : 4)) return;
                    // Up or down, a finger scrolls the page.
                    if (touch(e) && Math.abs(dy) > Math.abs(dx)) return void (hand.current = null);
                    h.to = motion.current!.grab(h.key);
                    moved.current = true;
                    e.currentTarget.setPointerCapture(h.id);
                    setDragging(h.key || "ground");
                    setHovered(h.key);
                    motion.current!.hover(h.key);
                    [h.x, h.y] = [e.clientX, e.clientY];
                    p.onTouch();
                    return;
                  }
                  h.to.move(dx, dy);
                }}
                onPointerUp={() => {
                  if (hand.current?.to) p.onTouch();
                  put();
                }}
                onPointerCancel={put}
              >
                <div className="pc-inner">
                  <Ground stage={host} field={field} ready={dots} busy={scene.busy && scene.step === DEPLOY} reduce={false} />
                  {gone && <div key={gone.run} className="lc-out"><World scene={gone.scene} hovered="" asks={asks} run={{ current: null }} /></div>}
                  <div key={p.run} className="lc-in"><World scene={scene} hovered={dragging === "ground" ? "" : hovered} asks={asks} run={world} /></div>
                </div>
              </div>
              <footer>
                <FindButton tabIndex={-1} />
                <span className="pc-right" />
                <TidyButton tabIndex={-1} onClick={() => { motion.current!.tidy(); p.onTouch(); }} />
                <div className="pc-zoom"><FitButton tabIndex={-1} onClick={() => { motion.current!.back(); p.onTouch(); }} /></div>
              </footer>
            </div>
            <aside inert data-agents="" className="absolute overflow-hidden rounded-xl border border-line-2 bg-sheet shadow-sheet inset-shadow-highlight" style={{ top: 8, right: 8, width: FRAME.chat, height: 740, zIndex: 6 }}>
              <MarkStateProvider>
                {gone && <div key={gone.run} className="lc-out"><Talk scene={gone.scene} now={gone.now} grew={grew} /></div>}
                <div key={p.run} ref={talk} className="lc-in"><Talk scene={{ id: scene.id, story: scene.story, chat: scene.chat, typed: scene.typed }} now={now} grew={grew} /></div>
              </MarkStateProvider>
            </aside>
            <div ref={cursor} className="lc-cursor">
              <span key={`${of}-${scene.presses}`} className="lc-ring" data-on={scene.presses > 0 || undefined} />
              <MousePointer2 className="absolute -top-1 -left-1 size-6 fill-accent text-bg" />
            </div>
          </LucideProvider>
        </div>
      </div>
    </div>
  );
}
