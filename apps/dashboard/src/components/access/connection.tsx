import { HorizonMark } from "@roll/brand";
import { KeyRound } from "lucide-react";
import { useEffect, useState } from "react";
import { accessApi, SUSPENDED_WHY, statusOf, type Approval, type AuditEvent, type Grant, type Preset, type Rule } from "@/lib/access-api";
import { levelOf, LEVELS, rulesOfLevel, type Level } from "@/lib/access-level";
import { rowSaid, wholeRule, type Names, type Said } from "@/lib/access-words";
import { toDo } from "@/lib/reauth";
import { GitHubMark, type Glyph } from "../agents/brand-icons";
import { ClaudeLogo, CursorLogo, GeminiLogo, OpenAILogo } from "../agents/provider-logos";
import { Link } from "../link";
import { btn, ErrorNote, primary } from "../ui";
import { askRevoke } from "./asks";
import { Saying } from "./names";
import { relative } from "./shell";
import { useIsAdmin } from "./use-admin";
import { usePoll } from "./use-access";
import { WaitingRows } from "./waiting-list";

/** What agents call themselves, and their marks. Only a picture: a name is the client's own claim. */
const MARKS: [RegExp, Glyph][] = [
  [/claude/i, ClaudeLogo],
  [/cursor/i, CursorLogo],
  [/codex|chatgpt|openai/i, OpenAILogo],
  [/gemini/i, GeminiLogo],
  [/github/i, GitHubMark],
];

/** A connection's picture: its agent's mark, roll's for its own CLI, the app's own, or a key. */
export function ConnectionTile({ g, className = "size-10" }: { g: Grant; className?: string }) {
  const Mark = MARKS.find(([re]) => re.test(`${g.name} ${g.client?.name ?? ""}`))?.[1];
  return (
    <span aria-hidden className={`grid shrink-0 place-items-center overflow-hidden rounded-[11px] border border-line-2 bg-raised text-fg ${className}`}>
      {Mark ? (
        <Mark className="size-1/2" />
      ) : g.client?.first_party || /^roll\b/i.test(g.name) ? (
        <HorizonMark size={20} />
      ) : g.client?.logo ? (
        <img src={g.client.logo} alt="" className="size-full object-cover" />
      ) : (
        <KeyRound className="size-[42%] text-muted" />
      )}
    </span>
  );
}

const capital = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);

/** What a row of the log says without who did it, for a list that's all one connection's. */
export function didSaid(e: AuditEvent, names: Names): Said {
  const { parts, end } = rowSaid(e, names);
  const [, , ...rest] = parts;
  const second = parts[1];
  const first = typeof second === "string" ? second.trimStart() : "";
  // The verb is a part of its own after the space ("shop", " ", "deleted …").
  if (first) return { parts: [capital(first), ...rest], end };
  const [verb, ...more] = rest;
  return { parts: typeof verb === "string" ? [capital(verb), ...more] : rest, end };
}

/** How much it may do, in a word: a level, or that it has rules of its own. */
export const levelName = (g: Grant) => LEVELS.find((l) => l.id === levelOf(g.rules).level)?.name ?? "Own rules";

/** Whether it's at work: it made a request in the last minute. */
export const isBusy = (g: Grant) => g.last_used_at !== null && Date.now() - g.last_used_at < 60_000 && !g.suspended;

/** What stands in its way, before anything it did; `null` when nothing does. */
export function heldBecause(g: Grant): string | null {
  if (statusOf(g) !== "active") return null;
  if (g.pending) return "Waits for an admin to approve it";
  if (g.client_changed) return "Held: the app changed since you connected it";
  if (g.suspended) return `Paused: ${SUSPENDED_WHY[g.suspended.why]}`;
  if (g.decoy) return g.last_used_at ? "A decoy, and somebody used it" : "A decoy. It never works";
  return null;
}

/** The three levels, the one it has picked, and what that means. A change holds from its next request. */
function LevelPick({ g, presets, refresh, names }: { g: Grant; presets: Preset[]; refresh: () => Promise<unknown>; names: Names }) {
  const { level, besides } = levelOf(g.rules);
  const [want, setWant] = useState<Level | null>(null);
  const [error, setError] = useState<string | null>(null);
  const shown = want ?? level;
  const pick = async (to: Level) => {
    const rules = rulesOfLevel(to, presets);
    if (!rules || to === shown) return;
    setWant(to);
    setError(null);
    try {
      await toDo(`Change what ${g.name} may do`, () => accessApi.update(g.id, { rules }));
      await refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setWant(null);
    }
  };
  const own: Rule[] = shown === null ? besides : want ? [] : besides;
  return (
    <div>
      <div role="radiogroup" aria-label={`What ${g.name} may do`} className="inline-flex max-w-full rounded-[10px] border border-line-2 bg-canvas p-[3px]">
        {LEVELS.map((l) => (
          <button
            key={l.id}
            type="button"
            role="radio"
            aria-checked={l.id === shown}
            disabled={want !== null || g.pending || !rulesOfLevel(l.id, presets)}
            onClick={() => void pick(l.id)}
            className={`rounded-[7px] px-3.5 py-1.5 text-[13px] whitespace-nowrap transition-colors duration-150 max-sm:px-2.5 ${l.id === shown ? "bg-fg/[0.1] text-fg" : "text-muted hover:text-fg"}`}
          >
            {l.name}
          </button>
        ))}
      </div>
      <p className="mt-2.5 text-[13.5px] text-muted">{LEVELS.find((l) => l.id === shown)?.says ?? "It has rules of its own:"}</p>
      {own.map((r) => (
        <p key={JSON.stringify(r)} className="mt-1 text-[13px] text-muted">
          {shown === null ? "" : "Also: "}
          {wholeRule(r, names)}
        </p>
      ))}
      {g.ask_otherwise && shown !== "full" && <p className="mt-1 text-[13px] text-muted">It asks you for anything else.</p>}
      <ErrorNote error={error} />
    </div>
  );
}

