/** "1,840 files". */
export const some = (n: number, one: string, many = one + "s") => `${n.toLocaleString("en-US")} ${n === 1 ? one : many}`;
/** "2 private folders and 3 files": what somebody may only know the number of. */
export const unnamed = ({ objects, prefixes }: { objects: number; prefixes: number }) => (prefixes ? some(prefixes, "private folder") + (objects ? ` and ${some(objects, "file")}` : "") : some(objects, "private file"));

const time = new Intl.DateTimeFormat("en-US", { hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
const day = new Intl.DateTimeFormat("en-US", { day: "numeric", month: "short" });
const year = new Intl.DateTimeFormat("en-US", { day: "numeric", month: "short", year: "numeric" });
/** The time today, the day this year, else the day with its year. */
export function when(ms: number) {
  const [at, now] = [new Date(ms), new Date()];
  return at.toDateString() === now.toDateString() ? time.format(at) : (at.getFullYear() === now.getFullYear() ? day : year).format(at);
}
export const moment = (ms: number) => `${(new Date(ms).getFullYear() === new Date().getFullYear() ? day : year).format(ms)}, ${time.format(ms)}`;

/** How many letters two words differ by, two swapped ones counted once. */
function apart(a: string, b: string) {
  const d = Array.from({ length: a.length + 1 }, (_, i) => Array.from({ length: b.length + 1 }, (_, j) => i || j));
  for (let i = 1; i <= a.length; i++) {
    d[i][0] = i;
    for (let j = 1; j <= b.length; j++) {
      d[0][j] = j;
      d[i][j] = Math.min(d[i - 1][j] + 1, d[i][j - 1] + 1, d[i - 1][j - 1] + Number(a[i - 1] !== b[j - 1]));
      if (i > 1 && j > 1 && a[i - 1] === b[j - 2] && a[i - 2] === b[j - 1]) d[i][j] = Math.min(d[i][j], d[i - 2][j - 2] + 1);
    }
  }
  return d[a.length][b.length];
}
/** What to look for when no name has what was typed: a folder that's nearly called that, or the number in it (`INV20877` is `INV-20877.pdf`). */
export function nearly(typed: string, folders: readonly string[]): string | undefined {
  const t = typed.trim().toLowerCase();
  if (t.length < 3 || t.length > 40) return undefined;
  const [best] = folders.map((f) => ({ f, d: apart(t, f.toLowerCase()) })).filter(({ f, d }) => d && d <= (Math.min(t.length, f.length) < 6 ? 1 : 2)).sort((a, b) => a.d - b.d);
  const number = (t.match(/\d+/g) ?? []).sort((a, b) => b.length - a.length)[0];
  return best?.f ?? (number && number.length > 2 && number !== t ? number : undefined);
}
