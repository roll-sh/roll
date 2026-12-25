/**
 * What a card and its page both show: its number, and its line, its branches or its bar. Each goes from
 * where the card has it to where the page has it, found by what it says, so it lands on itself. Both
 * are measured first and drawn after, or each would have the page laid out again.
 */
export type Flight = { paint: (move: number, t: number) => void; dispose: () => void };
type Plan = (air: Element, ghost: HTMLElement) => Flight;
type Spot = { x: number; y: number; w: number; h: number };

const svg = "http://www.w3.org/2000/svg";
const mix = (a: number, b: number, t: number) => a + (b - a) * t;
const fade = (a: number, b: number, t: number) => {
  const q = Math.max(0, Math.min(1, (t - a) / (b - a)));
  return q * q * (3 - 2 * q);
};
/** The text itself, whatever its line is set to. */
function text(el: Element) {
  const range = document.createRange();
  range.selectNodeContents(el);
  return range.getBoundingClientRect();
}

export function number(page: HTMLElement, card: HTMLElement): Plan | null {
  const from = card.querySelector("[data-card-number]");
  if (!from) return null;
  const digits = from.textContent!.replace("%", "");
  const to = [...page.querySelectorAll<HTMLElement>("[data-page-number]")].find((el) => el.textContent === digits);
  if (!to?.offsetParent) return null;
  const { left, top } = page.getBoundingClientRect();
  const { fontSize, fontWeight, letterSpacing, color } = getComputedStyle(to);
  const start = text(from);
  const end = text(to);
  const colors = [getComputedStyle(from).color, color];
  return (air, ghost) => {
    const node = document.createElement("b");
    node.className = "rp-number";
    node.textContent = digits;
    // As tall as its text, so it stands exactly where it's put.
    Object.assign(node.style, { fontSize, fontWeight, letterSpacing, lineHeight: end.height + "px" });
    const sign = document.createElement("i");
    sign.textContent = "%";
    if (from.textContent !== digits) node.append(sign);
    ghost.querySelector<HTMLElement>("[data-card-number]")!.style.visibility = to.style.visibility = "hidden";
    air.append(node);
    return {
      paint(move, t) {
        node.style.transform = `translate(${mix(start.left, end.left, move) - left}px,${mix(start.top, end.top, move) - top}px) scale(${mix(start.height / end.height, 1, move)})`;
        sign.style.opacity = String(1 - fade(0.1, 0.45, t));
        if (colors[0] !== colors[1]) node.style.color = `color-mix(in oklab, ${colors[1]} ${move * 100}%, ${colors[0]})`;
      },
      dispose() {
        node.remove();
        to.style.removeProperty("visibility");
      },
    };
  };
}

/** Where the page draws the same thing: what it marked `data-page-drawing`, or the box its card's drawing fills there. */
function landing(page: HTMLElement, drawing: SVGSVGElement, last: { chart?: Element }): { spot: Spot; own?: SVGElement } | null {
  const line = drawing.children[1]?.getAttribute("d");
  const marked = [...page.querySelectorAll("[data-page-drawing]")];
  const same = line ? marked.find((el): el is SVGSVGElement => el instanceof SVGSVGElement && [...el.querySelectorAll("path")].some((p) => p.getAttribute("d") === line)) : undefined;
  const chart = same ?? marked[0] ?? (last.chart?.isConnected ? last.chart : null);
  if (!chart) return null;
  last.chart = chart;
  const r = chart.getBoundingClientRect();
  return r.width ? { spot: { x: r.left, y: r.top, w: r.width, h: r.height }, own: same } : null;
}

export function drawing(page: HTMLElement, card: HTMLElement, last: { chart?: Element }): Plan | null {
  const from = card.querySelector<SVGSVGElement>("[data-card-drawing]");
  const to = from && landing(page, from, last);
  if (!from || !to) return null;
  const { left, top } = page.getBoundingClientRect();
  const box = from.viewBox.baseVal;
  const start = from.getBoundingClientRect();
  const { spot, own } = to;
  const { color } = getComputedStyle(from);
  return (air, ghost) => {
    const layer = document.createElementNS(svg, "svg");
    layer.setAttribute("class", "rp-drawing");
    layer.style.color = color;
    const group = document.createElementNS(svg, "g");
    for (const shape of from.children) group.append(shape.cloneNode(true));
    group.querySelectorAll("text").forEach((t) => t.remove());
    const strokes = [...group.querySelectorAll<SVGElement>("[stroke]")];
    strokes.forEach((s) => s.setAttribute("vector-effect", "non-scaling-stroke"));
    layer.append(group);
    air.append(layer);
    for (const shape of ghost.querySelectorAll<SVGElement>("[data-card-drawing] :not(text, g)")) shape.style.visibility = "hidden";
    if (own) own.style.visibility = "hidden";
    const [line, rest] = strokes;
    const width = Number(line?.getAttribute("stroke-width"));
    const target = Number(own?.querySelector("[stroke=currentColor]")?.getAttribute("stroke-width"));
    return {
      paint(move, t) {
        const x = mix(start.left, spot.x, move) - left;
        const y = mix(start.top, spot.y, move) - top;
        group.setAttribute("transform", `translate(${x} ${y}) scale(${mix(start.width, spot.w, move) / box.width} ${mix(start.height, spot.h, move) / box.height})`);
        if (own) {
          line.style.strokeWidth = String(mix(width, target, move));
          line.style.opacity = String(mix(0.85, 1, move));
          rest.style.opacity = String(0.22 * (1 - t));
        } else layer.style.opacity = String(1 - fade(0.66, 0.97, t));
      },
      dispose() {
        layer.remove();
        own?.style.removeProperty("visibility");
      },
    };
  };
}
