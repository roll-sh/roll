import { FolderInput, KeyRound, Plug, UserRound } from "lucide-react";
import { useEffect, useRef, useState, type CSSProperties } from "react";
import type { BotRequest, ProfileConnectRequest, ProfileSecretRequest } from "@/lib/bots-api";
import { authorizeHref, connectLanding, leave, myConnectionsApi, withoutLanding } from "@/lib/my-connections";
import { errorText } from "@/lib/error-text";
import { Busy } from "./session-parts";
import { submitAnswer, type Answering } from "./request-answer";

/**
 * A bot's cards about the person's own space (docs/code/bots.md §4.5, §7.9): where something it
 * makes goes ("Where should @scribe make the repo notes?", one tap each), and a secret it asks to
 * keep in their profile, whose value they type here and which goes straight into their own roll
 * secrets project, never to the bot.
 */

const card = "pop-in ml-9 rounded-xl border border-line bg-fg/[0.02] px-3.5 py-2.5";
const rising = { "--pop-from": "4px" } as CSSProperties;
const button = "inline-flex h-7 items-center rounded-lg px-2.5 text-[12.5px] font-medium transition outline-none focus-visible:ring-2 focus-visible:ring-accent/70 disabled:opacity-50 max-sm:min-h-9";

const SEEN_BY = { private: "Private", members: "Members only", public: "Public" };

/** Where it goes: the title in one line, each place a button, "Don't" last. */
export function PlaceCard({ request: r, handle, answering: x }: { request: BotRequest; handle: string; answering: Answering }) {
  const go = r.options.filter((o) => o.id !== "decline");
  const no = r.options.find((o) => o.id === "decline");
  return (
    <div role="group" aria-label={`@${handle} asks: ${r.title}`} style={rising} className={card}>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
        <p className="flex min-w-0 flex-1 basis-60 items-baseline gap-2 text-[13.5px] text-fg/90">
          <FolderInput aria-hidden strokeWidth={1.5} className="size-3.5 shrink-0 translate-y-[2px] text-subtle" />
          <span className="min-w-0 text-pretty">
            {r.title}
            {r.place?.visibility && <span className="ml-1.5 rounded border border-line px-1 py-px text-[11px] text-muted">{SEEN_BY[r.place.visibility]}</span>}
          </span>
        </p>
        <div className="ml-auto flex shrink-0 flex-wrap items-center gap-1.5">
          {no && (
            <button type="button" disabled={x.busy !== null} onClick={() => void x.answer(no.id, no.label)} className={`${button} border border-line text-fg/85 hover:border-line-2 hover:text-fg`}>
              {x.busy === no.id ? <Busy on>{no.label}</Busy> : no.label}
            </button>
          )}
          {go.map((o, i) => (
            <button key={o.id} type="button" disabled={x.busy !== null} onClick={() => void x.answer(o.id, o.label)} className={`${button} ${o.primary || (i === 0 && go.length === 1) ? "bg-fg text-bg hover:opacity-90" : "border border-line text-fg/85 hover:border-line-2 hover:text-fg"}`}>
              {x.busy === o.id ? <Busy on>{o.label}</Busy> : o.label}
            </button>
          ))}
        </div>
      </div>
      {r.body && <p className="mt-1 pl-[22px] text-[12px] text-subtle">{r.body}</p>}
      {x.error && (
        <p role="alert" className="mt-1.5 pl-[22px] text-[12px] text-danger">
          {x.error}
        </p>
      )}
    </div>
  );
}

/**
 * The value of a secret for the person's profile, typed by them and written to their own roll
 * secrets; then the card is answered `saved`, and the bot learns only that it's there.
 */
