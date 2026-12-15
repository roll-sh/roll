/**
 * A note's session replay, played back (docs/previews.md, "Feedback on the preview page"): what
 * `roll-previews/src/recorder.js` kept of its reviewer's page, rebuilt node by node in a document
 * where nothing runs.
 *
 * The recording is a page's own words (a fork's preview's too), whatever the recorder and roll's
 * server left out of it: this trusts neither. Nodes are made one by one through the DOM (never
 * parsed from markup), everything active is left out again here, and a URL stays only when it is
 * the preview's own origin's, so nothing is asked of any other host. The document they go in is
 * the player's (`shell`): a sandboxed frame without scripts, under a policy that allows none.
 *
 * Styles come only from the recording: the recorder inlines each stylesheet, so the frame loads
 * no stylesheet and no font (the dashboard's own policy, which an `about:srcdoc` frame inherits,
 * allows neither from a preview's host). Another host's font it could read is a `data:` URL in
 * it; one from the preview's own hosts is a URL roll lists (`fonts`), keeps and serves, played
 * as a `data:` font in its place; any other font plays as a fallback, and the player says so
 * (`fontsNotShown`). A recording made before the recorder inlined them names its stylesheets by
 * `<link>`: never made, so it plays unstyled.
 *
 * A web component's open shadow root is a node of its own (`r`) under its host: played as an open
 * shadow root of the frame's (`attachShadow`), its nodes and its `<style>`s inside it, made and
 * checked as every other node is. A sheet many shadow roots adopt comes once, as one `<style>`'s
 * text; the others are empty and name it (`data-roll-same`), and get its text here, again each
 * time it changes.
 *
 * A same-origin frame's document is a node of its own (`d`) under its `<iframe>`: played in a frame
 * of the player's inside the frame's box, with no `src` (its document is the `about:blank` one,
 * the player's origin), `sandbox` and the player's policy, so it gains nothing the player hasn't:
 * no script, no host. Another origin's frame is a box that says so (`data-roll-frame="other"`).
 * A canvas is a box showing the last picture of it the recording has (`{k: "canvas"}`), as a
 * `data:` image.
 *
 * Pictures: a private preview's host answers the frame nothing (its session cookie is the
 * visitor's, never the viewer's), so roll lists the pictures a recording shows from its page's own
 * origin (`pictures`) and serves each to whoever reads the note. The player asks roll for them and
 * plays each as a `data:` image in its place (`<img>`, `srcset`, CSS `url()`): the frame's policy
 * stays as it is, and nothing in the frame asks a host anything for them.
 */

export interface RecordedNode {
  i: number;
  /** Its parent's id (0: the document). */
  p: number;
  /** The sibling it goes before (none: last). */
  b?: number;
  /** An element's tag, */
  n?: string;
  a?: Record<string, string>;
  /** or a text node's text. */
  x?: string;
  /** An SVG element. */
  s?: number;
  /** Its parent's shadow root (nothing of its own). */
  r?: number;
  /** Its parent `<iframe>`'s document (nothing of its own). */
  d?: number;
}

export type RecordedEvent =
  | { k: "snap"; t: number; w: number; h: number; x: number; y: number; nodes: RecordedNode[] }
  | { k: "mut"; t: number; rm?: number[]; add?: RecordedNode[]; attr?: [number, string, string | null][]; text?: [number, string][] }
  | { k: "scroll"; t: number; id: number; x: number; y: number }
  | { k: "move"; t: number; x: number; y: number }
  /** `sel`: the element's stable selector, when the recorder named it (what a flow replays). */
  | { k: "click"; t: number; x: number; y: number; sel?: string }
  /** Typing into the field `sel` names (never what; `pw`: a password field), and a key on it: a flow's, nothing the player shows. */
  | { k: "input"; t: number; sel: string; pw?: 1 }
  | { k: "key"; t: number; sel: string; key: string }
  | { k: "size"; t: number; w: number; h: number }
  | { k: "canvas"; t: number; id: number; d: string }
  /** An uncaught error or rejected promise on the page (its words, one line): the timeline's. */
  | { k: "error"; t: number; m: string }
  /** A `console.error` or `console.warn` the page made (its words, one line): a kept session's timeline's. */
  | { k: "console"; t: number; l: "error" | "warn"; m: string }
  /** The page's address changed to `path` (or a segment started there): the timeline's. */
  | { k: "nav"; t: number; path: string }
  /** A request of the visitor's that roll's proxy answered (roll's word; `t`: when it was sent): the timeline's waterfall.
   * Where the browser timed it too, `t` and `ms` are the browser's, with what it said (`i`, `z`, `p`: a `res`'s). */
  | { k: "req"; t: number; method: string; path: string; status: number; ms: number; sv?: string; i?: string; z?: number; p?: RecordedPhases }
  /** A request the page made as its browser timed it (the page's word, cleaned by roll): `u` its own origin's path or
   * another host's origin and path, `i` what made it, `s` its status and `z` its transfer size where the browser said,
   * `p` its phases where it gave them (another host's without `Timing-Allow-Origin` has none). `sv` (on either): the
   * preview's other service it went to (a page on `web` calling `api`), its `u` or `path` that service's path. */
  | { k: "res"; t: number; ms: number; u: string; sv?: string; i?: string; s?: number; z?: number; p?: RecordedPhases }
  /** One of a flow's steps starting (`n`, 1 on, checkpoints counted), in a failed flow's run's recording: roll's word,
   * `why` on the step it failed at. Nothing the player shows on the page: the timeline's. */
  | { k: "step"; t: number; n: number; why?: string };

