import { useEffect, useMemo, useRef, useState, type FormEvent, type RefObject } from "react";
import { Switch } from "@/components/agents/ui/switch";
import { Portrait } from "@/components/repo/avatar";
import type { ElevationRole } from "@/lib/access-api";
import { approvalsApi } from "@/lib/access-approvals";
import { PRODUCTION } from "@/lib/apps-services";
import { saving, setKnown, useKnown } from "@/lib/known";
import { showNotice } from "@/lib/notice";
import { inTurn, onlyMine } from "@/lib/only-mine";
import { secretsApi } from "@/lib/secrets-api";
import { ELEVATION_LENGTHS, workspaceApi, type ElevationPolicy, type GroupRole, type WorkspaceProject } from "@/lib/workspace-api";
import { askFromLink, elevationChoices } from "@/lib/workspace-elevation";
import { manages, type ReachedEnvironment } from "@/lib/workspace-members";
import { envName } from "../../resource/service/words";
import { Asks } from "./asks";
import { openTeam } from "./open";
import type { First } from "./panel";
import { Share, Shut, useCards } from "./parts";
import { useProjectPeople, type Person } from "./people";
import { answerers, gives, LONG, needs, policyPath, useAsks, useMyId, usePolicy, without, wrongWith, type Length } from "./role";
import { useOn, useRuns } from "./runs";
import { list, roleName } from "./words";

type Env = ReachedEnvironment & { name: string };
const none: never[] = [];

/** Asking for a role for a while, whoever asks or has one now, and an admin's settings for it. */
export default function RolePanel({ project, link, first, close }: { project: WorkspaceProject; /** What an address from outside asks for. */ link?: string; first: RefObject<First | null>; close: () => void }) {
  const policy = usePolicy(project.id);
  const asks = useAsks(project.id);
  const { people, groups } = useProjectPeople(project);
  const envs = useKnown<Env[]>(`/v1/secrets/projects/${encodeURIComponent(project.id)}/environments`, { read: () => secretsApi(project.id).environments() });
  const me = useMyId();
  const p = policy.value;
  const choices = useMemo(() => elevationChoices(p ?? null, project.role), [p, project.role]);
  const may = choices.roles.length > 0;
  const [asking, setAsking] = useState(link !== undefined);
  const sure = manages(project.role);
  const called = (slug: string) => envs.value?.find((e) => e.slug === slug)?.name ?? envName(slug);
  const alone = !sure && !asks.now.length;
  useEffect(() => {
    first.current = (by) => by === "escape" && asking && !alone && (setAsking(false), true);
    return () => void (first.current = null);
  }, [first, asking, alone]);
  // Who can do nothing else here is asked right away what for.
  const form = may && (asking || alone);

  return (
    <>
      <h2 className="tw-head">
        A role for a while
        <Share project={project.id} open={{ what: "role" }} />
        <Shut close={close} />
      </h2>
      {!p ? (
        policy.error ? (
          <div className="tw-say">
            <p>Couldn&apos;t read who may ask for what.</p>
            <button type="button" className="tw-small" onClick={() => void policy.again()}>
              Try again
            </button>
          </div>
        ) : (
          <div className="tw-wait" aria-busy="true" aria-label="Loading">
            <i />
            <i />
          </div>
        )
      ) : (
        <>
          {asks.now.length > 0 && (
            <div className="tw-waiting">
              <Asks asks={asks.now} called={called} />
            </div>
          )}
          {asks.error && (
            <p className="tw-unseen" role="status">
              Couldn&apos;t read who asked.{" "}
              <button type="button" className="tw-link" onClick={() => void asks.again()}>
                Try again
              </button>
            </p>
          )}
          {link !== undefined && !may && <p className="tw-say">{sure ? "You're an admin here already, so there's nothing to ask for." : `${p.enabled ? "You have that role already." : "Nobody can ask for a role here. An admin can turn that on."}`}</p>}
          {link === undefined && !may && !sure && !asks.now.length && <p className="tw-say">{p.enabled ? "There's nothing you could ask for." : "Nobody can ask for a role here. An admin can turn that on."}</p>}
          {form && (envs.value || envs.error) && people && (
            <AskFor project={project} policy={p} envs={(envs.value ?? none).filter((e) => e.kind === "standard")} people={people} groups={groups} me={me} link={link} back={alone ? close : () => setAsking(false)} asked={asks.again} />
          )}
          {may && !form && (
            <div className="tw-say">
              <button type="button" className="tw-small tw-none" onClick={() => setAsking(true)}>
                Ask for a role
              </button>
            </div>
          )}
          {sure && people && <Rules project={project.id} policy={p} envs={(envs.value ?? none).filter((e) => e.kind === "standard")} people={people} groups={groups ?? none} />}
        </>
      )}
    </>
  );
}

