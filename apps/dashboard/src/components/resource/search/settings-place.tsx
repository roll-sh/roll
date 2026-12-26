import { useState, type ReactNode } from "react";
import { ArrowRight } from "lucide-react";
import { Switch } from "@/components/agents/ui/switch";
import { confirmAction } from "@/components/confirm-dialog";
import { formatCount } from "@/lib/format-count";
import { dropPassword } from "@/lib/new-password";
import { formatBytes } from "@/lib/roll-api";
import { IDLE_OPTIONS, searchApi, type IpRule } from "@/lib/search-api";
import { workspace } from "@/lib/workspace-store";
import { PlaceTools } from "../named";
import { usePageAddress } from "../address";
import { CopyButton } from "../copy";
import { inWords } from "../nosql/data";
import type { Row as OpenedRow } from "../nosql/keeps";
import { OpenedBy } from "../nosql/opened";
import { OpenCard, useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { Protecting } from "../protecting";
import { Amount, Choice, DeleteForGood, Folded, Line, Lines, Pick, Setting, SettingsPage, useKept } from "../settings";
import { money } from "../spend";
import { AppsThatCan, KeysThatCan, useReach, WhoCan } from "../who-can";
import { BranchMenu } from "./branch-menu";
import { calledIn, inFull, markOf, moment, pathOf, useInfo, useMaker, useMonth, useSearch } from "./data";
import { Keep } from "./keep";
import { Alerts } from "./settings-alerts";
import { Elsewhere } from "./settings-elsewhere";
import { Keys } from "./settings-keys";
import { Log } from "./settings-log";
import { Others } from "./settings-others";
import { AddForm, Input, Is, MadeWith, ShownOnce, useMadeWith, useSave, useWait, type Kept } from "./settings-parts";
import { WebPages } from "./settings-web";
import { forgetDocuments } from "./unsaved";
import { useShownOnce } from "../here";
import "../nosql/settings.css";
import "./settings.css";

const names = (of: readonly string[]) => new Intl.ListFormat("en-US").format(of);
const useApps = () => [...new Set(useOpenCard().usedBy.map((u) => u.name))];

/** Each branch has settings of its own, so the branch stands over them. */
export function Settings() {
  const kept = useKept();
  const { all, cluster: c, can } = useSearch();
  return (
    <div className="ns-place">
      {all.length > 1 && <PlaceTools of={<BranchMenu />} />}
      <SettingsPage
        kept={kept}
        sections={[
          { id: "who", title: "Who can use it", children: <Who key={c.id} kept={kept} /> },
          { id: "keys", title: c.flavor === "opensearch" ? "Its users" : "Its keys", children: <Keys key={c.id} /> },
          { id: "networks", title: "Networks", children: <Networks key={c.id} kept={kept} /> },
          { id: "pages", title: "Web pages", children: <WebPages key={c.id} kept={kept} /> },
          { id: "limits", title: "Limits", group: true, children: <Limits key={c.id} kept={kept} /> },
          { id: "sleep", title: "Sleep and history", children: <Rests key={c.id} kept={kept} /> },
          { id: "alerts", title: "Alerts", children: <Alerts key={c.id} /> },
          { id: "others", title: "Other clusters", children: <Others key={c.id} /> },
          { id: "log", title: "Log", group: true, children: <Log key={c.id} /> },
          { id: "numbers", title: "Export metrics", children: <Elsewhere key={c.id} /> },
          { id: "about", title: "About", children: <About key={c.id} kept={kept} /> },
          ...(can.manage ? [{ id: "delete", title: "Delete", last: true, children: <Delete /> }] : []),
        ]}
      />
    </div>
  );
}

/** A branch is a cluster with an id of its own, so who can is asked about the one that's picked, not the card's. */
function OfThis({ children }: { children: ReactNode }) {
  const open = useOpenCard();
  const { cluster: c } = useSearch();
  return <OpenCard.Provider value={{ ...open, card: { ...open.card, ref: c.id } }}>{children}</OpenCard.Provider>;
}

const documents = (n: number | null) => (n ? `${formatCount(n)} ${n === 1 ? "document" : "documents"}` : "documents");
/** What somebody opened, never what was in it. */
function openedWhat({ how, item, items, count, refused }: OpenedRow) {
  if (refused) return count > 1 ? `was refused ${count} times` : "was refused";
  const of =
    how === "queries" ? "what people searched for"
    : how === "judgments" ? `the good results in ${item ?? "a list"}`
    : how === "saved_search" ? `the saved search${item ? ` ${item}` : ""}`
    : how === "chat" ? "documents, for an answer"
    : how === "console" ? (items ? `${documents(items)} in Console` : "something in Console or a tool")
    : how === "document" || how === "explain" ? `a document${item ? ` of ${item.split("/")[0]}` : ""}`
    : `${documents(items)}${item && item !== "*" ? ` of ${item}` : ""}`;
  return `${of}${count > 1 ? `, ${count} times` : ""}`;
}

function Who({ kept }: { kept: Kept }) {
  const { cluster: c, all, can } = useSearch();
  return (
    <>
      <OfThis>
        <Protected kept={kept} />
        <WhoCan name="Change its documents" />
      </OfThis>
      <AppsThatCan />
      <OfThis>
        <KeysThatCan />
      </OfThis>
      <OpenedBy path={pathOf(c.id)} name={all.length > 1 ? `Who opened documents of ${calledIn(all, c)}` : "Who opened documents"} what={openedWhat} />
      {can.manage && can.contents && <Password />}
    </>
  );
}

/** Whether developers work with it as they do with what isn't production. */
function Protected({ kept }: { kept: Kept }) {
  const { cluster: c, all, can, change } = useSearch();
  const save = useSave(kept);
  // The people below and the keys: one answer, and another one once this is changed or taken back.
  const { again } = useReach("reveal");
  const name = calledIn(all, c);
  const [asking, ask] = useState(false);
  // One from before that was a rule can be opened, and not closed again.
  if (c.parent_id && !c.protected) return <Setting name="Protected" hint="A branch never is. Developers change its documents, also when what it's a copy of is protected." />;
  return (
    <>
      <Setting
        name="Protected"
        hint={c.protected ? "Only admins change its documents and make keys for it." : "Developers change its documents too."}
        control={
          <Switch
            checked={c.protected}
            disabled={!can.manage}
            aria-label="Protected"
            onCheckedChange={async (v) => {
              if (v) return ask(true);
              if (!(await confirmAction(`Let developers change ${inFull(all, c)}? They can change its documents then.${c.parent_id ? " A branch can't be protected again." : ""}`, { action: "Let them", danger: false }))) return;
              const say = `Developers can change ${name} now`;
              if (c.parent_id) return void kept.save(() => change(c, { protected: false }).finally(() => void again()), { say });
              void save({ protected: false }, say, () => void again());
            }}
          />
        }
      />
      <Protecting
        of={{ kind: "search", ref: c.id, name: c.name }}
        open={asking}
        close={() => ask(false)}
        protect={() => {
          const set = (to: boolean) => change(c, { protected: to }).finally(() => void again());
          void kept.save(() => set(true), { say: `Only admins change ${name} now`, undo: () => set(false) });
        }}
      />
    </>
  );
}

function Password() {
  const { cluster: c, all, again } = useSearch();
  const [made, keep] = useShownOnce<string>("the new password");
  const first = !!useMadeWith(c);
  const { busy, run, no } = useWait();
  const apps = useApps();
  const change = async () => {
    const use = apps.length ? ` ${names(apps)} ${apps.length === 1 ? "connects" : "connect"} to it: with a key of ${apps.length === 1 ? "its" : "their"} own nothing changes, with this password ${apps.length === 1 ? "it needs" : "they need"} the new one.` : "";
    if (!(await confirmAction(`Give ${inFull(all, c)} a new password? Whatever uses the old one is refused from the next request on. Keys go on working.${use}`, { action: "New password", danger: true }))) return;
    await run("password", async () => {
      const { password } = await searchApi.rotatePassword(c.id);
      dropPassword(c.id);
      keep(password || undefined);
      void again();
    });
  };
  return (
    <Setting
      id="password"
      name={all.length > 1 ? `Password of ${calledIn(all, c)}` : "Password"}
      hint={`Of its own user ${c.username}, who may do everything. ${c.password_rotated_at ? `Changed on ${moment(c.password_rotated_at)}.` : first ? "It's shown here once." : "roll can't show it, but gives it a new one."} An app needs only a key.`}
      control={
        !made && (
          <button type="button" className="ls-button" disabled={!!busy} onClick={() => void change()}>
            {busy ? "Changing it…" : "New password"}
          </button>
        )
      }
    >
      <MadeWith of={c} />
      {made && <ShownOnce title="It has a new password" all={[{ name: "User", value: c.username, open: true }, { name: "Password", value: made }]} done={() => keep(undefined)} />}
      {no}
    </Setting>
  );
}

const MOST_NETWORKS = 64;
const V4 = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})(?:\/(\d{1,2}))?$/;
/** An address or a network, as 203.0.113.0/24 or 2001:db8::/32. The server has the last word. */
function network(v: string) {
  const four = V4.exec(v);
  if (four) return four.slice(1, 5).every((n) => +n < 256) && +(four[5] ?? 32) <= 32;
  const [at, bits = "128", more] = v.split("/");
  return more === undefined && /^\d{1,3}$/.test(bits) && +bits <= 128 && at.includes(":") && URL.canParse(`http://[${at}]`);
}
/** Everybody else is turned away before they can say who they are. Without any there's no such list. */
function Networks({ kept }: { kept: Kept }) {
  const { cluster: c, all, can } = useSearch();
  const save = useSave(kept);
  const apps = useApps();
  const list = c.ip_allowlist;
  const name = calledIn(all, c);
  const called = (r: IpRule) => r.description || r.cidr.replace(/\/(32|128)$/, "");
  const set = (to: IpRule[], say: string) => void save({ ip_allowlist: to }, say);
  const inside = apps.length ? ` ${names(apps)} ${apps.length === 1 ? "comes" : "come"} from roll's own addresses, so ${apps.length === 1 ? "it's" : "they're"} turned away too unless those are here.` : " Apps on roll come from roll's own addresses.";
  return (
    <Setting
      name="Only from these networks"
      hint={list.length ? "Nobody else reaches it, whatever key they have. That goes for its indexes and Console in here too, not for these settings." : "An office or a VPN, for one. Without any, whoever has a key can come from everywhere."}
      control={!can.manage && !list.length && <Is>From everywhere</Is>}
    >
      {(can.manage || !!list.length) && (
        <Lines>
          {list.map((r) => (
            <Line
              key={r.cidr}
              label={`Take ${called(r)} out`}
              remove={
                can.manage
                  ? async () => {
                      if (list.length === 1 && !(await confirmAction(`Take the last one out? Whoever has a key can come to ${name} from everywhere then.`, { action: "Take it out", danger: false }))) return;
                      set(list.filter((x) => x !== r), list.length === 1 ? "It's open from everywhere" : `${called(r)} doesn't get in any more`);
                    }
                  : undefined
              }
            >
              <code>{r.cidr}</code>
              <span className="ls-gap" />
              <span data-wide>{r.description}</span>
            </Line>
          ))}
          {can.manage && list.length < MOST_NETWORKS && (
            <AddForm
              label="Add a network"
              verb="Add"
              busy="Adding it"
              under={list.length ? undefined : `From then on nobody else gets in.${inside}`}
              send={async (said) => {
                const cidr = said("cidr");
                if (!network(cidr)) return "Write an address as 203.0.113.7, or a network as 203.0.113.0/24.";
                if (list.some((r) => r.cidr.replace(/\/(32|128)$/, "") === cidr.replace(/\/(32|128)$/, ""))) return "It's here already.";
                const rule = { cidr, ...(said("whose") && { description: said("whose") }) };
                const only = `Let in only ${called(rule)}? Everybody else is refused from the next request on, whatever key they have.${inside} It goes for its indexes and Console in here too, not for these settings.`;
                if (!list.length && !(await confirmAction(only, { action: "Let in only this", danger: true }))) return "It's still open from everywhere.";
                set([...list, rule], `${called(rule)} gets in`);
              }}
            >
              <div className="se-two">
                <Input name="cidr" label="Address or network" placeholder="203.0.113.0/24" autoFocus />
                <Input name="whose" label="Whose it is" placeholder="Whose it is" maxLength={200} data-words="" />
              </div>
            </AddForm>
          )}
        </Lines>
      )}
    </Setting>
  );
}

