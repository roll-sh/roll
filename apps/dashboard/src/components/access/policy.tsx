import { useEffect, useState, type ReactNode } from "react";
import { X } from "lucide-react";
import {
  accessApi,
  ACTIONS,
  APPROVABLE,
  FLOW_ACTABLE,
  FLOW_GUARD_ACTS,
  hasEnvironments,
  policyOnTop,
  productName,
  type Action,
  type ApprovalRule,
  type AskRule,
  type DeadLine,
  type FlowGuard,
  type Never,
  type Policy,
  type Unusual,
} from "@/lib/access-api";
import { agentsAskSaid, approvalSaid, DO, DO_TO, neverSaid } from "@/lib/access-words";
import { changedSince } from "@/lib/access-idps";
import { errorText } from "@/lib/error-text";
import { useWorkspace } from "@/lib/workspace-store";
import { Switch } from "../agents/ui/switch";
import { AddButton, AddLine, Amount, Choice, Pick, Setting } from "../resource/settings";
import { Connecting } from "@/components/loading";
import { Group } from "./group";
import { useNames, usePeople, type Person } from "./names";
import { PolicyReview, type PendingEdit } from "./policy-review";
import { Unread } from "./shell";
import { useProducts } from "./use-products";

/**
 * What holds for every token, in three groups: how long tokens live and how many there are, what
 * agents may do whatever their token says, and who has to say yes. Each change is reviewed before
 * it's saved (`PolicyReview`).
 */
