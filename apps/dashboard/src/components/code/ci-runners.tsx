import { Plus, Server, Trash2 } from "lucide-react";
import { useCallback, useEffect, useLayoutEffect, useState, type ReactNode } from "react";
import { Link } from "@/components/link";
import { codeApi, type CiRunner, type CiRunnerOption, type Repo, type RepoRunners } from "@/lib/code-api";
import { machineLine, runnersHref, runnerSetup, runnerState, STATE_LABEL, validRunnerName, type RunnerState } from "@/lib/ci-runners";
import { ROLL_API } from "@/lib/roll-api";
import { Dialog } from "../agents/ui/dialog";
import { Picker } from "../agents/ui/picker";
import { ago, btn, Connecting, CopyButton, danger, input, LoadError, Panel, primary, Switch, useCopy } from "../ui";
import { Problem } from "./connect-host";
import { Sheet } from "./shared";

/**
 * roll CI on the owner's own machines (docs/code/ci-runners.md). The owner's managers register and
 * revoke runners on the owner's settings (`OwnerRunners`); a repository's managers choose which of
 * them run its checks, with which secrets environments, and whether its checks fall back to roll's
 * own runner, in the repository's settings (`RepoRunnersSection`).
 */

const errText = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** How often a list re-reads who's online (the API counts a runner online for a minute after its link was heard). */
const REFRESH_MS = 15_000;

const DOT: Record<RunnerState, string> = {
  online: "bg-ok",
  offline: "border border-line-3",
  never: "border border-dashed border-line-3",
  revoked: "bg-danger",
};

function StateDot({ state }: { state: RunnerState }) {
  return (
    <span className="inline-flex items-center gap-1.5 text-[11.5px] text-muted">
      <span aria-hidden className={`size-2 shrink-0 rounded-full ${DOT[state]}`} />
      {STATE_LABEL[state]}
    </span>
  );
}

function RunnerIcon() {
  return (
    <span className="mt-0.5 grid size-7 shrink-0 place-items-center rounded-md border border-line-2 bg-raised text-muted inset-shadow-highlight">
      <Server className="size-3.5" strokeWidth={1.5} />
    </span>
  );
}

// ── the owner's runners ──

/**
 * An owner's runners: register one (its token shown once, in the dialog, with the commands that
 * start it), each one's state and machine, the repositories that enabled it, and revoking it. Only
 * someone who manages the owner sees this.
 */