function AskFor({ project, policy, envs, people, groups, me, link, back, asked }: { project: WorkspaceProject; policy: ElevationPolicy; envs: Env[]; people: Person[]; groups?: GroupRole[]; me?: string; link?: string; back: () => void; asked: () => Promise<void> }) {
  const { roles, lengths } = useMemo(() => elevationChoices(policy, project.role), [policy, project.role]);
  const from = useMemo(() => (link === undefined ? null : askFromLink(link, { roles, lengths })), [link, roles, lengths]);
  const slugs = [...envs.map((e) => e.slug)].reverse();
  const usual = slugs.includes(PRODUCTION) || !slugs.length ? PRODUCTION : slugs[0];
  const [env, setEnv] = useState<string | undefined>(from ? from.environment || undefined : usual);
  const [role, setRole] = useState<ElevationRole>(from?.role ?? roles[0]);
  const [long, setLong] = useState<Length>(from?.for ?? (lengths.includes("1h") ? "1h" : lengths[0]));
  const [why, setWhy] = useState(from?.reason ?? "");
  const [busy, setBusy] = useState(false);
  const [wrong, setWrong] = useState("");
  const field = useRef<HTMLInputElement>(null);
  const card = useCards(project);
  const apps = useRuns() !== false;
  const on = useOn(project);
  const called = (slug: string) => envs.find((e) => e.slug === slug)?.name ?? envName(slug);
  const can = answerers(policy.approvers, people, groups, me);
  const n = needs(policy, env, envs);
  const who = can.people.length + can.others.length;
  const go = async (e: FormEvent) => {
    e.preventDefault();
    if (!why.trim()) {
      setWrong("Say why, so they can decide.");
      return field.current?.focus();
    }
    setBusy(true);
    setWrong("");
    try {
      const { id } = await approvalsApi.askElevation({ project: project.id, role, environment: env, for: long, reason: why.trim() });
      void asked();
      openTeam({ what: "ask", id });
    } catch (e) {
      setWrong(wrongWith(e));
      setBusy(false);
    }
  };
  return (
    <form className="tw-wish" onSubmit={(e) => void go(e)}>
      <div role="group" aria-label="Where" className="tw-chips">
        {[...new Set([...(slugs.length ? slugs : [usual]), ...(env ? [env] : [])])].map((slug) => (
          <button key={slug} type="button" aria-pressed={env === slug} onClick={() => setEnv(slug)}>
            {called(slug)}
          </button>
        ))}
        <button type="button" aria-pressed={!env} onClick={() => setEnv(undefined)}>
          Everywhere
        </button>
      </div>
      <div role="group" aria-label="Role" className="tw-roles">
        {roles.map((r) => (
          <button key={r} type="button" aria-pressed={r === role} onClick={() => setRole(r)}>
            <i />
            <strong>{roleName(r)}</strong>
            <small>{gives(r, env, called, apps)}</small>
          </button>
        ))}
      </div>
      <div role="group" aria-label="For how long" className="tw-chips">
        {lengths.map((l) => (
          <button key={l} type="button" aria-pressed={l === long} onClick={() => setLong(l)}>
            {LONG[l]}
          </button>
        ))}
      </div>
      <input ref={field} value={why} onChange={(e) => (setWhy(e.target.value), setWrong(""))} maxLength={500} placeholder="Why, for whoever answers" aria-label="Why" autoComplete="off" aria-invalid={(!!wrong && !why.trim()) || undefined} aria-describedby={wrong ? "tw-wish" : undefined} />
      <dl className="tw-doors">
        <dt>Not in it</dt>
        <dd>{without(role, env, on.map((r) => ({ kind: r.kind, name: card(`${r.kind}:${r.ref}`).name })))}</dd>
        <dt>Goes to</dt>
        <dd>
          {who ? (
            <span className="tw-faces">
              {can.people.slice(0, 5).map((p) => (
                <span key={p.user}>
                  <Portrait name={p.handle} size={18} /> {p.handle}
                </span>
              ))}
              {can.people.length > 5 && <span>and {can.people.length - 5} more</span>}
              {can.others.map((o) => (
                <span key={o}>{o}</span>
              ))}
            </span>
          ) : (
            "Nobody in the project can say yes"
          )}
          {who > 0 && <small>{n === 1 ? "One yes is enough" : can.people.length === who && who < n ? `It takes ${n} yeses, and only ${list(can.people.map((p) => p.handle))} can give one` : who === n ? (n === 2 ? "Both have to say yes" : "All of them have to say yes") : `${n} of them have to say yes`}</small>}
        </dd>
      </dl>
      {wrong && (
        <p id="tw-wish" role="alert" className="tw-wrong">
          {wrong}
        </p>
      )}
      <footer>
        <button type="button" className="tw-main tw-second" onClick={back}>
          Cancel
        </button>
        <button className="tw-main" disabled={busy}>
          {busy ? "Asking…" : "Ask"}
        </button>
      </footer>
    </form>
  );
}