export function ProfileSecretForm({ request: r, owner, onSaved }: { request: BotRequest & { profile_secret: ProfileSecretRequest }; owner: string; onSaved?: (saved: BotRequest) => void }) {
  const [value, setValue] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // The value is in their secrets already: a retry only tells the card, never writes it twice.
  const [stored, setStored] = useState(false);
  const name = r.profile_secret.name;
  const save = async () => {
    if (!value && !stored) return;
    setBusy(true);
    setError(null);
    try {
      if (!stored) {
        const { saveProfileSecret } = await import("@/lib/profile-secret");
        await saveProfileSecret(r.profile_secret, value);
        setStored(true);
        setValue("");
      }
      onSaved?.(await submitAnswer(owner, r, { option: "saved", text: null }));
    } catch (e) {
      setError(errorText(e));
      setBusy(false);
    }
  };
  return (
    <form
      className="mt-2 flex flex-wrap items-center gap-2"
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
    >
      {stored ? (
        <p className="min-w-0 flex-1 basis-52 text-[12.5px] text-muted">Saved in your own secrets.</p>
      ) : (
        <label className="flex min-w-0 flex-1 basis-52 items-center gap-2 rounded-lg border border-line bg-bg/40 px-2.5 transition-colors focus-within:border-line-2">
          <KeyRound aria-hidden strokeWidth={1.5} className="size-3.5 shrink-0 text-subtle" />
          <span className="sr-only">Value of {name}</span>
          <input type="password" autoComplete="off" spellCheck={false} data-1p-ignore data-lpignore="true" value={value} onChange={(e) => setValue(e.target.value)} placeholder={name} className="h-8 min-w-0 flex-1 bg-transparent font-mono text-[12.5px] outline-none placeholder:text-subtle max-sm:h-9" />
        </label>
      )}
      <button type="submit" disabled={(!value && !stored) || busy} className={`${button} bg-fg text-bg hover:opacity-90`}>
        {busy ? <Busy on>Saving</Busy> : stored ? "Try again" : "Save"}
      </button>
      {error && (
        <p role="alert" className="basis-full text-[12px] text-danger">
          {error}
        </p>
      )}
    </form>
  );
}

/** The chat's card for it: the line, the field, and "Don't save". */
export function ProfileSecretCard({ request: r, handle, owner, answering: x, onSaved }: { request: BotRequest & { profile_secret: ProfileSecretRequest }; handle: string; owner: string; answering: Answering; onSaved?: (saved: BotRequest) => void }) {
  return (
    <div role="group" aria-label={`@${handle} asks: ${r.title}`} style={rising} className={card}>
      <div className="flex items-baseline gap-2">
        <KeyRound aria-hidden strokeWidth={1.5} className="size-3.5 shrink-0 translate-y-[2px] text-subtle" />
        <p className="min-w-0 flex-1 text-[13.5px] text-fg/90">
          Keep <code className="rounded bg-fg/[0.06] px-1 py-px font-mono text-[0.9em]">{r.profile_secret.name}</code> in your own secrets
        </p>
        <button type="button" disabled={x.busy !== null} onClick={() => void x.answer("decline", "Don't save")} className="shrink-0 text-[12px] text-muted transition-colors hover:text-fg disabled:opacity-50">
          Don&apos;t save
        </button>
      </div>
      <div className="pl-[22px]">
        <ProfileSecretForm request={r} owner={owner} onSaved={onSaved} />
        <p className="mt-1.5 text-[12px] text-subtle">
          It goes straight into your own roll secrets; @{handle} never sees it. Or in a terminal:{" "}
          <code className="font-mono text-[11.5px] text-muted select-all">{r.profile_secret.command}</code>
        </p>
      </div>
      {x.error && (
        <p role="alert" className="mt-1.5 pl-[22px] text-[12px] text-danger">
          {x.error}
        </p>
      )}
    </div>
  );
}

/** A bot's write to the person's profile, waiting on them: what it wrote, Keep or Don't. Nothing of it applies until they keep it. */
export function ConfirmCard({ request: r, handle, answering: x }: { request: BotRequest; handle: string; answering: Answering }) {
  const quoted = r.body
    .split("\n")
    .filter((l) => l.startsWith(">"))
    .map((l) => l.replace(/^> ?/, ""))
    .join("\n");
  const keep = r.options.find((o) => o.id === "confirm");
  const no = r.options.find((o) => o.id === "decline");
  const kind = r.profile_confirm?.kind === "note" ? "a note" : "a preference";
  return (
    <div role="group" aria-label={`@${handle} asks: ${r.title}`} style={rising} className={card}>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
        <p className="flex min-w-0 flex-1 basis-60 items-baseline gap-2 text-[13.5px] text-fg/90">
          <UserRound aria-hidden strokeWidth={1.5} className="size-3.5 shrink-0 translate-y-[2px] text-subtle" />
          <span className="min-w-0 text-pretty">
            Keep {kind} from @{handle}: <span className="text-fg">“{quoted || r.title}”</span>
          </span>
        </p>
        <div className="ml-auto flex shrink-0 items-center gap-1.5">
          {no && (
            <button type="button" disabled={x.busy !== null} onClick={() => void x.answer(no.id, "Discard")} className={`${button} border border-line text-fg/85 hover:border-line-2 hover:text-fg`}>
              Discard
            </button>
          )}
          {keep && (
            <button type="button" disabled={x.busy !== null} onClick={() => void x.answer(keep.id, "Keep")} className={`${button} bg-fg text-bg hover:opacity-90`}>
              {x.busy === keep.id ? <Busy on>Keep</Busy> : "Keep"}
            </button>
          )}
        </div>
      </div>
      <p className="mt-1 pl-[22px] text-[12px] text-subtle">Nothing of it reaches your bots until you keep it.</p>
      {x.error && (
        <p role="alert" className="mt-1.5 pl-[22px] text-[12px] text-danger">
          {x.error}
        </p>
      )}
    </div>
  );
}