/** A request's phases as the browser timed them, each `[from, ms]` after its start, in `PHASES`' order. */
export type RecordedPhases = [number, number][];

/** A request's phases, in the order a browser's network tab draws them. */
export const PHASES = ["redirect", "dns", "connect", "tls", "wait", "download"] as const;
export type Phase = (typeof PHASES)[number];
export const PHASE_NAMES: Record<Phase, string> = { redirect: "Redirect", dns: "DNS", connect: "Connect", tls: "TLS", wait: "Request to first byte", download: "Download" };

/** One phase of a request as it's drawn: when (after its start) and for how long. */
export interface PhaseSpan {
  phase: Phase;
  from: number;
  ms: number;
}

/** One line of a replay's timeline (`timeline`): an error on the page, a console line, a page
 * change or a request, at `t` on the recording's clock. */
export type TimelineEntry =
  | { kind: "error"; t: number; text: string }
  | { kind: "console"; t: number; level: "error" | "warn"; text: string }
  | { kind: "page"; t: number; path: string }
  /** `status` 0: the browser didn't say; `host`: another host's origin (null: the preview's own); `service`: the
   * preview's other service it went to (null: the page's own, or another host); `phases`: null where the browser gave
   * none; `method` empty where only the browser saw it (it doesn't say). */
  | { kind: "request"; t: number; method: string; path: string; status: number; ms: number; host: string | null; service: string | null; phases: PhaseSpan[] | null; size: number | null }
  /** A flow's step starting (`n`, 1 on, checkpoints counted), in a failed flow's run's recording:
   * `why` on the step it failed at (roll's word). */
  | { kind: "step"; t: number; n: number; why: string | null };

/** The most lines a timeline shows, and the longest a line's words (roll keeps 20 errors, 50
 * console lines, 50 page changes, 200 requests of its own and 300 the browser timed, 200
 * characters each: this holds whatever a recording says). */
const TIMELINE_MAX = 700;
const LINE_MAX = 300;

/** A replay's timeline (docs/previews.md, "A kept session's errors and requests"): its page's
 * errors, console lines and page changes, and the requests roll added, in time, from `from` on
 * (where the player starts). A recording from before has fewer or none. All of it is text to
 * show, never anything else. */
export function timeline(recording: Recording, from = 0): TimelineEntry[] {
  const events = Array.isArray(recording.events) ? recording.events : [];
  const out: TimelineEntry[] = [];
  for (const e of events) {
    if (!e || typeof e !== "object" || !Number.isFinite(e.t)) continue;
    // A request the browser timed before the replay starts (the page's load) is in its network tab.
    if (e.k === "res" && typeof e.u === "string" && Number.isFinite(e.ms)) {
      const at = e.u.startsWith("/") ? 0 : e.u.indexOf("/", e.u.indexOf("://") + 3);
      const host = at > 0 ? e.u.slice(0, at) : at < 0 ? e.u : null;
      out.push({ kind: "request", t: e.t, method: "", path: (at < 0 ? "/" : e.u.slice(at)).slice(0, LINE_MAX), status: Number.isFinite(e.s) ? Number(e.s) : 0, ms: e.ms, host: host && host.slice(0, LINE_MAX), service: serviceOf(e.sv), phases: phasesOf(e.p, e.ms), size: sizeOf(e.z) });
    }
    if (e.t < from) continue;
    if (e.k === "error" && typeof e.m === "string") out.push({ kind: "error", t: e.t, text: e.m.slice(0, LINE_MAX) });
    else if (e.k === "console" && typeof e.m === "string" && (e.l === "error" || e.l === "warn")) out.push({ kind: "console", t: e.t, level: e.l, text: e.m.slice(0, LINE_MAX) });
    else if (e.k === "nav" && typeof e.path === "string") out.push({ kind: "page", t: e.t, path: e.path.slice(0, LINE_MAX) });
    else if (e.k === "step" && Number.isInteger(e.n) && e.n > 0) out.push({ kind: "step", t: e.t, n: e.n, why: typeof e.why === "string" && e.why ? e.why.slice(0, LINE_MAX) : null });
    else if (e.k === "req" && typeof e.path === "string" && Number.isFinite(e.status) && Number.isFinite(e.ms))
      out.push({ kind: "request", t: e.t, method: String(e.method ?? "").slice(0, 10), path: e.path.slice(0, LINE_MAX), status: e.status, ms: e.ms, host: null, service: serviceOf(e.sv), phases: phasesOf(e.p, e.ms), size: sizeOf(e.z) });
    if (out.length >= TIMELINE_MAX) break;
  }
  return out.sort((a, b) => a.t - b.t);
}

/** Where a failed flow's run stopped, on its recording's clock: the step that says why (its last
 * step where none does); null in a recording with no steps (a session's or a note's). */
export function failedStep(recording: Recording): { t: number; n: number } | null {
  const steps = timeline(recording).filter((l): l is Extract<TimelineEntry, { kind: "step" }> => l.kind === "step");
  const at = steps.find((s) => s.why) ?? steps.at(-1);
  return at ? { t: at.t, n: at.n } : null;
}

