import { useId, useState, type ReactNode } from "react";
import { Archive, Bot, Folder, KeyRound, Link2, RefreshCw, Server, Snowflake, User } from "lucide-react";
import { Connecting } from "@/components/loading";
import { useKnown } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { usePeople } from "@/components/secrets/people";
import type { Lease, Link, Reach } from "@/lib/secrets-api";
import { agoMs } from "@/lib/time";
import { Pick } from "../settings";
import { Fold, Origin, Unread } from "../values";
import { useApi } from "./data";
import type { Room } from "./one";
import { useWho } from "./who";
import { confirmAction } from "@/components/confirm-dialog";
import { listed, many, when } from "./words";

/** Until when, short: "in 40 min", else its day. */
const till = (ms: number) => {
  const min = Math.round((ms - Date.now()) / 60_000);
  return min < 1 ? "ends now" : min < 60 ? `ends in ${min} min` : min < 24 * 60 ? `ends in ${Math.round(min / 60)}h` : `ends ${when(ms)}`;
};
/** A name where a line starts with it. */
const first = (name: string) => (name === "you" ? "You" : name);
const used = (at: number | null) => (at ? `used ${agoMs(at)}` : "never used");
/** Where a sync writes, by the first thing its kind names. */
const target = (t: unknown) => Object.values((t ?? {}) as object).find((v): v is string => typeof v === "string" && v.length < 80) ?? "";

type Row = { id: string; name: string; says: string; mark: ReactNode; bad?: boolean; off?: boolean; act?: [string, () => void] };

/** Whoever and whatever can get its value, and who still knows it. Names only, and an admin's: the server says it to nobody else. */
export function Reaches({ room, since, change }: { room: Room; /** When an environment's value became what it is now, as far as that's known. */ since: (env: string) => number | undefined; /** The way to make it a new one, where there's one. */ change: (env: string) => [string, () => void] | undefined }) {
  const set = room.of.envs.filter((e) => room.s.cells[e.slug]);
  const [env, setEnv] = useState((set.find((e) => e.protected) ?? set.at(-1))?.slug ?? "");
  if (!set.length) return null;
  return (
    <Fold title="Who can see it">
      {set.length > 1 && (
        <div className="sk-where">
          <Pick plain label="Environment" value={env} options={set.map((e) => [e.slug, `In ${e.name}`] as const)} onChange={setEnv} />
        </div>
      )}
      <Inside key={env} room={room} env={env} since={since(env)} change={change(env)} />
    </Fold>
  );
}

