import { useState, type ReactNode } from "react";
import { ArrowRight } from "lucide-react";
import { Switch } from "@/components/agents/ui/switch";
import { confirmAction } from "@/components/confirm-dialog";
import { ShellDialog } from "@/components/lazy-dialogs";
import { useKnown } from "@/lib/known";
import { MEMORY_STEPS, redisApi, type RedisInfo } from "@/lib/redis-api";
import { workspace } from "@/lib/workspace-store";
import { usePageAddress } from "../address";
import { OpenCard, useOpenCard } from "../open";
import { PlaceTools } from "../named";
import { AskAdmins } from "../people";
import { reworded } from "../doing";
import { Protecting } from "../protecting";
import { CopyButton } from "../copy";
import { span } from "../postgres/words";
import { AddButton, Choice, DeleteForGood, Line, Lines, Meter, Pick, Setting, SettingsPage, TextField, Tick, Ticks, useKept } from "../settings";
import { Button } from "../states";
import { dateAt, lasted } from "../trace";
import { AppsThatCan, KeysThatCan, useReach, WhoCan } from "../who-can";
import { BranchMenu } from "./branch-menu";
import { accessOf, addressOf, awake, markOf, newPassword, useRedis, type Settings as Change } from "./data";
import { bytes, counted, dropOf, drops, limitOf, policyOf } from "./words";

type Kept = ReturnType<typeof useKept>;
const MB = 1024 ** 2;
const sleeps = [[60, "1 minute"], [300, "5 minutes"], [900, "15 minutes"], [3600, "1 hour"], [0, "Never"]] as const;
const keeps = [[0, "Not at all"], [3600, "1 hour"], [86_400, "1 day"], [7 * 86_400, "7 days"], [30 * 86_400, "30 days"]] as const;
/** One set from the CLI isn't among the choices, and is one of them here. */
const withOne = <T extends string>(all: readonly (readonly [number, T])[], now: number, say: (n: number) => string): readonly (readonly [number, string])[] => (all.some(([v]) => v === now) ? all : [...all, [now, say(now)] as const].sort((a, z) => a[0] - z[0]));

/**
 * Saves what's shown already, with the way back, unless what went with it (`gone`) can't be brought back.
 * `after`: what else is different once it's saved, or taken back.
 */
function useChange(kept: Kept, after?: () => Promise<void>) {
  const { db, change: save } = useRedis();
  const change = (to: Change) => save(to).then(after);
  return (to: Change, say: string, gone = false) => {
    const was = Object.fromEntries(Object.keys(to).map((k) => [k, db[k as keyof Change]])) as Change;
    // Where it isn't saved, reading it again shows what was there.
    void kept.save(() => change(to), { say, ...(!gone && { undo: () => change(was) }) });
  };
}

