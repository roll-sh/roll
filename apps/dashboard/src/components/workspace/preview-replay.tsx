import { useReducedMotion } from "@roll/brand";
import { ArrowLeftRight, Check, CircleAlert, Link2, MessageSquarePlus, MousePointer2, Navigation, Pause, Play, StepForward, TriangleAlert } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { copyPlain } from "@/lib/clipboard";
import { failedStep, fontsNotShown, type NoteRecording, type Phase, PHASE_NAMES, phaseBars, type Pictures, type ReplayData, Stage, isShell, shell, timeline, type TimelineEntry } from "@/lib/preview-recording";
import { flowRecording, noteFont, notePicture, noteRecording, sessionFont, sessionLink, sessionPicture, sessionRecording } from "@/lib/previews-api";
import { MakeFlow } from "./preview-flows";
import { errorText } from "./previews-common";
import { HoverCard } from "../hover";
import { Connecting } from "../loading";

/** The scrubber's own scale: its end is the note's moment exactly, however long the replay. */
const SCRUB = 1000;

/** `0:07`. */
function clock(ms: number): string {
  const s = Math.max(0, Math.round(ms / 1000));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
}

/** What the player shows at one moment: how far in, the viewport, the pointer and a click just made. */
interface View {
  time: number;
  width: number;
  height: number;
  pointer: { x: number; y: number } | null;
  click: { x: number; y: number; t: number } | null;
}

/**
 * A note's session replay (Jam's and Marker.io's recordings): the page as its reviewer had it in
 * about the minute before the note, read only when it's opened. It opens on the note's moment;
 * Play runs it from the start, and the scrubber goes anywhere in it. With reduced motion there's
 * no Play: the note's moment, and the scrubber to step through.
 */
export function NoteReplay({ previewId, note, projectId }: { previewId: string; note: string; projectId?: string }) {
  const [open, setOpen] = useState(false);
  return (
    <details className="mt-1.5" onToggle={(e) => setOpen(e.currentTarget.open)}>
      <summary className="cursor-pointer text-subtle hover:text-soft">What they did on the page before it</summary>
      {open && <Replay previewId={previewId} note={note} />}
      {open && projectId && <MakeFlow projectId={projectId} from={{ preview: previewId, note }} />}
    </details>
  );
}

function Replay({ previewId, note }: { previewId: string; note: string }) {
  const [data, setData] = useState<NoteRecording | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    noteRecording(previewId, note).then(
      (r) => live && (r ? setData(r) : setError("Its replay is gone: a resolved note keeps none.")),
      (e: unknown) => live && setError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [previewId, note]);
  const picture = useCallback((n: number) => notePicture(previewId, note, n), [previewId, note]);
  const font = useCallback((n: number) => noteFont(previewId, note, n), [previewId, note]);
  if (error) return <p className="mt-1 text-subtle">{error}</p>;
  if (!data) return <div className="mt-1 text-muted"><Connecting shape="lines" rows={2} label="Reading the replay…" /></div>;
  return <Player data={data} picture={picture} font={font} ends="Ends at the note." />;
}

/**
 * A team member's session kept without a note (LogRocket's and PostHog's session replay): the
 * page in about the minute before something went wrong on it, and a few seconds after. It opens
 * on that moment, or on `at` (a link's moment, on the recording's clock); "Note this moment"
 * hands the moment shown to the note's form (`onNote`, on the recording's clock), and "Copy link"
 * copies the session's `link` at the moment shown.
 */
