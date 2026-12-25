import { useRef, useState } from "react";
import { Switch } from "@/components/agents/ui/switch";
import { confirmAction } from "@/components/confirm-dialog";
import { formatCount } from "@/lib/format-count";
import { useKnown } from "@/lib/known";
import type { MigrateResult, Shovel, SkippedItem } from "@/lib/queues-api";
import { call } from "@/lib/roll-api";
import { Folded, Line, Lines, Meter, Setting } from "../settings";
import { Button } from "../states";
import { Quiet, useDo, useMay } from "../stream/parts";
import { all as root, useBindings, useExchanges, useOpenHost } from "./data";
import { bare, definitionsOf, many, unsaid } from "./words";

const what = { vhosts: ["host"], exchanges: ["exchange"], queues: ["queue"], bindings: ["route"], policies: ["rule"], users: ["login"] } as const;

/** Takes over a RabbitMQ that's running: what's in it, then its messages. The server does it for all of its hosts. */
export function Move() {
  const { id, awake, queues } = useOpenHost();
  const may = useMay();
  const heard = useKnown<{ shovels: Shovel[] }>(`${root}/migrate`, { every: 3000 });
  const again = [useExchanges(id, awake), useBindings(id, awake), queues];
  const [form, set] = useState({ url: "", user: "", password: "", vhost: "", amqp: "" });
  const [flags, flag] = useState({ messages: true, shovels: false });
  const [done, say] = useState<MigrateResult>();
  const { busy, wrong, run } = useDo();
  const list = heard.value?.shovels ?? [];
  const field = (k: keyof typeof form, name: string, placeholder: string, hint?: string) => (
    <label className="fl-field">
      <span>{name}</span>
      <input className="ls-text" type={k === "password" || (k === "amqp" && form.amqp.includes("@")) ? "password" : "text"} value={form[k]} onChange={(e) => set({ ...form, [k]: e.target.value })} placeholder={placeholder} autoComplete="off" spellCheck={false} />
      {hint && <small>{hint}</small>}
    </label>
  );
  const start = () =>
    run("move", "Nothing was moved", async () => {
      const { url, user, password, vhost, amqp } = form;
      if (bare(url.trim()) !== url.trim()) throw new Error("The login goes in its own fields, not in the address");
      const got = await call<MigrateResult>("POST", `${root}/migrate`, {
        source: { management_url: url.trim(), username: user, password, ...(vhost.trim() && { vhost: vhost.trim() }), ...(amqp.trim() && { amqp_uri: amqp.trim() }) },
        move_messages: flags.messages,
        include_shovels: flags.shovels,
      }).catch((e) => {
        // The other server's own answer, inside of ours.
        if (!(e instanceof Error)) throw e;
        throw /source broker: 401/.test(e.message) ? new Error("The other server refused this login and password") : unsaid(e.message) !== e.message ? new Error(unsaid(e.message)) : e;
      });
      say(got);
      set({ ...form, password: "", amqp: "" });
      await Promise.all([heard.again(), ...again.map((h) => h.again())]);
    });
  const stop = async () => {
    if (!(await confirmAction("Stop moving messages? Those that arrived stay here, and the rest stay where they are. The login for the other server is forgotten.", { action: "Stop" }))) return;
    void run("stop", "It's still going", async () => {
      await call("DELETE", `${root}/migrate`);
      await heard.again();
    });
  };
  return (
    <Setting hint="Copies the queues, exchanges, routes, logins and rules of a RabbitMQ that's running, then moves its messages. Your apps only need the new address. Every host there gets one of the same name here, unless you name one.">
      <form
        className="fl-move"
        onSubmit={(e) => {
          e.preventDefault();
          void start();
        }}
      >
        {field("url", "Its management address", "https://rabbit.example.com:15671")}
        <div className="fl-two">
          {field("user", "Login", "admin")}
          {field("password", "Password", "")}
        </div>
        {field("vhost", "Only this host", "All of them")}
        <div className="fl-switch">
          <span>Move its messages too</span>
          <Switch checked={flags.messages} onCheckedChange={(messages) => flag({ ...flags, messages })} aria-label="Move its messages too" />
        </div>
        <Folded title="More">
          <div className="fl-fields">
            {field("amqp", "Its address for messages", "amqps://rabbit.example.com:5671", "Only where it isn't the one the server says itself.")}
            <div className="fl-switch">
              <span>Its own shovels and federation too. They start running here</span>
              <Switch checked={flags.shovels} onCheckedChange={(shovels) => flag({ ...flags, shovels })} aria-label="Its own shovels and federation too" />
            </div>
          </div>
        </Folded>
        {wrong && <Quiet bad>{wrong}</Quiet>}
        <Button type="submit" disabled={!/^https?:\/\/./.test(form.url.trim()) || !form.user || !!busy}>
          {busy === "move" ? "Copying…" : "Start"}
        </Button>
      </form>
      {done && (
        <div className="fl-made" role="status">
          <strong>Copied</strong>
          <p className="fl-quiet">
            {(Object.keys(what) as (keyof typeof what)[])
              .filter((k) => done.imported[k])
              .map((k) => many(done.imported[k], what[k][0]))
              .join(", ") || "There was nothing to copy"}
            .
          </p>
          <Skipped list={done.skipped} />
        </div>
      )}
      {list.length > 0 && (
        <Lines>
          {list.map((s) => {
            const all = s.transferred + (s.remaining ?? 0);
            const failed = s.state === "terminated";
            return (
              <Line key={`${s.vhost} ${s.name}`}>
                <b>{s.name.replace(/^roll-migrate-/, "")}</b>
                <span data-wide data-bad={failed ? "" : undefined}>
                  {failed ? `${unsaid(s.reason ?? "It failed")}. It tries again.` : s.remaining === null ? "Starting" : s.remaining ? `${formatCount(s.remaining)} left` : "All here"}
                </span>
                <span className="ls-gap" />
                <Meter part={all && s.remaining !== null ? (s.transferred / all) * 0.89 : 0} />
                <span>{formatCount(s.transferred)} moved</span>
              </Line>
            );
          })}
          <Line>
            <span data-wide>It goes on with whatever still arrives there, until you stop it.</span>
            <span className="ls-gap" />
            <Button disabled={!!busy} onClick={() => void stop()}>
              {busy === "stop" ? "Stopping…" : "Stop"}
            </Button>
          </Line>
        </Lines>
      )}
      {may.keys && <Files />}
    </Setting>
  );
}

