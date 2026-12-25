import { X } from "lucide-react";
import { Switch } from "@/components/agents/ui/switch";
import { confirmAction } from "@/components/confirm-dialog";
import { setKnown } from "@/lib/known";
import { call, formatBytes, streams, type Connect } from "@/lib/roll-api";
import { workspace } from "@/lib/workspace-store";
import { reworded } from "../doing";
import { useOpenCard } from "../open";
import { CopyButton } from "../copy";
import { AddLine, Amount, DeleteForGood, Line, Lines, Pick, Setting, SettingsPage, useKept } from "../settings";
import { AppsThatCan, KeysThatCan } from "../who-can";
import { at, dropKey, useOpenStream, type Settings as Values, type Stream } from "./data";
import { Came, Fact, inSight, Once, Openers, useMaker, useMay } from "./parts";
import { Protected } from "./protect";
import { cameAlong, dated, day, keptFor, streamOpens, whyOf, type StreamAccess } from "./words";
import { useShownOnce } from "../here";

type Kept = ReturnType<typeof useKept>;
export function Settings() {
  const { card, close, remove } = useOpenCard();
  const { id, stream } = useOpenStream();
  const may = useMay();
  const kept = useKept();
  return (
    <SettingsPage
      kept={kept}
      sections={[
        {
          id: "who",
          title: "Who can use it",
          children: (
            <>
              <Mark kept={kept} />
              <Openers kind="streams" others="its topics, its groups and how much goes through" />
              <AppsThatCan />
              <KeysThatCan />
            </>
          ),
        },
        ...(may.manage ? [{ id: "keys", title: "Keys", children: <Keys kept={kept} /> }] : []),
        ...(may.change
          ? [
              { id: "new", title: "New topics", children: <Fresh kept={kept} /> },
              { id: "limits", title: "Limits", children: <Limits kept={kept} /> },
            ]
          : []),
        { id: "about", title: "About", children: <About /> },
        ...(may.remove
          ? [
              {
                id: "delete",
                title: "Delete",
                last: true,
                children: (
                  <DeleteForGood
                    name={card.name}
                    what="stream"
                    says={`Its ${stream.topic_list.length === 1 ? "topic goes" : `${stream.topic_list.length} topics go`}, with every message and key. Apps that use it stop working.`}
                    done={async () => {
                      await streams.remove(id);
                      close();
                      // Its card stands for nothing now. The canvas takes it off its own way where this person may.
                      if (remove) remove();
                      else workspace.forget("stream", card.ref);
                    }}
                  />
                ),
              },
            ]
          : []),
      ]}
    />
  );
}

function Mark({ kept }: { kept: Kept }) {
  const { id, stream, heard } = useOpenStream();
  const maker = useMaker();
  return (
    <Protected
      kept={kept}
      at={at(id)}
      on={stream.protected}
      things={["key", "keys"]}
      does="open its messages, send any and change its topics"
      opens={(a: StreamAccess) => streamOpens(a, at, id, maker)}
      show={(on) => setKnown<Stream>(at(id), (s) => ({ ...s, protected: on }))}
      again={heard.again}
    />
  );
}

/** One setting at a time: the server puts it with the others. */
function useSet(kept: Kept) {
  const { id, stream } = useOpenStream();
  const s = stream.settings;
  const show = (v: Partial<Values>) => setKnown<Stream>(at(id), (was) => ({ ...was, settings: { ...was.settings, ...v } }));
  const put = async (v: Partial<Values>) => {
    show(v);
    await call("PATCH", at(id), { settings: v });
  };
  return (v: Partial<Values>) => {
    const was = Object.fromEntries(Object.keys(v).map((k) => [k, s[k as keyof Values]])) as Partial<Values>;
    void kept.save(() => put(v), { undo: () => put(was), back: () => show(was) });
  };
}

const ages = [1, 3, 7, 14, 30, 90, 365].map((d) => d * day);
const splits = [1, 3, 6, 12, 24, 48];
const sorted = (all: number[]) => [...new Set(all)].sort((a, b) => a - b);
function Fresh({ kept }: { kept: Kept }) {
  const { stream } = useOpenStream();
  const may = useMay();
  const set = useSet(kept);
  const s = stream.settings;
  const keeps = s.retention_ms ?? 7 * day;
  return (
    <>
      <Setting
        name="Made when they're first used"
        hint={s.auto_create_topics ? "The first message sent to a new name makes its topic." : "Sending to a topic that isn't there fails."}
        control={<Switch checked={s.auto_create_topics} onCheckedChange={(v) => set({ auto_create_topics: v })} aria-label="Made when they're first used" />}
      />
      <Setting name="Partitions" control={<Pick label="Partitions of a new topic" value={s.default_partitions} options={sorted([...splits, s.default_partitions]).map((n) => [n, String(n)] as const)} onChange={(v) => set({ default_partitions: v })} />} />
      {may.remove && (
        <Setting
          name="Messages are kept"
          hint="In topics made from now on. Those that are here already keep their own, which their page changes."
          control={
            <Pick
              label="How long messages are kept"
              value={keeps}
              options={[...sorted([...ages, keeps].filter((n) => n >= 0)).map((n) => [n, keptFor(n)] as const), [-1, "Forever"] as const]}
              onChange={(ms) => set({ retention_ms: ms })}
            />
          }
        />
      )}
    </>
  );
}

