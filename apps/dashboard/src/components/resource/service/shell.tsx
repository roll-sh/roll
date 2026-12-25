import { useEffect, useRef, useState } from "react";
import { SquareTerminal } from "lucide-react";
import { encodeKeys, TerminalScreen } from "@/components/terminal-screen";
import { appsApi, followShell, sshCommand, type SshInfo } from "@/lib/apps-api";
import { useKnown } from "@/lib/known";
import { toDo } from "@/lib/reauth";
import { callQuiet } from "@/lib/roll-api";
import { PlaceTools } from "../named";
import { AskAdmins } from "../people";
import { Folded, Pick, Refused } from "../settings";
import { Button, Heard, Say } from "../states";
import { Command } from "./deploy";
import type { Desk } from "./desk";
import { Typed } from "./jobs-new";
import { At, Environments, Limit } from "./parts";
import { useWait } from "./settings-parts";
import { Sandboxes } from "./shell-apart";
import { Files } from "./shell-files";
import { closeShell, dropShell, endShell, lookAt, openShell, useShell, waysOf, type Body, type Shell as Open, type Way } from "./shell-open";
import { Who } from "./shell-who";
import { envName, memory, stamp } from "./words";

/** Inside it: a shell, its files, and a container apart from it to try something in. */
export function Shell({ desk }: { desk: Desk }) {
  const { app, rights } = desk;
  return (
    <div className="ap-page ap-inside">
      <PlaceTools of={<Environments desk={desk} />} />
      <Heard of={app.env} what="this environment">
        {(env) =>
          rights.inside ? (
            <Inside desk={desk} key={env.name} />
          ) : (
            <>
              <Say title={`Only admins open a shell in ${envName(env.name)}`}>
                Whoever is in one can read all its variables and files. <AskAdmins environment={{ name: env.name }} />
              </Say>
              <Sandboxes desk={desk} />
            </>
          )
        }
      </Heard>
    </div>
  );
}

function Inside({ desk }: { desk: Desk }) {
  const { app, asked, go } = desk;
  const [service, env] = [app.service.value!, app.env.value!];
  const open = useShell(app.id, app.name);
  const [picked, pick] = useState<string>();
  const [gone, setGone] = useState(false);
  const button = useRef<HTMLButtonElement>(null);
  const ways = waysOf(service, env, app.deploys.value ?? [], asked.item);
  // Asked for from somewhere else on the page. An address never opens one: it only gets to the button.
  useEffect(() => {
    if (asked.add !== "one") return;
    button.current?.focus();
    go({ add: null }, true);
  }, [asked.add, go]);
  if (!ways.length)
    return (
      <>
        <Say title={`Nothing is live in ${envName(env.name)} yet`}>A shell opens in what&apos;s deployed, so that comes first.</Say>
        <Who desk={desk} />
      </>
    );
  const way = ways.find((w) => w.id === (picked ?? asked.item)) ?? ways[0];
  return (
    <>
      {open ? (
        <Screen
          key={open.id}
          shell={open}
          close={() => {
            closeShell(open);
            requestAnimationFrame(() => button.current?.focus());
          }}
          gone={() => {
            dropShell(open);
            setGone(true);
          }}
        />
      ) : (
        <Closed desk={desk} ways={ways} way={way} pick={pick} button={button} gone={gone} opened={() => setGone(false)} />
      )}
      <FromTerminal desk={desk} way={way} />
      {ways.some((w) => !w.body.console) && <Files desk={desk} instance={way.body.instance} />}
      <Who desk={desk} />
      <Sandboxes desk={desk} />
    </>
  );
}

type ClosedProps = { desk: Desk; ways: Way[]; way: Way; pick: (id: string) => void; button: React.Ref<HTMLButtonElement>; /** The one that was here ended while nobody looked. */ gone: boolean; opened: () => void };
function Closed({ desk, ways, way, pick, button, gone, opened }: ClosedProps) {
  const { app, rights, press } = desk;
  const [service, env] = [app.service.value!, app.env.value!];
  const { busy, no, run } = useWait();
  const capped = env.attention?.includes("capped");
  const still = env.paused || capped;
  const copy = !!way.body.console;
  const submit = (form: HTMLFormElement) => {
    const of = new FormData(form);
    const said = (k: string) => String(of.get(k) ?? "").trim();
    const more: Body = copy ? { command: said("command") || undefined, cpu: Number(said("cpu")) || undefined, memory_mb: Math.round(Number(said("memory"))) || undefined } : {};
    void run(async () => {
      await toDo(`Open a shell in ${envName(app.name)}`, () => openShell(app.id, app.name, way, more));
      opened();
    });
  };
  return (
    <form
      className="ap-box"
      onSubmit={(e) => {
        e.preventDefault();
        if (!busy && !still) submit(e.currentTarget);
      }}
    >
      <SquareTerminal />
      <h2>{gone ? "The shell you had here ended" : `A shell in ${envName(app.name)}`}</h2>
      <p>{still ? (capped ? "The project reached its spending limit, so nothing runs until an admin raises it, or next month." : "It's paused, so nothing runs in it.") : gone ? "One that nobody looks at closes after 10 minutes." : way.says}</p>
      {capped ? (
        <Limit desk={desk} />
      ) : still ? (
        rights.deploy && (
          <Button disabled={!!app.acting} onClick={() => press({ do: "resume" })}>
            {app.acting === "resume" ? "One moment…" : "Resume"}
          </Button>
        )
      ) : (
        <>
          <div className="ap-way">
            {ways.length > 1 && <Pick label="Where it opens" value={way.id} options={ways.map((w) => [w.id, w.name] as const)} onChange={pick} />}
            {copy && <input name="command" placeholder="A command, if not a shell" aria-label="A command, if not a shell" autoComplete="off" autoCapitalize="off" spellCheck={false} />}
            <Button data-main="" type="submit" ref={button} disabled={busy}>
              {busy ? (copy ? "Starting the copy…" : env.instances.length ? "Opening…" : "Waking it…") : gone ? "Open another" : "Open a shell"}
            </Button>
          </div>
          {copy && (
            <Folded title="Its size" says={`${service.run.cpu} CPU, ${memory(service.run.memory_mb)}`}>
              <div className="ap-bits">
                <Typed what="CPU" name="cpu" placeholder={String(service.run.cpu)} inputMode="decimal" />
                <Typed what="Memory, in MB" name="memory" placeholder={String(service.run.memory_mb)} inputMode="numeric" />
              </div>
            </Folded>
          )}
          {no && <Refused {...no} />}
          <small>Who opens one, and when, is written down where everybody in the project can see it. What&apos;s typed and printed isn&apos;t. It closes when you leave this page.</small>
        </>
      )}
    </form>
  );
}

