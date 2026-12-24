import { HorizonMark } from "@roll/brand";
import { Building2, Fingerprint, Mail, Smartphone, X } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import type { ReauthMethod } from "@/lib/accounts-api";
import { useSession } from "@/lib/accounts-session";
import { onReauthRequired, type ReauthReason } from "@/lib/reauth";
import { credentialJSON, passkeyProblem, passkeysSupported, requestOptions } from "@/lib/webauthn";
import { AnimatedHeight } from "./agents/animated-height";
import { GitHubMark, GoogleMark } from "./agents/brand-icons";
import { ShellDialogSheet } from "./lazy-dialogs";
import { ProofMark } from "./proof-mark";

const primary = "flex h-11 w-full items-center justify-center gap-2.5 rounded-xl bg-fg px-4 text-[14px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-50";
const second = "flex h-10 flex-1 items-center justify-center gap-2 whitespace-nowrap rounded-xl border border-line-2 bg-raised px-2 text-[12.5px] font-medium inset-shadow-highlight transition-colors hover:border-line-3 disabled:opacity-50";
const quiet = "text-[12.5px] text-muted transition-colors hover:text-fg disabled:opacity-50";

type Pending = { resolve: () => void; reject: (e: Error) => void; why: ReauthReason; asked?: string };

/** What the refused call was doing, as "roll checks before …" says it. */
const DOING: [RegExp, string][] = [
  [/^POST \/v1\/access\/tokens/, "making a token"],
  [/^POST \/v1\/accounts\/me\/passkeys/, "adding a passkey"],
  [/^DELETE \/v1\/accounts\/me\/passkeys/, "removing a passkey"],
  [/^POST \/v1\/accounts\/me\/ssh-keys/, "adding an SSH key"],
  [/^DELETE \/v1\/accounts\/me\/ssh-keys/, "removing an SSH key"],
  [/^POST \/v1\/accounts\/me\/email/, "changing your email"],
  [/^\w+ \/v1\/accounts\/me\/totp/, "changing your authenticator app"],
  [/^POST \/v1\/accounts\/me\/recovery-codes/, "making new recovery codes"],
  [/^DELETE \/v1\/accounts\/me\/identities/, "unlinking a way to sign in"],
  [/^POST \/v1\/accounts\/me\/export/, "exporting your account"],
  [/^DELETE \/v1\/accounts\/me$/, "deleting your account"],
];
function lead({ why, asked = "" }: Pending): string {
  const doing = why === "step_up_required" ? "opening or changing anything protected" : (DOING.find(([route]) => route.test(asked))?.[1] ?? "a change like this");
  return `roll checks before ${doing}. It won't ask again for two hours.`;
}

/** The accounts client, loaded when a change first asks for a proof: the shell mounts this dialog on every page. */
const accounts = () => import("@/lib/accounts-api").then((m) => m.accountsApi);

/** Each way, quickest first: the first one a person has is the big button. */
const WAYS = {
  passkey: { name: "Passkey", go: "Use your passkey", icon: <Fingerprint className="size-4" strokeWidth={1.5} /> },
  github: { name: "GitHub", go: "Continue with GitHub", icon: <GitHubMark className="size-4" /> },
  google: { name: "Google", go: "Continue with Google", icon: <GoogleMark className="size-4" /> },
  sso: { name: "Company", go: "Continue with your company", icon: <Building2 className="size-4" strokeWidth={1.5} /> },
  totp: { name: "App code", go: "Enter a code from your app", icon: <Smartphone className="size-4" strokeWidth={1.5} /> },
  email: { name: "Email", go: "Email me a code", icon: <Mail className="size-4" strokeWidth={1.5} /> },
} satisfies Record<ReauthMethod, { name: string; go: string; icon: ReactNode }>;
const ORDER = Object.keys(WAYS) as ReauthMethod[];
type ProviderMethod = "github" | "google" | "sso";
const providerName = (p: ProviderMethod) => (p === "sso" ? "your company's sign-in" : WAYS[p].name);

type View =
  | { kind: "choose" }
  | { kind: "code"; from: "totp" | "recovery" | "email"; challenge?: string }
  // The provider's window is open; `url`: the browser blocked it, so here's the way there.
  | { kind: "away"; provider: ProviderMethod; url?: string }
  | { kind: "done" };

/** How often the page asks whether the provider's window is done. */
const ASK_MS = 1200;
/** How long the check shows; what waited for it goes on at once. */
const DONE_MS = 800;

