import { useState } from "react";
import { Folder } from "lucide-react";
import { Switch } from "@/components/agents/ui/switch";
import { formatBytes } from "@/lib/roll-api";
import { lifecycleExtras, lifecycleHasAction, RECOVER_OPTIONS, retentionLabel, type LifecycleRule } from "@/lib/storage-api";
import { useOpenCard } from "../../open";
import { AskAdmins } from "../../people";
import { AddButton, Choice, Line, Lines, Pick, Setting } from "../../settings";
import { isOlder, useHere } from "../data";
import { some } from "../files/words";
import { useChange, type Kept } from "./change";
import { mayPause, mayShorten, sure, UPLOADS_END } from "./goes";
import { ANY_START, daysOf, Field, Form, Is, Row, startOf, startSaid } from "./parts";

const daysIn = (n: number) => (n ? some(n, "day") : "Off");

/** What happens to files that are deleted, replaced or old. */
export function OldFiles({ kept }: { kept: Kept }) {
  const { bucket: b } = useHere();
  const { can } = useOpenCard();
  const { change } = useChange(kept);
  /** The next sweep goes by it for what's in the trash already, so a shorter time says what goes first. */
  const keepFor = async (recover_days: number) => {
    const now = recover_days ? `Deleted files are kept for ${some(recover_days, "day")}` : "The trash is off";
    if (recover_days > b.recover_days) return change({ recover_days }, `${now}${b.recover_days ? ". That helps only what's still in the trash" : " from now on"}`);
    const goes = await mayShorten(b, recover_days);
    if (goes !== null) await change({ recover_days }, goes ? `${now}. Choosing ${some(b.recover_days, "day")} again saves only what hasn't gone yet` : now, undefined, goes);
  };
  const options = [...new Set([...RECOVER_OPTIONS, b.recover_days])].sort((x, y) => x - y).map((d) => [d, daysIn(d)] as const);
  return (
    <>
      <Setting
        name="Trash"
        hint={b.recover_days ? `A deleted file can be brought back for ${some(b.recover_days, "day")}. It's paid for until then${b.trash_bytes ? `: ${formatBytes(b.trash_bytes).replace(" ", "\u00a0")} now` : ""}.` : b.versioning === "Enabled" ? "What's deleted from the list stays as an older version. A version that's deleted is gone at once." : "What's deleted or replaced is gone at once."}
        control={
          can.manage ? (
            <Pick
              label="Days in the trash"
              value={b.recover_days}
              options={options}
              onChange={keepFor}
            />
          ) : (
            <Is>{daysIn(b.recover_days)}</Is>
          )
        }
      />
      <ByAge kept={kept} />
      <Versions kept={kept} />
    </>
  );
}

function Versions({ kept }: { kept: Kept }) {
  const { bucket: b } = useHere();
  const { can } = useOpenCard();
  const { change } = useChange(kept);
  const lock = b.object_lock;
  const holds = retentionLabel(lock)?.split(",")[0];
  const now = b.versions ? ` ${some(b.versions, "version")}, ${formatBytes(b.version_bytes)}, kept now.` : "";
  return (
    <Setting
      name="Older versions"
      hint={
        lock ? (
          <>
            Always kept, since this bucket locks them.{now} {holds ? (lock.mode === "COMPLIANCE" ? `Nobody can delete a new version for ${holds}.` : `A new version can't be deleted for ${holds}, except by who may lift that.`) : "How long is set with each upload."}
          </>
        ) : b.versioning === "Enabled" ? (
          `What a file was before it's replaced or deleted is kept, and paid for like a file.${now}`
        ) : b.versioning ? (
          `Paused: a file saved since then ${b.recover_days ? "goes to the trash" : "is gone at once"} when it's replaced.${now}`
        ) : (
          "What a file was before it's replaced can be kept, and is paid for like a file. Once it's on it can be paused, not turned off."
        )
      }
      control={
        lock ? (
          <Is>Kept</Is>
        ) : !can.manage ? (
          <Is>{b.versioning === "Enabled" ? "Kept" : b.versioning ? "Paused" : "Not kept"}</Is>
        ) : b.versioning ? (
          <Choice
            label="Older versions"
            value={b.versioning}
            options={[
              ["Enabled", "Kept"],
              ["Suspended", "Paused"],
            ]}
            onChange={async (versioning) => {
              if (versioning === "Enabled" || (await mayPause(b))) await change({ versioning }, versioning === "Enabled" ? "Older versions are kept" : "Paused. The ones there stay");
            }}
          />
        ) : (
          <button type="button" className="ls-button" onClick={() => void change({ versioning: "Enabled" }, "Older versions are kept from now on")}>
            Keep them
          </button>
        )
      }
    />
  );
}

const taken = (now: string) => `${now}. Taking it back doesn't bring back what it deletes`;
let seq = 0;
const fresh = (): LifecycleRule => ({ id: `rule-${Date.now().toString(36)}${seq++}`, prefix: "", enabled: true, expire_days: null, abort_multipart_days: null });
/** What a rule does, said in its line. */
function says(r: LifecycleRule) {
  return [r.expire_days != null && `files after ${some(r.expire_days, "day")}`, r.noncurrent_days != null && `older versions after ${some(r.noncurrent_days, "day")}`, r.abort_multipart_days != null && `unfinished uploads after ${some(r.abort_multipart_days, "day")}`, ...lifecycleExtras(r)].filter(Boolean).join(", ");
}