function Skipped({ list = [] }: { list?: readonly SkippedItem[] }) {
  if (!list.length) return null;
  return (
    <ul className="fl-skipped">
      {list.map((s, i) => (
        <li key={i}>
          <b>
            {s.kind.replace(/[-_]/g, " ")} {s.name}
          </b>{" "}
          {s.partial ? "was changed" : "was left out"}. {s.reason}.
        </li>
      ))}
    </ul>
  );
}

/** The same as RabbitMQ's own file, of the whole server: with the logins' password hashes in it, and the logins for other servers in the clear. Those are left out unless somebody asks for them. */
function Files() {
  const { id, awake, queues } = useOpenHost();
  const again = [useExchanges(id, awake), useBindings(id, awake), queues];
  const file = useRef<HTMLInputElement>(null);
  const { busy, wrong, run } = useDo();
  const [done, say] = useState<{ words: string; skipped?: SkippedItem[] }>();
  const [asked, ask] = useState<{ held: number; plain: boolean }>();
  const save = () =>
    run("save", "It wasn't saved", async () => {
      const { file, held } = definitionsOf(await call<object>("GET", `${root}/definitions`), !!asked?.plain);
      if (held && !asked) return ask({ held, plain: false });
      ask(undefined);
      const made = URL.createObjectURL(new Blob([JSON.stringify(file, null, 2)], { type: "application/json" }));
      Object.assign(document.createElement("a"), { href: made, download: "definitions.json" }).click();
      setTimeout(() => URL.revokeObjectURL(made), 1000);
      say({ words: `Saved as definitions.json. ${!held ? "" : asked?.plain ? "Logins for other servers are in it, readable by anybody who has the file. " : "Logins for other servers aren't in it. "}Keep it private.` });
    });
  const load = async (f: File) => {
    if (!(await confirmAction(`Load ${f.name}? What's in it is made on every host it names, and replaces rules and logins of the same name.`, { action: "Load it", danger: true }))) return;
    void run("load", "It wasn't loaded", async () => {
      const text = await f.text();
      const read = () => {
        try {
          return JSON.parse(text) as object;
        } catch {
          throw new Error(`${f.name} isn't a definitions file.`);
        }
      };
      const { skipped } = await call<{ skipped?: SkippedItem[] }>("POST", `${root}/definitions`, read());
      say({ words: `${f.name} is loaded.`, skipped });
      await Promise.all(again.map((h) => h.again()));
    });
  };
  return (
    <div className="fl-files">
      <p className="fl-quiet">Or as RabbitMQ&apos;s definitions file. It&apos;s of the whole server, with the hashes of its logins&apos; passwords.</p>
      {asked && (
        <div className="fl-asks" role="group" aria-label="Logins for other servers">
          <p className="fl-quiet">
            {many(asked.held, "connection")} to another server {asked.held === 1 ? "has its login" : "have their logins"} in the clear. {asked.plain ? "Anybody who has the file can read it." : `${asked.held === 1 ? "It's" : "They're"} left out of the file, and ${asked.held === 1 ? "has" : "have"} to be typed in again where you load it.`}
          </p>
          <div className="fl-switch">
            <span>Put {asked.held === 1 ? "that login" : "those logins"} in the file</span>
            <Switch checked={asked.plain} onCheckedChange={(plain) => ask({ ...asked, plain })} aria-label="Put logins for other servers in the file" />
          </div>
        </div>
      )}
      <div className="fl-does">
        <Button disabled={!!busy} onClick={() => void save()}>
          {busy === "save" ? "Saving…" : asked ? "Save it now" : "Save as a file"}
        </Button>
        {asked && (
          <Button disabled={!!busy} onClick={() => ask(undefined)}>
            Cancel
          </Button>
        )}
        <Button disabled={!!busy} onClick={() => file.current!.click()}>
          {busy === "load" ? "Loading…" : "Load a file"}
        </Button>
        <input
          ref={file}
          type="file"
          accept="application/json,.json"
          hidden
          onChange={(e) => {
            const f = e.target.files?.[0];
            e.target.value = "";
            if (f) void load(f);
          }}
        />
      </div>
      {wrong && <Quiet bad>{wrong}</Quiet>}
      {done && !wrong && (
        <div role="status">
          <Quiet>{done.words}</Quiet>
          <Skipped list={done.skipped} />
        </div>
      )}
    </div>
  );
}
