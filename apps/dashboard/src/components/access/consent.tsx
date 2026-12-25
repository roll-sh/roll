import { ExternalLink } from "lucide-react";
import { useEffect, useState } from "react";
import {
  accessApi,
  broadRule,
  denyRedirect,
  describeRule,
  parseAuthorize,
  presetRules,
  redirectRegistered,
  rulesMissing,
  stepUpId,
  type AuthorizeRequest,
  type Me,
  type OAuthClient,
  type Rule,
  type StepUp,
} from "@/lib/access-api";
import { accountsApi, useSession } from "@/lib/accounts-api";
import { leavesForSite, madeBy, returnsTo, siteRedirectOk } from "@/lib/consent";
import { toDo } from "@/lib/reauth";
import { takeReturn } from "@/lib/return-to";
import { Collapse } from "../agents/animated-height";
import { useMarkState } from "../mark-state";
import { input } from "../ui";
import { AllowForm } from "./allow-form";
import { Builder } from "./builder";
import { cardButton, CardError, cardPrimary, ConsentPage, Head, LoadState, Problem, type Asking } from "./consent-frame";
import { useSignedInLoad } from "./consent-load";

/**
 * `/oauth/authorize`: roll's OAuth consent screen (docs/mcp.md, "Authorization"), for MCP clients
 * and websites. The signed-in person sees who asks, that it isn't roll's, and where
 * they'll be sent back, chooses how much it may do (starting from the preset its `scope` asks for),
 * and allows or denies. The client gets exactly these rules; nothing it asked for widens them. A
 * redirect is only ever followed when the client registered it, or it's the website's own.
 */
export function Consent({ search }: { search: Record<string, unknown> }) {
  const req = parseAuthorize(search);
  // Back here: the address kept while signing in is used up.
  useEffect(() => void takeReturn(), []);
  return (
    <ConsentPage>
      {"error" in req ? <Problem text={req.error} /> : req.scope?.split(" ").includes(EMA_SCOPE) ? <ExpressSetup req={req} /> : <Ask req={req} />}
    </ConsentPage>
  );
}

/** Claude's express admin setup (Claude's connector docs): its scope, its two clients, its callback. */
const EMA_SCOPE = "ema_issuer:manage";
const CLAUDE_CLIENTS = ["https://claude.ai/oauth/mcp-oauth-client-metadata", "https://claude.ai/oauth/mcp-oauth-client-metadata/confidential_client"];
const CLAUDE_CALLBACK = "https://claude.ai/api/mcp/auth_callback";

/**
 * Claude asks to set up auto-connect: an admin of roll names the email domains Claude's issuer
 * vouches for (its organization's members are found by their account's email, only in these) and
 * the most Claude may do for a person. Claude then sends its issuer, and roll trusts it.
 */
