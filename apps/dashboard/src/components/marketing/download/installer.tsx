import { HorizonMark, useReducedMotion } from "@roll/brand";
import { ArrowDownToLine, Minus, Square, X } from "lucide-react";
import { useEffect, useRef, useState, type CSSProperties, type PointerEvent } from "react";
import { BotAvatar } from "@/components/bots/bot-avatar";
import type { DesktopOs } from "@/lib/desktop-os";
import type { DesktopChip, DesktopDownload, LinuxKind } from "@/lib/desktop-release";
import { BOTS, type Bot } from "../bots";
import { InstallCommand } from "../install";
import { SystemMark } from "../system-marks";
import { CHIPS, commandOf, FOCUS, LINUXES, megabytes, SYSTEMS, wordsOf } from "./versions";
import "./installer.css";

const FOLDER: Record<DesktopOs, string> = { mac: "Applications", win: "This PC", linux: "Your computer" };
const DOTS = 23;
/** The dots a phone has no room for. */
const spare = (i: number) => i > 2 && i < DOTS - 3;
const FLY_MS = 900;
/** Who stands on the window's floor, and how far along the way (0 to 1). They hop as roll passes over them. */
const FLOOR: { bot: Bot; at: number }[] = [{ bot: BOTS.otto, at: 0.22 }, { bot: BOTS.clam, at: 0.5 }, { bot: BOTS.bit, at: 0.78 }];
/** How near the folder (0 to 1) the icon has to be let go to drop in. */
const CATCH = 0.62;
/** How long the bot stays up with what it caught. */
const CAUGHT_MS = 4200;

const faceOf = (bot: Bot) => ({ owner: "roll", handle: bot.seed, avatar: { kind: "generated", seed: bot.seed, color: bot.color } }) as const;

type Drag = { x: number; y: number; near: number };
const REST: Drag = { x: 0, y: 0, near: 0 };

/** What's picked, and how to pick something else. */
export type Pick = {
  os: DesktopOs;
  chip: DesktopChip;
  linux: LinuxKind;
  set: (next: Partial<{ os: DesktopOs; chip: DesktopChip; linux: LinuxKind }>) => void;
};

function Peeker({ bot, className }: { bot: Bot; className: string }) {
  return (
    <div aria-hidden className={`installer-peek absolute -z-10 ${className}`}>
      <BotAvatar {...faceOf(bot)} size={150} look className="size-24 sm:size-32 lg:size-40" />
    </div>
  );
}

/** One question with its answers side by side. */
function Choice<T extends string>({ label, value, options, onPick }: { label: string; value: T; options: { value: T; name: string; note?: string }[]; onPick: (value: T) => void }) {
  return (
    <div role="radiogroup" aria-label={label} className="flex max-w-full flex-wrap items-center justify-center gap-1">
      <span aria-hidden className="mr-2 text-[14px] text-subtle max-lg:hidden">{label}</span>
      {options.map((o) => {
        const on = o.value === value;
        return (
          <label key={o.value} className={`flex cursor-pointer items-baseline gap-1.5 rounded-lg px-3 py-2 text-[14px] whitespace-nowrap transition-colors duration-150 has-focus-visible:ring-2 has-focus-visible:ring-accent/70 ${on ? "bg-fg/12 font-medium text-fg" : "text-muted hover:bg-fg/[0.06] hover:text-fg"}`}>
            <input type="radio" name={label} value={o.value} checked={on} onChange={() => onPick(o.value)} className="sr-only" />
            {o.name}
            {o.note && <span className="text-[12px] font-normal text-subtle max-sm:hidden">{o.note}</span>}
          </label>
        );
      })}
    </div>
  );
}

/**
 * The installer window everyone knows, out to the screen's edges, except that somebody lives in the folder and on
 * its floor. Its bar picks the system and the version; dragging roll into the folder (or clicking it, or Enter)
 * downloads that one, and along the bottom is the same as a plain button, and how to install what comes.
 */