/**
 * A connection's card (docs/mcp.md, "A person's own connections"): "Connect your Linear", one
 * press that signs them in at the service itself and lands back here, where it's answered
 * `connected` so the bot finds its tools from its next turn. "Not now" declines.
 */
export function ConnectCard({ request: r, handle, answering: x }: { request: BotRequest & { profile_connect: ProfileConnectRequest }; handle: string; answering: Answering }) {
  const c = r.profile_connect;
  const [leaving, setLeaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Back from the sign-in, on this page: the card says how it went, once, and the address is tidied.
  const landed = useRef(false);
  useEffect(() => {
    if (landed.current || r.state !== "open") return;
    const l = connectLanding(window.location.search);
    if (!l || l.upstream !== c.name) return;
    landed.current = true;
    window.history.replaceState(window.history.state, "", window.location.pathname + withoutLanding(window.location.search) + window.location.hash);
    if (l.outcome === "connected") void x.answer("connected", "Connected");
    else setError(l.outcome === "denied" ? `You didn't allow roll at ${c.shown}, so nothing was connected.` : `The sign-in to ${c.shown} didn't finish. Try again.`);
  }, [r.state, c.name, c.shown, x]);
  const signIn = async () => {
    setLeaving(true);
    setError(null);
    try {
      const started = await myConnectionsApi.start(c, window.location.pathname + withoutLanding(window.location.search));
      if (started.connected) {
        setLeaving(false);
        return void x.answer("connected", "Connected");
      }
      const to = started.authorize_url ? authorizeHref(started.authorize_url) : null;
      if (!to) throw new Error(`${c.shown} gave no page to sign in on.`);
      leave.to(to);
    } catch (e) {
      setError(errorText(e));
      setLeaving(false);
    }
  };
  const shown = error ?? x.error;
  return (
    <div role="group" aria-label={`@${handle} asks: ${r.title}`} style={rising} className={card}>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
        <p className="flex min-w-0 flex-1 basis-60 items-baseline gap-2 text-[13.5px] text-fg/90">
          <Plug aria-hidden strokeWidth={1.5} className="size-3.5 shrink-0 translate-y-[2px] text-subtle" />
          <span className="min-w-0 text-pretty">{r.title}</span>
        </p>
        <div className="ml-auto flex shrink-0 flex-wrap items-center gap-1.5">
          <button type="button" disabled={x.busy !== null || leaving} onClick={() => void x.answer("decline", "Not now")} className={`${button} border border-line text-fg/85 hover:border-line-2 hover:text-fg`}>
            {x.busy === "decline" ? <Busy on>Not now</Busy> : "Not now"}
          </button>
          <button type="button" disabled={x.busy !== null || leaving} onClick={() => void signIn()} className={`${button} bg-fg text-bg hover:opacity-90`}>
            {leaving || x.busy === "connected" ? <Busy on>Signing in</Busy> : `Sign in to ${c.shown}`}
          </button>
        </div>
      </div>
      <p className="mt-1 pl-[22px] text-[12px] text-subtle">
        You sign in at {c.shown} itself. It&apos;s yours and your own bots&apos; alone, as you: no org&apos;s bots, admins or members use it. Disconnect it in your profile.
      </p>
      {shown && (
        <p role="alert" className="mt-1.5 pl-[22px] text-[12px] text-danger">
          {shown}
        </p>
      )}
    </div>
  );
}