/** A request's phases as a recording says them, kept inside its `ms`; null where it says none. */
function phasesOf(p: unknown, ms: number): PhaseSpan[] | null {
  if (!Array.isArray(p)) return null;
  const out: PhaseSpan[] = [];
  PHASES.forEach((phase, n) => {
    const at = p[n];
    if (!Array.isArray(at) || !Number.isFinite(at[0]) || !Number.isFinite(at[1])) return;
    const from = Math.min(Math.max(0, at[0]), ms);
    out.push({ phase, from, ms: Math.min(Math.max(0, at[1]), ms - from) });
  });
  return out.some((s) => s.from > 0 || s.ms > 0) ? out : null;
}

function serviceOf(sv: unknown): string | null {
  return typeof sv === "string" && sv ? sv.slice(0, 64) : null;
}

function sizeOf(z: unknown): number | null {
  return typeof z === "number" && Number.isFinite(z) && z > 0 ? z : null;
}

/** One bar of a request's row in the network tab: `phase` null for a request drawn as one plain
 * bar (the browser gave no phases); `left` and `width` in % of the waterfall's span. */
export interface PhaseBar {
  phase: Phase | null;
  left: number;
  width: number;
}

/** A request's bars over a waterfall from `lo` lasting `span` ms: one a phase that took any time,
 * where it was; one plain bar over the whole of it where the browser gave no phases. Never a
 * phase it didn't time. */
export function phaseBars(r: { t: number; ms: number; phases: PhaseSpan[] | null }, lo: number, span: number): PhaseBar[] {
  const pct = (ms: number) => Math.min(100, Math.max(0, (ms * 100) / Math.max(1, span)));
  if (!r.phases) return [{ phase: null, left: pct(r.t - lo), width: pct(r.ms) }];
  return r.phases.filter((p) => p.ms > 0).map((p) => ({ phase: p.phase, left: pct(r.t - lo + p.from), width: pct(p.ms) }));
}

export interface Recording {
  v: 1;
  /** The page's path when the note was left. */
  path: string;
  /** The note's moment, on the events' clock (ms). */
  at: number;
  events: RecordedEvent[];
  /** The pictures it shows from its page's own origin, as roll listed them (never the page):
   * `GET …/notes/{note}/recording/pictures/{n}` serves the `n`th. */
  pictures?: string[];
  /** The fonts it loads by URL, from the preview's own hosts and other sites' `https:` ones, as
   * roll listed them: `GET …/notes/{note}/recording/fonts/{n}` serves the `n`th. */
  fonts?: string[];
}

/** A served picture as the player plays it: base64 of a type it shows, nothing else in it. */
const PICTURE = /^data:image\/(png|jpeg|gif|webp|avif|svg\+xml);base64,[A-Za-z0-9+/]*={0,2}$/;

/** A canvas's picture as the player draws it (roll's `canvas_picture_ok`): base64 of PNG, JPEG or
 * WebP, 64 KiB at most. */
const CANVAS = /^data:image\/(png|jpeg|webp);base64,[A-Za-z0-9+/]*={0,2}$/;
const CANVAS_MAX = 64 << 10;

/** A served font as the player plays it: base64 of a font type, nothing else in it. */
const FONT = /^data:font\/(woff2|woff|ttf|otf|sfnt|collection);base64,[A-Za-z0-9+/]*={0,2}$/;

/** A picture or a font roll served, by its URL in the recording: a `data:` image or font of a type
 * this plays. */
export type Pictures = ReadonlyMap<string, string>;

/** How many of the page's fonts a replay can't show, so its text plays in a fallback font: each
 * `@font-face` whose font isn't here (another site's `http:` one, which roll's cleaner left out
 * as `none`; one roll lists but didn't serve), and those the recorder said it
 * left out (`data-roll-dropped`, "2 fonts"). `served`: what roll served, by URL. */
export function fontsNotShown(recording: Recording, served: Pictures): number {
  const styles = new Set<number>();
  const texts = new Map<number, string>();
  const dropped = new Map<number, number>();
  const said = (v: unknown) => Number(/(\d+) fonts?\b/.exec(typeof v === "string" ? v : "")?.[1] ?? 0);
  const read = (n: RecordedNode) => {
    if (!n || typeof n !== "object") return;
    if (typeof n.n === "string" && n.n.toLowerCase() === "style") {
      styles.add(n.i);
      dropped.set(n.i, said(n.a?.["data-roll-dropped"]));
    } else if (typeof n.x === "string" && styles.has(n.p)) texts.set(n.i, n.x);
  };
  for (const e of Array.isArray(recording.events) ? recording.events : []) {
    if (e?.k === "snap" && Array.isArray(e.nodes)) e.nodes.forEach(read);
    else if (e?.k === "mut") {
      if (Array.isArray(e.add)) e.add.forEach(read);
      for (const [id, v] of Array.isArray(e.text) ? e.text : []) if (texts.has(id) && typeof v === "string") texts.set(id, v);
      for (const [id, name, v] of Array.isArray(e.attr) ? e.attr : []) if (name === "data-roll-dropped" && styles.has(id)) dropped.set(id, said(v));
    }
  }
  const faces = new Set<string>();
  for (const text of texts.values())
    for (const [, body] of text.matchAll(/@font-face\s*\{([^}]*)\}/gi)) {
      const src = /(?:^|[;\s])src\s*:\s*([^;}]*)/i.exec(body)?.[1] ?? "";
      const urls = [...src.matchAll(/url\("([^"\\]*)"\)/g)].map((u) => u[1]);
      const shown = urls.some((u) => /^data:font\//i.test(u) || FONT.test(served.get(u) ?? ""));
      if (!shown && (urls.length > 0 || /(^|[\s,])none(?=[\s,]|$)/i.test(src))) faces.add(body.trim());
    }
  return faces.size + [...dropped.values()].reduce((a, b) => a + b, 0);
}