const MB = 1_000_000;
function Limits({ kept }: { kept: Kept }) {
  const { stream } = useOpenStream();
  const set = useSet(kept);
  const s = stream.settings;
  const mb = (n: number) => (n ? n / MB : null);
  return (
    <>
      <Setting name="Data in" hint="Over a limit, clients are slowed down and nothing is lost." control={<Amount label="Most data in" value={mb(s.ingress_bytes_per_s)} unit="MB / sec" onChange={(v) => set({ ingress_bytes_per_s: Math.round((v ?? 0) * MB) })} />} />
      <Setting name="Data out" control={<Amount label="Most data out" value={mb(s.egress_bytes_per_s)} unit="MB / sec" onChange={(v) => set({ egress_bytes_per_s: Math.round((v ?? 0) * MB) })} />} />
      <Setting
        name="Partitions"
        hint={`${stream.partitions.toLocaleString("en-US")} now, all topics together`}
        control={<Amount label="Most partitions" value={s.max_partitions} unit="at most" none="10,000 at most" onChange={(v) => set({ max_partitions: v ? Math.round(v) : 10_000 })} />}
      />
    </>
  );
}

function Keys({ kept }: { kept: Kept }) {
  const { id, stream } = useOpenStream();
  const may = useMay();
  const maker = useMaker();
  const came = cameAlong(stream.keys);
  const [made, show] = useShownOnce<Connect & { label: string }>("the new key");
  const add = (label: string) =>
    kept.save(
      async () => {
        const k = await streams.createKey(id, label).catch((e) => {
          throw reworded(e, whyOf(e));
        });
        show({ ...k.connect, label }, { name: `The key ${label}`, end: () => dropKey(id, k.username) });
        setKnown<Stream>(at(id), (s) => ({ ...s, keys: [...s.keys, { username: k.username, label: k.label, created_at: k.created_at }] }));
      },
      { say: `${label} was made` },
    );
  const revoke = async (username: string, name: string) => {
    if (!(await confirmAction(`Revoke ${name}? Whatever signs in with it is refused from then on, and it can't be brought back.`, { action: "Revoke it", danger: true }))) return;
    void kept.save(
      async () => {
        await dropKey(id, username);
        show((m) => (m?.username === username ? undefined : m));
      },
      { say: `${name} was revoked` },
    );
  };
  return (
    <Setting hint="An app signs in with one. Each reads and writes every topic.">
      {came && (
        <Came>
          {came.says} {came.todo}
        </Came>
      )}
      <Lines>
        {stream.keys.map((k) => (
          <Line key={k.username} remove={() => void revoke(k.username, k.label || k.username)} label={`Revoke ${k.label || k.username}`}>
            <b data-wide>{k.label || k.username}</b>
            {k.label && <code>{k.username}</code>}
            <span className="ls-gap" />
            {k.before ? <span>From before the move</span> : <span className="ls-less">{maker(k.made_by, k.created_at * 1000)}</span>}
          </Line>
        ))}
        {!stream.keys.length && (
          <Line>
            <span>None yet</span>
          </Line>
        )}
      </Lines>
      {made && <Made key={made.username} made={made} close={() => show(undefined)} />}
      {may.keys && (
        <AddLine hint="What it's for, as orders-api" add={(v) => void add(v)}>
          New key
        </AddLine>
      )}
    </Setting>
  );
}
/** A new key's secret, and what clients take it in. It isn't shown again. */
function Made({ made, close }: { made: Connect & { label: string }; close: () => void }) {
  const copies = [
    ["Secret", made.secret],
    ["Java properties", made.properties],
    ["HTTP header", `Authorization: ${made.http.authorization}`],
  ] as const;
  return (
    <div className="fl-made" role="status" ref={inSight}>
      <header>
        <strong>{made.label} is ready</strong>
        <button className="ls-remove" aria-label="Close" onClick={close}>
          <X />
        </button>
      </header>
      <p className="fl-quiet">Copy its secret now. It isn&apos;t shown again.</p>
      <Once value={made.secret} what="secret" />
      <div>
        {copies.map(([name, v]) => (
          <CopyButton plain key={name} className="ls-button" label={`Copy ${name === "Secret" ? "the secret" : name === "Java properties" ? "Java properties" : "the HTTP header"}`} secret={async () => v} />
        ))}
      </div>
    </div>
  );
}

function About() {
  const { stream } = useOpenStream();
  const { total_in_bytes, total_out_bytes } = stream.throughput;
  const rows: [string, string, boolean?][] = [
    ["Address", stream.bootstrap, true],
    ["Over HTTP", stream.http, true],
    ["Id", stream.id, true],
    ["Cluster id", stream.cluster_id, true],
    ["Region", stream.region],
    ["Made", dated(stream.created_at * 1000)],
    ["Written so far", formatBytes(total_in_bytes)],
    ["Read so far", formatBytes(total_out_bytes)],
  ];
  return (
    <dl className="fl-facts fl-about">
      {rows.map(([name, v, copies]) => (
        <Fact key={name} name={name}>
          {copies ? <CopyButton plain className="fl-copy" label={v} text={v} /> : v}
        </Fact>
      ))}
    </dl>
  );
}
