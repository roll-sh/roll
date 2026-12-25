import { useCallback, useEffect, useId, useRef, useState } from "react";
import { FileCode2, FileJson, FileText, Plus, X } from "lucide-react";
import { appsApi } from "@/lib/apps-api";
import { deployFunction, ENTRIES, functionProblem, MAX_FILES, nameProblem, SCHEDULED, STARTER, type FunctionFile } from "@/lib/apps-function";
import { loadParser, mistakesIn, stops, type Mistake } from "@/lib/function-check";
import { useDraft, useUnsaved } from "@/lib/drafts";
import { noticeFailed, showNotice } from "@/lib/notice";
import { confirmAction } from "@/components/confirm-dialog";
import { useMarkBusy } from "@/components/mark-state";
import { AskAdmins } from "../people";
import { Button, Failed, Wait } from "../states";
import { CodeEditor, type CodeHandle } from "./code-editor";
import { inOrder, isDirty, isWritten, markOf, same, sayChanged, takesOf, theirsOf, titleFor, type Held, type Spot } from "./code-model";
import { Trouble } from "./code-trouble";
import { TryIt } from "./code-try";
import { calledBy } from "./data";
import type { Desk } from "./desk";
import { under } from "./model";
import { Environments, useNow } from "./parts";
import { pastStop, stoppedOf } from "./stopped";
import { ago, envName, sentence, span } from "./words";
import "./code.css";

/** A function's own files: read, changed, deployed and tried in one place. */
export function Code({ desk }: { desk: Desk }) {
  // Another environment has files of its own, and its own unsaved ones.
  return <Files key={desk.app.at} desk={desk} />;
}

const entryOf = (files: readonly FunctionFile[]) => files.find((f) => ENTRIES.includes(f.path))?.path ?? files[0]?.path ?? "";
const NONE: never[] = [];
/** As long as somebody types, nothing is marked. */
const PAUSE = 600;

/** What's mistyped in the files, once somebody stopped typing. */
function useMistakes(files: readonly FunctionFile[] | undefined): readonly Mistake[] {
  const [found, set] = useState<{ files: readonly FunctionFile[]; all: Mistake[] }>();
  useEffect(() => {
    if (!files) return;
    let gone = false;
    const id = setTimeout(() => void loadParser().then((p) => !gone && set({ files, all: mistakesIn(p, files) }), () => {}), PAUSE);
    return () => {
      gone = true;
      clearTimeout(id);
    };
  }, [files]);
  return found && found.files === files ? found.all : NONE;
}

