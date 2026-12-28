import { ChevronDown, ChevronRight, Plus, RotateCw, Trash2 } from "lucide-react";
import { useEffect, useLayoutEffect, useState } from "react";
import { codeApi, type CodeInfo, type Repo, type ReviewApp, type ReviewAppSecrets } from "@/lib/code-api";
import { canWrite } from "@/lib/queue";
import { btn, Confirm, CopyButton, ErrorNote, input, panel, Panel, primary, useCopy } from "../ui";
import { Portrait } from "../repo/avatar";
import { BillingUsage, PricingPanel, ProviderCard } from "./billing";
import { OwnerRunners } from "./ci-runners";
import { CiUsagePanel } from "./ci-tab";
import { AccessTokens, ConnectAgent } from "./connect-agent";
import { DeliveryLog } from "./deliveries";
import { GithubActions } from "./github-actions";
import { GithubConnection } from "./github-connection";
import { HostConnections } from "./host-connections";
import { Field, useAction, type Run } from "./shared";

const EVENTS: { value: string; hint: string }[] = [
  { value: "change.opened", hint: "a pull request is opened" },
  { value: "change.revised", hint: "a pull request gets a new revision" },
  { value: "thread.comment", hint: "someone comments in a thread" },
  { value: "review.requested", hint: "a review is requested from the app (always sent to required apps)" },
];
const DEFAULT_EVENTS = ["change.opened", "change.revised", "thread.comment"];

/**
 * What an owner's managers set, on the owner's own page (`/owner?tab=settings`): host
 * connections, agents and access tokens, CI runners, review apps, billing and the reviewer's
 * provider. `#ci-runners`, `#review-apps` and `#billing` link straight to their panels.
 */
export function OwnerPanels({
  owner,
  repos,
  info,
  onChanged,
  manages,
  onActions,
}: {
  owner: string;
  repos: Repo[];
  info: CodeInfo;
  onChanged: () => Promise<unknown>;
  /** The viewer manages it by another way than its own caller (an org's owner or admin). */
  manages?: boolean;
  /** Whether there's a GitHub Actions panel (`#github-actions`), once it's known. */
  onActions?: (shown: boolean) => void;
}) {
  const [tokensTick, setTokensTick] = useState(0);
  const { busy, error, run } = useAction(onChanged);
  const manage = manages || canWrite(info, { owner });
  return (
    <div className="space-y-4">
      <ErrorNote error={error} />
      <GithubConnection owner={owner} />
      {manage && <HostConnections owner={owner} repos={repos} onMade={() => void onChanged()} />}
      <ConnectAgent owner={owner} info={info} manage={manage} onTokensChanged={() => setTokensTick((n) => n + 1)} />
      {manage && <AccessTokens owner={owner} reload={tokensTick} />}
      {manage && <GithubActions owner={owner} repos={repos} onAvailable={onActions} />}
      {manage && <OwnerRunners owner={owner} />}
      <div id="review-apps" className="scroll-mt-36">
        <ReviewApps owner={owner} repos={repos} manage={manage} busy={busy} run={run} />
      </div>
      {manage && (
        <div id="billing" className="scroll-mt-36 space-y-4">
          <BillingUsage owner={owner} busy={busy} run={run} />
          <CiUsagePanel owner={owner} />
          <ProviderCard owner={owner} busy={busy} run={run} />
        </div>
      )}
      <PricingPanel />
    </div>
  );
}

/** The token and secret, shown once, with copy. */
function SecretsOnce({ title, secrets, onDone }: { title: string; secrets: ReviewAppSecrets; onDone: () => void }) {
  const { copied, copy } = useCopy();
  return (
    <div className="rise space-y-3 rounded-lg border border-accent/40 bg-accent/5 p-4">
      <p className="text-[13px]">{title}</p>
      <p className="text-[12px] text-muted">
        Shown once. The app sends the token as <span className="font-mono">Authorization: Bearer</span> and checks{" "}
        <span className="font-mono">X-Roll-Signature-256</span> with the secret.
      </p>
      {(
        [
          ["token", secrets.token],
          ["secret", secrets.secret],
        ] as const
      ).map(([k, v]) => (
        <div key={k} className="flex items-center gap-2">
          <span className="w-12 shrink-0 text-[11px] text-subtle">{k}</span>
          <code className="min-w-0 flex-1 break-all rounded-lg border border-line bg-bg px-2.5 py-1.5 font-mono text-[11px]">{v}</code>
          <CopyButton id={k} text={v} copied={copied} onCopy={copy} />
        </div>
      ))}
      <button type="button" onClick={onDone} className={btn}>
        I&apos;ve saved them
      </button>
    </div>
  );
}

/**
 * Review apps: external reviewers (any vendor) that get signed webhooks for changes and post
 * reviews and comments with their token.
 */
