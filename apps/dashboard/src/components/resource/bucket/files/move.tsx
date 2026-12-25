import { useEffect, useId, useState } from "react";
import { CornerLeftUp, Folder, FolderPlus, Lock } from "lucide-react";
import { ShellDialog } from "@/components/lazy-dialogs";
import { formatBytes } from "@/lib/roll-api";
import { storageApi, type Bucket, type MoveAsk, type MovePlan } from "@/lib/storage-api";
import { useOpenCard } from "../../open";
import { AskAdmins } from "../../people";
import { Choice } from "../../settings";
import { Button } from "../../states";
import { asked, why } from "../data";
import { nameOf, within } from "../folder";
import { keeps } from "./doing";
import { about, said, wrongName, type Moves } from "./moves";
import { useListing, type Item, type Shelf } from "./shelf";
import { inside } from "./tree";
import { some } from "./words";

export type Moving = { item: Item; /** Only its name, where it is, or a second one of it. */ how: "name" | "place" | "copy" };
type Props = { of: Moving; bucket: Bucket; shelf: Shelf; moves: Moves; open: boolean; close: () => void; gone: () => void };

/** Another name for a folder or a file, or another place. It says what that does before anything moves. */
export function MoveIt({ of: { item, how: asks }, bucket: b, shelf, moves, open, close, gone }: Props) {
  const { can } = useOpenCard();
  const only = asks === "copy";
  const how = only ? "place" : asks;
  const tail = item.dir ? "/" : "";
  const [name, type] = useState(item.name);
  const [into, setInto] = useState(within(item.path));
  const [copy, setCopy] = useState(only);
  const [replace, setReplace] = useState(false);
  const [state, set] = useState<{ busy?: boolean; wrong?: string }>({});
  const field = useId();
  // Where nothing was typed after the last `/`, a folder is meant all the same.
  const place = into.trim().replace(/^\/+/, "").replace(/([^/])$/, "$1/");
  const to = how === "name" ? within(item.path) + name.trim() + tail : place + (copy ? name.trim() : item.name) + tail;
  const bad = (how === "name" || copy) && name.includes("/") ? "A name can't have a / in it" : wrongName(item.path, to, copy);
  const still = bad === "";
  const plan = usePlan(b.name, bad === undefined ? { from: item.path, to, copy } : null);
  const p = plan.value;
  // A file has only the one name, so where it's taken there's nothing to leave.
  const over = replace || (!item.dir && !!p?.taken);
  const opens = !!p && p.opens !== false;
  const barred = (opens || Object.values(p?.rules.goes ?? {}).includes("public")) && !can.manage;
  // Every name in it is taken there, and those files are to stay.
  const none = item.dir && !over && !!p?.taken && !p.taken_more && p.taken === p.files;
  const ready = !!p && !none && !barred && !moves.going && !state.busy;
  const verb = how === "name" ? "Rename" : copy ? "Copy" : "Move";

  const go = async () => {
    if (!ready) return;
    set({ busy: true });
    try {
      await moves.start({ from: item.path, to, copy, on_taken: over ? "replace" : "skip", ...(opens && { public: true }) });
      close();
    } catch (e) {
      set({ wrong: why(e) });
    }
  };
  const change = <T,>(to: (v: T) => void) => (v: T) => (to(v), set({}));
  const named = (
    <label className="bm-field">
      <span>{copy ? "Name of the copy" : "New name"}</span>
      <input
        autoFocus={how === "name"}
        value={name}
        aria-invalid={!!bad || undefined}
        aria-describedby={field}
        spellCheck={false}
        autoComplete="off"
        // What it's called, and not what kind of file it is.
        onFocus={(e) => e.currentTarget.setSelectionRange(0, item.dir || item.name.lastIndexOf(".") < 1 ? item.name.length : item.name.lastIndexOf("."))}
        onChange={(e) => change(type)(e.target.value)}
      />
    </label>
  );
  return (
    <ShellDialog
      open={open}
      onClose={close}
      onExited={gone}
      busy={state.busy}
      title={`${only ? "Copy" : how === "name" ? "Rename" : "Move or copy"} ${item.name}`}
      footer={
        <>
          <Button disabled={state.busy} onClick={close}>
            Cancel
          </Button>
          <Button className="bx-yes" data-main={!opens || undefined} data-danger={opens || undefined} disabled={!ready} onClick={() => void go()}>
            {opens ? `${verb} and let anyone open ${item.dir ? "them" : "it"}` : over && p?.taken ? `${verb} and replace` : verb}
          </Button>
        </>
      }
    >
      <form
        className="bm"
        onSubmit={(e) => {
          e.preventDefault();
          // Opening files to anyone takes the button, which says so.
          if (!opens) void go();
        }}
      >
        {how === "place" && (
          <>
            {!only && (
              <Choice
                label="Move or copy"
                value={copy ? "copy" : "move"}
                options={[
                  ["move", "Move"],
                  ["copy", "Copy"],
                ]}
                onChange={(v) => change(setCopy)(v === "copy")}
              />
            )}
            <Where shelf={shelf} bucket={b.name} item={item} copy={copy} text={into} type={change(setInto)} place={place} />
          </>
        )}
        {(how === "name" || copy) && named}
        <div className="bm-says" id={field} aria-live="polite">
          {bad ? (
            <p data-bad>{bad}.</p>
          ) : still ? (
            <p>{how === "name" ? `It's in ${said(within(item.path)) || b.name}, and stays there.` : "It's there now. Choose another folder."}</p>
          ) : plan.error ? (
            <p data-bad>{why(plan.error)}</p>
          ) : (
            p && (
              <>
                <p>
                  {item.dir && (p.files === null ? "Its files aren't counted yet. " : `${some(p.files, "file")}, ${formatBytes(p.bytes ?? 0)}. `)}
                  {how === "place" && (
                    <>
                      {copy ? "The copy will be" : `${item.dir && p.files !== 1 ? "They" : "It"} will be`} at <code>{said(to)}</code>.
                    </>
                  )}
                </p>
                {about(p, { from: item.path, to, copy }).map((s) => (
                  <p key={s.text} data-bad={s.bad || undefined}>
                    {s.text}
                  </p>
                ))}
                {p.taken > 0 && (
                  <div className="bm-taken">
                    <p>
                      {item.dir ? `${p.taken.toLocaleString("en-US")}${p.taken_more ? " or more" : ""} ${p.taken === 1 ? "name is" : "names are"} taken there. ` : `There's a ${nameOf(to)} there. `}
                      {over ? `${p.taken === 1 && !p.taken_more ? "The file that's there now" : "The files that are there now"} ${kept(b, p.taken === 1 && !p.taken_more)}.` : none ? `So nothing would ${copy ? "be copied" : "move"}.` : `${p.taken === 1 && !p.taken_more ? "That file stays" : "Those files stay"} here.`}
                    </p>
                    {item.dir && (
                      <Choice
                        label="Where a name is taken"
                        value={replace ? "replace" : "skip"}
                        options={[
                          ["skip", copy ? "Leave them out" : "Leave them here"],
                          ["replace", "Replace"],
                        ]}
                        onChange={(v) => setReplace(v === "replace")}
                      />
                    )}
                  </div>
                )}
                {barred && (
                  <p>
                    {opens ? "Letting anyone open files" : "Moving a folder that's public by its own rule"} is an admin&apos;s to do. <AskAdmins />
                  </p>
                )}
              </>
            )
          )}
          {moves.going && <p>Something is being moved in {b.name} already. It&apos;s one at a time.</p>}
          {state.wrong && <p data-bad>{state.wrong}</p>}
        </div>
        <button type="submit" hidden />
      </form>
    </ShellDialog>
  );
}
/** What becomes of a file something else takes the name of. */
const kept = (b: Bucket, one: boolean) => (b.versioning === "Enabled" ? (one ? "stays as an older version" : "stay as older versions") : keeps(b) ? `${one ? "goes" : "go"} to the trash for ${some(b.recover_days, "day")}` : `${one ? "is" : "are"} gone for good then`);

