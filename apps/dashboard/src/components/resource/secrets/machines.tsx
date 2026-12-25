import { useDeferredValue, useId, useState, type ReactNode } from "react";
import { ChevronRight, KeyRound, Plus, Search, X } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { useKnown } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import type { Identity, MachineChain, Token } from "@/lib/secrets-api";
import { agoMs, untilMs } from "@/lib/time";
import { usePageAddress } from "../address";
import { Outline } from "../outline";
import { Line, Lines } from "../settings";
import { CopyText, Fact, Unread } from "../values";
import { pathOf, read, useApi } from "./data";
import { Input, may, ServerKey, useIdentities } from "./let-in";
import { Firsts } from "./line";
import { MarkOf } from "./marks";
import type { Room } from "./several";
import { signs, summary, wrongOf } from "./signs";
import { stopped } from "./stopped";
import { WhyOff } from "./why-off";
import { sortOf, wayOf } from "./ways";
import { useWho } from "./who";
import { first, listed, many, places, when } from "./words";

const SOON = 14 * 86_400_000;
const used = (at: number | null) => (at ? `Used ${agoMs(at)}` : "Never used");
const by = <T extends { last_used_at: number | null; created_at: number }>(a: T, b: T) => (b.last_used_at ?? 0) - (a.last_used_at ?? 0) || b.created_at - a.created_at;

/** Why it's off, in the row itself. A long reason waits for the row to be opened. */
function offWhy({ disabled_why }: Identity) {
  if (!disabled_why) return "is turned off";
  const s = stopped(disabled_why);
  if (s.is === "restored") return "is off since a backup was brought back";
  const why = s.is === "cut" ? s.why : "";
  return `was ${s.is === "cut" ? "cut off" : "turned off"}${why && why.length < 60 ? `, ${why}` : ""}`;
}

/** Everything that isn't a person and gets values: what signs in as itself, and what has a key. */
export function Machines({ of, project, can }: Room) {
  const { asked, go } = usePageAddress();
  const api = useApi(project.id);
  const all = useIdentities(project.id, can.manage);
  const keys = useKnown<Token[]>(can.manage ? `${pathOf(project.id)}#tokens` : null, { every: 30_000, read: () => api.tokens() });
  const [query, setQuery] = useState("");
  const typed = useDeferredValue(query).toLowerCase();
  const where = (slugs: string[] | null) => (slugs ? places(slugs.map((s) => ({ name: of.envs.find((e) => e.slug === s)?.name ?? s })), of.envs.length) : "Everywhere");
  const fits = (...text: (string | null | undefined)[]) => text.join(" ").toLowerCase().includes(typed);
  // One that roll turned off is what somebody has to decide about. One a person turned off stays where it was.
  const list = (all.value ?? []).filter((i) => fits(i.name, summary(i), sortOf(i), where(i.environments))).sort((a, b) => +!!b.disabled_why - +!!a.disabled_why || by(a, b));
  const held = (keys.value ?? []).filter((t) => fits(t.name, where(t.environments), "key")).sort(by);
  const toggle = (id: string) => go({ item: asked.item === id ? null : id }, true);
  const total = (all.value?.length ?? 0) + (keys.value?.length ?? 0);
  const none = all.value && keys.value && !total;
  // Both at once, so nothing moves down under the hand when the slower one comes.
  if (can.manage && ((!all.value && !all.error) || (!keys.value && !keys.error))) return <Outline />;
  return (
    <div className="sk-log sk-let">
      <Firsts>
        {total > 6 && (
          <label className="sk-find">
            <Search />
            <input
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              onKeyDown={(e) => {
                if (e.key !== "Escape" || !query) return;
                e.preventDefault();
                e.stopPropagation();
                setQuery("");
              }}
              placeholder="Find"
              aria-label="Find what's let in"
              autoComplete="off"
              spellCheck={false}
            />
            {query && (
              <button type="button" aria-label="Clear" onClick={() => setQuery("")}>
                <X />
              </button>
            )}
          </label>
        )}
        <button className="sk-button sk-outline" onClick={() => go({ place: "connect", item: "github" })}>
          <Plus />
          Let something in
        </button>
      </Firsts>
      {none && <p className="sk-none">Nothing is let in yet</p>}
      {all.error && !all.value && <Unread what="what signs in as itself" error={all.error} again={all.again} />}
      {list.length > 0 && <h2>Sign in as themselves</h2>}
      {list.map((i) => (
        <Row key={i.id} open={asked.item === i.id} toggle={() => toggle(i.id)} mark={<MarkOf mark={wayOf(i).mark} />} name={i.name} says={i.disabled_at ? offWhy(i) : undefined} bad={!!i.disabled_why} small={[sortOf(i), i.name !== summary(i) && i.kind !== "machine" && summary(i)].filter(Boolean).join(", ")} where={i.gateway ? "A gateway" : where(i.environments)} last={used(i.last_used_at)}>
          <Itself room={{ of, project, can }} i={i} again={all.again} />
        </Row>
      ))}
      {keys.error && !keys.value && <Unread what="the keys" error={keys.error} again={keys.again} />}
      {held.length > 0 && <h2>Have a key</h2>}
      {held.map((t) => {
        const over = t.expires_at !== null && t.expires_at <= Date.now();
        const soon = t.expires_at !== null && t.expires_at - Date.now() < SOON;
        return (
          <Row key={t.id} open={asked.item === t.id} toggle={() => toggle(t.id)} mark={<KeyRound size={16} strokeWidth={1.5} />} name={t.name} says={over ? "has ended" : undefined} bad small={!over && soon ? `Ends ${untilMs(t.expires_at!)}` : t.actions.length === 1 && t.actions[0] === "scan" ? "Only looks for leaks" : undefined} where={where(t.environments)} last={used(t.last_used_at)}>
            <Key t={t} room={{ of, project, can }} again={keys.again} />
          </Row>
        );
      })}
      {typed && !list.length && !held.length && <p className="sk-none">Nothing by that name</p>}
    </div>
  );
}