function Files({ desk }: { desk: Desk }) {
  const { app, rights, visit, press } = desk;
  const { id, name } = app;
  const env = app.env.value;
  const cron = app.service.value?.run.type === "cron";
  const deploys = app.deploys.value ?? NONE;
  /** In this tab's memory only. */
  const [held, hold] = useDraft<Held | undefined>("code:" + app.at, () => undefined);
  const [wrong, say] = useState<Error>();
  const [no, refuse] = useState("");
  const editor = useRef<CodeHandle>(null);
  const fresh = !!held && !held.base.length;
  // The example nobody typed in yet isn't somebody's work.
  const dirty = !!held && (fresh ? !same(held.files, cron ? SCHEDULED : STARTER) : isDirty(held));
  const busy = app.acting === "code";
  useUnsaved("code:" + app.at, dirty);
  const mistakes = useMistakes(dirty && rights.deploy ? held.files : undefined);

  const read = useCallback(async () => {
    try {
      const { files, deployment } = await appsApi.functionFiles(id, name);
      say(undefined);
      hold((was) => {
        const now = files.length ? files : cron ? SCHEDULED : STARTER;
        return { base: files, from: files.length ? deployment : null, files: now, open: now.some((f) => f.path === was?.open) ? was!.open : entryOf(now) };
      });
    } catch (e) {
      say(e as Error);
    }
  }, [id, name, cron, hold]);
  const has = !!held;
  useEffect(() => {
    if (!has) void read();
  }, [has, read]);

  // Somebody else deployed other files. Nothing of one's own is in the way: they're shown. Otherwise it's said.
  const theirs = held && !busy ? theirsOf(deploys, held.from) : undefined;
  const newer = theirs?.id;
  const [seen, see] = useState<string>();
  /** What somebody else deployed, to look at. One's own stay as they are. */
  const [peek, look] = useState<{ files: readonly FunctionFile[]; from: string | null; open: string }>();
  const [mineStay, keep] = useState<string>();
  useEffect(() => {
    if (newer && !dirty && newer !== seen) {
      see(newer);
      void read();
    }
  }, [newer, dirty, seen, read]);

  const mine = held?.from ? deploys.find((d) => d.id === held.from) : undefined;
  const coming = !!mine && under(mine);
  useMarkBusy(busy || coming);
  const [spot, found] = useState<Spot>();

  // From anywhere in this place, not only from the editor. A dialog that's open keeps its keys.
  const save = useRef(() => {});
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (!(e.metaKey || e.ctrlKey) || e.altKey || e.key.toLowerCase() !== "s" || (e.target as Element).closest?.('[role="dialog"], [role="alertdialog"]')) return;
      e.preventDefault();
      save.current();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  if (!held) return <div className="ap-page fn-page">{wrong ? <Failed what="its files" error={wrong} again={read} /> : <Wait />}</div>;
  const shown = peek ? { ...held, files: peek.files, open: peek.open } : held;
  const file = shown.files.find((f) => f.path === shown.open) ?? shown.files[0];
  const mayType = rights.deploy && !peek;
  // Once its file is typed in, the line it named may be another one.
  const lost = spot && !peek && held.base.find((f) => f.path === spot.path)?.text === held.files.find((f) => f.path === spot.path)?.text ? spot : undefined;
  const typo = (path: string) => (peek ? undefined : mistakes.find((m) => m.path === path));
  const open = (path: string) => (peek ? look({ ...peek, open: path }) : hold({ ...held, open: path }));
  const jump = (to: Spot) => {
    look(undefined);
    hold({ ...held, open: to.path });
    requestAnimationFrame(() => editor.current?.line(to.line));
  };
  const put = (files: readonly FunctionFile[], open = held.open) => {
    refuse("");
    hold({ ...held, files, open });
  };
  const stopped = !!env?.frozen && !rights.past;
  const isMe = (actor: string | null) => !!desk.who(actor).me;
  const byWhom = (actor: string | null) => (actor && calledBy(desk.who(actor))) || "somebody else";
  const seeTheirs = async () => {
    try {
      const { files, deployment } = await appsApi.functionFiles(id, name);
      look({ files, from: deployment, open: files.some((f) => f.path === held.open) ? held.open : entryOf(files) });
    } catch (e) {
      noticeFailed("Couldn't read theirs", e);
    }
  };
  const take = (theirs: { files: readonly FunctionFile[]; from: string | null; open: string }) => {
    const was = held;
    look(undefined);
    hold({ base: theirs.files, from: theirs.from, files: theirs.files, open: theirs.open });
    showNotice({ text: "These are theirs now", action: { label: "Back to mine", run: () => hold(was) } });
  };
  const deploy = async () => {
    if (busy || app.acting || !mayType || stopped) return;
    if (!dirty && !fresh) return showNotice({ text: "Nothing changed since it was deployed" });
    const bad = functionProblem([...held.files]);
    if (bad) return refuse(sentence(bad));
    // It would take the place of one that answers. Without the parser it goes as it is.
    const mistake = await loadParser().then((p) => mistakesIn(p, held.files)[0], () => undefined);
    if (mistake) {
      const { path, line, why, used } = mistake;
      const at = line ? `${path}, line ${line}` : path;
      const goes = !stops(mistake) && (await confirmAction(`${at}: ${why}. ${used ? "roll's check can be wrong about this one." : "None of the files that run seem to use it."}`, { action: "Deploy anyway" }));
      if (!goes) {
        if (line) jump({ path, line });
        else open(path);
        return stops(mistake) ? refuse(`It isn't deployed. ${at}: ${why}.`) : undefined;
      }
    }
    // Read now: what this page last heard can be older than somebody's deploy.
    const over = theirsOf(await appsApi.deploys(id, name).catch(() => deploys), held.from, true);
    if (over && !(await confirmAction(`Deploy your files over the ones ${byWhom(over.person ?? over.actor)} deployed ${isMe(over.person ?? over.actor) ? "from somewhere else " : ""}${ago(over.created_at)}? ${isMe(over.person ?? over.actor) ? "Those" : "Theirs"} stay in Deployments.`, { action: "Deploy mine" }))) return;
    const past = await pastStop(env, rights);
    if (past === undefined) return;
    const sent = held.files;
    const done = await app.act("code", "Couldn't deploy it", () => deployFunction(id, name, [...sent], titleFor(held), past));
    // What was typed while it went up is still there.
    if (done) hold((was) => ({ base: done.files, from: done.deployment.id, files: was!.files === sent ? done.files : was!.files, open: was!.open }));
  };
  save.current = () => void deploy();
  const drop = (f: FunctionFile) => {
    const at = held.files.indexOf(f);
    put(held.files.filter((x) => x !== f), held.open === f.path ? entryOf(held.files) : held.open);
    showNotice({ text: `${f.path} is out of it`, action: { label: "Undo", run: () => hold((was) => was && (was.files.some((x) => x.path === f.path) ? was : { ...was, files: [...was.files.slice(0, at), f, ...was.files.slice(at)] })) } });
  };
  return (
    <div className="ap-page fn-page">
      <div className="ap-bar">
        <Environments desk={desk} />
        <Went desk={desk} held={held} dirty={dirty} />
        <div className="ap-end fn-do">
          {cron && env?.active && rights.deploy && (
            <Button disabled={!!app.acting} title="Its run opens in Jobs" onClick={() => press({ do: "run" })}>
              {app.acting === "run" ? "Starting…" : "Run it now"}
            </Button>
          )}
          {mayType && dirty && !fresh && (
            <Button
              data-quiet=""
              onClick={() => {
                const was = held;
                hold({ ...held, files: held.base, open: held.base.some((f) => f.path === held.open) ? held.open : entryOf(held.base) });
                showNotice({ text: "Back to what was deployed", action: { label: "Undo", run: () => hold(was) } });
              }}
            >
              Undo changes
            </Button>
          )}
          {rights.deploy && (
            <Button data-main={(dirty || fresh) && !peek ? "" : undefined} disabled={!!app.acting || !!peek || stopped || (!dirty && !fresh)} title={env?.frozen ? stoppedOf(env.frozen) : undefined} onClick={() => void deploy()}>
              {busy ? "Sending it…" : stopped ? "Deploys are stopped" : env?.frozen ? "Deploy anyway" : env?.approvals ? "Save and ask" : "Save and deploy"}
              {!stopped && <kbd>⌘S</kbd>}
            </Button>
          )}
        </div>
      </div>
      {no && (
        <p className="fn-note" role="alert">
          {no}
        </p>
      )}
      {peek ? (
        <p className="fn-note" role="status">
          What {theirs ? byWhom(theirs.person ?? theirs.actor) : "somebody else"} deployed. Yours are kept.
          <button type="button" className="an-link" onClick={() => take(peek)}>
            Take these
          </button>
          <button type="button" className="an-link" onClick={() => look(undefined)}>
            Back to mine
          </button>
        </p>
      ) : (
        theirs &&
        dirty &&
        mineStay !== newer && (
          <p className="fn-note" role="alert">
            {isMe(theirs.person ?? theirs.actor) ? "You deployed other files from somewhere else" : `${theirs.actor ? byWhom(theirs.person ?? theirs.actor) : "Somebody else"} deployed other files`} {ago(theirs.created_at)}. {isMe(theirs.person ?? theirs.actor) ? "These" : "Yours"} aren&apos;t touched.
            <button type="button" className="an-link" onClick={() => void seeTheirs()}>
              See theirs
            </button>
            <button type="button" className="an-link" onClick={() => keep(newer)}>
              Keep mine
            </button>
          </p>
        )
      )}
      <div className="fn-main" data-alone={cron || undefined}>
        <nav className="fn-files" aria-label="Files">
          {inOrder(shown.files).map((f) => {
            const mark = markOf(shown, f);
            const Icon = f.path.endsWith(".json") ? FileJson : /\.[cm]?[jt]sx?$/.test(f.path) ? FileCode2 : FileText;
            return (
              <div key={f.path}>
                <button type="button" aria-current={f === file || undefined} title={isWritten(f) ? "package.json, which roll writes for what your files import" : f.path} onClick={() => open(f.path)}>
                  <Icon />
                  <span>{f.path}</span>
                  {lost?.path === f.path || typo(f.path) ? <i data-bad role="img" aria-label={typo(f.path) ? "There's a mistake in here" : "The error is in here"} /> : mark && <i role="img" aria-label={mark} title={mark} />}
                </button>
                {mayType && !ENTRIES.includes(f.path) && !isWritten(f) && (
                  <button type="button" className="fn-out" aria-label={`Take ${f.path} out`} title="Take it out" onClick={() => drop(f)}>
                    <X />
                  </button>
                )}
              </div>
            );
          })}
          {mayType && held.files.length < MAX_FILES && <AddFile files={held.files} add={(path) => { put([...held.files, { path, text: "" }], path); requestAnimationFrame(() => editor.current?.focus()); }} />}
        </nav>
        {file && (
          <CodeEditor
            key={(peek ? "theirs:" : "") + file.path}
            ref={editor}
            path={file.path}
            value={file.text}
            readOnly={!mayType}
            lost={typo(file.path)?.line ?? (lost?.path === file.path ? lost.line : undefined)}
            wrong={typo(file.path)?.why}
            change={(text) => put(held.files.map((f) => (f.path === file.path ? { ...f, text } : f)))}
          />
        )}
        <p className="fn-keys">
          Keys and passwords go in <button type="button" className="an-link" onClick={() => visit("variables")}>Variables</button>
        </p>
        {!cron && <TryIt desk={desk} files={held.base} coming={coming} />}
      </div>
      {mine && !busy && !peek && <Trouble key={mine.id} desk={desk} held={held} mine={mine} jump={jump} found={found} />}
    </div>
  );
}