export function SessionReplay({ previewId, session, onNote, at, link }: { previewId: string; session: string; onNote?: (at: number) => void; at?: number; link?: string }) {
  const [data, setData] = useState<ReplayData | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    sessionRecording(previewId, session).then(
      (r) => live && (r ? setData(r) : setError("This session is gone, or isn't yours to watch: sessions go after the project's days, and only those who read the preview's notes watch them.")),
      (e: unknown) => live && setError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [previewId, session]);
  const picture = useCallback((n: number) => sessionPicture(previewId, session, n), [previewId, session]);
  const font = useCallback((n: number) => sessionFont(previewId, session, n), [previewId, session]);
  if (error) return <p className="mt-1 text-[11.5px] text-subtle">{error}</p>;
  if (!data) return <div className="mt-1 text-muted"><Connecting shape="lines" rows={2} label="Reading the session…" /></div>;
  return <Player data={data} picture={picture} font={font} ends="Ends a few seconds after what went wrong." onNote={onNote} at={at} link={link} />;
}

/** A flow's run's recording lists no pictures or fonts for roll to serve (its page was served
 * inside the run's container): nothing to ask for. */
const NONE = () => Promise.resolve(null);

/**
 * A failed flow's last run (Playwright's trace viewer, Meticulous's replays): its page from its
 * load to where it stopped, each step's start in the timeline with why it failed on the step it
 * failed at, and its console and network. It opens on that step, marked on the scrubber.
 */
export function FlowReplay({ projectId, flow }: { projectId: string; flow: string }) {
  const [data, setData] = useState<ReplayData | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    flowRecording(projectId, flow).then(
      (r) => live && (r ? setData(r) : setError("Its run's recording is gone: its next run replaced it, or the project's replays needed the room.")),
      (e: unknown) => live && setError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [projectId, flow]);
  const stop = useMemo(() => (data ? failedStep(data.recording) : null), [data]);
  if (error) return <p className="mt-1 text-[11.5px] text-subtle">{error}</p>;
  if (!data) return <div className="mt-1 text-muted"><Connecting shape="lines" rows={2} label="Reading the run…" /></div>;
  return <Player data={data} picture={NONE} font={NONE} ends={stop ? `Ends where the flow stopped, at step ${stop.n}.` : "Ends where the flow stopped."} at={stop?.t} mark={stop ? { t: stop.t, label: `Step ${stop.n}, where it failed` } : undefined} />;
}

/** The fonts and pictures roll serves a replay (`fonts`, `pictures`), as `data:` URLs by their URL
 * in the recording, fonts first, four asked at a time; one roll serves none of is left out. */
async function readPictures(lists: [(n: number) => Promise<string | null>, string[]][], live: () => boolean): Promise<Map<string, string>> {
  const got = new Map<string, string>();
  const asks = lists.flatMap(([read, urls]) => urls.map((url, n) => [read, url, n] as const));
  let next = 0;
  const worker = async () => {
    while (live() && next < asks.length) {
      const [read, url, n] = asks[next++];
      const served = await read(n).catch(() => null);
      if (served) got.set(url, served);
    }
  };
  await Promise.all([worker(), worker(), worker(), worker()]);
  return got;
}

/**
 * The page rebuilt in a frame where nothing runs (`sandbox` without `allow-scripts`, under a
 * policy that allows no script and no host but the preview's own; `lib/preview-recording.ts`
 * makes every node), with the pointer and clicks drawn over it. The frame takes no pointer and
 * no focus: it's a picture of the page, not the page.
 */