/**
 * Sudo mode (docs/accounts.md): when a change to how the account is reached needs a recent proof,
 * or a protected environment's step-up does (docs/secrets.md), this asks the person to confirm it's
 * them (a passkey, their authenticator app, an email code, or the provider they sign in with, in
 * a window of its own), then the call runs again on its own. Mounted once, by the app shell.
 */
export function ReauthDialog() {
  const session = useSession();
  const user = session.status === "signed_in" ? session.user : null;
  const [open, setOpen] = useState(false);
  // Kept while the dialog plays its way out.
  const [pending, setPending] = useState<Pending | null>(null);
  const [methods, setMethods] = useState<ReauthMethod[] | "unread" | null>(null);
  const [view, setView] = useState<View>({ kind: "choose" });
  // The way being used, drawn across from the person.
  const [way, setWay] = useState<ReauthMethod | null>(null);
  // The last proof's end: a later one means the provider's window is done.
  const freshUntil = useRef(0);
  const popup = useRef<Window | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const read = () => {
    setMethods(null);
    accounts().then((a) => a.reauthInfo()).then(
      (i) => {
        freshUntil.current = i.fresh_until;
        const ways = ORDER.filter((m) => i.methods.includes(m) && (m !== "passkey" || passkeysSupported()));
        setMethods(ways);
        setWay(ways[0] ?? null);
        // Nothing to choose: straight to the code.
        if (ways.length === 1 && ways[0] === "totp") setView({ kind: "code", from: "totp" });
      },
      () => setMethods("unread"),
    );
  };
  useEffect(() => {
    onReauthRequired(
      (why, asked) =>
        new Promise<void>((resolve, reject) => {
          setPending({ resolve, reject, why, asked });
          setView({ kind: "choose" });
          setWay(null);
          setBusy(false);
          setError(null);
          setOpen(true);
          read();
        }),
    );
    return () => onReauthRequired(null);
  }, []);

  const confirmed = () => {
    popup.current?.close();
    pending?.resolve();
    setView({ kind: "done" });
  };
  const close = () => {
    popup.current?.close();
    // After a confirmation this changes nothing: the promise is settled.
    pending?.reject(new Error("Not confirmed: nothing changed."));
    setOpen(false);
  };
  useEffect(() => {
    if (view.kind !== "done") return;
    const t = setTimeout(() => setOpen(false), DONE_MS);
    return () => clearTimeout(t);
  }, [view]);
  // The provider's window tells roll, not this page: ask until roll has the new proof, and at once
  // when the person comes back to this window.
  const away = open && view.kind === "away";
  useEffect(() => {
    if (!away) return;
    let over = false;
    const ask = () =>
      accounts().then((a) => a.reauthInfo()).then(
        (i) => {
          if (over || i.fresh_until <= freshUntil.current) return;
          over = true;
          confirmed();
        },
        () => {},
      );
    const t = setInterval(ask, ASK_MS);
    window.addEventListener("focus", ask);
    return () => {
      over = true;
      clearInterval(t);
      window.removeEventListener("focus", ask);
    };
  }, [away, pending]); // eslint-disable-line react-hooks/exhaustive-deps

  if (!pending) return null;

  const step = async (f: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    try {
      await f();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  const passkey = () =>
    step(async () => {
      const a = await accounts();
      const o = await a.reauthPasskeyOptions();
      let used: PublicKeyCredential | null;
      try {
        used = (await navigator.credentials.get({ publicKey: requestOptions(o.publicKey) })) as PublicKeyCredential | null;
      } catch (e) {
        throw new Error(passkeyProblem(e));
      }
      if (!used) throw new Error("No passkey was used.");
      await a.reauth({ id: o.id, credential: credentialJSON(used) });
      confirmed();
    });
  const emailCode = () => step(async () => setView({ kind: "code", from: "email", challenge: (await (await accounts()).reauthEmail()).challenge }));
  const submitCode = (code: string, challenge?: string) =>
    step(async () => {
      await (await accounts()).reauth(challenge ? { challenge, code } : { code });
      confirmed();
    });
  const withProvider = (provider: ProviderMethod) => {
    // The desktop app has no popups: it takes the trip in its own window and comes back to this page.
    const desktop = "rollDesktop" in window;
    // Opened by the click itself, or a browser blocks it; it gets its address in a moment.
    const w = desktop ? null : window.open("", "roll-confirm", "popup,width=520,height=720");
    popup.current = w;
    void step(async () => {
      try {
        const a = await accounts();
        const here = desktop ? window.location.pathname + window.location.search : undefined;
        const { url } = await (provider === "sso" ? a.ssoConfirm(here) : a.oauthStart(provider, { intent: "confirm", ...(here ? { return_to: here } : {}) }));
        if (desktop) return window.location.assign(url);
        if (w) {
          w.opener = null;
          w.location.href = url;
        }
        setView({ kind: "away", provider, ...(w ? {} : { url }) });
      } catch (e) {
        w?.close();
        throw e;
      }
    });
  };
  const use = (m: ReauthMethod) => {
    setWay(m);
    if (m === "passkey") void passkey();
    else if (m === "email") void emailCode();
    else if (m === "totp") {
      setError(null);
      setView({ kind: "code", from: "totp" });
    } else withProvider(m);
  };
  const signInAgain = () =>
    step(async () => {
      const here = window.location.pathname + window.location.search;
      await (await import("@/lib/accounts-api")).signOut();
      window.location.assign(`/signin?return_to=${encodeURIComponent(here)}`);
    });

  const ways = Array.isArray(methods) ? methods : [];
  const back = () => {
    popup.current?.close();
    setError(null);
    setWay(ways[0] ?? null);
    setView({ kind: "choose" });
  };
  const several = ways.length > 1;
  const [title, sub] = words();
  function words(): [string, ReactNode] {
    if (view.kind === "done") return ["It's you", "Going on where you left off."];
    if (methods === "unread") return ["Can't reach roll", "Check your connection, then try again."];
    if (view.kind === "away")
      return view.url
        ? [`Open ${providerName(view.provider)}`, "Your browser blocked the window. Open it from here."]
        : [`Finish with ${providerName(view.provider)}`, "It's in the window that just opened. This one goes on by itself."];
    if (view.kind === "code") {
      if (view.from === "email") return ["Check your email", <>We sent a 6-digit code to {user?.email ? <b className="font-medium text-fg">{user.email}</b> : "you"}. It works for 10 minutes.</>];
      if (view.from === "recovery") return ["Use a recovery code", "One of the codes you saved. Each works once."];
      return ["Enter your code", "The 6 digits your authenticator app shows for roll."];
    }
    if (methods && !ways.length) return ["Sign in again", "roll needs a recent sign-in for this. You'll come straight back here."];
    return ["Confirm it's you", lead(pending!)];
  }

  const problem = error && (
    <p role="alert" className="arrive mt-3.5 text-center text-[12.5px] leading-relaxed text-danger">
      {error}
    </p>
  );

  return (
    <ShellDialogSheet
      open={open}
      onClose={close}
      onExited={() => setPending(null)}
      busy={busy && view.kind !== "choose"}
      label="Confirm it's you"
      className="relative row-start-2 w-[min(400px,100%)] overflow-hidden rounded-[20px] border border-line-2 bg-sheet text-fg shadow-sheet inset-shadow-highlight"
    >
      <button onClick={close} aria-label="Close" className="absolute top-3 right-3 z-10 grid size-8 place-items-center rounded-lg text-subtle transition-colors hover:bg-fg/[0.06] hover:text-fg">
        <X className="size-4" strokeWidth={1.75} />
      </button>
      <AnimatedHeight>
        <div className="px-6 pt-10 pb-6 sm:px-8 sm:pb-8">
          <ProofMark name={user?.name || user?.handle || "you"} by={way ? WAYS[way].icon : <HorizonMark size={26} />} state={view.kind === "done" ? "done" : busy || (view.kind === "away" && !view.url) ? "waiting" : "still"} />
          <div aria-live="polite">
            <div key={title} className="arrive mt-6 text-center">
              <h2 className="text-[24px] leading-[1.1] font-semibold tracking-[-0.04em]">{title}</h2>
              <p className="mx-auto mt-2 max-w-[18.5rem] text-[13.5px] leading-[1.5] text-balance text-muted">{sub}</p>
            </div>
          </div>
          {view.kind !== "done" && (
            <div className="mt-6">
              {methods === "unread" ? (
                <button onClick={read} className={primary}>
                  Try again
                </button>
              ) : !methods ? (
                <div className="skeleton h-11 rounded-xl" />
              ) : view.kind === "away" ? (
                <>
                  {view.url ? (
                    <a href={view.url} target="_blank" rel="noopener" className={primary}>
                      {WAYS[view.provider].icon} Open {providerName(view.provider)}
                    </a>
                  ) : (
                    <button disabled={busy} onClick={() => withProvider(view.provider)} className={`${second} w-full`}>
                      Open the window again
                    </button>
                  )}
                  {several && <Under onClick={back}>Another way</Under>}
                </>
              ) : view.kind === "code" ? (
                <>
                  <CodeEntry key={view.from + (view.challenge ?? "")} from={view.from} busy={busy} failed={error} onCode={(c) => void submitCode(c, view.challenge)} />
                  {problem}
                  <div className="mt-4 flex items-center justify-center gap-5">
                    {several && (
                      <button disabled={busy} onClick={back} className={quiet}>
                        Another way
                      </button>
                    )}
                    {view.from === "email" ? (
                      <button disabled={busy} onClick={emailCode} className={quiet}>
                        Send a new code
                      </button>
                    ) : (
                      <button
                        disabled={busy}
                        onClick={() => {
                          setError(null);
                          setView({ kind: "code", from: view.from === "totp" ? "recovery" : "totp" });
                        }}
                        className={quiet}
                      >
                        {view.from === "totp" ? "Use a recovery code" : "Use your app's code"}
                      </button>
                    )}
                  </div>
                </>
              ) : ways.length === 0 ? (
                <button disabled={busy} onClick={signInAgain} className={primary}>
                  Sign in again
                </button>
              ) : (
                <>
                  <button autoFocus disabled={busy} onClick={() => use(ways[0])} className={primary}>
                    {WAYS[ways[0]].icon} {WAYS[ways[0]].go}
                  </button>
                  {several && (
                    <div className="mt-5 -mb-2 flex flex-wrap items-center justify-center gap-x-3 gap-y-1">
                      {ways.slice(1).map((m) => (
                        <button key={m} disabled={busy} onClick={() => use(m)} aria-label={WAYS[m].go} className={`${quiet} flex h-9 items-center gap-2 rounded-lg px-2.5 whitespace-nowrap hover:bg-fg/[0.05]`}>
                          {WAYS[m].icon} {WAYS[m].name}
                        </button>
                      ))}
                    </div>
                  )}
                </>
              )}
              {view.kind !== "code" && problem}
            </div>
          )}
        </div>
      </AnimatedHeight>
    </ShellDialogSheet>
  );
}

function Under({ onClick, children }: { onClick: () => void; children: ReactNode }) {
  return (
    <button onClick={onClick} className={`${quiet} mx-auto mt-4 block`}>
      {children}
    </button>
  );
}

/** Six digits in six boxes (one field over them, so pasting and autofill work), sent once they're
 *  all there; a recovery code is a plain field. A refused code is cleared to type again. */
function CodeEntry({ from, busy, failed, onCode }: { from: "totp" | "recovery" | "email"; busy: boolean; failed: string | null; onCode: (code: string) => void }) {
  const [code, setCode] = useState("");
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (failed) setCode("");
    input.current?.focus();
  }, [failed]);
  if (from === "recovery")
    return (
      <form
        onSubmit={(e) => {
          e.preventDefault();
          if (code.length === 19) onCode(code);
        }}
      >
        <input
          ref={input}
          aria-label="A recovery code"
          autoComplete="off"
          spellCheck={false}
          readOnly={busy}
          placeholder="xxxx-xxxx-xxxx-xxxx"
          value={code}
          onChange={(e) => setCode(e.target.value.toLowerCase().replace(/[^a-z2-7-]/g, "").slice(0, 19))}
          className="h-12 w-full rounded-xl border border-line-2 bg-canvas px-3 text-center font-mono text-[15px] tracking-[0.06em] outline-none transition-colors focus:border-accent/60"
        />
        <button type="submit" disabled={busy || code.length !== 19} className={`${primary} mt-2.5`}>
          Confirm
        </button>
      </form>
    );
  return (
    <div className="group relative">
      <input
        ref={input}
        inputMode="numeric"
        autoComplete="one-time-code"
        aria-label={from === "email" ? "Code from your email" : "Code from your authenticator app"}
        readOnly={busy}
        value={code}
        onChange={(e) => {
          const next = e.target.value.replace(/\D/g, "").slice(0, 6);
          setCode(next);
          if (next.length === 6 && next !== code) onCode(next);
        }}
        className="absolute inset-0 z-10 w-full cursor-text opacity-0"
      />
      <div aria-hidden className={`grid grid-cols-6 gap-2 transition-opacity ${busy ? "opacity-50" : ""}`}>
        {[0, 1, 2, 3, 4, 5].map((i) => (
          <span
            key={i}
            className={`grid h-13 place-items-center rounded-xl border bg-canvas font-mono text-[22px] transition-colors ${i === Math.min(code.length, 5) ? "border-line-2 group-focus-within:border-accent/70" : "border-line-2"}`}
          >
            {code[i] ?? ""}
          </span>
        ))}
      </div>
    </div>
  );
}