function Inside({ room, env, since, change }: { room: Room; env: string; since?: number; change?: [string, () => void] }) {
  const { of, project, s } = room;
  const api = useApi(project.id);
  const who = useWho();
  const path = `/v1/secrets/projects/${encodeURIComponent(project.id)}/environments/${encodeURIComponent(env)}/reach?of=${s.id}`;
  const heard = useKnown<Reach>(path, { read: () => api.reach(env, s.path, s.key) });
  const [all, setAll] = useState(false);
  const [cutting, setCutting] = useState(false);
  const mayEnd = useMayEnd(room);
  const link = s.cells[env]?.link;
  const r = heard.value;
  if (!r) return heard.error ? <Unread what="who can see it" error={heard.error} again={heard.again} /> : <Connecting shape="lines" label="Reading who can see it" />;

  const act = (run: Promise<unknown>, done: string, failed: string) => void run.then(() => (showNotice({ text: done }), heard.again(), of.changed()), (e) => noticeFailed(failed, e));
  const rows: Row[] = [
    ...r.knew.map((k): Row => {
      // What was changed since then is no use to them.
      const old = !!since && since > k.last_at;
      const saw = `${k.why === "left" ? "Left the project" : k.why === "role" ? "May not see it now" : "Account is gone"}, ${k.via === "backup" ? "took a backup" : old ? "saw an older value" : "saw it"} ${agoMs(k.last_at)}`;
      return { id: "knew" + k.user, name: who(k.user), says: old ? saw : `${saw}. They may still know it`, mark: <User />, bad: !old, act: old ? undefined : change };
    }),
    ...r.services.map((x): Row => ({ id: x.service + x.environment, name: x.name, says: x.last_deployed_at ? `Service, deployed ${agoMs(x.last_deployed_at)}` : "Service, not running", mark: <Origin kind="service" size={16} /> })),
    ...r.people.map((p): Row => ({ id: p.user, name: who(p.user), says: p.admin ? "Admin of roll" : p.role.replace(/^./, (c) => c.toUpperCase()), mark: <User /> })),
    ...r.clients.map((h): Row => ({ id: h.id, name: h.name, says: `App of ${who(h.created_by)}, ${used(h.last_used_at)}`, mark: <Bot /> })),
    ...r.tokens.map((h): Row => ({ id: h.id, name: h.name, says: `Token, ${used(h.last_used_at)}`, mark: <KeyRound /> })),
    ...r.identities.map((h): Row => ({ id: h.id, name: h.name, says: h.disabled_at ? "Machine, turned off" : `Machine, ${used(h.last_used_at)}`, mark: <Server />, off: !!h.disabled_at })),
    ...r.sandboxes.map((x): Row => ({ id: x.id, name: x.name, says: `Sandbox, copied by ${who(x.by)}`, mark: <Bot /> })),
    ...r.syncs.map((x): Row => ({ id: x.id, name: target(x.target) || x.kind, says: `Synced to ${x.kind}${x.paused_at ? ", paused" : ""}`, mark: <RefreshCw />, off: !!x.paused_at })),
    ...r.leases.map((l): Row => ({ id: l.id, name: who(l.consumer), says: `A login of its own, ${till(l.expires_at)}`, mark: <KeyRound />, act: lasts(link) || !mayEnd(l.consumer) ? undefined : ["End", () => void askEnd(who(l.consumer), s.key, link).then((yes) => yes && act(api.revokeLease(l.id), ended(link), "Couldn't end it"))] })),
    ...r.shares.map((x): Row => ({ id: x.id, name: x.note || "A link", says: `Shared by ${who(x.created_by)}, ${till(x.expires_at)}`, mark: <Link2 />, act: ["Take back", () => void confirmAction(`Take back ${x.note ? `“${x.note}”` : "the link"}? Whoever has it can't open ${s.key} any more, and it can't be brought back.`, { action: "Take it back", danger: true }).then((yes) => yes && act(api.revokeShare(x.id), "The link doesn't open any more", "Couldn't take it back"))] })),
    ...r.projects.map((p): Row => ({ id: p, name: p, says: "Another project that uses this folder", mark: <Folder /> })),
    ...r.imported_by.map((f): Row => ({ id: "import" + f, name: f, says: "Uses this folder", mark: <Folder /> })),
    ...r.backups.map((b): Row => ({ id: "backup" + b.bucket, name: b.bucket, says: `Backups${b.paused_at || b.stopped ? ", paused" : ""}`, mark: <Archive />, off: !!b.paused_at || b.stopped })),
  ];
  const shown = all ? rows : rows.slice(0, 7);
  // Those of them who are on this project are in the list already.
  const others = (r.admins ?? 0) - r.people.filter((p) => p.admin).length;
  return (
    <>
      {r.frozen && (
        <div className="sk-box sk-frozen">
          <Snowflake />
          <p>
            Only admins can read this folder. {who(r.frozen.by)} stopped the rest {agoMs(r.frozen.at)}: {r.frozen.why}
          </p>
          <button className="sk-button sk-outline" onClick={() => act(api.unfreeze(env, s.path), "It can be read again", "Couldn't let them back")}>
            Let them back
          </button>
        </div>
      )}
      <ul className="sk-who">
        {shown.map((x) => (
          <li key={x.id} data-off={x.off || undefined}>
            {x.mark}
            <span>
              <b title={x.name}>{first(x.name)}</b>
              <small data-bad={x.bad || undefined}>{x.says}</small>
            </span>
            {x.act && (
              <button className="sk-button sk-outline" onClick={x.act[1]}>
                {x.act[0]}
              </button>
            )}
          </li>
        ))}
        {!rows.length && <li>Nobody</li>}
      </ul>
      {(rows.length > shown.length || all) && (
        <button className="sk-button sk-more" aria-expanded={all} onClick={() => setAll(!all)}>
          {all ? "Show less" : `${rows.length - shown.length} more`}
        </button>
      )}
      {others > 0 && <p className="sk-note">And {many(others, "admin")} who {others === 1 ? "runs" : "run"} this server.</p>}
      {r.untrusted && <p className="sk-note">Checks and previews can read it too, also with code nobody approved.</p>}
      {cutting ? (
        <CutOff room={room} env={env} r={r} close={() => setCutting(false)} done={() => void heard.again()} />
      ) : (
        <button className="sk-button sk-more" data-danger onClick={() => setCutting(true)}>
          Cut off tokens, machines and links
        </button>
      )}
    </>
  );
}

