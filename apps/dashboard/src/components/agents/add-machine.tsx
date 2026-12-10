import { Check, ChevronRight, Cloud, Copy, KeyRound, Laptop } from "lucide-react";
import { motion } from "motion/react";
import { useReducedMotion } from "@roll/brand";
import { useEffect, useId, useRef, useState } from "react";
import { Link } from "@/components/link";
import { flushSync } from "react-dom";
import { osName, type EndpointProfile, type InstallCode, type Machine } from "@/lib/agents-api";
import { NewSandboxGatewayNotice } from "./gateway/machine";
import { KIND_LABEL } from "@/lib/agents-endpoints";
import { formatRate, planLimitOf, type PlanLimit } from "@/lib/sandboxes-api";
import { SandboxCheckout, SandboxSizePicker } from "./sandbox-size";
import { PlanLimitNote, SandboxesProblem } from "./sandbox";
import { CopyButton, primary, useCopy } from "../ui";
import { useAutomationsStore } from "./automations/shared";
import { useInstallLine } from "@/lib/install-line";
import { apiFlag } from "./connect";
import { applyWhenReady, type PendingApply } from "./endpoint-settings";
import { field } from "./settings-ui";
import { Segmented, Select } from "./ui";
import { Collapse } from "./animated-height";
import { Steps } from "./project-actions";
import { Dialog } from "./ui/dialog";
import { useAgents, useAgentsSnapshot } from "./use-agents";
import { EASE_OUT_SOFT } from "@/lib/agents-motion";

/** Provider keys a sandbox can be given at create (passed to the sandbox only, never shown again). */
export const PROVIDER_KEYS = [
  { name: "ANTHROPIC_API_KEY", label: "Anthropic API key", for: "Claude Code" },
  { name: "OPENAI_API_KEY", label: "OpenAI API key", for: "Codex" },
] as const;

/** The non-empty keys, trimmed: what goes in `env`. */
export function sandboxEnv(keys: Record<string, string>): Record<string, string> | undefined {
  const env = Object.fromEntries(
    Object.entries(keys)
      .map(([k, v]) => [k, v.trim()] as const)
      .filter(([, v]) => v),
  );
  return Object.keys(env).length ? env : undefined;
}

/** The two ways to get a machine. */
type Way = "sandbox" | "computer";

/**
 * The two ways to get a machine on the canvas, as two tabs over one panel: rent a sandbox roll
 * hosts (first, when this server rents them), or connect your own computer. A panel is mounted the
 * first time it's shown and kept (a sandbox waiting for its endpoint, a computer's install code),
 * so going back finds it as it was. `onCreated` gets a new sandbox's machine (it's on the canvas at
 * once, pulsing while it boots); with an endpoint profile picked, once the profile is set on it.
 * `dialog`: closing it is the user's (an endpoint still waiting for the sandbox is given up, with a
 * notice); elsewhere the wait goes on after the paths go away (the canvas replaces them).
 */
export function AddMachinePaths({ onCreated, dialog = false }: { onCreated?: (m: Machine) => void; dialog?: boolean }) {
  const { sandboxes } = useAgents();
  const list = sandboxes?.list ?? null;
  const [picked, setPicked] = useState<Way | null>(null);
  // Until one's picked: the sandbox, unless this server says it doesn't rent them.
  const way: Way = picked ?? ((list && !list.enabled) || (!list && sandboxes?.error) ? "computer" : "sandbox");
  const [seen, setSeen] = useState<ReadonlySet<Way>>(() => new Set([way]));
  const shown = seen.has(way) ? seen : new Set([...seen, way]);
  if (shown !== seen) setSeen(shown);
  const cheapest = list?.enabled ? Math.min(...list.sizes.map((z) => z.hourly.running.price_usd)) : null;
  const id = useId();
  const tabs: { way: Way; icon: React.ReactNode; title: string; sub: string }[] = [
    {
      way: "sandbox",
      icon: <Cloud />,
      title: "Rent a sandbox",
      sub: list && !list.enabled ? "Not on this server" : cheapest === null || !Number.isFinite(cheapest) ? "Hosted by roll" : cheapest > 0 ? `Hosted by roll · from ${formatRate(cheapest)}/h` : "Hosted by roll · free",
    },
    { way: "computer", icon: <Laptop />, title: "Your computer", sub: "One command · free" },
  ];
  return (
    <div className="stagger-in flex flex-col gap-3 text-left [--stagger-start:110ms]">
      <div role="tablist" aria-label="How to add it" className="grid grid-cols-2 gap-2">
        {tabs.map((t) => (
          <WayTab key={t.way} id={`${id}-${t.way}`} selected={way === t.way} onSelect={() => setPicked(t.way)} {...t} />
        ))}
      </div>
      <div className="relative">
        {tabs.map((t) =>
          shown.has(t.way) ? (
            <section
              key={t.way}
              role="tabpanel"
              id={`${id}-${t.way}-panel`}
              aria-label={t.title}
              hidden={way !== t.way}
              className={`flex flex-col gap-3 ${picked ? (t.way === "sandbox" ? "way-in-left" : "way-in-right") : ""}`}
            >
              {t.way === "sandbox" ? <RentSandbox onCreated={onCreated} dialog={dialog} /> : <ConnectComputer onCreated={onCreated} />}
            </section>
          ) : null,
        )}
      </div>
    </div>
  );
}