/** A recording as the player gets it: a note's (`GET …/notes/{note}/recording`) or a kept
 * session's (`GET …/sessions/{session}`). */
export interface ReplayData {
  /** Where the page was served from (roll's word, never the recording's): the one origin the
   * player loads anything from. */
  origin: string;
  /** A fork's preview's, or a guest's: words from outside the team. */
  outside?: boolean;
  recording: Recording;
}

/** `GET …/notes/{note}/recording`. */
export interface NoteRecording {
  note: string;
  /** Where the page was served from (roll's word, never the recording's): the one origin the
   * player loads anything from. */
  origin: string;
  /** A fork's preview's, or a guest's: words from outside the team. */
  outside?: boolean;
  recording: Recording;
}

/** How far back a replay goes from its note (ms): the recorder keeps about this much. */
export const PAST_MS = 60_000;

const SVG = "http://www.w3.org/2000/svg";

/** Never made: what runs, what redirects or re-bases the document, what loads a stylesheet or
 * anything else by link (a replay's styles are in it), what animates an attribute. */
const DROPPED = new Set(["script", "noscript", "base", "meta", "link", "applet", "frame", "frameset", "portal", "fencedframe", "param", "animate", "set", "animatemotion", "animatetransform", "discard"]);
/** Made as an empty box of their size: what would load a document or play something. */
const REPLACED = new Set(["iframe", "object", "embed", "video", "audio", "canvas"]);
/** Never set (with every `on…`): what runs, submits, navigates, or changes how something loads. */
const BLOCKED = new Set(["srcdoc", "formaction", "action", "ping", "background", "manifest", "http-equiv", "autofocus", "autoplay", "nonce", "integrity", "target", "download", "sandbox", "allow", "is", "contenteditable", "accesskey", "crossorigin", "loading", "referrerpolicy"]);
/** What a frame of the player's (a recorded frame's document) carries of its `<iframe>`: its box
 * is the recorded one's, and it fills it whatever the page's CSS says of frames. */
const INNER_FRAME = "display:block!important;width:100%!important;height:100%!important;border:0!important;margin:0!important;padding:0!important;background:none!important";
/** The player's own: how a box that holds nothing looks, another origin's frame, and a box holding
 * a frame's document or a canvas's picture. */
const BOXES =
  "[data-roll-gone]{background:rgba(127,127,127,.16);outline:1px solid rgba(127,127,127,.3);outline-offset:-1px}[data-roll-gone]:not(img){display:inline-block}" +
  "[data-roll-gone=iframe][data-roll-frame=other]::after{content:\"Another site's frame: not recorded\";display:block;padding:8px;font:12px/1.4 system-ui,sans-serif;color:rgba(127,127,127,.9)}" +
  "[data-roll-gone][data-roll-filled]{background:none;outline:none}";

/** Attributes whose value is a URL. */
const URLS = new Set(["href", "src", "poster", "data", "xlink:href", "cite", "codebase", "longdesc", "usemap"]);

/** A plain origin (`https://host[:port]`): it goes in the frame's policy as it is. */
export function originOk(origin: string): boolean {
  return /^https?:\/\/[a-z0-9]([a-z0-9.-]*[a-z0-9])?(:\d{1,5})?$/i.test(origin);
}

/** The frame's policy: no script, nothing loaded but images from the preview's own origin (so
 * the viewer's address reaches no other host), styles only inline and fonts only as `data:`
 * (the recording carries both), no form sent. */
export function policy(origin: string): string {
  const own = originOk(origin) ? origin : "";
  const list = (...more: string[]) => [own, ...more].filter(Boolean).join(" ") || "'none'";
  return `default-src 'none'; script-src 'none'; img-src ${list("data:")}; style-src 'unsafe-inline'; font-src data:; base-uri ${list()}; form-action 'none'`;
}

/** The player's empty document (the frame's `srcdoc`): its policy first, then nothing. */
export function shell(origin: string): string {
  return `<!doctype html><html><head><meta http-equiv="Content-Security-Policy" content="${policy(origin)}"><meta name="referrer" content="no-referrer"></head><body></body></html>`;
}

/** Whether `doc` is the player's own document (its policy in place): nothing is built in any other. */
export function isShell(doc: Document, origin: string): boolean {
  return doc.head?.querySelector('meta[http-equiv="Content-Security-Policy"]')?.getAttribute("content") === policy(origin);
}

/** `value` is a URL that runs something, however it's spaced or cased. */
function runs(value: string): boolean {
  // eslint-disable-next-line no-control-regex
  return /^(javascript:|vbscript:|data:text\/html)/i.test(value.replace(/[\u0000- ]/g, ""));
}

/**
 * The recorded page at one moment: built from the recording's snapshot into `doc`, then moved
 * through its events by `seek`.
 */
export class Stage {
  /** The viewport, the pointer and the last click as they are at the moment shown. */
  width = 0;
  height = 0;
  pointer: { x: number; y: number } | null = null;
  click: { x: number; y: number; t: number } | null = null;
  /** The first moment shown and the note's, on the recording's clock. */
  readonly start: number;
  readonly end: number;

