import { Check, ChevronRight, Cloud, Copy, KeyRound, Laptop } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { Link } from "@/components/link";
import { flushSync } from "react-dom";
import { osName, type EndpointProfile, type InstallCode, type Machine } from "@/lib/agents-api";
import { NewSandboxGatewayNotice } from "./gateway/machine";
import { KIND_LABEL } from "@/lib/agents-endpoints";
import { formatAsleep, formatHourly, formatRate, planLimitOf, tierNote, type PlanLimit, type SandboxOffer } from "@/lib/sandboxes-api";
import type { SandboxPrice } from "@/lib/agents-api";
import { PlanLimitNote, SandboxesProblem } from "./sandbox";
import { Connecting, CopyButton, primary, useCopy } from "../ui";
import { useAutomationsStore } from "./automations/shared";
import { useInstallLine } from "@/lib/install-line";
import { apiFlag } from "./connect";
import { applyWhenReady, type PendingApply } from "./endpoint-settings";
import { field } from "./settings-ui";
import { Segmented, Select } from "./ui";
import { Collapse } from "./animated-height";
import { Steps } from "./project-actions";
import { SlidePages } from "./slide-pages";
import { Dialog } from "./ui/dialog";
import { useAgents, useAgentsSnapshot } from "./use-agents";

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

/**
 * The two ways to get a machine on the canvas, side by side: connect your own computer, or rent a
 * sandbox roll hosts. `onCreated` gets a new sandbox's machine (it's on the canvas at once,
 * pulsing while it boots); with an endpoint profile picked, once the profile is set on it.
 * `dialog`: closing it is the user's (an endpoint still waiting for the sandbox is given up, with a
 * notice); elsewhere the wait goes on after the paths go away (the canvas replaces them).
 */
export function AddMachinePaths({ onCreated, dialog = false }: { onCreated?: (m: Machine) => void; dialog?: boolean }) {
  return (
    <div className="grid items-start gap-3 text-left sm:grid-cols-2">
      <RentSandbox onCreated={onCreated} dialog={dialog} />
      <ConnectComputer onCreated={onCreated} />
    </div>
  );
}

