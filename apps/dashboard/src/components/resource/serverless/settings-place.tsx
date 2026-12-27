import { useState, type ReactNode } from "react";
import { ArrowRight } from "lucide-react";
import { Switch } from "@/components/agents/ui/switch";
import { confirmAction } from "@/components/confirm-dialog";
import type { ServerlessChange } from "@/lib/serverless-api";
import { useKnown } from "@/lib/known";
import { loadWorkspace, workspace } from "@/lib/workspace-store";
import { usePageAddress } from "../address";
import { CopyButton } from "../copy";
import { PlaceTools } from "../named";
import { OpenCard, useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { Protecting } from "../protecting";
import { AddButton, DeleteForGood, Line, Lines, Pick, Setting, SettingsPage, TextField, useKept } from "../settings";
import { Heard } from "../states";
import { dateAt } from "../trace";
import { AppsThatCan, KeysThatCan, useReach, WhoCan } from "../who-can";
import { BranchMenu } from "./branch-menu";
import { markOf, offerBack, pathOf, useInfo, usePage } from "./data";
import { ACCESS, Making, Once, useMade } from "./logins";
import type { Login } from "./product";
import { days } from "./sql";

type Kept = ReturnType<typeof useKept>;
const lists = new Intl.ListFormat("en-US");
const keeps = [0, 1, 3, 7, 14, 30];

/** Saves what's shown already, with the way back, unless what went with it (`gone`) can't be brought back. `after`: what else is different then. */
function useChange(kept: Kept, after?: () => Promise<void>) {
  const { db, change: save } = usePage();
  const change = (to: ServerlessChange) => save(to).then(after);
  return (to: ServerlessChange, say: string, gone = false) => {
    const was = Object.fromEntries(Object.keys(to).map((k) => [k, db[k as keyof ServerlessChange]])) as ServerlessChange;
    // Where it isn't saved, reading it again shows what was there.
    void kept.save(() => change(to), { say, ...(!gone && { undo: () => change(was) }) });
  };
}

export function Settings() {
  const kept = useKept();
  const { card, project, close, remove, usedBy } = useOpenCard();
  const { product, db, root, all, can, pick, again } = usePage();
  const { value: info } = useInfo(product);
  const own = db.id === root.id;
  const mine = product.own?.(db, kept);
  const branches = all.filter((d) => d.parent_id === db.id).length;
  return (
    <>
      {all.length > 1 && <PlaceTools of={<BranchMenu />} />}
      <SettingsPage
        kept={kept}
        sections={[
          { id: "history", title: "History", children: <History kept={kept} /> },
          { id: "logins", title: product.logins.one === "token" ? "Tokens" : "Users", children: <Logins key={db.id} kept={kept} /> },
          {
            id: "who",
            title: "Who can use it",
            children: (
              <>
                <OfThis>
                  <Protected kept={kept} />
                  <WhoCan name={`Open its rows and make a ${product.logins.one}`} />
                </OfThis>
                <AppsThatCan />
                <OfThis>
                  <KeysThatCan />
                </OfThis>
              </>
            ),
          },
          ...(mine ? [mine] : []),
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
                      back={info && days(info.limits.recover_days)}
                      says={`What connects to it can't any more.${branches ? ` ${branches === 1 ? "Its branch stays" : `Its ${branches} branches stay`}.` : ""}${own && usedBy.length ? ` ${lists.format(usedBy.map((u) => u.name))} ${usedBy.length === 1 ? "uses" : "use"} it.` : ""}`}
                      done={async () => {
                        await product.api.remove(db.id);
                        const spot = project.resources.find((r) => r.kind === product.kind && r.ref === card.ref);
                        // Its card was taken off with it, and goes where it was.
                        offerBack(product, db, own ? () => (spot ? workspace.place(project.id, product.kind, card.ref, spot.x, spot.y) : Promise.resolve()).then(loadWorkspace) : again);
                        if (!own) {
                          pick(root);
                          return again();
                        }
                        close();
                        // Its card stands for nothing now. The canvas takes it off its own way where this person may.
                        if (remove) remove();
                        else workspace.forget(product.kind, card.ref);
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
  const { db } = usePage();
  return <OpenCard.Provider value={{ ...open, card: { ...open.card, ref: db.id } }}>{children}</OpenCard.Provider>;
}

function History({ kept }: { kept: Kept }) {
  const { product, db, can } = usePage();
  const { value: info } = useInfo(product);
  const { go } = usePageAddress();
  const change = useChange(kept);
  const most = info?.limits.max_history_days ?? 30;
  // One set from the CLI isn't among the choices, and is one of them here.
  const options = [...new Set([...keeps.filter((n) => n <= most), db.history_days])].sort((a, z) => a - z).map((n) => [n, n ? days(n) : "Not at all"] as const);
  return (
    <>
      {!can.change && (
        <Setting
          hint={
            <>
              {db.protected ? "It's protected, so only admins can change this. " : "Your role can look at this, not change it. "}
              <AskAdmins environment={markOf(db)} />
            </>
          }
        />
      )}
      <Setting
        name="How far back you can go"
        hint="It can be brought back to any second in it, or opened as it was then. What it takes to keep that is part of what's stored."
        control={
          can.change ? (
            <Pick
              label="How far back it goes"
              value={db.history_days}
              options={options}
              onChange={async (n) => {
                const shorter = n < db.history_days;
                if (shorter && !(await confirmAction(`${n ? `Go back only ${days(n)}` : "Keep no history"}? What's older is gone, and doesn't come back when it's longer again.`, { action: "Make it shorter", danger: true }))) return;
                change({ history_days: n }, n ? `It goes back ${days(n)}` : "No history is kept", shorter);
              }}
            />
          ) : (
            <span className="rd-does">{options.find(([n]) => n === db.history_days)![1]}</span>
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

/** What signs in to it: each made for one app, so one can be taken away without the others. */
function Logins({ kept }: { kept: Kept }) {
  const { product, db, can } = usePage();
  const { one, secret, list, remove, removes, renew } = product.logins;
  const heard = useKnown<Login[]>(`${pathOf(product, db.id)}#logins`, { read: () => list(db.id) });
  const [making, make] = useState(false);
  const [made, keep, drop] = useMade(db);
  const [busy, set] = useState("");
  const shown = (login: Parameters<typeof keep>[0]) => {
    keep(login);
    make(false);
    void heard.again();
  };
  const does = async (id: string, what: () => Promise<unknown>, say: string) => {
    set(id);
    await kept.save(() => what().then(heard.again), { say });
    set("");
  };
  return (
    <Setting hint={`Give each app its own, so you can take one away and the others go on. roll shows a ${secret} once, when it's made.`}>
      {made && (
        <div className="rd-code sv-code sv-once">
          <Once key={made.secret} secret={made.secret} written={(s) => product.env(db, { user: made.user, secret: s })} close={drop} />
        </div>
      )}
      <Heard of={heard} what={`its ${one}s`}>
        {(all) =>
          all.length > 0 && (
            <Lines>
              {all.map((login) => (
                <Line
                  key={login.id}
                  label={`Remove ${login.name}`}
                  remove={
                    can.manage && !busy
                      ? async () => {
                          if (await confirmAction(`Remove the ${one} ${login.name}? ${removes(login)}`, { action: "Remove", danger: true })) await does(login.id, () => remove(db.id, login), `${login.name} is removed`);
                        }
                      : undefined
                  }
                >
                  <b>{login.name}</b>
                  <span className="ls-less">{login.about}</span>
                  <span className="ls-gap" />
                  <span>{ACCESS.find(([a]) => a === login.access)?.[1] ?? "As granted in SQL"}</span>
                  {renew && can.manage && (
                    <button
                      type="button"
                      className="ls-button"
                      disabled={!!busy}
                      onClick={async () => {
                        if (await confirmAction(`A new ${secret} for ${login.name}? The one it has stops working, and what is connected with it is cut off.`, { action: `New ${secret}`, danger: true })) await does(login.id, () => renew(db.id, login).then(keep), `${login.name} has a new ${secret}`);
                      }}
                    >
                      {busy === login.id ? "One moment" : `New ${secret}`}
                    </button>
                  )}
                </Line>
              ))}
            </Lines>
          )
        }
      </Heard>
      {!can.contents ? (
        <p className="rd-quiet">
          {`Only admins can make a ${one}. `}
          <AskAdmins environment={markOf(db)} />
        </p>
      ) : making ? (
        <Making db={db} made={shown} first="" />
      ) : (
        <AddButton onClick={() => make(true)}>{`Make a ${one}`}</AddButton>
      )}
    </Setting>
  );
}

/** Whether developers work with it as they do with what isn't production. */
function Protected({ kept }: { kept: Kept }) {
  const { product, db, can, change: save } = usePage();
  const [asking, ask] = useState(false);
  // The people below and the keys: one answer, and another one once this is changed or taken back.
  const { again } = useReach("reveal");
  const change = useChange(kept, again);
  return (
    <>
      <Setting
        name="Protected"
        hint={db.protected ? "Only admins open its rows and change it." : "Developers open its rows and change it too."}
        control={
          <Switch
            checked={db.protected}
            disabled={!can.manage}
            aria-label="Protected"
            onCheckedChange={async (v) => {
              if (v) return ask(true);
              if (await confirmAction(`Open ${db.name} to developers? They can open its rows and change it.`, { action: "Open it", danger: false })) change({ protected: false }, `Developers can change ${db.name} now`);
            }}
          />
        }
      />
      <Protecting
        key={db.id}
        of={{ kind: product.kind, ref: db.id, name: db.name }}
        open={asking}
        close={() => ask(false)}
        protect={() => void kept.save(() => save({ protected: true }).then(again), { say: `Only admins change ${db.name} now`, undo: () => save({ protected: false }).then(again) })}
        else={`Whoever has one of its ${product.logins.secret}s can still get in until you ${product.logins.one === "token" ? "remove it" : "give that user a new one"}.`}
      />
    </>
  );
}

function About({ kept }: { kept: Kept }) {
  const { product, db, all, can } = usePage();
  const change = useChange(kept);
  const { value: info } = useInfo(product);
  const from = all.find((d) => d.id === db.parent_id);
  return (
    <>
      {can.change && <Setting name="Name" control={<TextField name="Name" value={db.name} wrong={(v) => (/^[A-Za-z0-9_-]{1,63}$/.test(v) ? undefined : "Letters, numbers, - and _, at most 63.")} save={(name) => change({ name }, `It's called ${name} now`)} />} />}
      <Setting>
        <Lines>
          {info && (
            <Line>
              <span>Runs</span>
              <span className="ls-gap" />
              <b>{product.version(info)}</b>
            </Line>
          )}
          <Line>
            <span>Region</span>
            <span className="ls-gap" />
            <b>{db.region}</b>
          </Line>
          <Line>
            <span>Made</span>
            <span className="ls-gap" />
            <b>
              {dateAt(db.created_ms / 1000)}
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
