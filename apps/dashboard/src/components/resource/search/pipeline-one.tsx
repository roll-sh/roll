import { useId, useMemo, useState } from "react";
import { Copy, CopyPlus, Ellipsis, RotateCcw, SquareTerminal, Trash2 } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuTrigger } from "@/components/agents/ui/menu";
import { confirmAction } from "@/components/confirm-dialog";
import { consoleText } from "@/components/search/request-preview";
import { useDraft, useUnsaved } from "@/lib/drafts";
import { copyOrSay } from "@/lib/notice";
import { esJson, esReason, searchApi } from "@/lib/search-api";
import { pipelineFromJson, pipelineToJson, sampleDocs, type Pipeline } from "@/lib/search-pipelines";
import { PlaceTools } from "../named";
import { Choice, Folded } from "../settings";
import { Button, Say } from "../states";
import { useSearch, why } from "./data";
import type { Held } from "./indexes";
import { RunsFor } from "./pipeline-runs";
import { StepList } from "./pipeline-steps";
import { SIMULATE, TryIt, useTry } from "./pipeline-try";
import { bareOf, blank, managed, missing, type Raw, type User } from "./pipelines";

export const pathTo = (id: string) => `/_ingest/pipeline/${encodeURIComponent(id)}`;
/** One that's being written. `doc` is what it's tried on to begin with. */
export type Fresh = { name: string; pipeline: Pipeline; doc?: string };
export const draftOf = (cluster: string, id?: string) => `pipeline:${cluster}:${id === undefined ? "new" : `of ${id}`}`;

const parsed = (raw: Raw) => {
  try {
    return pipelineFromJson(raw);
  } catch {
    return undefined;
  }
};
/** How it is on the server now. Nothing when it isn't there. */
async function readOne(cluster: string, id: string): Promise<Raw | undefined> {
  const r = await searchApi.request(cluster, "GET", pathTo(id));
  if (r.status === 404) return undefined;
  const said = JSON.parse(r.body || "{}") as Record<string, Raw>;
  if (r.status >= 400) throw new Error(esReason(said, r.status));
  return said[id];
}

type Props = {
  /** Left out for a new one. */
  id?: string;
  raw?: Raw;
  fresh?: Fresh;
  /** What it was tried on when it was made. */
  doc?: string;
  types: readonly string[];
  indexes: readonly Held[];
  users: ReadonlyMap<string, readonly User[]>;
  /** Other pipelines that run it. */
  callers: readonly string[];
  again: () => Promise<void>;
  saved: (id: string, doc: string) => void;
  copy: (p: Pipeline, name: string) => void;
  gone: () => void;
};