/** One way to add a machine. `page` names what it shows: a change crossfades in place (loading, the form, setting up). */
function Path({ icon, title, lead, page, children }: { icon: React.ReactNode; title: string; lead: string; page?: string; children: React.ReactNode }) {
  return (
    <section className="flex min-w-0 flex-col gap-3 rounded-xl border border-line-2 bg-panel p-4 shadow-card inset-shadow-highlight" aria-label={title}>
      <div className="flex items-center gap-2.5">
        <span className="grid size-7 shrink-0 place-items-center rounded-lg border border-line bg-panel-2 text-muted inset-shadow-highlight [&>svg]:size-3.5">{icon}</span>
        <h2 className="text-[14px] font-[590] tracking-[-0.02em]">{title}</h2>
      </div>
      <p className="relative text-[12.5px] leading-relaxed text-muted">
        <SlidePages as="span" page={lead} direction={0} className="block">
          {lead}
        </SlidePages>
      </p>
      {page === undefined ? (
        children
      ) : (
        <div className="relative">
          <SlidePages page={page} direction={0} className="flex flex-col gap-3">
            {children}
          </SlidePages>
        </div>
      )}
    </section>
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
  const icon = <Laptop className="size-4 text-muted" />;
  const title = "Connect your computer";

  if (machine?.online)
    return (
      <Path icon={icon} title={title} lead="Agents run on it with the logins already there (claude, codex). It connects out to roll: no ports, no tunnel." page="connected">
        <Connected machine={machine} onOpen={() => onCreated?.(machine)} />
      </Path>
    );

  const command = code && connectCommand(os, origin, code.code, api);
  return (
    <Path icon={icon} title={title} lead="Run this in a terminal on your computer. It installs roll, connects, and keeps the agent running in the background, from every login." page={code ? "ready" : error ? "error" : "loading"}>
      {code && command ? (
        <>
          <Segmented
            label="Your computer's system"
            value={os}
            onChange={setOs}
            className="self-start"
            options={[
              { value: "unix", label: "macOS and Linux" },
              { value: "windows", label: "Windows" },
            ]}
          />
          <Command text={command} />
          {os === "windows" && <p className="-mt-1 text-[11.5px] leading-relaxed text-subtle">In PowerShell. roll&apos;s agent runs on Linux, so this sets it up in WSL (with systemd on, as Ubuntu has it).</p>}
          <Waiting machine={machine} />
        </>
      ) : error ? (
        <div className="fade-in space-y-2" role="alert">
          <p className="text-[12.5px] text-muted">Couldn&apos;t make a code for the command: {error}</p>
          <button type="button" onClick={retry} className="text-[12.5px] text-accent hover:underline">
            Try again
          </button>
        </div>
      ) : (
        <div className="text-[12.5px] text-subtle">
          <Connecting shape="lines" rows={2} label="Making your command…" />
        </div>
      )}
      <div>
        <button type="button" aria-expanded={manual || !!error} onClick={() => setManual((m) => !m)} className="inline-flex items-center gap-1 text-[12px] text-muted transition-colors hover:text-fg">
          <ChevronRight className={`size-3.5 transition-transform duration-200 motion-reduce:transition-none ${manual || error ? "rotate-90" : ""}`} /> Step by step instead
        </button>
        <Collapse open={manual || !!error}>
          <ManualSteps />
        </Collapse>
      </div>
    </Path>
  );
}

/** The command, whole (it wraps), and its copy button. */
function Command({ text }: { text: string }) {
  const { copied, copy } = useCopy();
  const done = copied === "command";
  return (
    <div className="flex items-start gap-2 rounded-lg border border-line-2 bg-fg/[0.03] py-2 pr-1.5 pl-3 inset-shadow-highlight">
      <code className="min-w-0 flex-1 py-0.5 font-mono text-[11.5px] leading-relaxed break-all select-all" aria-label="Command">
        {text}
      </code>
      <button
        type="button"
        onClick={() => copy("command", text)}
        className="inline-flex shrink-0 items-center gap-1 rounded-md border border-line-2 bg-panel-2 px-2 py-1 text-[12px] font-[510] transition-[transform,background-color] duration-150 hover:bg-fg/[0.06] active:scale-[0.97]"
      >
        {done ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5 text-muted" />}
        {done ? "Copied" : "Copy"}
      </button>
    </div>
  );
}

/** What the dialog waits for: the computer to sign in, then its agent to come online. */
function Waiting({ machine }: { machine: Machine | undefined }) {
  return (
    <div className="space-y-0.5">
      <p className="flex items-center gap-2 text-[12.5px] text-muted" role="status">
        <span aria-hidden className="size-1.5 shrink-0 animate-pulse rounded-full bg-accent motion-reduce:animate-none" />
        <span className="shimmer">{machine ? `${machine.name} signed in: starting its agent…` : "Waiting for your computer…"}</span>
      </p>
      <p className="pl-3.5 text-[11.5px] text-subtle">The code in it works once, for 15 minutes.</p>
    </div>
  );
}

/** The computer is on: which one, and a way to it. */
function Connected({ machine, onOpen }: { machine: Machine; onOpen: () => void }) {
  const os = machine.info?.os ? osName(machine.info.os) : null;
  return (
    <>
      <div className="flex items-center gap-3 rounded-lg border border-line bg-panel-2 px-3 py-3 inset-shadow-highlight" role="status">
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

  const lead = "Ready in about a minute, with Claude Code and Codex installed. It sleeps while its agents are idle and wakes when one needs it.";
  if (pending)
    return (
      <Path icon={<Cloud className="size-4 text-muted" />} title="Rent a sandbox" lead={`${pending.machine.name} is on the canvas, starting up.`} page="applying">
        <Applying pending={pending} onDone={() => onCreated?.(pending.machine)} />
      </Path>
    );
  if (!services || (!list && !sandboxes?.error))
    return (
      <Path icon={<Cloud className="size-4 text-muted" />} title="Rent a sandbox" lead={lead} page="loading">
        <div className="text-[12.5px] text-subtle"><Connecting shape="lines" rows={2} label="Loading sizes…" /></div>
      </Path>
    );
  if (!list || !list.enabled)
    return (
      <Path icon={<Cloud className="size-4 text-muted" />} title="Rent a sandbox" lead={lead} page="off">
        {!list ? (
          <SandboxesProblem error={sandboxes?.error ?? { message: "Only the owner can rent sandboxes.", forbidden: true }} onRetry={() => sandboxes?.reload()} />
        ) : (
          <p className="rounded-lg border border-line bg-bg px-3 py-2 text-[12.5px] text-muted">Sandboxes aren&apos;t on for this roll server.</p>
        )}
      </Path>
    );

  return (
    <Path icon={<Cloud className="size-4 text-muted" />} title="Rent a sandbox" lead={lead} page="form">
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
        <fieldset className="min-w-0 space-y-1">
          <legend className="sr-only">Size</legend>
          {list.sizes.map((s) => (
            <SizeOption key={s.name} size={s} checked={s.name === chosen?.name} onChange={() => setSize(s.name)} />
          ))}
        </fieldset>
        {chosen && <PriceNote price={chosen.hourly} tier={chosen.tier} />}
        {/* What most people leave alone, folded: a name (one is made), and API keys (logins from the canvas work too). */}
        <button type="button" aria-expanded={more} onClick={() => setMore((m) => !m)} className="inline-flex items-center gap-1 self-start text-[12px] text-muted transition-colors hover:text-fg">
          <ChevronRight className={`size-3.5 transition-transform duration-200 motion-reduce:transition-none ${more ? "rotate-90" : ""}`} /> Name and API keys
        </button>
        {more && (
          <div className="fade-in space-y-1.5">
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
          </div>
        )}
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
        <NewSandboxGatewayNotice local={list.local} />
        <div className="flex items-center gap-2">
          <button type="submit" className={primary} disabled={busy || full || !chosen}>
            {busy ? <span className="shimmer">Renting…</span> : `Rent for ${formatHourly(chosen?.hourly)}`}
          </button>
          {!list.unlimited && (
            <span className="text-[11.5px] text-subtle">
              {used} of {list.max} in use
            </span>
          )}
        </div>
        {full && <p className="text-[12px] text-muted">You have as many sandboxes as you can. Delete one to rent another.</p>}
        {error && <p className="text-[12px] text-danger">{error}</p>}
        {limit && <PlanLimitNote limit={limit} className="text-[12px]" />}
      </form>
    </Path>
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
      <div className="space-y-2.5 rounded-lg border border-line bg-panel-2 px-3 py-2.5" role="status" aria-label="Setting up the endpoint">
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
 * What the chosen size is charged, under the sizes: an hour running, and an hour asleep (only its
 * disk). One price each, never what it's made of. The number on the button is the one people
 * check this against.
 */
export function PriceNote({ price, tier }: { price: SandboxPrice; tier?: SandboxOffer["tier"] }) {
  const mono = "font-mono text-muted";
  const asleep = formatAsleep(price);
  // A VM says what that buys, under its price.
  const vm = tier === "vm" && <span className="mt-0.5 block">{tierNote(tier)}.</span>;
  if (price.running.price_usd <= 0)
    return (
      <p className="text-[11.5px] text-subtle">
        Free: this server doesn&apos;t charge for its sandboxes.{vm}
      </p>
    );
  return (
    <p className="text-[11.5px] leading-relaxed text-subtle" aria-label="Price">
      <span className={mono}>{formatRate(price.running.price_usd)}</span> an hour while it runs. It sleeps when its agents are idle:{" "}
      {asleep ? (
        <>
          then <span className={mono}>{formatRate(price.stopped.price_usd)}</span> an hour for its disk.
        </>
      ) : (
        "then nothing."
      )}
      {vm}
    </p>
  );
}

/** One size, on one line: its name (VM marked), what it has, and its price running. */
export function SizeOption({ size, checked, onChange }: { size: SandboxOffer; checked: boolean; onChange: () => void }) {
  return (
    <label
      title={size.tier === "vm" ? tierNote(size.tier) : undefined}
      className={`flex min-w-0 cursor-pointer items-center gap-2.5 rounded-lg border px-2.5 py-2 text-[12.5px] transition-colors duration-150 has-focus-visible:outline-2 has-focus-visible:outline-accent/70 ${checked ? "border-accent/45 bg-accent/[0.06]" : "border-line hover:border-line-2 hover:bg-fg/[0.03]"}`}
    >
      <input type="radio" name="sandbox-size" checked={checked} onChange={onChange} className="sr-only" />
      <span aria-hidden className={`grid size-3.5 shrink-0 place-items-center rounded-full border transition-colors duration-150 ${checked ? "border-accent bg-accent" : "border-line-3"}`}>
        <span className={`size-1.5 rounded-full bg-white transition-transform duration-150 ${checked ? "scale-100" : "scale-0"}`} />
      </span>
      <span className="min-w-0 flex-1 leading-tight">
        <span className="block truncate font-[510]">{size.name}</span>
        <span className="block truncate font-mono text-[11px] text-subtle">
          {size.cpu} vCPU · {size.memory_gb} GB · {size.disk_gb} GB disk
        </span>
      </span>
      {size.tier === "vm" && <span className="shrink-0 rounded border border-line-2 px-1 font-mono text-[10px] text-muted">VM</span>}
      <span className="shrink-0 font-mono text-[11.5px]">{formatHourly(size.hourly)}</span>
    </label>
  );
}

/**
 * "Add machine" on the canvas: both paths in the shared dialog over it (focus kept inside and given
 * back; Escape or a press outside closes it, and it shrinks back out before it unmounts).
 */
export function AddMachineDialog({ open = true, onExited, onClose, onCreated }: { open?: boolean; onExited?: () => void; onClose: () => void; onCreated: (m: Machine) => void }) {
  return (
    <Dialog open={open} onClose={onClose} onExited={onExited} className="sm:w-[min(760px,100%)]" title="Add a machine" lead="Run agents on your own computer, or on a sandbox roll hosts for you.">
      <AddMachinePaths onCreated={onCreated} dialog />
    </Dialog>
  );
}