export function PolicyPanel({ removesGuardrails }: { removesGuardrails: boolean }) {
  const [p, setP] = useState<Policy | null>(null);
  const [dead, setDead] = useState<DeadLine[]>([]);
  // The fields typed into show the policy as it is again when an edit isn't saved.
  const [back, setBack] = useState(0);
  const [unread, setUnread] = useState<string | null>(null);
  // Which lines don't do what they say is a mark on them: without it the page is the same.
  const mark = () => accessApi.checkup().then((c) => setDead(c.policy ?? []), () => {});
  const read = async () => {
    void mark();
    try {
      setP(await accessApi.policy());
      setUnread(null);
    } catch (e) {
      setUnread(errorText(e));
    }
  };
  useEffect(() => void read(), []);
  const [saved, setSaved] = useState(0);
  useEffect(() => {
    if (!saved) return;
    const t = setTimeout(() => setSaved(0), 2500);
    return () => clearTimeout(t);
  }, [saved]);
  const [pending, setPending] = useState<PendingEdit | null>(null);
  if (!p) return unread ? <Unread reads={[{ what: "the policy", error: unread, refresh: read }]} /> : <Connecting />;
  // Every edit goes through the review first (what it changes, and its what-if): saved only from
  // there. Answers whether it was saved, so a form closes only then.
  const save = (next: Policy) =>
    new Promise<boolean>((answer) => {
      if (JSON.stringify(next) === JSON.stringify(p)) return answer(false);
      pending?.done(false);
      review(p, next, answer);
    });
  const set = (change: Partial<Policy>) => save({ ...p, ...change });
  const review = (before: Policy, after: Policy, answer: (saved: boolean) => void, moved = false) =>
    setPending({
      before,
      after,
      moved,
      done: (yes) => {
        setPending(null);
        answer(yes);
        if (!yes) setBack((n) => n + 1);
      },
    });
  const show = (v: Policy) => {
    setP(v);
    setDead([]);
    void mark();
    setSaved(Date.now());
    return true;
  };
  // Saves what was reviewed, on the policy it was reviewed against. If somebody saved since, the same
  // change goes on what's there now, and is reviewed again.
  const apply = async (edit: PendingEdit, again = true): Promise<boolean> => {
    const now = await accessApi.policy();
    if (JSON.stringify(now) === JSON.stringify(edit.before)) {
      try {
        return show(await accessApi.setPolicy(edit.after));
      } catch (e) {
        if (!again || !changedSince(e)) throw e;
        return apply(edit, false);
      }
    }
    const after = policyOnTop(edit.before, edit.after, now);
    // They made the same change.
    if (JSON.stringify(after) === JSON.stringify(now)) return show(now);
    setP(now);
    review(now, after, edit.done, true);
    return false;
  };
  const amount = (value: number | null | undefined, unit: string, label: string, commit: (v: number | null) => Partial<Policy>, none?: string) => (
    <Amount key={back} value={value ?? null} unit={unit} label={label} none={none} onChange={(v) => void set(commit(v && Math.max(1, Math.round(v))))} />
  );
  const flip = (on: boolean | undefined, label: string, commit: (v: boolean) => Partial<Policy>) => <Switch checked={!!on} onCheckedChange={(v) => void set(commit(v))} aria-label={label} />;
  const boxes = (all: Action[], on: Action[], commit: (next: Action[]) => Partial<Policy>) => (
    <span className="flex flex-wrap gap-x-4 gap-y-2">
      {all.map((a) => (
        <label key={a} className="flex cursor-pointer items-center gap-1.5 text-[13px] text-soft">
          <input type="checkbox" checked={on.includes(a)} onChange={() => void set(commit(on.includes(a) ? on.filter((x) => x !== a) : [...on, a]))} />
          {DO[a]}
        </label>
      ))}
    </span>
  );
  const why = (list: DeadLine["list"]) => (i: number) => dead.find((d) => d.list === list && d.index === i)?.why;
  const guard = p.flow_guard ?? "ask";
  return (
    <>
      <Group title="Tokens">
        <Setting name="Longest lifetime" control={amount(p.max_days, "days", "Longest lifetime in days", (max_days) => ({ max_days }))} />
        <Setting name="Every token expires" control={flip(p.require_expiry, "Every token expires", (require_expiry) => ({ require_expiry }))} />
        <Setting name="Stops when nobody used it for" control={amount(p.max_idle_days, "days", "Days unused before a token stops", (max_idle_days) => ({ max_idle_days }), "Never")} />
        <Setting name="Tokens per person" hint="For tokens made from now on. Somebody who has more already keeps them, and they're listed under Needs attention." control={amount(p.max_tokens_per_person, "at most", "Tokens and connections a person may hold", (max_tokens_per_person) => ({ max_tokens_per_person }), "100 at most")} />
        <Setting name="Requests a minute, per token" control={amount(p.max_rate_per_minute, "at most", "Requests a minute a token may make", (max_rate_per_minute) => ({ max_rate_per_minute }))} />
        <OAuthClients list={p.oauth_clients ?? []} save={(oauth_clients) => void set({ oauth_clients })} />
      </Group>
      <Group title="Agents" says="Whatever their token allows. An agent is what works through roll's MCP server.">
        <Setting name="Agents only read" control={flip(p.mcp_read_only, "Agents only read", (mcp_read_only) => ({ mcp_read_only }))} />
        <Setting name="Agents never see what strangers wrote" hint="Issues anyone opened, pull requests from forks." control={flip(p.mcp_lockdown, "Agents never see what strangers wrote", (mcp_lockdown) => ({ mcp_lockdown }))} />
        <Setting name="Agents need a token of their own" hint="They can't connect with the server's admin token or an admin's own session." control={flip(p.mcp_require_grant, "Agents need a token of their own", (mcp_require_grant) => ({ mcp_require_grant }))} />
        <Setting
          name="After reading something a stranger wrote"
          hint={
            guard === "off"
              ? "An agent that just read an issue or another server's answer goes on as before."
              : `An agent that just read an issue or another server's answer ${guard === "ask" ? "asks before it does" : "is refused"} these, for an hour.`
          }
          control={
            <Choice
              label="After reading something a stranger wrote"
              value={guard}
              options={[
                ["ask", "Asks"],
                ["refuse", "Is refused"],
                ["off", "Goes on"],
              ]}
              onChange={(flow_guard: FlowGuard) => void set({ flow_guard })}
            />
          }
        >
          {guard !== "off" && (
            <div className="flex flex-wrap items-center gap-x-4 gap-y-2">
              {boxes(FLOW_ACTABLE, p.flow_guard_acts ?? FLOW_GUARD_ACTS, (flow_guard_acts) => ({ flow_guard_acts }))}
              <span className="text-[13px] text-muted">and always: send data out, when it read something private too</span>
            </div>
          )}
        </Setting>
        <AgentAsks rules={p.agents_ask ?? []} dead={why("agents_ask")} save={(agents_ask) => set({ agents_ask })} />
      </Group>
      <Group title="Who has to say yes">
        <Setting name="An admin, for a person's token that can">{boxes(APPROVABLE, p.approve_people ?? [], (approve_people) => ({ approve_people }))}</Setting>
        <Setting
          name="Somebody, for what a token never did before"
          hint="Its first use of something in 30 days, or far more requests than in its usual month. You're told either way."
          control={
            <Choice
              label="What a token never did before"
              value={p.unusual ?? "alert"}
              options={[
                ["alert", "Only told"],
                ["ask", "Asks too"],
              ]}
              onChange={(unusual: Unusual) => void set({ unusual })}
            />
          }
        />
        <Setting name="An ask waits for" control={amount(p.approval_wait_minutes, "minutes", "Minutes a request waits for a person", (approval_wait_minutes) => ({ approval_wait_minutes }), "10 minutes")} />
        <ApprovalRules rules={p.approval_rules ?? []} dead={why("approval_rules")} save={(approval_rules) => set({ approval_rules })} />
        <Guardrails list={p.never ?? []} dead={why("never")} save={(never) => set({ never })} removes={removesGuardrails} admins={!p.exempt_admins} />
      </Group>
      {saved > 0 && (
        <p role="status" className="pop pop-in fixed bottom-6 left-1/2 z-20 -translate-x-1/2 rounded-lg px-3.5 py-2 text-[13px]">
          Saved
        </p>
      )}
      <PolicyReview pending={pending} save={(edit) => apply(edit)} />
    </>
  );
}

