import { Check, LoaderCircle } from "lucide-react";
import { useEffect, useId, useState } from "react";
import { useNavigate } from "@tanstack/react-router";
import { accountsApi, type Providers, type User } from "@/lib/accounts-api";
import { forgetOperatorToken } from "@/lib/code-token";
import { GitHubMark } from "./agents/brand-icons";
import { useShownOwner } from "./agents/use-connection";
import { Link } from "./link";

const field = "h-8 w-full rounded-lg border border-line-2 bg-canvas px-2.5 text-[12.5px] outline-none transition-colors focus:border-accent/60";
const primary = "flex h-8 items-center gap-2 rounded-lg bg-fg px-3.5 text-[12.5px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-40";

/**
 * The operator's token becoming a person (docs/accounts.md, "Claiming an owner"): their email, the
 * handle of the owner they've been working as (when no account holds it), admin as now. It makes
 * the invite that claims that owner, then signs in with GitHub at that address (or the invite's
 * sign-in page when GitHub isn't set up). Bots, chats and a person's own settings follow.
 */
export function SignInAsYourself({ users }: { users: readonly User[] }) {
  const shown = useShownOwner();
  const navigate = useNavigate();
  const owner = shown?.owner ?? "";
  const holder = owner ? users.find((u) => u.handle === owner) : undefined;
  const [email, setEmail] = useState("");
  const [handle, setHandle] = useState("");
  const [providers, setProviders] = useState<Providers | null | undefined>(undefined);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const ids = { email: useId(), handle: useId(), error: useId() };

  useEffect(() => {
    void accountsApi.info().then((i) => setProviders(i.providers), () => setProviders(null));
  }, []);
  // The owner they work as, offered while no account holds it.
  useEffect(() => {
    if (owner && !holder) setHandle((h) => h || owner);
  }, [owner, holder]);

  const claims = Boolean(owner) && !holder && handle.trim() === owner;
  const github = providers?.github ?? false;

  const go = async () => {
    setBusy(true);
    setError(null);
    try {
      const invite = await accountsApi.invite(email.trim(), { admin: true, handle: handle.trim() || undefined });
      if (github) {
        const { url } = await accountsApi.oauthStart("github", { invite: invite.token, return_to: "/dashboard" });
        // From here on this browser is the person, never the operator's token (as sign-in does).
        forgetOperatorToken();
        window.location.assign(url);
        return;
      }
      await navigate({ href: `/signin?invite=${encodeURIComponent(invite.token)}` });
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  };

  return (
    <section className="rise rounded-xl border border-line-2 bg-sheet p-4 inset-shadow-highlight" aria-labelledby={`${ids.email}-title`}>
      <h2 id={`${ids.email}-title`} className="text-[15px] font-semibold tracking-[-0.03em]">
        Sign in as yourself
      </h2>
      <p className="mt-0.5 max-w-xl text-[12.5px] leading-relaxed text-muted">
        Bots, their chats and your own settings are a person&apos;s, and the admin token isn&apos;t one. Make the account you&apos;ll sign in with: you stay an admin
        {claims ? (
          <>
            , and it holds <span className="font-mono text-fg">{owner}</span> with everything in it.
          </>
        ) : (
          "."
        )}
      </p>
      {holder ? (
        <p className="mt-3 text-[12.5px] text-muted">
          <span className="font-mono text-fg">{owner}</span> is {holder.email}&apos;s account already.{" "}
          <Link href="/signin" className="text-accent hover:underline">
            Sign in with that address
          </Link>
          .
        </p>
      ) : (
        <form
          className="mt-4 grid max-w-md gap-3"
          onSubmit={(e) => {
            e.preventDefault();
            void go();
          }}
        >
          <div className="grid gap-1">
            <label htmlFor={ids.email} className="text-[11.5px] font-medium text-muted">
              Your email
            </label>
            <input
              id={ids.email}
              type="email"
              required
              autoFocus
              autoComplete="email"
              value={email}
              onChange={(e) => setEmail(e.target.value)}
              placeholder="you@example.com"
              aria-describedby={`${ids.email}-hint`}
              className={field}
            />
            <span id={`${ids.email}-hint`} className="text-[11.5px] text-subtle">
              {github ? "Your GitHub account's primary email: GitHub proves it's yours." : "We send a link to it, to prove it's yours."}
            </span>
          </div>
          <div className="grid gap-1">
            <label htmlFor={ids.handle} className="text-[11.5px] font-medium text-muted">
              Handle
            </label>
            <input
              id={ids.handle}
              value={handle}
              onChange={(e) => setHandle(e.target.value.toLowerCase())}
              spellCheck={false}
              autoComplete="off"
              aria-describedby={`${ids.handle}-hint`}
              className={`${field} font-mono`}
            />
            <span id={`${ids.handle}-hint`} className="text-[11.5px] text-subtle">
              {claims
                ? `${owner}'s repos, machines, projects and tokens become your account's.`
                : "A new owner by this name (empty: your GitHub login)."}
            </span>
          </div>
          <p className="flex items-center gap-1.5 text-[12px] text-muted">
            <Check className="size-3.5 text-accent" strokeWidth={1.5} /> Admin, as now
          </p>
          <div>
            <button type="submit" disabled={busy || !email.includes("@") || providers === undefined} className={primary}>
              {busy ? <LoaderCircle className="size-3.5 animate-spin" strokeWidth={1.5} /> : github ? <GitHubMark className="size-3.5" /> : null}
              {github ? "Continue with GitHub" : "Continue"}
            </button>
          </div>
          {error && (
            <p id={ids.error} role="alert" className="arrive text-[12px] text-danger">
              {error}
            </p>
          )}
        </form>
      )}
    </section>
  );
}
