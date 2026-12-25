/**
 * Sudo mode (docs/accounts.md): a change to how an account is reached, or a token made from a
 * session, answers 403 `reauth_required` without a recent proof; roll secrets' step-up
 * (docs/secrets.md, "Step-up") answers 403 `step_up_required` for what a protected environment
 * guards (revealing its values, a backup, a bypass, a purge), and roll apps answers it the same way
 * (docs/apps/README.md, "Permissions and MCP": production's reveal and registry login, a saved
 * query's link, deleting or transferring a service). The `ReauthDialog` the app shell
 * mounts registers here; a call that hits either waits for the person to confirm it's them, then
 * runs once more. Nobody to ask (no dialog mounted): the error stands.
 */

/** Why a proof is asked for: a change to the account (or a token), or an environment's step-up. */
export type ReauthReason = "reauth_required" | "step_up_required";

/** `asked` is the call that was refused (`POST /v1/access/tokens`) and `what` what the person pressed (`toDo`), for the dialog to say what it's for. */
type Confirm = (why: ReauthReason, asked?: string, what?: string) => Promise<void>;
let confirmIdentity: Confirm | null = null;
/** The proof being asked for now: calls refused together wait for the same one. */
let asking: Promise<void> | null = null;

/** What the person pressed, while its call is being started. */
let doing: string | undefined;
/** Starts `run`'s call and says what it does ("Open deploys again"), for the dialog, should it ask for a recent proof. Inside another, the outer one's words stand: it knows whose it is. */
export function toDo<T>(what: string, run: () => Promise<T>): Promise<T> {
  const was = doing;
  doing ??= what;
  try {
    return run();
  } finally {
    doing = was;
  }
}

export function onReauthRequired(f: Confirm | null) {
  confirmIdentity = f;
  asking = null;
}

/** The refusal's reason when `e` asks for a recent proof (an error carrying the API's `code`). */
export function reauthReason(e: unknown): ReauthReason | null {
  const code = typeof e === "object" && e !== null ? (e as { code?: unknown }).code : undefined;
  return code === "reauth_required" || code === "step_up_required" ? code : null;
}

/** Whether `e` asks for a recent proof. */
export function needsReauth(e: unknown): boolean {
  return reauthReason(e) !== null;
}

/** Whether somebody is being asked for one right now: what they pressed hasn't begun. */
export const proving = () => asking !== null;

/** Run `once`; when it asks for a recent proof, ask the person to confirm, then run it once more. */
export async function withReauth<T>(once: () => Promise<T>, asked?: string): Promise<T> {
  const what = doing;
  try {
    return await once();
  } catch (e) {
    const why = reauthReason(e);
    if (!why || !confirmIdentity) throw e;
    if (!asking) {
      const mine = (what ? confirmIdentity(why, asked, what) : confirmIdentity(why, asked)).finally(() => {
        if (asking === mine) asking = null;
      });
      asking = mine;
    }
    await asking;
    return once();
  }
}
