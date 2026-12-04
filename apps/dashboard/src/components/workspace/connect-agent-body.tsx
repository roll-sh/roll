import { ArrowUpRight, Check, Copy, KeyRound } from "lucide-react";
import { useEffect, useState, type RefObject } from "react";
import { accessApi, catalogFor, lifetimeCap, needsProject, presetRules, waitsForAdmin, type Catalog, type Grant, type Me, type Preset } from "@/lib/access-api";
import { ROLL_API } from "@/lib/roll-api";
import { setupPrompt } from "@/lib/setup-prompt";
import { Link } from "../link";
import { Skeleton } from "../loading";

/** The presets a setup prompt offers, safest reach first asked: ones that need no project picked. */
const OFFERED = ["agent", "read-only"];
const DAYS = [7, 30, 90];
const DAY = 86_400_000;

type Made = { prompt: string; grant: Grant };

/** The catalogue and who's asking, read on the first open and kept while Home is. */
export type Loaded = { catalog: Catalog; me: Me | null };

/**
 * "Connect an agent"'s choices and its prompt (connect-agent.tsx has the button). Its own chunk:
 * the access client loads when the popup first opens, not with Home. Mounted afresh on each open,
 * so a closed popup forgets the prompt and its token.
 */
export function ConnectAgentBody({ popup, loaded, onLoaded }: { popup: RefObject<HTMLDivElement | null>; loaded: Loaded | null; onLoaded: (l: Loaded) => void }) {
  const [preset, setPreset] = useState(OFFERED[0]);
  const [days, setDays] = useState(30);
  const [busy, setBusy] = useState(false);
  const [made, setMade] = useState<Made | null>(null);
  const [copied, setCopied] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const catalog = loaded?.catalog ?? null;
  const me = loaded?.me ?? null;

  useEffect(() => {
    if (loaded) return;
    let live = true;
    Promise.all([accessApi.catalog(), accessApi.me().catch(() => null)]).then(
      ([c, who]) => live && onLoaded({ catalog: catalogFor(c, who), me: who }),
      (e) => live && setError(e instanceof Error ? e.message : String(e)),
    );
    return () => {
      live = false;
    };
  }, [loaded, onLoaded]);

  const presets = (catalog?.presets ?? []).filter((p) => OFFERED.includes(p.id) && !needsProject(p)).sort((a, b) => OFFERED.indexOf(a.id) - OFFERED.indexOf(b.id));
  const chosen: Preset | undefined = presets.find((p) => p.id === preset) ?? presets[0];
  const rules = chosen ? presetRules(chosen) : [];
  // A product's own policy may end tokens sooner than asked (roll secrets' `max_token_days`).
  const cap = catalog ? lifetimeCap(catalog, rules) : null;
  const lasts = cap ? Math.min(days, cap.days) : days;

  /** A choice changed: the prompt made for the old one isn't what's shown any more. */
  const choose = (change: () => void) => {
    change();
    setMade(null);
    setCopied(false);
  };

  const copy = async (text: string) => {
    const ok = await copyText(text, popup.current);
    setCopied(ok);
    if (!ok) setError("Your browser didn't let roll copy. Press Copy again.");
    else setError(null);
  };

  const make = async () => {
    if (!chosen || !catalog) return;
    setBusy(true);
    setError(null);
    try {
      const { grant, token } = await accessApi.create({ name: `agent setup ${new Date().toISOString().slice(0, 10)}`, rules, expires_at: Date.now() + lasts * DAY });
      const prompt = setupPrompt({ origin: window.location.origin, api: catalog.api_url || ROLL_API, token, grant, allows: chosen.description });
      setMade({ prompt, grant });
      await copy(prompt);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      <div className="border-t border-line px-4 py-3.5">
        <h3 className="text-[11px] font-medium text-subtle">What it may do</h3>
        {!catalog ? (
          <div className="mt-2 space-y-2">
            <Skeleton className="h-11 w-full rounded-lg" />
            <Skeleton className="h-11 w-full rounded-lg" />
          </div>
        ) : (
          <div role="radiogroup" aria-label="What it may do" className="mt-2 space-y-1.5">
            {presets.map((p) => {
              const on = p.id === chosen?.id;
              return (
                <button
                  key={p.id}
                  type="button"
                  role="radio"
                  aria-checked={on}
                  onClick={() => choose(() => setPreset(p.id))}
                  className={`flex w-full items-start gap-2.5 rounded-lg border px-2.5 py-2 text-left transition-colors duration-150 ${on ? "border-line-3 bg-fg/[0.05]" : "border-line hover:border-line-2"}`}
                >
                  <i aria-hidden className={`mt-[3px] grid size-3.5 shrink-0 place-items-center rounded-full border ${on ? "border-accent" : "border-line-3"}`}>
                    {on && <i className="size-1.5 rounded-full bg-accent" />}
                  </i>
                  <span className="min-w-0">
                    <span className="block text-[12.5px] font-medium">{p.name}</span>
                    <span className="mt-0.5 block text-[11.5px] leading-[1.45] text-muted">{p.description}</span>
                  </span>
                </button>
              );
            })}
          </div>
        )}
        <div className="mt-3 flex items-center gap-2">
          <span className="text-[11.5px] text-muted">Works for</span>
          <div role="radiogroup" aria-label="Works for" className="ml-auto flex rounded-lg border border-line p-0.5">
            {DAYS.map((d) => (
              <button
                key={d}
                type="button"
                role="radio"
                aria-checked={d === days}
                onClick={() => choose(() => setDays(d))}
                className={`rounded-md px-2 py-0.5 font-mono text-[11px] tabular-nums transition-colors duration-150 ${d === days ? "bg-fg/[0.1] text-fg" : "text-muted hover:text-fg"}`}
              >
                {d} days
              </button>
            ))}
          </div>
        </div>
        {cap && cap.days < days && (
          <p className="mt-2 text-[11px] text-subtle">
            It ends after {cap.days} days: {cap.why}
          </p>
        )}
        {chosen && waitsForAdmin(me, rules, false) && <p className="mt-2 text-[11px] text-subtle">An admin approves your tokens first: the agent can finish setup once one has.</p>}
      </div>

      <div className="border-t border-line px-4 py-3.5">
        {made ? (
          <>
            <div className="flex items-center gap-2 text-[12.5px] font-medium">
              <span className={`grid size-5 place-items-center rounded-full ${copied ? "bg-ok/15 text-ok" : "bg-fg/[0.08] text-muted"}`}>{copied ? <Check className="size-3.5" strokeWidth={2.5} /> : <Copy className="size-3.5" />}</span>
              {copied ? "Copied. Paste it into your agent." : "The prompt is ready."}
              <button type="button" onClick={() => copy(made.prompt)} className="ml-auto rounded-md border border-line-2 px-2 py-0.5 text-[11.5px] font-normal text-muted transition-colors duration-150 hover:border-line-3 hover:text-fg">
                {copied ? "Copy again" : "Copy"}
              </button>
            </div>
            <Link
              href={`/dashboard/access/tokens/${encodeURIComponent(made.grant.id)}`}
              className="group mt-3 flex items-center gap-2 rounded-lg border border-line px-2.5 py-2 text-[11.5px] text-muted transition-colors duration-150 hover:border-line-2"
            >
              <KeyRound className="size-3.5 shrink-0 text-subtle" />
              <span title={made.grant.name} className="min-w-0 truncate text-fg">{made.grant.name}</span>
              {made.grant.hint && <span className="shrink-0 font-mono text-[11px] text-subtle">{made.grant.hint}</span>}
              <span className="ml-auto shrink-0">{made.grant.pending ? "waits for an admin" : made.grant.expires_at ? `until ${until(made.grant.expires_at)}` : "no expiry"}</span>
              <ArrowUpRight className="size-3.5 shrink-0 text-subtle transition-colors group-hover:text-fg" />
            </Link>
            <p className="mt-2.5 text-[11px] leading-[1.5] text-subtle">The token is only in the prompt, and gone from here when this closes. Revoke it on its page whenever you like.</p>
          </>
        ) : (
          <>
            <button
              type="button"
              onClick={make}
              disabled={busy || !chosen}
              className="flex h-8 w-full items-center justify-center gap-2 rounded-lg bg-fg text-[12.5px] font-medium text-bg transition-opacity duration-150 hover:opacity-90 disabled:opacity-40"
            >
              <Copy className="size-3.5" />
              {busy ? <span className="shimmer">Making its token…</span> : "Copy setup prompt"}
            </button>
            <p className="mt-2.5 text-[11px] leading-[1.5] text-subtle">Makes a token with these rights and puts it in the prompt, so the agent needs no browser sign-in. Treat the prompt like a password.</p>
          </>
        )}
        {error && <p className="rise mt-2.5 text-[11.5px] text-danger">{error}</p>}
      </div>
    </>
  );
}

const until = (ms: number) => new Date(ms).toLocaleDateString(undefined, { month: "short", day: "numeric" });

/**
 * Put `text` on the clipboard: the Clipboard API where the page may use it, a selection and
 * `copy` otherwise (a dashboard served over plain http has no Clipboard API). `within`: where the
 * selection's field goes, so focus stays inside an open popup.
 */
async function copyText(text: string, within: HTMLElement | null): Promise<boolean> {
  if (navigator.clipboard && window.isSecureContext) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      // No permission, or the click is too long ago: the selection below may still work.
    }
  }
  const area = document.createElement("textarea");
  area.value = text;
  area.readOnly = true;
  area.style.cssText = "position:fixed;top:0;left:0;opacity:0";
  (within ?? document.body).append(area);
  area.select();
  let ok = false;
  try {
    ok = document.execCommand("copy");
  } catch {
    ok = false;
  }
  area.remove();
  return ok;
}