/** What it would do, asked a moment after the last key. Nothing moves by asking. */
function usePlan(bucket: string, ask: MoveAsk | null) {
  const of = ask && JSON.stringify(ask);
  const [got, set] = useState<{ of: string | null; value?: MovePlan; error?: Error }>({ of: null });
  useEffect(() => {
    if (!of) return;
    let gone = false;
    const id = setTimeout(() => {
      asked(storageApi.planMove(bucket, JSON.parse(of) as MoveAsk)).then(
        (value) => gone || set({ of, value }),
        (error: Error) => gone || set({ of, error }),
      );
    }, 220);
    return () => {
      gone = true;
      clearTimeout(id);
    };
  }, [bucket, of]);
  return got.of === of && of ? got : { of };
}

/** The folder it goes in: typed, or walked to. One that isn't there is made by what goes in it. */
function Where({ shelf, bucket, item, copy, text, type, place }: { shelf: Shelf; bucket: string; item: Item; copy: boolean; text: string; type: (v: string) => void; place: string }) {
  const at = text.slice(0, text.lastIndexOf("/") + 1);
  const rest = text.slice(at.length).toLowerCase();
  const list = useListing(shelf, inside(at));
  const folders = list.items.filter((i) => i.dir && i.name.toLowerCase().includes(rest));
  const known = !place || place === at || list.items.some((i) => i.path === place);
  // The top is always there. Any other folder is there when something is in it.
  const fresh = list.heard && !list.more && (place === at ? !!at && !list.items.length && !list.hidden.objects && !list.hidden.prefixes : !known);
  return (
    <div className="bm-where">
      <label className="bm-field">
        <span>{copy ? "Folder for the copy" : "Folder"}</span>
        <input autoFocus value={text} placeholder={`The top of ${bucket}`} spellCheck={false} autoComplete="off" onChange={(e) => type(e.target.value)} />
        {fresh && (
          <small>
            <FolderPlus />
            New
          </small>
        )}
      </label>
      <div className="bm-folders" role="group" aria-label={"Folders in " + (said(at) || bucket)}>
        {at && (
          <button type="button" onClick={() => type(within(at))}>
            <CornerLeftUp />
            {nameOf(within(at)) || bucket}
          </button>
        )}
        {folders.slice(0, 300).map((f) => (
          <button type="button" key={f.path} disabled={f.path === item.path} title={f.path} onClick={() => type(f.path)}>
            <Folder />
            <span>{f.name}</span>
            {!f.open && <Lock aria-label="Private" />}
          </button>
        ))}
        {!folders.length && <p>{list.error ? "Couldn't read its folders" : !list.heard ? "" : rest ? "No folder is called that yet" : "No folders in it"}</p>}
      </div>
    </div>
  );
}

/** What's moving now, whoever began it, and how far it is. */
export function MovingNow({ moves, failed }: { moves: Moves; failed: (e: unknown) => void }) {
  const { can } = useOpenCard();
  const m = moves.going;
  if (!m) return null;
  const what = m.from === null ? (m.copy ? "Copying private files" : "Moving private files") : m.undoes ? `Moving ${nameOf(m.to!)} back` : `${m.copy ? "Copying" : "Moving"} ${nameOf(m.from)} to ${said(m.to!)}`;
  return (
    <div className="bx-tray" role="status">
      <div>
        <span>
          {what}
          <small>
            {m.of === null ? `${some(m.done, "file")} so far` : `${m.done.toLocaleString("en-US")} of ${some(m.of, "file")}`}, by {m.by.person ?? m.by.name}
          </small>
        </span>
        {can.change && (
          <button className="rp-place" title="What moved stays moved, and can be undone" onClick={() => void moves.stop(m.id).catch(failed)}>
            Stop
          </button>
        )}
        <i style={{ transform: `scaleX(${m.of ? m.done / m.of : 0})` }} />
      </div>
    </div>
  );
}
