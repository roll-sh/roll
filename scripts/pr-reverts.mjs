#!/usr/bin/env node
// Which lines a pull request deletes that other pull requests landed lately: the sign of a merge
// of main that kept the branch's older copies (#1690 on 2026-12-03 carried 214 such lines in 28
// dashboard files, which tests can't see: the older code still builds). Run it before a land.
//
//   node scripts/pr-reverts.mjs                 every open pull request
//   node scripts/pr-reverts.mjs 1690 1702       these
//   node scripts/pr-reverts.mjs --head <sha>    a commit, against origin/main
//   --days N (3)   how recent a landing counts   --paths apps/dashboard,docs   only these
//   ALL=1          every file it finds, not the first 12
//
// Two readings, against the merge base with origin/main:
// - A file the pull request leaves byte for byte as an older main had it (some commit of the last
//   N days, before the merge base) undoes everything main changed in it since: that's the merge
//   that kept older copies, or a revert. Exits 1 when there's one.
// - Each deleted line, blamed: a line another pull request landed in the last N days is counted
//   against it. Editing someone's new line on purpose counts too, so this one only informs.
import { execFileSync } from "node:child_process";

// A failure to read (no network, no gh) is exit 2, never mistaken for a finding.
process.on("uncaughtException", (e) => {
  console.error(`pr-reverts: ${e.message.split("\n")[0]}`);
  process.exit(2);
});

const args = process.argv.slice(2);
const opt = (name, d) => {
  const i = args.indexOf(`--${name}`);
  return i < 0 ? d : args.splice(i, 2)[1];
};
const days = Number(opt("days", "3"));
const paths = opt("paths", "").split(",").filter(Boolean);
const head = opt("head", "");
const git = (...a) => execFileSync("git", a, { encoding: "utf8", maxBuffer: 1 << 28, stdio: ["ignore", "pipe", "pipe"] });
const gh = (...a) => execFileSync("gh", a, { encoding: "utf8" });

git("fetch", "-q", "origin", "main");
const targets = head ? [{ n: null, ref: head }] : (args.length ? args : JSON.parse(gh("pr", "list", "--state", "open", "--limit", "200", "--json", "number")).map((p) => String(p.number))).map((n) => ({ n: Number(n), ref: null }));