  private readonly events: RecordedEvent[];
  private readonly origin: string;
  /** The pictures roll served, and their `data:` URLs (to tell them from a page's own); the fonts
   * it served, by their URL as the recording's CSS has it. */
  private pictures: Pictures = new Map();
  private fonts: Pictures = new Map();
  private served = new Set<string>();
  private readonly base: string | null;
  private readonly nodes = new Map<number, Node>();
  /** The shadow roots made, and frames' documents, for what's found in each (a box to size). */
  private readonly shadows = new Set<ShadowRoot>();
  private readonly docs = new Set<Document>();
  /** Each frame box's frame of the player's, and each canvas box's picture. */
  private readonly inner = new WeakMap<Element, HTMLIFrameElement>();
  private readonly drawn = new WeakMap<Element, HTMLImageElement>();
  private readonly ids = new WeakMap<Node, number>();
  /** Each `<style>` that copies another's text, and the id of the one it copies; and those made
   * since their text was last copied. */
  private readonly copies = new Map<Element, number>();
  private fresh: Element[] = [];
  /** The tag each element was recorded as (a replaced one is a box). */
  private readonly tags = new WeakMap<Element, string>();
  private readonly boxes = new WeakMap<Element, [number, number]>();
  private scrolls: [Element, number, number][] = [];
  /** The recorded `<html>`'s id, once the frame's own element stands for it. */
  private root = 0;
  /** How many events are applied, and the moment they bring the stage to. */
  private applied = 0;
  private now = -1;

  constructor(
    private readonly doc: Document,
    recording: Recording,
    origin: string,
    pictures?: Pictures,
  ) {
    this.origin = originOk(origin) ? origin : "";
    if (pictures) this.use(pictures);
    const path = "/" + String(recording.path ?? "").split(/[?#]/)[0].replace(/^\/+/, "");
    this.base = this.origin ? this.origin + path : null;
    const events = Array.isArray(recording.events) ? recording.events.filter((e) => e && typeof e === "object" && Number.isFinite(e.t)) : [];
    const first = events.findIndex((e) => e.k === "snap");
    this.events = first < 0 ? [] : events.slice(first);
    const from = this.events[0]?.t ?? 0;
    this.end = Math.max(from, Number.isFinite(recording.at) ? recording.at : (this.events.at(-1)?.t ?? 0));
    this.start = Math.max(from, this.end - PAST_MS);
  }

  /** Play the pictures roll served from here on: the page is made again from its snapshot at
   * the next `seek`, with each in its place. */
  show(pictures: Pictures): void {
    this.use(pictures);
    this.applied = 0;
    this.now = -1;
  }

  private use(pictures: Pictures): void {
    const ok = [...pictures].filter(([, v]) => PICTURE.test(v));
    this.pictures = new Map(ok);
    this.served = new Set(ok.map(([, v]) => v));
    this.fonts = new Map([...pictures].filter(([, v]) => FONT.test(v)));
  }

  /** A picture roll served for `url` (the preview's own, resolved), if it served one. */
  private servedFor(url: URL): string | undefined {
    const u = new URL(url.href);
    u.hash = "";
    return this.pictures.get(u.href);
  }

  /** CSS with each picture and font roll served in place of its URL (the recording's are
   * absolute). */
  private css(text: string): string {
    if (!this.pictures.size && !this.fonts.size) return text;
    return text.replace(/url\("([^"\\]*)"\)/g, (m, u: string) => {
      const font = this.fonts.get(u);
      if (font) return `url("${font}")`;
      let url: URL;
      try {
        url = new URL(u);
      } catch {
        return m;
      }
      const got = url.origin === this.origin ? this.servedFor(url) : undefined;
      return got ? `url("${got}")` : m;
    });
  }

  /** Whether `srcset` holds a picture roll served. */
  private servesSet(srcset: string | null): boolean {
    return srcset !== null && [...this.served].some((d) => srcset.includes(d));
  }

  /** Nothing to show: the recording holds no snapshot. */
  get empty(): boolean {
    return this.events.length === 0;
  }

  /** Show the page as it was at `t` (the recording's clock): on from where it is, or from the
   * snapshot again when `t` is earlier. */
  seek(t: number): void {
    const to = Math.min(Math.max(t, this.start), this.end);
    if (to < this.now) this.applied = 0;
    while (this.applied < this.events.length && this.events[this.applied].t <= to) this.apply(this.events[this.applied++]);
    this.now = to;
    // A click shows only for a moment after it.
    if (this.click && (this.click.t > to || to - this.click.t > 600)) this.click = null;
  }

  private apply(e: RecordedEvent): void {
    switch (e.k) {
      case "snap":
        this.build(e);
        break;
      case "mut":
        for (const id of e.rm ?? []) this.drop(this.nodes.get(id));
        for (const n of e.add ?? []) this.add(n);
        for (const [id, name, value] of e.attr ?? []) {
          const el = this.nodes.get(id);
          if (isEl(el) && typeof name === "string") this.attr(el, this.tags.get(el) ?? "", name, typeof value === "string" ? value : null);
        }
        const changed = new Set<number>();
        for (const [id, value] of e.text ?? []) {
          const node = this.nodes.get(id);
          if (node?.nodeType !== 3 || typeof value !== "string") continue;
          (node as Text).data = this.styleText(node.parentNode, value);
          const of = node.parentNode && this.ids.get(node.parentNode);
          if (of) changed.add(of);
        }
        this.copy(changed);
        this.settle();
        break;
      case "scroll": {
        const at = e.id === 0 ? this.doc : this.nodes.get(e.id);
        // A document (the page's, a frame's) scrolls its viewport.
        const el = isDoc(at) ? (at.scrollingElement ?? at.documentElement) : at;
        if (isEl(el)) this.scrollTo(el, e.x, e.y);
        break;
      }
      case "canvas":
        this.draw(this.nodes.get(e.id), e.d);
        break;
      case "size":
        this.width = clamp(e.w, 200, 4000);
        this.height = clamp(e.h, 200, 4000);
        break;
      case "click":
        this.click = { x: e.x, y: e.y, t: e.t };
        this.pointer = { x: e.x, y: e.y };
        break;
      case "move":
        this.pointer = { x: e.x, y: e.y };
        break;
    }
  }

