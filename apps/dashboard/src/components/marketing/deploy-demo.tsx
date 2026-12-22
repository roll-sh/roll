import { MousePointer2 } from "lucide-react";
import { useState, type CSSProperties } from "react";

// The real shop dashboard rendered by scripts/marketing-shots. The cursor and phone crop use
// coordinates in that dashboard's 1512 × 756 viewport, independent of the screen's pixel ratio.
const frames = import.meta.glob<string>("../../assets/marketing/deploy/*.webp", { eager: true, import: "default" });
const frame = (scheme: string, index: number) => frames[`../../assets/marketing/deploy/${scheme}-${index}.webp`];

/** The demo's steps: what Nova does, where the screen looks, and what Pip, Nova and Kit are at. */
export const SCENES = [
  {
    title: "Sandbox", seconds: 4.5, focus: [1310, 508], cursor: [1188, 456],
    label: "Nova clones acme/shop in a fresh sandbox.",
    motion: ["reading", "running", "reading"],
  },
  {
    title: "Connect", seconds: 4.5, focus: [966, 347], cursor: [900, 289],
    label: "Nova connects the app to Postgres, Redis, an order stream and an S3 bucket.",
    motion: ["editing", "writing", "running"],
  },
  {
    title: "Test", seconds: 3.5, focus: [1310, 504], cursor: [1160, 584],
    label: "The bot runs the checkout tests in the sandbox.",
    motion: [null, "running", "editing"],
  },
  {
    title: "Deploy", seconds: 4.5, focus: [665, 353], cursor: [624, 412],
    label: "All 12 tests passed. Nova runs roll up to build and deploy the storefront.",
    motion: [null, "writing", null],
  },
  {
    title: "Verify", seconds: 4, focus: [437, 264], cursor: [366, 153],
    label: "The production deploy is active. Nova checks the live URL with a test order.",
    motion: ["editing", "reading", "running"],
  },
  {
    title: "Live", seconds: 5.5, focus: [1310, 560], cursor: [1290, 604],
    label: "The shop is live. Redis holds the cart, Postgres stores the order and the bucket serves product photos.",
    motion: [null, null, null],
  },
  {
    title: "Idle", seconds: 4.5, focus: [665, 360], cursor: [630, 414],
    label: "With no traffic, the app, Postgres and Redis scale to zero. The data stays put.",
    motion: [null, null, null],
  },
] as const;

/** Keep the next picture warm. The browser only requests its own colour scheme. */
export function Screen({ at, reduced, running }: { at: number; reduced: boolean; running: boolean }) {
  const [loaded, setLoaded] = useState<Set<number>>(() => new Set());
  const scene = SCENES[at];
  const next = (at + 1) % SCENES.length;
  const [fx, fy] = scene.focus;
  const [x, y] = scene.cursor;
  return (
    <div className="deploy-window relative isolate overflow-hidden bg-canvas">
      <div
        className="deploy-camera absolute"
        style={{ "--focus-x": fx / 1512, "--focus-y": fy / 756 } as CSSProperties}
      >
        {SCENES.map(({ label }, i) => {
          if (at !== i && (!running || i !== next) && !loaded.has(i)) return null;
          return (
            <picture key={i} aria-hidden={i !== at} className={`absolute inset-0 motion-safe:transition-opacity motion-safe:duration-200 ${i === at ? "z-10" : "opacity-0"}`}>
              <source media="(prefers-color-scheme: light)" srcSet={frame("light", i)} />
              <img
                width={1512} height={756} draggable={false} src={frame("dark", i)}
                fetchPriority={at === i ? "high" : "low"} className="block w-full" alt={label}
                onLoad={() => setLoaded((was) => was.has(i) ? was : new Set(was).add(i))}
              />
            </picture>
          );
        })}
        {!reduced && (
          <div
            aria-hidden
            className="deploy-pointer pointer-events-none absolute z-20"
            style={{ left: `${100 * x / 1512}%`, top: `${100 * y / 756}%` }}
          >
            <span key={at} data-a="" className="absolute -top-2 -left-2 size-5 rounded-full border border-accent motion-safe:animate-[replay-click_900ms_ease-out_650ms_both]" />
            <MousePointer2 className="absolute -top-1 -left-1 size-6 fill-accent text-bg" strokeWidth={1.5} />
          </div>
        )}
      </div>
    </div>
  );
}