export function Row({ open, toggle, mark, name, says, bad, small, where, last, children }: { open: boolean; toggle: () => void; mark: ReactNode; name: string; says?: string; bad?: boolean; small?: string; where: string; last: string; children: ReactNode }) {
  const details = useId();
  return (
    <div
      className="sk-act"
      data-open={open || undefined}
      data-bad={says && bad ? "" : undefined}
      onKeyDown={(e) => {
        // It closes before the page does. In a field, Escape only leaves the field.
        if (e.key !== "Escape" || !open || (e.target as HTMLElement).closest("input, textarea, select")) return;
        e.preventDefault();
        e.stopPropagation();
        e.currentTarget.querySelector<HTMLElement>(".sk-more-of")?.focus();
        toggle();
      }}
    >
      <span className="sk-face">{mark}</span>
      <p>
        <b>{name}</b> {says && <span>{says}</span>}
        {small && <small>{small}</small>}
      </p>
      <span className="sk-act-env">{where}</span>
      <time title={last}>{last}</time>
      <button className="sk-more-of" aria-expanded={open} aria-controls={open ? details : undefined} aria-label={name} onClick={toggle}>
        <ChevronRight />
      </button>
      {open && (
        <div className="sk-act-more" id={details}>
          {children}
        </div>
      )}
    </div>
  );
}

/** What it reaches and may do, the same for both sorts. */
function Reaches({ paths, only, actions, from }: { paths: string[] | null; only?: string[] | null; actions: readonly string[]; from: string[] | null }) {
  const names = actions.map((a) => may.find(([x]) => x === a)?.[1] ?? { scan: "Look for leaks", admin: "Everything an admin may" }[a] ?? a);
  return (
    <>
      {names.length > 0 && (
        <Fact name="It may">
          <b>{names.map((n, i) => (i ? n[0].toLowerCase() + n.slice(1) : n)).join(", ")}</b>
        </Fact>
      )}
      {(paths || only) && (
        <Fact name={only ? "Only" : "Folders"}>
          <b>{listed(only ?? paths!.map((p) => p.slice(1) || "the top one"))}</b>
        </Fact>
      )}
      {from && (
        <Fact name="Only from">
          <b>{listed(from)}</b>
        </Fact>
      )}
    </>
  );
}