  private build(snap: Extract<RecordedEvent, { k: "snap" }>): void {
    const root = this.doc.documentElement;
    for (const c of [...root.childNodes]) root.removeChild(c);
    for (const a of [...root.attributes]) root.removeAttribute(a.name);
    this.nodes.clear();
    this.shadows.clear();
    this.docs.clear();
    this.copies.clear();
    this.fresh = [];
    this.root = 0;
    this.scrolls = [];
    this.pointer = this.click = null;
    this.width = clamp(snap.w, 200, 4000);
    this.height = clamp(snap.h, 200, 4000);
    for (const n of Array.isArray(snap.nodes) ? snap.nodes : []) this.add(n);
    this.copy(new Set());
    // No `<base>`: the frame inherits the dashboard's `base-uri 'self'`, which refuses one, and
    // nothing needs it. An attribute's URL is resolved against the page's own address as it's set
    // (`url`), and the recording's CSS comes with its URLs absolute (#1797). The player's own: how
    // a box that holds nothing looks.
    const head = this.doc.head ?? root.appendChild(this.doc.createElement("head"));
    const style = this.doc.createElement("style");
    style.textContent = BOXES;
    head.insertBefore(style, head.firstChild);
    this.settle();
    this.scrollTo(this.doc.scrollingElement ?? root, snap.x, snap.y);
  }

  private add(n: RecordedNode): void {
    if (!n || typeof n !== "object" || !Number.isInteger(n.i) || n.i <= 0) return;
    this.drop(this.nodes.get(n.i));
    if (n.p === 0) {
      // The document's own element: the recorded one's attributes on the frame's.
      if (typeof n.n !== "string" || n.n.toLowerCase() !== "html" || this.root) return;
      const root = this.doc.documentElement;
      for (const [k, v] of Object.entries(n.a ?? {})) if (typeof v === "string") this.attr(root, "html", k, v);
      this.root = n.i;
      this.nodes.set(n.i, root);
      this.ids.set(root, n.i);
      this.tags.set(root, "html");
      return;
    }
    const parent = this.nodes.get(n.p);
    if (n.r === 1) return this.shadow(n.i, parent);
    if (n.d === 1) return this.frame(n.i, parent);
    if (isDoc(parent)) return this.frameRoot(n, parent);
    if (!(isEl(parent) || isShadow(parent))) return;
    const owner = parent.ownerDocument ?? this.doc;
    const made = typeof n.n === "string" ? this.element(n, n.n, owner) : typeof n.x === "string" ? owner.createTextNode(this.styleText(parent, n.x)) : null;
    if (!made) return;
    const before = n.b ? this.nodes.get(n.b) : undefined;
    // Last is before the adopted sheets' `<style>`s (always last), which cascade after every other.
    let last: Element | null = null;
    if (!(isEl(made) && made.hasAttribute("data-roll-adopted")))
      for (let c = parent.lastElementChild; c?.hasAttribute("data-roll-adopted"); c = c.previousElementSibling) last = c;
    parent.insertBefore(made, before && before.parentNode === parent ? before : last);
    this.nodes.set(n.i, made);
    this.ids.set(made, n.i);
  }

  /** A text node's text in `parent`: a `<style>`'s with the served pictures in place. */
  private styleText(parent: Node | null | undefined, text: string): string {
    return isEl(parent) && this.tags.get(parent) === "style" ? this.css(text) : text;
  }

  /** A recorded frame's document, played in a frame of the player's inside the frame's box, empty
   * (one there already is emptied: a frame shows one document). Its frame has no `src` (its
   * document is the `about:blank` one, of the player's origin) and is sandboxed as the player is,
   * with the player's policy, set before anything's in it: it can do nothing the player can't. */
  private frame(id: number, box: Node | undefined): void {
    if (!isEl(box) || this.tags.get(box) !== "iframe") return;
    let f = this.inner.get(box);
    if (!f || f.parentNode !== box) {
      const owner = box.ownerDocument;
      f = owner.createElement("iframe");
      f.setAttribute("sandbox", "allow-same-origin");
      f.setAttribute("referrerpolicy", "no-referrer");
      f.setAttribute("tabindex", "-1");
      f.setAttribute("style", INNER_FRAME);
      box.appendChild(f);
      this.inner.set(box, f);
      const doc = f.contentDocument;
      if (!doc) return;
      const head = doc.head ?? doc.documentElement.appendChild(doc.createElement("head"));
      for (const [name, content] of [["Content-Security-Policy", policy(this.origin)], ["", "no-referrer"]]) {
        const meta = doc.createElement("meta");
        if (name) meta.setAttribute("http-equiv", name);
        else meta.setAttribute("name", "referrer");
        meta.setAttribute("content", content);
        head.appendChild(meta);
      }
    }
    const doc = f.contentDocument;
    if (!doc) return;
    box.setAttribute("data-roll-filled", "");
    const was = this.ids.get(doc);
    if (was !== undefined && this.nodes.get(was) === doc) this.drop(doc);
    this.docs.add(doc);
    this.nodes.set(id, doc);
    this.ids.set(doc, id);
  }