/** What a phone's keyboard doesn't have. */
const KEYS = [["Esc", "\x1b"], ["Tab", "\t"], ["Ctrl C", "\x03"], ["Ctrl D", "\x04"], ["↑", "\x1b[A"], ["↓", "\x1b[B"], ["←", "\x1b[D"], ["→", "\x1b[C"]] as const;

function Screen({ shell, close, gone }: { shell: Open; close: () => void; gone: () => void }) {
  const { id, service, env, ended } = shell;
  const [away, setAway] = useState(false);
  const out = useRef<HTMLButtonElement>(null);
  const latest = useRef({ shell, gone });
  latest.current = { shell, gone };
  useEffect(() => lookAt(latest.current.shell), [id]);
  const keys = (data: string) => (latest.current.shell.ended ? Promise.resolve() : appsApi.shellKeys(service, env, id, data));
  return (
    <section
      className="ap-box"
      data-open=""
      aria-label={`A shell in ${envName(env)}`}
      onKeyDownCapture={(e) => {
        // Escape and Tab are the shell's, so this is the way out of it.
        if (e.key !== "Escape" || !e.shiftKey) return;
        e.preventDefault();
        e.stopPropagation();
        out.current?.focus();
      }}
    >
      <header>
        <strong>{envName(env)}</strong>
        <span>{shell.at}</span>
        <span role="status" data-bad={ended || away ? "" : undefined}>
          {ended ? `Ended, ${stamp(ended)}` : away ? "The connection was lost. It comes back by itself." : <At ms={shell.since}>{`since ${stamp(shell.since)}`}</At>}
        </span>
        {!ended && <small title="Escape and Tab are the shell's own">Shift Esc leaves it</small>}
        <Button ref={out} onClick={close}>
          Close
        </Button>
      </header>
      <TerminalScreen
        session={id}
        className="ap-screen"
        link={{
          follow: (h) =>
            followShell(service, env, id, {
              ...h,
              onOpen: (open) => setAway(!open && !latest.current.shell.ended),
              onGone: () => latest.current.gone(),
            }),
          keys,
          resize: async (size) => latest.current.shell.ended || appsApi.resizeShell(service, env, id, size),
          // It's closed when somebody says so or leaves the page, and by the server when a computer goes away with it.
          close: async () => {},
        }}
        onEnded={() => endShell(latest.current.shell)}
      />
      {!ended && (
        <div className="ap-keys">
          {KEYS.map(([name, data]) => (
            <button type="button" key={name} onPointerDown={(e) => e.preventDefault()} onClick={() => void keys(encodeKeys(data)).catch(() => {})}>
              {name}
            </button>
          ))}
        </div>
      )}
    </section>
  );
}

/** The same from somebody's own terminal, where their files and their tools are. */
function FromTerminal({ desk: { app }, way }: { desk: Desk; way: Way }) {
  const type = app.service.value!.run.type;
  const { value: ssh } = useKnown<SshInfo>("/v1/apps/ssh", { read: () => callQuiet("/v1/apps/ssh") });
  const at = `-s ${app.id} -e ${app.name}`;
  const one = way.body.instance ? ` --instance ${way.body.instance}` : "";
  const own = ssh?.listening && type !== "cron" ? sshCommand(ssh, app.id, app.name, way.body.instance) : null;
  const all = [
    type !== "cron" && ["A shell in the app", `roll apps ssh ${at}${one}`],
    ["A shell in a copy", `roll apps run -i ${at}`],
    type !== "cron" && ["A file to your computer", `roll apps cp ${at}${one} :/app/report.csv .`],
    type === "web" && ["The app on your computer", `roll apps proxy ${at}`],
    own && ["With ssh, scp and rsync", own],
    ["A sandbox", `roll apps sandbox create ${at}`],
  ].filter((c) => !!c);
  return (
    <Folded title="From your terminal">
      <dl className="ap-commands">
        {all.map(([what, command]) => (
          <div key={what}>
            <dt>{what}</dt>
            <dd>
              <Command>{command}</Command>
            </dd>
          </div>
        ))}
      </dl>
      {own && (
        <p className="ap-none">
          ssh takes the key on your account. The first time it asks whether {ssh!.fingerprint} is right, and it is.
        </p>
      )}
    </Folded>
  );
}