const since = Date.now() / 1000 - days * 86400;
const commits = new Map(); // sha -> { time, pr }
function landed(sha) {
  if (!commits.has(sha)) {
    const [time, subject] = git("show", "-s", "--format=%ct%x00%s", sha).trim().split("\0");
    commits.set(sha, { time: Number(time), pr: Number(subject.match(/\(#(\d+)\)$/)?.[1] ?? 0) || null });
  }
  return commits.get(sha);
}

let found = 0;
for (const t of targets) {
  let ref = t.ref;
  if (!ref) {
    try {
      git("fetch", "-q", "origin", `pull/${t.n}/head`);
      ref = git("rev-parse", "FETCH_HEAD").trim();
    } catch {
      throw new Error(`#${t.n}: can't fetch its head`);
    }
  }
  const base = git("merge-base", "origin/main", ref).trim();
  // Deleted ranges per file, on the base's side.
  const diff = git("diff", "-U0", "--no-color", "--no-renames", base, ref, "--", ...paths);
  // Renames (old path → new path): a moved file isn't a deleted one.
  const moves = new Map(
    git("diff", "--name-status", "-M", "--diff-filter=R", base, ref, "--", ...paths)
      .split("\n")
      .filter(Boolean)
      .map((l) => l.split("\t"))
      .map(([, from, to]) => [from, to]),
  );
  const ranges = new Map();
  let file = null;
  let header = false; // between `diff --git` and its first hunk: a deleted line can start with "--" too
  for (const line of diff.split("\n")) {
    if (line.startsWith("diff --git ")) header = true;
    else if (line.startsWith("@@")) header = false;
    if (header && line.startsWith("--- ")) file = line === "--- /dev/null" ? null : line.slice(6);
    const m = line.match(/^@@ -(\d+)(?:,(\d+))? \+/);
    if (m && file && m[2] !== "0") (ranges.get(file) ?? ranges.set(file, []).get(file)).push([Number(m[1]), Number(m[1]) + Number(m[2] ?? 1) - 1]);
  }
  // Files left as an older main had them.
  const older = [];
  for (const f of ranges.keys()) {
    let blob;
    try {
      blob = git("rev-parse", `${ref}:${f}`).trim();
    } catch {
      // Moved by the pull request (a renamed directory): what moved is checked like any other file.
      const to = moves.get(f);
      if (to) {
        if (git("rev-parse", `${ref}:${to}`).trim() === git("rev-parse", `${base}:${f}`).trim()) continue;
        const stale = git("rev-list", `--since=${days} days ago`, "--max-count=60", base, "--", f).split("\n").filter(Boolean).slice(1).find((c) => {
          try {
            return git("rev-parse", `${c}:${f}`).trim() === git("rev-parse", `${ref}:${to}`).trim();
          } catch {
            return false;
          }
        });
        if (stale) older.push(`${f}, moved to ${to}, is as main had it at ${stale.slice(0, 10)}`);
        continue;
      }
      // Deleted by the pull request: someone else's new file?
      const added = git("log", "--diff-filter=A", `--since=${days} days ago`, "--format=%s", base, "--", f).split("\n").filter(Boolean).map((s) => Number(s.match(/\(#(\d+)\)$/)?.[1] ?? 0)).find((n) => n && n !== t.n);
      if (added) older.push(`${f}, which #${added} added, is deleted`);
      continue;
    }
    if (blob === git("rev-parse", `${base}:${f}`).trim()) continue;
    for (const c of git("rev-list", `--since=${days} days ago`, "--max-count=60", base, "--", f).split("\n").filter(Boolean).slice(1)) {
      let then;
      try {
        then = git("rev-parse", `${c}:${f}`).trim();
      } catch {
        continue;
      }
      if (then === blob) {
        const after = git("log", "--format=%s", `${c}..${base}`, "--", f).split("\n").filter(Boolean).map((s) => s.match(/\(#(\d+)\)$/)?.[1]).filter(Boolean);
        older.push(`${f} is as main had it at ${c.slice(0, 10)}: it undoes ${after.length ? after.map((n) => `#${n}`).join(", ") : "main's later changes"}`);
        break;
      }
    }
  }
  const by = new Map(); // pr -> { lines, files }
  for (const [f, rs] of ranges) {
    const out = git("blame", "--porcelain", ...rs.flatMap(([a, b]) => ["-L", `${a},${b}`]), base, "--", f);
    for (const l of out.split("\n")) {
      const sha = l.match(/^([0-9a-f]{40}) \d+ \d+/)?.[1];
      if (!sha) continue;
      const c = landed(sha);
      if (c.time < since || !c.pr || c.pr === t.n) continue;
      const e = by.get(c.pr) ?? by.set(c.pr, { lines: 0, files: new Set() }).get(c.pr);
      e.lines++;
      e.files.add(f);
    }
  }
  const name = t.n ? `#${t.n}` : ref.slice(0, 10);
  if (older.length) {
    found++;
    console.log(`${name} undoes main in ${older.length} file${older.length === 1 ? "" : "s"} (left as an older main had ${older.length === 1 ? "it" : "them"}, or someone's new file deleted):`);
    for (const o of (process.env.ALL ? older : older.slice(0, 12))) console.log(`  ${o}`);
    if (!process.env.ALL && older.length > 12) console.log(`  … and ${older.length - 12} more`);
  }
  if (!by.size) continue;
  const total = [...by.values()].reduce((s, e) => s + e.lines, 0);
  console.log(`${name} deletes ${total} lines that other pull requests landed in the last ${days} days:`);
  for (const [pr, e] of [...by].sort((a, b) => b[1].lines - a[1].lines)) {
    const fs = [...e.files];
    console.log(`  #${pr}: ${e.lines} lines in ${fs.length} file${fs.length === 1 ? "" : "s"} (${fs.slice(0, 4).join(", ")}${fs.length > 4 ? ", …" : ""})`);
  }
}
process.exit(found ? 1 : 0);