export function ReviewApps({ owner, repos, manage, busy, run }: { owner: string; repos: Repo[]; manage: boolean; busy: string | null; run: Run }) {
  const [apps, setApps] = useState<ReviewApp[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [adding, setAdding] = useState(false);
  const [secrets, setSecrets] = useState<{ title: string; value: ReviewAppSecrets } | null>(null);
  const [version, setVersion] = useState(0);

  // Credentials are shown once: Next keeps visited pages alive but hidden (<Activity>,
  // cacheComponents), so drop them when this page is hidden or left, not only when it unmounts.
  useLayoutEffect(() => () => setSecrets(null), []);

  useEffect(() => {
    if (!manage) return;
    let alive = true;
    codeApi.reviewApps(owner).then(
      (a) => alive && (setApps(a), setError(null)),
      (e) => alive && setError(e instanceof Error ? e.message : String(e)),
    );
    return () => {
      alive = false;
    };
  }, [owner, manage, version]);

  const act = async <T,>(key: string, fn: () => Promise<T>) => {
    const out = await run(key, fn);
    setVersion((v) => v + 1);
    return out;
  };

  return (
    <section id="review-apps" className="scroll-mt-36">
      <Panel
        title="Review apps"
        aside={
          manage &&
          !adding && (
            <button onClick={() => setAdding(true)} className={btn}>
              <Plus className="size-3.5" /> Register
            </button>
          )
        }
      >
        <div className="space-y-4 px-5 py-4">
          <p className="max-w-2xl text-[12px] text-subtle">
            Any reviewer can plug into roll: it gets signed webhooks with diff and blob links for every pull request, and posts reviews and
            inline comments back with its token, like a person would. A required app owes every new revision a review before it
            lands.
          </p>
          {!manage && <p className="text-[12px] text-subtle">Only {owner} (or an admin) can see and manage its review apps.</p>}
          {error && <p className="text-[12px] text-danger">{error}</p>}
          {secrets && <SecretsOnce title={secrets.title} secrets={secrets.value} onDone={() => setSecrets(null)} />}
          {adding && (
            <RegisterApp
              repos={repos}
              busy={busy}
              onCancel={() => setAdding(false)}
              onCreate={async (input) => {
                const out = await act("app-create", () => codeApi.createReviewApp(owner, input));
                if (out) {
                  setAdding(false);
                  setSecrets({ title: `Registered ${out.app.name}.`, value: { token: out.token, secret: out.secret } });
                }
              }}
            />
          )}
          {manage && apps && apps.length === 0 && !adding && <p className="text-[12px] text-subtle">No review apps yet.</p>}
          {apps && apps.length > 0 && (
            <ul className={`${panel} bg-bg`}>
              {apps.map((a) => (
                <AppRow
                  key={a.id}
                  app={a}
                  busy={busy}
                  act={act}
                  onRotated={(s) => setSecrets({ title: `New credentials for ${a.name}. The old ones stopped working.`, value: s })}
                />
              ))}
            </ul>
          )}
        </div>
      </Panel>
    </section>
  );
}

function RegisterApp({
  repos,
  busy,
  onCreate,
  onCancel,
}: {
  repos: Repo[];
  busy: string | null;
  onCreate: (input: { name: string; webhook_url: string; events: string[]; repos?: string[]; required: boolean }) => void;
  onCancel: () => void;
}) {
  const [name, setName] = useState("");
  const [url, setUrl] = useState("https://");
  const [events, setEvents] = useState<string[]>(DEFAULT_EVENTS);
  const [all, setAll] = useState(true);
  const [picked, setPicked] = useState<string[]>([]);
  const [required, setRequired] = useState(false);
  const urlOk = /^https?:\/\/[^\s/]+/.test(url);
  const ok = name.trim().length > 0 && urlOk && events.length > 0 && (all || picked.length > 0);
  const toggle = (list: string[], v: string) => (list.includes(v) ? list.filter((x) => x !== v) : [...list, v]);
  return (
    <form
      className="rise space-y-4 rounded-lg border border-line bg-bg p-4"
      onSubmit={(e) => {
        e.preventDefault();
        if (ok) onCreate({ name: name.trim(), webhook_url: url.trim(), events, ...(all ? {} : { repos: picked }), required });
      }}
    >
      <div className="grid gap-4 sm:grid-cols-2">
        <Field label="Name" hint="shown on its reviews, e.g. greptile">
          <input value={name} onChange={(e) => setName(e.target.value)} autoFocus spellCheck={false} className={`${input} w-full font-mono text-[12px]`} />
        </Field>
        <Field label="Webhook URL" hint={urlOk ? "public https endpoint; private addresses are refused" : "an http(s) URL"}>
          <input value={url} onChange={(e) => setUrl(e.target.value)} spellCheck={false} className={`${input} w-full font-mono text-[12px]`} />
        </Field>
      </div>
      <fieldset className="space-y-1.5">
        <legend className="text-[11px] text-subtle">Events</legend>
        {EVENTS.map((ev) => (
          <label key={ev.value} className="flex items-center gap-2 text-[12px]">
            <input type="checkbox" checked={events.includes(ev.value)} onChange={() => setEvents((l) => toggle(l, ev.value))} className="accent-[var(--accent)]" />
            <span className="font-mono">{ev.value}</span>
            <span className="text-subtle">{ev.hint}</span>
          </label>
        ))}
      </fieldset>
      <fieldset className="space-y-1.5">
        <legend className="text-[11px] text-subtle">Repositories</legend>
        <label className="flex items-center gap-2 text-[12px]">
          <input type="checkbox" checked={all} onChange={(e) => setAll(e.target.checked)} className="accent-[var(--accent)]" />
          All repositories, including future ones
        </label>
        {!all && (
          <div className="ml-5 max-h-40 space-y-1 overflow-y-auto">
            {repos.length === 0 && <p className="text-[12px] text-subtle">No repositories yet.</p>}
            {repos.map((r) => (
              <label key={r.id} className="flex items-center gap-2 text-[12px]">
                <input type="checkbox" checked={picked.includes(r.full_name)} onChange={() => setPicked((l) => toggle(l, r.full_name))} className="accent-[var(--accent)]" />
                <span className="font-mono">{r.full_name}</span>
              </label>
            ))}
          </div>
        )}
      </fieldset>
      <label className="flex items-center gap-2 text-[12px]">
        <input type="checkbox" checked={required} onChange={(e) => setRequired(e.target.checked)} className="accent-[var(--accent)]" />
        Required — every new revision waits for its review before it can land
      </label>
      <div className="flex gap-2">
        <button type="submit" disabled={!ok || busy !== null} className={primary}>
          {busy === "app-create" ? <span className="shimmer">Registering…</span> : "Register app"}
        </button>
        <button type="button" onClick={onCancel} className={btn}>
          Cancel
        </button>
      </div>
    </form>
  );
}

function AppRow({
  app,
  busy,
  act,
  onRotated,
}: {
  app: ReviewApp;
  busy: string | null;
  act: <T>(key: string, fn: () => Promise<T>) => Promise<T | undefined>;
  onRotated: (s: ReviewAppSecrets) => void;
}) {
  const [open, setOpen] = useState(false);
  const [deleting, setDeleting] = useState(false);
  return (
    <li className="border-b border-line last:border-0">
      <div className="flex flex-wrap items-center gap-3 px-4 py-3">
        <button type="button" onClick={() => setOpen((o) => !o)} className="text-subtle hover:text-fg" aria-label={open ? "Hide deliveries" : "Show deliveries"}>
          {open ? <ChevronDown className="size-3.5" /> : <ChevronRight className="size-3.5" />}
        </button>
        <Portrait name={app.name} size={22} org />
        <div className="min-w-0 flex-1">
          <p className="flex items-center gap-2 text-[13px]">
            <span title={app.name} className="truncate">{app.name}</span>
            {app.required && <span className="rounded-full border border-line px-1.5 py-px text-[10px] text-subtle">required</span>}
            {!app.active && <span className="rounded-full border border-line px-1.5 py-px text-[10px] text-subtle">paused</span>}
          </p>
          <p className="truncate font-mono text-[11px] text-subtle">
            {app.webhook_url} · {app.all_repos ? "all repos" : `${app.repos.length} repo${app.repos.length === 1 ? "" : "s"}`} · {app.events.join(", ")}
          </p>
        </div>
        <span className="flex items-center gap-1.5">
          <button
            type="button"
            onClick={() => act(`app-active-${app.id}`, () => codeApi.updateReviewApp(app.id, { active: !app.active }))}
            disabled={busy !== null}
            className={btn}
          >
            {app.active ? "Pause" : "Resume"}
          </button>
          <button
            type="button"
            onClick={async () => {
              const s = await act(`app-rotate-${app.id}`, () => codeApi.rotateReviewApp(app.id));
              if (s) onRotated(s);
            }}
            disabled={busy !== null}
            className={btn}
            title="New token and secret; the old ones stop working"
          >
            <RotateCw className="size-3.5" /> Rotate
          </button>
          <button type="button" onClick={() => setDeleting(true)} disabled={busy !== null} className={btn} aria-label={`Delete ${app.name}`}>
            <Trash2 className="size-3.5" />
          </button>
        </span>
      </div>
      {deleting && (
        <div className="px-4 pb-3">
          <Confirm
            word={app.name}
            action="Delete app"
            busy={busy === `app-delete-${app.id}`}
            onCancel={() => setDeleting(false)}
            onConfirm={() => act(`app-delete-${app.id}`, () => codeApi.deleteReviewApp(app.id))}
          >
            Deletes <span className="font-mono text-fg">{app.name}</span>: its token stops working and no more webhooks are sent. Its past
            reviews stay.
          </Confirm>
        </div>
      )}
      {open && (
        <DeliveryLog
          load={() => codeApi.deliveries(app.id)}
          redeliver={(d) => codeApi.redeliver(app.id, d)}
          deps={app.id}
          busy={busy}
          act={act}
        />
      )}
    </li>
  );
}
