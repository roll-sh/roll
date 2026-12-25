import { useState } from "react";
import { ArrowRight, Cloud, Inbox, Waves, Webhook } from "lucide-react";
import { Switch } from "@/components/agents/ui/switch";
import { confirmAction } from "@/components/confirm-dialog";
import { useKnown } from "@/lib/known";
import { ApiError } from "@/lib/roll-api";
import { useRunsRoll } from "@/lib/runs-roll";
import { useWorkspace } from "@/lib/workspace-store";
import { COMMON_EVENTS, describeDestination, destinationArn, destinationError, EVENT_TYPES, notificationInput, parseDestination, replicationInput, replicationStatus, storageApi, type Bucket, type BucketPatch, type Destination, type NotificationConfig, type NotificationInput, type ReplicationRule } from "@/lib/storage-api";
import { useOpenCard } from "../../open";
import { CopyButton } from "../../copy";
import { AddButton, Choice, Folded, Line, Lines, Pick, Setting } from "../../settings";
import { asked, heard, useHere } from "../data";
import { useChange, type Kept } from "./change";
import { ANY_START, Field, Form, Row, Several, startOf, startSaid } from "./parts";
import { Unread } from "./reading";

const words: Record<string, string> = {
  "s3:ObjectCreated:*": "New files",
  "s3:ObjectRemoved:*": "Deleted files",
  "s3:ObjectTagging:*": "Changed tags",
  "s3:ObjectAcl:Put": "Changed permissions",
  "s3:ObjectRestore:*": "Files brought back",
  "s3:LifecycleExpiration:*": "Files deleted by age",
  "s3:Replication:*": "Copies that fail or are late",
};
const wordOf = (e: string) => words[e] ?? e.replace(/^s3:/, "");
const services: Record<string, string> = { lambda: "Lambda", events: "EventBridge" };
const marks = { queue: Inbox, stream: Waves, webhook: Webhook, arn: Cloud } as const;
const whatOf = (c: NotificationConfig) => c.events.map(wordOf).join(", ") + (c.prefix_hidden ? " in a private folder" : c.prefix ? ` in ${startSaid(c.prefix)}` : "") + (c.suffix ? ` ending in ${c.suffix}` : "");
const about = (n: number) => (n >= 1000 ? "More than 1,000" : n.toLocaleString("en-US"));

/** Queues and streams are sent to by id, and read by name. One nobody here knows is only called by its queue or topic. */
function useCalled() {
  const { inventory } = useWorkspace();
  const name = (kind: "queue" | "stream", ref: string) => inventory.get(`${kind}:${ref}`)?.name ?? (/^(vh|st)_/.test(ref) ? "" : ref);
  const called = (arn: string): { kind: Destination["kind"]; label: string; where?: string } => {
    const d = parseDestination(arn);
    // The name is an ARN's end, where a short line would cut it.
    const [, service, region, , aws] = (d.kind === "arn" && /^arn:[^:]*:([^:]+):([^:]*):([^:]*):(?:[^:/]+[:/])?([^:/]+)$/.exec(arn)) || [];
    if (aws) return { kind: "arn", label: `${aws} on ${services[service] ?? service.toUpperCase()}`, where: region };
    const [on, what] = d.kind === "queue" ? [name("queue", d.vhost), d.queue] : d.kind === "stream" ? [name("stream", d.stream), d.topic] : ["", ""];
    return what ? { kind: d.kind, label: on && !on.startsWith("/") ? `${on}/${what}` : what } : describeDestination(arn);
  };
  return { name, called };
}

/** Who hears of each file that's added or deleted, and where files are copied. */
export function Sends({ kept }: { kept: Kept }) {
  return (
    <>
      <Events kept={kept} />
      <Copies kept={kept} />
    </>
  );
}

