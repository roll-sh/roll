const widths = new Map<string, number>();
let pen: CanvasRenderingContext2D | null | undefined;

/** How wide a text is set in the page's own type at 1 px, a little generous: a font still on its way measures otherwise. */
export function widthOf(text: string, weight: number): number {
  const key = weight + text;
  const known = widths.get(key);
  if (known !== undefined) return known;
  if (pen === undefined) pen = typeof document === "undefined" ? null : document.createElement("canvas").getContext("2d");
  if (!pen) return text.length * 0.6;
  pen.font = `${weight} 100px ${getComputedStyle(document.body).fontFamily}`;
  const width = (pen.measureText(text).width / 100) * 1.04;
  widths.set(key, width);
  return width;
}
