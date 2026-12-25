/** What somebody typed as a number: the number, null where there's nothing, or all it may mean where that isn't certain. */
export type Typed = { is: number | null } | { maybe: number[] };

/** 1, 10, 100: what may stand before three more digits. */
const thousands = ([first, ...rest]: readonly string[]) => /^[1-9]\d{0,2}$/.test(first) && rest.every((r) => r.length === 3);
const maybe = (...all: string[]): Typed => ({ maybe: [...new Set(all.map(Number))].filter((n) => n > 0) });
/**
 * Reads a limit as it's written here (1,000.50), and as it's written elsewhere (1.000,50 and 1 000) where that
 * can only mean one thing. "1.000" is a thousand to one person and one to the next, so it's asked, never guessed.
 */
export function readAmount(typed: string, unit = ""): Typed {
  const [own] = unit.split(" ");
  let text = typed.trim().replace(/[\s'’]+/g, " ");
  if (own === "$") text = text.replace(/^\$ ?/, "");
  for (const u of [unit, own]) if (u && text.toLowerCase().endsWith(u.toLowerCase())) text = text.slice(0, -u.length).trim();
  text = text.replace(/^(?=[.,]\d)/, "0").replace(/(\d)[.,]$/, "$1");
  if (!text) return { is: null };
  if (!/^\d+([ .,]\d+)*$/.test(text)) return { maybe: [] };
  const parts = text.split(/[ .,]/);
  const marks = text.replace(/\d/g, "");
  const all = parts.join("");
  if (!marks) return { is: Number(text) };
  if (marks.length > 1) {
    if (new Set(marks).size === 1) return thousands(parts) ? { is: Number(all) } : maybe(all);
    // The last one is another: what's after it is less than one.
    const [before, after] = [parts.slice(0, -1), parts.at(-1)!];
    return new Set(marks.slice(0, -1)).size === 1 && !marks.endsWith(" ") && thousands(before) ? { is: Number(before.join("") + "." + after) } : { maybe: [] };
  }
  const [before, after] = parts;
  const part = `${before}.${after}`;
  if (marks === " ") return thousands(parts) ? { is: Number(all) } : maybe(all);
  if (marks === ".") return thousands(parts) ? maybe(all, part) : { is: Number(part) };
  if (after.length < 3) return { is: Number(part) };
  return thousands(parts) ? { is: Number(all) } : before === "0" ? maybe(part, all) : maybe(all, part);
}
