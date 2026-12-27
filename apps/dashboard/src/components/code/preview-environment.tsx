import { ArrowUpRight, ExternalLink, Smartphone } from "lucide-react";
import { useState } from "react";
import type { PreviewEnvironment } from "@/lib/code-api";
import type { EngineMissed, PreviewKind } from "@/lib/previews-api";
import { ApiBreaking, Endpoints, PhoneCode, PREVIEW_KIND_ICON, TextAgainst } from "../workspace/preview-parts";
import { FlowResults } from "../workspace/preview-flows";
import { host, money, STATE_LABEL, StateDot } from "../workspace/previews-common";
import { a11yWords, MISSED_WHY, previewsApi, thanMain } from "@/lib/previews-api";
import { errorText } from "../workspace/previews-common";

/**
 * A change's preview environment (roll previews): every service's URL, the data branches, what
 * it costs, and the way to its project's Previews tab. The change page's panel and its aside.
 */
export function PreviewEnvironmentView({ env, compact = false }: { env: PreviewEnvironment; compact?: boolean }) {
  // The service whose link is shown as a QR code, to open on a phone.
  const [phoneFor, setPhoneFor] = useState<string | null>(null);
  return (
    <div className={compact ? "space-y-2" : "space-y-3"}>
      <p className="flex items-center gap-2 text-[12px] text-muted">
        <StateDot state={env.state} />
        {STATE_LABEL[env.state] ?? env.state}
        <span className="font-mono text-[11px] text-subtle">{env.slug}</span>
      </p>
      {env.services.length > 0 && (
        <ul className="space-y-1">
          {env.services.map((s) => (
            <li key={s.name} className="text-[12px]">
              <div className="flex min-w-0 items-center gap-2">
                <StateDot state={s.state} />
                <span className="shrink-0 text-muted">{s.name}</span>
                <a href={s.url} target="_blank" rel="noreferrer" className="flex min-h-6 min-w-0 items-center gap-1 font-mono text-[12px] text-accent hover:underline">
                  <span className="truncate">{host(s.url)}</span>
                  <ExternalLink className="size-3.5 shrink-0" />
                </a>
                {env.id && (
                  <button
                    type="button"
                    onClick={() => setPhoneFor((x) => (x === s.name ? null : s.name))}
                    aria-pressed={phoneFor === s.name}
                    aria-label={`Open ${s.name} on a phone`}
                    title="Open it on a phone: scan the code"
                    className="ml-auto inline-flex size-6 shrink-0 items-center justify-center text-muted hover:text-fg aria-pressed:text-fg max-sm:hidden"
                  >
                    <Smartphone className="size-3.5" strokeWidth={1.5} />
                  </button>
                )}
              </div>
              {env.id && phoneFor === s.name && <PhoneCode id={env.id} service={s.name} />}
            </li>
          ))}
        </ul>
      )}
      {env.resources.length > 0 && (
        <ul className="space-y-1 text-[12px] text-subtle" aria-label="Data branches">
          {env.resources.map((r) => {
            const Icon = PREVIEW_KIND_ICON[r.kind as PreviewKind];
            return (
              <li key={`${r.kind}:${r.parent}`} className="flex min-w-0 items-center gap-2">
                {Icon && <Icon className="size-3.5 shrink-0" strokeWidth={1.5} />}
                <span className="truncate font-mono text-[11.5px]">{r.parent}</span>
                <span>→</span>
                <span className="truncate font-mono text-[11.5px] text-muted">{r.ref ?? "branching…"}</span>
                {r.data === "real" && (
                  <span className="shrink-0 text-soft" title="Its branch holds the parent's data as it is: the preview's code reads it unmasked">
                    unmasked
                  </span>
                )}
              </li>
            );
          })}
        </ul>
      )}
      <p className="font-mono text-[11px] text-subtle tabular-nums">
        {money(env.sleeping_usd_month)}/mo asleep · {money(env.active_usd_hour)}/h active
      </p>
      {!!env.served_secrets?.length && <Served secrets={env.served_secrets} />}
      {(env.page_health || env.page_links || env.page_a11y) && <EnvChecks env={env} />}
      {env.page_health && (env.page_health.errors > 0 || env.page_health.failed > 0) && (
        <p className="break-words text-[12px] text-danger">
          While its first page loaded: {[env.page_health.errors > 0 ? `${env.page_health.errors} ${env.page_health.errors === 1 ? "error" : "errors"}` : "", env.page_health.failed > 0 ? `${env.page_health.failed} failed ${env.page_health.failed === 1 ? "request" : "requests"}` : ""].filter(Boolean).join(", ")}
          {env.page_health.first_error ? ` (${env.page_health.first_error})` : ""}
          {env.base_change?.errors_added != null && `; ${env.base_change.errors_added === 0 ? "none" : env.base_change.errors_added} new against ${env.base_change.branch}`}
        </p>
      )}
      {env.page_links && env.page_links.broken.length > 0 && (
        <p className="break-words text-[12px] text-danger">
          {env.page_links.broken.length} broken {env.page_links.broken.length === 1 ? "link" : "links"}:{" "}
          <span className="font-mono text-[11.5px]">{env.page_links.broken.map((b) => `${b.path} ${b.status || "no answer"}`).join(", ")}</span>
          {env.base_change?.links_added != null && ` (${env.base_change.links_added === 0 ? "none" : env.base_change.links_added} new against ${env.base_change.branch})`}
        </p>
      )}
      {!!env.page_a11y?.seo?.length && (
        <p className="text-[12px] text-muted">
          SEO: {env.page_a11y.seo.join(", ")}
          {env.base_change?.seo_added != null && ` (${env.base_change.seo_added === 0 ? "none" : env.base_change.seo_added} new against ${env.base_change.branch})`}
        </p>
      )}
      {env.page_a11y && a11yWords(env.page_a11y).length > 0 && (
        <p className="text-[12px] text-muted">
          Accessibility: {a11yWords(env.page_a11y).join(", ")}
          {env.base_change?.a11y_added != null && ` (${env.base_change.a11y_added === 0 ? "none" : env.base_change.a11y_added} new against ${env.base_change.branch})`}
        </p>
      )}
      {env.page_speed && (
        <p className="font-mono text-[11px] text-subtle tabular-nums">
          load {env.page_speed.load_ms < 1000 ? `${env.page_speed.load_ms} ms` : `${(env.page_speed.load_ms / 1000).toFixed(1)} s`}
          {env.page_speed.before_load_ms != null && env.page_speed.before_load_ms !== env.page_speed.load_ms
            ? ` (${env.page_speed.load_ms > env.page_speed.before_load_ms ? "+" : "−"}${Math.abs(env.page_speed.load_ms - env.page_speed.before_load_ms)} ms since the push before)`
            : ""}
          {env.base_change && thanMain(env.page_speed.load_ms, env.base_change.load_ms, env.base_change.branch) ? ` · ${thanMain(env.page_speed.load_ms, env.base_change.load_ms, env.base_change.branch)}` : ""}
        </p>
      )}
      {env.page_speed && (env.page_speed.lcp_ms != null || env.page_speed.cls != null) && (
        <p className="font-mono text-[11px] text-subtle tabular-nums" title="Core Web Vitals">
          {[
            env.page_speed.lcp_ms != null ? `LCP ${env.page_speed.lcp_ms < 1000 ? `${env.page_speed.lcp_ms} ms` : `${(env.page_speed.lcp_ms / 1000).toFixed(1)} s`}` : "",
            env.page_speed.lcp_ms != null && env.base_change ? thanMain(env.page_speed.lcp_ms, env.base_change.lcp_ms, env.base_change.branch) : "",
            env.page_speed.cls != null ? `CLS ${env.page_speed.cls.toFixed(2)}` : "",
          ]
            .filter(Boolean)
            .join(" · ")}
        </p>
      )}
      {env.visual_change && (
        <p className="text-[12px] text-muted">
          {env.visual_change.percent > 0
            ? `The page changed ${Math.max(env.visual_change.percent, 0.1).toFixed(1)}% since ${env.visual_change.since.replace(/^cs_/, "").slice(0, 10)}.`
            : `The page looks the same as at ${env.visual_change.since.replace(/^cs_/, "").slice(0, 10)}.`}
        </p>
      )}
      {env.base_change && (
        <p className="text-[12px] text-muted">
          {env.base_change.percent > 0 ? `Differs ${Math.max(env.base_change.percent, 0.1).toFixed(1)}% from ${env.base_change.branch}.` : `Looks the same as ${env.base_change.branch}.`}
        </p>
      )}
      {env.base_change?.text && <TextAgainst diff={env.base_change.text} branch={env.base_change.branch} />}
      {env.base_change?.api && <TextAgainst diff={env.base_change.api} branch={env.base_change.branch} what="api" />}
      {env.base_change?.api_breaking && <ApiBreaking items={env.base_change.api_breaking} />}
      {env.base_change?.api_unread && <p className="text-[12px] text-danger">Its OpenAPI document couldn't be read: its API isn't compared with {env.base_change.branch}'s.</p>}
      {env.base_change?.endpoints && <Endpoints items={env.base_change.endpoints} branch={env.base_change.branch} />}
      {!!env.new_errors?.total && (
        <p className="break-words text-[12px] text-danger">
          {env.new_errors.total} {env.new_errors.total === 1 ? "error" : "errors"} that {env.new_errors.branch}'s preview doesn't have:{" "}
          <span className="font-mono text-[11.5px]">{env.new_errors.errors.map((x) => (x.title ? `${x.title} (${x.service})` : x.service)).join("; ")}</span>
        </p>
      )}
      {!!env.slower_routes?.routes.length && (
        <p className="break-words text-[12px] text-muted">
          {env.slower_routes.routes.length} {env.slower_routes.routes.length === 1 ? "route" : "routes"} slower than on {env.slower_routes.branch}'s preview:{" "}
          <span className="font-mono text-[11.5px] tabular-nums">{env.slower_routes.routes.map((r) => `${r.name} ${r.p50_ms} ms${r.main_p50_ms ? `, main ${r.main_p50_ms} ms` : ""}${r.budget_ms ? `, budget ${r.budget_ms} ms` : ""}${r.grew ? ` (${r.grew[0]} +${r.grew[1] - r.grew[2]} ms)` : ""}`).join("; ")}</span>
        </p>
      )}
      {env.visual_review && env.visual_review.state !== "unchanged" && <VisualReview previewId={env.id} review={env.visual_review} />}
      {env.visual_review && (env.visual_review.flows || env.visual_review.engines_missed) && (
        <FlowResults
          flows={(env.visual_review.flows ?? []).map((f) => ({ ...f, quarantined: f.quarantined ? { flaky: f.quarantined[0], runs: f.quarantined[1] } : null }))}
          branch={env.visual_review.branch}
          missed={(env.visual_review.engines_missed ?? []).filter((m): m is EngineMissed => m.why in MISSED_WHY)}
        />
      )}
      {env.release_ms != null && (
        <p className="font-mono text-[11px] text-subtle tabular-nums" title="The project's release (migrations), run on the preview's data">
          release {env.release_ms < 1000 ? `${env.release_ms} ms` : `${(env.release_ms / 1000).toFixed(1)} s`}
          {env.release_before_ms != null && thanMain(env.release_ms, env.release_before_ms, "the push before") ? ` · ${thanMain(env.release_ms, env.release_before_ms, "the push before")}` : ""}
        </p>
      )}
      {env.schema_risks && env.schema_risks.length > 0 && (
        <ul className="space-y-0.5 rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-1.5 text-[12px] text-danger" aria-label="Migration risks">
          {env.schema_risks.map((r, i) => (
            <li key={i} className="break-words">
              {r}
            </li>
          ))}
        </ul>
      )}
      {env.schema_changes && env.schema_changes.length > 0 && (
        <details className="text-[12px]">
          <summary className="cursor-pointer text-muted hover:text-fg">Schema changes ({env.schema_changes.length})</summary>
          <pre className="mt-1 max-h-48 overflow-auto rounded-lg border border-line-2 px-2.5 py-1.5 font-mono text-[11px] leading-relaxed whitespace-pre-wrap [overflow-wrap:anywhere]">
            {env.schema_changes.map((l, i) => (
              <div key={i} className={l.startsWith("- ") ? "text-danger" : l.startsWith("+ ") ? "text-fg" : "text-subtle"}>
                {l}
              </div>
            ))}
          </pre>
        </details>
      )}
      {env.expires_at != null && (
        <p className="text-[12px] text-muted">
          It goes {new Date(env.expires_at).toLocaleString(undefined, { weekday: "short", hour: "numeric", minute: "2-digit" })}; keep it from Previews.
        </p>
      )}
      {env.dashboard_url && (
        <a href={env.dashboard_url} className="inline-flex min-h-6 items-center gap-1 text-[12px] text-muted hover:text-fg">
          Open in Previews <ArrowUpRight className="size-3.5" strokeWidth={1.5} />
        </a>
      )}
    </div>
  );
}

/** The secret values its pages serve: which and where for whoever may know, how many for the rest. */
function Served({ secrets }: { secrets: NonNullable<PreviewEnvironment["served_secrets"]> }) {
  const one = secrets.length === 1;
  const said = `It serves ${one ? "1 secret value" : `${secrets.length} secret values`}`;
  if (secrets.some((s) => !s.key)) return <p className="text-[12px] text-danger">{said}. People who can write to the repository see which.</p>;
  return (
    <p className="break-words text-[12px] text-danger">
      {said}: <span className="font-mono text-[11.5px]">{secrets.map((s) => `${s.key} in ${s.path}`).join(", ")}</span>. Anyone who opens the preview can read {one ? "it" : "them"}.
    </p>
  );
}

/** The first page's checks in one line: how many problems, how many new against main. */
function EnvChecks({ env }: { env: PreviewEnvironment }) {
  const problems =
    (env.page_health?.errors ?? 0) + (env.page_health?.failed ?? 0) + (env.page_links?.broken.length ?? 0) + (env.page_a11y ? a11yWords(env.page_a11y).length : 0) + (env.page_a11y?.seo?.length ?? 0);
  const b = env.base_change;
  const parts = b ? [b.errors_added, b.links_added, b.a11y_added, b.seo_added].filter((n): n is number => n != null) : [];
  const added = parts.length ? parts.reduce((x, y) => x + y, 0) : null;
  return (
    <p className={`text-[12px] ${problems > 0 ? "text-soft" : "text-subtle"}`}>
      Checks: {problems === 0 ? "nothing found" : `${problems} ${problems === 1 ? "problem" : "problems"}`}
      {problems > 0 && added != null && b ? ` · ${added === 0 ? "none" : added} new against ${b.branch}` : ""}
    </p>
  );
}

/** The change's visual review (`roll/visual`): who accepted it, or the way to. */
function VisualReview({ previewId, review }: { previewId: string; review: NonNullable<PreviewEnvironment["visual_review"]> }) {
  const [by, setBy] = useState<string | null>(review.state === "accepted" ? (review.by ?? "someone") : null);
  if (by) return <p className="text-[12px] text-subtle">Its look was accepted by {by} at this push.</p>;
  return (
    <div className="flex flex-wrap items-center gap-2 text-[12px]">
      <span className="text-soft">
        {review.pages?.some((p) => p.failed && !p.by)
          ? `A flow failed where ${review.branch}'s doesn't: to review${review.required ? " before it lands" : ""}.`
          : `A visual change to review${review.required ? " before it lands" : ""}: ${Math.max(review.percent, 0.1).toFixed(1)}% unlike ${review.branch}.`}
      </span>
      <AcceptVisual previewId={previewId} review={review} onAccepted={setBy} />
    </div>
  );
}

/** Accept a change's visual change as it was looked at (its screenshot's head): the panel's and
 * the "Before it can land" blocker's button. A newer screenshot, or the change's own author, is
 * refused and says so. */
export function AcceptVisual({ previewId, review, onAccepted }: { previewId: string; review: NonNullable<PreviewEnvironment["visual_review"]>; onAccepted?: (by: string) => void }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState(false);
  if (done && !onAccepted) return <span className="text-[12px] text-subtle">Accepted.</span>;
  return (
    <span className="inline-flex flex-wrap items-center gap-2">
      <button
        type="button"
        disabled={busy}
        onClick={async () => {
          setBusy(true);
          setError(null);
          try {
            const p = await previewsApi.acceptVisual(previewId, review.head);
            setDone(true);
            onAccepted?.(p.visual_review?.by ?? "you");
          } catch (e) {
            setError(errorText(e));
          } finally {
            setBusy(false);
          }
        }}
        className="h-6 rounded-md border border-line-2 px-2 text-[11.5px] text-fg hover:bg-fg/[0.05] disabled:opacity-40"
      >
        {busy ? "Accepting…" : "Accept"}
      </button>
      {error && <span className="text-[11.5px] text-danger">{error}</span>}
    </span>
  );
}

/** What the project's teardown said when it failed as a change's preview went. */
export function TeardownFailed({ said }: { said: string }) {
  return (
    <div className="space-y-1 text-[12px]">
      <p className="text-danger">The preview was deleted, but its teardown failed.</p>
      <pre className="max-h-48 overflow-auto rounded-lg border border-line-2 px-2.5 py-1.5 font-mono text-[11px] leading-relaxed whitespace-pre-wrap text-muted [overflow-wrap:anywhere]">{said}</pre>
    </div>
  );
}