export function Installer({ version, downloads, file, pick }: { version: string; downloads: DesktopDownload[]; file: DesktopDownload; pick: Pick }) {
  const { os } = pick;
  const icon = useRef<HTMLButtonElement>(null);
  const folder = useRef<HTMLDivElement>(null);
  const from = useRef<{ px: number; py: number; moved: boolean } | null>(null);
  const flight = useRef<ReturnType<typeof setTimeout>>(undefined);
  const [at, setAt] = useState<Drag>(REST);
  const [held, setHeld] = useState(false);
  const [phase, setPhase] = useState<"ready" | "flying" | "in">("ready");
  const [touched, setTouched] = useState(false);
  const reduced = useReducedMotion();
  const command = commandOf(file);
  const linuxes = LINUXES.filter((l) => downloads.some((d) => d.linux === l.kind));

  const again = () => {
    clearTimeout(flight.current);
    setPhase("ready");
    setAt(REST);
  };
  // Another version picked puts roll back beside the folder.
  useEffect(() => {
    again();
    return () => clearTimeout(flight.current);
  }, [file.href]);

  /** How far the folder is from the icon's own place. */
  const way = () => {
    const a = icon.current?.parentElement?.getBoundingClientRect();
    const b = folder.current?.getBoundingClientRect();
    return a && b ? { x: b.left + b.width / 2 - a.left - a.width / 2, y: b.top + b.height / 2 - a.top - a.height / 2 } : { x: 0, y: 0 };
  };
  const drop = () => {
    setTouched(true);
    setPhase("flying");
    setAt({ ...way(), near: 1 });
    flight.current = setTimeout(() => {
      setPhase("in");
      // GitHub answers with an attachment, so the page stays.
      window.location.assign(file.href);
      flight.current = setTimeout(again, CAUGHT_MS);
    }, reduced ? 0 : FLY_MS);
  };
  const down = (e: PointerEvent<HTMLButtonElement>) => {
    if (phase !== "ready" || e.button !== 0) return;
    from.current = { px: e.clientX, py: e.clientY, moved: false };
    e.currentTarget.setPointerCapture(e.pointerId);
    setHeld(true);
    setTouched(true);
  };
  const move = (e: PointerEvent) => {
    const f = from.current;
    if (!f) return;
    const [x, y] = [e.clientX - f.px, e.clientY - f.py];
    if (Math.hypot(x, y) > 5) f.moved = true;
    const to = way();
    setAt({ x, y, near: Math.min(1, Math.max(0, 1 - Math.hypot(to.x - x, to.y - y) / (Math.hypot(to.x, to.y) || 1))) });
  };
  const up = (e: PointerEvent) => {
    const f = from.current;
    from.current = null;
    setHeld(false);
    if (!f) return;
    if (e.type !== "pointercancel" && (!f.moved || at.near > CATCH)) drop();
    else setAt(REST);
  };

  const open = phase === "ready" ? at.near : phase === "flying" ? 1 : 0;
  return (
    <div className="relative isolate mt-20 w-full sm:mt-28 lg:mt-34">
      <Peeker bot={BOTS.zed} className="-top-14 left-[12%] sm:-top-[4.9rem] lg:-top-[6.1rem]" />
      <Peeker bot={BOTS.rex} className="-top-14 right-[14%] sm:-top-[5.6rem] lg:-top-28" />
      <div className="overflow-hidden rounded-2xl border border-line-2 bg-panel shadow-[0_40px_120px_-40px_rgb(0_0_0/0.35)] dark:shadow-[0_40px_120px_-30px_rgb(0_0_0/0.8)]">
        <div aria-hidden className={`flex h-11 items-center px-4 text-[13px] text-muted ${os === "mac" ? "" : "flex-row-reverse"}`}>
          {os === "mac" ? (
            <span className="flex gap-2">{["#ff5f57", "#febc2e", "#28c840"].map((c) => <span key={c} className="size-3 rounded-full" style={{ background: c }} />)}</span>
          ) : (
            <span className="flex items-center gap-4 text-subtle"><Minus className="size-3.5" /><Square className="size-3" /><X className="size-3.5" /></span>
          )}
          <span className={os === "mac" ? "flex-1 pr-[3.25rem] text-center" : "flex-1 text-left"}>roll {version}</span>
        </div>
        <div className="flex flex-wrap items-center justify-center gap-x-8 gap-y-1 border-y border-line px-3 py-2.5 md:justify-between lg:px-5">
          <div role="group" aria-label="Your system" className="flex gap-1">
            {SYSTEMS.map((s) => (
              <button key={s.os} type="button" aria-pressed={s.os === os} onClick={() => pick.set({ os: s.os })} className={`flex items-center gap-2 rounded-lg px-3 py-2 text-[14px] transition-colors duration-150 ${FOCUS} ${s.os === os ? "bg-fg/12 font-medium text-fg" : "text-muted hover:bg-fg/[0.06] hover:text-fg"}`}>
                <SystemMark os={s.os} className="size-4" />
                {s.name}
              </button>
            ))}
          </div>
          <div className="flex flex-wrap items-center justify-center gap-x-8 gap-y-1">
            {os === "linux" && linuxes.length > 1 && (
              <Choice label="Your Linux" value={file.linux ?? "any"} options={linuxes.map((l) => ({ value: l.kind, name: l.name }))} onPick={(linux) => pick.set({ linux })} />
            )}
            <Choice label={os === "mac" ? "Your Mac" : "Its processor"} value={file.chip} options={CHIPS[os].map((c) => ({ value: c.chip, name: c.name, note: os === "linux" ? undefined : c.note }))} onPick={(chip) => pick.set({ chip })} />
          </div>
        </div>
        <div className="installer-floor relative flex items-center justify-between gap-2 overflow-hidden px-6 py-12 sm:px-16 sm:py-16 lg:px-[7%] lg:py-20">
          <div className="flex w-28 flex-col items-center gap-3 sm:w-36 lg:w-52">
            <div className="relative z-20 size-24 sm:size-32 lg:size-44">
              <span aria-hidden className="absolute inset-0 rounded-[28%] border border-dashed border-line-2" />
              <button
                ref={icon}
                type="button"
                aria-label={`Download roll for ${wordsOf(file)}`}
                onPointerDown={down}
                onPointerMove={move}
                onPointerUp={up}
                onPointerCancel={up}
                onKeyDown={(e) => {
                  if ((e.key !== "Enter" && e.key !== " ") || e.repeat || phase !== "ready") return;
                  e.preventDefault();
                  drop();
                }}
                data-hint={(!touched && !reduced) || undefined}
                className={`installer-icon absolute inset-0 grid touch-none place-items-center rounded-[28%] border border-white/15 bg-[#111] text-white shadow-[inset_0_1px_0_rgb(255_255_255/0.14),0_18px_40px_-14px_rgb(0_0_0/0.6)] ${held ? "cursor-grabbing" : "cursor-grab"} ${FOCUS}`}
                style={{
                  translate: `${at.x}px ${at.y}px`,
                  scale: phase === "in" ? "0" : phase === "flying" ? "0.45" : held ? "1.06" : "1",
                  rotate: held ? `${Math.max(-9, Math.min(9, at.x / 40))}deg` : "0deg",
                  opacity: phase === "in" ? 0 : 1,
                  transition: reduced ? "none" : held ? "scale 150ms ease-out" : `translate ${FLY_MS}ms var(--ease-out-soft), scale ${FLY_MS}ms var(--ease-out-soft), rotate 300ms ease-out, opacity 120ms`,
                }}
              >
                <span className="pointer-events-none scale-[0.62] sm:scale-75 lg:scale-100"><HorizonMark size={92} interactive={false} label="" /></span>
              </button>
            </div>
            <span className="text-[14px] font-medium lg:text-[16px]">roll</span>
          </div>

          {/* Level with the icon's middle, over its name. */}
          <div aria-hidden className="mb-8 flex flex-1 items-center justify-between px-2 sm:px-8">
            {Array.from({ length: DOTS }, (_, i) => (
              <span key={i} className={`size-1 rounded-full transition-colors duration-150 sm:size-1.5 ${phase !== "ready" || at.near > (i + 0.5) / DOTS ? "bg-accent" : "bg-fg/25"} ${spare(i) ? "max-lg:hidden" : ""}`} />
            ))}
          </div>
          <div aria-hidden className="pointer-events-none absolute inset-x-[22%] bottom-0 max-lg:hidden">
            {FLOOR.map(({ bot, at: place }) => (
              <div
                key={bot.seed}
                className="installer-fan absolute -bottom-9 -ml-16"
                data-hop={phase === "flying" || (held && Math.abs(at.near - place) < 0.11) || undefined}
                style={{ left: `${place * 100}%`, "--wait": phase === "flying" ? `${place * FLY_MS * 0.45}ms` : "0ms" } as CSSProperties}
              >
                <BotAvatar {...faceOf(bot)} size={128} look={phase !== "in"} state={phase === "in" ? "done" : undefined} className="size-32" />
              </div>
            ))}
          </div>

          <div className="flex w-28 flex-col items-center gap-3 sm:w-36 lg:w-52">
            <div ref={folder} aria-hidden className="relative z-10 size-24 sm:size-32 lg:size-44">
              <svg viewBox="0 0 128 128" className="absolute inset-0 size-full overflow-visible">
                <path d="M8 34a10 10 0 0 1 10-10h26c4 0 6 2 8 5l3 5h55a10 10 0 0 1 10 10v56a10 10 0 0 1-10 10H18a10 10 0 0 1-10-10Z" fill="color-mix(in oklab, var(--accent) 48%, var(--panel))" />
              </svg>
              <div className="absolute inset-x-0 top-[-46%] h-[116%] overflow-hidden">
                <div className="installer-catcher absolute inset-x-[17%] top-full" style={{ "--up": `${phase === "in" ? -128 : -46 - open * 100}%` } as CSSProperties}>
                  <BotAvatar {...faceOf(BOTS.juno)} size={140} look={phase !== "in"} state={phase === "in" ? "done" : undefined} className="aspect-square w-full" />
                </div>
              </div>
              <svg viewBox="0 0 128 128" className="absolute inset-0 size-full overflow-visible">
                <path
                  d="M8 54a8 8 0 0 1 8-8h96a8 8 0 0 1 8 8v46a10 10 0 0 1-10 10H18a10 10 0 0 1-10-10Z"
                  fill="color-mix(in oklab, var(--accent) 72%, var(--panel))"
                  className="origin-[50%_86%] transition-transform duration-300 ease-out motion-reduce:transition-none"
                  style={{ transform: `scaleY(${1 - open * 0.3}) skewX(${open * -9}deg)` }}
                />
              </svg>
            </div>
            <span className={`rounded-md px-2 text-[14px] font-medium lg:text-[16px] whitespace-nowrap transition-colors duration-150 ${open > CATCH ? "bg-accent text-white" : ""}`}>{FOLDER[os]}</span>
          </div>
        </div>
        <div className="grid items-center gap-x-10 gap-y-6 border-t border-line p-5 lg:grid-cols-[minmax(0,1fr)_auto] lg:px-7 lg:py-6">
          <div key={`${os}-${file.linux}`} className="rise max-w-[40rem] text-[14px] leading-relaxed text-muted max-lg:order-2 max-lg:mx-auto max-lg:text-center">
            <p aria-live="polite" className="font-medium text-fg">{phase === "in" ? "Got it. Look in your downloads." : held && open > CATCH ? "Let go." : "Drag the icon into the folder, or click it."}</p>
            {os === "mac" && <p>Not sure which Mac you have? Open the Apple menu, then About This Mac. If it says Chip, take Apple silicon. If it says Processor, take Intel.</p>}
            {os === "win" && <p>The installer is signed. If Windows still asks about it, choose More info, then Run anyway.</p>}
            {command && (
              <>
                <p>{file.linux === "any" ? "When it’s downloaded, let it run and open it:" : "When it’s downloaded, install it:"}</p>
                <InstallCommand command={command} className="mt-3" />
              </>
            )}
          </div>
          <div className="flex flex-wrap items-center justify-center gap-x-6 gap-y-3 max-lg:flex-col-reverse">
            <p className="text-center font-mono text-[12px] wrap-anywhere text-subtle lg:text-right">{file.name}<br />{megabytes(file.size)}</p>
            <a href={file.href} className={`flex h-12 items-center gap-2.5 rounded-lg bg-fg px-6 text-[16px] font-medium tracking-[-0.01em] whitespace-nowrap text-bg transition-colors duration-150 hover:bg-fg/85 ${FOCUS} ring-offset-2 ring-offset-bg`}>
              <ArrowDownToLine className="size-4" strokeWidth={1.5} />
              Download for {wordsOf(file)}
            </a>
          </div>
        </div>
      </div>
    </div>
  );
}