/** One way, as a tab: its icon, name and a line on what it takes; the picked one's fill slides to it. */
function WayTab({ id, way, icon, title, sub, selected, onSelect }: { id: string; way: Way; icon: React.ReactNode; title: string; sub: string; selected: boolean; onSelect: () => void }) {
  const reduced = useReducedMotion();
  return (
    <button
      type="button"
      role="tab"
      id={id}
      aria-selected={selected}
      aria-controls={`${id}-panel`}
      data-way={way}
      onClick={onSelect}
      className={`group relative flex min-w-0 items-center gap-2.5 rounded-xl border px-3 py-2.5 text-left outline-none transition-[border-color,color,scale] duration-150 focus-visible:ring-2 focus-visible:ring-accent/60 active:scale-[0.985] motion-reduce:transition-none ${
        selected ? "border-fg/20 text-fg" : "border-line text-muted hover:border-line-2 hover:text-fg"
      }`}
    >
      {selected && <motion.span layoutId="add-machine-way" aria-hidden className="absolute inset-0 rounded-[11px] bg-fg/[0.06] inset-shadow-highlight" transition={reduced ? { duration: 0 } : { duration: 0.28, ease: EASE_OUT_SOFT }} />}
      <span
        className={`relative grid size-8 shrink-0 place-items-center rounded-lg border transition-colors duration-150 [&>svg]:size-4 [&>svg]:stroke-[1.5] ${selected ? "border-line-2 bg-panel-2 text-fg" : "border-line bg-transparent text-subtle group-hover:text-muted"}`}
      >
        {icon}
      </span>
      <span className="relative min-w-0 leading-tight">
        <span className="block truncate text-[13px] font-[560] tracking-[-0.01em]">{title}</span>
        <span className="mt-0.5 block truncate text-[11.5px] text-subtle">{sub}</span>
      </span>
    </button>
  );
}

/** Where the install code goes in the one command. */
export type ConnectOs = "unix" | "windows";

/**
 * The one command that installs roll, connects this computer with `code` and keeps its agent
 * running in the background (install.sh / install.ps1 from this web app). `api`: the roll to
 * connect to when the CLI wouldn't find it on its own (`apiFlag`), else empty.
 */
export function connectCommand(os: ConnectOs, origin: string, code: string, api: string): string {
  if (os === "unix") return `curl -fsSL ${origin}/install.sh | sh -s -- ${code}${api ? ` --api ${api}` : ""}`;
  const env = [`$env:ROLL_AGENT_CODE="${code}"`, api && `$env:ROLL_API_URL="${api}"`, origin !== "https://roll.sh" && `$env:ROLL_INSTALL_ORIGIN="${origin}"`].filter(Boolean);
  return `${env.join("; ")}; irm ${origin}/install.ps1 | iex`;
}

/** This web app's address (it serves the install scripts), once mounted. */
function useOrigin(): string {
  const [origin, setOrigin] = useState("https://roll.sh");
  useEffect(() => setOrigin(window.location.origin), []);
  return origin;
}

/**
 * A one-use install code for the owner, made as soon as this mounts and again when it expires
 * (15 minutes). `null` while it's made; an error when the caller can't make one (an agent token).
 */
