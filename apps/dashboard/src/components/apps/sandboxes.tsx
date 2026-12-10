import { Play, Plus, TerminalSquare, Trash2 } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { appsApi, type Sandbox, type SandboxRun } from "@/lib/apps-api";
import { btn, Connecting, ErrorNote, input, Panel, primary } from "../ui";
import { usePageVisible } from "./live";
import { mb, message, since, SureButton, until, type Runner } from "./shared";

/** What a sandbox comes in (the API's ranges: 0.25–4 vCPUs, 256–8192 MB, a minute to a day). */
const SANDBOX_CPU = [0.25, 0.5, 1, 2, 4];
const SANDBOX_MEMORY = [256, 512, 1024, 2048, 4096, 8192];
const LIFETIMES: { label: string; s: number }[] = [
  { label: "10 minutes", s: 600 },
  { label: "1 hour", s: 3600 },
  { label: "6 hours", s: 21600 },
  { label: "1 day", s: 86400 },
];

/** A sandbox is up until its end; past it, the owner's minute sweep takes it. */
function SandboxState({ sandbox, now }: { sandbox: Sandbox; now: number }) {
  const up = sandbox.expires_at > now;
  return (
    <span className={`inline-flex items-center gap-1.5 text-[12px] ${up ? "text-fg" : "text-muted"}`}>
      <i className={`size-1.5 shrink-0 rounded-full ${up ? "bg-ok" : "bg-subtle"}`} />
      {up ? "running" : "ending"}
    </span>
  );
}

/** A command's answer: its exit code, then what it wrote (stderr in the danger tone). */
function RunOutput({ run }: { run: SandboxRun }) {
  const failed = run.exit_code !== 0;
  return (
    <div className="rise space-y-2" aria-label="The command's output">
      <p className={`font-mono text-[12px] ${failed ? "text-danger" : "text-muted"}`}>{run.exit_code === null ? "killed at its timeout" : `exit ${run.exit_code}`}</p>
      {(run.stdout || run.stderr) && (
        <pre className="max-h-72 overflow-auto rounded-lg border border-line bg-bg px-3 py-2 font-mono text-[11.5px] leading-[1.6] whitespace-pre-wrap [overflow-wrap:anywhere]">
          {run.stdout}
          {run.stderr && <span className="text-danger">{run.stderr}</span>}
        </pre>
      )}
      {run.truncated && <p className="text-[12px] text-muted">More than 1 MiB of output: the rest was dropped.</p>}
    </div>
  );
}

/**
 * An environment's sandboxes (`roll apps sandbox`): short-lived containers to run commands in,
 * apart from the environment unless asked. Listed with when each started and ends; one can be
 * started, given a command, or stopped and removed now.
 */