export function OwnerRunners({ owner }: { owner: string }) {
  const [runners, setRunners] = useState<CiRunner[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [version, setVersion] = useState(0);
  const [registering, setRegistering] = useState(false);
  const reload = useCallback(() => setVersion((v) => v + 1), []);

  useEffect(() => {
    let alive = true;
    const read = () =>
      codeApi.ciRunners(owner).then(
        (r) => alive && (setRunners(r.runners), setError(null)),
        (e) => alive && setError(errText(e)),
      );
    void read();
    const t = setInterval(() => document.visibilityState === "visible" && void read(), REFRESH_MS);
    return () => {
      alive = false;
      clearInterval(t);
    };
  }, [owner, version]);

  // A page kept alive but hidden (<Activity>) drops the dialog, and with it the token.
  useLayoutEffect(() => () => setRegistering(false), []);

  // Revoked ones come from the API (the last 7 days'), after the live ones.
  const shown = runners ?? [];
  return (
    <section id="ci-runners" className="scroll-mt-24">
      <Panel
        title="CI runners"
        aside={
          <button type="button" onClick={() => setRegistering(true)} className={btn}>
            <Plus className="size-3.5" /> Register a runner
          </button>
        }
      >
        <p className="border-b border-line px-5 py-3 text-[12.5px] leading-relaxed text-muted">
          A runner is one of {owner}&apos;s own machines that runs its repositories&apos; checks for roll CI, each check in a hardened container of that
          machine&apos;s Docker. A run there costs nothing from roll. A repository&apos;s managers choose which runners its checks go to, in its settings.{" "}
          <span className="text-subtle">Run one on a machine dedicated to CI: a check that breaks out of its container reaches the machine.</span>
        </p>
        {error && runners ? (
          <div className="border-b border-line px-5 py-3">
            <Problem>{error}</Problem>
          </div>
        ) : null}
        {runners === null ? (
          error ? (
            <LoadError what="runners" error={error} onRetry={reload} />
          ) : (
            <div className="px-5 py-4">
              <Connecting shape="lines" rows={2} label="Reading runners…" />
            </div>
          )
        ) : shown.length === 0 ? (
          <p className="px-5 py-4 text-[12px] text-subtle">
            No runners yet. Register one, then start it on the machine with <span className="font-mono">roll ci runner up</span>.
          </p>
        ) : (
          <ul aria-label="Runners">
            {shown.map((r) => (
              <OwnerRunnerRow key={r.id} owner={owner} runner={r} onRevoked={reload} />
            ))}
          </ul>
        )}
      </Panel>
      <RegisterDialog
        owner={owner}
        open={registering}
        onClose={() => setRegistering(false)}
        onRegistered={(r) => {
          setRunners((l) => (l ? [...l.filter((x) => x.id !== r.id), r] : [r]));
          reload();
        }}
      />
    </section>
  );
}

/** "last seen 3h ago" for a runner that isn't online now and was heard before. */
function lastSeen(r: { online: boolean; last_seen_at: number | null }): string | null {
  return !r.online && r.last_seen_at ? `last seen ${ago(r.last_seen_at)}` : null;
}

function OwnerRunnerRow({ owner, runner: r, onRevoked }: { owner: string; runner: CiRunner; onRevoked: () => void }) {
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const revoked = r.revoked;
  const state = runnerState(r);
  const seen = lastSeen(r);
  const revoke = async () => {
    setBusy(true);
    setError(null);
    try {
      await codeApi.revokeCiRunner(owner, r.id);
      setConfirming(false);
      onRevoked();
    } catch (e) {
      setError(errText(e));
    }
    setBusy(false);
  };
  return (
    <li className={`border-b border-line px-5 py-3.5 last:border-0 ${revoked ? "opacity-70" : ""}`}>
      <div className="flex items-start gap-3">
        <RunnerIcon />
        <div className="min-w-0 flex-1">
          <p className="flex flex-wrap items-baseline gap-x-2.5 gap-y-0.5 text-[13px]">
            <span className="font-mono font-medium">{r.name}</span>
            <StateDot state={state} />
          </p>
          <p className="mt-0.5 text-[11.5px] break-words text-subtle">
            {revoked
              ? `Revoked${r.revoked_by ? ` by ${r.revoked_by}` : ""}${r.revoked_at ? ` ${ago(r.revoked_at)}` : ""}: its token stopped working and its link closed. Its passes no longer count anywhere.`
              : r.machine
                ? machineLine(r.machine)
                : "It hasn't connected yet: start it on the machine with roll ci runner up."}
          </p>
          {!revoked && r.machine?.docker_error && <p className="mt-1 text-[11.5px] break-words text-danger">Docker: {r.machine.docker_error}</p>}
          <p className="mt-0.5 text-[11.5px] text-subtle">
            <span className="font-mono">{r.id}</span> · registered by {r.registered_by} · {ago(r.created_at)}
            {seen && ` · ${seen}`}
          </p>
          {!revoked && (
            <div className="mt-2 flex flex-wrap items-center gap-1.5">
              {r.repos.length === 0 ? (
                <span className="text-[11.5px] text-subtle">No repository runs its checks here yet: enable it in a repository&apos;s settings.</span>
              ) : (
                r.repos.map((full) => (
                  <Link
                    key={full}
                    href={`/${full}/settings#runners`}
                    className="rounded-md border border-line-2 px-1.5 py-0.5 font-mono text-[11px] text-muted transition-colors hover:border-line-3 hover:text-fg"
                  >
                    {full}
                  </Link>
                ))
              )}
            </div>
          )}
        </div>
        {!revoked && !confirming && (
          <button type="button" onClick={() => setConfirming(true)} className={`${btn} shrink-0 hover:border-danger/50 hover:text-danger`} aria-label={`Revoke ${r.name}`}>
            <Trash2 className="size-3.5" strokeWidth={1.5} /> <span className="hidden sm:inline">Revoke</span>
          </button>
        )}
      </div>
      {confirming && (
        <div className="rise mt-3 rounded-lg border border-danger/40 bg-danger/5 p-3.5 text-[12.5px] leading-relaxed text-muted">
          <p>
            Its token stops at once and its link closes.{" "}
            {r.repos.length > 0
              ? `It stops running checks for ${r.repos.length === 1 ? r.repos[0] : `its ${r.repos.length} repositories`}, and its passes there are void. `
              : ""}
            The jobs it holds now are roll&apos;s failure, retried as roll&apos;s own failures are.
          </p>
          {error && (
            <div className="mt-2">
              <Problem>{error}</Problem>
            </div>
          )}
          <div className="mt-3 flex gap-2">
            <button type="button" disabled={busy} onClick={() => void revoke()} className={danger}>
              {busy ? <span className="shimmer">Revoking…</span> : `Revoke ${r.name}`}
            </button>
            <button type="button" onClick={() => setConfirming(false)} className={btn}>
              Cancel
            </button>
          </div>
        </div>
      )}
    </li>
  );
}

/**
 * Registering: a name, then the token, once, with the commands that start the runner. The token
 * lives only in this dialog's form: it's gone when the dialog closes (or the page is hidden), and
 * it's never in a command, a URL or a log.
 */
function RegisterDialog({ owner, open, onClose, onRegistered }: { owner: string; open: boolean; onClose: () => void; onRegistered: (r: CiRunner) => void }) {
  const [n, setN] = useState(0);
  const [busy, setBusy] = useState(false);
  const [done, setDone] = useState<string | null>(null);
  return (
    <Dialog
      open={open}
      onClose={onClose}
      onExited={() => (setN((k) => k + 1), setDone(null))}
      busy={busy}
      title={done ? `${done} is registered` : "Register a runner"}
      lead={done ? "Copy its token now: roll shows it once." : `One of ${owner}'s machines, with Docker, that will run its repositories' checks.`}
      className="w-[min(600px,100%)]"
    >
      <RegisterForm key={n} owner={owner} onBusy={setBusy} onDone={(r) => (setDone(r.name), onRegistered(r))} onClose={onClose} />
    </Dialog>
  );
}

function RegisterForm({
  owner,
  onBusy,
  onDone,
  onClose,
}: {
  owner: string;
  onBusy: (b: boolean) => void;
  onDone: (r: CiRunner) => void;
  onClose: () => void;
}) {
  const [name, setName] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [token, setToken] = useState<string | null>(null);
  // Hidden with its page (<Activity>): the token goes with the layout.
  useLayoutEffect(() => () => setToken(null), []);
  const trimmed = name.trim();
  const ok = validRunnerName(trimmed);

  if (token) return <TokenOnce token={token} onDone={onClose} />;
  return (
    <form
      onSubmit={async (e) => {
        e.preventDefault();
        if (!ok || busy) return;
        setBusy(true);
        onBusy(true);
        setError(null);
        try {
          const out = await codeApi.addCiRunner(owner, trimmed);
          setToken(out.token);
          onDone(out.runner);
        } catch (err) {
          setError(errText(err));
        }
        setBusy(false);
        onBusy(false);
      }}
    >
      <label className="block space-y-1">
        <span className="block text-[11.5px] text-muted">Name</span>
        <input
          value={name}
          onChange={(e) => setName(e.target.value)}
          autoFocus
          spellCheck={false}
          autoComplete="off"
          placeholder="build-box"
          aria-label="Runner name"
          className={`${input} w-full font-mono text-[12px]`}
        />
        <span className="block text-[11px] text-subtle">
          {trimmed && !ok ? "1 to 64 letters, digits, dots, dashes or underscores." : "Shown on every run it does, e.g. on runner build-box."}
        </span>
      </label>
      {error && (
        <div className="mt-3">
          <Problem>{error}</Problem>
        </div>
      )}
      <div className="mt-4 flex justify-end gap-2">
        <button type="button" onClick={onClose} disabled={busy} className={btn}>
          Cancel
        </button>
        <button type="submit" disabled={!ok || busy} className={primary}>
          {busy ? <span className="shimmer">Registering…</span> : "Register"}
        </button>
      </div>
    </form>
  );
}

function Command({ id, label, text, copied, copy }: { id: string; label: ReactNode; text: string; copied: string | null; copy: (k: string, t: string) => void }) {
  return (
    <li className="space-y-1">
      <p className="text-[12px] text-muted">{label}</p>
      <div className="flex items-start gap-1 rounded-lg border border-line bg-bg px-2.5 py-2">
        <code className="min-w-0 flex-1 font-mono text-[11px] leading-relaxed break-words whitespace-pre-wrap">{text}</code>
        <CopyButton id={id} text={text} copied={copied} onCopy={copy} />
      </div>
    </li>
  );
}

/** The token, shown once, and what to do with it on the machine. */
function TokenOnce({ token, onDone }: { token: string; onDone: () => void }) {
  const { copied, copy } = useCopy();
  const cmd = runnerSetup(ROLL_API);
  return (
    <div className="space-y-4">
      <div className="space-y-1">
        <p className="text-[12px] text-muted">Its token</p>
        <div className="flex items-center gap-1 rounded-lg border border-accent/40 bg-accent/5 px-2.5 py-2">
          <code className="min-w-0 flex-1 font-mono text-[11px] break-all">{token}</code>
          <CopyButton id="token" text={token} copied={copied} onCopy={copy} />
        </div>
        <p className="text-[11px] text-subtle">It only opens the runner&apos;s link and its jobs&apos; calls: never git, the API or another runner&apos;s jobs.</p>
      </div>
      <ol className="space-y-3">
        <Command id="save" label="1. On the machine, save it to a file only the runner's user can read (paste it, then Ctrl-D):" text={cmd.save} copied={copied} copy={copy} />
        <Command id="up" label="2. Start the runner (Linux or macOS, with Docker; --slots N for more than 2 jobs at once):" text={cmd.up} copied={copied} copy={copy} />
        <Command id="status" label="Which runner a token is:" text={cmd.status} copied={copied} copy={copy} />
      </ol>
      <p className="text-[11.5px] leading-relaxed text-subtle">
        Or set <span className="font-mono">ROLL_CI_RUNNER_TOKEN</span> in its environment instead of the file. Never on a command line: anyone on the machine sees those in{" "}
        <span className="font-mono">ps</span>. To keep it running, see the systemd unit in docs/code/ci-runners.md. Then enable it in a repository&apos;s settings.
      </p>
      <div className="flex justify-end border-t border-line pt-4">
        <button type="button" onClick={onDone} className={primary}>
          I&apos;ve saved it
        </button>
      </div>
    </div>
  );
}

// ── a repository's runners ──

/** The owner's live runners, when the viewer manages the owner (`null`: they can't list them, `undefined`: still reading). */
function useOwnerRunners(owner: string, version: number): CiRunner[] | null | undefined {
  const [runners, setRunners] = useState<CiRunner[] | null | undefined>(undefined);
  useEffect(() => {
    let alive = true;
    codeApi.ciRunners(owner).then(
      (r) => alive && setRunners(r.runners.filter((x) => !x.revoked)),
      () => alive && setRunners(null),
    );
    return () => {
      alive = false;
    };
  }, [owner, version]);
  return runners;
}

/** For a manager of the repo who can't list the owner's runners: the ones they may enable, by
 *  name and state (`undefined` while reading or not asked; `null` if it couldn't be read). */
function useRunnerOptions(repo: string, ask: boolean, version: number): CiRunnerOption[] | null | undefined {
  const [options, setOptions] = useState<CiRunnerOption[] | null | undefined>(undefined);
  useEffect(() => {
    if (!ask) return;
    let alive = true;
    codeApi.ciRunnerOptions(repo).then(
      (r) => alive && setOptions(r.runners),
      () => alive && setOptions(null),
    );
    return () => {
      alive = false;
    };
  }, [repo, ask, version]);
  return ask ? options : undefined;
}

/**
 * Which of the owner's runners run this repository's checks, the secrets environments each may
 * receive, and the fallback to roll's own runner. Its writers see it; its managers change it.
 */
export function RepoRunnersSection({ repo, manage }: { repo: Repo; manage: boolean }) {
  const [view, setView] = useState<RepoRunners | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [version, setVersion] = useState(0);
  const reload = useCallback(() => setVersion((v) => v + 1), []);
  const owned = useOwnerRunners(repo.owner, version);
  const options = useRunnerOptions(repo.full_name, manage && owned === null, version);

  useEffect(() => {
    let alive = true;
    const read = () =>
      codeApi.repoCiRunners(repo.full_name).then(
        (v) => alive && (setView(v), setError(null)),
        (e) => alive && setError(errText(e)),
      );
    void read();
    const t = setInterval(() => document.visibilityState === "visible" && void read(), REFRESH_MS);
    return () => {
      alive = false;
      clearInterval(t);
    };
  }, [repo.full_name, version]);

  if (!view) {
    return (
      <Sheet title="Runners">
        {error ? (
          <LoadError what="this repository's runners" error={error} onRetry={reload} />
        ) : (
          <div className="px-5 py-4">
            <Connecting shape="lines" rows={2} label="Reading runners…" />
          </div>
        )}
      </Sheet>
    );
  }
  const changed = (v: RepoRunners | null) => (v ? setView(v) : reload());
  return (
    <div className="grid items-start gap-4 2xl:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]">
      <EnabledRunners repo={repo} view={view} owned={owned} options={options} manage={manage} onChanged={changed} />
      <FallbackSheet repo={repo} view={view} manage={manage} onChanged={changed} />
    </div>
  );
}

function EnabledRunners({
  repo,
  view,
  owned,
  options,
  manage,
  onChanged,
}: {
  repo: Repo;
  view: RepoRunners;
  owned: CiRunner[] | null | undefined;
  options: CiRunnerOption[] | null | undefined;
  manage: boolean;
  onChanged: (v: RepoRunners | null) => void;
}) {
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const act = async (key: string, fn: () => Promise<RepoRunners | null>) => {
    setBusy(key);
    setError(null);
    try {
      onChanged(await fn());
      return true;
    } catch (e) {
      setError(errText(e));
      return false;
    } finally {
      setBusy(null);
    }
  };
  const enable = (runner: string, environments: string[] = []) => act(`enable:${runner}`, () => codeApi.enableCiRunner(repo.full_name, runner, environments));
  const managed = owned != null;
  // The runners to enable: from the owner's list when the viewer manages the owner, else from the
  // repo's own options (names and states only).
  const choices: { id: string; name: string; state: RunnerState; line: string }[] | null | undefined = managed
    ? owned.filter((r) => !view.runners.some((e) => e.id === r.id)).map((r) => ({ id: r.id, name: r.name, state: runnerState(r), line: r.machine ? machineLine(r.machine) : "" }))
    : options?.filter((o) => !o.enabled && !view.runners.some((e) => e.id === o.id)).map((o) => ({ id: o.id, name: o.name, state: runnerState(o), line: lastSeen(o) ?? "" }));
  const reading = owned === undefined || (owned === null && options === undefined);

  return (
    <Sheet
      title="Runners"
      hint="Which of the owner's own machines run this repository's checks."
      aside={
        managed && (
          <Link href={runnersHref(repo.owner)} className="shrink-0 text-[12px] text-subtle transition hover:text-fg">
            {repo.owner}&apos;s runners →
          </Link>
        )
      }
    >
      <p className="border-b border-line px-5 py-3 text-[12.5px] leading-relaxed text-muted">
        With a runner enabled, every check of {repo.full_name} on code its writers pushed or landed goes to that runner (or one of its runners). A fork&apos;s change always runs
        on roll&apos;s own runner. A runner&apos;s passes stand only for runs that would go to that same runner. This is a repository setting, never something in roll.toml: a
        change can&apos;t move its own checks onto a machine, or off one.
      </p>
      {error && (
        <div className="border-b border-line px-5 py-3">
          <Problem>{error}</Problem>
        </div>
      )}
      {view.runners.length === 0 ? (
        <p className="border-b border-line px-5 py-4 text-[12px] text-subtle">None: its checks run on roll&apos;s own runner.</p>
      ) : (
        <ul aria-label="Enabled runners" className="border-b border-line">
          {view.runners.map((r) => (
            <EnabledRow key={r.id} repo={repo} runner={r} full={owned?.find((o) => o.id === r.id)} manage={manage} busy={busy} enable={enable} act={act} />
          ))}
        </ul>
      )}
      {manage && (
        <div className="px-5 py-4">
          <p className="mb-2 text-[12px] font-medium">Add a runner</p>
          {reading ? (
            <Connecting shape="lines" rows={1} label="Reading the owner's runners…" />
          ) : !choices ? (
            <Problem>Couldn&apos;t read {repo.owner}&apos;s runners: try again shortly.</Problem>
          ) : choices.length === 0 ? (
            <p className="text-[12px] text-subtle">
              {(owned ?? options ?? []).length === 0 ? `${repo.owner} has no runners yet. ` : `Every runner of ${repo.owner} is enabled here. `}
              {managed ? (
                <>
                  <Link href={runnersHref(repo.owner)} className="text-accent hover:underline">
                    Register one
                  </Link>{" "}
                  in {repo.owner}&apos;s settings.
                </>
              ) : (
                `Those who manage ${repo.owner} register them.`
              )}
            </p>
          ) : (
            <ul aria-label="Runners to enable" className="divide-y divide-line rounded-lg border border-line">
              {choices.map((r) => (
                <li key={r.id} className="flex flex-wrap items-center gap-x-3 gap-y-1.5 px-3 py-2.5">
                  <span className="font-mono text-[12.5px]">{r.name}</span>
                  <StateDot state={r.state} />
                  <span className="min-w-0 flex-1 truncate text-[11.5px] text-subtle">{r.line}</span>
                  <button type="button" disabled={busy !== null} onClick={() => void enable(r.id)} className={btn} aria-label={`Enable ${r.name}`}>
                    {busy === `enable:${r.id}` ? <span className="shimmer">Enabling…</span> : "Enable"}
                  </button>
                </li>
              ))}
            </ul>
          )}
          <p className="mt-2 text-[11px] text-subtle">It receives no secrets environment until you give it one.</p>
        </div>
      )}
    </Sheet>
  );
}

function EnabledRow({
  repo,
  runner: r,
  full,
  manage,
  busy,
  enable,
  act,
}: {
  repo: Repo;
  runner: RepoRunners["runners"][number];
  /** The owner's record of it, when the viewer can list the owner's runners. */
  full?: CiRunner;
  manage: boolean;
  busy: string | null;
  enable: (runner: string, environments: string[]) => Promise<boolean>;
  act: (key: string, fn: () => Promise<RepoRunners | null>) => Promise<boolean>;
}) {
  const [editing, setEditing] = useState<string[] | null>(null);
  const [disabling, setDisabling] = useState(false);
  // Without the owner's record, when it was last seen tells offline from never connected.
  const state = full ? runnerState(full) : runnerState(r);
  const seen = lastSeen(r);
  return (
    <li className="border-b border-line px-5 py-3.5 last:border-0">
      {/* Its buttons go under it on a phone, so its facts keep the row's width. */}
      <div className="flex flex-wrap items-start gap-3 sm:flex-nowrap">
        <RunnerIcon />
        <div className="min-w-0 flex-1">
          <p className="flex flex-wrap items-baseline gap-x-2.5 gap-y-0.5 text-[13px]">
            {full ? (
              <Link href={runnersHref(repo.owner)} className="font-mono font-medium hover:text-accent">
                {r.name}
              </Link>
            ) : (
              <span className="font-mono font-medium">{r.name}</span>
            )}
            <StateDot state={state} />
            {seen && <span className="text-[11.5px] text-subtle">{seen}</span>}
          </p>
          {full?.machine && <p className="mt-0.5 text-[11.5px] break-words text-subtle">{machineLine(full.machine)}</p>}
          <div className="mt-1 flex flex-wrap items-center gap-1.5 text-[11.5px]">
            <span className="text-subtle">Secrets:</span>
            {r.environments.length === 0 ? (
              <span className="text-subtle">none</span>
            ) : (
              r.environments.map((e) => (
                <span key={e} className="rounded-md border border-line-2 px-1.5 py-0.5 font-mono text-[11px] text-muted">
                  {e}
                </span>
              ))
            )}
          </div>
          <p className="mt-1 text-[11.5px] text-subtle">
            Enabled by {r.enabled_by} · {ago(r.enabled_at)}
          </p>
        </div>
        {manage && editing === null && !disabling && (
          <div className="flex w-full shrink-0 flex-wrap gap-1.5 pl-10 sm:w-auto sm:justify-end sm:pl-0">
            <button type="button" onClick={() => setEditing(r.environments)} className={btn}>
              Secrets
            </button>
            <button type="button" onClick={() => setDisabling(true)} className={btn} aria-label={`Disable ${r.name}`}>
              Disable
            </button>
          </div>
        )}
      </div>
      {editing !== null && (
        <form
          className="rise mt-3 space-y-2 rounded-lg border border-line-2 bg-canvas p-3.5"
          onSubmit={async (e) => {
            e.preventDefault();
            if (await enable(r.id, editing)) setEditing(null);
          }}
        >
          <p className="text-[12px] text-muted">
            The secrets environments {r.name} may receive for this repository&apos;s checks (20 at most). Their values go sealed to that machine, read only when a check is about to
            start. A protected environment never reaches a check.
          </p>
          <Picker label="Secrets environments" multiple value={editing} onChange={setEditing} options={[]} custom mono placeholder="staging" />
          <div className="flex gap-2 pt-1">
            <button type="submit" disabled={busy !== null || editing.length > 20} className={primary}>
              {busy === `enable:${r.id}` ? <span className="shimmer">Saving…</span> : "Save"}
            </button>
            <button type="button" onClick={() => setEditing(null)} className={btn}>
              Cancel
            </button>
          </div>
        </form>
      )}
      {disabling && (
        <div className="rise mt-3 rounded-lg border border-danger/40 bg-danger/5 p-3.5 text-[12.5px] leading-relaxed text-muted">
          <p>
            {repo.full_name}&apos;s checks stop going to {r.name}. Its passes here are void, and what it runs for the repository now is lost (roll&apos;s failure, retried).
          </p>
          <div className="mt-3 flex gap-2">
            <button
              type="button"
              disabled={busy !== null}
              onClick={async () => {
                if (await act(`disable:${r.id}`, () => codeApi.disableCiRunner(repo.full_name, r.id))) setDisabling(false);
              }}
              className={danger}
            >
              {busy === `disable:${r.id}` ? <span className="shimmer">Disabling…</span> : `Disable ${r.name}`}
            </button>
            <button type="button" onClick={() => setDisabling(false)} className={btn}>
              Cancel
            </button>
          </div>
        </div>
      )}
    </li>
  );
}

/** Whether checks fall back to roll's own runner, in the doc's words for both answers. */
function FallbackSheet({ repo, view, manage, onChanged }: { repo: Repo; view: RepoRunners; manage: boolean; onChanged: (v: RepoRunners | null) => void }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const set = async (fallback: boolean) => {
    setBusy(true);
    setError(null);
    try {
      onChanged(await codeApi.setCiRunnerFallback(repo.full_name, fallback));
    } catch (e) {
      setError(errText(e));
    }
    setBusy(false);
  };
  const on = view.fallback;
  return (
    <Sheet title="Fallback to roll's runner">
      <div className="space-y-3 px-5 py-4">
        <label className={`flex items-start gap-3 ${manage ? "cursor-pointer" : "opacity-60"}`}>
          <Switch checked={on} onChange={(v) => void set(v)} disabled={!manage || busy} />
          <span className="min-w-0">
            <span className="block text-[13px]">{on ? "On" : "Off"}</span>
            <span className="block text-[12px] leading-relaxed text-subtle">
              {on
                ? "A check runs on roll's own runner at once when none of its runners has its link up, after a minute when none takes it, and when no enabled runner may receive its secrets environment. A run there is charged as any."
                : "A check waits for one of its runners (an hour at most, then it's roll's failure), and a check whose environment no enabled runner may receive can't run (its failure says why)."}
            </span>
          </span>
        </label>
        <p className="rounded-lg border border-line bg-panel px-3 py-2 text-[12px] leading-relaxed text-muted">
          {on
            ? "With the fallback on, only roll's own passes are reused: a run may end up on roll's runner, which a runner's pass can't stand for."
            : "Turning it on costs the runners' reuse: only roll's own passes are reused then."}
          {view.runners.length === 0 && " It only matters once a runner is enabled."}
        </p>
        {error && <Problem>{error}</Problem>}
      </div>
    </Sheet>
  );
}