function useInstallCode(): { code: InstallCode | null; error: string | null; retry: () => void } {
  const { owner, services } = useAgents();
  const [code, setCode] = useState<InstallCode | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [round, setRound] = useState(0);
  useEffect(() => {
    if (!services) return;
    let live = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    setError(null);
    services.machines.installCode(owner).then(
      (c) => {
        if (!live) return;
        setCode(c);
        // A fresh one when it runs out, so the command shown always works.
        timer = setTimeout(() => setRound((r) => r + 1), Math.max(5_000, c.expires_at - Date.now()));
      },
      (e: unknown) => live && setError(e instanceof Error ? e.message : String(e)),
    );
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [services, owner, round]);
  return { code, error, retry: () => setRound((r) => r + 1) };
}

/** The machine an install code becomes, as the stream has it (`undefined` until it signs in). */
function useWatched(id: string | undefined): Machine | undefined {
  const { client } = useAgents();
  const snap = useAgentsSnapshot(client);
  return id ? snap?.data.machines.get(id)?.value : undefined;
}

/**
 * Connect your own computer: one command (an install code in it, made when this opens) that
 * installs roll, signs the machine in and keeps its agent running in the background. While it's
 * shown, the machine the code becomes is watched for: once it's online this says so and opens it.
 * The step-by-step way (the device code, a machine token) is folded under it.
 */
function ConnectComputer({ onCreated }: { onCreated?: (m: Machine) => void }) {
  const { code, error, retry } = useInstallCode();
  const [os, setOs] = useState<ConnectOs>(() => (typeof navigator !== "undefined" && /Windows/.test(navigator.userAgent) ? "windows" : "unix"));
  const [manual, setManual] = useState(false);
  const origin = useOrigin();
  const api = apiFlag().replace(/^ --api /, "");
  const machine = useWatched(code?.machine);

  if (machine?.online) return <Connected machine={machine} onOpen={() => onCreated?.(machine)} />;

  const command = code && connectCommand(os, origin, code.code, api);
  return (
    <>
      <div className="flex items-center justify-between gap-3">
        <p className="text-[12.5px] text-muted">Run this in a terminal on your computer.</p>
        <Segmented
          label="Your computer's system"
          value={os}
          onChange={setOs}
          className="shrink-0"
          options={[
            { value: "unix", label: "macOS · Linux" },
            { value: "windows", label: "Windows" },
          ]}
        />
      </div>
      {error ? (
        <div className="fade-in space-y-2 rounded-xl border border-line-2 px-3.5 py-3" role="alert">
          <p className="text-[12.5px] text-muted">Couldn&apos;t make a code for the command: {error}</p>
          <button type="button" onClick={retry} className="text-[12.5px] text-accent hover:underline">
            Try again
          </button>
        </div>
      ) : (
        <Command text={command} />
      )}
      <p className="-mt-1 text-[11.5px] leading-relaxed text-subtle">
        {os === "windows"
          ? "In PowerShell. roll's agent runs on Linux, so this sets it up in WSL (with systemd on, as Ubuntu has it), signs it in and keeps it running."
          : "It installs roll, signs this computer in, and keeps its agent running in the background, after a restart too."}
      </p>
      {code && <Waiting machine={machine} expiresAt={code.expires_at} />}
      <div>
        <button type="button" aria-expanded={manual || !!error} onClick={() => setManual((m) => !m)} className="inline-flex items-center gap-1 text-[12px] text-muted transition-colors hover:text-fg">
          <ChevronRight className={`size-3.5 transition-transform duration-200 motion-reduce:transition-none ${manual || error ? "rotate-90" : ""}`} /> Step by step instead
        </button>
        <Collapse open={manual || !!error}>
          <ManualSteps />
        </Collapse>
      </div>
    </>
  );
}

/** The command on one line, as a terminal shows it (it scrolls sideways), and its copy button; a placeholder of its size while the code is made. */
function Command({ text }: { text: string | null }) {
  const { copied, copy } = useCopy();
  const done = copied === "command";
  return (
    <div className="flex items-center gap-1 rounded-xl border border-line-2 bg-bg/70 py-1 pr-1 pl-3.5 inset-shadow-highlight">
      <span aria-hidden className="shrink-0 font-mono text-[12px] text-subtle select-none">
        $
      </span>
      {text ? (
        <code className="scroll-fade-x min-w-0 flex-1 overflow-x-auto py-2 pl-1 font-mono text-[12px] whitespace-nowrap [scrollbar-width:none] [&::-webkit-scrollbar]:hidden" aria-label="Command">
          {text}
        </code>
      ) : (
        <span className="min-w-0 flex-1 py-2 pl-1" aria-label="Making your command">
          <span className="skeleton block h-3.5 w-4/5 rounded" />
        </span>
      )}
      <button
        type="button"
        disabled={!text}
        onClick={() => text && copy("command", text)}
        className={`${primary} shrink-0 gap-1.5 px-3 py-1.5 text-[12.5px] transition-[transform,background-color,opacity] active:scale-[0.96] disabled:opacity-50`}
      >
        {done ? <Check className="size-3.5" strokeWidth={2.25} /> : <Copy className="size-3.5" />}
        {done ? "Copied" : "Copy"}
      </button>
    </div>
  );
}

/** What it waits for: the computer to sign in, then its agent to come online; and how long the code works. */
function Waiting({ machine, expiresAt }: { machine: Machine | undefined; expiresAt: number }) {
  const left = useCountdown(expiresAt);
  return (
    <div className="flex items-center gap-2.5 rounded-xl border border-line bg-fg/[0.02] px-3.5 py-2.5">
      <span aria-hidden className="relative grid size-2 shrink-0 place-items-center">
        <span className="absolute size-2 animate-ping rounded-full bg-accent/50 motion-reduce:animate-none" />
        <span className="size-1.5 rounded-full bg-accent" />
      </span>
      <p className="min-w-0 flex-1 truncate text-[12.5px] text-muted" role="status">
        <span className="shimmer">{machine ? `${machine.name} signed in: starting its agent…` : "Waiting for your computer…"}</span>
      </p>
      <span className="shrink-0 font-mono text-[11px] text-subtle tabular-nums" title="The code in the command works once, for 15 minutes; a new one is made then.">
        expires in {left}
      </span>
    </div>
  );
}

/** `m:ss` until `at`, ticking each second. */
function useCountdown(at: number): string {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, []);
  const s = Math.max(0, Math.round((at - now) / 1000));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
}