export function SandboxesPanel({ service, env, runner }: { service: string; env: string; runner: Runner }) {
  const [list, setList] = useState<Sandbox[] | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  const [now, setNow] = useState(() => Date.now());
  const [adding, setAdding] = useState(false);
  const [image, setImage] = useState("");
  const [ttl, setTtl] = useState(600);
  const [cpu, setCpu] = useState(0.5);
  const [memory, setMemory] = useState(512);
  const [variables, setVariables] = useState(false);
  const [onNetwork, setOnNetwork] = useState(false);
  // The sandbox a command goes to, the command, and its last answer.
  const [open, setOpen] = useState<string | null>(null);
  const [command, setCommand] = useState("");
  const [ran, setRan] = useState<{ sandbox: string; run: SandboxRun } | null>(null);
  const visible = usePageVisible();

  const load = useCallback(
    () =>
      appsApi.sandboxes(service, env).then(
        (s) => {
          setList(s);
          setNow(Date.now());
          setFailed(null);
        },
        (e: unknown) => setFailed(message(e)),
      ),
    [service, env],
  );
  useEffect(() => {
    void load();
  }, [load]);
  // While any is up, the list is read again now and then: one that ended goes by itself.
  const some = (list?.length ?? 0) > 0;
  useEffect(() => {
    if (!some || !visible) return;
    const t = setInterval(() => void load(), 15_000);
    return () => clearInterval(t);
  }, [some, visible, load]);

  const start = () =>
    runner.run("sandbox", async () => {
      const made = await appsApi.createSandbox(service, env, {
        ...(image.trim() ? { image: image.trim() } : {}),
        ttl_s: ttl,
        cpu,
        memory_mb: memory,
        variables,
        network: onNetwork ? "environment" : "none",
      });
      setAdding(false);
      setImage("");
      setOpen(made.id);
      await load();
    });
  const exec = (id: string) =>
    runner.run("sandbox-command", async () => {
      setRan(null);
      setRan({ sandbox: id, run: await appsApi.sandboxExec(service, env, id, { command: command.trim() }) });
    });

  return (
    <Panel
      title="Sandboxes"
      aside={
        <button type="button" className={btn} aria-expanded={adding} disabled={(list?.length ?? 0) >= 10} title={(list?.length ?? 0) >= 10 ? "At most ten an environment" : undefined} onClick={() => setAdding((a) => !a)}>
          <Plus className="size-3.5" /> New sandbox
        </button>
      }
    >
      <p className="px-5 pt-4 text-[13px] text-muted">
        Short-lived containers to run commands in, for code nobody vetted or a quick try: the live image or a public one, with none of {env}'s variables or network unless asked, removed at their end.
        Starting one, running a command and removing one take an admin.
      </p>

      {adding && (
        <form
          className="rise mx-5 mt-4 space-y-3 rounded-lg border border-line bg-bg p-4"
          onSubmit={(e) => {
            e.preventDefault();
            void start();
          }}
        >
          <div className="flex flex-wrap items-end gap-3">
            <label className="flex w-full min-w-0 flex-col gap-1 text-[12px] text-muted sm:w-auto sm:flex-1">
              Image
              <input value={image} onChange={(e) => setImage(e.target.value)} placeholder="the live deployment's; or a public one: python:3.13-slim" spellCheck={false} className={`${input} min-w-0 font-mono text-[12px]`} />
            </label>
            <label className="flex flex-col gap-1 text-[12px] text-muted">
              Up for
              <select value={ttl} onChange={(e) => setTtl(Number(e.target.value))} className={`${input} text-[12px]`}>
                {LIFETIMES.map((l) => (
                  <option key={l.s} value={l.s}>
                    {l.label}
                  </option>
                ))}
              </select>
            </label>
            <label className="flex flex-col gap-1 text-[12px] text-muted">
              vCPU
              <select value={cpu} onChange={(e) => setCpu(Number(e.target.value))} className={`${input} font-mono text-[12px]`}>
                {SANDBOX_CPU.map((c) => (
                  <option key={c} value={c}>
                    {c}
                  </option>
                ))}
              </select>
            </label>
            <label className="flex flex-col gap-1 text-[12px] text-muted">
              Memory
              <select value={memory} onChange={(e) => setMemory(Number(e.target.value))} className={`${input} font-mono text-[12px]`}>
                {SANDBOX_MEMORY.map((m) => (
                  <option key={m} value={m}>
                    {mb(m)}
                  </option>
                ))}
              </select>
            </label>
          </div>
          <div className="flex flex-wrap items-center gap-x-4 gap-y-2 text-[12px] text-muted">
            <label className="inline-flex items-center gap-1.5" title="As a console has them: its links' databases are reached through them">
              <input type="checkbox" checked={variables} onChange={(e) => setVariables(e.target.checked)} />
              The live deployment's variables and files
            </label>
            <label className="inline-flex items-center gap-1.5" title="Off: a network of its own, the internet and nothing of the project">
              <input type="checkbox" checked={onNetwork} onChange={(e) => setOnNetwork(e.target.checked)} />
              On {env}'s network
            </label>
            <span className="ml-auto flex gap-2">
              <button type="button" className={btn} onClick={() => setAdding(false)}>
                Cancel
              </button>
              <button type="submit" className={primary} disabled={runner.busy !== null}>
                {runner.busy === "sandbox" ? <span className="shimmer">Starting…</span> : "Start"}
              </button>
            </span>
          </div>
        </form>
      )}

      <div className="px-5 pb-5">
        {failed && <ErrorNote error={`Its sandboxes couldn't be read: ${failed}`} />}
        {!list && !failed && <Connecting shape="lines" rows={2} label="Loading sandboxes…" />}
        {list && list.length === 0 && (
          <p className="mt-4 flex items-center gap-2 text-[13px] text-subtle">
            <TerminalSquare className="size-3.5 shrink-0" /> None running.
          </p>
        )}
        {list && list.length > 0 && (
          <ul className="mt-4 divide-y divide-line rounded-lg border border-line" aria-label="Sandboxes">
            {list.map((s) => (
              <li key={s.id}>
                <div className="flex flex-wrap items-center gap-x-4 gap-y-1 px-3 py-2.5">
                  <SandboxState sandbox={s} now={now} />
                  <span className="min-w-0 flex-1 basis-48">
                    <span className="block truncate font-mono text-[12px]" title={s.image}>
                      {s.image}
                    </span>
                    <span className="block truncate font-mono text-[11px] text-subtle">
                      {s.id} · {s.cpu} vCPU · {mb(s.memory_mb)} · {s.network === "environment" ? `${env}'s network` : "a network of its own"}
                      {s.variables ? " · its variables" : ""}
                    </span>
                  </span>
                  <span className="text-[11.5px] text-subtle" title={new Date(s.created_at).toLocaleString()}>
                    started {since(s.created_at, now)}
                  </span>
                  <span className="text-[11.5px] text-muted" title={new Date(s.expires_at).toLocaleString()}>
                    {s.expires_at > now ? `ends ${until(s.expires_at, now)}` : "at its end"}
                  </span>
                  <span className="flex items-center gap-1">
                    <button type="button" className={btn} aria-expanded={open === s.id} disabled={s.expires_at <= now} onClick={() => setOpen((o) => (o === s.id ? null : s.id))}>
                      <Play className="size-3.5" /> Run
                    </button>
                    <SureButton
                      className="min-h-6 min-w-6 p-1 text-subtle hover:text-fg disabled:opacity-40"
                      label={`Stop and remove ${s.id}`}
                      title="Stop and remove it now"
                      sure="Sure? Remove"
                      disabled={runner.busy !== null}
                      onSure={() =>
                        runner.run("sandbox", async () => {
                          await appsApi.deleteSandbox(service, env, s.id);
                          if (open === s.id) setOpen(null);
                          await load();
                        })
                      }
                    >
                      <Trash2 className="size-3.5" />
                    </SureButton>
                  </span>
                </div>
                {open === s.id && (
                  <div className="rise space-y-3 border-t border-line bg-bg px-3 py-3">
                    <form
                      className="flex gap-2"
                      onSubmit={(e) => {
                        e.preventDefault();
                        if (command.trim()) void exec(s.id);
                      }}
                    >
                      <input autoFocus value={command} onChange={(e) => setCommand(e.target.value)} placeholder="python -c 'print(1 + 1)'" aria-label={`Command to run in ${s.id}`} spellCheck={false} className={`${input} min-w-0 flex-1 font-mono text-[12px]`} />
                      <button type="submit" className={primary} disabled={!command.trim() || runner.busy !== null}>
                        {runner.busy === "sandbox-command" ? <span className="shimmer">Running…</span> : "Run"}
                      </button>
                    </form>
                    {ran?.sandbox === s.id && <RunOutput run={ran.run} />}
                  </div>
                )}
              </li>
            ))}
          </ul>
        )}
        <p className="mt-4 text-[12px] text-muted">
          From a terminal: <code className="font-mono text-fg">roll apps sandbox create -s {service} -e {env}</code>, then <code className="font-mono text-fg">roll apps sandbox exec &lt;id&gt; -- &lt;command&gt;</code>.
        </p>
      </div>
    </Panel>
  );
}