/** Lines that name no person ask for nobody's name. */
const NOBODY: Person[] = [];

const capital = (t: string) => t.charAt(0).toUpperCase() + t.slice(1);

/** The lines of one kind, each a sentence; one that holds nothing, or more than it says, is marked, with why. */
function Lined({ lines, exact, remove }: { lines: { text: string; dead?: string; reason?: string }[]; /** Addresses, not sentences. */ exact?: boolean; remove?: (i: number) => void }) {
  if (!lines.length) return null;
  return (
    <ul className="divide-y divide-line border-t border-line">
      {lines.map((l, i) => (
        <li key={`${i}${l.text}`} className="flex items-center gap-3 py-2.5 text-[13px]">
          <span className="min-w-0 flex-1 text-pretty">
            <span className={l.dead ? "text-muted" : exact ? "font-mono text-[12.5px] text-fg" : "text-fg"}>{exact ? l.text : capital(l.text)}</span>
            {l.reason && <span className="text-muted">. {l.reason}</span>}
            {l.dead && (
              <span className="mt-0.5 block text-[12.5px] text-muted">
                <span className="text-danger">Doesn&apos;t do what it says.</span> {capital(l.dead)}.
              </span>
            )}
          </span>
          {remove && (
            <button type="button" className="ls-remove -my-0.5" aria-label={`Remove ${l.text}`} title="Remove" onClick={() => remove(i)}>
              <X />
            </button>
          )}
        </li>
      ))}
    </ul>
  );
}

type Typed = { action: Action | "any"; product: string; env: string; project: string };
const names = (typed: string) => typed.split(",").map((x) => x.trim()).filter(Boolean);

/**
 * A new line, said as a sentence: what, of which kind, and where. Only secrets, apps and previews
 * have environments; for the others there's nothing to type, as a line naming one would match nothing.
 */