function Events({ kept }: { kept: Kept }) {
  const { bucket: b, again } = useHere();
  const { can } = useOpenCard();
  const { change, put } = useChange(kept);
  const { called } = useCalled();
  const [adding, add] = useState(false);
  const { configurations: all, backlog, event_bridge, webhook_secret } = b.notifications;
  // Sending names of files on is opening them.
  const edits = can.manage && can.contents;
  const inputs = all.map(notificationInput);
  const runs = useRunsRoll();
  /** Always asked, Undo or not. Only whoever runs this roll adds one on AWS, so for others that has no Undo. */
  const leave = async (label: string, what: string, to: BucketPatch, aws = false) => {
    const others = aws && !runs;
    const says = [`It won't hear of this any more: ${what}.`, others && "Only whoever runs this roll can add it again."].filter(Boolean).join(" ");
    if (await confirmAction(`Stop telling ${label}? ${says}`, { danger: true })) void change(to, `${label} isn't told any more`, undefined, others);
  };
  return (
    <Setting name="When files change" hint={all.length ? undefined : "A queue, a stream or a web address can hear of each file that's added or deleted."}>
      {(all.length > 0 || event_bridge) && (
        <Lines>
          {all.map((c) => {
            const { kind, label, where } = called(c.destination);
            const Mark = marks[kind];
            const late = backlog[c.destination];
            const what = whatOf(c);
            const without = { notifications: { configurations: inputs.filter((i) => i.id !== c.id), skip_destination_validation: true } };
            return (
              <Line key={c.id} label={`Stop telling ${label}`} remove={edits ? () => void leave(label, what, without, kind === "arn") : undefined}>
                <b data-wide title={what}>
                  {what}
                </b>
                <span className="bs-to" data-wide title={c.destination}>
                  <ArrowRight />
                  <Mark />
                  <span>{label}</span>
                  {where && <small>{where}</small>}
                </span>
                <span className="ls-gap" />
                {late?.pending ? (
                <span className="bs-late bs-below" data-bad={!!late.last_error || undefined} title={late.last_error ?? undefined}>
                  {about(late.pending)} waiting{late.last_error && `: ${late.last_error}`}
                </span>
              ) : null}
            </Line>
          );
        })}
        {event_bridge && (
          <Line label="Stop telling EventBridge" remove={edits ? () => void leave("EventBridge", "everything", { notifications: { event_bridge: false } }, true) : undefined}>
            <b>Everything</b>
            <ArrowRight />
            <Cloud />
            <span>EventBridge</span>
            <span className="ls-gap" />
          </Line>
        )}
      </Lines>
    )}
    {edits &&
      (adding ? (
        <EventForm
          close={() => add(false)}
          save={(c) => put({ notifications: { configurations: [...inputs, c] } }, `${called(c.destination).label} hears of it from now on`)}
        />
      ) : (
        <AddButton onClick={() => add(true)}>Tell a queue or an app</AddButton>
      ))}
    {webhook_secret !== null && edits && (
      <div className="bs-secret">
        <p>
          Each message to a web address is signed: <code>X-Roll-Signature: t=…,v1=…</code>. The second part is the HMAC-SHA256, with this secret, of the first, a dot and the message as it came.
        </p>
        <CopyButton
          label="Copy secret"
          secret={async () => {
            const s = (await asked(storageApi.bucket(b.name))).notifications.webhook_secret;
            if (!s) throw new Error("There is none any more");
            return s;
          }}
        />
        <button
          type="button"
          className="ls-button"
          data-quiet
          onClick={async () => {
            if (!(await confirmAction("Make a new secret? Messages are signed with the new one right away, so whatever checks them needs it too.", { action: "Make a new one", keep: "Keep it" }))) return;
            await kept.save(() => asked(storageApi.rotateWebhookSecret(b.name)).then(heard).then(again), { say: "There's a new secret" });
          }}
        >
          New secret
        </button>
      </div>
    )}
  </Setting>
);
}

