import { useState } from "react";
import { Play } from "lucide-react";
import { appsApi, type Sandbox, type SandboxRun } from "@/lib/apps-api";
import { useKnown } from "@/lib/known";
import { toDo } from "@/lib/reauth";
import { callQuiet } from "@/lib/roll-api";
import { confirmAction } from "@/components/confirm-dialog";
import { AddButton, Pick, Refused } from "../settings";
import { Button, Heard } from "../states";
import type { Desk } from "./desk";
import { At, useNow } from "./parts";
import { Ask, Field, InPlace, useWait } from "./settings-parts";
import { envName, memory, until, whole } from "./words";

const LASTS = [[600, "10 minutes"], [3600, "An hour"], [21_600, "6 hours"], [86_400, "A day"]] as const;
const CPUS = [0.25, 0.5, 1, 2, 4].map((n) => [n, `${n} CPU`] as const);
const MEMORIES = [256, 512, 1024, 2048, 4096, 8192].map((n) => [n, memory(n)] as const);
const most = 10;

/** Containers to try something in, apart from the app: what a bot wrote, or a look at another image. Everybody sees which run; what's in them is for whoever may open a shell. */
export function Sandboxes({ desk }: { desk: Desk }) {
  const { app, rights } = desk;
  const env = app.env.value!;
  const may = rights.inside;
  const [adding, add] = useState(false);
  const [open, setOpen] = useState<string>();
  const all = useKnown<Sandbox[]>(env.active ? `${app.at}/sandboxes` : null, { every: 15_000, read: () => callQuiet(`${app.at}/sandboxes`) });
  const { again } = all;
  const now = useNow(all.value?.length ? 15_000 : null);
  if (!env.active || ((!may || env.paused) && !all.value?.length)) return null;
  return (
    <section>
      <header className="ap-head">
        <h2>Sandboxes</h2>
      </header>
      <p className="ap-none">To try something apart from the app: code nobody read yet, or another image. Each is gone when its time is up.</p>
      <Heard of={all} what="its sandboxes">
        {(all) => (
          <ul className="ap-apart">
            {all.map((s) => (
              <One key={s.id} {...{ desk, s, now, again }} open={open === s.id} toggle={() => setOpen(open === s.id ? undefined : s.id)} />
            ))}
          </ul>
        )}
      </Heard>
      {may &&
        (adding ? (
          <Start
            desk={desk}
            close={() => add(false)}
            made={async (id) => {
              await again();
              setOpen(id);
            }}
          />
        ) : (
          (all.value?.length ?? 0) < most && !env.paused && <AddButton onClick={() => add(true)}>Start a sandbox</AddButton>
        ))}
    </section>
  );
}

function Start({ desk: { app }, close, made }: { desk: Desk; close: () => void; made: (id: string) => Promise<void> }) {
  const [ttl_s, lasts] = useState<number>(600);
  const [cpu, setCpu] = useState(0.5);
  const [memory_mb, setMemory] = useState(512);
  return (
    <InPlace
      verb="Start it"
      close={close}
      under="It reaches the internet, and nothing of the project unless you say so."
      save={async (said) => {
        const s = await toDo(`Start a sandbox beside ${envName(app.name)}`, () => appsApi.createSandbox(app.id, app.name, { image: said("image") || undefined, ttl_s, cpu, memory_mb, variables: !!said("variables"), network: said("network") ? "environment" : "none" }));
        await made(s.id);
      }}
    >
      <Ask what="Image">
        <Field name="image" says="What's live" wide autoFocus />
      </Ask>
      <Ask what="For">
        <Pick label="How long it stays" value={ttl_s} options={LASTS} onChange={lasts} />
      </Ask>
      <Ask what="CPU">
        <Pick label="CPU" value={cpu} options={CPUS} onChange={setCpu} />
      </Ask>
      <Ask what="Memory">
        <Pick label="Memory" value={memory_mb} options={MEMORIES} onChange={setMemory} />
      </Ask>
      <label className="ap-check">
        <input type="checkbox" name="variables" value="1" />
        Give it {envName(app.name)}&apos;s variables and files
      </label>
      <label className="ap-check">
        <input type="checkbox" name="network" value="1" />
        Let it reach the project&apos;s other services
      </label>
    </InPlace>
  );
}

function One({ desk, s, now, again, open, toggle }: { desk: Desk; s: Sandbox; now: number; again: () => Promise<void>; open: boolean; toggle: () => void }) {
  const { app, rights } = desk;
  const over = s.expires_at <= now;
  const has = [s.variables && "Has the variables", s.network === "environment" && "Reaches the project's services"].filter(Boolean).join(". ");
  const remove = async () => {
    if (!(await confirmAction("Remove this sandbox? Whatever runs in it stops, and its files go with it.", { danger: true }))) return;
    await app.act("apart:" + s.id, "Couldn't remove the sandbox", () => appsApi.deleteSandbox(app.id, app.name, s.id));
    await again();
  };
  return (
    <li>
      <div>
        <i className="ap-dot" data-tone={over ? "idle" : "online"} />
        <code title={s.image}>{s.image}</code>
        <span>
          {s.cpu} CPU, {memory(s.memory_mb)}
        </span>
        <span>{has}</span>
        <span title={whole(s.expires_at)}>{over ? "Its time is up" : <>Gone <At ms={s.expires_at}>{until(s.expires_at)}</At></>}</span>
        {rights.inside && (
          <span className="ap-do">
            <Button aria-expanded={open} disabled={over} onClick={toggle}>
              Run in it
            </Button>
            <Button disabled={!!app.acting} onClick={() => void remove()}>
              {app.acting === "apart:" + s.id ? "Removing…" : "Remove"}
            </Button>
          </span>
        )}
      </div>
      {open && rights.inside && <Within desk={desk} s={s} />}
    </li>
  );
}

/** One command after another in it. What they printed is kept only here. */
function Within({ desk: { app }, s }: { desk: Desk; s: Sandbox }) {
  const [ran, set] = useState<SandboxRun>();
  const { busy, no, run } = useWait();
  return (
    <div className="ap-within">
      <form
        className="ap-ask-run"
        onSubmit={(e) => {
          e.preventDefault();
          const command = String(new FormData(e.currentTarget).get("command")).trim();
          if (!command || busy) return;
          set(undefined);
          void run(async () => set(await toDo("Run a command in a sandbox", () => appsApi.sandboxExec(app.id, app.name, s.id, { command }))));
        }}
      >
        <div className="ap-typed">
          <input name="command" autoFocus placeholder="node -v" aria-label="Command to run in it" autoComplete="off" autoCapitalize="off" spellCheck={false} />
          <Button type="submit" disabled={busy}>
            <Play />
            {busy ? "Running…" : "Run"}
          </Button>
        </div>
        {no && <Refused {...no} />}
      </form>
      {ran && (
        <>
          <div className="ap-output" role="log" tabIndex={0} aria-label="What it printed">
            {ran.stdout && <p>{ran.stdout.trimEnd()}</p>}
            {ran.stderr && <p data-tone="bad">{ran.stderr.trimEnd()}</p>}
            <p data-tone="roll">{ran.timed_out || ran.exit_code === null ? "It took longer than a minute, so it was stopped." : ran.exit_code ? `It ended with ${ran.exit_code}.` : ran.stdout || ran.stderr ? "Done." : "Done. It printed nothing."}</p>
          </div>
          {ran.truncated && <p className="ap-none">It printed more than 1 MB. The rest wasn&apos;t kept.</p>}
        </>
      )}
    </div>
  );
}
