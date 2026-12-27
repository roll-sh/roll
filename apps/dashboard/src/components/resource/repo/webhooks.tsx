import { useEffect, useRef, useState } from "react";
import { Check, ChevronRight, Copy } from "lucide-react";
import { Switch } from "@/components/agents/ui/switch";
import { confirmAction } from "@/components/confirm-dialog";
import { copySecret } from "@/lib/clipboard";
import { CI_SYSTEMS, statusScript } from "@/lib/ci";
import { codeApi, hearsAll, WEBHOOK_EVENTS, type Delivery, type Repo, type Webhook, type WebhookEvent } from "@/lib/code-api";
import { setKnown, useKnown } from "@/lib/known";
import { callQuiet } from "@/lib/roll-api";
import { ago } from "@/lib/time";
import { useCopied } from "../top-row";
import { useOpenCard } from "../open";
import { AddLine, Choice, Folded, Line, Lines, Pick, Setting, TextField } from "../settings";
import { Button, Failed, Wait } from "../states";
import { pathOf } from "./data";
import { useShownOnce } from "../here";
import type { Kept } from "./settings";
import { whyOf } from "./words";

const told: Record<WebhookEvent, string> = {
  landed: "Something landed",
  change: "A pull request was opened, changed or closed",
  review: "A review was given",
  thread: "A review comment was made or resolved",
  check: "A check started or ended",
  green: "Everything passed on the main branch",
  queue: "The queue moved",
  work: "An issue was opened or closed",
  preview: "A preview started, slept or failed",
  push: "A branch was pushed",
  budget: "Previews near their monthly budget",
  masking: "Previews hid a column that looks personal",
  comment: "Somebody wrote, changed or deleted a comment",
  bot: "A bot started, worked or stopped",
  bot_request: "A bot asked something, or got its answer",
  release: "A release was published or changed",
};
const address = (v: string) => (/^https?:\/\/[^\s/]+[^\s]*$/.test(v) ? undefined : "It needs an address that starts with https://");
const hostIn = (url: string) => url.replace(/^https?:\/\//, "");

/** Addresses that are told when something happens here. */
export function Webhooks({ of, kept }: { of: string; kept: Kept }) {
  const { card } = useOpenCard();
  const path = `${pathOf(card.ref)}/webhooks`;
  const heard = useKnown<Webhook[]>(path, { read: () => callQuiet(path) });
  /** Shown once: gone when it's closed, and when the page is left. */
  const [secret, setSecret] = useShownOnce<{ host: string; value: string }>("the new secret");
  if (!heard.value) return heard.error ? <Failed what="its webhooks" error={heard.error} again={heard.again} /> : <Wait />;
  const put = (w: Webhook) => setKnown<Webhook[]>(path, (all) => (all.some((x) => x.id === w.id) ? all.map((x) => (x.id === w.id ? w : x)) : [...all, w]));
  return (
    <Setting name="Told when something happens" hint="Every message is signed, and sent again up to eight times until it's taken.">
      {heard.value.map((w) => (
        <Hook
          key={w.id}
          of={of}
          hook={w}
          kept={kept}
          put={put}
          drop={() => setKnown<Webhook[]>(path, (all) => all.filter((x) => x.id !== w.id))}
          shown={(value) => setSecret({ host: hostIn(w.url), value })}
        />
      ))}
      {secret && <Once {...secret} done={() => setSecret(undefined)} />}
      <AddLine
        hint="https://ci.example.com/hooks/roll"
        check={address}
        add={(url) =>
          void kept.save(
            async () => {
              const made = await codeApi.createWebhook(of, { url, events: ["landed"] });
              put(made.webhook);
              const host = hostIn(made.webhook.url);
              if (made.secret) setSecret({ host, value: made.secret }, { name: `The address ${host}`, unseen: "its secret", end: () => codeApi.deleteWebhook(of, made.webhook.id).then(heard.again) });
            },
            { say: "Added. It's told when something lands" },
          )
        }
      >
        Add a webhook
      </AddLine>
    </Setting>
  );
}

function Once({ host, value, done }: { host: string; value: string; done: () => void }) {
  const [copied, set] = useState(false);
  const here = useRef<HTMLDivElement>(null);
  useEffect(() => void here.current!.scrollIntoView({ block: "nearest" }), []);
  return (
    <div className="rr-once" role="status" ref={here}>
      <p>
        <b>The secret for {host}</b> Check each message&apos;s signature with it. It&apos;s only shown now.
      </p>
      <div className="rr-code">
        <pre>{value}</pre>
        <Button onClick={() => void copySecret(value).then(() => set(true), () => {})}>
          {copied ? <Check /> : <Copy />}
          {copied ? "Copied" : "Copy"}
        </Button>
        <Button onClick={done}>Done</Button>
      </div>
    </div>
  );
}

type Hook = { of: string; hook: Webhook; kept: Kept; put: (w: Webhook) => void; drop: () => void; /** A new secret, to show once. */ shown: (secret: string) => void };
function Hook({ of, hook, kept, put, drop, shown }: Hook) {
  const every = hearsAll(hook.events);
  /** What it hears by name, with what this page doesn't know. */
  const names: string[] = hook.events.includes("*") ? [...WEBHOOK_EVENTS] : hook.events;
  const some = WEBHOOK_EVENTS.filter((e) => names.includes(e));
  /** The list is open to switch something off. Nothing changes until that's done. */
  const [picking, pick] = useState(false);
  const all = every && !picking;
  const change = (patch: { events?: string[]; active?: boolean }, say?: string) => {
    const was = Object.fromEntries(Object.keys(patch).map((k) => [k, hook[k as keyof typeof patch]]));
    const send = (p: typeof patch) => {
      put({ ...hook, ...p });
      return codeApi.updateWebhook(of, hook.id, p).then(put);
    };
    void kept.save(() => send(patch), { say, undo: () => send(was), back: () => put(hook) });
  };
  const secret = async (value: string): Promise<void | false> => {
    if (!(await confirmAction(`Replace the secret of ${hostIn(hook.url)}? Its messages are signed with the new one from now on, and are refused there until it knows it.`, { action: "Replace it" }))) return false;
    void kept.save(() => codeApi.updateWebhook(of, hook.id, { secret: value }).then(() => shown(value)), { say: "The old secret no longer signs" });
  };
  return (
    <Folded
      title={hostIn(hook.url)}
      says={!hook.active ? "Off" : every ? "Everything" : some.length === 1 ? told[some[0]] : `${some.length} kinds of news`}
    >
      <Setting name="On" control={<Switch checked={hook.active} aria-label={`Tell ${hostIn(hook.url)}`} onCheckedChange={(active) => change({ active }, active ? "It's told again" : "It isn't told any more")} />} />
      <Setting
        name="What it's told"
        control={
          <Choice
            label="What it's told"
            value={all ? "all" : "some"}
            options={[
              ["all", "Everything"],
              ["some", "Some of it"],
            ]}
            onChange={(v) => {
              pick(v === "some");
              if (v === "all" && !every) change({ events: ["*"] });
            }}
          />
        }
      >
        {!all && (
          <Lines>
            {WEBHOOK_EVENTS.map((e) => {
              const on = some.includes(e);
              return (
                <Line key={e}>
                  <span data-wide title={e}>
                    {told[e]}
                  </span>
                  <span className="ls-gap" />
                  {/* It's told something, or it's off. */}
                  <Switch size="sm" checked={on} disabled={on && names.length === 1} aria-label={told[e]} onCheckedChange={(v) => change({ events: v ? [...names, e] : names.filter((x) => x !== e) })} />
                </Line>
              );
            })}
          </Lines>
        )}
      </Setting>
      <Setting
        name="Another address"
        hint={`It goes to ${hostIn(hook.url)}. The rest of the address is never shown.`}
        control={<TextField name="Another address" placeholder="https://" value="" wrong={address} save={(url) => void kept.save(() => codeApi.updateWebhook(of, hook.id, { url }).then(put), { say: "It goes to the new address" })} />}
      />
      <Setting name="Secret" hint="What signs its messages.">
        <div className="rr-adds">
          <button className="ls-button" onClick={() => void secret(Array.from(crypto.getRandomValues(new Uint8Array(24)), (b) => b.toString(16).padStart(2, "0")).join(""))}>
            Make a new one
          </button>
          <AddLine hint="16 to 200 characters" check={(v) => (v.length < 16 || v.length > 200 ? "It needs 16 to 200 characters" : undefined)} add={secret}>
            Use your own
          </AddLine>
        </div>
      </Setting>
      <Sent of={of} hook={hook} />
      <button
        className="ls-button"
        data-danger=""
        onClick={async () => {
          if (!(await confirmAction(`Remove ${hostIn(hook.url)}? It isn't told anything any more, and what waits to be sent again is dropped.`))) return;
          void kept.save(() => codeApi.deleteWebhook(of, hook.id).then(drop), { say: `${hostIn(hook.url)} removed` });
        }}
      >
        Remove this webhook
      </button>
    </Folded>
  );
}

const how: Record<Delivery["state"], string> = { delivered: "Taken", failed: "Not taken", pending: "On its way" };
/** What it was told last. What a message held is only read when somebody opens this, and kept nowhere else. */
function Sent({ of, hook }: { of: string; hook: Webhook }) {
  const [all, set] = useState<Delivery[]>();
  const [state, say] = useState<{ busy?: string; wrong?: string }>({});
  const [open, show] = useState<string>();
  const [round, again] = useState(0);
  useEffect(() => {
    let gone = false;
    codeApi.webhookDeliveries(of, hook.id).then(
      (d) => gone || set(d),
      (e) => gone || say({ wrong: whyOf(e) }),
    );
    return () => void (gone = true);
  }, [of, hook.id, round]);
  const send = async (busy: string, run: () => Promise<unknown>) => {
    say({ busy });
    try {
      await run();
      say({});
    } catch (e) {
      say({ wrong: whyOf(e) });
    }
    again((n) => n + 1);
  };
  return (
    <Setting
      name="What it was told"
      hint={state.wrong ? <span className="rr-wrong" role="alert">{state.wrong}</span> : all?.length === 0 ? "Nothing yet." : undefined}
      control={
        <button className="ls-button" disabled={!!state.busy} onClick={() => void send("test", () => codeApi.pingWebhook(of, hook.id))}>
          {state.busy === "test" ? "Sending…" : "Send a test"}
        </button>
      }
    >
      {!!all?.length && (
        <Lines>
          {all.slice(0, 20).map((d) => (
            <Line key={d.id}>
              <button className="rr-sent" aria-expanded={open === d.id} onClick={() => show(open === d.id ? undefined : d.id)}>
                <ChevronRight />
                <b data-wide>{told[d.event as WebhookEvent] ?? (d.event === "ping" ? "A test" : d.event)}</b>
                <span data-bad={d.state === "failed" || undefined} title={d.last_error ?? undefined}>
                  {how[d.state]}
                  {d.last_status != null && ` (${d.last_status})`}
                </span>
                <span className="ls-less">{ago(d.created_at, Date.now() / 1000)}</span>
              </button>
              <button className="ls-button" disabled={!!state.busy} onClick={() => void send(d.id, () => codeApi.redeliverWebhook(of, hook.id, d.id))}>
                {state.busy === d.id ? "Sending…" : "Send again"}
              </button>
              {open === d.id && (
                <div className="rr-held">
                  {d.last_error && <p className="rr-wrong">{d.last_error}</p>}
                  <pre>{JSON.stringify(d.payload, null, 2)}</pre>
                </div>
              )}
            </Line>
          ))}
        </Lines>
      )}
    </Setting>
  );
}

/** Checks that run somewhere else and tell roll how they went. */
export function OtherChecks({ repo }: { repo: Repo }) {
  const [system, pick] = useState(CI_SYSTEMS[0].name);
  const [context, name] = useState("ci/build");
  const [copied, copy] = useCopied();
  const ci = CI_SYSTEMS.find((c) => c.name === system)!;
  const script = statusScript(codeApi.url(repo.full_name), ci, context);
  return (
    <Folded title="Checks from another CI" says="TeamCity, Jenkins, Buildkite">
      <p className="rr-quiet">
        It tells roll how each commit did, and that counts like any other check. Give it a token of {repo.owner}&apos;s as ROLL_TOKEN: <code>roll code token create {repo.owner} ci</code>
      </p>
      <Setting name="Your CI" control={<Pick label="Your CI" value={system} options={CI_SYSTEMS.map((c) => [c.name, c.name] as const)} onChange={pick} />} />
      <Setting name="The check's name" control={<TextField name="The check's name" value={context} save={(v) => name(v || "ci")} />} />
      <div className="rr-code">
        <pre>{script}</pre>
        <Button onClick={() => copy(script)}>
          {copied ? <Check /> : <Copy />}
          {copied ? "Copied" : "Copy"}
        </Button>
      </div>
      <p className="rr-quiet">Put it in {ci.note}.</p>
    </Folded>
  );
}