type Kind = Destination["kind"];
function EventForm({ save, close }: { save: (c: NotificationInput) => Promise<void>; close: () => void }) {
const { project } = useOpenCard();
const { name } = useCalled();
const runs = useRunsRoll();
const near = (kind: "queue" | "stream") => project.resources.filter((r) => r.kind === kind).map((r) => [r.ref, name(kind, r.ref) || r.ref] as const);
const hosts = near("queue"), streams = near("stream");
const [kind, setKind] = useState<Kind>("queue");
const [to, setTo] = useState(() => ({ vhost: hosts[0]?.[0] ?? "/", queue: "", stream: streams[0]?.[0] ?? "", topic: "", url: "", arn: "" }));
const [events, setEvents] = useState<string[]>(["s3:ObjectCreated:*"]);
const [more, showMore] = useState(false);
/** One of S3's finer events, typed. */
const [own, setOwn] = useState("");
const [folder, setFolder] = useState("");
const [suffix, setSuffix] = useState("");
const field = (k: keyof typeof to, name: string, hint: string) => <Field name={name} value={to[k]} hint={hint} set={(v) => setTo({ ...to, [k]: v })} />;
/** The project's own by name, or another one, typed. */
const from = (own: typeof hosts, k: "vhost" | "stream", name: string, hint: string) => (
  <>
    {own.length > 0 && <Pick label={name} value={own.some(([ref]) => ref === to[k]) ? to[k] : ""} options={[...own, ["", "Another"]]} onChange={(v) => setTo({ ...to, [k]: v })} />}
    {!own.some(([ref]) => ref === to[k]) && field(k, name, hint)}
  </>
);
return (
  <Form
    does="Add"
    close={close}
    save={async () => {
      const d = { kind, ...to, url: /^[a-z]+:\/\//i.test(to.url) || !to.url ? to.url : "https://" + to.url } as Destination;
      const named = own.trim() && "s3:" + own.trim().replace(/^s3:/, "");
      const all = named ? [...new Set([...events, named])] : events;
      const wrong = destinationError(d) ?? (named && !EVENT_TYPES.some((e) => e === named) ? `S3 has no event named ${own.trim()}` : all.length ? null : "Choose what it hears of");
      if (wrong) throw new Error(wrong.replace(/\.$/, ""));
      await save({ destination: destinationArn(d), events: all, prefix: startOf(folder) || null, suffix: suffix.trim() || null });
    }}
  >
    <Row name="Tell">
      <Choice
        label="Tell"
        value={kind}
        options={[
          ["queue", "A queue"],
          ["stream", "A stream"],
          ["webhook", "A web address"],
          // roll sends there with its own credentials: whoever runs it adds one.
          ...(runs ? [["arn", "AWS"] as const] : []),
        ]}
        onChange={setKind}
      />
    </Row>
    <Row name="Which">
      {kind === "queue" && (
        <>
          {from(hosts, "vhost", "The queues it's in", "Queues")}
          {field("queue", "Queue", "Queue, as uploads")}
        </>
      )}
      {kind === "stream" && (
        <>
          {from(streams, "stream", "Stream", "Stream")}
          {field("topic", "Topic", "Topic, as uploads")}
        </>
      )}
      {kind === "webhook" && field("url", "Web address", "https://api.acme.com/files")}
      {kind === "arn" && field("arn", "ARN", "arn:aws:sqs:us-east-1:123456789012:jobs")}
    </Row>
    <Row name="Of">
      <Several of={COMMON_EVENTS.filter((e, i) => more || i < 2).map((e) => [e, wordOf(e)] as const)} on={events} set={setEvents} />
      {more ? (
        <Field name="An event by S3's name" value={own} set={setOwn} hint="Or by S3's name, as ObjectCreated:Copy" />
      ) : (
        <button type="button" className="bs-chip" data-more onClick={() => showMore(true)}>
          Others
        </button>
      )}
    </Row>
    <Row name="In">
      <Field name="Folder" value={folder} set={setFolder} hint={ANY_START} />
      <Field name="Ending" value={suffix} set={setSuffix} hint="Any ending, or .jpg" />
    </Row>
  </Form>
);
}

/** One set through S3 can be for files with a tag. */
const tagged = (r: ReplicationRule) => {
const tags = Object.entries(r.tags ?? {}).map(([k, v]) => (v ? `${k}=${v}` : k));
return tags.length ? ` tagged ${tags.join(" and ")}` : "";
};
/** What a rule copies. */
const copied = (r: ReplicationRule) => (r.prefix_hidden ? "A private folder" : startSaid(r.prefix) || "Everything") + tagged(r);
/** Copies between roll's buckets share the bytes, so they're there at once and move nothing. */
function Copies({ kept }: { kept: Kept }) {
const { bucket: b, main } = useHere();
const { can } = useOpenCard();
const { change, put } = useChange(kept);
const [adding, add] = useState(false);
const rules = b.replication?.rules ?? [];
const edits = can.manage && can.contents;
const set = (to: ReplicationRule[], say: string) => void change({ replication: to.length ? { rules: to.map(replicationInput) } : null }, say);
/** Always asked, though there's Undo. */
const leave = async (r: ReplicationRule) => {
  if (await confirmAction(`Stop copying to ${r.destination}? New files${r.prefix_hidden ? " in a private folder" : r.prefix ? ` in ${startSaid(r.prefix)}` : ""}${tagged(r)} aren't copied there any more. What's there stays.`, { danger: true })) set(rules.filter((o) => o !== r), `Nothing more is copied to ${r.destination}. What's there stays`);
};
return (
  <Folded title="Copy to another bucket" says={rules.length ? rules.map((r) => r.destination).join(", ") : "Off"}>
    {rules.length > 0 && (
      <Lines>
        {rules.map((r) => {
          const says = replicationStatus(r);
          return (
            <Line key={r.id} label={`Stop copying to ${r.destination}`} remove={edits ? () => void leave(r) : undefined}>
              <b data-wide title={copied(r)}>
                {copied(r)}
              </b>
              <ArrowRight />
              <span data-wide>{r.destination}</span>
              {r.enabled && !r.last_error && (r.pending > 0 || r.backfilling) && <i className="ls-dot" data-waiting />}
              <span className="ls-gap" />
                <span className="bs-late bs-below" data-bad={!!r.last_error || undefined} title={r.last_error ?? undefined}>
                  {r.last_error ? (/^DstBucketUnversioned/.test(r.last_error) ? `Waiting: ${r.destination} doesn't keep older versions` : `Trying again: ${r.last_error}`) : !r.enabled ? "Paused" : r.pending ? `${about(r.pending)} to go` : says === "up to date" ? "Up to date" : "Copying what was there"}
                </span>
                {edits && <Switch size="sm" checked={r.enabled} aria-label={`Copy to ${r.destination}`} onCheckedChange={(enabled) => set(rules.map((o) => (o === r ? { ...r, enabled } : o)), enabled ? "Copying again" : "Paused")} />}
              </Line>
            );
          })}
        </Lines>
      )}
      {!rules.length && <p className="bs-says">Every new file can be there too. A copy is made at once and costs nothing to move; what it stores is paid for.</p>}
      {edits && (adding ? <CopyForm close={() => add(false)} not={[b.name, main.name]} save={(rule) => put({ replication: { rules: [...rules.map(replicationInput), rule] } }, `New files are copied to ${rule.destination}`)} /> : <AddButton onClick={() => add(true)}>Add a bucket</AddButton>)}
    </Folded>
  );
}

type Copy = { destination: string; prefix: string; delete_markers: boolean; existing_objects: boolean };
function CopyForm({ save, close, not }: { save: (r: Copy) => Promise<void>; close: () => void; not: string[] }) {
  const { bucket: b } = useHere();
  const { project } = useOpenCard();
  const all = useKnown<Bare[]>(`/v1/storage/buckets?names&of=${project.id}`, {
    read: async () => {
      const own = () => Promise.all(project.resources.filter((r) => r.kind === "bucket" && !not.includes(r.ref)).map((r) => asked(storageApi.bucket(r.ref))));
      // The list of every bucket is for whoever runs roll. Anyone else has their project's.
      const list = await asked(storageApi.buckets()).catch((e) => (e instanceof ApiError && e.status === 403 ? own() : Promise.reject(e)));
      return list.map(({ name, versioning }) => ({ name, versioning }));
    },
  });
  const [to, setTo] = useState("");
  const [folder, setFolder] = useState("");
  const [also, setAlso] = useState<string[]>(["deleted"]);
  const free = all.value?.filter((o) => !not.includes(o.name)) ?? [];
  const dest = free.find((o) => o.name === to) ?? free[0];
  const without = [b, dest].filter((o) => o && o.versioning !== "Enabled").map((o) => o!.name);
  if (!all.value) return <Unread of={all} what="your buckets" />;
  if (!dest) return <p className="bs-says">There&apos;s no other bucket to copy to.</p>;
  return (
    <Form
      does={without.length ? "Keep versions and add" : "Add"}
      close={close}
      save={async () => {
        for (const name of without) {
          const now = await asked(storageApi.updateBucket(name, { versioning: "Enabled" }));
          if (name === b.name) heard(now);
        }
        await save({ destination: dest.name, prefix: startOf(folder), delete_markers: also.includes("deleted"), existing_objects: also.includes("there") });
      }}
    >
      <Row name="Copy">
        <Field first name="Folder" value={folder} set={setFolder} hint={ANY_START} />
      </Row>
      <Row name="To">
        <Pick label="Bucket" value={dest.name} options={free.map((o) => [o.name, o.name] as const)} onChange={setTo} />
      </Row>
      <Row name="And">
        <Several
          of={[
            ["deleted", "Delete there too"],
            ["there", "Copy what's here now"],
          ]}
          on={also}
          set={setAlso}
        />
      </Row>
      {without.length > 0 && <p className="bs-says">Copying needs older versions kept, and {without.join(" and ")} {without.length > 1 ? "don't" : "doesn't"} keep {without.length > 1 ? "them" : "any"}. They&apos;re paid for like files, and can be paused later.</p>}
    </Form>
  );
}
type Bare = { name: string; versioning: Bucket["versioning"] };