/** Whether anybody may ask, and what it takes. Each press is saved, and pressing back undoes it. */
function Rules({ project, policy, envs, people, groups }: { project: string; policy: ElevationPolicy; envs: Env[]; people: Person[]; groups: GroupRole[] }) {
  const [wrong, setWrong] = useState("");
  const [more, setMore] = useState(false);
  const latest = useRef(policy);
  latest.current = policy;
  const save = async (change: Partial<ElevationPolicy>) => {
    const was = latest.current;
    const to = { ...was, ...change };
    latest.current = to;
    setWrong("");
    setKnown<ElevationPolicy>(policyPath(project), () => to);
    try {
      const is = await saving(policyPath(project), () =>
        inTurn(policyPath(project), async () => {
          // Saved whole, so as it is now: only what I changed goes on what somebody else made of it since.
          const now = await workspaceApi.elevationPolicy(project);
          const mine = Object.fromEntries(Object.entries(change).map(([k, v]) => [k, Array.isArray(v) ? onlyMine(was[k as "roles"], v, now[k as "roles"]) : v]));
          return workspaceApi.setElevationPolicy(project, { ...now, ...mine });
        }),
      );
      if (latest.current === to) setKnown<ElevationPolicy>(policyPath(project), () => is);
      return true;
    } catch (e) {
      setKnown<ElevationPolicy>(policyPath(project), (now) => ({ ...now, ...Object.fromEntries(Object.keys(change).map((k) => [k, was[k as keyof ElevationPolicy]])) }));
      setWrong(wrongWith(e));
      return false;
    }
  };
  const flip = async () => {
    const enabled = !policy.enabled;
    if (await save({ enabled })) showNotice({ text: enabled ? "People can ask for a role for a while" : "Nobody can ask for a role any more. Who has one keeps it until its end", action: { label: "Undo", run: () => void save({ enabled: !enabled }) } });
  };
  const by = policy.approvers;
  const turn = (x: string) => {
    const next = by.includes(x) ? by.filter((y) => y !== x) : [...by, x];
    if (next.length) void save({ approvers: next });
  };
  // Admins say yes and owners are admins too, as rolld counts them.
  const admins = by.includes("role:admin");
  const owners = !admins && by.includes("role:owner");
  const besides = by.filter((x) => !x.startsWith("role:"));
  /** Pressed again, a role goes out, as long as somebody is left. */
  const turnRole = (on: boolean, roles: string[]) => (on ? besides.length > 0 && void save({ approvers: besides }) : void save({ approvers: [...roles, ...besides] }));
  const can = answerers(by, people, groups);
  const guarded = envs.filter((e) => e.protected).map((e) => e.name);
  const named = by.filter((x) => !x.startsWith("role:") && !groups.some((g) => `group:${g.group}` === x));
  const nameOf = (x: string) => people.find((p) => p.user === x)?.handle ?? (x.startsWith("group:") ? "A group from elsewhere" : "Somebody outside the project");
  const rest = people.filter((p) => !p.inactive && !named.includes(p.user) && !can.people.includes(p));
  const count = (label: string, key: "approvals" | "protected_approvals") => (
    <div role="group" aria-label={label} className="tw-chips">
      {[...new Set([1, 2, 3, policy[key]])].map((n) => (
        <button key={n} type="button" aria-pressed={policy[key] === n} onClick={() => policy[key] !== n && void save({ [key]: n })}>
          {n}
        </button>
      ))}
    </div>
  );
  /** A number nobody could ever reach says so beside it. Who can't be named (a group, somebody from outside) may still reach it. */
  const never = (n: number) => !can.others.length && can.people.length < n && <small className="tw-never">{can.people.length ? `Nobody could get it: here only ${list(can.people.map((p) => p.handle))} can say yes` : "Nobody could get it: nobody here can say yes"}</small>;
  return (
    <section className="tw-rules">
      <div className="tw-choice">
        <strong>People can ask for a role</strong>
        <Switch checked={policy.enabled} onCheckedChange={() => void flip()} aria-label="People can ask for a role" />
      </div>
      {wrong && (
        <p role="alert" className="tw-wrong">
          {wrong}
        </p>
      )}
      {policy.enabled && (
        <dl className="tw-doors">
          <dt>To be</dt>
          <dd role="group" aria-label="To be" className="tw-chips">
            {(["developer", "admin"] as const).map((r) => (
              <button key={r} type="button" aria-pressed={policy.roles.includes(r)} disabled={policy.roles.length === 1 && policy.roles[0] === r} onClick={() => void save({ roles: (["developer", "admin"] as const).filter((x) => (x === r ? !policy.roles.includes(r) : policy.roles.includes(x))) })}>
                {roleName(r)}
              </button>
            ))}
          </dd>
          <dt>At most for</dt>
          <dd role="group" aria-label="At most for" className="tw-chips">
            {ELEVATION_LENGTHS.map((l) => (
              <button key={l} type="button" aria-pressed={policy.max_for === l} onClick={() => policy.max_for !== l && void save({ max_for: l })}>
                {LONG[l]}
              </button>
            ))}
          </dd>
          <dt>Who says yes</dt>
          <dd>
            <div role="group" aria-label="Who says yes" className="tw-chips">
              <button type="button" aria-pressed={admins} onClick={() => turnRole(admins, ["role:admin", "role:owner"])}>
                Admins
              </button>
              <button type="button" aria-pressed={owners} onClick={() => turnRole(owners, ["role:owner"])}>
                Owners only
              </button>
              {groups.map((g) => (
                <button key={g.group} type="button" aria-pressed={by.includes(`group:${g.group}`)} disabled={by.length === 1 && by[0] === `group:${g.group}`} onClick={() => turn(`group:${g.group}`)}>
                  {g.name}
                </button>
              ))}
              {named.map((x) => (
                <button key={x} type="button" aria-pressed disabled={by.length === 1} onClick={() => turn(x)}>
                  {nameOf(x)}
                </button>
              ))}
              {rest.length > 0 && !more && (
                <button type="button" onClick={() => setMore(true)}>
                  Somebody else…
                </button>
              )}
              {more &&
                rest.map((p) => (
                  <button key={p.user} type="button" aria-pressed={false} onClick={() => (turn(p.user), setMore(false))}>
                    {p.handle}
                  </button>
                ))}
            </div>
          </dd>
          <dt>Yeses in {guarded.length ? list(guarded) : "Production"}</dt>
          <dd>
            {count("Yeses where it's protected", "protected_approvals")}
            {never(policy.protected_approvals)}
          </dd>
          <dt>Yeses elsewhere</dt>
          <dd>
            {count("Yeses elsewhere", "approvals")}
            {never(policy.approvals)}
          </dd>
        </dl>
      )}
    </section>
  );
}