  /** A frame's document's `<html>`: its element, with the recorded one's attributes, emptied. */
  private frameRoot(n: RecordedNode, doc: Document): void {
    if (typeof n.n !== "string" || n.n.toLowerCase() !== "html") return;
    const root = doc.documentElement;
    const was = this.ids.get(root);
    if (was !== undefined && this.nodes.get(was) === root) return;
    root.replaceChildren();
    for (const a of [...root.attributes]) root.removeAttribute(a.name);
    for (const [k, v] of Object.entries(n.a ?? {})) if (typeof v === "string") this.attr(root, "html", k, v);
    const style = doc.createElement("style");
    style.textContent = BOXES;
    root.appendChild(style);
    this.nodes.set(n.i, root);
    this.ids.set(root, n.i);
    this.tags.set(root, "html");
  }

  /** A canvas's box showing picture `d` (none but a small PNG, JPEG or WebP), its last till then. */
  private draw(box: Node | undefined, d: unknown): void {
    if (!isEl(box) || this.tags.get(box) !== "canvas" || typeof d !== "string" || d.length > CANVAS_MAX || !CANVAS.test(d)) return;
    let img = this.drawn.get(box);
    if (!img || img.parentNode !== box) {
      img = box.ownerDocument.createElement("img");
      img.setAttribute("alt", "");
      img.setAttribute("style", INNER_FRAME);
      box.appendChild(img);
      this.drawn.set(box, img);
    }
    img.setAttribute("src", d);
    box.setAttribute("data-roll-filled", "");
  }

  /** An element's shadow root, open, empty (one it has already is emptied: an element has one at
   * most). None on an element that can't have one. */
  private shadow(id: number, host: Node | undefined): void {
    if (!isEl(host)) return;
    let root = host.shadowRoot;
    if (root) for (const c of [...root.childNodes]) this.drop(c);
    else {
      try {
        root = host.attachShadow({ mode: "open" });
      } catch {
        return;
      }
    }
    this.shadows.add(root);
    this.nodes.set(id, root);
    this.ids.set(root, id);
  }

  /** The element a node is played as, or none for what's never made. */
  private element(n: RecordedNode, name: string, doc: Document): Element | null {
    const tag = name.toLowerCase();
    // An SVG element's name keeps its case (`linearGradient`); what it's checked by doesn't.
    if (!/^[a-z][a-z0-9-]{0,63}$/.test(tag) || DROPPED.has(tag)) return null;
    const attrs = Object.entries(n.a ?? {}).filter((kv): kv is [string, string] => typeof kv[1] === "string");
    const gone = REPLACED.has(tag);
    const el = gone ? doc.createElement("div") : n.s === 1 ? doc.createElementNS(SVG, name) : doc.createElement(tag);
    this.tags.set(el, tag);
    if (gone) el.setAttribute("data-roll-gone", tag);
    for (const [k, v] of attrs) this.attr(el, tag, k, v);
    const same = Number(n.a?.["data-roll-same"]);
    if (tag === "style" && Number.isInteger(same) && same > 0) {
      this.copies.set(el, same);
      this.fresh.push(el);
    }
    if (tag === "img") el.addEventListener("error", () => this.hold(el), { once: true });
    if (el.hasAttribute("data-roll-gone")) this.hold(el);
    return el;
  }

  /** Set (or with `null` remove) one attribute, if it's one a replay may carry. */
  private attr(el: Element, tag: string, name: string, value: string | null): void {
    const k = name.toLowerCase();
    if (!/^[a-z_:][a-z0-9_.:-]{0,63}$/i.test(name) || k.startsWith("on") || BLOCKED.has(k)) return;
    if (tag === "textarea" && k === "value") {
      el.textContent = value ?? "";
      return;
    }
    if (value === null) {
      el.removeAttribute(name);
      return;
    }
    let v = value;
    if (URLS.has(k) || runs(value)) {
      const url = runs(value) ? null : this.url(value, tag);
      if (url === null) {
        el.removeAttribute(name);
        // A link stays a link to look at; a picture that can't be asked for keeps its box.
        if ((tag === "a" || tag === "area") && k === "href") el.setAttribute("href", "#");
        if (tag === "img" && k === "src") this.hold(el);
        return;
      }
      v = url;
    } else if (k === "srcset" || k === "imagesrcset") {
      const candidates = value
        .split(",")
        .map((c) => c.trim().split(/\s+/))
        .map(([u, ...size]) => [u ? this.url(u, "img") : null, ...size])
        .filter((c): c is string[] => c[0] !== null);
      // With a picture roll served, only what it served: the host answers the frame nothing for
      // the rest, and a candidate the browser picked from them would show as a box.
      const ours = candidates.filter((c) => this.served.has(c[0]));
      v = (ours.length ? ours : this.served.has(el.getAttribute("src") ?? "") ? [] : candidates).map((c) => c.join(" ")).join(", ");
      if (!v) {
        el.removeAttribute(name);
        return;
      }
    } else if (k === "data-roll-box") {
      const [w, h] = value.split("x").map(Number);
      if (w > 0 && h > 0 && w <= 10_000 && h <= 10_000) this.boxes.set(el, [w, h]);
      return;
    } else if (k === "data-roll-scroll") {
      const [x, y] = value.split(",").map(Number);
      if (Number.isFinite(x) && Number.isFinite(y)) this.scrolls.push([el, x, y]);
      return;
    } else if (k === "data-roll-gone" || k === "data-roll-same") {
      return;
    } else if (k === "style") {
      v = this.css(value);
    }
    try {
      el.setAttribute(name, v);
    } catch {
      // A name the DOM refuses.
    }
    // A served `src` goes with no `srcset` but a served one, as above.
    if (k === "src" && this.served.has(v) && !this.servesSet(el.getAttribute("srcset"))) el.removeAttribute("srcset");
  }