/** The computer is on: which one, and a way to it. */
function Connected({ machine, onOpen }: { machine: Machine; onOpen: () => void }) {
  const os = machine.info?.os ? osName(machine.info.os) : null;
  return (
    <>
      <div className="rise flex items-center gap-3 rounded-xl border border-line-2 bg-panel-2 px-3.5 py-3 inset-shadow-highlight" role="status">
        <span aria-hidden className="grid size-8 shrink-0 place-items-center rounded-full border border-ok/50 bg-ok/12 text-ok">
          <Check className="size-4" strokeWidth={2.25} />
        </span>
        <span className="min-w-0 leading-tight">
          <span className="block truncate text-[13.5px] font-[590] tracking-[-0.01em]">{machine.name} is connected</span>
          <span className="mt-0.5 block text-[12px] text-muted">{[os, "runs in the background, after a restart too"].filter(Boolean).join(" · ")}</span>
        </span>
      </div>
      <button type="button" onClick={onOpen} className={`fade-in ${primary} self-start`}>
        Open {machine.name}
      </button>
    </>
  );
}

/** The three commands, for people who don't pipe to sh: a code to approve, the daemon in a terminal. */
function ManualSteps() {
  const { copied, copy } = useCopy();
  const steps = [useInstallLine(), `roll agent login${apiFlag()}`, "roll agent service install"];
  return (
    <div className="space-y-2 pt-2.5">
      <ol className="space-y-1.5">
        {steps.map((cmd, i) => (
          <li key={cmd} className="flex items-center gap-1 rounded-lg border border-line bg-fg/[0.03] py-1.5 pr-1 pl-2.5">
            <span className="w-3 shrink-0 font-mono text-[10.5px] text-subtle">{i + 1}</span>
            <code className="min-w-0 flex-1 truncate font-mono text-[11.5px]" title={cmd}>
              {cmd}
            </code>
            <CopyButton id={cmd} text={cmd} copied={copied} onCopy={copy} />
          </li>
        ))}
      </ol>
      <p className="text-[12px] text-subtle">
        <code className="font-mono">roll agent login</code> prints a code and opens a page to approve it. The last step keeps the agent running in the background; <code className="font-mono">roll agent up</code> runs it in the terminal instead.
      </p>
      <Link href="/dashboard/agents/connect" className="inline-flex items-center gap-0.5 text-[12.5px] text-accent hover:underline">
        A code, or a machine token <ChevronRight className="size-3.5" />
      </Link>
    </div>
  );
}