function Itself({ room, i, again }: { room: Room; i: Identity; again: () => Promise<void> }) {
  const { project } = room;
  const api = useApi(project.id);
  const { go } = usePageAddress();
  const who = useWho();
  const [replacing, setReplacing] = useState(false);
  const [busy, setBusy] = useState(false);
  const turn = async (off: boolean) => {
    setBusy(true);
    try {
      await toDo(`${off ? "Turn off" : "Turn on"} ${i.name}`, () => api.setIdentityDisabled(i.id, off));
      // Something still counts on it: that's said now, while it's one click to take back.
      const lately = !!i.last_used_at && Date.now() - i.last_used_at < 86_400_000;
      showNotice({ text: `${i.name} is ${!off ? "on again" : lately ? `off. It was used ${agoMs(i.last_used_at!)}, and its next run gets no values` : "off. It's signed out everywhere"}`, ...(off && { action: { label: "Undo", run: () => void turn(false) } }) });
    } catch (e) {
      noticeFailed(`Couldn't turn it ${off ? "off" : "on"}`, e);
    }
    await again();
    setBusy(false);
  };
  const remove = async () => {
    if (!(await confirmAction(`Delete ${i.name}? ${i.kind === "machine" ? "Every server that signed in with it" : "Whatever signs in as it"} stops getting values at once.`, { action: "Delete", danger: true }))) return;
    try {
      await toDo(`Delete ${i.name}`, () => api.deleteIdentity(i.id));
      go({ item: null }, true);
      showNotice({ text: `${i.name} is deleted` });
    } catch (e) {
      noticeFailed("Couldn't delete it", e);
    }
    void again();
  };
  const why = i.disabled_at && i.disabled_why ? stopped(i.disabled_why) : undefined;
  return (
    <>
      {why && <WhyOff of={room.of} why={why} at={i.disabled_at!} again="let it in again" />}
      <div className="sk-facts">
        {i.disabled_at && !why && (
          <Fact name="Turned off">
            <b>{when(i.disabled_at)}</b>
          </Fact>
        )}
        {i.gateway && (
          <Fact name="It may">
            <b>Only open the gateway {i.gateway}</b>
          </Fact>
        )}
        {!!i.sign_cas?.length && (
          <Fact name="It may">
            <b>Only sign certificates</b>
          </Fact>
        )}
        {!i.gateway && !i.sign_cas?.length && <Reaches paths={i.paths} actions={i.actions} from={i.allowed_ips} />}
        <Fact name="Signed in for">
          <b>{many(i.ttl_minutes, "minute")} at a time</b>
        </Fact>
        {i.last_subject && (
          <Fact name="Last signed in as">
            <b>{i.last_subject}</b>
          </Fact>
        )}
        <Fact name="Let in by">
          <b>
            {first(who(i.created_by))}, {when(i.created_at)}
          </b>
        </Fact>
        <div className="sk-fact">
          <span>Its id</span>
          <span className="sk-its-id">
            <code>{i.id}</code>
            <CopyText text={i.id} label="Copy its id" />
          </span>
        </div>
      </div>
      {i.kind === "machine" && <Servers i={i} room={room} />}
      {replacing ? (
        <NewKeys i={i} project={project.id} close={() => (setReplacing(false), void again())} />
      ) : (
        <div className="sk-actions">
          {i.disabled_at ? (
            <button className="sk-button sk-outline" disabled={busy} onClick={() => void turn(false)}>
              {why ? "Let it in again" : "Turn on"}
            </button>
          ) : (
            !i.gateway && (
              <button className="sk-button sk-outline" onClick={() => go({ place: "connect", item: wayOf(i).id, env: i.environments?.[0] ?? null, folder: i.paths?.[0]?.slice(1) || null, who: i.id })}>
                How to use it
              </button>
            )
          )}
          {!!i.pinned_keys && (
            <button className="sk-button sk-outline" onClick={() => setReplacing(true)}>
              Replace its cluster's keys
            </button>
          )}
          {!i.disabled_at && (
            <button className="sk-button" disabled={busy} onClick={() => void turn(true)}>
              Turn off
            </button>
          )}
          <button className="sk-button" data-danger onClick={() => void remove()}>
            Delete
          </button>
        </div>
      )}
    </>
  );
}

const jwks = signs.pod.fields.find((f) => f.id === "jwks")!;
function NewKeys({ i, project, close }: { i: Identity; project: string; close: () => void }) {
  const api = useApi(project);
  const [v, set] = useState("");
  const [wrong, setWrong] = useState<string>();
  const send = async () => {
    const no = v.trim() ? wrongOf(jwks, v.trim()) : "Has to be filled in";
    if (no) return setWrong(no);
    try {
      await toDo(`Replace the keys of ${i.name}`, () => api.setIdentityKeys(i.id, v.trim()));
      showNotice({ text: "Its keys are replaced" });
      close();
    } catch (e) {
      setWrong(`Couldn't replace them: ${e instanceof Error ? e.message : String(e)}`);
    }
  };
  return (
    <form
      className="sk-letting"
      onSubmit={(e) => {
        e.preventDefault();
        void send();
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        close();
      }}
    >
      <Input field={{ ...jwks, label: "New public keys", hint: "kubectl get --raw /openid/v1/jwks" }} value={v} set={(x) => (set(x), setWrong(undefined))} shown={wrong} auto />
      <div className="sk-letting-end">
        <button className="ls-button">Replace them</button>
        <button type="button" className="ls-button" data-quiet onClick={close}>
          Cancel
        </button>
      </div>
    </form>
  );
}