function NewLine({ start, any, projects, add, close, children }: { start: Partial<Typed>; any?: boolean; projects?: boolean; add: (t: Typed) => Promise<boolean>; close: () => void; children?: ReactNode }) {
  const products = useProducts();
  const ws = useWorkspace();
  const [t, setT] = useState<Typed>({ action: "delete", product: "secrets", env: "", project: "", ...start });
  const product = products.includes(t.product) ? t.product : "secrets";
  const envs = hasEnvironments(product);
  return (
    <form
      className="flex flex-wrap items-center gap-2 pt-3 text-[13px] text-muted"
      onSubmit={(e) => {
        e.preventDefault();
        void add({ ...t, product, env: envs ? t.env : "" }).then((saved) => saved && close());
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.stopPropagation();
        close();
      }}
    >
      <Pick label="Action" value={t.action} options={[...(any ? [["any", "do anything with"] as const] : []), ...ACTIONS.map((a) => [a, DO_TO[a]] as const)]} onChange={(action) => setT({ ...t, action })} />
      <Pick label="Kind" value={product} options={products.map((p) => [p, productName(p)] as const)} onChange={(p) => setT({ ...t, product: p })} />
      in
      {projects && <Pick label="Project" value={t.project} options={[["", "every project"] as const, ...ws.projects.map((p) => [p.id, p.name] as const)]} onChange={(project) => setT({ ...t, project })} />}
      {envs ? (
        <input value={t.env} onChange={(e) => setT({ ...t, env: e.target.value })} placeholder="every environment" aria-label="Environments" autoComplete="off" spellCheck={false} className="ls-text w-44!" data-words />
      ) : (
        !projects && <span>every project</span>
      )}
      {children}
      <span className="flex gap-1">
        <button className="ls-button">Add</button>
        <button type="button" className="ls-button" data-quiet onClick={close}>
          Cancel
        </button>
      </span>
      {t.action === "read" && ["postgres", "redis", "sqlite", "mysql"].includes(product) && <p className="w-full max-w-none!">This covers opening its {product === "redis" ? "keys and values" : "rows"} too.</p>}
      {names(t.env).some((e) => /^pv(-|\*)/.test(e)) && envs && <p className="w-full max-w-none!">For previews type preview: it stands for all of them.</p>}
    </form>
  );
}

/**
 * What an agent asks a person for first, whatever its token allows (the policy's agents_ask):
 * Stripe's confirmation before refunds. Only calls through roll's MCP server; CI calling the API
 * isn't an agent.
 */
function AgentAsks({ rules, dead, save }: { rules: AskRule[]; dead: (i: number) => string | undefined; save: (next: AskRule[]) => Promise<boolean> }) {
  const [adding, setAdding] = useState(false);
  const called = useNames(NOBODY);
  return (
    <Setting name="Agents always ask before they" hint={rules.length ? undefined : "Nothing beyond what their token says."}>
      <Lined lines={rules.map((r, i) => ({ text: agentsAskSaid(r, called), dead: dead(i) }))} remove={(i) => void save(rules.filter((_, j) => j !== i))} />
      {adding ? (
        <NewLine
          any
          start={{ product: "apps", action: "deploy", env: "production" }}
          close={() => setAdding(false)}
          add={({ product, action, env }) => save([...rules, { product, ...(action !== "any" && { actions: [action] }), ...(names(env).length && { environments: names(env) }) }])}
        />
      ) : (
        <AddButton onClick={() => setAdding(true)}>Add something they ask about</AddButton>
      )}
    </Setting>
  );
}

/**
 * Guardrails (the policy's never): what nobody may do, whatever their token or role allows, as
 * AWS's control policies say it. Admins add them; only the operator's own token removes one, so
 * a signed-in admin isn't offered a Remove that would only be refused (`removes`).
 */