const within = (n: number, least: number, most: number) => Math.min(most, Math.max(least, Math.round(n)));
function Limits({ kept }: { kept: Kept }) {
  const { cluster: c, all, can } = useSearch();
  const save = useSave(kept);
  const month = useMonth(c.id, c.spend_cap_usd != null).value;
  const usual = useInfo()?.defaults;
  const name = calledIn(all, c);
  const cap = c.spend_cap_usd ?? null;
  const spent = month?.month_usd;
  return (
    <>
      <Setting
        name="A month may cost"
        hint={c.spend_capped_at ? `It got there on ${moment(c.spend_capped_at)}, so it answers nothing until next month, or until this is raised.` : cap ? "Once it's reached it answers nothing until the next month. What it stores is kept, and still costs." : "There's no limit. With one, it stops answering once it's reached."}
        control={can.manage ? <Amount label="Dollars a month at most" value={cap} unit="$ a month" onChange={(v) => void save({ spend_cap_usd: v }, v ? `At most ${money(v)} a month` : "There's no limit any more")} /> : <Is>{cap ? `${money(cap)} at most` : "No limit"}</Is>}
      >
        {cap && spent !== undefined && (
          <p className="ls-under">
            <span>{c.spend_capped_at ? <em>{`${money(spent)} this month`}</em> : `${money(spent)} this month so far`}</span>
          </p>
        )}
      </Setting>
      <Setting
        name="Requests at once"
        hint="More are told to try again, which clients do by themselves."
        control={can.manage ? <Amount label="Requests at once" value={c.max_in_flight} unit="at once" none={`${usual?.max_in_flight ?? ""} at once`} onChange={(v) => void save({ max_in_flight: within(v ?? usual?.max_in_flight ?? 64, 1, 4096) }, "Saved")} /> : <Is>{`${c.max_in_flight} at once`}</Is>}
      />
      <Setting
        name="Largest request"
        hint="Larger ones are refused. Sending many documents at once is what needs it."
        control={can.manage ? <Amount label="Largest request" value={c.max_body_mb} unit="MB" none={`${usual?.max_body_mb ?? ""} MB`} onChange={(v) => void save({ max_body_mb: within(v ?? usual?.max_body_mb ?? 100, 1, 2047) }, "Saved")} /> : <Is>{`${c.max_body_mb} MB`}</Is>}
      />
      <Setting
        name="Deleting needs the whole name"
        hint={`${c.destructive_requires_name ? "An index is only deleted by its full name, so * can't take them all." : "One request with * can delete every index."}${can.manage && c.status.state !== "asleep" ? " Changing it starts the cluster again." : ""}`}
        control={can.manage ? <Switch checked={c.destructive_requires_name} aria-label="Deleting needs the whole name" onCheckedChange={(v) => void save({ destructive_requires_name: v }, v ? `${name} deletes only by full names` : `${name} deletes by pattern too`)} /> : <Is>{c.destructive_requires_name ? "Yes" : "No"}</Is>}
      />
      {!can.manage && (
        <Setting
          hint={
            <>
              Only admins change its settings. <AskAdmins environment={markOf(c)} />
            </>
          }
        />
      )}
    </>
  );
}