const states: Record<MachineChain["state"], (m: MachineChain) => string> = {
  waiting: (m) => `Its key wasn't used yet${m.expires_at ? `, it ends ${untilMs(m.expires_at)}` : ""}`,
  live: (m) => `Signed in${m.refreshed_at ? `, last ${agoMs(m.refreshed_at)}` : ""}`,
  ended: (m) => `Not seen since ${when(m.refreshed_at ?? m.created_at)}. It needs a new key`,
  revoked: (m) => `Signed out ${when(m.revoked_at ?? m.created_at)}${m.revoked_why ? `, ${m.revoked_why}` : ""}`,
};
/** The servers that came in with a key of their own. */
function Servers({ i, room }: { i: Identity; room: Room }) {
  const api = useApi(room.project.id);
  const path = `${pathOf(room.project.id)}/identities/${encodeURIComponent(i.id)}/machines`;
  const all = useKnown<MachineChain[]>(path, { every: 30_000, read: () => read(path) });
  const over = all.value?.filter((m) => m.state === "ended" || m.state === "revoked").length ?? 0;
  const out = async (m: MachineChain) => {
    if (!(await confirmAction(`Sign this server out? It stops getting values at once, and needs a new key to come back.`, { action: "Sign it out", danger: false }))) return;
    await toDo(`Sign a server of ${i.name} out`, () => api.revokeMachine(i.id, m.chain)).catch((e) => noticeFailed("Couldn't sign it out", e));
    void all.again();
  };
  const forget = async () => {
    await api.pruneMachines(i.id).catch((e) => noticeFailed("Couldn't remove them", e));
    void all.again();
  };
  if (!all.value) return all.error ? <Unread what="its servers" error={all.error} again={all.again} /> : null;
  return (
    <>
      <Lines>
        {all.value.map((m) => (
          <Line key={m.chain}>
            <span className="ls-dot" data-off={m.state === "live" ? undefined : ""} />
            <span data-wide title={m.chain}>
              {states[m.state](m)}
            </span>
            <span className="ls-gap" />
            <span className="ls-less">Added {when(m.created_at)}</span>
            {(m.state === "live" || m.state === "waiting") && (
              <button className="ls-button" data-quiet onClick={() => void out(m)}>
                Sign out
              </button>
            )}
          </Line>
        ))}
      </Lines>
      {!i.disabled_at && <ServerKey of={i} at={room} made={() => void all.again()} />}
      {over > 0 && (
        <button className="ls-add" onClick={() => void forget()}>
          <X />
          Remove {over === 1 ? "the one that's gone" : `the ${over} that are gone`}
        </button>
      )}
    </>
  );
}

function Key({ t, room, again }: { t: Token; room: Room; again: () => Promise<void> }) {
  const api = useApi(room.project.id);
  const { go, leave } = usePageAddress();
  const who = useWho();
  const remove = async () => {
    if (!(await confirmAction(`Delete ${t.name}? Whatever uses this key stops working at once.`, { action: "Delete", danger: true }))) return;
    try {
      await toDo(`Delete ${t.name}`, () => api.revokeToken(t.id));
      go({ item: null }, true);
      showNotice({ text: `${t.name} is deleted` });
    } catch (e) {
      noticeFailed("Couldn't delete it", e);
    }
    void again();
  };
  return (
    <>
      <div className="sk-facts">
        <Reaches paths={t.paths} only={t.only_keys} actions={t.actions} from={t.allowed_ips} />
        <Fact name="Works until">
          <b>{t.expires_at ? when(t.expires_at) : "It's deleted"}</b>
        </Fact>
        <Fact name="Made by">
          <b>
            {first(who(t.created_by))}, {when(t.created_at)}
          </b>
        </Fact>
      </div>
      <div className="sk-actions">
        <button className="sk-button sk-outline" onClick={() => leave(`/dashboard/access/tokens/${t.id}`)}>
          Change it
        </button>
        <button className="sk-button" data-danger onClick={() => void remove()}>
          Delete
        </button>
      </div>
    </>
  );
}