function RentSandbox({ onCreated, dialog }: { onCreated?: (m: Machine) => void; dialog: boolean }) {
  const { owner, services, sandboxes, client } = useAgents();
  const notices = useAutomationsStore();
  const list = sandboxes?.list ?? null;
  const [size, setSize] = useState<string | null>(null);
  // A refusal by the plan of the account that would pay (a spend cap reached): named, with billing.
  const [limit, setLimit] = useState<PlanLimit | null>(null);
  const [name, setName] = useState("");
  const [more, setMore] = useState(false);
  const [keys, setKeys] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const profiles = useProfiles();
  const [picked, setPicked] = useState<string | null>(null);
  const [endpointKey, setEndpointKey] = useState("");
  const [pending, setPending] = useState<{ machine: Machine; profile: EndpointProfile; state: PendingApply } | null>(null);
  const cancel = useRef<(() => boolean) | null>(null);
  const mounted = useRef(true);
  const pendingRef = useRef(pending);
  pendingRef.current = pending;
  const chosen = list?.sizes.find((s) => s.name === size) ?? list?.sizes[0];
  const used = list?.sandboxes.length ?? 0;
  const full = list ? used >= list.max : false;
  // None, or the profile marked the default for new sandboxes, until one is picked.
  const profileId = picked ?? profiles?.find((p) => p.sandbox_default)?.id ?? NONE;
  const profile = profiles?.find((p) => p.id === profileId) ?? null;

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      // Closing the dialog gives up an endpoint still waiting for its sandbox; say so, quietly.
      const p = pendingRef.current;
      if (dialog && p && cancel.current?.()) {
        notices?.local({ level: "info", title: `${p.profile.name} wasn't set on ${p.machine.name}`, body: "Apply it from the machine's settings once it's up.", link: `#agents/settings/m:${p.machine.id}` });
      }
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  /** Set the profile on the new sandbox once it says hello (`applyWhenReady`), the key sealed then. */
  const applyLater = (m: Machine, p: EndpointProfile, key: string | undefined) => {
    setPending({ machine: m, profile: p, state: { state: "waiting" } });
    cancel.current = applyWhenReady(client, m.id, p, key, (state) => {
      if (mounted.current) {
        setPending({ machine: m, profile: p, state });
        if (state.state === "done") onCreated?.(state.machine);
      } else if (state.state !== "waiting" && state.state !== "applying") {
        // The paths went away (the canvas took their place): the outcome is a notice.
        notices?.local(
          state.state === "done"
            ? { level: "success", title: `${p.name} is set on ${m.name}` }
            : { level: "warning", title: `${p.name} wasn't set on ${m.name}`, body: state.state === "failed" ? state.error : "It didn't connect in time: apply it from the machine's settings.", link: `#agents/settings/m:${m.id}` },
        );
      }
    });
  };

  if (pending) return <Applying pending={pending} onDone={() => onCreated?.(pending.machine)} />;
  if (!services || (!list && !sandboxes?.error)) return <RentLoading />;
  if (!list || !list.enabled)
    return !list ? (
      <SandboxesProblem error={sandboxes?.error ?? { message: "Only the owner can rent sandboxes.", forbidden: true }} onRetry={() => sandboxes?.reload()} />
    ) : (
      <p className="rounded-xl border border-line px-3.5 py-3 text-[12.5px] text-muted">Sandboxes aren&apos;t on for this roll server.</p>
    );

  return (
    <form
      className="flex flex-col gap-3"
      onSubmit={async (e) => {
        e.preventDefault();
        if (!chosen) return;
        setBusy(true);
        setError(null);
        setLimit(null);
        try {
          const r = await services.sandboxes.create(owner, { name: name.trim() || undefined, size: chosen.name, env: sandboxEnv(keys) });
          // The key waits in the wait's closure only, until the sandbox's seal key comes.
          const key = profile && !profile.key_ref ? endpointKey.trim() || undefined : undefined;
          // Emptied in a commit of their own before the form gives way: it stays drawn while it
          // fades out, and it mustn't hold the keys then.
          flushSync(() => {
            setKeys({});
            setEndpointKey("");
          });
          // On the canvas at once; the stream keeps it up to date from here.
          client.enqueue({ type: "machine", cursor: 0, machine: r.machine });
          sandboxes?.reload();
          if (profile) applyLater(r.machine, profile, key);
          else onCreated?.(r.machine);
        } catch (err) {
          const l = planLimitOf(err);
          if (l) setLimit(l);
          else setError(err instanceof Error ? err.message : String(err));
        } finally {
          setBusy(false);
        }
      }}
    >
      <p className="text-[12.5px] leading-relaxed text-muted">Ready in about a minute, with Claude Code and Codex installed. It sleeps while its agents are idle and wakes when one needs it.</p>
      <SandboxSizePicker
        sizes={list.sizes}
        value={chosen?.name ?? null}
        onChange={setSize}
        aside={
          !list.unlimited && (
            <span className="text-[11.5px] text-subtle">
              {used} of {list.max} in use
            </span>
          )
        }
      />
      {/* What most people leave alone, folded: a name (one is made), API keys (logins from the canvas work too) and the endpoint (its default already picked, named here). */}
      <div>
        <button type="button" aria-expanded={more} onClick={() => setMore((m) => !m)} className="inline-flex max-w-full items-center gap-1 text-[12px] text-muted transition-colors hover:text-fg">
          <ChevronRight className={`size-3.5 shrink-0 transition-transform duration-200 motion-reduce:transition-none ${more ? "rotate-90" : ""}`} />
          <span>{profiles && profiles.length > 0 ? "Name, API keys and endpoint" : "Name and API keys"}</span>
          {profile && !more && <span className="truncate text-subtle">· {profile.name}</span>}
        </button>
        <Collapse open={more}>
          <div className="space-y-2 pt-2.5">
            <input value={name} onChange={(e) => setName(e.target.value)} placeholder="Name (one is made if left empty)" aria-label="Sandbox name" className={`${field} w-full`} />
            <div className="space-y-1.5" role="group" aria-label="Provider API keys">
              {PROVIDER_KEYS.map((k) => (
                <input
                  key={k.name}
                  type="password"
                  autoComplete="off"
                  value={keys[k.name] ?? ""}
                  onChange={(e) => setKeys((all) => ({ ...all, [k.name]: e.target.value }))}
                  placeholder={`${k.label} (${k.for}, optional)`}
                  aria-label={k.label}
                  className={`${field} w-full font-mono text-[12px] placeholder-shown:font-sans placeholder-shown:text-[12.5px]`}
                />
              ))}
              <p className="flex items-start gap-1.5 text-[11.5px] text-subtle">
                <KeyRound className="mt-0.5 size-3 shrink-0" /> Sent to the sandbox only; roll never shows them again. Or log in from its card once it&apos;s up.
              </p>
            </div>
            {profiles && profiles.length > 0 && (
              <div className="space-y-1.5" role="group" aria-label="Endpoint">
                <div className="flex items-center gap-2">
                  <span className="shrink-0 text-[12px] text-muted">Endpoint</span>
                  <Select
                    label="Endpoint"
                    className="min-w-0 flex-1"
                    value={profileId}
                    onChange={setPicked}
                    options={[{ value: NONE, label: "None" }, ...profiles.map((p) => ({ value: p.id, label: p.name, hint: p.sandbox_default ? "default" : KIND_LABEL[p.kind] }))]}
                  />
                </div>
                {profile && !profile.key_ref && (
                  <input
                    type="password"
                    autoComplete="off"
                    spellCheck={false}
                    value={endpointKey}
                    onChange={(e) => setEndpointKey(e.target.value)}
                    placeholder={`Key for ${profile.name} (optional)`}
                    aria-label="Endpoint key"
                    data-1p-ignore
                    className={`${field} w-full font-mono text-[12px] placeholder-shown:font-sans placeholder-shown:text-[12.5px]`}
                  />
                )}
                {profile && <p className="text-[11.5px] text-subtle">Set once the sandbox connects{profile.key_ref ? ", its key read from 1Password there" : ", the key sealed to it in your browser"}.</p>}
              </div>
            )}
          </div>
        </Collapse>
      </div>
      <NewSandboxGatewayNotice local={list.local} />
      {chosen && (
        <SandboxCheckout size={chosen}>
          <button type="submit" className={`${primary} shrink-0`} disabled={busy || full || !chosen}>
            {busy ? <span className="shimmer">Renting…</span> : "Rent sandbox"}
          </button>
        </SandboxCheckout>
      )}
      {full && <p className="text-[12px] text-muted">You have as many sandboxes as you can. Delete one to rent another.</p>}
      {error && <p className="text-[12px] text-danger">{error}</p>}
      {limit && <PlanLimitNote limit={limit} className="text-[12px]" />}
    </form>
  );
}