  /** `value` as a URL the frame may ask for: one on the preview's own origin, a small picture
   * carried in the page itself, or a place in the document. Anything else is none. */
  private url(value: string, tag: string): string | null {
    const v = value.trim();
    if (v.startsWith("#")) return v;
    if (!this.base) return null;
    let u: URL;
    try {
      u = new URL(v, this.base);
    } catch {
      return null;
    }
    if ((u.protocol === "http:" || u.protocol === "https:") && u.origin === this.origin) return this.servedFor(u) ?? u.href;
    if (u.protocol === "data:" && (tag === "img" || tag === "image" || tag === "source") && /^data:image\/(png|jpeg|gif|webp|avif|svg\+xml)[;,]/i.test(v)) return v;
    return null;
  }

  /** A box for what the frame can't show (a picture it may not ask for, a frame, a canvas): the
   * size it had on the page. */
  private hold(el: Element): void {
    el.setAttribute("data-roll-gone", this.tags.get(el) ?? "");
    const box = this.boxes.get(el);
    const style = (el as HTMLElement).style;
    if (box && style) {
      style.setProperty("width", `${box[0]}px`);
      style.setProperty("height", `${box[1]}px`);
    }
  }

  /** Copied `<style>`s given the text of the one they name (a `<style>` with text of its own):
   * those just made, and those whose `<style>` is one of `changed`. One whose `<style>` is gone
   * keeps the text it has. */
  private copy(changed: Set<number>): void {
    const fresh = new Set(this.fresh);
    this.fresh = [];
    for (const [el, of] of this.copies) {
      if (!el.isConnected) {
        this.copies.delete(el);
        continue;
      }
      if (!fresh.has(el) && !changed.has(of)) continue;
      const from = this.nodes.get(of);
      // Its own text only, what a `<style>` applies (never text under an element in it).
      if (isEl(from) && this.tags.get(from) === "style" && !this.copies.has(from)) el.textContent = ownText(from);
    }
  }

  /** After nodes went in: boxes sized, and what was scrolled put where it was. */
  private settle(): void {
    for (const el of this.doc.querySelectorAll("[data-roll-gone]")) this.hold(el);
    for (const root of this.shadows) {
      if (!root.host.isConnected) this.shadows.delete(root);
      else for (const el of root.querySelectorAll("[data-roll-gone]")) this.hold(el);
    }
    for (const doc of this.docs) {
      if (!doc.defaultView?.frameElement?.isConnected) this.docs.delete(doc);
      else for (const el of doc.querySelectorAll("[data-roll-gone]")) this.hold(el);
    }
    for (const [el, x, y] of this.scrolls) this.scrollTo(el, x, y);
    this.scrolls = [];
  }

  private scrollTo(el: Element, x: number, y: number): void {
    if (!Number.isFinite(x) || !Number.isFinite(y)) return;
    el.scrollLeft = x;
    el.scrollTop = y;
  }

  /** Take a node out, and forget it and everything under it (in its shadow root and its frame's
   * document too). A shadow root stays on its host, emptied, and a frame's document in its frame. */
  private drop(node: Node | undefined): void {
    if (!node || node === this.doc.documentElement) return;
    const forget = (n: Node) => {
      const id = this.ids.get(n);
      if (id !== undefined && this.nodes.get(id) === n) this.nodes.delete(id);
      for (let c = n.firstChild; c; c = c.nextSibling) forget(c);
      if (isEl(n) && n.shadowRoot) forget(n.shadowRoot);
      const inner = isEl(n) ? this.inner.get(n) : undefined;
      if (inner?.contentDocument) forget(inner.contentDocument);
    };
    forget(node);
    if (isShadow(node)) node.replaceChildren();
    else if (isDoc(node)) node.documentElement?.replaceChildren();
    else node.parentNode?.removeChild(node);
  }
}

/** The text of `el`'s own text children: what a `<style>` applies. */
function ownText(el: Element): string {
  let text = "";
  for (const c of el.childNodes) if (c.nodeType === 3) text += c.nodeValue ?? "";
  return text;
}

// A node's kind, by its type: the player's frame and each frame of a recorded document are realms
// of their own, whose nodes are none of the dashboard's `Element`s.
function isEl(n: unknown): n is Element {
  return !!n && (n as Node).nodeType === 1;
}
function isShadow(n: unknown): n is ShadowRoot {
  return !!n && (n as Node).nodeType === 11 && "host" in (n as object);
}
function isDoc(n: unknown): n is Document {
  return !!n && (n as Node).nodeType === 9;
}

function clamp(n: number, low: number, high: number): number {
  return Number.isFinite(n) ? Math.min(Math.max(Math.round(n), low), high) : low;
}