/** What stops at once when a value got out. It says what goes before it does it. */
function CutOff({ room, env, r, close, done }: { room: Room; env: string; r: Reach; close: () => void; done: () => void }) {
  const { of, project, s } = room;
  const api = useApi(project.id);
  const [why, setWhy] = useState("");
  const [freeze, setFreeze] = useState(false);
  const [busy, setBusy] = useState(false);
  const says = useId();
  const count = (n: number, one: string, more?: string) => (n ? many(n, one, more) : "");
  const goes = [
    count([...r.tokens, ...r.clients].filter((h) => !h.skipped).length, "token"),
    count(r.identities.filter((h) => !h.disabled_at).length, "machine"),
    count(r.leases.length, "login"),
    count(r.placeholders?.length ?? 0, "sandbox stand-in"),
    count(r.shares.length, "shared link"),
    count(r.projects.length, "other project"),
    count(r.syncs.filter((x) => !x.paused_at).length, "sync"),
    count(r.backups.filter((b) => !b.paused_at).length, "backup schedule"),
  ].filter(Boolean);
  const stays = [...r.tokens, ...r.clients].filter((h) => h.skipped).map((h) => h.name);
  const run = async () => {
    if (!why.trim() || busy) return;
    setBusy(true);
    try {
      const cut = await api.cutOff(env, s.path, s.key, { why: why.trim(), freeze });
      if (cut.failed.length) showNotice({ text: "Not everything was cut off. Do it again for the rest", error: true });
      else showNotice({ text: `Cut off. Now change ${s.key}: whoever saw it still knows it` });
      close();
    } catch (e) {
      noticeFailed("Couldn't cut them off", e);
    }
    setBusy(false);
    done();
    of.changed();
  };
  return (
    <form
      className="sk-box"
      aria-describedby={says}
      onSubmit={(e) => {
        e.preventDefault();
        void run();
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        close();
      }}
    >
      <p id={says}>
        {goes.length ? `Stops ${listed(goes)}. That can't be undone.` : "No token, machine or link reaches it now."} People keep what their role lets them see.
        {stays.length > 0 && ` ${listed(stays)} ${stays.length === 1 ? "stays: it reaches" : "stay: they reach"} other projects too.`}
        {r.unattributed_shares > 0 && ` ${many(r.unattributed_shares, "more shared link")} might hold it: roll can't tell.`}
      </p>
      <span className="sk-typed">
        <input autoFocus data-words aria-label="Why" value={why} maxLength={300} placeholder="Why, for the record" onChange={(e) => setWhy(e.target.value)} />
      </span>
      <label className="sk-check">
        <input type="checkbox" checked={freeze} onChange={(e) => setFreeze(e.target.checked)} />
        Also stop everyone but admins from reading {s.path === "/" ? "the top folder" : s.path.slice(1)}. Services that need it fail until you let them back.
      </label>
      <div className="sk-actions">
        <button type="button" className="sk-button" onClick={close}>
          Cancel
        </button>
        <button className="sk-button sk-outline" data-danger disabled={busy || !why.trim() || (!goes.length && !freeze)}>
          {busy ? "Cutting off…" : "Cut off now"}
        </button>
      </div>
    </form>
  );
}