/** The form's shape while the sizes load: three cards and the price bar, so nothing jumps when they come. */
function RentLoading() {
  return (
    <div className="flex flex-col gap-3" aria-busy aria-label="Loading sizes">
      <span className="skeleton block h-3.5 w-3/4 rounded" />
      <div className="grid grid-cols-3 gap-2 pt-6">
        {[0, 1, 2].map((i) => (
          <span key={i} className="skeleton block h-[74px] rounded-xl" />
        ))}
      </div>
      <span className="skeleton block h-[58px] rounded-xl" />
    </div>
  );
}

const NONE = "__none";

/** The owner's endpoint profiles, for the new-sandbox form (`null` while loading or when they can't be read). */
function useProfiles(): EndpointProfile[] | null {
  const { owner, services } = useAgents();
  const [profiles, setProfiles] = useState<EndpointProfile[] | null>(null);
  useEffect(() => {
    let live = true;
    services?.endpoints
      .list(owner)
      .then((ps) => live && setProfiles(ps))
      .catch(() => live && setProfiles(null));
    return () => {
      live = false;
    };
  }, [services, owner]);
  return profiles;
}

/** A new sandbox waiting to take its endpoint: its steps (rented, connecting, "Setting up CLIProxyAPI…"), then how it went. */
function Applying({ pending: { machine, profile, state }, onDone }: { pending: { machine: Machine; profile: EndpointProfile; state: PendingApply }; onDone: () => void }) {
  const stuck = state.state === "failed" || state.state === "timeout";
  const waiting = state.state === "waiting";
  return (
    <>
      <p className="text-[12.5px] text-muted">{machine.name} is on the canvas, starting up.</p>
      <div className="space-y-2.5 rounded-xl border border-line bg-panel-2 px-3.5 py-3" role="status" aria-label="Setting up the endpoint">
        <Steps
          steps={[
            { label: `Rent ${machine.name}`, state: "done" },
            { label: state.state === "timeout" ? `${machine.name} didn't connect within 3 minutes` : `Wait for ${machine.name} to connect`, state: waiting ? "now" : state.state === "timeout" ? "failed" : "done" },
            { label: `Setting up ${profile.name}…`, state: waiting ? "next" : state.state === "failed" ? "failed" : stuck ? "next" : "now" },
          ]}
        />
        <p className="text-[11.5px] text-subtle">
          {state.state === "failed"
            ? state.error
            : stuck
              ? `Apply ${profile.name} from ${machine.name}'s settings once it's up.`
              : waiting
                ? `It's on the canvas already. Up to 3 minutes; then ${profile.name} is set on it, its key sealed to it here.`
                : `Sealing the key to ${machine.name} and setting ${profile.name}.`}
        </p>
      </div>
      {stuck && (
        <button type="button" onClick={onDone} className={`fade-in ${primary} self-start`}>
          Go to {machine.name}
        </button>
      )}
    </>
  );
}

/**
 * "Add machine" on the canvas: both paths in the shared dialog over it (focus kept inside and given
 * back; Escape or a press outside closes it, and it shrinks back out before it unmounts). It springs
 * in from what opened it, and its parts rise after it one by one (`entrance="spring"`).
 */
export function AddMachineDialog({ open = true, onExited, onClose, onCreated }: { open?: boolean; onExited?: () => void; onClose: () => void; onCreated: (m: Machine) => void }) {
  return (
    <Dialog open={open} onClose={onClose} onExited={onExited} entrance="spring" className="sm:w-[min(580px,100%)]" title="Add a machine" lead="Where its agents run: a sandbox roll hosts for you, or your own computer.">
      <AddMachinePaths onCreated={onCreated} dialog />
    </Dialog>
  );
}
