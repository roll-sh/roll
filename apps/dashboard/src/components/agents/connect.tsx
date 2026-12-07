import { HorizonMark, RollMark } from "@roll/brand";
import { Check, KeyRound, Laptop, Server } from "lucide-react";
import { useEffect, useState } from "react";
import { agentsApi, type MintedMachine, type PendingLogin } from "@/lib/agents-api";
import { ApiError, codeApi, type Owner } from "@/lib/code-api";
import { useInstallLine } from "@/lib/install-line";
import { ROLL_API } from "@/lib/roll-api";
import { btn, CopyButton, ErrorNote, input, Panel, primary, useCopy } from "../ui";
import { Select } from "./ui/select";

/** What the CLI talks to when it isn't told (`roll --api`, `ROLL_API_URL`). */
const CLI_DEFAULT_API = "http://127.0.0.1:7070";

/** `--api <this roll>` when the CLI wouldn't find it on its own. */
export function apiFlag(api: string = ROLL_API): string {
  const a = api.replace(/\/+$/, "");
  return a === CLI_DEFAULT_API || !/^https?:\/\//.test(a) ? "" : ` --api ${a}`;
}

/** Save a minted machine token where `roll agent login` keeps its login, then start the daemon. */
export function tokenLogin(m: MintedMachine, masked: boolean, api: string = ROLL_API): string {
  const token = masked ? `${m.token.slice(0, 8)}…` : m.token;
  return `roll agent login${apiFlag(api)} --machine-token ${token}\nroll agent up`;
}


const OS_NAMES: Record<string, string> = { macos: "macOS", linux: "Linux", windows: "Windows", freebsd: "FreeBSD" };

/** "ada-laptop (ada-mbp, macOS)": what a pending login will be called (`--name`, else its hostname), and what it is. */
export function machineLabel(p: Pick<PendingLogin, "name" | "hostname" | "os">): string {
  const host = p.hostname?.replace(/\.local$/, "") || null;
  const who = p.name || host || "A machine";
  const about = [host !== who && host, p.os && (OS_NAMES[p.os] ?? p.os)].filter(Boolean);
  return about.length ? `${who} (${about.join(", ")})` : who;
}

/** Owners the signed-in caller can connect machines to: itself, or every owner for the admin. */
function useOwners() {
  const [owners, setOwners] = useState<string[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    (async () => {
      try {
        const info = await codeApi.info();
        const c = info.auth?.caller;
        if (c?.kind === "owner" && c.owner) return live && setOwners([c.owner]);
        const all: Owner[] = await codeApi.owners();
        if (live) setOwners(all.map((o) => o.name));
      } catch (e) {
        if (live) setError(e instanceof Error ? e.message : String(e));
      }
    })();
    return () => {
      live = false;
    };
  }, []);
  return { owners, error };
}

/** What a device login signs in: an agent machine (`roll agent login`) or a CI runner
 *  (`roll ci runner login`, which opens this page with `&for=ci-runner`). */
export type LoginKind = "machine" | "runner";

/** Each kind's lookup, decision and words: one page confirms both. */
const KINDS = {
  machine: {
    pending: (owner: string, code: string): Promise<PendingLogin> => agentsApi.pendingLogin(owner, code),
    approve: (owner: string, code: string, name?: string) => agentsApi.approveLogin(owner, code, name),
    deny: (owner: string, code: string) => agentsApi.denyLogin(owner, code),
    command: "roll agent login",
  },
  runner: {
    pending: async (owner: string, code: string): Promise<PendingLogin> => {
      const p = await codeApi.ciRunnerLogin(owner, code);
      return { ...p, hostname: p.hostname ?? null, os: p.os ?? null };
    },
    approve: async (owner: string, code: string, name?: string) => {
      await codeApi.approveCiRunnerLogin(owner, code, name);
    },
    deny: async (owner: string, code: string) => {
      await codeApi.denyCiRunnerLogin(owner, code);
    },
    command: "roll ci runner login",
  },
} as const;

/** The pending login a code is, of either kind: the hinted kind first. `null` when neither is
 *  waiting with it (a 404 from both); other failures throw. */
