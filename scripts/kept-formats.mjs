#!/usr/bin/env node
// What roll's databases have stored, or sent between nodes, stays readable by the release before and the one after
// (docs/databases/README.md, "What a release may write"). crates/<crate>/formats/<format>.v<n>.txt|hex is what version n of a
// format looks like. The crates' own tests hold today's code against those files; this holds the files against the ones on main:
//
// - One that is on main is never changed or deleted: stored data of that version is out there.
// - What the code writes is a version that main has a file of already, unless the format is new. So the release before this one
//   reads it: old and new nodes run side by side in every deploy, and a deploy can be taken back.
//
//   node scripts/kept-formats.mjs                    the files as they are here, against where the branch left origin/main
//   node scripts/kept-formats.mjs <base> [<head>]    against that commit; what is in <head> instead of here
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";

const git = (...a) => execFileSync("git", a, { encoding: "utf8", maxBuffer: 1 << 28 });
const [base = git("merge-base", "origin/main", "HEAD").trim(), head] = process.argv.slice(2);
const lines = (s) => s.split("\n").filter(Boolean);
const FILE = /^crates\/([^/]+)\/formats\/(.+)\.v(\d+)\.(?:txt|hex)$/;

/** Path to blob, of every recorded file. */
const kept = (tree) => new Map(lines(git("ls-tree", "-r", tree, "--", "crates")).map((l) => l.split(/[ \t]/)).map(([, , blob, path]) => [path, blob]).filter(([path]) => FILE.test(path)));
const here = () => {
  const paths = lines(git("ls-files", "-co", "--exclude-standard", "--deduplicate", "--", "crates")).filter((p) => FILE.test(p));
  const there = paths.filter((p) => { try { return readFileSync(p), true; } catch { return false; } });
  const blobs = there.length ? lines(git("hash-object", "--no-filters", "--", ...there)) : [];
  return new Map(there.map((p, i) => [p, blobs[i]]));
};
const was = kept(base);
const is = head ? kept(head) : here();
const said = [];

for (const [path, blob] of was) {
  if (is.get(path) !== blob) said.push(`${path} ${is.has(path) ? "is changed" : "is gone"}. It is what a release stored, and never changes: a new version gets a file of its own.`);
}

// `of("state").same(1, …)`, and mysql-engine's `holds("state", 1, …)`: the number is written out in the test.
const formats = (files) => Map.groupBy([...files.keys()].map((p) => p.match(FILE)), ([, crate, name]) => `${crate}/${name}`);
const [before, now] = [formats(was), formats(is)];
const source = (path) => (head ? git("show", `${head}:${path}`) : readFileSync(path, "utf8"));
/** The crate's tests of its files. (Asked first which those are: a `git show` for every source takes seconds.) */
const sources = (crate) => {
  if (!head) return lines(git("ls-files", "-co", "--exclude-standard", "--deduplicate", "--", `crates/${crate}/*.rs`)).filter((p) => existsSync(p));
  try {
    return lines(git("grep", "-l", "kept_formats", head, "--", `crates/${crate}/*.rs`)).map((p) => p.slice(head.length + 1));
  } catch (e) {
    if (e.status === 1) return []; // None has it.
    throw e;
  }
};
const tests = new Map([...new Set([...now.keys()].map((f) => f.split("/")[0]))].map((crate) => [crate, sources(crate).map(source).filter((s) => s.includes("kept_formats")).join("\n")]));
for (const [format, files] of now) {
  const [crate, name] = format.split("/");
  const calls = [...tests.get(crate).matchAll(new RegExp(`"${RegExp.escape?.(name) ?? name}"(?:\\)\\s*\\.(same|once)\\(|\\)\\s*\\.(columns)\\(|, )(\\d*)`, "g"))];
  const writes = calls.filter((c) => c[1] !== "once" && c[3]).map((c) => Number(c[3]));
  if (!calls.length || (!writes.length && !calls.some((c) => c[1] === "once" || c[2]))) {
    said.push(`crates/${crate} has files of "${name}", and no test says which version is written: \`of("${name}").same(<version>, …)\`, with the number written out.`);
  }
  const onMain = before.get(format)?.map((f) => Number(f[3]));
  for (const v of writes) {
    if (onMain && !onMain.includes(v)) said.push(`crates/${crate} writes version ${v} of "${name}", which no release reads yet. First land what reads it, with its file, and write it in a later release.`);
  }
  const numbers = files.map((f) => Number(f[3])).sort((a, b) => a - b);
  if (numbers.some((n, i) => n !== numbers[0] + i)) said.push(`"${name}" of crates/${crate} has versions ${numbers.join(", ")}: one between them is missing.`);
}

if (said.length) {
  console.error(said.map((s) => `kept-formats: ${s}`).join("\n"));
  console.error('Why: docs/databases/README.md, "What a release may write".');
  process.exit(1);
}
console.log(`kept-formats: ${is.size} files, ${was.size} of them on ${base}: all as they were`);