function ExpressSetup({ req }: { req: AuthorizeRequest }) {
  const loaded = useSignedInLoad(() => Promise.resolve(null), []);
  const [domains, setDomains] = useState("");
  const [rules, setRules] = useState<Rule[] | null>(null);
  const [preset, setPreset] = useState<string | null>("read-only");
  // The domains a DNS record proved for roll's SSO connections, to start from (the admin changes them).
  useEffect(() => {
    accountsApi.ssoConnections().then(
      (cs) => setDomains((d) => d || [...new Set(cs.flatMap((c) => c.verified))].join(", ")),
      () => {},
    );
  }, []);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    if (loaded.state === "ready" && rules === null) {
      const start = loaded.catalog.presets.find((p) => p.id === "read-only") ?? loaded.catalog.presets[0];
      setRules(start ? presetRules(start) : []);
    }
  }, [loaded, rules]);
  if (loaded.state !== "ready") return <LoadState loaded={loaded} what="set up Claude's auto-connect" />;
  if (!CLAUDE_CLIENTS.includes(req.client_id) || req.redirect_uri !== CLAUDE_CALLBACK) return <Problem text="Only Claude asks for this, returning to claude.ai." />;
  if (loaded.me.kind !== "operator")
    return (
      <Problem title="An admin of roll approves this" text="Claude's auto-connect makes roll trust your Claude organization for everyone in the domains you name." next="Ask an admin of roll to click Connect in Claude's auto-connect setup.">
        <button
          onClick={() => window.location.assign(denyRedirect(req.redirect_uri, req.state, loaded.catalog.api_url, "Only roll's admins approve auto-connect"))}
          className={`${cardButton} w-full`}
        >
          Back to Claude
        </button>
      </Problem>
    );
  const list = domains
    .split(/[\s,]+/)
    .map((d) => d.trim().replace(/^@/, "").toLowerCase())
    .filter(Boolean);
  const problems = [...(list.length ? [] : ["Name at least one email domain"]), ...[rulesMissing(rules ?? [], preset, loaded.catalog.presets)].filter((x) => x !== null)];
  const allow = async () => {
    setBusy(true);
    setError(null);
    try {
      const { redirect } = await toDo("Let Claude in for everyone in those domains", () =>
        accessApi.authorize({
          rules: rules ?? [],
          ema_domains: list,
          client_id: req.client_id,
          redirect_uri: req.redirect_uri,
          code_challenge: req.code_challenge,
          code_challenge_method: req.code_challenge_method,
          state: req.state,
          resource: req.resource,
        }),
      );
      window.location.assign(redirect);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  };
  return (
    <section className="space-y-5">
      <Head title="Claude wants to set up auto-connect" sub="For everyone in your Claude organization." step={busy ? "busy" : "start"} asking={{ name: "Claude" }} wide />
      <p className="text-[13px] leading-relaxed text-muted">
        Approving lets Claude register your Claude organization&apos;s issuer with roll. From then on, its members connect to roll without a
        consent screen, each as their own roll account (found by their Claude account&apos;s email), and only in the domains below. You can
        remove it any time under MCP &amp; access, Enterprise sign-in.
      </p>
      <label className="block space-y-1.5">
        <span className="block text-[12px] text-subtle">Email domains it vouches for (your company&apos;s, never a public one)</span>
        <input autoFocus value={domains} onChange={(e) => setDomains(e.target.value)} placeholder="acme.com" className={`${input} w-full sm:w-1/2`} />
      </label>
      <div className="space-y-1.5">
        <p className="text-[12px] text-subtle">The most Claude may do for a person (never more than their own account reaches)</p>
        {rules && <Builder catalog={loaded.catalog} rules={rules} onChange={(r, p) => (setRules(r), setPreset(p))} start="read-only" />}
      </div>
      <CardError error={error} />
      {problems.length > 0 && <p className="text-[12px] text-subtle">{problems[0]}</p>}
      <div className="grid grid-cols-[1fr_1.7fr] gap-2.5">
        <button onClick={() => window.location.assign(denyRedirect(req.redirect_uri, req.state, loaded.catalog.api_url))} className={cardButton}>
          Deny
        </button>
        <button onClick={allow} disabled={busy || problems.length > 0} className={cardPrimary}>
          {busy ? "Setting up…" : "Approve"}
        </button>
      </div>
    </section>
  );
}

/** The person's own address, or whose rights the operator's token has: who the app will act as. */
function useActsAs(me: Me | null): string {
  const session = useSession();
  if (session.status === "signed_in") return `you, ${session.user.email}`;
  return me && "user" in me && me.user ? `you, @${me.user.handle}` : "this roll's operator";
}

