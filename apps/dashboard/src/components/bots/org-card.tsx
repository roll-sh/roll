import { Building2, Check, GitBranch, MailPlus } from "lucide-react";
import { useEffect, useState, type CSSProperties, type FormEvent } from "react";
import { viewerBots, type BotRequest } from "@/lib/bots-api";
import { orgHandleProblem, orgOutcome, typedOrgHandle } from "@/lib/bot-org";
import { codeApi } from "@/lib/code-api";
import { errorText } from "@/lib/error-text";
import { leaveFor } from "@/lib/github-trip";
import { orgsApi } from "@/lib/orgs-api";
import { answerError, submitAnswer } from "./request-answer";
import { Busy } from "./session-parts";

/**
 * An org from a chat (docs/code/bots.md §4.7): a person's own bot offers to make one, and this card
 * is the person's yes. Its handle is theirs to change first; Create makes it as them. Once it's
 * made, the same place offers what's next (the org's GitHub, colleagues, whether their bot works
 * there), each optional: nothing more is needed to start.
 */

type Carded = BotRequest & { org: NonNullable<BotRequest["org"]> };
const card = "pop-in ml-9 rounded-xl border border-line bg-fg/[0.02] px-3.5 py-2.5";
const rising = { "--pop-from": "4px" } as CSSProperties;
const button = "inline-flex h-7 items-center rounded-lg px-2.5 text-[12.5px] font-medium transition outline-none focus-visible:ring-2 focus-visible:ring-accent/70 disabled:opacity-50 max-sm:min-h-9";
const quiet = `${button} border border-line text-fg/85 hover:border-line-2 hover:text-fg`;
const solid = `${button} bg-fg text-bg hover:opacity-90`;
const field = "h-7 min-w-0 rounded-lg border border-line bg-bg px-2 font-mono text-[12.5px] text-fg outline-none focus-visible:border-line-2 focus-visible:ring-2 focus-visible:ring-accent/40";

/** "Create org acme (Acme Inc.) with you as its admin": its handle editable, Create and Not now. */
export function OrgCard({ request: r, handle, owner, onAnswered }: { request: Carded; handle: string; owner: string; onAnswered: (saved: BotRequest) => void }) {
  const [name, setName] = useState(r.org.name);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const problem = orgHandleProblem(name);
  const send = async (option: "create" | "decline") => {
    if (busy || (option === "create" && problem)) return;
    setBusy(option);
    setError(null);
    try {
      onAnswered(await submitAnswer(owner, r, option === "create" && name !== r.org.name ? { option, name } : { option }));
    } catch (e) {
      setError(answerError(e));
      setBusy(null);
    }
  };
  const onSubmit = (e: FormEvent) => {
    e.preventDefault();
    void send("create");
  };
  return (
    <form role="group" aria-label={`@${handle} asks: create the org ${r.org.display_name}`} style={rising} className={card} onSubmit={onSubmit}>
      <p className="flex items-baseline gap-2 text-[13.5px] text-fg/90">
        <Building2 aria-hidden strokeWidth={1.5} className="size-3.5 shrink-0 translate-y-[2px] text-subtle" />
        <span className="min-w-0 text-pretty wrap-anywhere">
          Create org <span className="font-medium text-fg">{name || "…"}</span> ({r.org.display_name}) with you as its admin
        </span>
      </p>
      <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-2 pl-[22px]">
        <label className="flex min-w-0 flex-1 basis-56 items-center gap-2 text-[12px] text-muted">
          Handle
          <input
            value={name}
            onChange={(e) => setName(typedOrgHandle(e.target.value))}
            disabled={busy !== null}
            aria-invalid={!!problem}
            aria-describedby={problem ? `${r.id}-handle` : undefined}
            spellCheck={false}
            autoComplete="off"
            className={`${field} w-full max-w-56`}
          />
        </label>
        <div className="ml-auto flex shrink-0 items-center gap-1.5">
          <button type="button" disabled={busy !== null} onClick={() => void send("decline")} className={quiet}>
            {busy === "decline" ? <Busy on>Not now</Busy> : "Not now"}
          </button>
          <button type="submit" disabled={busy !== null || !!problem} className={solid}>
            {busy === "create" ? <Busy on>Creating</Busy> : "Create org"}
          </button>
        </div>
      </div>
      {(problem || error) && (
        <p id={`${r.id}-handle`} role="alert" className="mt-1.5 pl-[22px] text-[12px] text-danger">
          {error ?? problem}
        </p>
      )}
    </form>
  );
}

/** An answered org card, kept where it was: the org made and what's next, or why not. */
export function OrgOutcome({ request: r, handle }: { request: Carded; handle: string }) {
  const o = orgOutcome(r);
  if (!o) return null;
  if (!("made" in o))
    return (
      <div role="status" className="bot-arrive ml-9 flex min-w-0 flex-wrap items-center gap-x-2 border-l-2 border-line-2 pl-3 text-[13px]">
        <span className="min-w-0 truncate text-muted">Create org {r.org.name}</span>
        <span className="text-[12px]">{"error" in o ? <span className="text-danger">{o.error}</span> : <span className="text-subtle">{"expired" in o ? "Nobody answered in time." : "Not now. Nothing was made."}</span>}</span>
      </div>
    );
  return <NextSteps org={o.made.name} display={o.made.display_name} handle={handle} />;
}