/** Whose logins end when they were made to: another one has to be made instead. */
const fixed = new Set(["aws", "gcp", "azure", "kubernetes", "github_app", "pki", "ssh", "search"]);
/** Whose logins nobody can take back: they work until their time is up, whatever roll does. */
const lasts = (link: Link | null | undefined) => !!link && (["aws", "gcp", "azure", "ssh"].includes(link.kind) || (link.kind === "kubernetes" && !link.options?.role_rules));
/** What ending one does. A certificate is only refused by whoever reads its CA's list. */
const ended = (link: Link | null | undefined) => (link?.kind === "pki" ? "It's on the CA's list of revoked certificates" : "That login doesn't work any more");
/** What stops with it, said before. */
const askEnd = (who: string, key: string, link: Link | null | undefined) =>
  confirmAction(`End ${who === "you" ? "your" : `${who}'s`} ${link?.kind === "pki" ? "certificate" : "login"} of ${key}? ${link?.kind === "pki" ? "Whoever reads the CA's list refuses it from then on" : "What runs with it stops working at once"}, and it can't be brought back.`, { action: "End it", danger: true });
/** Whether somebody may end or keep a login: an admin any, everybody else their own. A token's may be theirs, so the server says. */
const useMayEnd = ({ can }: Room) => {
  const { me } = usePeople();
  return (consumer: string) => can.manage || consumer === me || !consumer.startsWith("usr_");
};

/** The logins of it that work now, where each reader gets one of its own. */
export function Working({ room }: { room: Room }) {
  const { of, project, s } = room;
  const api = useApi(project.id);
  const who = useWho();
  const path = `/v1/secrets/projects/${encodeURIComponent(project.id)}/leases`;
  const heard = useKnown<Lease[]>(path, { every: 30_000, read: () => api.leases() });
  const list = (heard.value ?? []).filter((l) => l.key === s.key && l.path === s.path && !l.revoked_at && l.expires_at > Date.now());
  const mayEnd = useMayEnd(room);
  const longer = (l: Lease) =>
    toDo(`Let ${who(l.consumer)}'s login of ${s.key} work longer`, () => api.renewLease(l.id))
      .then((now) => showNotice({ text: `It ${till(now.expires_at)} now` }), (e) => noticeFailed("Couldn't make it last longer", e))
      .finally(() => void heard.again());
  if (!list.length) return null;
  return (
    <section>
      <h3>Working now</h3>
      <ul className="sk-who">
        {list.map((l) => (
          <li key={l.id}>
            <span>
              <b title={l.consumer}>{first(who(l.consumer))}</b>
              <small>
                {of.envs.find((e) => e.slug === l.environment)?.name ?? l.environment}, {till(l.expires_at)}
                {lasts(l.link) && ", can't be ended sooner"}
              </small>
            </span>
            {of.opens(l.environment) && !lasts(l.link) && mayEnd(l.consumer) && (
              <>
                {l.kind === "dynamic" && !fixed.has(l.link?.kind ?? "") && (
                  <button className="sk-button" title={`Lets it work longer, up to 30 days after it was made`} onClick={() => void longer(l)}>
                    Longer
                  </button>
                )}
                <button className="sk-button sk-outline" onClick={() => void askEnd(who(l.consumer), s.key, l.link).then((yes) => void (yes && api.revokeLease(l.id).then(() => (showNotice({ text: ended(l.link) }), heard.again()), (e) => noticeFailed("Couldn't end it", e))))}>
                  End
                </button>
              </>
            )}
          </li>
        ))}
      </ul>
    </section>
  );
}
