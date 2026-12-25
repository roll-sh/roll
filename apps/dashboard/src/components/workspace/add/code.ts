import { useEffect, useState } from "react";
import { errorText } from "@/lib/error-text";
import { NoAnswer } from "@/lib/in-time";
import { appsApi, type Plan, type PlanRequest, type Quote, type RootCandidate } from "@/lib/apps-api";
import { codeApi, type Repo } from "@/lib/code-api";
import { trouble, type Trouble } from "../trouble";
import type { Code, Files } from "./items";

/** As they were when the panel was last open, so it opens with them; read again each time. */
let known: Repo[] | undefined;
/** roll's repositories this person can read, the last one worked on first. Nothing while they're read, none where roll code isn't on here. */
export function useRepos(on: boolean) {
  const [repos, setRepos] = useState(known);
  useEffect(() => {
    if (!on) return setRepos([]);
    let live = true;
    codeApi.repos().then(
      (all) => {
        known = [...all].sort((a, b) => b.updated_at - a.updated_at);
        if (live) setRepos(known);
      },
      () => live && setRepos((was) => was ?? []),
    );
    return () => {
      live = false;
    };
  }, [on]);
  return repos;
}

/** What roll read from the code: how it builds, and the folders in it that build on their own. */
export type Read = { plan?: Plan; folders?: readonly RootCandidate[]; wrong?: Trouble & { stays?: true }; /** Reads it again, where that can help. */ again?: () => void };
/** Why roll couldn't read the code, and what to do about it. `stays`: asking again doesn't change it. */
function unread(e: unknown, code: Exclude<Code, { from: "image" }>): Trouble & { stays?: true } {
  const raw = errorText(e);
  const its = code.from === "repo" ? code.repo : code.from === "git" ? code.url.replace(/^https?:\/\//, "") : code.name;
  const exact = trouble(e, "").exact ?? raw;
  if (/^couldn't tell how to build this/.test(raw)) return { says: `roll found nothing in it that it can build. Add a Dockerfile to it, or ${code.from === "folder" ? "choose the folder the app itself is in" : "say under More options which folder the app is in"}.`, exact };
  if (code.from === "repo") {
    const now = /: moved to (\S+)$/.exec(raw)?.[1];
    if (now) return { says: `${its} is called ${now} now. Close this and open it again to find it.`, stays: true };
    if (/: nothing has landed on \S+ yet$/.test(raw)) return { says: `There's no code in ${its} yet. Push some to it first.` };
    if ((e as { status?: number }).status === 404 || /not[ _]found$/.test(raw)) return { says: `roll can't find ${its} any more. It may have been renamed or closed to roll.`, exact };
  }
  if (code.from === "git") {
    const branch = / has no branch (\S+)$/.exec(raw)?.[1];
    if (branch) return { says: `${its} has no branch called ${branch}.` };
    if (/ has no default branch$/.test(raw)) return { says: `There's no code in ${its} yet. Push some to it first.` };
    if (/^source\.url: /.test(raw)) return { says: "roll can only read the https:// link of a Git repository, without a password in it.", exact };
    if (/: HTTP 40[134]\b/.test(raw)) return { says: `roll can't open ${its}. It may be private, renamed or deleted. A private one's login goes under More options.`, exact };
    if (raw.startsWith(code.url)) return { says: `roll couldn't read ${its}. Check that the link opens a Git repository.`, exact };
  }
  // It only reads, so nothing may have gone through.
  if (e instanceof NoAnswer) return { says: `roll didn't answer, so it isn't known yet how ${its} runs.` };
  return trouble(e, `roll couldn't read ${its} just now.`);
}

/** A folder as the plan reads it: every name, and the words of the files that say what it is. It takes 2,000 files and 8 MB at most. */
async function namesOf(files: Files): Promise<Record<string, string>> {
  const out: Record<string, string> = {};
  let left = 4e6;
  const depth = (path: string) => path.split("/").length;
  for (const { path, file } of [...files].sort((a, b) => depth(a.path) - depth(b.path)).slice(0, 2000)) {
    const says = (depth(path) === 1 && !/\.(png|jpe?g|gif|webp|avif|ico|pdf|zip|gz|mp4|woff2?|ttf)$/i.test(path)) || /(^|\/)(package\.json|Dockerfile)$/.test(path);
    const read = says && file.size < 300_000 && file.size < left;
    if (read) left -= file.size;
    out[path] = read ? await file.text() : "";
  }
  return out;
}

const requests = new WeakMap<Files, Promise<Record<string, string>>>();
/** Reads the code of the row that's picked, once it stays picked: a pass over the list asks for nothing. What was read is kept while the panel is open. */
export function useRead(code: Code | undefined, root: string | undefined, kept: Map<string, Read>): Read | undefined {
  const [, heard] = useState(0);
  const [asked, ask] = useState(0);
  const at = root ?? (code?.from === "git" ? code.root : undefined);
  const base = !code || code.from === "image" ? "" : code.from === "repo" ? code.repo : code.from === "git" ? `${code.url}#${code.branch ?? ""}` : "folder:" + code.name;
  const key = base && `${base} ${at ?? ""}`;
  useEffect(() => {
    if (!key || !code || code.from === "image" || kept.has(key)) return;
    let live = true;
    const told = (now: Read) => {
      kept.set(key, { ...kept.get(key), ...now });
      if (live) heard((n) => n + 1);
    };
    const timer = setTimeout(
      () => {
        const where = async (): Promise<PlanRequest> => {
          if (code.from === "repo") return { repo: code.repo };
          if (code.from === "git") return { git: code.url, ...(code.branch && { branch: code.branch }) };
          let names = requests.get(code.files);
          if (!names) requests.set(code.files, (names = namesOf(code.files)));
          return { files: await names };
        };
        kept.set(key, {});
        void where().then((from) => {
          appsApi.plan("files" in from ? from : { ...from, ...(at && { root: at }) }).then(
            (plan) => told({ plan }),
            (e) => told({ wrong: unread(e, code) }),
          );
          // The same whichever of its folders is read.
          if (at === undefined && !("files" in from)) appsApi.roots(from).then((r) => told({ folders: r.roots }), () => told({ folders: [] }));
        });
      },
      code.from === "git" ? 450 : 160,
    );
    return () => {
      live = false;
      clearTimeout(timer);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- the code is its key
  }, [key, asked]);
  const read = kept.get(key);
  const again = () => {
    kept.delete(key);
    ask((n) => n + 1);
  };
  return read && { ...read, folders: kept.get(`${base} `)?.folders ?? read.folders, ...(read.wrong && !read.wrong.stays && { again }) };
}

let priced: Promise<Quote> | undefined;
/** What an app costs with roll's own size: the same for each, so it's asked once. */
export function useQuote(on: boolean) {
  const [quote, setQuote] = useState<Quote>();
  useEffect(() => {
    if (!on) return;
    let live = true;
    priced ??= appsApi.quote({ type: "web" });
    priced.then((q) => live && setQuote(q), () => (priced = undefined));
    return () => {
      live = false;
    };
  }, [on]);
  return quote;
}