/** The new org's optional next steps, each through the flow that already does it. */
function NextSteps({ org, display, handle }: { org: string; display: string; handle: string }) {
  return (
    <div role="status" className="bot-arrive ml-9 rounded-xl border border-line bg-fg/[0.02] px-3.5 py-2.5 text-[13px]">
      <p className="flex items-baseline gap-2">
        <Check aria-hidden strokeWidth={1.5} className="size-3.5 shrink-0 translate-y-[2px] text-ok" />
        <span className="min-w-0 wrap-anywhere">
          <a href={`/${encodeURIComponent(org)}`} className="font-medium text-fg outline-none hover:underline focus-visible:underline">
            {org}
          </a>{" "}
          <span className="text-muted">({display}) is yours. Next, if you like:</span>
        </span>
      </p>
      <ul className="mt-2 space-y-2 pl-[22px]">
        <GithubStep org={org} />
        <InviteStep org={org} />
        <BotStep org={org} handle={handle} />
      </ul>
    </div>
  );
}

const step = "flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1.5";

/** Connect the org's GitHub: its one connection (docs/code/http-api.md, "GitHub"). */
function GithubStep({ org }: { org: string }) {
  const [state, setState] = useState<"loading" | "off" | "connected" | "ready">("loading");
  const [going, setGoing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    codeApi.ownerGithub(org).then(
      (g) => live && setState(!g.configured || !g.connect ? "off" : g.connections.length ? "connected" : "ready"),
      () => live && setState("off"),
    );
    return () => {
      live = false;
    };
  }, [org]);
  if (state === "off" || state === "loading") return null;
  const connect = () => {
    setGoing(true);
    setError(null);
    codeApi.ownerGithubConnect(org, `${window.location.pathname}${window.location.search}`).then(
      ({ url }) => leaveFor(url),
      (e: unknown) => {
        setGoing(false);
        setError(errorText(e));
      },
    );
  };
  return (
    <li className={step}>
      <GitBranch aria-hidden strokeWidth={1.5} className="size-3.5 shrink-0 text-subtle" />
      {state === "connected" ? (
        <span className="text-muted">{org}&rsquo;s GitHub is connected.</span>
      ) : (
        <>
          <span className="text-muted">Connect your company&rsquo;s GitHub</span>
          <button type="button" disabled={going} onClick={connect} className={`${quiet} ml-auto`}>
            {going ? <Busy on>Opening GitHub</Busy> : "Connect GitHub"}
          </button>
        </>
      )}
      {error && <span role="alert" className="basis-full text-[12px] text-danger">{error}</span>}
    </li>
  );
}

/** Invite colleagues by email (the org's invites, as members). */
function InviteStep({ org }: { org: string }) {
  const [email, setEmail] = useState("");
  const [busy, setBusy] = useState(false);
  const [sent, setSent] = useState<string[]>([]);
  const [error, setError] = useState<string | null>(null);
  const invite = (e: FormEvent) => {
    e.preventDefault();
    const to = email.trim();
    if (!to || busy) return;
    setBusy(true);
    setError(null);
    orgsApi.invite(org, { email: to }, "member").then(
      () => {
        setSent((s) => [...s, to]);
        setEmail("");
        setBusy(false);
      },
      (x: unknown) => {
        setError(errorText(x));
        setBusy(false);
      },
    );
  };
  return (
    <li>
      <form onSubmit={invite} className={step}>
        <MailPlus aria-hidden strokeWidth={1.5} className="size-3.5 shrink-0 text-subtle" />
        <label htmlFor={`invite-${org}`} className="text-muted">
          Invite colleagues
        </label>
        <span className="ml-auto flex min-w-0 items-center gap-1.5">
          <input id={`invite-${org}`} type="email" value={email} onChange={(e) => setEmail(e.target.value)} placeholder="name@company.com" disabled={busy} className={`${field} w-48 font-sans`} />
          <button type="submit" disabled={busy || !email.trim()} className={quiet}>
            {busy ? <Busy on>Inviting</Busy> : "Invite"}
          </button>
        </span>
        {sent.length > 0 && <span className="basis-full text-[12px] text-subtle">Invited {sent.join(", ")}.</span>}
        {error && <span role="alert" className="basis-full text-[12px] text-danger">{error}</span>}
      </form>
    </li>
  );
}

/** Whether the person's own bot works in the org: on in a new org (`personal_bots`), theirs to turn off. */
function BotStep({ org, handle }: { org: string; handle: string }) {
  const [on, setOn] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const flip = () => {
    setBusy(true);
    setError(null);
    viewerBots.saveSettings(org, { personal_bots: !on }).then(
      (s) => {
        setOn(s.personal_bots);
        setBusy(false);
      },
      (e: unknown) => {
        setError(errorText(e));
        setBusy(false);
      },
    );
  };
  return (
    <li className={step}>
      <Check aria-hidden strokeWidth={1.5} className={`mt-[3px] size-3.5 shrink-0 self-start ${on ? "text-ok" : "text-subtle"}`} />
      <span className="min-w-0 flex-1 text-muted">{on ? `@${handle} works in ${org} for you: its members see only that your bot did something, never your chat.` : `Members' own bots, @${handle} too, don't work in ${org}.`}</span>
      <button type="button" disabled={busy} onClick={flip} className={`${quiet} ml-auto`}>
        {busy ? <Busy on>{on ? "Turning off" : "Turning on"}</Busy> : on ? "Turn off" : "Turn on"}
      </button>
      {error && <span role="alert" className="basis-full text-[12px] text-danger">{error}</span>}
    </li>
  );
}