function Ask({ req }: { req: AuthorizeRequest }) {
  const stepUp = stepUpId(req.scope);
  // A step-up roll recorded for one of this person's connections (else: none, and a plain consent).
  const loaded = useSignedInLoad(
    () => Promise.all([accessApi.client(req.client_id), stepUp ? accessApi.stepUp(stepUp).catch(() => null) : Promise.resolve(null)]),
    [req.client_id, stepUp],
  );
  const [fresh, setFresh] = useState(false);
  const [back, setBack] = useState<string | null>(null);
  const { play } = useMarkState();
  const actsAs = useActsAs(loaded.state === "ready" ? loaded.me : null);
  if (loaded.state !== "ready") return <LoadState loaded={loaded} what="connect this app" />;
  const {
    me,
    value: [client, proposal],
  } = loaded;
  // roll's own CLI, by its id (never by the name a client gave itself), and only where the answer stays on this computer.
  const cli = client.first_party && LOOPBACK.has(new URL(req.redirect_uri).hostname);
  const catalog = cli ? loaded.cli : loaded.catalog;
  if (client.site) {
    if (!siteRedirectOk(client.id, req.redirect_uri))
      return <Problem text={`${client.name} has to send you back to its own site, to a page with roll and callback in its address and no query, like ${client.id}/api/roll/callback.`} next="" />;
  } else if (!redirectRegistered(client.redirect_uris, req.redirect_uri)) return <Problem text="It would send you back to an address this app never registered." />;
  if (client.not_allowed) return <Problem title={`${client.name} can't connect`} text={`${client.not_allowed}.`} next="" />;
  const asking = askingOf(client);
  const leave = (url: string) => {
    play([["success", 900]], "idle");
    setBack(url);
    window.location.assign(url);
  };
  if (back) return <Connected client={client} asking={asking} redirect={back} />;
  const request = {
    client_id: req.client_id,
    redirect_uri: req.redirect_uri,
    code_challenge: req.code_challenge,
    code_challenge_method: req.code_challenge_method,
    state: req.state,
    resource: req.resource,
  };
  const deny = () => window.location.assign(denyRedirect(req.redirect_uri, req.state, catalog.api_url));
  if (proposal && proposal.connection.client_id === client.id && !fresh) {
    return (
      <StepUpConfirm
        clientName={client.name}
        asking={asking}
        proposal={proposal}
        onAdd={async () => leave((await toDo(`Let ${client.name} do more`, () => accessApi.authorize({ rules: [], step_up: proposal.id, ...request }))).redirect)}
        onDeny={deny}
        onFresh={() => setFresh(true)}
      />
    );
  }
  return (
    <AllowForm
      me={me}
      catalog={catalog}
      clientName={client.name}
      scope={req.scope}
      cli={cli ? "here" : undefined}
      head={{ title: `Connect ${client.name} to roll`, sub: `It will act as ${actsAs}, and only do what you allow.`, asking }}
      notice={<NotRolls client={client} />}
      foot={<About client={client} redirect={req.redirect_uri} />}
      onAllow={async (a) => leave((await toDo(`Let ${client.name} in`, () => accessApi.authorize({ ...a, ...request }))).redirect)}
      onDeny={deny}
    />
  );
}

/** Where an answer never leaves the computer the browser is on. */
const LOOPBACK = new Set(["127.0.0.1", "[::1]", "localhost"]);

export const askingOf = (c: OAuthClient): Asking => ({ name: c.name, logo: c.logo, roll: c.first_party });

/** Whose this is, said on every consent but roll's own CLI's: its name and picture are its maker's. */
export function NotRolls({ client }: { client: Pick<OAuthClient, "id" | "name" | "first_party"> }) {
  if (client.first_party) return (
      <p>
        This is roll&apos;s own command line. Allow it only if you just ran <span className="font-mono text-[12px] text-fg">roll login</span> yourself.
      </p>
    );
  return (
    <p>
      <b className="font-medium text-fg">Not affiliated with roll.</b> {client.name} {madeBy(client)}, and we haven&apos;t reviewed it. Only allow it if you started this
      yourself.
    </p>
  );
}

/** Where the person goes next, and the client's own facts for whoever checks. */
export function About({ client, redirect }: { client: OAuthClient; redirect: string }) {
  const [open, setOpen] = useState(false);
  const rows: [string, string][] = [["Returns to", redirect], ...(client.uri && client.uri !== client.id ? ([["Website", client.uri]] as [string, string][]) : []), ["Client ID", client.id]];
  return (
    <div className="mt-3 text-[12px] text-subtle">
      <p className="text-center">
        You&apos;ll go back to <span className="text-muted">{returnsTo(redirect)}</span>.{" "}
        <button type="button" onClick={() => setOpen(!open)} aria-expanded={open} className="text-muted underline decoration-line-3 underline-offset-2 transition-colors hover:text-fg">
          {open ? "Hide details" : "Details"}
        </button>
      </p>
      <p className="mt-1 text-center">Never paste this page&apos;s address anywhere, or send it to anybody.</p>
      <Collapse open={open}>
        <dl className="mt-3 grid grid-cols-[auto_1fr] gap-x-4 gap-y-1.5 rounded-lg border border-line bg-bg px-3 py-2.5">
          {rows.map(([k, v]) => (
            <div key={k} className="contents">
              <dt>{k}</dt>
              <dd className="min-w-0 font-mono text-[11px] leading-[1.6] break-all text-muted">{v}</dd>
            </div>
          ))}
        </dl>
      </Collapse>
    </div>
  );
}

