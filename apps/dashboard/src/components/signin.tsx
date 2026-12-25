import { HorizonMark, RollLogo, useReducedMotion } from "@roll/brand";
import { ArrowLeft, Check, Fingerprint, LoaderCircle, Mail } from "lucide-react";
import { useNavigate } from "@tanstack/react-router";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { Link } from "@/components/link";
import { acceptSignIn, accountsApi, AccountsError, refreshSession, signOut, useSession, type Provider, type Providers, type SignInAnswer } from "@/lib/accounts-api";
import { AnimatedHeight } from "./agents/animated-height";
import { GitHubMark, GoogleMark } from "./agents/brand-icons";
import { TokenButton } from "./code/sign-in";
import { useMarkState } from "./mark-state";
import { ProofMark } from "./proof-mark";
import { SignInCrew, type CrewStep } from "./signin-crew";
import { forgetOperatorToken } from "@/lib/code-token";
import { peekReturn, safeReturn } from "@/lib/return-to";
import { loadAnew } from "@/lib/whose-tab";
import { credentialJSON, passkeyAutofillSupported, passkeyProblem, passkeysSupported, requestOptions } from "@/lib/webauthn";

const ERRORS: Record<string, string> = {
  state: "That sign-in took too long or came from another browser. Try again.",
  provider: "The provider didn't let the sign-in through. Try again, or use another way.",
  unverified_email: "That account has no verified email address.",
  not_invited: "No account has that address yet. Ask an admin of this roll to add you, then sign in again.",
  domain_not_allowed: "That address can't sign in to this roll. Ask one of its admins.",
  email_first: "Your first sign-in is by a link to your email. Enter your address below, then link this provider in your account settings.",
  bad_link: "That sign-in link was used or ran out. Enter your email for a new one.",
  invite_email: "That account's email isn't the one the invite was sent to.",
  invite_invalid: "This invite was used, revoked or has run out.",
  owner_held: "The owner this invite claims is someone's account already. Ask an admin for a new invite.",
  owner_suspended: "The owner this invite claims belongs to an account that's turned off. Ask an admin for a new invite.",
  owner_org: "This invite names a team's owner, which an account can't hold. Ask an admin for a new invite.",
  owner_changed: "The owner this invite claims changed since it was made. Ask an admin for a new invite.",
  link_required: "You have an account with that email. Sign in another way, then link it in your account settings.",
  linked_elsewhere: "That identity belongs to another roll account.",
  disabled: "This account is disabled.",
  other_account: "That isn't the account you're signed in to roll with. Nothing changed.",
  domain: "Your company's sign-in vouched for an address outside its domains.",
  sso_required: "Your organization signs you in through its own provider: continue with your work email.",
};


type Step =
  | { kind: "start" }
  | { kind: "code"; email: string; challenge: string }
  // A sign-in mail's link: being opened, or (in a browser that didn't ask for the mail) waiting for a yes.
  | { kind: "link"; confirm?: string }
  | { kind: "mfa"; recovery: boolean }
  | { kind: "reset"; sent: boolean }
  // Someone new, in the beta: on the list until an admin lets them in.
  | { kind: "listed" }
  // Signed in: a beat to see it worked, then on to where they were going.
  | { kind: "done" };

/** How long "You're in" shows before the page moves on (the mark's ripple; none with reduced motion). */
const ARRIVE_MS = 650;

/** The API's answer to someone new while roll is in beta: their address is proved and on the list. */
const BETA_REQUESTED = "beta_requested";

/** Where a provider's window lands after "Confirm it's you" (reauth-dialog.tsx): the page that opened
 *  it goes on by itself, so this one only says how it went and closes. */