function Guardrails({ list, dead, save, removes, admins }: { list: Never[]; dead: (i: number) => string | undefined; save: (next: Never[]) => Promise<boolean>; removes: boolean; admins: boolean }) {
  const [adding, setAdding] = useState(false);
  const [agents, setAgents] = useState(false);
  const called = useNames(NOBODY);
  return (
    <Setting name="Nobody may" hint={`Refused even with everybody's yes${admins ? ", for admins too" : ", except for admins"}. Only the server's own admin token passes${removes ? "" : ", and only with it one is taken away"}.`}>
      <Lined lines={list.map((n, i) => ({ text: neverSaid(n, called), dead: dead(i), reason: n.reason }))} remove={removes ? (i) => void save(list.filter((_, j) => j !== i)) : undefined} />
      {adding ? (
        <NewLine
          projects
          start={{ product: "secrets", action: "delete", env: "production" }}
          close={() => setAdding(false)}
          add={({ product, action, env, project }) =>
            save([...list, { product, actions: [action as Action], ...(project && { resources: [{ project }] }), ...(names(env).length && { environments: names(env) }), ...(agents && { agents_only: true }) }])
          }
        >
          <label className="flex items-center gap-1.5">
            <input type="checkbox" checked={agents} onChange={(e) => setAgents(e.target.checked)} />
            agents only
          </label>
        </NewLine>
      ) : (
        <AddButton onClick={() => setAdding(true)}>Add something nobody may do</AddButton>
      )}
    </Setting>
  );
}

/**
 * The OAuth clients that may connect (the policy's oauth_clients): Atlassian's allowlist of AI
 * clients. Empty: any client a person consents to.
 */
function OAuthClients({ list, save }: { list: string[]; save: (next: string[]) => void }) {
  return (
    <Setting name="Apps that may connect" hint={list.length ? (list.includes("localhost") ? undefined : "Without localhost, apps on people's computers can't connect: roll login, Claude Code, Cursor.") : "Any app a person allows."}>
      <Lined exact lines={list.map((text) => ({ text }))} remove={(i) => save(list.filter((_, j) => j !== i))} />
      <AddLine hint="claude.ai, localhost, cursor:" add={(v) => save([...list, v])} check={(v) => (list.includes(v) ? `${v} is there already` : undefined)}>
        {list.length ? "Add an app" : "Only let some apps connect"}
      </AddLine>
    </Setting>
  );
}

/**
 * What needs more than one approver (the policy's approval rules): Teleport's and Infisical's
 * two-person rule. Each rule covering a request is a gate; the token's own person never counts.
 */
function ApprovalRules({ rules, dead, save }: { rules: ApprovalRule[]; dead: (i: number) => string | undefined; save: (next: ApprovalRule[]) => Promise<boolean> }) {
  const [adding, setAdding] = useState(false);
  const people = usePeople(adding || rules.some((r) => r.approvers?.length));
  const called = useNames(people);
  const [count, setCount] = useState("2");
  const [typed, setTyped] = useState("");
  // By name; an id, or a chat approver's, stands as it is.
  const approvers = names(typed).map((n) => people.find((p) => p.names.some((x) => x.toLowerCase() === n.toLowerCase()))?.id ?? n);
  return (
    <Setting name="Several people" hint={rules.length ? "Never the one whose token asks." : "One person decides each request."}>
      <Lined lines={rules.map((r, i) => ({ text: approvalSaid(r, called), dead: dead(i) }))} remove={(i) => void save(rules.filter((_, j) => j !== i))} />
      {adding ? (
        <NewLine
          any
          start={{ product: "secrets", action: "reveal", env: "production" }}
          close={() => setAdding(false)}
          add={({ product, action, env }) =>
            save([...rules, { product, approvals: Number(count) || 1, ...(action !== "any" && { actions: [action] }), ...(names(env).length && { environments: names(env) }), ...(approvers.length && { approvers }) }])
          }
        >
          takes
          <input value={count} onChange={(e) => setCount(e.target.value.replace(/\D/g, "").slice(0, 2))} inputMode="numeric" aria-label="Approvals needed" className="ls-text w-12! text-center" data-words />
          people, out of
          <input value={typed} onChange={(e) => setTyped(e.target.value)} placeholder="anyone who decides" aria-label="Who decides, by name, comma separated" autoComplete="off" spellCheck={false} className="ls-text w-52!" data-words />
        </NewLine>
      ) : (
        <AddButton onClick={() => setAdding(true)}>Ask more than one person</AddButton>
      )}
    </Setting>
  );
}
