/**
 * Which names a pattern takes, worked out in one pass over the name. A pattern is what somebody typed, or
 * loaded: `^(a+)+$` takes the server no time, and as a browser's own regular expression it stops the tab.
 * So the browser only ever tries single characters.
 */
type Atom = { eat: RegExp; /** The server knows letters and digits beyond a to z and 0 to 9. */ wide?: boolean } | { at: "start" | "end" | "edge" | "inside" };
type Node = Atom | { all: Node[] } | { any: Node[] } | { node: Node; min: number; max: number };
type Step = { eat?: RegExp; wide?: boolean; at?: "start" | "end" | "edge" | "inside"; to: Step[] };
/** `test` is missing where the server may read it in a way that isn't known here, and answers nothing for a name where that holds. */
export type Pattern = { test?: (name: string) => boolean | undefined };

class Unknown extends Error {}
class Refused extends Error {}
/** More steps than any rule needs. `(a{99}){99}` would be ten thousand, and `(){999999999}` never ends. */
const most = 1200;

/** The one read last: a whole list of names is tried with it. */
let last: { of: string; is: Pattern | null } | undefined;
/** A pattern as the server reads one. Nothing: it can't be read. */
export function patternOf(s: string): Pattern | null {
  if (last?.of !== s) last = { of: s, is: made(s) };
  return last.is;
}
function made(s: string): Pattern | null {
  // `(?i)` for the whole of it is the server's way to say it, not a browser's.
  const [, flags = "", rest] = /^(?:\(\?([ims]+)\))?([^]*)$/.exec(s)!;
  try {
    // One such sign is two here, and `?` after it would be for its second half.
    if (/[\ud800-\udfff]/.test(rest)) throw new Unknown();
    new RegExp(rest);
    return { test: runs(read(rest, flags), flags.includes("m")) };
  } catch (e) {
    // The server takes some a browser doesn't: `(?P<n>a)`, `(?i-s)a`, `a**`, `^*`, `\b{start}`.
    return e instanceof Unknown || /\(\?[a-z-]|[*+?}^$][*+?{]|\\b[*+?{]/i.test(rest) ? {} : null;
  }
}

function read(s: string, flags: string): Node {
  let i = 0;
  const one = (source: string): Node => ({ eat: new RegExp(`^${source}$`, flags.replace("m", "")), wide: flags.includes("i") || /\\[dDwWsS]/.test(source) });
  const any = (): Node => {
    const of = [all()];
    while (s[i] === "|") i++, of.push(all());
    return of.length > 1 ? { any: of } : of[0];
  };
  const all = (): Node => {
    const of: Node[] = [];
    while (i < s.length && s[i] !== "|" && s[i] !== ")") {
      let node = atom();
      for (let times; (times = /^(?:[*+?]|\{(\d+)(,?)(\d*)\})/.exec(s.slice(i))); ) {
        i += times[0].length;
        if (s[i] === "?") i++;
        const [min, max] = times[1] ? [+times[1], times[3] ? +times[3] : times[2] ? Infinity : +times[1]] : times[0] === "?" ? [0, 1] : [times[0] === "+" ? 1 : 0, Infinity];
        node = { node, min, max };
      }
      of.push(node);
    }
    return { all: of };
  };
  const atom = (): Node => {
    const c = s[i++];
    if (c === "^") return { at: "start" };
    if (c === "$") return { at: "end" };
    if (c === ".") return one(".");
    if (c === "{") throw new Refused();
    if (c === "(") {
      const kind = /^\?(?::|<\w+>)/.exec(s.slice(i));
      if (kind) i += kind[0].length;
      else if (s[i] === "?") throw /^\?<?[=!]/.test(s.slice(i)) ? new Refused() : new Unknown();
      const inside = any();
      i++;
      return inside;
    }
    if (c === "[") {
      const set = /^\^?(?:\\[^]|[^\]\\])+\]/.exec(s.slice(i))?.[0];
      // Sets in sets, and what's left of one, are the server's own.
      // `[^]a]` is one set there, and "anything" and two signs in a browser.
      if (!set || set === "^]" || /(?:^|[^\\])(?:\[|&&|--|~~)|\\[a-zA-Z0-9](?<!\\[dDwWsSntrfv])/.test(set)) throw new Unknown();
      i += set.length;
      return one(`[${set}`);
    }
    if (c === "\\") {
      const e = s[i++];
      if (e === "b" || e === "B") return { at: e === "b" ? "edge" : "inside" };
      // The beginning and the end of a word.
      if (e === "<" || e === ">") throw new Unknown();
      if (/[dDwWsSntrfv\W_]/.test(e)) return one(`\\${e}`);
      throw /[1-9]/.test(e) ? new Refused() : new Unknown();
    }
    return one(c.replace(/[\]}/]/, "\\$&"));
  };
  return any();
}

function runs(node: Node, lines: boolean) {
  let steps = 0;
  const count = () => {
    if (++steps > most) throw new Unknown();
  };
  const step = (s: Step) => (count(), s);
  const lay = (n: Node, next: Step): Step => {
    // Also for what's empty: it may be there a billion times.
    count();
    if ("all" in n) return n.all.reduceRight((to, x) => lay(x, to), next);
    if ("any" in n) return step({ to: n.any.map((x) => lay(x, next)) });
    if (!("node" in n)) return step({ ...n, to: [next] });
    let to = next;
    if (n.max === Infinity) {
      to = step({ to: [next] });
      to.to.unshift(lay(n.node, to));
    } else for (let k = n.min; k < n.max; k++) to = step({ to: [lay(n.node, to), next] });
    for (let k = 0; k < n.min; k++) to = lay(n.node, to);
    return to;
  };
  const end: Step = { to: [] };
  const first = lay(node, end);
  const word = (c: string | undefined) => !!c && /\w/.test(c);
  /** `other`: whether a sign that isn't ASCII is taken where it isn't known if the server takes it. */
  const fits = (name: string, other: boolean) => {
    const foreign = (c: string | undefined) => !!c && c > "\x7f";
    const holds = (at: Step["at"], i: number) => {
      if (at === "start") return !i || (lines && name[i - 1] === "\n");
      if (at === "end") return i === name.length || (lines && name[i] === "\n");
      if (foreign(name[i - 1]) || foreign(name[i])) return other;
      return (word(name[i - 1]) !== word(name[i])) === (at === "edge");
    };
    let on: Step[] = [];
    for (let i = 0; i <= name.length; i++) {
      // It may begin anywhere, unless it says where.
      const seen = new Set<Step>();
      const open = [first, ...on];
      on = [];
      for (let s; (s = open.pop()); ) {
        if (s === end) return true;
        if (seen.has(s)) continue;
        seen.add(s);
        if (s.eat) {
          if (i < name.length && (s.wide && foreign(name[i]) ? other : s.eat.test(name[i]))) on.push(s.to[0]);
        } else if (!s.at || holds(s.at, i)) open.push(...s.to);
      }
    }
    return false;
  };
  return (name: string) => {
    if (!/[^\x00-\x7f]/.test(name)) return fits(name, false);
    // Outside the first 65,536 signs one is two here.
    if (/[\ud800-\udfff]/.test(name)) return undefined;
    return fits(name, true) && (fits(name, false) || undefined);
  };
}
