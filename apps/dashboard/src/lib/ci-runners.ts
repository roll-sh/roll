import type { CiRunner, RunnerMachine } from "./code-api";

/**
 * What the dashboard says about CI runners on owners' own machines (docs/code/ci-runners.md): the
 * commands that start one, and a runner's state in a line.
 */

/** Where the start commands keep the token: a file only the runner's user reads. */
export const TOKEN_FILE = "~/.config/roll/ci-runner.token";

/** Where an owner's runners are managed (the owner's settings). */
export const runnersHref = (owner: string) => `/${owner}?tab=settings#ci-runners`;

/** `name` is 1-64 of letters, digits, `.`, `-` and `_` (the API's rule). */
export const validRunnerName = (name: string) => /^[A-Za-z0-9._-]{1,64}$/.test(name);

/** The CLI talks plain http only to loopback unless it's told to (`--insecure-http`). */
function plainRemote(api: string): boolean {
  try {
    const u = new URL(api);
    return u.protocol === "http:" && !["127.0.0.1", "localhost", "[::1]"].includes(u.hostname);
  } catch {
    return false;
  }
}

export interface RunnerSetup {
  /** Saves the token to TOKEN_FILE from stdin, so it's never on a command line or in the shell's history. */
  save: string;
  /** Starts the runner from the file. */
  up: string;
  /** Says which runner the token is. */
  status: string;
}

/**
 * The commands that start a runner against `api` (the API as the machine reaches it). The token
 * itself is never in them: it's pasted into the file, or set as ROLL_CI_RUNNER_TOKEN (there's no
 * `--token` flag: anyone on the machine sees a command line in `ps`).
 */
export function runnerSetup(api: string): RunnerSetup {
  const base = api.replace(/\/+$/, "");
  const env = `ROLL_API_URL=${base}`;
  const insecure = plainRemote(base) ? " --insecure-http" : "";
  return {
    save: `mkdir -p ~/.config/roll && (umask 077 && cat > ${TOKEN_FILE})`,
    up: `${env} roll ci runner up --token-file ${TOKEN_FILE}${insecure}`,
    status: `${env} roll ci runner status --token-file ${TOKEN_FILE}${insecure}`,
  };
}

/** What its last hello said about the machine, in a line (`roll 0.9 · linux/x86_64 · 2 slots · 8 CPUs · 16 GiB`). */
export function machineLine(m: RunnerMachine): string {
  const gib = m.memory_mb / 1024;
  return [
    `roll ${m.version}`,
    `${m.os}/${m.arch}`,
    `${m.slots} slot${m.slots === 1 ? "" : "s"}`,
    `${m.cpus} CPU${m.cpus === 1 ? "" : "s"}`,
    `${gib >= 10 ? Math.round(gib) : Math.round(gib * 10) / 10} GiB`,
  ].join(" · ");
}

export type RunnerState = "online" | "offline" | "never" | "revoked";

/** online: its link was heard within the last minute; never: it hasn't connected since it was registered. */
export function runnerState(r: Pick<CiRunner, "online"> & Partial<Pick<CiRunner, "machine" | "last_seen_at" | "revoked">>): RunnerState {
  if (r.revoked) return "revoked";
  if (r.online) return "online";
  return r.machine || r.last_seen_at ? "offline" : "never";
}

export const STATE_LABEL: Record<RunnerState, string> = {
  online: "online",
  offline: "offline",
  never: "never connected",
  revoked: "revoked",
};