function Rests({ kept }: { kept: Kept }) {
  const { cluster: c, all, can } = useSearch();
  const { go } = usePageAddress();
  const save = useSave(kept);
  const name = calledIn(all, c);
  const never = !c.idle_timeout_s;
  const after = IDLE_OPTIONS.map((o) => [o.value, o.value ? inWords(o.value) : "Never"] as const);
  if (!after.some(([s]) => s === c.idle_timeout_s)) after.push([c.idle_timeout_s, inWords(c.idle_timeout_s)]);
  return (
    <>
      <Setting
        name="Falls asleep after"
        hint={`${never ? "It's awake, and paid for, all the time." : "Without a request. Asleep, only what it stores costs anything, and the next request wakes it."}${c.status.wakes_at ? ` It wakes by itself on ${moment(c.status.wakes_at)}, for work that's due then.` : ""}`}
        control={can.manage ? <Pick label="Falls asleep after" value={c.idle_timeout_s} options={after} onChange={(s) => void save({ idle_timeout_s: s }, s ? `${name} falls asleep after ${inWords(s)}` : `${name} never sleeps`)} /> : <Is>{never ? "Never" : inWords(c.idle_timeout_s)}</Is>}
      />
      <Setting
        name="How far back you can go"
        hint={`${c.history_window_s ? "It can be taken back to any second in it, or opened as it was then in a branch." : "Nothing of what it was is kept."}${c.kept_bytes ? ` That and its daily copies take ${formatBytes(c.kept_bytes)}.` : ""}`}
        control={<Keep named />}
      >
        <button type="button" className="ls-add" onClick={() => go({ place: "backups" })}>
          <ArrowRight />
          Go back in time
        </button>
      </Setting>
    </>
  );
}

const ENGINES = [["elasticsearch", "Elasticsearch"], ["opensearch", "OpenSearch"]] as const;
const price = new Intl.NumberFormat("en-US", { style: "currency", currency: "USD", maximumFractionDigits: 4 }).format;
function About({ kept }: { kept: Kept }) {
  const { cluster: c, all, can, parentOf } = useSearch();
  const save = useSave(kept);
  const info = useInfo();
  const maker = useMaker()(c);
  const engine = (f: typeof c.flavor) => ENGINES.find(([v]) => v === f)![1];
  const parent = parentOf(c);
  const facts: (readonly [string, ReactNode, "copy"?])[] = [
    ["Version", info && (c.flavor === "opensearch" ? info.opensearch_version : info.version)],
    ["Made", `${moment(c.created_at)}${maker ? ` by ${maker}` : ""}`],
    ["Stored", formatBytes(c.stored_bytes)],
    [parent ? `Not shared with ${calledIn(all, parent)}` : "", parent && formatBytes(c.own_bytes)],
    ["Address", c.url, "copy"],
    ["Id", c.id, "copy"],
  ];
  const prices = info && [
    ["1 GB in memory for an hour", price(info.pricing.usd_per_gib_hour)],
    ["A million requests", price(info.pricing.usd_per_million_requests)],
    ["An hour of a processor", price(info.pricing.usd_per_vcpu_hour)],
    ["1 GB stored for a month", price(info.pricing.usd_per_gb_month_s3)],
  ];
  return (
    <>
      <Setting
        name="Answers as"
        hint={can.manage ? "Which of the two its clients are made for. What's stored stays when you change it, keys and users don't work across." : undefined}
        control={
          can.manage ? (
            <Choice
              label="Answers as"
              value={c.flavor}
              options={ENGINES}
              onChange={async (flavor) => {
                const lost = flavor === "opensearch" ? "Its API keys don't work there: each app needs a user of its own, and an OpenSearch client." : "The users made for apps don't work there: each app needs an API key, and an Elasticsearch client.";
                if (await confirmAction(`Make ${inFull(all, c)} answer as ${engine(flavor)}? ${lost} What's stored stays. It starts again with it.`, { action: `Use ${engine(flavor)}`, danger: false })) void save({ flavor }, `It answers as ${engine(flavor)} now`);
              }}
            />
          ) : (
            <Is>{engine(c.flavor)}</Is>
          )
        }
      />
      <Setting>
        <Lines>
          {facts.map(
            ([k, v, copy]) =>
              v && (
                <Line key={k}>
                  <span>{k}</span>
                  <span className="ls-gap" />
                  {copy ? <CopyButton className="ls-copy" text={v as string} label={v as string} /> : <b>{v}</b>}
                </Line>
              ),
          )}
        </Lines>
        {prices && (
          <Folded title="Prices">
            <Lines>
              {prices.map(([k, v]) => (
                <Line key={k}>
                  <span>{k}</span>
                  <span className="ls-gap" />
                  <b>{v}</b>
                </Line>
              ))}
            </Lines>
          </Folded>
        )}
      </Setting>
    </>
  );
}

function Delete() {
  const { card, close, remove } = useOpenCard();
  const { all, cluster: c, root, doing, remove: removeBranch } = useSearch();
  const apps = useApps();
  const kept = useInfo()?.deleted_retention_s;
  const now = doing[c.id];
  const branches = all.length - 1;
  return (
    <>
      {c.id !== root.id && (
        <Setting
          name={`Delete ${c.name}`}
          hint={now?.failed ?? `Only this branch. What ${calledIn(all, root)} holds stays as it is.`}
          control={
            <button type="button" className="ls-button" data-danger disabled={!!now?.says} onClick={() => void removeBranch(c)}>
              {now?.says ? "Deleting…" : "Delete branch"}
            </button>
          }
        />
      )}
      <DeleteForGood
        name={root.name}
        what="cluster"
        back={kept ? `${inWords(kept)}, in the project's settings` : undefined}
        says={`It stops answering at once.${apps.length ? ` ${names(apps)} ${apps.length === 1 ? "searches" : "search"} it, and can't any more.` : ""}${branches ? ` ${branches === 1 ? "Its branch stays." : `Its ${branches} branches stay.`}` : ""}`}
        done={async () => {
          await searchApi.remove(root.id);
          forgetDocuments(root.id);
          close();
          // Its card stands for nothing now. The canvas takes it off its own way where this person may.
          if (remove) remove();
          else workspace.forget("search", card.ref);
        }}
      />
    </>
  );
}
