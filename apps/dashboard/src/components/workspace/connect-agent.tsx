import { ArrowUpRight, Check, Copy, KeyRound, Plug, ShieldCheck, Terminal, type LucideIcon } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { accessApi, catalogFor, lifetimeCap, needsProject, presetRules, waitsForAdmin, type Catalog, type Grant, type Me, type Preset } from "@/lib/access-api";
import { ROLL_API } from "@/lib/roll-api";
import { setupPrompt } from "@/lib/setup-prompt";
import { ClaudeLogo, CursorLogo, OpenAILogo } from "../agents/provider-logos";
import { AgentsLayer } from "../agents/ui/layer";
import { Popover, PopoverPopup, PopoverTitle, PopoverTrigger } from "../agents/ui/popover";
import { Link } from "../link";
import { Skeleton } from "../loading";

/** The presets a setup prompt offers, safest reach first asked: ones that need no project picked. */
const OFFERED = ["agent", "read-only"];
const DAYS = [7, 30, 90];
const DAY = 86_400_000;

/** What the prompt has the agent do, as the three stops of one line. */
const STOPS: { Icon: LucideIcon; label: string }[] = [
  { Icon: Terminal, label: "Installs the CLI" },
  { Icon: Plug, label: "Adds roll's MCP" },
  { Icon: ShieldCheck, label: "Checks both" },
];

type Made = { prompt: string; grant: Grant };

/**
 * "Connect an agent", in Home's top bar: one prompt to paste into a coding agent, which then
 * installs the roll CLI, signs it in and adds roll's MCP server to itself (lib/setup-prompt.ts).
 * Copying makes a scoped token for it (what it may do and for how long are chosen here) and puts
 * it in the prompt; the token is in no other place, and gone from here when the popup closes.
 * `prominent`: nothing is connected yet, so this is the bar's first button.
 */
export function ConnectAgent({ prominent }: { prominent: boolean }) {
  const [open, setOpen] = useState(false);
  const [catalog, setCatalog] = useState<Catalog | null>(null);
  const [me, setMe] = useState<Me | null>(null);
  const [preset, setPreset] = useState(OFFERED[0]);
  const [days, setDays] = useState(30);
  const [busy, setBusy] = useState(false);
  const [made, setMade] = useState<Made | null>(null);
  const [copied, setCopied] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const popup = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open || catalog) return;
    let live = true;
    Promise.all([accessApi.catalog(), accessApi.me().catch(() => null)]).then(
      ([c, who]) => {
        if (!live) return;
        setMe(who);
        setCatalog(catalogFor(c, who));
      },
      (e) => live && setError(e instanceof Error ? e.message : String(e)),
    );
    return () => {
      live = false;
    };
  }, [open, catalog]);

  // The token is shown once: closing forgets the prompt that holds it.
  const toggle = (next: boolean) => {
    setOpen(next);
    if (!next) {
      setMade(null);
      setCopied(false);
      setError(null);
    }
  };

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
    <AgentsLayer>
      <Popover open={open} onOpenChange={toggle}>
        <PopoverTrigger
          aria-label="Connect an agent"
          className={`flex h-7 shrink-0 items-center gap-2 rounded-lg pr-1.5 pl-2.5 text-[12px] font-medium transition-[opacity,border-color] duration-150 ${
            prominent ? "bg-fg text-bg hover:opacity-90" : "border border-line-2 bg-raised text-fg inset-shadow-highlight hover:border-line-3"
          }`}
        >
          <span className="max-sm:hidden">Connect an agent</span>
          <AgentStack on={prominent ? "fg" : "raised"} />
        </PopoverTrigger>
        <PopoverPopup ref={popup} align="end" sideOffset={8} className="w-[min(24rem,calc(100vw-1rem))] flex-col overflow-y-auto rounded-xl">
          <div className="px-4 pt-4 pb-3.5">
            <PopoverTitle className="text-[14px] font-semibold tracking-[-0.015em]">Connect an agent</PopoverTitle>
            <p className="mt-1 text-[12.5px] leading-[1.5] text-muted">One prompt for Claude Code, Codex, Cursor or any agent with a terminal. Paste it and the agent does the rest.</p>
            <ol className="mt-3.5 grid grid-cols-3">
              {STOPS.map(({ Icon, label }, i) => (
                <li key={label} className="relative flex flex-col items-center gap-1.5 text-center">
                  {/* The line the three stops sit on, from this stop to the next. */}
                  {i > 0 && <i aria-hidden className="absolute top-4 right-1/2 left-[-50%] h-px bg-line-2" />}
                  <span className="relative grid size-8 place-items-center rounded-lg border border-line-2 bg-raised text-fg inset-shadow-highlight">
                    <Icon className="size-4" strokeWidth={1.5} />
                  </span>
                  <span className="text-[11px] text-muted">{label}</span>
                </li>
              ))}
            </ol>
          </div>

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
          <Link
            href="/dashboard/access"
            onClick={() => toggle(false)}
            className="flex items-center gap-2 border-t border-line px-4 py-2.5 text-[11.5px] text-muted transition-colors duration-150 hover:text-fg"
          >
            <KeyRound className="size-3.5 text-subtle" />
            Tokens, approvals and the audit log
            <ArrowUpRight className="ml-auto size-3.5 text-subtle" />
          </Link>
        </PopoverPopup>
      </Popover>
    </AgentsLayer>
  );
}

/** The agents a prompt is for, as their marks one over the next. */
function AgentStack({ on }: { on: "fg" | "raised" }) {
  // Each chip is parted from the one under it by the button's own colour.
  const chip = on === "fg" ? "border-fg bg-bg text-fg" : "border-raised bg-fg/[0.1] text-fg";
  return (
    <span aria-hidden className="flex items-center pl-1">
      {[ClaudeLogo, OpenAILogo, CursorLogo].map((Logo, i) => (
        <span key={i} className={`-ml-1 grid size-[18px] place-items-center rounded-full border-[1.5px] ${chip}`}>
          <Logo className="size-2.5" />
        </span>
      ))}
    </span>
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