async function findLogin(owner: string, code: string, hint?: LoginKind): Promise<{ kind: LoginKind; pending: PendingLogin } | null> {
  const order: LoginKind[] = hint === "runner" ? ["runner", "machine"] : ["machine", "runner"];
  for (const kind of order) {
    try {
      return { kind, pending: await KINDS[kind].pending(owner, code) };
    } catch (e) {
      if (!(e instanceof ApiError && e.status === 404)) throw e;
    }
  }
  return null;
}

/**
 * `/app/agents/connect`: approve a device login (`roll agent login` and `roll ci runner login`
 * open this page with `?code=`), or add a machine: the install steps, a code typed in by hand, or
 * a token minted here.
 */
export function ConnectAgents({ code, kind }: { code?: string; kind?: LoginKind }) {
  return (
    <div className="mx-auto max-w-2xl space-y-6">
      <div className="flex items-center gap-3">
        <HorizonMark size={28} />
        <h1 className="text-2xl font-semibold tracking-[-0.045em]">{code ? (kind === "runner" ? "Register a CI runner" : "Connect a machine") : "Add a machine"}</h1>
      </div>
      {code ? <Approve code={code} hint={kind} /> : <AddMachine />}
    </div>
  );
}

function Approve({ code, hint }: { code: string; hint?: LoginKind }) {
  const { owners, error: ownersError } = useOwners();
  const [owner, setOwner] = useState<string>("");
  const [name, setName] = useState("");
  const [state, setState] = useState<"ready" | "approving" | "approved" | "denied" | "gone">("ready");
  const [error, setError] = useState<string | null>(null);
  // Which machine asks, and what for, looked up before anyone approves (null while it loads, or
  // if it can't be).
  const [found, setFound] = useState<{ kind: LoginKind; pending: PendingLogin } | null>(null);
  const kind: LoginKind = found?.kind ?? hint ?? "machine";
  const pending = found?.pending ?? null;
  useEffect(() => {
    if (owners?.length && !owner) setOwner(owners[0]);
  }, [owners, owner]);
  useEffect(() => {
    if (!owner) return;
    let live = true;
    findLogin(owner, code, hint)
      .then((f) => {
        if (!live) return;
        // Nothing is waiting with this code; other failures leave the approval as it was.
        if (f) setFound(f);
        else setState("gone");
      })
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [owner, code, hint]);

  const act = async (approve: boolean) => {
    setState(approve ? "approving" : "ready");
    setError(null);
    try {
      if (approve) await KINDS[kind].approve(owner, code, name.trim() || undefined);
      else await KINDS[kind].deny(owner, code);
      setState(approve ? "approved" : "denied");
    } catch (e) {
      // 404: no login is waiting with this code (it expired, or was used).
      if (e instanceof ApiError && e.status === 404) setState("gone");
      else {
        setError(e instanceof Error ? e.message : String(e));
        setState("ready");
      }
    }
  };

  if (state === "gone")
    return (
      <Panel title="This code isn't waiting any more">
        <p className="px-5 py-4 text-[13px] text-muted">
          It expired or was already used. Run <code className="font-mono text-fg">{KINDS[kind].command}</code> again on the machine.
        </p>
      </Panel>
    );
  if (state === "approved" && kind === "runner")
    return (
      <Panel title="Registered">
        <div className="flex items-center gap-4 px-5 py-5">
          <RollMark size={56} state="success" />
          <div className="space-y-2 text-[13px]">
            <p>
              The machine is one of <span className="font-mono">{owner}</span>&apos;s CI runners. <code className="font-mono">roll ci runner login</code> saved its token
              there; start it with <code className="font-mono">roll ci runner up --token-file …</code>.
            </p>
            <p className="text-muted">
              It runs nothing until a repository enables it: <code className="font-mono">roll ci runner enable {owner}/&lt;repo&gt; {name.trim() || pending?.name || "<runner>"}</code>
            </p>
          </div>
        </div>
      </Panel>
    );
  if (state === "approved")
    return (
      <Panel title="Connected">
        <div className="flex items-center gap-4 px-5 py-5">
          <RollMark size={56} state="success" />
          <div className="space-y-2 text-[13px]">
            <p>
              The machine is signed in to <span className="font-mono">{owner}</span>. Start it with <code className="font-mono">roll agent up</code> and it shows up with
              your agents.
            </p>
            <a href="#agents" className="text-accent hover:underline">
              Open your agents
            </a>
          </div>
        </div>
      </Panel>
    );
  if (state === "denied")
    return (
      <Panel title="Denied">
        <p className="px-5 py-4 text-[13px] text-muted">{kind === "runner" ? "The runner wasn't registered." : "The machine wasn't connected."} Its login fails right away.</p>
      </Panel>
    );

  return (
    <Panel
      title={
        kind === "runner"
          ? pending
            ? `Register ${machineLabel(pending)} as a CI runner?`
            : "A machine wants to be a CI runner"
          : pending
            ? `Approve ${machineLabel(pending)}?`
            : "A machine wants to connect"
      }
    >
      <div className="space-y-4 px-5 py-4">
        <div className="flex items-center gap-3">
          {kind === "runner" ? <Server className="size-5 text-muted" /> : <Laptop className="size-5 text-muted" />}
          <p className="text-[13px] text-muted">
            Check that this code matches the one <code className="font-mono">{KINDS[kind].command}</code> printed.
          </p>
          <span className="ml-auto shrink-0 rounded-lg border border-line px-3 py-1.5 font-mono text-[15px] tracking-[0.12em]">{code}</span>
        </div>
        {kind === "runner" ? (
          <p className="text-[13px] text-muted">
            It becomes one of the owner&apos;s CI runners. It will run the checks of the owner&apos;s repositories that enable it, with their code, and receive the secret
            values of the secrets environments those repositories let it receive. Approve only a machine dedicated to CI that you trust with that code and those values.
          </p>
        ) : (
          <p className="text-[13px] text-muted">The machine runs agents for the owner you pick, with that owner&apos;s projects and threads.</p>
        )}
        <div className="grid gap-3 sm:grid-cols-2">
          <label className="block space-y-1">
            <span className="text-[12px] text-subtle">Owner</span>
            <Select label="Owner" value={owner || null} onChange={setOwner} disabled={!owners?.length} options={(owners ?? []).map((o) => ({ value: o, label: o }))} className="h-9" />
          </label>
          <label className="block space-y-1">
            <span className="text-[12px] text-subtle">Name (optional)</span>
            <input
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder={pending?.name ?? "its hostname"}
              aria-label={kind === "runner" ? "Runner name" : "Machine name"}
              className={`${input} w-full`}
            />
          </label>
        </div>
        <div className="flex gap-2">
          <button className={primary} disabled={!owner || state !== "ready"} onClick={() => void act(true)}>
            {state === "approving" ? (
              <span className="shimmer">{kind === "runner" ? "Registering…" : "Connecting…"}</span>
            ) : kind === "runner" ? (
              "Register runner"
            ) : (
              "Connect machine"
            )}
          </button>
          <button className={btn} disabled={!owner || state !== "ready"} onClick={() => void act(false)}>
            Deny
          </button>
        </div>
        <ErrorNote error={error ?? ownersError} />
      </div>
    </Panel>
  );
}

function AddMachine() {
  const { owners, error: ownersError } = useOwners();
  const { copied, copy } = useCopy();
  const [owner, setOwner] = useState("");
  const [name, setName] = useState("");
  const [typed, setTyped] = useState("");
  const [minted, setMinted] = useState<MintedMachine | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    if (owners?.length && !owner) setOwner(owners[0]);
  }, [owners, owner]);

  const steps = [useInstallLine(), `roll agent login${apiFlag()}`, "roll agent up"];
  return (
    <>
      <Panel title="On the machine">
        <ol className="space-y-3 px-5 py-4 text-[13px]">
          {[
            ["Install the roll CLI (it brings the agent daemon).", steps[0]],
            ["Sign in. It prints a code and opens this page to approve it.", steps[1]],
            ["Start the daemon. It connects out to roll: no ports, no tunnel.", steps[2]],
          ].map(([what, cmd], i) => (
            <li key={cmd} className="space-y-1.5">
              <p className="text-muted">
                <span className="mr-2 font-mono text-subtle">{i + 1}</span>
                {what}
              </p>
              <div className="flex items-center gap-1 rounded-lg border border-line bg-bg px-3 py-2">
                <code className="min-w-0 flex-1 break-all font-mono text-[12px]">{cmd}</code>
                <CopyButton id={cmd} text={cmd} copied={copied} onCopy={copy} />
              </div>
            </li>
          ))}
        </ol>
        <p className="border-t border-line px-5 py-3 text-[12px] text-subtle">
          Agents use the logins already on the machine (<code className="font-mono">claude</code>, <code className="font-mono">codex</code>). roll never sees those credentials.
        </p>
      </Panel>

      <Panel title="Have a code?">
        <form
          className="flex gap-2 px-5 py-4"
          onSubmit={(e) => {
            e.preventDefault();
            const c = typed.trim().toUpperCase();
            if (c) window.location.assign(`/app/agents/connect?code=${encodeURIComponent(c)}`);
          }}
        >
          <input value={typed} onChange={(e) => setTyped(e.target.value)} placeholder="ABCD-EFGH" aria-label="Code" className={`${input} flex-1 font-mono tracking-[0.1em] uppercase`} />
          <button type="submit" className={primary} disabled={!typed.trim()}>
            Continue
          </button>
        </form>
      </Panel>

      <Panel title="Or make a machine token here" aside={<KeyRound className="size-4 text-subtle" />}>
        {minted ? (
          <div className="space-y-3 px-5 py-4 text-[13px]">
            <p className="flex items-center gap-2">
              <Check className="size-4 text-ok" /> <span className="font-medium">{minted.machine.name}</span> added. The token is shown once:
            </p>
            <div className="flex items-center gap-1 rounded-lg border border-line bg-bg px-3 py-2">
              <code className="min-w-0 flex-1 break-all font-mono text-[12px]">{minted.token}</code>
              <CopyButton id="token" text={minted.token} copied={copied} onCopy={copy} />
            </div>
            <p className="text-muted">On the machine, sign in with it (no code to confirm), then start the daemon:</p>
            <div className="flex items-start gap-1 rounded-lg border border-line bg-bg px-3 py-2">
              <pre className="min-w-0 flex-1 overflow-x-auto font-mono text-[11.5px] leading-relaxed">{tokenLogin(minted, true)}</pre>
              <CopyButton id="cmd" text={tokenLogin(minted, false)} copied={copied} onCopy={copy} />
            </div>
            <p className="text-[12px] text-subtle">
              Scripts and containers can set <code className="font-mono">ROLL_AGENT_TOKEN</code> instead of passing the flag.
            </p>
          </div>
        ) : (
          <form
            className="flex flex-wrap gap-2 px-5 py-4"
            onSubmit={async (e) => {
              e.preventDefault();
              setBusy(true);
              setError(null);
              try {
                setMinted(await agentsApi.addMachine(owner, name.trim()));
              } catch (err) {
                setError(err instanceof Error ? err.message : String(err));
              } finally {
                setBusy(false);
              }
            }}
          >
            {owners && owners.length > 1 && (
              <Select label="Owner" value={owner || null} onChange={setOwner} options={owners.map((o) => ({ value: o, label: o }))} className="h-9 w-auto" />
            )}
            <input value={name} onChange={(e) => setName(e.target.value)} placeholder="Machine name, e.g. build-box" aria-label="Machine name" className={`${input} min-w-0 flex-1`} />
            <button type="submit" className={primary} disabled={busy || !owner || !name.trim()}>
              {busy ? <span className="shimmer">Adding…</span> : "Add machine"}
            </button>
          </form>
        )}
        <div className="px-5 pb-4">
          <ErrorNote error={error ?? ownersError} />
        </div>
      </Panel>
    </>
  );
}
