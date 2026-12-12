import { Resvg } from "@resvg/resvg-js";
import { horizonSvg } from "@roll/brand/geometry";
import { colors } from "@roll/brand/tokens";
import { createHash } from "node:crypto";
import satori from "satori";
import geistTtf from "@/assets/Geist-Regular.ttf?inline";
import { CARD } from "./head";


// The dashboard's dark palette (globals.css), spelled out: the image renderer has no CSS variables.
const BG = "#000000";
const FG = "#ededed";
const MUTED = "#a1a1a1";
const SUBTLE = "#6f6f6f";
const LINE = "#1f1f1f";

const logo = `data:image/svg+xml;base64,${Buffer.from(horizonSvg({ color: FG, size: 96 })).toString("base64")}`;
/** Geist Regular, the one face the card is drawn with (satori picks it for every weight). */
const font = Buffer.from(geistTtf.slice(geistTtf.indexOf(",") + 1), "base64");

export interface Card {
  /** What it is, after "roll": "agents · shared thread", "code · pull request #12". */
  kicker: string;
  title: string;
  /** One line under the title: who, where, how much. */
  line: string;
  /** Dots along the foot (a shared thread's steps), the last one the accent; none: no dots. */
  dots?: string[];
}

/** A link preview: Horizon and "roll", what it is, its title and a line about it, the tagline. */
export async function ogCard(c: Card): Promise<Uint8Array<ArrayBuffer>> {
  const dots = c.dots ?? [];
  const svg = await satori(
    <div style={{ width: "100%", height: "100%", display: "flex", flexDirection: "column", background: BG, color: FG, padding: "64px 72px", fontFamily: "sans-serif" }}>
      <div style={{ display: "flex", alignItems: "center", gap: 18 }}>
        <img src={logo} width={52} height={52} alt="" />
        <span style={{ fontSize: 40, fontWeight: 600, letterSpacing: "-0.05em" }}>roll</span>
        <span style={{ fontSize: 28, color: SUBTLE, marginLeft: 6 }}>{c.kicker}</span>
      </div>
      <div style={{ display: "flex", flexDirection: "column", marginTop: 72, flex: 1 }}>
        <div style={{ display: "flex", fontSize: c.title.length > 60 ? 52 : 64, fontWeight: 600, letterSpacing: "-0.045em", lineHeight: 1.08, maxHeight: 150, overflow: "hidden" }}>{c.title}</div>
        <div style={{ display: "flex", marginTop: 28, fontSize: 26, color: MUTED, maxHeight: 72, overflow: "hidden" }}>{c.line}</div>
      </div>
      <div style={{ display: "flex", alignItems: "center", borderTop: `1px solid ${LINE}`, paddingTop: 28 }}>
        <div style={{ display: "flex", gap: 10, flex: 1 }}>
          {dots.map((d, i) => (
            <div key={i} style={{ width: 14, height: 14, borderRadius: 7, background: i === dots.length - 1 ? colors.accent : d }} />
          ))}
        </div>
        <span style={{ fontSize: 24, color: SUBTLE }}>keep the code rolling</span>
      </div>
    </div>,
    { width: CARD.width, height: CARD.height, fonts: [{ name: "geist", data: font, weight: 400, style: "normal" }] },
  );
  return new Uint8Array(new Resvg(svg, { fitTo: { mode: "width", value: CARD.width } }).render().asPng());
}

/** Cards drawn lately, by what's on them: a crawler asking again draws nothing. */
const drawn = new Map<string, Uint8Array<ArrayBuffer>>();
/** How many drawn cards are kept (about 40 KB each). */
const KEEP = 64;

/**
 * A card's response. What's on it is read on every request (revalidated: a repo made private goes
 * generic at once), but it's drawn only when it changed: a conditional request whose `ETag` still
 * matches is a 304, and a card drawn lately comes from memory.
 */
export async function cardFor(request: Request, c: Card): Promise<Response> {
  const key = JSON.stringify(c);
  const etag = `"${createHash("sha256").update(key).digest("base64url").slice(0, 27)}"`;
  const headers = { "content-type": CARD.type, "cache-control": "public, max-age=0, must-revalidate", etag };
  if (request.headers.get("if-none-match") === etag) return new Response(null, { status: 304, headers });
  let png = drawn.get(key);
  if (png) {
    // The newest at the end: the oldest goes first.
    drawn.delete(key);
  } else {
    png = await ogCard(c);
    if (drawn.size >= KEEP) drawn.delete(drawn.keys().next().value as string);
  }
  drawn.set(key, png);
  return new Response(png, { headers });
}
