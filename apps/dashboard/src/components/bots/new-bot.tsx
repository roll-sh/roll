import { useNavigate } from "@tanstack/react-router";
import { Check, ImageUp, LoaderCircle, Shuffle, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { Select } from "@/components/agents/ui/select";
import { AppShell } from "@/components/app-shell";
import { Link } from "@/components/link";
import { newKey, viewerBots, type Avatar, type BotAccess, type BotCreate, type BotCredential, type HomeInput, type SessionView, type Teammates } from "@/lib/bots-api";
import { BLANK, handleFrom, handleProblem, TEMPLATES } from "@/lib/bot-templates";
import { providerName } from "@/lib/bot-state";
import { useOrgs } from "@/lib/org-scope";
import { useWho, errorText, field, ghost, H1, NoBotsHere, Rows, sheet, solid } from "./app-ui";
import { BotAvatar } from "./bot-avatar";
import { ChatTranscript, Composer } from "./chat";
import { BotCredentialPicker } from "./credential-picker";
import { useOwnerContext } from "./owner-context";
import { botAppHref } from "./bots-list";

/**
 * New bot (`/app/bots/new`, docs/code/bots.md §10.2.3): a page, not a dialog. The form on the left
 * (only a name is needed: the handle follows it until edited, the face is drawn from it, the
 * instructions start from a template, and everything else has a default) and a test run on the
 * right that tries the draft as it stands, saving and posting nothing.
 */
export function NewBot({ owner: asked, template }: { owner?: string; template?: string }) {
  const who = useWho();
  const { orgs, status } = useOrgs();
  const me = who.handle;
  const owners = useMemo(() => [...orgs.map((o) => ({ owner: o.name, org: true, label: o.display_name || o.name, admin: o.role === "owner" || o.role === "admin" })), ...(me ? [{ owner: me, org: false, label: `${me} (you)`, admin: true }] : [])], [orgs, me]);
  const [owner, setOwner] = useState<string | null>(asked ?? null);
  useEffect(() => {
    if (!owner && status !== "loading" && owners.length) setOwner(owners[0].owner);
  }, [owner, owners, status]);
  const seat = owners.find((o) => o.owner.toLowerCase() === owner?.toLowerCase()) ?? null;
  const ctx = useOwnerContext(owner, !!seat?.org);

  return (
    <AppShell
      crumb={
        <span className="flex items-center gap-1.5">
          <Link href="/app/bots" className="text-muted hover:text-fg">
            Bots
          </Link>
          <span className="text-line-3">/</span>
          New bot
        </span>
      }
      wide
    >
      {who.status === "out" ? (
        <div className={`${sheet} mx-auto max-w-xl px-6 py-8 text-[13px] text-muted`}>Sign in to make a bot.</div>
      ) : !owner || !seat ? (
        <Rows n={5} className="mx-auto max-w-5xl" />
      ) : ctx === null ? (
        <Waiting owner={owner} />
      ) : (
        <Form key={owner} owner={owner} owners={owners} onOwner={setOwner} seat={seat} ctx={ctx} me={me} template={template} />
      )}
    </AppShell>
  );
}

/** The owner's settings haven't come yet; if they never do, this roll has no bots. */
function Waiting({ owner }: { owner: string }) {
  const [slow, setSlow] = useState(false);
  useEffect(() => {
    const t = window.setTimeout(() => setSlow(true), 4000);
    return () => window.clearTimeout(t);
  }, [owner]);
  return slow ? <NoBotsHere /> : <Rows n={5} className="mx-auto max-w-5xl" />;
}

type Ctx = NonNullable<ReturnType<typeof useOwnerContext>>;
type Seat = { owner: string; org: boolean; label: string; admin: boolean };

function Form({ owner, owners, onOwner, seat, ctx, me, template }: { owner: string; owners: Seat[]; onOwner: (o: string) => void; seat: Seat; ctx: Ctx; me: string | null; template?: string }) {
  const navigate = useNavigate();
  const start = TEMPLATES.find((t) => t.id === template) ?? null;
  const [name, setName] = useState(start?.name ?? "");
  const [handle, setHandle] = useState(start ? handleFrom(start.name) : "");
  const [handleEdited, setHandleEdited] = useState(false);
  const [role, setRole] = useState(start?.role ?? "");
  const [instructions, setInstructions] = useState(start?.instructions ?? BLANK);
  const [templateId, setTemplateId] = useState<string>(start?.id ?? "blank");
  const [seed, setSeed] = useState<string | null>(null);
  const [image, setImage] = useState<{ blob: Blob; url: string } | null>(null);
  const [imageError, setImageError] = useState<string | null>(null);
  const homes = ctx.options?.homes ?? [];
  const [homeIx, setHomeIx] = useState(() => Math.max(0, homes.findIndex((h) => h.online && h.home.kind === "machine")));
  const home = homes[homeIx] ?? null;
  const providers = home?.providers ?? [];
  const [provider, setProvider] = useState(providers.find((p) => p.auth === "ready")?.id ?? providers[0]?.id ?? "claude");
  const prov = providers.find((p) => p.id === provider) ?? providers[0] ?? null;
  const [model, setModel] = useState<string | null>(prov?.models.find((m) => m.default)?.id ?? null);
  const mdl = prov?.models.find((m) => m.id === model) ?? prov?.models.find((m) => m.default) ?? null;
  const [effort, setEffort] = useState<string>(start?.effort ?? "medium");
  const personal = seat.org && !seat.admin;
  const [cred, setCred] = useState<{ credential: BotCredential; endpoint_id: string | null; teammates: Teammates }>({ credential: "inherit", endpoint_id: null, teammates: "ask_owner" });
  const repos = ctx.options?.repos ?? [];
  const [access, setAccess] = useState<BotAccess[]>(() => repos.map((r) => ({ repo: r.repo, level: start?.level === "write" && r.level === "write" ? "write" : "read" })));
  const [included, setIncluded] = useState<Set<string>>(() => new Set(repos.map((r) => r.repo)));
  const [visibility, setVisibility] = useState<"public" | "members">(personal ? "members" : "public");
  const [free, setFree] = useState<"unknown" | "checking" | "free" | "taken">("unknown");
  const [making, setMaking] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // The handle follows the name until someone edits it.
  useEffect(() => {
    if (!handleEdited) setHandle(handleFrom(name));
  }, [name, handleEdited]);
  // Whether it's free, asked 400 ms after the last keystroke.
  const problem = handle ? handleProblem(handle) : null;
  useEffect(() => {
    if (!handle || problem) return setFree("unknown");
    setFree("checking");
    let on = true;
    const t = window.setTimeout(() => {
      viewerBots.handleFree(owner, handle).then(
        (f) => on && setFree(f ? "free" : "taken"),
        () => on && setFree("unknown"),
      );
    }, 400);
    return () => {
      on = false;
      window.clearTimeout(t);
    };
  }, [owner, handle, problem]);
  // The model follows the provider; the effort stays one the model has.
  useEffect(() => {
    if (prov && !prov.models.some((m) => m.id === model)) setModel(prov.models.find((m) => m.default)?.id ?? prov.models[0]?.id ?? null);
  }, [prov, model]);
  useEffect(() => {
    if (mdl && !mdl.efforts.includes(effort)) setEffort(mdl.efforts.includes("medium") ? "medium" : mdl.efforts[0]);
  }, [mdl, effort]);
  useEffect(
    () => () => {
      if (image) URL.revokeObjectURL(image.url);
    },
    [image],
  );

  const avatar: Avatar = image ? { kind: "image", url: image.url } : { kind: "generated", seed };
  const homeInput: HomeInput = home?.home ?? { kind: "sandbox", size: "medium" };
  const draft: BotCreate = {
    handle,
    display_name: name.trim(),
    avatar: image ? undefined : seed ? { kind: "generated", seed } : undefined,
    role: role.trim(),
    visibility,
    provider,
    model: mdl?.id ?? null,
    effort,
    credential: cred.credential,
    endpoint_id: cred.credential === "endpoint" ? cred.endpoint_id : null,
    teammates: cred.teammates,
    home: homeInput,
    instructions,
    access: access.filter((a) => included.has(a.repo)),
  };
  const ready = !!name.trim() && !!handle && !problem && free !== "taken" && !(cred.credential === "endpoint" && !cred.endpoint_id);

  const make = async () => {
    if (!ready || making) return;
    setMaking(true);
    setError(null);
    try {
      const b = await viewerBots.create(owner, draft);
      if (image) await viewerBots.avatar(owner, b.handle, image.blob).catch(() => null);
      void navigate({ href: botAppHref(owner, b.handle) });
    } catch (e) {
      setError(errorText(e));
      setMaking(false);
    }
  };

  const pick = (f: File | undefined) => {
    setImageError(null);
    if (!f) return;
    if (!/^image\/(png|webp)$/.test(f.type)) return setImageError("A PNG or WebP image.");
    if (f.size > 512 * 1024) return setImageError("At most 512 KB.");
    setImage({ blob: f, url: URL.createObjectURL(f) });
  };

  const ownerHomeLabel = home?.label ?? null;
  const botForPicker = { handle: handle || "bot", state: "active" as const, personal: personal || !seat.org, owner_user: personal || !seat.org ? me : null, credential: cred.credential, endpoint_id: cred.endpoint_id, teammates: cred.teammates, provider, estop: false };

  return (
    <div className="grid gap-8 lg:grid-cols-[minmax(0,1fr)_minmax(340px,440px)] xl:gap-10">
      <form
        className="min-w-0 space-y-8"
        onSubmit={(e) => {
          e.preventDefault();
          void make();
        }}
      >
        <header className="flex items-center gap-4">
          <div className="relative">
            <BotAvatar owner={owner} handle={handle || "new-bot"} avatar={avatar} size={64} />
          </div>
          <div className="min-w-0 flex-1">
            <h1 className={H1}>{name.trim() || "New bot"}</h1>
            <p className={`mt-1 text-[12.5px] text-subtle ${handle ? "truncate font-mono" : ""}`}>
              {handle ? `@${seat.org ? `${owner}/` : ""}${handle}` : "Name it to give it a handle"}
            </p>
          </div>
          <div className="flex shrink-0 gap-1.5">
            <button type="button" onClick={() => (setImage(null), setSeed(Math.random().toString(36).slice(2, 10)))} className={ghost} aria-label="Draw another face" title="Draw another face">
              <Shuffle className="size-3.5" />
              <span className="max-sm:hidden">Shuffle</span>
            </button>
            <label className={`${ghost} cursor-pointer`} title="Upload a square PNG or WebP, at most 512 KB">
              <ImageUp className="size-3.5" />
              <span className="max-sm:hidden">Upload</span>
              <input type="file" accept="image/png,image/webp" className="sr-only" onChange={(e) => pick(e.target.files?.[0])} />
            </label>
            {image && (
              <button type="button" onClick={() => setImage(null)} className={ghost} aria-label="Remove the image">
                <X className="size-3.5" />
              </button>
            )}
          </div>
        </header>
        {imageError && <p className="-mt-5 text-[12px] text-danger">{imageError}</p>}

        <Block title="Who it is">
          {owners.length > 1 && (
            <Row label="Whose bot" hint={personal ? `Yours, in ${owner}: you run it and decide what it touches. An admin of ${owner} can make bots for everyone.` : seat.org ? `The org's: its admins manage it, and its members can ask it.` : "Yours alone."}>
              <Select label="Whose bot" value={owner} onChange={onOwner} className="max-w-xs" options={owners.map((o) => ({ value: o.owner, label: o.label, hint: o.org ? (o.admin ? "an org you manage" : "an org: a bot of your own in it") : "your own" }))} />
            </Row>
          )}
          <Row label="Name" htmlFor="bot-name">
            <input id="bot-name" required autoFocus value={name} onChange={(e) => setName(e.target.value)} placeholder="Rev" maxLength={60} className={`${field} max-w-sm`} />
          </Row>
          <Row label="Handle" htmlFor="bot-handle" hint={problem ?? (free === "taken" ? `@${handle} is taken in ${owner}.` : "How people mention it. Follows the name until you edit it.")} bad={!!problem || free === "taken"}>
            <span className="relative block max-w-sm">
              <span className="pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2 font-mono text-[13px] text-subtle">@</span>
              <input
                id="bot-handle"
                value={handle}
                onChange={(e) => {
                  setHandleEdited(true);
                  setHandle(e.target.value.toLowerCase());
                }}
                spellCheck={false}
                autoCapitalize="none"
                className={`${field} pr-8 pl-6 font-mono`}
              />
              <span className="absolute top-1/2 right-2.5 -translate-y-1/2" aria-live="polite">
                {free === "checking" ? (
                  <LoaderCircle aria-label="Checking" className="size-3.5 animate-[spin_1.6s_linear_infinite] text-subtle motion-reduce:animate-none" />
                ) : free === "free" ? (
                  <Check aria-label="Free" className="size-3.5 text-muted" />
                ) : free === "taken" ? (
                  <X aria-label="Taken" className="size-3.5 text-danger" />
                ) : null}
              </span>
            </span>
          </Row>
          <Row label="Role" htmlFor="bot-role" hint="One line, on its profile and in the mention list.">
            <input id="bot-role" value={role} onChange={(e) => setRole(e.target.value)} placeholder="Reviews pull requests and says what it found." maxLength={160} className={field} />
          </Row>
        </Block>

        <Block title="Instructions" lead="What it does, what it never does, and when it asks. Markdown. Every edit is kept as a version you can compare and go back to.">
          <div className="scroll-fade-x -mx-1 mb-2.5 flex gap-1.5 overflow-x-auto px-1 pb-0.5 [scrollbar-width:none]">
            {[...TEMPLATES, { id: "blank", name: "Blank" }].map((t) => (
              <button
                key={t.id}
                type="button"
                aria-pressed={templateId === t.id}
                onClick={() => {
                  setTemplateId(t.id);
                  const tt = TEMPLATES.find((x) => x.id === t.id);
                  setInstructions(tt?.instructions ?? BLANK);
                  if (tt) {
                    if (!name.trim()) setName(tt.name);
                    if (!role.trim() || TEMPLATES.some((x) => x.role === role)) setRole(tt.role);
                    setEffort(tt.effort);
                    setAccess((a) => a.map((x) => ({ ...x, level: tt.level === "write" && repos.find((r) => r.repo === x.repo)?.level === "write" ? "write" : "read" })));
                  }
                }}
                className={`h-7 shrink-0 rounded-lg border px-2.5 text-[12.5px] transition-colors duration-150 ${templateId === t.id ? "border-line-3 bg-fg/[0.05] text-fg" : "border-line text-muted hover:border-line-2 hover:text-fg"}`}
              >
                {t.name}
              </button>
            ))}
          </div>
          <textarea
            aria-label="Instructions"
            value={instructions}
            onChange={(e) => setInstructions(e.target.value)}
            rows={14}
            spellCheck
            className={`${field} min-h-[260px] resize-y font-mono text-[12.5px] leading-[1.65]`}
          />
        </Block>

        <Block title="Where it runs" lead="A computer of yours (its own CLIs, signed in as you) or a private sandbox roll starts for each session.">
          <div className="grid gap-2 sm:grid-cols-2">
            {homes.map((h, i) => (
              <button
                key={i}
                type="button"
                aria-pressed={i === homeIx}
                disabled={!h.online}
                onClick={() => setHomeIx(i)}
                className={`flex min-w-0 flex-col items-start gap-0.5 rounded-xl border px-3.5 py-2.5 text-left transition-colors duration-150 disabled:cursor-not-allowed disabled:opacity-50 ${i === homeIx ? "border-line-3 bg-fg/[0.04]" : "border-line hover:border-line-2"}`}
              >
                <span className="flex w-full items-center gap-2 text-[13px] font-medium">
                  <span className="truncate">{h.label}</span>
                  {h.home.kind === "machine" && <span className={`ml-auto size-1.5 shrink-0 rounded-full ${h.online ? "bg-ok" : "bg-subtle/60"}`} aria-label={h.online ? "Online" : "Offline"} />}
                </span>
                <span className="truncate text-[12px] text-muted">
                  {h.online ? h.providers.map((p) => `${p.name}${p.auth === "ready" ? "" : p.auth === "missing" ? " (not signed in)" : ""}`).join(" · ") : "Offline"}
                </span>
              </button>
            ))}
            {!homes.length && <p className="text-[12.5px] text-muted">No computers or sandboxes to choose from. It runs in a private sandbox.</p>}
          </div>
        </Block>

        <Block title="Model">
          <div className="flex flex-wrap gap-2">
            <Select
              label="Provider"
              value={provider}
              onChange={setProvider}
              className="w-40"
              options={providers.map((p) => ({ value: p.id, label: providerName(p.id) === p.name ? p.name : p.name, hint: p.auth === "ready" ? undefined : p.auth === "missing" ? "not signed in here" : "unknown", disabled: p.auth === "missing" }))}
            />
            <Select label="Model" value={mdl?.id ?? null} onChange={setModel} className="w-48" options={(prov?.models ?? []).map((m) => ({ value: m.id, label: m.name, hint: m.default ? "default" : undefined }))} />
            <Select label="Effort" value={effort} onChange={setEffort} className="w-36" options={(mdl?.efforts ?? ["low", "medium", "high"]).map((e) => ({ value: e, label: e[0].toUpperCase() + e.slice(1) }))} />
          </div>
        </Block>

        <Block title="What it may touch" lead={`Never more than you can yourself. ${start?.level === "read" ? "A reviewer reads; it pushes nothing of its own." : ""}`}>
          {repos.length ? (
            <ul className="divide-y divide-line overflow-hidden rounded-xl border border-line">
              {access.map((a) => {
                const max = repos.find((r) => r.repo === a.repo)?.level ?? "read";
                const on = included.has(a.repo);
                return (
                  <li key={a.repo} className="flex items-center gap-3 px-3.5 py-2">
                    <label className="flex min-w-0 flex-1 cursor-pointer items-center gap-2.5">
                      <input
                        type="checkbox"
                        checked={on}
                        onChange={(e) =>
                          setIncluded((s) => {
                            const n = new Set(s);
                            if (e.target.checked) n.add(a.repo);
                            else n.delete(a.repo);
                            return n;
                          })
                        }
                        className="size-3.5 accent-[var(--accent)]"
                      />
                      <span className={`truncate font-mono text-[12.5px] ${on ? "" : "text-subtle"}`}>{a.repo}</span>
                    </label>
                    <LevelToggle value={a.level} max={max} disabled={!on} onChange={(level) => setAccess((xs) => xs.map((x) => (x.repo === a.repo ? { ...x, level } : x)))} label={`@${handle || "bot"} on ${a.repo}`} />
                  </li>
                );
              })}
            </ul>
          ) : (
            <p className="text-[12.5px] text-muted">No repositories you can grant here yet.</p>
          )}
        </Block>

        <Block title="What its turns run on" lead="Which plan or key pays for its work. Each choice says what it means.">
          <BotCredentialPicker bot={botForPicker} value={cred} onChange={setCred} ctx={{ ...ctx, home: ownerHomeLabel, settingsHref: `/app/bots/settings?owner=${encodeURIComponent(owner)}` }} />
        </Block>

        {seat.org && !personal && (
          <Block title="Who sees it">
            <div className="flex flex-wrap gap-2">
              {(["public", "members"] as const).map((v) => (
                <button key={v} type="button" aria-pressed={visibility === v} onClick={() => setVisibility(v)} className={`rounded-xl border px-3.5 py-2 text-left transition-colors duration-150 ${visibility === v ? "border-line-3 bg-fg/[0.04]" : "border-line hover:border-line-2"}`}>
                  <span className="block text-[13px] font-medium">{v === "public" ? "Anyone" : `${owner}'s members`}</span>
                  <span className="block text-[12px] text-muted">{v === "public" ? "Its profile and its work on public repositories." : "Only members see it or can mention it."}</span>
                </button>
              ))}
            </div>
          </Block>
        )}

        <div className="sticky bottom-0 z-10 -mx-1 flex flex-wrap items-center justify-between gap-3 border-t border-line bg-canvas/90 px-1 py-3 backdrop-blur">
          <span className="text-[12px] text-subtle" aria-live="polite">
            {error ? <span className="text-danger">{error}</span> : ready ? `Makes @${handle} in ${owner}. Nothing runs until someone asks it.` : !name.trim() ? "A name is all it needs." : (problem ?? (free === "taken" ? "Choose another handle." : "Choose a key."))}
          </span>
          <span className="flex gap-2">
            <Link href="/app/bots" className={ghost}>
              Cancel
            </Link>
            <button type="submit" disabled={!ready || making} className={solid}>
              {making ? <span className="shimmer">Making…</span> : "Make bot"}
            </button>
          </span>
        </div>
      </form>

      <aside className="min-w-0 lg:sticky lg:top-16 lg:self-start">
        <TestRun owner={owner} draft={draft} avatar={avatar} />
      </aside>
    </div>
  );
}

function Block({ title, lead, children }: { title: string; lead?: string; children: React.ReactNode }) {
  return (
    <section className="space-y-3">
      <div>
        <h2 className="text-[13.5px] font-semibold tracking-[-0.015em]">{title}</h2>
        {lead && <p className="mt-0.5 max-w-[64ch] text-[12.5px] leading-snug text-muted">{lead}</p>}
      </div>
      {children}
    </section>
  );
}

function Row({ label, htmlFor, hint, bad = false, children }: { label: string; htmlFor?: string; hint?: string | null; bad?: boolean; children: React.ReactNode }) {
  return (
    <div className="grid gap-1.5 sm:grid-cols-[120px_minmax(0,1fr)] sm:items-start sm:gap-4">
      <label htmlFor={htmlFor} className="pt-1.5 text-[12.5px] text-muted">
        {label}
      </label>
      <div className="min-w-0 space-y-1">
        {children}
        {hint && <p className={`text-[12px] leading-snug ${bad ? "text-danger" : "text-subtle"}`}>{hint}</p>}
      </div>
    </div>
  );
}

/** Read or write on one repo; write only where the person can write. */
export function LevelToggle({ value, max, onChange, disabled, label }: { value: "read" | "write"; max: "read" | "write"; onChange: (v: "read" | "write") => void; disabled?: boolean; label: string }) {
  return (
    <span role="radiogroup" aria-label={label} className={`flex shrink-0 rounded-lg border border-line p-0.5 ${disabled ? "opacity-40" : ""}`}>
      {(["read", "write"] as const).map((l) => (
        <button
          key={l}
          type="button"
          role="radio"
          aria-checked={value === l}
          disabled={disabled || (l === "write" && max !== "write")}
          title={l === "write" && max !== "write" ? "You can only read this repository, so it can only read it too." : undefined}
          onClick={() => onChange(l)}
          className={`rounded-md px-2 py-0.5 text-[12px] transition-colors duration-150 disabled:cursor-not-allowed ${value === l ? "bg-fg/[0.08] text-fg" : "text-subtle hover:text-fg"}`}
        >
          {l === "read" ? "Read" : "Write"}
        </button>
      ))}
    </span>
  );
}

/**
 * The test run: the draft as it stands now, one message at a time, on the caller's own credential.
 * Nothing is saved, posted or remembered, and each message tries the draft as it is then.
 */
function TestRun({ owner, draft, avatar }: { owner: string; draft: BotCreate; avatar: Avatar }) {
  const [session, setSession] = useState<SessionView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const going = !!session && session.turns.some((t) => ["queued", "dispatching", "running", "waiting", "stopping"].includes(t.state));
  const id = useRef<string | null>(null);
  useEffect(() => {
    if (!going || !id.current) return;
    const t = window.setInterval(() => {
      viewerBots.testSession(owner, id.current!).then(setSession, (e) => setError(errorText(e)));
    }, 900);
    return () => window.clearInterval(t);
  }, [going, owner]);
  const send = async (message: string) => {
    setError(null);
    const s = await viewerBots.test(owner, { draft, message, session: id.current, key: newKey() });
    id.current = s.id;
    setSession(s);
  };
  return (
    <section className={`${sheet} flex max-h-[calc(100svh-6rem)] min-h-[420px] flex-col overflow-hidden`}>
      <div className="flex items-center justify-between gap-3 border-b border-line px-4 py-2.5">
        <p className="text-[13px] font-medium">
          Test run <span className="font-normal text-subtle">· nothing is saved or posted</span>
        </p>
        {session && (
          <button
            type="button"
            onClick={() => {
              id.current = null;
              setSession(null);
            }}
            className="text-[12px] text-muted hover:text-fg"
          >
            Start over
          </button>
        )}
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto px-4 py-4">
        <ChatTranscript
          session={session}
          owner={owner}
          handle={draft.handle || "new-bot"}
          avatar={avatar}
          empty={
            <div className="flex h-full flex-col items-center justify-center gap-3 py-10 text-center">
              <BotAvatar owner={owner} handle={draft.handle || "new-bot"} avatar={avatar} size={40} />
              <p className="max-w-[30ch] text-[13px] leading-relaxed text-muted">Ask {draft.display_name || "it"} something to see how the instructions read. It runs on your own plan, on {draft.home.kind === "machine" ? "your computer" : "a sandbox"}.</p>
              <div className="flex flex-wrap justify-center gap-1.5">
                {["What would you do with a failing test?", "How do you review a pull request?"].map((q) => (
                  <button key={q} type="button" onClick={() => void send(q).catch((e) => setError(errorText(e)))} className="rounded-full border border-line px-2.5 py-1 text-[12px] text-muted transition-colors hover:border-line-2 hover:text-fg">
                    {q}
                  </button>
                ))}
              </div>
            </div>
          }
        />
      </div>
      <div className="border-t border-line px-3 pt-3 pb-1.5">
        {error && <p className="mb-2 text-[12px] text-danger">{error.includes("404") || error.includes("not found") ? "Test runs aren't on this roll yet." : error}</p>}
        <Composer running={going} onSend={send} label="Message the test run" placeholder={going ? "It's answering…" : `Message ${draft.display_name || "the draft"}`} disabled={!draft.display_name} />
      </div>
    </section>
  );
}
