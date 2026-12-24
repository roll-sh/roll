import { Fingerprint, LoaderCircle, Mail } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { Provider } from "@/lib/accounts-api";
import { refreshSession } from "@/lib/accounts-session";
import { onReauthRequired, type ReauthReason } from "@/lib/reauth";
import { GitHubMark, GoogleMark } from "./agents/brand-icons";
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
const PROVIDERS: Record<Provider, { name: string; Mark: typeof GitHubMark }> = { github: { name: "GitHub", Mark: GitHubMark }, google: { name: "Google", Mark: GoogleMark } };
/** Whether this page can open a window that shares its sign-in: the desktop app sends one to the system browser. */
const opensWindows = () => typeof window !== "undefined" && !window.rollDesktop;

/**
 * Sudo mode (docs/accounts.md): when a change to how the account is reached needs a recent proof,
 * or a protected environment's step-up does (docs/secrets.md), this asks the person to confirm it's
 * them (a passkey, their authenticator app, an email code, or signing in with GitHub or Google
 * again in a small window), then the call runs again on its own. Mounted once, by the app shell.
 */
export function ReauthDialog() {
  const [pending, setPending] = useState<Pending | null>(null);
  const [methods, setMethods] = useState<Methods | null>(null);
  const [challenge, setChallenge] = useState<string | null>(null);
  const [code, setCode] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** The sign-ins they have, to confirm with. */
  const [linked, setLinked] = useState<Provider[]>([]);
  /** Who's being asked: the window may sign in somebody else. */
  const who = useRef<string | null>(null);
  /** The one being signed in with now, and its window. */
  const [away, setAway] = useState<{ provider: Provider; window: Window } | null>(null);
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
          setLinked([]);
          setAway(null);
          if (opensWindows())
            void accounts()
              .then((a) => a.me())
              .then(
                (u) => {
                  who.current = u.id;
                  setLinked(u.identities.map((i) => i.provider).filter((p): p is Provider => p in PROVIDERS));
                },
                () => {},
              );
          accounts().then((a) => a.reauthInfo()).then(
            (i) => setMethods(i.methods.filter((m) => m !== "passkey" || passkeysSupported())),
            () => setMethods([]),
          );
        }),
    );
    return () => onReauthRequired(null);
  }, []);
  useEffect(() => input.current?.focus(), [methods, challenge]);
  // A sign-in in the other window gives this browser a new session. This page takes it over (its
  // writes need the new one's CSRF token), and goes on once that session is a fresh one of the
  // same person. Only then: a closed window proves nothing, and some providers hide it from us.
  useEffect(() => {
    if (!away || !pending) return;
    let over = false;
    let timer: ReturnType<typeof setTimeout>;
    const look = async () => {
      try {
        const a = await accounts();
        const { fresh_until } = await a.reauthInfo();
        if (over) return;
        if (fresh_until > Date.now()) {
          await refreshSession();
          const same = (await a.me()).id === who.current;
          if (over) return;
          away.window.close();
          setAway(null);
          if (!same) return setError("That signed in somebody else, and this browser is theirs now. Sign in as yourself, then try again.");
          setPending(null);
          return pending.resolve();
        }
      } catch {
        // Out of reach for a moment, or between two sessions: asked again.
      }
      if (!over) timer = setTimeout(look, 1500);
    };
    timer = setTimeout(look, 1500);
    return () => {
      over = true;
      clearTimeout(timer);
    };
  }, [away, pending]);

  if (!pending) return null;
  const finish = (ok: boolean) => {
    away?.window.close();
    setAway(null);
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
  /** Opened in the press itself (a browser blocks a window opened later), then sent to the provider. */
  const signInAgain = (provider: Provider) => {
    const w = window.open("about:blank", "roll-confirm", "popup,width=520,height=680");
    if (!w) return setError("Your browser blocked the window. Allow it for this page, then try again.");
    void step(async () => {
      try {
        const { url } = await (await accounts()).oauthStart(provider, { return_to: "/signin?step=confirmed" });
        w.location.href = url;
        setAway({ provider, window: w });
      } catch (e) {
        w.close();
        throw e;
      }
    }, false);
  };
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
          {!challenge &&
            linked.map((p) => {
              const { name, Mark } = PROVIDERS[p];
              const here = away?.provider === p;
              return (
                <button key={p} disabled={busy || here} onClick={() => signInAgain(p)} className={`${btn} w-full`}>
                  {here ? <LoaderCircle className="size-4 animate-spin motion-reduce:animate-none" /> : <Mark className="size-4" />}
                  {here ? `Finish in the ${name} window` : `Confirm with ${name}`}
                </button>
              );
            })}
          {methods.length === 0 && linked.length === 0 && <p className="text-[12px] text-muted">Sign out and sign in again to confirm it&apos;s you. Then you can do this for two hours.</p>}
        </div>
      )}
      {error && <p className="mt-3 text-[12px] text-danger">{error}</p>}
    </Dialog>
  );
}