/** Allowed: the browser is on its way. An app on the computer takes over and leaves this tab open. */
function Connected({ client, asking, redirect }: { client: OAuthClient; asking: Asking; redirect: string }) {
  const [stuck, setStuck] = useState(false);
  useEffect(() => {
    const t = setTimeout(() => setStuck(true), 2000);
    return () => clearTimeout(t);
  }, []);
  const site = leavesForSite(redirect);
  return (
    <div>
      <Head title={`${client.name} is connected`} sub={site ? `Taking you back to ${returnsTo(redirect)}…` : `Go back to ${client.name}. You can close this tab.`} step="done" asking={asking} />
      <p className="text-[13px] leading-relaxed text-muted">See what it does, change what it can do or remove it any time in MCP &amp; access.</p>
      {stuck && (
        <a href={redirect} className={`arrive ${cardButton} mt-4 w-full`}>
          <ExternalLink className="size-4" /> Nothing happened? Open {client.name}
        </a>
      )}
    </div>
  );
}

/**
 * Step-up's consent: a refused call of one of the person's connections asks for one rule. They see
 * the rule (said plainly when it reaches far) and which connection it joins, and add it, deny it, or
 * set up a new connection instead. What's added is roll's record of the refusal, never the client's.
 */
export function StepUpConfirm({
  clientName,
  asking,
  proposal,
  onAdd,
  onDeny,
  onFresh,
}: {
  clientName: string;
  asking: Asking;
  proposal: StepUp;
  onAdd: () => Promise<void>;
  onDeny: () => void;
  onFresh: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const add = async () => {
    setBusy(true);
    setError(null);
    try {
      await onAdd();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  };
  return (
    <section className="space-y-3.5">
      <Head title="One more permission" sub={`${clientName} was stopped, and needs your yes to go on.`} step={busy ? "busy" : error ? "problem" : "start"} asking={asking} />
      <p className="text-[13.5px] leading-relaxed">
        {clientName} asks for one more permission on &ldquo;{proposal.connection.name}&rdquo;
      </p>
      <p className="text-[13px] text-muted">A call it made was refused by this connection&apos;s rules. Adding this lets it make that call:</p>
      <p className="rounded-lg border border-line bg-bg px-3 py-2 font-mono text-[12px]">{describeRule(proposal.rule)}</p>
      {broadRule(proposal.rule) && (
        <p className="text-[12px] text-danger">This reaches far: it applies to every resource of the product, or lets it reveal or administer. Add it only if you meant to.</p>
      )}
      {proposal.waits_for_admin && <p className="text-[12px] text-muted">Your organization&apos;s policy has an admin approve this: the connection waits until they do.</p>}
      {proposal.ends && <p className="text-[12px] text-muted">With it, this connection ends on {new Date(proposal.ends.until).toISOString().slice(0, 10)}: roll secrets&apos; policy.</p>}
      <p className="text-[12px] text-subtle">Its other rules and settings stay as they are, and every session of this connection gets it.</p>
      <CardError error={error} />
      <div className="grid grid-cols-[1fr_1.7fr] gap-2.5 pt-1">
        <button onClick={onDeny} disabled={busy} className={cardButton}>
          Deny
        </button>
        <button onClick={add} disabled={busy} className={cardPrimary}>
          {busy ? "Adding…" : "Add it"}
        </button>
      </div>
      <button onClick={onFresh} disabled={busy} className="block w-full text-center text-[12px] text-subtle underline-offset-2 hover:underline">
        Set up a new connection instead
      </button>
    </section>
  );
}