function ByAge({ kept }: { kept: Kept }) {
  const { bucket: b } = useHere();
  const { can } = useOpenCard();
  const { change, put } = useChange(kept);
  /** The one that's open, by its id; `""` is a new one. */
  const [open, show] = useState<string | null>(null);
  const [asking, ask] = useState("");
  const rules = b.lifecycle;
  const hidden = rules.some((r) => r.prefix_hidden);
  const edits = can.manage && !hidden;
  const save = async (r: LifecycleRule) => {
    if (!lifecycleHasAction(r)) throw new Error("Say after how many days something goes");
    const was = rules.find((o) => o.id === r.id);
    const goes = await sure(b, r, was);
    if (goes === null) return false;
    await put({ lifecycle: was ? rules.map((o) => (o === was ? r : o)) : [...rules, r] }, goes ? taken("Rule saved") : "Rule saved", goes);
  };
  const sentence = (r: LifecycleRule) => says(r).replace(/^./, (c) => c.toUpperCase());
  return (
    <Setting name="Delete by age" hint={rules.length ? (isOlder() ? "What's older than this goes by itself." : "Once a day, what's older than this goes.") : "Files in a folder can go by themselves once they're old."}>
      {rules.length > 0 && (
        <Lines>
          {rules.map((r) =>
            open === r.id ? (
              <li key={r.id}>
                <RuleForm of={r} close={() => show(null)} save={save} versioned={b.versioning !== null} />
              </li>
            ) : (
              <Line key={r.id} label="Remove this rule" remove={edits ? () => void change({ lifecycle: rules.filter((o) => o !== r) }, "Rule removed") : undefined}>
                <Folder />
                <b data-wide title={startSaid(r.prefix)}>
                  {r.prefix_hidden ? "A private folder" : startSaid(r.prefix) || "Everything"}
                </b>
                <span className="bs-below" data-wide title={sentence(r)}>
                  {sentence(r)}
                </span>
                <span className="ls-gap" />
                {edits ? (
                  <>
                    <button type="button" className="ls-button" data-quiet onClick={() => show(r.id)}>
                      Change
                    </button>
                    <Switch
                      size="sm"
                      checked={r.enabled}
                      disabled={asking === r.id}
                      aria-label={`The rule for ${startSaid(r.prefix) || "everything"}`}
                      onCheckedChange={async (enabled) => {
                        ask(r.id);
                        const goes = await sure(b, { ...r, enabled }, r);
                        ask("");
                        if (goes !== null) await change({ lifecycle: rules.map((o) => (o === r ? { ...r, enabled } : o)) }, goes ? taken("The rule is on") : enabled ? "The rule is on" : "The rule is paused", undefined, goes);
                      }}
                    />
                  </>
                ) : (
                  !r.enabled && <span>Paused</span>
                )}
              </Line>
            ),
          )}
        </Lines>
      )}
      {can.manage && hidden && (
        <p className="bs-says">
          One of them is for a private folder, so changing them takes the right to open private files. <AskAdmins />
        </p>
      )}
      {edits && (open === "" ? <RuleForm of={fresh()} close={() => show(null)} save={save} versioned={b.versioning !== null} /> : <AddButton onClick={() => show("")}>Add a rule</AddButton>)}
    </Setting>
  );
}

function RuleForm({ of, save, close, versioned }: { of: LifecycleRule; save: (r: LifecycleRule) => Promise<unknown>; close: () => void; versioned: boolean }) {
  const [rule] = useState(of);
  const [folder, setFolder] = useState(startSaid(rule.prefix));
  const text = (n: number | null | undefined) => (n == null ? "" : String(n));
  const [files, setFiles] = useState(text(rule.expire_days));
  const [versions, setVersions] = useState(text(rule.noncurrent_days));
  const [uploads, setUploads] = useState(text(rule.abort_multipart_days));
  const extras = lifecycleExtras(rule);
  return (
    <Form does="Save" close={close} save={() => Promise.resolve().then(() => save({ ...rule, prefix: startOf(folder), expire_days: daysOf(files), noncurrent_days: daysOf(versions), abort_multipart_days: daysOf(uploads) }))}>
      <Row name="In">
        <Field first name="Folder" value={folder} set={setFolder} hint={ANY_START} />
      </Row>
      <Row name="Files go after">
        <Field name="Days until files go" value={files} set={setFiles} hint="Never" unit="days" />
      </Row>
      {versioned && (
        <Row name="Older versions go after">
          <Field name="Days until older versions go" value={versions} set={setVersions} hint="Never" unit="days" />
        </Row>
      )}
      <Row name="Unfinished uploads go after">
        <Field name="Days until unfinished uploads go" value={uploads} set={setUploads} hint={String(UPLOADS_END)} unit="days" />
      </Row>
      {extras.length > 0 && <p className="bs-says">Set through S3, and stays as it is: {extras.join(", ")}.</p>}
    </Form>
  );
}