function Player({ data, picture, font, ends, onNote, at: opening, link, mark }: { data: ReplayData; picture: (n: number) => Promise<string | null>; font: (n: number) => Promise<string | null>; ends: string; onNote?: (at: number) => void; at?: number; link?: string; mark?: { t: number; label: string } }) {
  const reduced = useReducedMotion();
  const frame = useRef<HTMLIFrameElement>(null);
  const wrap = useRef<HTMLDivElement>(null);
  const stage = useRef<Stage | null>(null);
  const pictures = useRef<Pictures | undefined>(undefined);
  const at = useRef(0);
  const seen = useRef(true);
  const [view, setView] = useState<View | null>(null);
  const [playing, setPlaying] = useState(false);
  const [fit, setFit] = useState(0);
  // How long the replay is (ms), and whether it holds anything to show.
  const [length, setLength] = useState(0);
  const [empty, setEmpty] = useState(false);
  // Where the player starts on the recording's clock: the timeline's lines are from there on.
  const [start, setStart] = useState<number | null>(null);
  const lines = useMemo(() => (start === null ? [] : timeline(data.recording, start)), [data, start]);

  const go = useCallback((time: number) => {
    const s = stage.current;
    if (!s) return;
    s.seek(s.start + time);
    at.current = time;
    setView({ time, width: s.width, height: s.height, pointer: s.pointer, click: s.click });
  }, []);

  // The frame's own document, once it's the player's (its policy in place): never any other.
  const build = useCallback(() => {
    const doc = frame.current?.contentDocument;
    if (!doc || !isShell(doc, data.origin)) return;
    const s = new Stage(doc, data.recording, data.origin, pictures.current);
    stage.current = s;
    setLength(s.end - s.start);
    setStart(s.start);
    setEmpty(s.empty);
    setPlaying(false);
    go(opening === undefined ? s.end - s.start : Math.min(Math.max(0, opening - s.start), s.end - s.start));
  }, [data, go, opening]);
  useEffect(() => {
    if (frame.current?.contentDocument?.readyState === "complete") build();
  }, [build]);

  // The page's own pictures and fonts, from roll (a private preview's host answers the frame
  // nothing): once they're here, the moment shown is made again with them. Then how many of its
  // fonts it can't show.
  const [fallbacks, setFallbacks] = useState(0);
  useEffect(() => {
    const list = (v: unknown) => (Array.isArray(v) ? v.filter((u): u is string => typeof u === "string") : []);
    const urls = list(data.recording.pictures);
    const fonts = list(data.recording.fonts);
    let live = true;
    void readPictures(
      [
        [font, fonts],
        [picture, urls],
      ],
      () => live,
    ).then((got) => {
      if (!live) return;
      setFallbacks(fontsNotShown(data.recording, got));
      if (!got.size) return;
      pictures.current = got;
      if (stage.current) {
        stage.current.show(got);
        go(at.current);
      }
    });
    return () => {
      live = false;
    };
  }, [data, picture, font, go]);

  // The player's width, to fit the recorded viewport in.
  useEffect(() => {
    const el = wrap.current;
    if (!el) return;
    setFit(el.clientWidth);
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => setFit(el.clientWidth));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  // Offscreen, it waits.
  useEffect(() => {
    const el = wrap.current;
    if (!el || typeof IntersectionObserver === "undefined") return;
    const io = new IntersectionObserver(([e]) => (seen.current = e.isIntersecting));
    io.observe(el);
    return () => io.disconnect();
  }, []);

  useEffect(() => {
    if (!playing || reduced) return;
    let raf = 0;
    let last = performance.now();
    let at = view?.time ?? 0;
    const tick = (now: number) => {
      const passed = Math.min(now - last, 100);
      last = now;
      if (seen.current) {
        at = Math.min(length, at + passed);
        go(at);
        if (at >= length) return setPlaying(false);
      }
      raf = requestAnimationFrame(tick);
    };
    raf = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(raf);
    // Where it starts from is read once, when Play is pressed.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [playing, reduced, length, go]);

  const width = view?.width ?? 1280;
  const height = view?.height ?? 800;
  const scale = fit > 0 ? Math.min(1, fit / width) : 1;
  const time = view?.time ?? 0;
  return (
    <div className="mt-1 @container">
      <div className="flex flex-col gap-2 @3xl:flex-row">
        <div className="min-w-0 flex-1">
          <div ref={wrap} className="relative overflow-hidden rounded-md border border-line-2 bg-canvas" style={{ height: Math.round(height * scale) }}>
            <iframe
              ref={frame}
              title="The page as its reviewer had it"
              sandbox="allow-same-origin"
              srcDoc={shell(data.origin)}
              referrerPolicy="no-referrer"
              tabIndex={-1}
              aria-hidden="true"
              inert
              onLoad={build}
              className="pointer-events-none absolute top-0 left-0 origin-top-left border-0 bg-white"
              style={{ width, height, transform: `scale(${scale})`, colorScheme: "light" }}
            />
            {/* Over the frame: the pointer never reaches the page's own links. */}
            <div className="absolute inset-0" aria-hidden="true">
              {view?.click && (
                <span
                  key={view.click.t}
                  className={`absolute -mt-3 -ml-3 size-6 rounded-full border border-accent ${playing ? "replay-click" : "opacity-70"}`}
                  style={{ left: view.click.x * scale, top: view.click.y * scale }}
                />
              )}
              {view?.pointer && (
                <MousePointer2
                  className={`absolute top-0 left-0 size-3.5 fill-canvas text-fg ${playing ? "transition-transform duration-100 ease-linear" : ""}`}
                  strokeWidth={1.5}
                  style={{ transform: `translate(${view.pointer.x * scale}px, ${view.pointer.y * scale}px)` }}
                />
              )}
            </div>
          </div>
          <div className="mt-1.5 flex items-center gap-2">
            {!reduced && (
              <button
                type="button"
                aria-label={playing ? "Pause the replay" : "Play the replay"}
                disabled={!view || empty || length === 0}
                onClick={() => {
                  // From the start again, once it's at the note.
                  if (!playing && time >= length) go(0);
                  setPlaying(!playing);
                }}
                className="grid size-6 shrink-0 place-items-center rounded-md border border-line-2 text-fg transition-colors hover:bg-fg/[0.05] disabled:opacity-40"
              >
                {playing ? <Pause className="size-3.5" strokeWidth={1.5} /> : <Play className="size-3.5" strokeWidth={1.5} />}
              </button>
            )}
            <span className="relative flex min-w-0 flex-1 items-center">
            <input
              type="range"
              aria-label="Where in the replay"
              aria-valuetext={`${clock(time)} of ${clock(length)}`}
              min={0}
              max={SCRUB}
              step={5}
              value={length > 0 ? Math.round((time / length) * SCRUB) : SCRUB}
              disabled={!view || empty || length === 0}
              onChange={(e) => {
                setPlaying(false);
                go((Number(e.target.value) / SCRUB) * length);
              }}
              className="h-1 min-w-0 flex-1 accent-accent"
            />
            {/* Where a flow's run failed: a tick on the scrubber that goes there. */}
            {mark && start !== null && length > 0 && mark.t >= start && (
              <button
                type="button"
                title={mark.label}
                aria-label={`Go to ${mark.label.charAt(0).toLowerCase()}${mark.label.slice(1)}`}
                onClick={() => {
                  setPlaying(false);
                  go(Math.min(mark.t - start, length));
                }}
                className="absolute -top-1.5 h-4 w-2 -translate-x-1/2 rounded-sm"
                style={{ left: `${Math.min(100, ((mark.t - start) / length) * 100)}%` }}
              >
                <span className="mx-auto block h-full w-0.5 rounded-full bg-danger" aria-hidden="true" />
              </button>
            )}
            </span>
            <span className="shrink-0 font-mono text-[10.5px] text-subtle tabular-nums">
              {clock(time)} / {clock(length)}
            </span>
            {onNote && (
              <button
                type="button"
                disabled={!view || empty}
                onClick={() => stage.current && onNote(stage.current.start + at.current)}
                className="flex h-6 shrink-0 items-center gap-1 rounded-md border border-line-2 px-2 text-[11px] text-soft transition-colors hover:bg-fg/[0.05] hover:text-fg disabled:opacity-40"
              >
                <MessageSquarePlus className="size-3.5" strokeWidth={1.5} />
                Note this moment
              </button>
            )}
            {link && <CopyLink disabled={!view || empty} make={() => (stage.current ? sessionLink(link, stage.current.start + at.current, window.location.origin) : null)} />}
          </div>
          <p className="mt-1 text-[10.5px] text-subtle">
            {empty ? "This replay holds nothing to show." : `${ends} Nothing they typed is in it, and nothing in it runs or loads from anywhere but the preview.`}
            {data.outside && " Its page's words are from outside the team."}
            {!empty && fallbacks > 0 && ` ${fallbacks === 1 ? "One of its fonts wasn't" : `${fallbacks} of its fonts weren't`} kept (another site's that didn't let the page read it, or past the replay's budget): that text shows in a fallback font.`}
          </p>
        </div>
        {lines.length > 0 && start !== null && (
          <Timeline
            lines={lines}
            at={start + time}
            onSeek={(t) => {
              setPlaying(false);
              go(Math.min(Math.max(0, t - start), length));
            }}
            from={start}
            to={start + length}
          />
        )}
      </div>
    </div>
  );
}

/** "Copy link": the session's link at the moment shown, for anyone who reads the preview's notes
 * (nobody else can open it). Says so for a moment once it's copied. */
function CopyLink({ make, disabled }: { make: () => string | null; disabled: boolean }) {
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const t = setTimeout(() => setCopied(false), 1500);
    return () => clearTimeout(t);
  }, [copied]);
  return (
    <button
      type="button"
      disabled={disabled}
      title="A link to this moment of the session, for whoever reads this preview's notes"
      onClick={() => {
        const url = make();
        if (url) void copyPlain(url).then(() => setCopied(true), () => {});
      }}
      className="flex h-6 shrink-0 items-center gap-1 rounded-md border border-line-2 px-2 text-[11px] text-soft transition-colors hover:bg-fg/[0.05] hover:text-fg disabled:opacity-40"
    >
      {copied ? <Check className="size-3.5" strokeWidth={1.5} /> : <Link2 className="size-3.5" strokeWidth={1.5} />}
      {copied ? "Copied" : "Copy link"}
    </button>
  );
}

/** `1.2 s`, `15 ms`. */
function took(ms: number): string {
  return ms >= 1000 ? `${(ms / 1000).toFixed(1)} s` : `${ms} ms`;
}

type RequestLine = Extract<TimelineEntry, { kind: "request" }>;

/**
 * A replay's timeline beside it (LogRocket's console and network tabs, PostHog's timeline): its
 * console (the page's errors, its console's errors and warnings, and where it went) and its
 * network (every request of the visitor's through roll and every one its browser timed, other
 * hosts' with their host, as a waterfall from the first of them to the replay's end, each bar
 * split into its phases where the browser gave them; a row's hover lists them in ms),
 * each line at its moment, the ones the replay has passed brighter. Pressing one shows the page at
 * that moment. The page's words are text and nothing else.
 */
function Timeline({ lines, at, from, to, onSeek }: { lines: TimelineEntry[]; at: number; from: number; to: number; onSeek: (t: number) => void }) {
  const requests = lines.filter((l): l is RequestLine => l.kind === "request");
  const said = lines.filter((l) => l.kind !== "request");
  const errors = lines.filter((l) => l.kind === "error" || (l.kind === "console" && l.level === "error") || (l.kind === "step" && l.why)).length;
  const failed = requests.filter((r) => r.status >= 400).length;
  const [tab, setTab] = useState<"console" | "network">(said.some((l) => l.kind !== "page") || !requests.length ? "console" : "network");
  const shown = tab === "console" ? said : requests;
  const current = shown.reduce((c, l, i) => (l.t <= at ? i : c), -1);
  // The waterfall starts at the first request (the page's load may be before the replay).
  const lo = requests.reduce((m, r) => Math.min(m, r.t), from);
  const span = Math.max(1, to - lo);
  const tabs: { key: "console" | "network"; label: string; count: string }[] = [
    { key: "console", label: "Console", count: errors ? `${errors} ${errors === 1 ? "error" : "errors"}` : String(said.length) },
    { key: "network", label: "Network", count: failed ? `${requests.length}, ${failed} failed` : String(requests.length) },
  ];
  return (
    <section aria-label="Console and network" className="min-w-0 @3xl:w-80 @3xl:shrink-0">
      <div role="tablist" aria-label="What the session's page said and asked" className="mb-1 flex gap-1">
        {tabs.map((t) => (
          <button
            key={t.key}
            type="button"
            role="tab"
            aria-selected={tab === t.key}
            onClick={() => setTab(t.key)}
            className={`flex h-6 items-center gap-1.5 rounded-md px-2 text-[11px] transition-colors ${tab === t.key ? "bg-fg/[0.07] text-fg" : "text-subtle hover:text-soft"}`}
          >
            {t.label}
            <span className="font-mono text-[10.5px] tabular-nums text-subtle">{t.count}</span>
          </button>
        ))}
      </div>
      <ol role="tabpanel" aria-label={tab === "console" ? "Console" : "Network"} className="max-h-72 space-y-px overflow-y-auto rounded-md border border-line-2 p-1">
        {shown.length === 0 && <li className="px-1.5 py-1 text-[11.5px] text-subtle">{tab === "console" ? "Nothing said." : "No requests in it."}</li>}
        {shown.map((l, i) => {
          const words = l.kind === "error" || l.kind === "console" ? l.text : l.kind === "page" ? l.path : l.kind === "step" ? `Step ${l.n}${l.why ? `: ${l.why}` : ""}` : requestWords(l);
          const what = l.kind === "error" ? "Error" : l.kind === "console" ? (l.level === "error" ? "Console error" : "Console warning") : l.kind === "page" ? "Page" : l.kind === "step" ? "Step" : "Request";
          const row = (
            <button
              type="button"
              onClick={() => onSeek(l.t)}
              aria-current={i === current || undefined}
              aria-label={`${clock(l.t - from)} ${what}: ${words}`}
              title={l.kind === "request" ? undefined : words}
              className={`flex w-full items-start gap-1.5 rounded px-1.5 py-1 text-left text-[11.5px] transition-colors hover:bg-fg/[0.05] ${i === current ? "bg-fg/[0.06]" : ""} ${l.t <= at ? "text-soft" : "text-subtle"}`}
            >
              <span className="w-8 shrink-0 font-mono text-[10.5px] text-subtle tabular-nums">{clock(l.t - from)}</span>
              <LineIcon line={l} />
              {l.kind === "request" ? (
                <span className="min-w-0 flex-1">
                  <span className="block break-words font-mono text-[11px]">
                    {l.method && `${l.method} `}
                    {(l.service || l.host) && <span className="text-subtle">{l.service ? `${l.service} ` : l.host}</span>}
                    {requestRest(l)}
                  </span>
                  {/* Its place in the waterfall: when it started, for how long, in its phases. */}
                  <span className="relative mt-0.5 block h-1 rounded-full bg-fg/[0.06]" aria-hidden="true">
                    {phaseBars(l, lo, span).map((b, n) => (
                      <span
                        key={n}
                        className={`absolute top-0 h-1 ${b.phase ? "" : `rounded-full ${l.status >= 400 ? "bg-danger" : "bg-fg/35"}`}`}
                        style={{ left: `${b.left}%`, width: `max(${b.phase ? 1 : 2}px, ${b.width}%)`, ...(b.phase ? { background: PHASE_COLORS[b.phase] } : {}) }}
                      />
                    ))}
                  </span>
                </span>
              ) : (
                <span className={`min-w-0 flex-1 break-words ${l.kind === "page" ? "font-mono text-[11px]" : ""} ${l.kind === "step" && l.why ? "text-danger" : ""}`}>{words}</span>
              )}
            </button>
          );
          return (
            <li key={`${l.t}:${i}`}>
              {l.kind === "request" ? (
                <HoverCard width={260} className="block" card={() => <RequestCard r={l} />}>
                  {row}
                </HoverCard>
              ) : (
                row
              )}
            </li>
          );
        })}
      </ol>
    </section>
  );
}

function LineIcon({ line: l }: { line: TimelineEntry }) {
  const cls = "mt-px size-3.5 shrink-0";
  if (l.kind === "error" || (l.kind === "console" && l.level === "error")) return <CircleAlert className={`${cls} text-danger`} strokeWidth={1.5} aria-hidden="true" />;
  if (l.kind === "console") return <TriangleAlert className={`${cls} text-muted`} strokeWidth={1.5} aria-hidden="true" />;
  if (l.kind === "page") return <Navigation className={`${cls} text-muted`} strokeWidth={1.5} aria-hidden="true" />;
  if (l.kind === "step") return <StepForward className={`${cls} ${l.why ? "text-danger" : "text-muted"}`} strokeWidth={1.5} aria-hidden="true" />;
  return <ArrowLeftRight className={`${cls} ${l.status >= 400 ? "text-danger" : "text-muted"}`} strokeWidth={1.5} aria-hidden="true" />;
}

/** `POST /api/pay 502 · 1.2 s`; another host's `https://cdn.example.com/app.js 200 · 80 ms` (the
 * browser doesn't say a method); the preview's other service's `GET api /v1/me 200 · 40 ms`. */
function requestWords(l: RequestLine): string {
  return `${l.method ? `${l.method} ` : ""}${l.service ? `${l.service} ` : (l.host ?? "")}${requestRest(l)}`;
}

/** A request's path, status and time: what follows its method and where it went. */
function requestRest(l: RequestLine): string {
  return `${l.path}${l.status ? ` ${l.status}` : ""} · ${took(l.ms)}`;
}

/** Each phase's colour: the chart tokens, waiting for the first byte the strongest. */
const PHASE_COLORS: Record<Phase, string> = {
  redirect: "var(--viz-other)",
  dns: "var(--viz-3)",
  connect: "var(--viz-2)",
  tls: "var(--viz-4)",
  wait: "var(--viz-1)",
  download: "color-mix(in oklab, var(--viz-1) 45%, transparent)",
};

/** A request's hover: what it was, then each phase that took any time in ms, or why it has none. */
function RequestCard({ r }: { r: RequestLine }) {
  const phases = r.phases?.filter((p) => p.ms > 0) ?? null;
  return (
    <div className="space-y-2 text-[12px]">
      <p className="break-all font-mono text-[11.5px] text-fg">{requestWords(r)}</p>
      {phases && phases.length > 0 ? (
        <dl className="grid grid-cols-[auto_1fr_auto] items-center gap-x-2 gap-y-1">
          {phases.map((p) => (
            <div key={p.phase} className="contents">
              <span className="size-2 rounded-sm" style={{ background: PHASE_COLORS[p.phase] }} aria-hidden="true" />
              <dt className="text-muted">{PHASE_NAMES[p.phase]}</dt>
              <dd className="text-right font-mono text-fg tabular-nums">{p.ms} ms</dd>
            </div>
          ))}
        </dl>
      ) : (
        <p className="text-muted">
          {r.phases ? "Every phase took under a millisecond." : r.host ? "No phases: its host doesn't let pages read its timing (Timing-Allow-Origin)." : r.method ? "Timed by roll's proxy: the browser said nothing more of it." : "No phases: the browser gave none."}
        </p>
      )}
      {r.size !== null && (
        <p className="text-muted">
          Transferred <span className="font-mono text-fg tabular-nums">{r.size >= 1024 ? `${(r.size / 1024).toFixed(1)} KiB` : `${r.size} B`}</span>
        </p>
      )}
    </div>
  );
}
