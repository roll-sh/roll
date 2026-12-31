import type { KeyboardEvent, MouseEvent } from "react";
import type { OwnStars } from "@/lib/own-stars";

export type MenuId = "products" | "developers";

/** What the element that holds one menu's links takes: the header finds it by its id, and answers its keys. */
export interface MenuBox {
  id: string;
  inert: boolean;
  onKeyDown: (e: KeyboardEvent) => void;
  onClick: (e: MouseEvent) => void;
}

/** What the header tells the drop-down under it. */
export interface MenuProps {
  open: MenuId | null;
  box: (id: MenuId) => MenuBox;
}

export interface SheetProps {
  open: boolean;
  id: string;
  stars: OwnStars;
  onNavigate: () => void;
}

/** What the arrow keys go between. */
const STOPS = "a[href]:not([tabindex='-1']), button:not([tabindex='-1']), input";
export const stopsIn = (el: Element | null) => Array.from(el?.querySelectorAll<HTMLElement>(STOPS) ?? []).filter((s) => !s.closest("[inert]"));

/** Up and down never go further to the side than this, in px: a lone link in a far corner isn't above anything. */
const ASIDE = 480;

/**
 * The link an arrow key goes to, by where things are on screen: the nearest one that way, one in the
 * same row or column first. Left and right run on into the row before and after, as text does.
 */
export function toward(from: HTMLElement, stops: HTMLElement[], key: string): HTMLElement | undefined {
  const sideways = key === "ArrowLeft" || key === "ArrowRight";
  const sign = key === "ArrowRight" || key === "ArrowDown" ? 1 : -1;
  const a = from.getBoundingClientRect();
  let best: HTMLElement | undefined;
  let least = Infinity;
  for (const s of stops) {
    if (s === from) continue;
    const b = s.getBoundingClientRect();
    const dx = b.left + b.width / 2 - (a.left + a.width / 2);
    const dy = b.top + b.height / 2 - (a.top + a.height / 2);
    const along = sign * (sideways ? dx : dy);
    const across = Math.abs(sideways ? dy : dx);
    if (along < 4 || (sideways && across > Math.min(a.height, b.height) / 2) || (!sideways && across > ASIDE)) continue;
    const far = along + across * (sideways ? 4 : 0.6);
    if (far < least) [best, least] = [s, far];
  }
  return best ?? (sideways ? stops[stops.indexOf(from) + sign] : undefined);
}