/** What waits for a yes from it, answered here. */
export function ConnectionAsks({ asks }: { asks: Approval[] }) {
  if (!asks.length) return null;
  return (
    <div className="rise rounded-[11px] border border-accent/40 bg-accent/[0.07]">
      <WaitingRows requests={asks} secrets={[]} previews={[]} />
    </div>
  );
}

/**
 * A connection opened: what it may do, what it did lately, and the ways out of it. The same in the
 * list and on its own page (`whole`), which has everything else about it underneath.
 */
export function ConnectionBody({ g, presets, names, refresh, whole = false }: { g: Grant; presets: Preset[]; names: Names; refresh: () => Promise<unknown>; whole?: boolean }) {
  const did = usePoll(() => accessApi.audit({ grant: g.id, limit: whole ? 10 : 4 }), 10_000, g.id);
  const admin = useIsAdmin();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const run = async (f: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    try {
      await f();
      await refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  const remove = async () => {
    if (await askRevoke(g)) await run(() => accessApi.revoke(g.id));
  };
  const quiet = "text-[13px] text-muted underline decoration-line-3 underline-offset-[3px] transition-colors hover:text-fg disabled:opacity-50 max-sm:inline-flex max-sm:min-h-10 max-sm:items-center";
  return (
    <div>
      {g.pending && admin && (
        <div className="mb-4 flex gap-2">
          <button onClick={() => void run(() => accessApi.approveToken(g.id))} disabled={busy} className={primary}>
            Approve
          </button>
          <button onClick={() => void run(() => accessApi.denyToken(g.id))} disabled={busy} className={btn}>
            Deny
          </button>
        </div>
      )}
      <div className={whole ? "space-y-8" : "grid gap-x-12 gap-y-6 lg:grid-cols-[minmax(0,20rem)_minmax(0,1fr)]"}>
        <div className="min-w-0">
      {!g.decoy && <LevelPick g={g} presets={presets} refresh={refresh} names={names} />}
      <div className="mt-5 flex flex-wrap items-center gap-x-5 gap-y-1">
        <Link href={`/dashboard/access/audit?grant=${encodeURIComponent(g.id)}`} className={quiet}>
          Everything it did
        </Link>
        {!whole && (
          <Link href={`/dashboard/access/tokens/${encodeURIComponent(g.id)}`} className={quiet}>
            Limits and details
          </Link>
        )}
        {g.suspended && (
          <button onClick={() => void run(() => accessApi.resume(g.id))} disabled={busy} className={quiet}>
            Let it work again
          </button>
        )}
        <button onClick={() => void remove()} disabled={busy} className="text-[13px] text-danger transition-opacity hover:opacity-80 disabled:opacity-50 max-sm:inline-flex max-sm:min-h-10 max-sm:items-center">
          Remove
        </button>
      </div>
      <ErrorNote error={error} />
        </div>
        <div className="min-w-0">
      {did.data && did.data.length > 0 && (
        <ul aria-label="What it did lately" className="space-y-2">
          {did.data.map((e) => (
            <li key={e.id} className="flex items-baseline justify-between gap-4 text-[13.5px] leading-5">
              <span className="min-w-0 text-muted [overflow-wrap:anywhere]">
                <Saying {...didSaid(e, names)} />
              </span>
              <span className="shrink-0 text-[12.5px] text-subtle">{relative(e.at)}</span>
            </li>
          ))}
        </ul>
      )}
      {did.data?.length === 0 && <p className="text-[13px] text-subtle">It hasn&apos;t done anything yet.</p>}
      {did.error && !did.data && <ErrorNote error={did.error} />}
        </div>
      </div>
    </div>
  );
}

/** The levels' rules, from the server, read once a page. */
export function usePresets(): Preset[] {
  const [presets, setPresets] = useState<Preset[]>([]);
  useEffect(() => {
    accessApi.catalog().then((c) => setPresets(c.presets), () => {});
  }, []);
  return presets;
}