export function OnePipeline({ id, raw, fresh, doc, types, indexes, users, callers, again, saved, copy, gone }: Props) {
  const { cluster: c, write } = useSearch();
  const first = useMemo(() => (raw ? parsed(raw) : fresh?.pipeline), [raw, fresh]);
  const key = draftOf(c.id, id);
  // `base` is the one it was opened as, so somebody else's change in between shows when it's saved.
  const [draft, keep] = useDraft<{ name: string; pipeline: Pipeline; base: string } | undefined>(`${key}:typed`, () => undefined);
  const now = draft?.pipeline ?? first;
  const name = id ?? draft?.name ?? fresh?.name ?? "";
  const set = (pipeline: Pipeline, called = name) => (say(""), tell(""), keep({ name: called, pipeline, base: draft?.base ?? (raw ? bareOf(raw) : "") }));
  const [json, type] = useState<string>();
  const [broken, tear] = useState("");
  const reason = useId();
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  const [done, tell] = useState("");
  const [turn, next] = useState(0);
  const [skeleton] = useState(() => (first ? blank(first) : ""));
  const trying = useTry(now, doc ?? fresh?.doc ?? skeleton);
  const still = !!raw && managed(raw);
  const body = now && pipelineToJson(now);
  const changed = id === undefined || (!!first && JSON.stringify(body) !== JSON.stringify(pipelineToJson(first)));
  useUnsaved(key, changed && !!draft);

  if (!now || !body) return <Say title="Its steps can't be shown here" action={<Button onClick={() => write(consoleText("PUT", pathTo(name), raw))}>Open in Console</Button>}>They&apos;re written in a way only the engine reads. Console shows them as they are.</Say>;

  const mine = users.get(id ?? "") ?? [];
  const view = json === undefined ? "steps" : "json";
  const did = trying.stale ? undefined : trying.tried?.docs[trying.tried.at]?.steps;
  const undo = () => {
    keep(undefined);
    type(undefined);
    tear("");
    say("");
    next(turn + 1);
    void again();
  };
  const save = async () => {
    if (busy) return;
    const to = name.trim();
    const no = broken || (!to ? "Give it a name first." : /\s/.test(to) ? "Its name can't have spaces in it." : undefined) || [...now.processors, ...now.onFailure].map(missing).find(Boolean);
    if (no) return say(no);
    work(true);
    say("");
    tell("");
    try {
      const there = await readOne(c.id, to);
      if (id === undefined && there) throw new Error(`There's already a pipeline called ${to}.`);
      if (id !== undefined && !there && !(await confirmAction(`Make ${to} again? Somebody deleted it since you opened it.`, { action: "Make it again", danger: false }))) return work(false);
      if (id !== undefined && there && bareOf(there) !== (draft?.base ?? bareOf(raw!)) && !(await confirmAction(`Save yours over it? Somebody changed ${to} since you opened it, and what they changed is lost.`, { action: "Save over it", danger: true }))) {
        say("It isn't saved. To see what somebody else made of it, undo your changes in the menu above.");
        return work(false);
      }
      await esJson(c.id, "PUT", pathTo(to), body);
      await again();
      keep(undefined);
      saved(to, trying.text);
      tell(mine.length ? "Saved, new documents go through it" : "Saved");
    } catch (e) {
      say(why(e));
    }
    work(false);
  };
  const remove = async () => {
    const names = mine.map((u) => u.of.name);
    if (names.length) return say(`${names.length > 1 ? `${names.length} indexes run it` : `${names[0]} runs it`}, so it stays. Stop that under "Runs for" first.`);
    const others = callers.length ? `${callers.join(" and ")} ${callers.length > 1 ? "run it as a step and fail" : "runs it as a step and fails"} without it. ` : "";
    if (!(await confirmAction(`Delete ${name}? ${others}An app that names it when it writes gets an error from then on. It can't be undone.`, { action: "Delete", danger: true }))) return;
    work(true);
    try {
      await esJson(c.id, "DELETE", pathTo(name));
      keep(undefined);
      gone();
      await again();
    } catch (e) {
      say(why(e));
      work(false);
    }
  };
  const docs = sampleDocs(trying.text);
  const request = consoleText("PUT", pathTo(name.trim() || "my-pipeline"), body);
  return (
    <div
      className="se-pipe"
      onKeyDown={(e) => {
        if (e.key !== "Enter" || !(e.metaKey || e.ctrlKey) || !now.processors.length) return;
        e.preventDefault();
        void trying.run();
      }}
    >
      <PlaceTools>
        {!still && (
          <span className="ns-says" role="status">
            {done || (id !== undefined && changed ? "Not saved yet" : "")}
          </span>
        )}
        <Choice
          label="Show it as"
          value={view}
          options={[
            ["steps", "Steps"],
            ["json", "JSON"],
          ]}
          onChange={(v) => {
            if (v === "json") return type(JSON.stringify(body, null, 2));
            if (broken) return say(broken);
            type(undefined);
            next(turn + 1);
          }}
        />
        <Menu>
          <MenuTrigger className="rp-place rp-more" aria-label="More" title="More">
            <Ellipsis />
          </MenuTrigger>
          <MenuPopup align="end">
            {id !== undefined && changed && (
              <MenuItem onClick={undo}>
                <RotateCcw />
                Undo my changes
              </MenuItem>
            )}
            {id !== undefined && (
              <MenuItem onClick={() => copy(now, `${name}-copy`)}>
                <CopyPlus />
                Make a copy
              </MenuItem>
            )}
            <MenuItem onClick={() => void copyOrSay(request)}>
              <Copy />
              Copy as a request
            </MenuItem>
            <MenuItem onClick={() => write(request)}>
              <SquareTerminal />
              Open in Console
            </MenuItem>
            <MenuItem disabled={"error" in docs} onClick={() => "docs" in docs && write(consoleText("POST", `${SIMULATE}?verbose=true`, { pipeline: body, docs: docs.docs }))}>
              <SquareTerminal />
              Open the try in Console
            </MenuItem>
            {!still && (
              <>
                <MenuSeparator />
                <MenuItem onClick={() => (id === undefined ? gone() : void remove())}>
                  <Trash2 />
                  {id === undefined ? "Throw it away" : "Delete it"}
                </MenuItem>
              </>
            )}
          </MenuPopup>
        </Menu>
        {still ? (
          <Button data-main onClick={() => copy(now, `${name.replace(/@/g, "-")}-copy`)}>
            Make a copy
          </Button>
        ) : (
          <Button data-main disabled={busy || !changed} onClick={() => void save()}>
            {busy ? "Saving it" : "Save"}
          </Button>
        )}
      </PlaceTools>
      {wrong && (
        <p className="se-pipewrong" role="alert">
          {wrong}
        </p>
      )}
      <div className="se-pipebody">
        <div>
          {still && <p>The engine made this one and may change it. Make a copy to have your own.</p>}
          {id === undefined && (
            <label>
              Name
              <input className="ls-text" autoFocus={!name} spellCheck={false} autoCapitalize="none" autoComplete="off" placeholder="web-logs" value={name} onChange={(e) => set(now, e.target.value)} />
            </label>
          )}
          {view === "json" ? (
            <label>
              The pipeline as JSON
              <textarea
                className="ls-text"
                rows={24}
                spellCheck={false}
                readOnly={still}
                aria-invalid={!!broken}
                aria-describedby={broken ? reason : undefined}
                value={json}
                onChange={(e) => {
                  type(e.target.value);
                  try {
                    set(pipelineFromJson(JSON.parse(e.target.value)));
                    tear("");
                  } catch (e) {
                    tear(e instanceof SyntaxError ? `That isn't JSON yet: ${e.message}` : why(e));
                  }
                }}
              />
              {broken && (
                <small id={reason} role="alert">
                  {broken}
                </small>
              )}
            </label>
          ) : (
            <>
              {still && now.description && (
                <section>
                  <h3>What it&apos;s for</h3>
                  <p>{now.description}</p>
                </section>
              )}
              {!still && (
                <label>
                  <span>What it&apos;s for<small>shown in the list</small></span>
                  <input className="ls-text" data-words="" value={now.description} onChange={(e) => set({ ...now, description: e.target.value })} />
                </label>
              )}
              <section key={turn}>
                <h3>What&apos;s done to a document</h3>
                <StepList label="Steps" list={now.processors} change={(processors) => set({ ...now, processors })} types={types} did={did} still={still} />
              </section>
              {(!still || !!now.onFailure.length) && (
                <Folded key={`${turn} fails`} title="If a step fails" says={now.onFailure.length ? `${now.onFailure.length === 1 ? "One more step" : `${now.onFailure.length} more steps`}` : "The document is refused"}>
                  <p>Without these, whoever sent the document gets the error and it isn&apos;t stored. With them they&apos;re done instead, and it&apos;s stored.</p>
                  <StepList label="If a step fails" list={now.onFailure} change={(onFailure) => set({ ...now, onFailure })} types={types} did={did} at="on_failure." still={still} />
                </Folded>
              )}
            </>
          )}
          {id !== undefined && <RunsFor id={id} users={mine} all={users} indexes={indexes} again={again} />}
          {!!callers.length && <p>{`${callers.join(", ")} ${callers.length > 1 ? "run" : "runs"} it as a step.`}</p>}
        </div>
        <TryIt of={trying} indexes={indexes} empty={!now.processors.length} bare={trying.text === skeleton} />
      </div>
    </div>
  );
}