/** Where these files stand: changed, on their way, or live. */
function Went({ desk, held, dirty }: { desk: Desk; held: Held; dirty: boolean }) {
  const { app, rights } = desk;
  const deploys = app.deploys.value ?? NONE;
  const mine = deploys.find((d) => d.id === held.from);
  const going = !!mine && under(mine);
  const now = useNow(going ? 1000 : null);
  const env = app.env.value;
  const active = env?.active;
  const live = active && deploys.find((d) => d.id === active.id);
  const takes = takesOf(deploys);
  const say = (text: React.ReactNode, tone?: string) => (
    <span className="fn-went" data-tone={tone} role="status">
      {tone && <i className="ap-dot" data-tone={tone} />}
      {text}
    </span>
  );
  if (!rights.deploy)
    return say(
      <span>
        Only to read. <AskAdmins environment={{ name: app.name }} />
      </span>,
    );
  if (env?.frozen && !rights.past) return say(stoppedOf(env.frozen));
  if (going) return say(`On its way, ${span(now - mine.created_at)}${takes ? ` of about ${span(takes)}` : ""}`, "starting");
  const yes = env?.approvals ? (env.approvals === 1 ? ". Somebody else says yes before it's live" : `. ${env.approvals} others say yes before it's live`) : "";
  if (dirty && held.base.length) return say(sayChanged(held) + (env?.frozen ? ". " + stoppedOf(env.frozen) : yes));
  if (mine?.status === "ready")
    return say(
      <span>
        {env?.approvals ? "Waits for a yes before it's live" : "Built, and waits to be put live"}
        <button type="button" className="an-link" onClick={() => desk.visit("deployments", { item: mine.id })}>
          See it
        </button>
      </span>,
      "idle",
    );
  if (!held.base.length) return say(`Not deployed to ${envName(app.name)} yet${yes}`);
  if (live?.trigger === "rollback") return say("An older version is live than these files", "idle");
  return mine?.status === "active" ? say("Live", "online") : null;
}

function AddFile({ files, add }: { files: readonly FunctionFile[]; add: (path: string) => void }) {
  const [path, set] = useState<string>();
  const [no, refuse] = useState("");
  const why = useId();
  const close = () => (set(undefined), refuse(""));
  if (path === undefined)
    return (
      <button type="button" className="fn-add" onClick={() => set("")}>
        <Plus />
        Add a file
      </button>
    );
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        const name = path.trim();
        const bad = nameProblem(name) ?? (files.some((f) => f.path === name) ? `${name} is there already` : null);
        if (bad) return refuse(sentence(bad));
        close();
        add(name);
      }}
    >
      <input
        autoFocus
        aria-label="The new file's name"
        aria-invalid={!!no}
        aria-describedby={no ? why : undefined}
        value={path}
        placeholder="lib/prices.ts"
        autoComplete="off"
        autoCapitalize="off"
        spellCheck={false}
        onChange={(e) => (set(e.target.value), refuse(""))}
        onBlur={() => !path.trim() && close()}
        onKeyDown={(e) => {
          if (e.key !== "Escape") return;
          e.preventDefault();
          e.stopPropagation();
          close();
        }}
      />
      {no && (
        <small id={why} role="alert">
          {no}
        </small>
      )}
    </form>
  );
}
