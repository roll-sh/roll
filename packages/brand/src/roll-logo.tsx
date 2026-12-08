"use client";

import type { CSSProperties } from "react";
import type { MarkState } from "./engine";
import { HorizonMark } from "./horizon-mark";

export interface RollLogoProps {
  state?: MarkState;
  /** Wordmark font size in px; the mark scales with it. */
  size?: number;
  interactive?: boolean;
  accent?: string | null;
  className?: string;
  style?: CSSProperties;
}

/**
 * The roll logo: Horizon mark + "roll" wordmark (same mark as the profile picture).
 * The wordmark inherits the host font (Geist in the dashboard). It's an inline box that sits on
 * the top of its line, not the baseline: on the baseline a line keeps room under it for
 * descenders, and a link that's only the logo ends up taller than it, the logo in its upper part
 * (3.5px above a header's other items at size 20).
 */
export function RollLogo({ state = "idle", size = 20, interactive = true, accent, className, style }: RollLogoProps) {
  return (
    <span
      className={className}
      style={{ display: "inline-flex", alignItems: "center", gap: size * 0.34, lineHeight: 1, verticalAlign: "top", ...style }}
    >
      <HorizonMark state={state} size={Math.round(size * 1.5)} interactive={interactive} accent={accent ?? undefined} label="" />
      <span style={{ fontSize: size, fontWeight: 600, letterSpacing: "-0.05em" }}>roll</span>
    </span>
  );
}