export function Settings() {
  const kept = useKept();
  const { card, close, remove, usedBy } = useOpenCard();
  const { db, root, all, can, pick, again } = useRedis();
  const own = db.id === root.id;
  const branches = all.filter((d) => d.parent_id === db.id).length;
  return (
    <>
      {all.length > 1 && <PlaceTools of={<BranchMenu />} />}
      <SettingsPage
        kept={kept}
        sections={[
          { id: "memory", title: "Memory", children: <Memory kept={kept} /> },
          { id: "storage", title: "Storage", children: <Storage kept={kept} /> },
          { id: "sleep", title: "Sleep", children: <Sleep kept={kept} /> },
          {
            id: "who",
            title: "Who can use it",
            children: (
              <>
                <OfThis>
                  <Protected kept={kept} />
                  <WhoCan name="Get its password" />
                </OfThis>
                <AppsThatCan />
                <OfThis>
                  <KeysThatCan />
                </OfThis>
                {can.manage && <Password kept={kept} />}
              </>
            ),
          },
          { id: "replicas", title: "Read replicas", children: <Replicas kept={kept} /> },
          { id: "about", title: "About", children: <About kept={kept} /> },
          ...(can.manage
            ? [
                {
                  id: "delete",
                  title: "Delete",
                  last: true,
                  children: (
                    <DeleteForGood
                      key={db.id}
                      name={db.name}
                      what={own ? "database" : "branch"}
                      says={`Its keys and its history go with it.${branches ? ` ${branches === 1 ? "Its branch stays" : `Its ${branches} branches stay`}.` : ""}${own && usedBy.length ? ` ${new Intl.ListFormat("en-US").format(usedBy.map((u) => u.name))} ${usedBy.length === 1 ? "connects" : "connect"} to it, and can't any more.` : ""}`}
                      done={async () => {
                        await redisApi.remove(db.id);
                        if (!own) {
                          pick(root);
                          return again();
                        }
                        close();
                        // Its card stands for nothing now. The canvas takes it off its own way where this person may.
                        if (remove) remove();
                        else workspace.forget("redis", card.ref);
                      }}
                    />
                  ),
                },
              ]
            : []),
        ]}
      />
    </>
  );
}

/** A branch is protected or open by itself, so who can is asked about the one that's picked, not the card's. */
function OfThis({ children }: { children: ReactNode }) {
  const open = useOpenCard();
  const { db } = useRedis();
  return <OpenCard.Provider value={{ ...open, card: { ...open.card, ref: db.id } }}>{children}</OpenCard.Provider>;
}

/** Why nothing here can be changed, and who can. */
function ReadOnly() {
  const { db } = useRedis();
  return (
    <Setting
      hint={
        <>
          {db.protected ? "It's protected, so only admins can change these. " : "Your role can look at these, not change them. "}
          <AskAdmins environment={markOf(db)} />
        </>
      }
    />
  );
}

function Memory({ kept }: { kept: Kept }) {
  const { db, can } = useRedis();
  const change = useChange(kept);
  const used = awake(db) ? (db.status.used_memory ?? 0) : null;
  const { drop, only } = dropOf(db.eviction_policy);
  const steps = [...new Set([...MEMORY_STEPS, db.max_memory_mb])].sort((a, z) => a - z).map((mb) => [mb, limitOf(mb)] as const);
  const says = drops.find(([d]) => d === drop)![1];
  return (
    <>
      {!can.change && <ReadOnly />}
      <Setting
        name="Limit"
        hint={`${used === null ? "" : `${bytes(used)} in use. `}You pay for what's in use, not for the limit.`}
        control={
          can.change ? (
            <Pick
              label="Memory limit"
              value={db.max_memory_mb}
              options={steps}
              onChange={async (mb) => {
                // What it holds already doesn't fit any more.
                if (used !== null && used > mb * MB && !(await confirmAction(`Give ${db.name} only ${limitOf(mb)}? It holds ${bytes(used)} now. ${drop === "no" ? "Writes are refused until enough of it is deleted or expires." : "Keys are dropped until it fits."}`, { action: "Make it smaller", keep: "Leave it", danger: true }))) return;
                change({ max_memory_mb: mb }, `${db.name} may use ${limitOf(mb)}`);
              }}
            />
          ) : (
            <span className="rd-does">{limitOf(db.max_memory_mb)}</span>
          )
        }
      >
        {used !== null && <Meter part={used / (db.max_memory_mb * MB)} />}
      </Setting>
      {/* Whoever starts dropping keys starts with those that expire anyway. */}
      <Setting
        name="When it's full"
        control={can.change ? <Pick label="When memory is full" value={drop} options={drops} onChange={(d) => change({ eviction_policy: policyOf(d, only || drop === "no") }, `When it's full: ${drops.find(([v]) => v === d)![1].toLowerCase()}`)} /> : <span className="rd-does">{says}</span>}
      />
      {drop !== "no" && drop !== "ttl" && (
        <Setting
          name="Drop only keys that expire"
          hint={only ? "Once none of them is left, writes are refused." : "Any key may be dropped now, also one that never expires."}
          control={<Switch checked={only} disabled={!can.change} onCheckedChange={(v) => change({ eviction_policy: policyOf(drop, v) }, v ? "Only keys that expire are dropped" : "Any key may be dropped")} aria-label="Drop only keys that expire" />}
        />
      )}
    </>
  );
}

function Storage({ kept }: { kept: Kept }) {
  const { db, can } = useRedis();
  const { go } = usePageAddress();
  const change = useChange(kept);
  const sync = db.durability === "sync";
  const options = withOne(keeps, db.history_retention_s, span);
  return (
    <>
      <Setting
        name="A write is answered"
        hint={sync ? "No write that was answered is lost. Each one takes a little longer." : "Within about a second it's stored too. A crash before that loses it."}
        control={
          can.change ? (
            <Choice
              label="When a write is answered"
              value={sync ? "sync" : "async"}
              options={[
                ["async", "Right away"],
                ["sync", "Once it's stored"],
              ]}
              onChange={(v) => change({ durability: v }, v === "sync" ? "Writes are answered once they're stored" : "Writes are answered right away")}
            />
          ) : (
            <span className="rd-does">{sync ? "Once it's stored" : "Right away"}</span>
          )
        }
      />
      <Setting
        name="How far back you can go"
        hint="It can be brought back to any second in it, or opened as it was then."
        control={
          can.change ? (
            <Pick
              label="How far back it goes"
              value={db.history_retention_s}
              options={options}
              onChange={async (s) => {
                const shorter = s < db.history_retention_s;
                if (shorter && !(await confirmAction(`${s ? `Go back only ${span(s)}` : "Keep no history"}? What's older is gone, and doesn't come back when it's longer again.`, { action: "Make it shorter", danger: true }))) return;
                change({ history_retention_s: s }, s ? `It goes back ${span(s)}` : "No history is kept", shorter);
              }}
            />
          ) : (
            <span className="rd-does">{options.find(([v]) => v === db.history_retention_s)![1]}</span>
          )
        }
      >
        <button className="ls-add" onClick={() => go({ place: "past" })}>
          <ArrowRight />
          Go back in time
        </button>
      </Setting>
    </>
  );
}

function Sleep({ kept }: { kept: Kept }) {
  const { db, can } = useRedis();
  const change = useChange(kept);
  const options = withOne(sleeps, db.idle_timeout_s, lasted);
  return (
    <Setting
      name="Falls asleep after"
      hint={db.idle_timeout_s ? "Without a connection. Asleep, only what it stores costs anything." : "It's awake, and paid for, all the time."}
      control={
        can.change ? (
          <Pick label="Falls asleep after" value={db.idle_timeout_s} options={options} onChange={(s) => change({ idle_timeout_s: s }, s ? `It falls asleep after ${options.find(([v]) => v === s)![1]}` : "It never sleeps")} />
        ) : (
          <span className="rd-does">{options.find(([v]) => v === db.idle_timeout_s)![1]}</span>
        )
      }
    />
  );
}

/** Whether developers work with it as they do with what isn't production. */
function Protected({ kept }: { kept: Kept }) {
  const { db, can } = useRedis();
  const [asking, ask] = useState(false);
  // The people below and the keys: one answer, and another one once this is changed or taken back.
  const { again } = useReach("reveal");
  const change = useChange(kept, again);
  if (db.parent_id && !db.protected) return <Setting name="Protected" hint="A branch never is. Developers get its password and change it, also when what it's a copy of is protected." />;
  return (
    <>
      <Setting
        name="Protected"
        hint={db.protected ? "Only admins get its password and change it." : "Developers get its password and change it too."}
        control={
          <Switch
            checked={db.protected}
            disabled={!can.manage}
            aria-label="Protected"
            onCheckedChange={async (v) => {
              if (v) return ask(true);
              if (await confirmAction(`Open ${db.name} to developers? They get its password and can change it.${db.parent_id ? " A branch can't be protected again." : ""}`, { action: "Open it", danger: false })) change({ protected: false }, `Developers can change ${db.name} now`, !!db.parent_id);
            }}
          />
        }
      />
      <ProtectingIt key={db.id} open={asking} close={() => ask(false)} kept={kept} again={again} />
    </>
  );
}

/** Protecting it takes nothing back that was handed out before: said, with the way to end it beside it. */
function ProtectingIt({ open, close, kept, again }: { open: boolean; close: () => void; kept: Kept; again: () => Promise<void> }) {
  const { db, change } = useRedis();
  const [renew, setRenew] = useState(false);
  const [cut, setCut] = useState(false);
  const protect = () => {
    void kept.save(
      async () => {
        await change({ protected: true });
        // After it, so nobody who may not have it any more can look the new one up.
        if (renew) await newPassword(db.id, cut).catch((e: Error) => Promise.reject(reworded(e, `It's protected. ${e.message}`)));
        await again();
      },
      renew ? { say: `Only admins get its password and change ${db.name} now. The password is new, and Connect has it` } : { say: `Only admins get its password and change ${db.name} now`, undo: () => change({ protected: false }).then(again) },
    );
  };
  return (
    <Protecting of={{ kind: "redis", ref: db.id, name: db.name }} open={open} close={close} onExited={() => (setRenew(false), setCut(false))} protect={protect} else="Whoever has its password can still get in until you make a new one.">
      <Ticks>
        <Tick name="New password" on={renew} set={setRenew}>
          <NeedsNew cut={cut} />
        </Tick>
        {renew && <CutTick on={cut} set={setCut} />}
      </Ticks>
    </Protecting>
  );
}

/** What a new password means for whoever is connected, or wants to be. */
function NeedsNew({ cut }: { cut: boolean }) {
  const { usedBy } = useOpenCard();
  return `${cut ? "New connections" : "Open connections stay open. New ones"} need the new password${usedBy.length ? `, also for ${new Intl.ListFormat("en-US").format(usedBy.map((u) => u.name))}` : ""}.`;
}
function CutTick({ on, set }: { on: boolean; set: (on: boolean) => void }) {
  const { db } = useRedis();
  return (
    <Tick name="Close open connections" on={on} set={set}>
      {`Everyone who's connected with today's password is cut off, and needs the new one to get back in.${db.replicas.length ? " Connections to its read replicas stay open." : ""}`}
    </Tick>
  );
}

function Password({ kept }: { kept: Kept }) {
  const { db } = useRedis();
  const [asking, ask] = useState(false);
  const [cut, setCut] = useState(false);
  const [busy, set] = useState(false);
  const renew = async () => {
    ask(false);
    set(true);
    await kept.save(() => newPassword(db.id, cut), { say: "It has a new password. Connect has it" });
    set(false);
  };
  return (
    <>
      <Setting
        id="password"
        name="Password"
        hint="Everyone who connects uses the same one."
        control={
          <button className="ls-button" disabled={busy} onClick={() => ask(true)}>
            New password
          </button>
        }
      />
      <ShellDialog
        open={asking}
        onClose={() => ask(false)}
        onExited={() => setCut(false)}
        title={`New password for ${db.name}?`}
        lead={<NeedsNew cut={cut} />}
        className="w-[min(440px,100%)]"
        footer={
          <>
            <Button autoFocus onClick={() => ask(false)}>
              Cancel
            </Button>
            <Button data-main onClick={() => void renew()}>
              New password
            </Button>
          </>
        }
      >
        <Ticks>
          <CutTick on={cut} set={setCut} />
        </Ticks>
      </ShellDialog>
    </>
  );
}

/** Each follows it, holds all of it, and answers reads at an address of its own. */
function Replicas({ kept }: { kept: Kept }) {
  const { db, can, again } = useRedis();
  const [busy, set] = useState(false);
  const does = async (what: () => Promise<unknown>, say: string) => {
    set(true);
    await kept.save(() => what().then(again), { say });
    set(false);
  };
  return (
    <Setting hint={db.replicas.length ? undefined : "A replica takes reads off the database. It has its own address and uses as much memory again."}>
      {db.replicas.length > 0 && (
        <Lines>
          {db.replicas.map((r) => {
            const s = r.status;
            const how = s?.state !== "active" ? "Asleep" : s.lag_bytes === null || s.lag_bytes === undefined ? "Awake" : s.lag_bytes ? `${bytes(s.lag_bytes)} behind` : "Up to date";
            return (
              <Line
                key={r.id}
                label="Remove this replica"
                remove={
                  can.manage && !busy
                    ? async () => {
                        if (await confirmAction(`Remove this replica? ${addressOf(r)} stops answering, and what's connected to it is cut off.`, { action: "Remove", danger: true })) await does(() => redisApi.deleteReplica(r.id), "Replica removed");
                      }
                    : undefined
                }
              >
                <b data-wide>{addressOf(r)}</b>
                {can.contents && <CopyButton plain secret={() => accessOf(db.id, r.id).then((a) => a.url)} label="Copy URL" />}
                <span className="ls-gap" />
                {s?.state === "active" && (
                  <>
                    <span className="ls-less">{counted(s.connections ?? 0, "connection")}</span>
                    <span className="ls-less">{bytes(s.used_memory ?? 0)}</span>
                  </>
                )}
                <span>{how}</span>
              </Line>
            );
          })}
        </Lines>
      )}
      {can.change && <AddButton onClick={() => !busy && void does(() => redisApi.addReplica(db.id), "Replica added")}>{busy ? "One moment" : "Add a replica"}</AddButton>}
    </Setting>
  );
}

function About({ kept }: { kept: Kept }) {
  const { db, all, can } = useRedis();
  const change = useChange(kept);
  const { value: info } = useKnown<RedisInfo>("/v1/redis", { read: redisApi.info });
  const from = all.find((d) => d.id === db.parent_id);
  return (
    <>
      {can.change && (
        <Setting name="Name" control={<TextField name="Name" value={db.name} wrong={(v) => (/^[A-Za-z0-9_-]{1,63}$/.test(v) ? undefined : "Letters, numbers, - and _, at most 63.")} save={(name) => change({ name }, `It's called ${name} now`)} />} />
      )}
      <Setting>
        <Lines>
          {info && (
            <Line>
              <span>Works as</span>
              <span className="ls-gap" />
              <b>Valkey {info.valkey_version}</b>
            </Line>
          )}
          <Line>
            <span>Made</span>
            <span className="ls-gap" />
            <b>
              {dateAt(db.created_at)}
              {from && `, from ${from.name}`}
            </b>
          </Line>
          <Line>
            <span>Id</span>
            <span className="ls-gap" />
            <CopyButton className="ls-copy" text={db.id} label={db.id} />
          </Line>
        </Lines>
      </Setting>
    </>
  );
}
