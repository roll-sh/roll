import { Link2 } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { AppShell } from "@/components/app-shell";
import { Link } from "@/components/link";
import { useSession } from "@/lib/accounts-api";
import { chatLinksApi, type ChatLink as Linked, type ChatLinkCode } from "@/lib/chat-links-api";
import { btn, Connecting, EmptyPanel, ErrorNote, panel, primary } from "./ui";

const PLATFORM = { slack: "Slack", discord: "Discord" } as const;
const when = (ms: number) => new Date(ms).toLocaleDateString(undefined, { month: "short", day: "numeric", year: "numeric" });

/**
 * A person's chat identities (docs/code/chatops.md, "Other products' cards"). The link roll gives
 * someone in Slack or Discord lands here with `?code=`: the page says which chat user it would tie
 * to this account, and only their confirming does it, so a link someone else sent ties nothing
 * unseen.
 */
export function ChatLink({ code: linked }: { code?: string }) {
  const session = useSession();
  // Kept here and taken out of the address bar as soon as it's read.
  const [code] = useState(linked);
  useEffect(() => {
    if (linked && typeof window !== "undefined") window.history.replaceState(window.history.state, "", window.location.pathname);
  }, [linked]);
  const signedIn = session.status === "signed_in";
  const [what, setWhat] = useState<ChatLinkCode | null>(null);
  const [mine, setMine] = useState<Linked[] | null>(null);
  const [done, setDone] = useState<Linked | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const load = useCallback(() => {
    chatLinksApi.mine().then(setMine, (e: Error) => setError(e.message));
  }, []);
  useEffect(() => {
    if (!signedIn) return;
    load();
    if (code) chatLinksApi.preview(code).then(setWhat, (e: Error) => setError(e.message));
  }, [signedIn, code, load]);

  const run = async (f: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await f();
      load();
    } catch (e) {
      setError((e as Error).message);
    }
    setBusy(false);
  };

  return (
    <AppShell crumb="Chat identities">
      <div className="mx-auto flex w-full max-w-2xl flex-col gap-4 py-2">
        <div>
          <h1 className="text-[22px] font-semibold tracking-[-0.045em]">Chat identities</h1>
          <p className="text-[13px] text-muted">Your Slack and Discord users roll knows are you. A button you press there acts as you, with what you may do signed in.</p>
        </div>
        <ErrorNote error={error} />
        {!signedIn && session.status !== "loading" && (
          <EmptyPanel>
            <p className="text-[13px] text-muted">
              Sign in, then open the link from chat again. <Link href={`/signin?return_to=${encodeURIComponent("/dashboard/chat-link")}`} className="text-accent">Sign in</Link>
            </p>
          </EmptyPanel>
        )}
        {done && (
          <div className="rise rounded-xl border border-line bg-panel px-4 py-3 text-[13px]">
            Linked. Press the button in {PLATFORM[done.platform]} again.
          </div>
        )}
        {signedIn && code && what && !done && (
          <section className={`${panel} rise flex flex-col gap-3 p-4`}>
            <h2 className="text-[14px] font-medium">Is this you?</h2>
            <p className="text-[13px] text-muted">
              <span className="font-medium text-fg">{what.user_name || what.user}</span> <span className="font-mono text-[12px]">{what.user}</span> in the {PLATFORM[what.platform]} {what.platform === "slack" ? "workspace" : "server"}{" "}
              <span className="font-medium text-fg">{what.team}</span>. Link it only if you pressed the button yourself: whoever uses that chat user then acts as you in roll, until you unlink it. You'll get an email saying so.
            </p>
            {what.linked && (
              <p className="text-[13px] text-muted">
                Your account already has a chat user there, <span className="font-mono text-[12px]">{what.linked}</span>. Unlink it below first: one chat user a {what.platform === "slack" ? "workspace" : "server"} acts as you.
              </p>
            )}
            <div className="flex gap-2">
              <button
                className={primary}
                disabled={busy || !!what.linked}
                onClick={() =>
                  run(async () => {
                    setDone(await chatLinksApi.link(code));
                  })
                }
              >
                {busy ? <span className="shimmer">Linking…</span> : "Yes, link it"}
              </button>
              <Link href="/dashboard" className={btn}>
                Not me
              </Link>
            </div>
          </section>
        )}
        {signedIn &&
          (mine === null ? (
            <Connecting shape="lines" rows={2} label="Loading your links…" />
          ) : mine.length === 0 ? (
            !code && (
              <EmptyPanel>
                <Link2 className="size-6 text-muted" strokeWidth={1.5} />
                <span className="text-[13px] text-muted">Nothing linked. roll gives you a link the first time you press one of its buttons in chat.</span>
              </EmptyPanel>
            )
          ) : (
            <section className={`${panel} overflow-hidden`}>
              <h2 className="border-b border-line px-4 py-2.5 text-[13px] font-medium">Linked to you</h2>
              <ul className="divide-y divide-line">
                {mine.map((l) => (
                  <li key={l.id} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-4 py-3 text-[13px]">
                    <span className="min-w-0 flex-1 truncate font-medium">
                      {PLATFORM[l.platform]} · {l.team}
                    </span>
                    <span className="font-mono text-[12px] text-subtle">{l.user}</span>
                    <span className="font-mono text-[12px] text-subtle">{when(l.linked_at)}</span>
                    <button
                      className={btn}
                      disabled={busy}
                      onClick={() =>
                        run(async () => {
                          await chatLinksApi.unlink(l.id);
                          // The one that stood in the way of the link being confirmed is gone.
                          setWhat((w) => (w && w.linked === l.user ? { ...w, linked: null } : w));
                        })
                      }
                    >
                      Unlink
                    </button>
                  </li>
                ))}
              </ul>
            </section>
          ))}
      </div>
    </AppShell>
  );
}
