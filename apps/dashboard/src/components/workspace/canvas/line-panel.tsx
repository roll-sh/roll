import { ArrowRight, Unlink } from "lucide-react";
import type { ReactNode } from "react";
import { formatBytes } from "@/lib/roll-api";
import type { TrafficLine } from "@/lib/workspace-resources";
import { Face } from "../../resource/face";
import type { Says } from "./facts";
import type { Point } from "./geometry";

const count = (n: number, one: string) => n.toLocaleString("en-US") + " " + one + (n === 1 ? "" : "s");

/** One connection: both its ends, the variables that make it, how busy it is, and how to end it. */
export function LinePanel({
  from,
  to,
  at,
  vars,
  traffic,
  linked,
  files,
  close,
  go,
  disconnect,
}: {
  from: Says;
  to: Says;
  at: Point;
  /** The variables it gives; undefined until they're known. */
  vars: readonly string[] | undefined;
  traffic: TrafficLine | undefined;
  /** One gives the other its address. Without that they only talk to each other. */
  linked: boolean;
  /** What the app may do with a bucket's files. */
  files?: ReactNode;
  close: () => void;
  go: (key: string) => void;
  /** Not for somebody who may only look. */
  disconnect?: () => void;
}) {
  const end = (s: Says) => (
    <button type="button" onClick={() => go(s.key)}>
      <Face kind={s.kind} logo={s.logo} size={16} />
      <span>{s.name}</span>
    </button>
  );
  return (
    <>
      <div className="pc-back" onPointerDown={close} />
      <div
        className="pc-line pop"
        role="dialog"
        aria-label={from.name + " to " + to.name}
        onKeyDown={(e) => {
          // What's open over it closes first.
          if (e.key !== "Escape" || !e.currentTarget.contains(e.target as Node)) return;
          e.stopPropagation();
          close();
        }}
        ref={(el) => {
          if (!el || el.style.left) return;
          const box = el.parentElement!.getBoundingClientRect();
          el.style.left = Math.max(12, Math.min(box.width - el.offsetWidth - 12, at.x - box.left + 10)) + "px";
          el.style.top = Math.max(12, Math.min(box.height - el.offsetHeight - 12, at.y - box.top + 10)) + "px";
          el.querySelector("button")!.focus({ preventScroll: true });
        }}
      >
        <div>
          {end(from)}
          <ArrowRight size={14} strokeWidth={1.5} />
          {end(to)}
        </div>
        <dl>
          {from.kind === "repo" ? (
            <span>{to.name} is built from it</span>
          ) : from.kind === "ci" ? (
            <span>Its GitHub Actions run on roll</span>
          ) : linked ? (
            <>
              <span>{from.name} gets {to.name}'s address{vars?.length ? " as" : ""}</span>
              {vars?.slice(0, 8).map((v) => <code key={v}>{v}</code>)}
              {vars && vars.length > 8 && <span>{vars.length - 8} more</span>}
              {files && <div className="pc-files">{files}</div>}
            </>
          ) : (
            <span>{from.name} calls {to.name}, and isn't connected to it</span>
          )}
          {traffic && (
            <span>
              {formatBytes(traffic.rate)}/s, {count(traffic.conns, "connection")} in the last 5 minutes
              {traffic.resets > 0 && <em>, {traffic.resets.toLocaleString("en-US")} refused</em>}
              <br />
              {formatBytes(traffic.bytesIn)} sent, {formatBytes(traffic.bytesOut)} back
            </span>
          )}
        </dl>
        {disconnect && (
          <button type="button" onClick={disconnect}>
            <Unlink size={14} strokeWidth={1.5} /> Disconnect
          </button>
        )}
      </div>
    </>
  );
}
