import { useState, type ReactNode } from "react";
import { ChevronRight, CircleAlert, LogIn, RotateCw } from "lucide-react";
import { Switch } from "@/components/agents/ui/switch";
import { gatewayApi, rowKey, seen, type ReviewRow, type ToolAction, type Upstream } from "@/lib/mcp-gateway-api";
import { Unreachable } from "@/lib/roll-api";
import type { Role } from "@/lib/workspace-api";
import { usePageAddress } from "../address";
import { useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { Who } from "../repo/line";
import { listed } from "../repo/words";
import { Button } from "../states";
import { askedFor } from "./actions";
import { useOpenServer, type Call } from "./data";
import { Theirs } from "./theirs";
import { allowed, dated, groups, onlyCode, ROLLS_KEY, saysOf, theirsIn, undecided, unusable, wentOf, when, whyOf } from "./words";

/** What a role's agents can't call, whatever is on (docs/members.md). A server of no project has no roles. */
export const beyond = (up: Upstream, role: Role | undefined, action: ToolAction) => !!up.project && ((role === "viewer" && action !== "read") || (role === "developer" && action === "delete"));

/** What a click on its name does, in every list of tools. */
export function Name({ row, children }: { row: ReviewRow; children?: ReactNode }) {
  const { open } = useOpenServer();
  const { asked, link } = usePageAddress();
  return (
    <a
      className="mu-name"
      href={link({ tool: askedFor(row) })}
      aria-current={asked.tool === askedFor(row) || undefined}
      onClick={(e) => {
        if (e.metaKey || e.ctrlKey || e.shiftKey) return;
        e.preventDefault();
        open(row);
      }}
    >
      {children ?? <strong>{seen(row.name)}</strong>}
    </a>
  );
}

/** Whether agents can call it, and the way to change that. */
export function Allowed({ row }: { row: ReviewRow }) {
  const { manages, set, open, busy, detail } = useOpenServer();
  // Which of them are off or changed is only known once it answered.
  if (!detail.value) return null;
  if (undecided(row))
    return (
      <button className="mu-mark" data-bad="" onClick={() => open(row)}>
        Changed
      </button>
    );
  if (row.state === "gone") return <span className="mu-mark">Gone</span>;
  if (unusable(row)) return <span className="mu-mark">Can&apos;t be used</span>;
  const on = allowed(row);
  if (!manages) return on ? null : <span className="mu-mark">Off</span>;
  return <Switch size="sm" className="mu-switch" checked={on} disabled={busy === rowKey(row)} aria-label={`Agents may use ${row.name}`} onCheckedChange={(v) => set(row, v)} />;
}

const most = 6;
/** What needs somebody first, then what's on, then what's off. */
const order = (r: ReviewRow) => (undecided(r) ? 0 : allowed(r) ? 1 : r.state === "new" ? 2 : 3);
const ranked = (tools: readonly ReviewRow[]) => Object.fromEntries(tools.map((r) => [r.name, order(r)]));

export function Overview() {
  const { up, rows, wrong, detail } = useOpenServer();
  const known = !!detail.value;
  const { project } = useOpenCard();
  const { go } = usePageAddress();
  const tools = rows.filter((r) => r.kind === "tool" && r.state !== "skipped");
  const usable = tools.filter((r) => allowed(r) && !undecided(r)).length;
  // What's on comes first, as it was when the page came: a switch never moves what's under the pointer.
  const names = tools.map((r) => r.name).join();
  const [at, place] = useState({ names, ranks: ranked(tools) });
  if (at.names !== names) place({ names, ranks: ranked(tools) });
  return (
    <div className="mu">
      <Notes />
      <section className="mu-may">
        <div className="mu-title">
          <h2>What agents may do</h2>
          <button className="rp-place" onClick={() => go({ place: "tools" })}>
            {known ? (usable === tools.length ? `All ${tools.length} tools on` : `${usable} of ${tools.length} tools on`) : detail.error ? "Can't reach it" : "All tools"}
            <ChevronRight />
          </button>
        </div>
        <div className="mu-columns">
          {groups.map(([action, name]) => {
            const its = tools.filter((r) => r.action === action).sort((a, b) => at.ranks[a.name] - at.ranks[b.name]);
            // Never "1 more": that one fits.
            const some = its.length > most + 1 ? its.slice(0, most) : its;
            const on = its.filter((r) => allowed(r) && !undecided(r)).length;
            return (
              <div key={action}>
                <h3>
                  {name}
                  <span>{!its.length || !known ? "" : beyond(up, project.role, action) ? `not as a ${project.role}` : on === its.length ? "All on" : on ? `${on} of ${its.length} on` : "All off"}</span>
                </h3>
                {its.length ? (
                  <ul>
                    {some.map((r) => (
                      <li key={r.name} data-off={(known && !allowed(r)) || undefined}>
                        <Name row={r}>
                          <strong>{r.name}</strong>
                          {wrong[rowKey(r)] ? <em role="alert">{wrong[rowKey(r)]}</em> : <span>{saysOf(r)}</span>}
                        </Name>
                        <Allowed row={r} />
                      </li>
                    ))}
                  </ul>
                ) : (
                  known && <p className="mu-quiet">Nothing here {action === "read" ? "reads" : action === "write" ? "writes" : "deletes"}.</p>
                )}
                {its.length > some.length && (
                  <button className="rp-place mu-more" onClick={() => go({ place: "tools" })}>
                    {its.length - some.length} more
                  </button>
                )}
              </div>
            );
          })}
        </div>
      </section>
      <div className="mu-both">
        <LastCalls />
        <Used />
      </div>
    </div>
  );
}

function Note({ bad, title, children, action }: { bad?: boolean; title: string; children?: ReactNode; action?: ReactNode }) {
  return (
    <div className="mu-note" data-bad={bad || undefined} role="status">
      {bad && <CircleAlert />}
      <strong>{title}</strong>
      <span>{children}</span>
      {action}
    </div>
  );
}
/** What stands in the way, and the button that helps. */
function Notes() {
  const { up, detail, rows, manages, signIn, open } = useOpenServer();
  const { card } = useOpenCard();
  const { go } = usePageAddress();
  const { name } = card;
  const mine = up.connection;
  const changed = rows.filter(undecided);
  const go_ = (text: string) => (
    <Button disabled={signIn.busy} onClick={signIn.run}>
      <LogIn />
      {signIn.busy ? "Opening…" : text}
    </Button>
  );
  const again = (
    <Button onClick={() => void detail.again()}>
      <RotateCw />
      Try again
    </Button>
  );
  const more = mine?.state === "step_up" ? (mine.wanted_scopes ?? "").split(" ").filter((s) => s && !(mine.scopes ?? "").split(" ").includes(s)) : [];
  const silent = detail.value && !detail.value.reachable && (up.auth === "shared" || (mine && mine.state !== "reconnect"));
  return (
    <>
      {up.auth === "oauth" && mine === null && (
        <Note title={`You aren't signed in at ${name}`} action={go_("Sign in")}>
          Your agents can&apos;t use it until you are. Everybody signs in for themselves.
        </Note>
      )}
      {mine?.state === "reconnect" && (
        <Note bad title={`Your sign-in at ${name} stopped working`} action={go_("Sign in again")}>
          Calls from your agents fail until you sign in again.{mine.since && ` Not working since ${when(mine.since)}.`}
        </Note>
      )}
      {mine?.state === "step_up" && (
        <Note title={`${name} asks for more access`} action={go_("Give access")}>
          {more.length > 0 && (
            <>
              It wants{" "}
              {more.map((s, i) => (
                <span key={s}>
                  {i > 0 && ", "}
                  <code>{s}</code>
                </span>
              ))}
              .{" "}
            </>
          )}
          What it had still works.
        </Note>
      )}
      {silent ? (
        <Note bad title={`${name} doesn't answer`} action={again}>
          Calls from agents fail while it doesn&apos;t. {detail.value!.error && whyOf(detail.value!.error)} {manages && <SaidAtList error={detail.value!.error} />}
        </Note>
      ) : (
        detail.error && (
          <Note title={detail.error instanceof Unreachable ? "Can't reach roll" : `Couldn't ask ${name} what it has now`} action={again}>
            {detail.error instanceof Unreachable ? "" : `${whyOf(detail.error)} `}These are the tools as they were last decided.
          </Note>
        )
      )}
      {changed.length > 0 && (
        <Note
          bad
          title={`${name} changed ${changed.length > 2 ? `${changed.length} tools` : listed(changed.map((r) => r.name))}`}
          action={<Button onClick={() => (changed.length > 1 ? go({ place: "tools" }) : open(changed[0]))}>See the {changed.length > 1 ? "changes" : "change"}</Button>}
        >
          Agents can&apos;t call {changed.length > 1 ? "them" : "it"} until {manages ? "you decide" : "an admin decides"}. {!manages && <AskAdmins />}
        </Note>
      )}
    </>
  );
}

/** What the outside server said when it wouldn't list its tools, for whoever looks after it. */
export function SaidAtList({ error }: { error: string | null }) {
  const { up } = useOpenServer();
  const { card } = useOpenCard();
  if (!error || !onlyCode.test(error)) return null;
  return <Theirs name={card.name} read={async () => theirsIn((await gatewayApi.upstream(up.id)).error) ?? "Nothing any more."} />;
}

/** One call, in a list. */
export function CallRow({ call, slim }: { call: Call; slim?: boolean }) {
  const { nameOf, faceOf } = useOpenServer();
  const { card } = useOpenCard();
  const { asked, link, go } = usePageAddress();
  const change = { place: "calls", item: call.id };
  const who = nameOf(call.who);
  return (
    <li>
      <a
        className="mu-call"
        href={link(change)}
        data-slim={slim || undefined}
        aria-current={asked.item === call.id || undefined}
        onClick={(e) => {
          if (e.metaKey || e.ctrlKey || e.shiftKey) return;
          e.preventDefault();
          go(change);
        }}
      >
        {who ? <Who name={faceOf(call.who)} /> : <i />}
        <strong>{call.name}</strong>
        <span>{who}</span>
        <em data-how={call.how}>{call.how === "answered" ? "" : wentOf(call.outcome, card.name)}{(call.record?.times ?? 1) > 1 && `, ${call.record!.times!.toLocaleString("en-US")} times`}</em>
        {!slim && <span>{call.how === "refused" ? "" : `${Math.round(call.ms).toLocaleString("en-US")} ms`}</span>}
        <time>{when(call.at)}</time>
      </a>
    </li>
  );
}

function LastCalls() {
  const { calls, up } = useOpenServer();
  const { go } = usePageAddress();
  const of = calls.value;
  return (
    <section>
      <div className="mu-title">
        <h2>{!of ? "Last calls" : of.own ? "Your last calls" : "Everybody's last calls"}</h2>
        {!!of?.list.length && (
          <button className="rp-place" onClick={() => go({ place: "calls" })}>
            All
            <ChevronRight />
          </button>
        )}
      </div>
      {of ? (
        of.list.length ? (
          <ul className="mu-calls">
            {of.list.slice(0, 6).map((c) => (
              <CallRow key={c.id} call={c} slim />
            ))}
          </ul>
        ) : (
          <p className="mu-quiet mu-none">{up.recording ? `None since ${dated(up.recording.set_at)}, when it began to keep them.` : "None yet."}</p>
        )
      ) : (
        calls.error && <p className="mu-quiet mu-none">{calls.error instanceof Unreachable ? "Can't reach roll." : `Couldn't read them. ${whyOf(calls.error)}`}</p>
      )}
    </section>
  );
}

/** Whose sign-in or key the calls carry. */
function Used() {
  const { up, connections, members, manages, nameOf } = useOpenServer();
  const { go } = usePageAddress();
  const mine = up.connection;
  const people = members.people?.filter((m) => !m.inactive) ?? [];
  const signed = new Map(connections.value?.map((c) => [c.user, c]));
  const [first, title] = up.auth === "shared" ? [people, up.project ? "Everybody uses the project's key" : "Who uses it"] : manages ? [[...people].sort((a, b) => Number(signed.has(b.user)) - Number(signed.has(a.user))), "Who is signed in"] : [[], "Your sign-in"];
  return (
    <section>
      <div className="mu-title">
        <h2>{title}</h2>
        {manages && (
          <button className="rp-place" onClick={() => go({ place: "people" })}>
            All
            <ChevronRight />
          </button>
        )}
      </div>
      {up.auth === "shared" && !up.project ? (
        <p className="mu-quiet mu-none">{ROLLS_KEY}</p>
      ) : up.auth === "oauth" && !manages ? (
        <p className="mu-quiet mu-none">{mine ? `Since ${dated(mine.connected_at)}. Your agents see what you can see there.` : "Your agents see what you can see there, once you sign in."}</p>
      ) : (
        <ul className="mu-who">
          {first.slice(0, 6).map((m) => {
            const c = signed.get(m.user);
            return (
              <li key={m.user}>
                <Who name={m.handle} />
                <strong>{nameOf(m.user)}</strong>
                {up.auth === "shared" ? (
                  <span>{m.ways[0].role === "viewer" ? "reads" : m.ways[0].role === "developer" ? "reads and writes" : "everything"}</span>
                ) : (
                  <span data-bad={c?.state === "reconnect" || undefined}>{!connections.value ? "" : !c ? "Not signed in" : c.state === "reconnect" ? "Has to sign in again" : "Signed in"}</span>
                )}
              </li>
            );
          })}
        </ul>
      )}
    </section>
  );
}