export function ConfirmedPage({ error }: { error?: string }) {
  const session = useSession();
  const user = session.status === "signed_in" ? session.user : null;
  useEffect(() => {
    if (error) return;
    const t = setTimeout(() => window.close(), 900);
    return () => clearTimeout(t);
  }, [error]);
  return (
    <main className="grid min-h-svh place-items-center bg-bg px-4 text-center">
      <div className="arrive max-w-[24rem]">
        <ProofMark name={user?.name || user?.handle || "you"} by={<HorizonMark size={26} />} state={error ? "still" : "done"} />
        <h1 className="mt-6 text-[2rem] leading-[1.05] font-semibold tracking-[-0.045em]">{error ? "Not confirmed" : "It's you"}</h1>
        <p role={error ? "alert" : undefined} className="mt-3 text-[14px] leading-relaxed text-muted">
          {error ? (ERRORS[error] ?? "That didn't work. Try again.") : "roll goes on where you left it."} You can close this window.
        </p>
      </div>
    </main>
  );
}

/** `/signin`: Google, GitHub, a company's SSO (by the email's domain) or a link and a code by
 *  email, then the second factor when the account has one. */
export function SignInPage({ invite, link, step, returnTo, error }: { invite?: string; link?: string; step?: string; returnTo?: string; error?: string }) {
  const navigate = useNavigate();
  const session = useSession();
  const { play, state } = useMarkState();
  const [providers, setProviders] = useState<Providers | null>(null);
  // The sign-in options couldn't be read (roll is down, or the network): never "none set up".
  const [unreachable, setUnreachable] = useState(false);
  const [beta, setBeta] = useState(false);
  const [invited, setInvited] = useState<{ email: string } | "invalid" | null>(null);
  const [current, setCurrent] = useState<Step>(error === BETA_REQUESTED ? { kind: "listed" } : link ? { kind: "link" } : step === "second_factor" ? { kind: "mfa", recovery: false } : { kind: "start" });
  const [problem, setProblem] = useState<string | null>(error && error !== BETA_REQUESTED ? (ERRORS[error] ?? "That didn't work. Try again.") : null);
  const [busy, setBusy] = useState(false);
  // Someone is in a field: a bot on the card reads along.
  const [typing, setTyping] = useState(false);
  const to = safeReturn(returnTo);
  // Sent here by an invite's link: only the address it went to can answer it.
  const forInvite = to === "/dashboard/invites";
  // Where a sign-in lands: a mail's link remembers where its person was going.
  // An OAuth page that sent its person here comes first when the return_to was too long to carry.
  const dest = useRef(to === "/dashboard" ? (peekReturn() ?? to) : to);
  const reduced = useReducedMotion();
  // A sign-in made on this page moves on by itself, after its beat; one found (already signed in,
  // or made in another tab) moves on at once.
  const arriving = useRef(false);

  const readProviders = () => {
    setUnreachable(false);
    accountsApi.info().then(
      (i) => {
        setProviders(i.providers);
        setBeta(Boolean(i.beta));
      },
      () => setUnreachable(true),
    );
  };
  useEffect(readProviders, []);
  useEffect(() => {
    if (invite) accountsApi.peekInvite(invite).then((i) => setInvited({ email: i.email }), () => setInvited("invalid"));
  }, [invite]);
  // Signed in already (or just now): on to where they were going. Owing a second factor: ask for it.
  // A mail's link is opened first, whoever the browser was signed in as: it moves on itself.
  useEffect(() => {
    if (session.status === "signed_in" && !arriving.current && current.kind !== "link") navigate({ href: dest.current });
    if (session.status === "mfa_required" && current.kind !== "mfa" && current.kind !== "reset") setCurrent({ kind: "mfa", recovery: false });
  }, [session.status]); // eslint-disable-line react-hooks/exhaustive-deps
  // While the mail is out, its link may be opened in another tab of this browser: this one follows.
  const waitingForMail = current.kind === "code";
  useEffect(() => {
    if (!waitingForMail) return;
    const t = setInterval(() => document.visibilityState === "visible" && void refreshSession(), 3000);
    return () => clearInterval(t);
  }, [waitingForMail]);

  // What went wrong, in the page's words where it has them (the API's own otherwise).
  const explain = (e: unknown) => {
    if (!(e instanceof AccountsError)) return e instanceof Error ? e.message : String(e);
    if (e.code === "bad_code") return "That code isn't right, or it ran out.";
    return (e.code && ERRORS[e.code]) || e.message;
  };
  /** Someone new in the beta: not a failure, their own step. */
  const listed = (e: unknown) => {
    if (!(e instanceof AccountsError && e.code === BETA_REQUESTED)) return false;
    play([["success", 900]], "idle");
    setCurrent({ kind: "listed" });
    return true;
  };
  const run = async (f: () => Promise<void>) => {
    setBusy(true);
    setProblem(null);
    play([["thinking", 900]]);
    try {
      await f();
    } catch (e) {
      if (listed(e)) return;
      play([["error", 700]], "idle");
      setProblem(explain(e));
    } finally {
      setBusy(false);
    }
  };
  const done = (a: SignInAnswer) => {
    if (a.status === "mfa_required") {
      setCurrent({ kind: "mfa", recovery: false });
      acceptSignIn(a);
      return;
    }
    arriving.current = true;
    play([["success", 900]], "idle");
    setCurrent({ kind: "done" });
    const other = acceptSignIn(a);
    window.setTimeout(() => (other ? loadAnew(dest.current) : void navigate({ href: dest.current })), reduced ? 0 : ARRIVE_MS);
  };
  // A sign-in mail's link. The browser that asked for the mail is signed in at once; any other is
  // told whose sign-in it is and asked first (a link someone else sent never signs you in unseen).
  const openLink = (confirm: boolean) => {
    const token = mailLink.current;
    if (!token) return;
    setBusy(true);
    setProblem(null);
    play([["thinking", 900]]);
    accountsApi
      .emailLink(token, confirm)
      .then(
        (a) => {
          if (a.status === "confirm") return setCurrent({ kind: "link", confirm: a.email });
          if (a.return_to) dest.current = safeReturn(a.return_to);
          done(a);
        },
        (e) => {
          if (listed(e)) return;
          play([["error", 700]], "idle");
          setProblem(explain(e));
          setCurrent({ kind: "start" });
        },
      )
      .finally(() => setBusy(false));
  };
  // Kept here: the token is off the address bar by the time its person says "that's me".
  const mailLink = useRef(link);
  const opened = useRef(false);
  useEffect(() => {
    // Once: the link works once, and the token leaves the address bar (and the history) at once.
    // After the session is known: a browser already signed in sends its CSRF token with the link.
    if (!mailLink.current || opened.current || session.status === "loading") return;
    opened.current = true;
    void navigate({ href: "/signin", replace: true });
    openLink(false);
  }, [session.status]); // eslint-disable-line react-hooks/exhaustive-deps
  const sendMail = (email: string) =>
    run(async () => {
      const { challenge } = await accountsApi.emailStart(email, invite, to);
      setCurrent({ kind: "code", email, challenge });
    });
  // Passkey autofill (GitHub's and Google's): on the start page, the email field offers the
  // passkeys this browser holds for roll; picking one signs in. A browser runs one passkey request
  // at a time, so the button below cancels this one first.
  const autofill = useRef<AbortController | null>(null);
  const autofillOn = current.kind === "start" && Boolean(providers?.passkey);
  useEffect(() => {
    if (!autofillOn) return;
    const ctrl = new AbortController();
    autofill.current = ctrl;
    void (async () => {
      if (!(await passkeyAutofillSupported())) return;
      const o = await accountsApi.passkeySigninOptions().catch(() => null);
      if (!o || ctrl.signal.aborted) return;
      let used: PublicKeyCredential | null = null;
      try {
        used = (await navigator.credentials.get({ publicKey: requestOptions(o.publicKey), mediation: "conditional", signal: ctrl.signal } as CredentialRequestOptions)) as PublicKeyCredential | null;
      } catch {
        return; // cancelled, or nothing picked
      }
      if (used && !ctrl.signal.aborted) void run(async () => done(await accountsApi.passkeySignin(o.id, credentialJSON(used))));
    })();
    return () => ctrl.abort();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [autofillOn]);
  // A passkey: on its own from the start page, or as the second factor a sign-in owes.
  const passkey = () =>
    run(async () => {
      autofill.current?.abort();
      const o = await accountsApi.passkeySigninOptions();
      let used: PublicKeyCredential | null;
      try {
        used = (await navigator.credentials.get({ publicKey: requestOptions(o.publicKey) })) as PublicKeyCredential | null;
      } catch (e) {
        throw new Error(passkeyProblem(e));
      }
      if (!used) throw new Error("No passkey was used.");
      done(await accountsApi.passkeySignin(o.id, credentialJSON(used)));
    });
  const owedPasskey = session.status === "mfa_required" && session.methods.includes("passkey") && passkeysSupported();
  const oauth = (p: Provider) =>
    run(async () => {
      const { url } = await accountsApi.oauthStart(p, { invite, return_to: to });
      // A person's own sign-in: the operator token this browser kept goes (it would act for them).
      forgetOperatorToken();
      window.location.assign(url);
    });

  const inviteBad = invited === "invalid";
  // What's on the card: a change of it arrives (a short fade up), and the card's height follows.
  const stepKey = current.kind === "link" ? (current.confirm ? "confirm" : "opening") : current.kind === "mfa" ? `mfa-${current.recovery}` : current.kind === "reset" ? `reset-${current.sent}` : current.kind;
  const crew: CrewStep =
    current.kind === "done" || current.kind === "listed" ? "done" : busy ? "busy" : problem || unreachable ? "problem" : current.kind === "code" ? "mail" : current.kind !== "start" ? "check" : typing ? "typing" : "start";
  return (
    <main className="relative isolate min-h-svh overflow-hidden bg-bg">
      <Link href="/" aria-label="roll home" className="absolute top-6 left-5 z-10 sm:left-10 md:top-8 md:left-[clamp(2.5rem,5vw,6rem)] desktop:hidden">
        <RollLogo state={state} size={20} />
      </Link>
      <div className="mx-auto w-full max-w-[28rem] px-4 pt-[6.5rem] pb-10 md:pt-[clamp(3rem,22svh-5.5rem,9rem)]">
        <div key={current.kind === "mfa" || current.kind === "reset" ? current.kind : stepKey} className="arrive mb-7 text-center">
          <h1 className="text-[clamp(2.25rem,4vw,3.25rem)] leading-[1.03] font-semibold tracking-[-0.05em]">
            {current.kind === "mfa"
              ? "One more step"
              : current.kind === "reset"
                ? "Ask an admin"
                : current.kind === "code"
                  ? "Check your email"
                  : current.kind === "done"
                    ? "You're in"
                    : current.kind === "listed"
                      ? "You're on the list"
                      : current.kind === "link" && current.confirm
                        ? "Is this you?"
                        : "Sign in to roll"}
          </h1>
          <p className="mt-3 text-[15px] leading-[1.5] text-muted">
            {current.kind === "mfa"
              ? "Enter the code from your authenticator app."
              : current.kind === "reset"
                ? "To reset your second factor."
                : current.kind === "code"
                  ? "A sign-in link and a code are on their way."
                  : current.kind === "done"
                    ? "Taking you to roll…"
                    : current.kind === "listed"
                      ? "We'll email you when it's your turn."
                    : current.kind === "link"
                      ? current.confirm
                        ? "This link was asked for in another browser."
                        : "Signing you in…"
                      : invited && invited !== "invalid"
                        ? `You're invited as ${invited.email}.`
                        : forInvite
                          ? "Use the address your invite was sent to."
                          : "The cloud your agents ship to."}
          </p>
        </div>
        <SignInCrew step={crew} state={busy ? "thinking" : state} />
        <div
          className="rounded-2xl border border-line-2 bg-panel p-5"
          onFocus={(e) => setTyping(e.target instanceof HTMLInputElement || e.target instanceof HTMLTextAreaElement)}
          onBlur={() => setTyping(false)}
        >
          <AnimatedHeight>
          {problem && (
            <p key={problem} role="alert" className="arrive mb-4 rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-[12.5px] leading-relaxed text-danger">
              {problem}
            </p>
          )}
          {inviteBad && !problem && <p className="mb-4 rounded-lg border border-line-2 px-3 py-2 text-[12.5px] text-muted">{ERRORS.invite_invalid}</p>}
          <div key={stepKey} className="arrive">

          {current.kind === "start" && (
            <Start
              providers={unreachable ? "unreachable" : providers}
              onRetry={readProviders}
              onToken={() => window.location.assign(to)}
              busy={busy}
              beta={beta && !invited}
              defaultEmail={invited && invited !== "invalid" ? invited.email : ""}
              onOauth={oauth}
              onPasskey={passkey}
              onEmail={(email) =>
                run(async () => {
                  // A domain with SSO goes to the company's provider; any other gets a link and a code.
                  if (providers?.sso) {
                    try {
                      const { url } = await accountsApi.ssoStart(email, { invite, return_to: to });
                      forgetOperatorToken();
                      window.location.assign(url);
                      return;
                    } catch (e) {
                      if (!(e instanceof AccountsError && e.code === "no_sso") || !providers.email) throw e;
                    }
                  }
                  const { challenge } = await accountsApi.emailStart(email, invite, to);
                  setCurrent({ kind: "code", email, challenge });
                })
              }
            />
          )}
          {current.kind === "code" && (
            <>
              <Code
                key={current.challenge}
                label={
                  <>
                    Open the link we sent to <b className="font-medium text-fg">{current.email}</b> and you&apos;re in. Or enter the code from the same mail:
                  </>
                }
                busy={busy}
                length={6}
                onSubmit={(code) => run(async () => done(await accountsApi.emailVerify(current.challenge, code)))}
                onBack={() => setCurrent({ kind: "start" })}
              />
              <p className="mt-4 flex items-center gap-2 border-t border-line pt-3 text-[11.5px] text-muted">
                <span className="pulse-dot size-1.5 shrink-0 rounded-full bg-accent" aria-hidden />
                Waiting for you. This page moves on by itself when the link is opened in this browser.
              </p>
              <p className="mt-2 text-[11.5px] leading-relaxed text-subtle">
                Both work once, for 10 minutes. Nothing there? Check spam, or <SendAgain key={current.challenge} busy={busy} onSend={() => sendMail(current.email)} />.{!beta && " A mail only goes to an address that's been added."}
              </p>
            </>
          )}
          {current.kind === "listed" && (
            <div className="space-y-4">
              <p className="text-[12.5px] leading-relaxed text-muted">
                roll is in beta, and we let people in a few at a time. When you&apos;re in, sign in here the same way and your account is made.
                {forInvite && " Your invite runs out after 7 days: if that's before you're in, ask for a new link."}
              </p>
              <button onClick={() => setCurrent({ kind: "start" })} className={button}>
                Use another address
              </button>
            </div>
          )}
          {current.kind === "link" &&
            (current.confirm ? (
              <div className="space-y-2.5">
                <p className="text-[12.5px] leading-relaxed text-muted">
                  Continue to sign this browser in as <b className="font-medium text-fg">{current.confirm}</b>. If you didn&apos;t ask for a sign-in link yourself, don&apos;t.
                </p>
                <button disabled={busy} onClick={() => openLink(true)} className="flex h-11 w-full items-center justify-center rounded-lg bg-fg text-[13.5px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-40">
                  Continue as {current.confirm}
                </button>
                <button disabled={busy} onClick={() => setCurrent({ kind: "start" })} className={button}>
                  That&apos;s not me
                </button>
              </div>
            ) : (
              <div className="grid h-24 place-items-center">
                <LoaderCircle className="size-4 animate-spin text-subtle motion-reduce:animate-none" />
              </div>
            ))}
          {current.kind === "mfa" && (
            <>
              <Code
                key={String(current.recovery)}
                label={current.recovery ? "A recovery code, xxxx-xxxx-xxxx-xxxx. Each works once." : "The 6-digit code your authenticator app shows for roll."}
                busy={busy}
                length={current.recovery ? 19 : 6}
                recovery={current.recovery}
                onSubmit={(code) => run(async () => done(current.recovery ? await accountsApi.recoverySignin(code) : await accountsApi.totpSignin(code)))}
              />
              {owedPasskey && (
                <button disabled={busy} onClick={passkey} className={`${button} mt-3`}>
                  <Fingerprint className="size-4" /> Use a passkey
                </button>
              )}
              <button onClick={() => setCurrent({ kind: "mfa", recovery: !current.recovery })} className="mt-3 text-[12px] text-muted hover:text-fg">
                {current.recovery ? "Use the authenticator app" : "Lost your phone? Use a recovery code"}
              </button>
              {current.recovery && (
                <button onClick={() => setCurrent({ kind: "reset", sent: false })} className="mt-1.5 block text-[12px] text-muted hover:text-fg">
                  Lost your codes too? Ask an admin to reset it
                </button>
              )}
              {/* The half-made sign-in ends (signout works at any level), and the page starts again. */}
              <button disabled={busy} onClick={() => run(async () => (await signOut(), setCurrent({ kind: "start" })))} className="mt-1.5 block text-[12px] text-muted hover:text-fg">
                Sign in another way
              </button>
            </>
          )}
          {current.kind === "reset" && (
            <>
              {current.sent ? (
                <p className="text-[12.5px] leading-relaxed text-muted">
                  Your admins have it. One of them will check it&apos;s you some other way (a call, in person), then reset your second factor: you&apos;ll get an email, and can sign in again
                  with a code.
                </p>
              ) : (
                <ResetAsk busy={busy} onSubmit={(reason) => run(async () => (await accountsApi.requestReset(reason), setCurrent({ kind: "reset", sent: true })))} />
              )}
              <button onClick={() => setCurrent({ kind: "mfa", recovery: false })} className="mt-3 text-[12px] text-muted hover:text-fg">
                Back
              </button>
            </>
          )}
          {current.kind === "done" && (
            <div className="grid h-24 place-items-center">
              <span className="grid size-9 place-items-center rounded-full bg-accent/10 text-accent">
                <Check className="size-4" strokeWidth={1.5} />
              </span>
            </div>
          )}
          </div>
          </AnimatedHeight>
        </div>

        <p className="mx-auto mt-4 w-fit rounded-2xl bg-bg px-3 py-1 text-center text-[12px] leading-relaxed text-balance text-subtle">
          By signing in you agree to the{" "}
          <Link href="/legal/terms" className="text-muted underline decoration-line-3 underline-offset-2 transition-colors hover:text-fg">
            terms
          </Link>
          . The{" "}
          <Link href="/legal/privacy" className="text-muted underline decoration-line-3 underline-offset-2 transition-colors hover:text-fg">
            privacy policy
          </Link>{" "}
          says what roll keeps about you.
        </p>
      </div>
    </main>
  );
}

/** What a person who lost every second factor tells their admins (they read it before calling). */
function ResetAsk({ busy, onSubmit }: { busy: boolean; onSubmit: (reason: string) => void }) {
  const [reason, setReason] = useState("");
  return (
    <form
      className="space-y-2.5"
      onSubmit={(e) => {
        e.preventDefault();
        if (reason.trim()) onSubmit(reason.trim());
      }}
    >
      <p className="text-[12.5px] leading-relaxed text-muted">An admin can reset your second factor once they&apos;ve checked it&apos;s you. Tell them what happened and how to reach you.</p>
      <textarea
        autoFocus
        rows={3}
        maxLength={500}
        value={reason}
        onChange={(e) => setReason(e.target.value)}
        placeholder="Lost my phone and my recovery codes. Call me on…"
        className="w-full resize-none rounded-lg border border-line-2 bg-bg px-3 py-2 text-[13px] outline-none transition-colors focus:border-accent/60"
      />
      <button type="submit" disabled={busy || !reason.trim()} className="flex h-11 w-full items-center justify-center rounded-lg bg-fg text-[13.5px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-40">
        Ask an admin
      </button>
    </form>
  );
}

const button =
  "flex h-11 w-full items-center justify-center gap-2.5 rounded-lg border border-line-2 bg-panel text-[13.5px] font-medium transition-colors hover:border-subtle disabled:opacity-50";

/** "Send it again", once the first mail has had a moment to arrive. */
function SendAgain({ busy, onSend }: { busy: boolean; onSend: () => void }) {
  const [ready, setReady] = useState(false);
  useEffect(() => {
    const t = setTimeout(() => setReady(true), 20_000);
    return () => clearTimeout(t);
  }, []);
  return (
    <button type="button" disabled={busy || !ready} onClick={onSend} className="text-muted underline decoration-line-3 underline-offset-2 transition-colors hover:text-fg disabled:no-underline disabled:opacity-60">
      send it again
    </button>
  );
}

function Start({
  providers,
  beta,
  busy,
  defaultEmail,
  onOauth,
  onEmail,
  onPasskey,
  onRetry,
  onToken,
}: {
  providers: Providers | "unreachable" | null;
  /** Anyone can ask to join: someone new is told what happens. */
  beta: boolean;
  onRetry: () => void;
  /** Signed in by token: on to where they were going, as a person's sign-in goes. */
  onToken: () => void;
  busy: boolean;
  defaultEmail: string;
  onOauth: (p: Provider) => void;
  onEmail: (email: string) => void;
  onPasskey: () => void;
}) {
  const [email, setEmail] = useState(defaultEmail);
  useEffect(() => setEmail((e) => e || defaultEmail), [defaultEmail]);
  // Which way was pressed: its button turns while the page works.
  const [via, setVia] = useState<Provider | "passkey" | "email" | null>(null);
  const turning = <LoaderCircle className="size-4 animate-spin motion-reduce:animate-none" />;
  if (!providers)
    return (
      <div className="grid h-32 place-items-center">
        <LoaderCircle className="size-4 animate-spin text-subtle motion-reduce:animate-none" />
      </div>
    );
  if (providers === "unreachable")
    return (
      <div className="space-y-2.5">
        <p className="text-[12.5px] leading-relaxed text-muted">Can&apos;t reach roll right now, so the ways to sign in aren&apos;t known yet.</p>
        <button onClick={onRetry} className={button}>
          Try again
        </button>
      </div>
    );
  const withPasskey = Boolean(providers.passkey) && passkeysSupported();
  const social = providers.github || providers.google || withPasskey;
  // The email box serves a code, a company's SSO, or both.
  const byEmail = providers.email || Boolean(providers.sso);
  // A new install, where the token its operator started it with is the only way in.
  if (!social && !byEmail)
    return (
      <div className="space-y-3">
        <p className="text-[12.5px] leading-relaxed text-muted">Sign-in isn&apos;t set up on this roll yet. Until it is, whoever runs it signs in with its token.</p>
        <TokenButton label="Use the token" onSignedIn={onToken} />
      </div>
    );
  return (
    <div className="space-y-2.5">
      {providers.google && (
        <button disabled={busy} onClick={() => (setVia("google"), onOauth("google"))} className={button}>
          {busy && via === "google" ? turning : <GoogleMark className="size-4" />} Continue with Google
        </button>
      )}
      {providers.github && (
        <button disabled={busy} onClick={() => (setVia("github"), onOauth("github"))} className={button}>
          {busy && via === "github" ? turning : <GitHubMark className="size-4" />} Continue with GitHub
        </button>
      )}
      {withPasskey && (
        <button disabled={busy} onClick={() => (setVia("passkey"), onPasskey())} className={button}>
          {busy && via === "passkey" ? turning : <Fingerprint className="size-4" />} Sign in with a passkey
        </button>
      )}
      {social && byEmail && (
        <div className="flex items-center gap-3 py-1 text-[11px] text-subtle">
          <span className="h-px flex-1 bg-line" /> or <span className="h-px flex-1 bg-line" />
        </div>
      )}
      {byEmail && (
        <form
          className="space-y-2.5"
          onSubmit={(e) => {
            e.preventDefault();
            if (!email.includes("@")) return;
            setVia("email");
            onEmail(email.trim());
          }}
        >
          <input
            type="email"
            autoComplete="username webauthn"
            required
            value={email}
            onChange={(e) => setEmail(e.target.value)}
            placeholder="you@company.com"
            className="h-11 w-full rounded-lg border border-line-2 bg-bg px-3 text-[13px] outline-none transition-colors focus:border-accent/60"
          />
          <button type="submit" disabled={busy || !email.includes("@")} className="flex h-11 w-full items-center justify-center gap-2 rounded-lg bg-fg text-[13.5px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-40">
            {busy && via === "email" ? turning : <Mail className="size-4" />} Continue with email
          </button>
        </form>
      )}
      {beta && <p className="pt-2 text-center text-[12px] leading-relaxed text-subtle">New here? roll is in beta: sign in to get on the list.</p>}
    </div>
  );
}

/** A one-time code: sent as soon as it's whole (6 digits), or on Enter for a recovery code. */
function Code({
  label,
  busy,
  length,
  recovery = false,
  onSubmit,
  onBack,
}: {
  label: ReactNode;
  busy: boolean;
  length: number;
  recovery?: boolean;
  onSubmit: (code: string) => void;
  onBack?: () => void;
}) {
  const [code, setCode] = useState("");
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => input.current?.focus(), []);
  const clean = (v: string) => (recovery ? v.toLowerCase().replace(/[^a-z2-7-]/g, "").slice(0, length) : v.replace(/\D/g, "").slice(0, length));
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        if (code.length === length) onSubmit(code);
      }}
    >
      <p className="mb-3 text-[12.5px] leading-relaxed text-muted">{label}</p>
      <input
        ref={input}
        inputMode={recovery ? "text" : "numeric"}
        autoComplete="one-time-code"
        value={code}
        disabled={busy}
        onChange={(e) => {
          const v = clean(e.target.value);
          setCode(v);
          if (!recovery && v.length === length) onSubmit(v);
        }}
        placeholder={recovery ? "xxxx-xxxx-xxxx-xxxx" : "000000"}
        className={`h-12 w-full rounded-lg border border-line-2 bg-bg px-3 text-center font-mono outline-none transition-colors focus:border-accent/60 ${recovery ? "text-[15px] tracking-[0.08em]" : "text-[22px] tracking-[0.5em]"}`}
      />
      <div className="mt-3 flex items-center justify-between">
        {onBack ? (
          <button type="button" onClick={onBack} className="flex items-center gap-1 text-[12px] text-muted hover:text-fg">
            <ArrowLeft className="size-3.5" /> Another way
          </button>
        ) : (
          <span />
        )}
        <button type="submit" disabled={busy || code.length !== length} className="h-8 rounded-lg bg-fg px-3.5 text-[12.5px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-40">
          {busy ? "Checking…" : "Sign in"}
        </button>
      </div>
    </form>
  );
}
