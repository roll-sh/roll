const LANGUAGE = /^(arabic|armenian|basque|bengali|brazilian|bulgarian|catalan|cjk|czech|danish|dutch|english|estonian|finnish|french|galician|german|greek|hindi|hungarian|indonesian|irish|italian|latvian|lithuanian|norwegian|persian|portuguese|romanian|russian|serbian|sorani|spanish|swedish|thai|turkish)$/;
const name = (s: string) => s.replace(/^./, (c) => c.toUpperCase());
/** How a text is split, by the analyzers people use. One of their own is called by its name. */
function split(by: string) {
  if (LANGUAGE.test(by)) return by === "cjk" ? "finds Chinese, Japanese and Korean" : `finds other forms of a word in ${name(by)}`;
  const known: Record<string, string> = { standard: "split into words", default: "split into words", simple: "split into words, without numbers", whitespace: "split at spaces only", keyword: "kept in one piece", stop: "split into words, without the most common English ones" };
  return known[by] ?? `split into words with ${by}`;
}
/** How many decimals a scale keeps, when it's a power of ten. */
const decimals = (scale: number) => {
  const n = Math.log10(scale);
  return Number.isInteger(n) && n >= 0 ? n : undefined;
};

const WORDS: readonly (readonly [RegExp, (...found: string[]) => string])[] = [
  [/^analyzer (.+)$/, split],
  [/^search analyzer (.+)$/, (by) => `splits searches with ${by}`],
  [/^normalizer (.+)$/, (by) => (by === "lowercase" ? "upper and lower case are the same" : `evened out by ${by}`)],
  [/^ignore above (\d+)$/, (n) => `longer than ${n} characters isn't kept for this`],
  [/^scaling factor (.+)$/, (n) => {
    const d = decimals(Number(n));
    return d === undefined ? `kept in steps of 1/${n}` : d ? `kept to ${d} ${d === 1 ? "decimal" : "decimals"}` : "kept without decimals";
  }],
  [/^format (.+)$/, (f) => `written as ${f.split("||").join(" or ")}`],
  [/^→ (.+)$/, (to) => `another name for ${to}`],
  [/^= (.+)$/, (v) => `always ${v}`],
  [/^copied to (.+)$/, (to) => `also found through ${to}`],
  [/^not indexed$/, () => "can't be searched"],
  [/^no doc values$/, () => "can't be put in order or counted"],
  [/^stored$/, () => "also kept by itself"],
  [/^not parsed$/, () => "kept, and never looked into"],
  [/^script$/, () => "by a script"],
  [/^dynamic (.+)$/, (how) => dynamic(how)],
  [/^(\d+) dims$/, (n) => `${n} numbers`],
  [/^(\S+) elements$/, (type) => `each a ${type}`],
  [/^(cosine|cosinesimil)$/, () => "compared by angle"],
  [/^(l2_norm|l2)$/, () => "compared by distance"],
  [/^(dot_product|innerproduct|max_inner_product)$/, () => "compared by dot product"],
  [/^inference (.+)$/, (by) => (by === "(default endpoint)" ? "its meaning, from the cluster's own model" : `its meaning, from ${by}`)],
  [/^search inference (.+)$/, (by) => `searched with ${by}`],
];
const dynamic = (how: string) => (how === "strict" ? "a document with a field it doesn't know is refused" : how === "runtime" ? "new fields are worked out while searching" : "new fields are kept, and can't be searched");
/** What a field's settings do, in words. One without any stays as the engine calls it. */
export function inWords(note: string): string {
  for (const [is, says] of WORDS) {
    const found = is.exec(note);
    if (found) return says(...found.slice(1));
  }
  return note;
}

/** The same of what holds for the whole index. */
export function indexInWords(note: string): string {
  const how = /^dynamic: (.+)$/.exec(note);
  if (how) return name(dynamic(how[1]));
  const rules = /^(\d+) dynamic templates?$/.exec(note);
  if (rules) return `${rules[1]} ${rules[1] === "1" ? "rule says" : "rules say"} what a new field becomes`;
  const known: Record<string, string> = {
    "_source: synthetic": "Documents aren't kept as they were written, but put together again from their fields",
    "_source: disabled": "Documents aren't kept, only what finds them",
    "subobjects: false": "A dot in a name is only a dot, not a field in a field",
  };
  return known[note] ?? note;
}
