import { useRef, useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { saveText } from "@/components/secrets/ui";
import { useKnown } from "@/lib/known";
import { sealPair } from "@/lib/agents-seal";
import { saveMine } from "@/lib/only-mine";
import { toDo } from "@/lib/reauth";
import { SECRET_KEY, secretsHealth, type BackupSchedule, type Health, type KeyType, type PasswordClass, type Required, type SecretsApi } from "@/lib/secrets-api";
import { AddButton, AddLine, Line, Lines, Pick, Setting } from "../settings";
import { folderPath, read, useRequired } from "./data";
import { Cancel, Form, Reading, withOwn, type Desk } from "./settings-desk";
import { WhyLine } from "./raw";
import { useWho } from "./who";
import { many, when } from "./words";
import { useShownOnce } from "../here";

const why = (e: unknown) => (e instanceof Error ? e.message : String(e));

type What = "" | KeyType | "password" | "pattern";
const kinds: readonly (readonly [What, string])[] = [
  ["", "Anything"],
  ["url", "An address (URL)"],
  ["int", "A whole number"],
  ["port", "A port"],
  ["bool", "true or false"],
  ["json", "JSON"],
  ["email", "An email address"],
  ["totp", "A one-time code's key"],
  ["password", "A password"],
  ["pattern", "A pattern"],
];
const classes: readonly (readonly [string, string, PasswordClass[]])[] = [
  ["letters-digits", "Letters and digits", ["lower", "upper", "digit"]],
  ["all", "Letters, digits and signs", ["lower", "upper", "digit", "symbol"]],
  ["lower-digits", "Small letters and digits", ["lower", "digit"]],
  ["digits", "Digits", ["digit"]],
];
const isA = (r: Required) => [r.type && kinds.find(([k]) => k === r.type)?.[1], r.password && `Password, ${r.password.length} or more`, r.pattern && `Like ${r.pattern}`].filter(Boolean).join(", ");
const at = (r: Pick<Required, "path" | "key">) => (r.path === "/" ? "" : r.path) + "/" + r.key;

/** Names that count as missing wherever they aren't set, and what their values have to look like. */
export function HasToBeSet({ desk }: { desk: Desk }) {
  const { of, api, kept, project, can } = desk;
  const list = useRequired(project.id);
  const [adding, setAdding] = useState(false);
  const [key, setKey] = useState("");
  const [path, setPath] = useState("/");
  const [kind, setKind] = useState<What>("");
  const [pattern, setPattern] = useState("");
  const [length, setLength] = useState("24");
  const [made, setMade] = useState("letters-digits");
  const [owner, setOwner] = useState("");
  const [note, setNote] = useState("");
  const [wrong, setWrong] = useState("");
  const now = list.value ?? [];
  const write = (all: Required[]) =>
    api.setRequired(all).finally(() => {
      void list.again();
      of.changed();
    });
  /** What somebody else changed stays. Hands over the way back. */
  const put = (change: (now: readonly Required[]) => Required[]) => saveMine({ at: `required in ${project.id}`, read: async () => ({ list: await api.required() }), write, key: at }, change);
  const remove = (r: Required) => {
    let back: () => Promise<unknown> = async () => {};
    void kept.save(async () => (back = await put((now) => now.filter((x) => at(x) !== at(r)))), { say: "Removed", undo: () => back() });
  };
  // The focus goes back to where it was opened from.
  const back = useRef(false);
  const close = () => ((back.current = true), setAdding(false), setKey(""), setKind(""), setPattern(""), setOwner(""), setNote(""), setWrong(""));
  const add = async () => {
    const n = Number(length);
    if (!SECRET_KEY.test(key)) return setWrong("A name has letters, digits and _");
    if (kind === "pattern" && !pattern.trim()) return setWrong("What does it look like?");
    if (kind === "password" && !(Number.isInteger(n) && n >= 8 && n <= 256)) return setWrong("A password has 8 to 256 characters");
    const next: Required = {
      key,
      path: folderPath(path),
      comment: note.trim(),
      ...(kind && kind !== "password" && kind !== "pattern" && { type: kind }),
      ...(kind === "pattern" && { pattern: pattern.trim() }),
      ...(kind === "password" && { password: { length: n, classes: classes.find(([id]) => id === made)![2] } }),
      ...(owner.trim() && { owner: owner.trim() }),
    };
    try {
      const undo = await put((now) => [...now.filter((r) => at(r) !== at(next)), next]);
      close();
      kept.keep(`${key} has to be set everywhere`, () => void kept.save(undo, { say: "Undone" }));
    } catch (e) {
      setWrong(why(e));
    }
  };
  return (
    <Setting hint="Where one isn't set, it's marked as missing.">
      <Lines>
        <Reading of={list} what="what has to be set" />
        {now.map((r) => (
          <Line key={at(r)} label={`${r.key} doesn't have to be set`} remove={can.manage ? () => remove(r) : undefined}>
            <code>{r.key}</code>
            {r.path !== "/" && <span>in {r.path.slice(1)}</span>}
            {r.comment && (
              <span className="ls-less" data-wide title={r.comment}>
                {r.comment}
              </span>
            )}
            <span className="ls-gap" />
            {isA(r) && <span>{isA(r)}</span>}
            {r.owner && <span>{r.owner} has it</span>}
          </Line>
        ))}
        {list.value && !now.length && (
          <Line>
            <span>None yet</span>
          </Line>
        )}
      </Lines>
      {!can.manage || !list.value ? null : adding ? (
        <Form send={() => void add()} close={close}>
          <input autoFocus value={key} onChange={(e) => (setKey(e.target.value.toUpperCase()), setWrong(""))} placeholder="PORT" aria-label="Name" aria-invalid={!!wrong} aria-describedby={wrong ? "sk-required-wrong" : undefined} autoComplete="off" spellCheck={false} />
          {of.folders.length > 0 && <Pick label="Folder" value={path} options={[["/", "In no folder"], ...of.folders.map((f) => [f, `In ${f.slice(1)}`] as const)]} onChange={setPath} />}
          <Pick label="What it is" value={kind} options={kinds} onChange={(k) => (setKind(k), setWrong(""))} />
          {kind === "pattern" && <input value={pattern} onChange={(e) => (setPattern(e.target.value), setWrong(""))} placeholder="[a-z]{2}-[a-z]+-[0-9]" aria-label="Pattern" autoComplete="off" spellCheck={false} />}
          {kind === "password" && (
            <>
              <label className="ls-amount">
                <input value={length} onChange={(e) => (setLength(e.target.value), setWrong(""))} inputMode="numeric" placeholder="24" aria-label="At least this long" />
                <span>or longer</span>
              </label>
              <Pick label="Made of" value={made} options={classes.map(([id, name]) => [id, name] as const)} onChange={setMade} />
            </>
          )}
          <input value={owner} onChange={(e) => setOwner(e.target.value)} placeholder="Who has it" aria-label="Who has it" maxLength={64} autoComplete="off" />
          <input value={note} onChange={(e) => setNote(e.target.value)} placeholder="What it's for" aria-label="What it's for" autoComplete="off" />
          <button className="ls-button">Add</button>
          <Cancel close={close} />
          {wrong && <p id="sk-required-wrong">{wrong}</p>}
        </Form>
      ) : (
        <AddButton autoFocus={back.current} onClick={() => setAdding(true)}>Add a name</AddButton>
      )}
    </Setting>
  );
}

const days = [
  [30, "30 days"],
  [90, "90 days"],
  [365, "A year"],
  [0, "For good"],
] as const;
export function OldValues({ desk }: { desk: Desk }) {
  const { of, api, show, change, kept } = desk;
  const was = of.overview.value!.history_days;
  const set = async (n: number) => {
    const to = n || null;
    // Less than before deletes what's older, and no undo brings that back.
    if (to === null || (was !== null && to > was)) return change<number | null>((history_days) => show({ history_days }), api.setHistoryDays, to, was);
    if (!(await confirmAction(`Keep old values for ${many(to, "day")}? The ones replaced before that are deleted for good. What's set now stays.`, { action: "Keep it to that", danger: true }))) return;
    void kept.save(async () => {
      await api.setHistoryDays(to);
      show({ history_days: to });
      of.changed();
    });
  };
  return <Setting name="Keep them" hint="To look at and go back to. What's set now is never deleted." control={<Pick label="How long old values are kept" value={was ?? 0} options={withOwn<number>(days, was ?? 0, (n) => many(n, "day"))} onChange={(n) => void set(n)} />} />;
}

type Kms = Awaited<ReturnType<SecretsApi["kms"]>>;
const DEPLOYMENT: Record<Health["key"], string> = {
  kms: "It's kept in a key service and never written down.",
  env: "It's in ROLL_SECRET_KEY on every node.",
  file: "It's in a file this server made, secrets.key. Keep a copy, or set ROLL_SECRET_KEY.",
  missing: "There's none, so no value can be opened. Set ROLL_SECRET_KEY.",
};
export function Encryption({ desk }: { desk: Desk }) {
  const { api, kept, base } = desk;
  const kms = useKnown<Kms>(`${base}/kms`, { read: () => read(`${base}/kms`) });
  // Only whoever runs the server is told where its own key is.
  const server = useKnown<Health>("/v1/secrets/health", { read: secretsHealth });
  const { key, data_key: data } = kms.value ?? {};
  const h = server.value;
  const run = (what: () => Promise<unknown>, say: string) => void kept.save(() => what().finally(kms.again), { say });
  return (
    <>
      <Setting
        name="Your own key"
        hint={key ? "Values open only while roll may use it. Take that away in AWS and nobody can open them, roll neither." : "A key in your AWS account that has to agree each time. Without one, roll's key locks them."}
      >
        <Lines>
          <Reading of={kms} what="which key it is" />
          {key && (
            <Line label="Go back to roll's key" remove={() => void confirmAction("Go back to roll's key? Taking your key away then no longer locks anybody out.", { action: "Use roll's key", danger: false }).then((yes) => yes && run(api.removeKms, "roll's key locks them now"))}>
              <code data-wide title={key}>
                {key}
              </code>
              <span className="ls-gap" />
            </Line>
          )}
        </Lines>
        {kms.value && !key && (
          <AddLine hint="arn:aws:kms:eu-west-1:123456789012:key/…" check={(v) => (/^arn:aws[a-z-]*:kms:/.test(v) ? undefined : "It starts with arn:aws:kms:")} add={(v) => run(() => api.setKms(v), "Your key locks them now")}>
            Use your own key
          </AddLine>
        )}
      </Setting>
      {data && (
        <Setting
          name="Lock them again with a new one"
          hint={data.stuck ? `It stopped: ${data.stuck}` : data.left ? `${many(data.left, "value")} left to do.` : `Values stay as they are.${data.rotated_at ? ` Last done ${when(data.rotated_at)}.` : ""}`}
          control={
            <button className="ls-button" disabled={data.left > 0} onClick={() => run(api.rotateDataKey, "They're being locked with a new key")}>
              Make a new key
            </button>
          }
        />
      )}
      {h && (
        <Setting name="This server's key" hint={DEPLOYMENT[h.key]}>
          {(h.resealed !== null || !!h.issuer_pulled?.length) && (
            <Lines>
              {h.resealed !== null && (
                <Line>
                  <span>{h.resealed === "all" ? "It was replaced. The old one can go" : `It's being replaced, ${many(h.resealed, "project")} done`}</span>
                </Line>
              )}
              {h.issuer_pulled?.map((p) => (
                <Line key={p.kid}>
                  <em title={p.kid}>roll replaced its signing key early, {when(p.pulled_at)}. A cloud that was told that key itself needs the new one</em>
                </Line>
              ))}
            </Lines>
          )}
        </Setting>
      )}
    </>
  );
}

const often = [
  [6, "Every 6 hours"],
  [24, "Every day"],
  [168, "Every week"],
] as const;
const keeps = [
  [7, "Keep 7"],
  [30, "Keep 30"],
  [90, "Keep 90"],
] as const;
/** What `roll secrets keygen` prints: 32 bytes of X25519, or 65 of P-256. */
const PUBLIC = /^([A-Za-z0-9_-]{43}|[A-Za-z0-9_-]{87})$/;
const notKey = "That isn't a public key. Make one, if you have none";
export function Backup({ desk }: { desk: Desk }) {
  const { api, kept, base, project } = desk;
  const path = `${base}/backup/schedule`;
  const plan = useKnown<BackupSchedule | null>(path, { read: () => read(path) });
  const buckets = project.resources.filter((r) => r.kind === "bucket").map((r) => r.ref);
  const [form, setForm] = useState<"plan" | "file">();
  const [key, setKey] = useState("");
  const [bucket, setBucket] = useState(buckets[0] ?? "");
  const [every, setEvery] = useState<number>(24);
  const [keep, setKeep] = useState<number>(30);
  const [busy, setBusy] = useState(false);
  const [wrong, setWrong] = useState("");
  const who = useWho();
  const p = plan.value;
  // A backup that was brought back stops the ones it had set up.
  const stuck = p && (p.paused_why ?? p.last_error);
  const restored = !!stuck && /^restored /.test(stuck);
  /** The file of the pair that was made here, for as long as this form is open. */
  const [made, setMade] = useShownOnce<{ file: string; secret: string; public: string }>("the key pair");
  const give = (k: { file: string; secret: string }) => saveText(k.file, k.secret);
  /** Made in this browser: roll only ever gets the public one. */
  const pair = async () => {
    try {
      const k = { file: `${project.name}-backup.key`, ...(await sealPair()) };
      give(k);
      setMade(k);
      setKey(k.public);
      setWrong("");
    } catch (e) {
      setWrong(why(e));
    }
  };
  const close = () => (setForm(undefined), setWrong(""), setMade(undefined));
  const open = (what: "plan" | "file") => {
    if (p) [setKey(p.recipient), setBucket(p.bucket), setEvery(p.every_hours), setKeep(p.keep)];
    setWrong("");
    setMade(undefined);
    setForm(what);
  };
  const send = async () => {
    if (!PUBLIC.test(key.trim())) return setWrong(notKey);
    if (form === "plan" && !bucket) return setWrong("Which bucket?");
    setBusy(true);
    try {
      if (form === "file") {
        saveText(`${project.name}-${new Date().toISOString().slice(0, 10)}.backup`, JSON.stringify(await toDo(`Make a backup of ${project.name}'s secrets`, () => api.backup(key.trim())), null, 2), "application/json");
        kept.keep("Downloaded");
      } else {
        const was = p && { bucket: p.bucket, recipient: p.recipient, every_hours: p.every_hours, keep: p.keep };
        await toDo(`Back up ${project.name}'s secrets`, () => api.setBackupSchedule({ bucket, recipient: key.trim(), every_hours: every, keep }));
        kept.keep("Backed up from now on", () => void kept.save(() => (was ? api.setBackupSchedule(was) : api.deleteBackupSchedule()).finally(plan.again), { say: "Undone" }));
      }
      close();
    } catch (e) {
      setWrong(why(e));
    }
    setBusy(false);
    void plan.again();
  };
  const keyField = (
    <>
      <input autoFocus value={key} onChange={(e) => (setKey(e.target.value), setWrong(""), setMade(undefined))} placeholder="Your public key" aria-label="Your public key" aria-invalid={!!wrong} aria-describedby={wrong ? "sk-backup-wrong" : undefined} autoComplete="off" spellCheck={false} />
      {!key && (
        <button className="ls-button" type="button" onClick={() => void pair()}>
          Make one
        </button>
      )}
    </>
  );
  const madeNow = made && (
    <p data-calm role="status">
      {made.file} was downloaded. Only it opens your backups, and roll doesn't have it, so keep it safe.{" "}
      <button className="sk-link" type="button" onClick={() => give(made)}>
        Download it again
      </button>
    </p>
  );
  const rest = (verb: string) => (
    <>
      <button className="ls-button" disabled={busy}>
        {busy ? "One moment…" : verb}
      </button>
      <Cancel close={close} />
      {wrong && <p id="sk-backup-wrong">{wrong}</p>}
      {madeNow}
    </>
  );
  const command = `roll secrets -p ${project.name} restore ${project.name}.backup --key <your key file>`;
  return (
    <>
      <Setting name="Back up by itself" hint="Everything, into a bucket, locked with your key. Only you can open it, roll can't.">
        <Lines>
          <Reading of={plan} what="the backups" />
          {p && (
            <Line label="Stop the backups" remove={() => void confirmAction("Stop the backups? The ones that were made stay in the bucket.", { action: "Stop", danger: false }).then((yes) => void (yes && kept.save(() => api.deleteBackupSchedule().finally(plan.again), { say: "Backups are off", undo: () => api.setBackupSchedule({ bucket: p.bucket, recipient: p.recipient, every_hours: p.every_hours, keep: p.keep }).finally(plan.again) })))}>
              <b data-wide>{p.bucket}</b>
              {stuck ? <em>{restored ? "Off since a backup was brought back" : p.paused_why ? "Stopped" : "The last one didn't work"}</em> : <span>{p.last_at ? `Last ${when(p.last_at)}` : "The first is on its way"}</span>}
              <span className="ls-gap" data-parts />
              <span>
                {often.find(([h]) => h === p.every_hours)?.[1] ?? `Every ${many(p.every_hours, "hour")}`}, keeps {p.keep}
              </span>
              <button className="ls-button" data-quiet onClick={() => open("plan")}>
                Change
              </button>
            </Line>
          )}
          {!restored && <WhyLine of={stuck} about={{ who, what: `the ${p?.bucket} bucket` }} />}
        </Lines>
        {form === "plan" ? (
          <Form send={() => void send()} close={close}>
            {keyField}
            {buckets.length > 0 ? <Pick label="Bucket" value={bucket} options={(buckets.includes(bucket) ? buckets : [bucket, ...buckets]).map((b) => [b, b] as const)} onChange={setBucket} /> : <input value={bucket} onChange={(e) => (setBucket(e.target.value), setWrong(""))} placeholder="Bucket" aria-label="Bucket" autoComplete="off" spellCheck={false} />}
            <Pick<number> label="How often" value={every} options={withOwn<number>(often, every, (n) => `Every ${many(n, "hour")}`)} onChange={setEvery} />
            <Pick<number> label="How many are kept" value={keep} options={withOwn<number>(keeps, keep, (n) => `Keep ${n}`)} onChange={setKeep} />
            {rest(p ? "Save" : "Start")}
          </Form>
        ) : (
          plan.value === null && <AddButton onClick={() => open("plan")}>Start backing up</AddButton>
        )}
      </Setting>
      <Setting
        name="Download one now"
        hint="One file with everything in it, locked with your key."
        control={
          form !== "file" && (
            <button className="ls-button" onClick={() => open("file")}>
              Download
            </button>
          )
        }
      >
        {form === "file" && (
          <Form send={() => void send()} close={close}>
            {keyField}
            {rest("Download")}
          </Form>
        )}
      </Setting>
      <Setting name="Bring one back" hint={<>Into a project without secrets, from your terminal: <code>{command}</code></>} />
    </>
  );
}
