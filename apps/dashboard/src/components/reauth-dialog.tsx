import { Fingerprint, LoaderCircle, Mail } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { onReauthRequired, type ReauthReason } from "@/lib/reauth";
import { ShellDialog as Dialog } from "./lazy-dialogs";
import { credentialJSON, passkeyProblem, passkeysSupported, requestOptions } from "@/lib/webauthn";

const btn = "flex h-8 items-center justify-center gap-2 rounded-lg border border-line-2 bg-raised px-3 text-[12.5px] font-medium inset-shadow-highlight transition-colors hover:border-line-3 disabled:opacity-50";
const primary = "h-8 rounded-lg bg-fg px-3.5 text-[12.5px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-40";
const field = "h-8 w-full rounded-lg border border-line-2 bg-canvas px-2.5 font-mono text-[12.5px] tracking-[0.15em] outline-none transition-colors focus:border-accent/60";

type Pending = { resolve: () => void; reject: (e: Error) => void; why: ReauthReason };

/** What the proof is for, said under the title. */
const LEAD: Record<ReauthReason, string> = {
  reauth_required: "This changes how your account is reached. roll asks again after two hours.",
  step_up_required: "Revealing or handing out a protected environment's values, setting its protection aside, and deleting or giving away a service ask for a recent sign-in. roll asks again after two hours.",
};

/** The accounts client, loaded when a change first asks for a proof: the shell mounts this dialog on every page. */
const accounts = () => import("@/lib/accounts-api").then((m) => m.accountsApi);
type Methods = ("totp" | "passkey" | "email")[];

/**
 * Sudo mode (docs/accounts.md): when a change to how the account is reached needs a recent proof,
 * or a protected environment's step-up does (docs/secrets.md), this asks the person to confirm it's
 * them (a passkey, their authenticator app, or an email code), then the call runs again on its
 * own. Mounted once, by the app shell.
 */
export function ReauthDialog() {
  const [pending, setPending] = useState<Pending | null>(null);
  const [methods, setMethods] = useState<Methods | null>(null);
  const [challenge, setChallenge] = useState<string | null>(null);
  const [code, setCode] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const input = useRef<HTMLInputElement>(null);

  useEffect(() => {
    onReauthRequired(
      (why) =>
        new Promise<void>((resolve, reject) => {
          setPending({ resolve, reject, why });
          setMethods(null);
          setChallenge(null);
          setCode("");
          setError(null);
          accounts().then((a) => a.reauthInfo()).then(
            (i) => setMethods(i.methods.filter((m) => m !== "passkey" || passkeysSupported())),
            () => setMethods([]),
          );
        }),
    );
    return () => onReauthRequired(null);
  }, []);
  useEffect(() => input.current?.focus(), [methods, challenge]);

  if (!pending) return null;
  const finish = (ok: boolean) => {
    if (ok) pending.resolve();
    else pending.reject(new Error("Not confirmed: nothing changed."));
    setPending(null);
  };
  /** Run `f`; `done` closes the dialog as confirmed once it succeeds. */
  const step = async (f: () => Promise<unknown>, done: boolean) => {
    setBusy(true);
    setError(null);
    try {
      await f();
      if (done) finish(true);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  const passkey = () =>
    step(async () => {
      const o = await (await accounts()).reauthPasskeyOptions();
      let used: PublicKeyCredential | null;
      try {
        used = (await navigator.credentials.get({ publicKey: requestOptions(o.publicKey) })) as PublicKeyCredential | null;
      } catch (e) {
        throw new Error(passkeyProblem(e));
      }
      if (!used) throw new Error("No passkey was used.");
      await (await accounts()).reauth({ id: o.id, credential: credentialJSON(used) });
    }, true);
  const emailCode = () => step(async () => setChallenge((await (await accounts()).reauthEmail()).challenge), false);
  const submitCode = () => step(async () => (await accounts()).reauth(challenge ? { challenge, code } : { code }), true);
  const app = methods?.includes("totp") && !challenge;
  return (
    <Dialog
      open
      onClose={() => finish(false)}
      busy={busy}
      title="Confirm it's you"
      lead={LEAD[pending.why]}
      className="w-[min(400px,100%)]"
      footer={
        <button onClick={() => finish(false)} className="h-8 rounded-md px-3 text-[12.5px] text-muted hover:bg-fg/[0.05] hover:text-fg">
          Cancel
        </button>
      }
    >
      {!methods ? (
        <div className="grid h-20 place-items-center">
          <LoaderCircle className="size-4 animate-spin text-subtle motion-reduce:animate-none" />
        </div>
      ) : (
        <div className="space-y-3">
          {methods.includes("passkey") && !challenge && (
            <button disabled={busy} onClick={passkey} className={`${btn} w-full`}>
              <Fingerprint className="size-4" strokeWidth={1.5} /> Use a passkey
            </button>
          )}
          {(app || challenge) && (
            <form
              className="flex gap-2"
              onSubmit={(e) => {
                e.preventDefault();
                if (code.trim()) void submitCode();
              }}
            >
              <input
                ref={input}
                inputMode={challenge ? "numeric" : "text"}
                autoComplete="one-time-code"
                aria-label={challenge ? "Code from your email" : "Code from your authenticator app, or a recovery code"}
                placeholder={challenge ? "Code from your email" : "Code from your app"}
                value={code}
                onChange={(e) => setCode(e.target.value.replace(/[^0-9a-z-]/gi, "").slice(0, 19))}
                className={field}
              />
              <button type="submit" disabled={busy || !code.trim()} className={primary}>
                Confirm
              </button>
            </form>
          )}
          {methods.includes("email") && !challenge && (
            <button disabled={busy} onClick={emailCode} className="flex items-center gap-1.5 text-[12px] text-muted hover:text-fg">
              <Mail className="size-3.5" strokeWidth={1.5} /> {app || methods.includes("passkey") ? "Email me a code instead" : "Email me a code"}
            </button>
          )}
          {challenge && <p className="text-[11.5px] text-subtle">We sent a code to your email. It works once, for 10 minutes.</p>}
          {methods.length === 0 && <p className="text-[12px] text-muted">There&apos;s no way to confirm on this roll: sign out and sign in again.</p>}
        </div>
      )}
      {error && <p className="mt-3 text-[12px] text-danger">{error}</p>}
    </Dialog>
  );
}
