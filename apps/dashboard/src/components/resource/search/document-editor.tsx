import { useEffect, useId, useMemo, useRef, useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { useLeaveGuard } from "@/lib/drafts";
import { formatJson, idProblem, parseDocument } from "@/lib/search-docs";
import { Beside } from "../beside";
import { Button } from "../states";
import { Changed, changesOf, merged } from "./conflict";
import { why } from "./data";
import { read as readable } from "./documents";

type Props = {
  title: string;
  /** What it is now. A new one is given an id. */
  text?: string;
  /** Throws why it wasn't taken, and `Changed` when somebody else was first. */
  save: (id: string, text: string) => Promise<void>;
  /** Of one that's changed: how it is now, which the next save is then of. Null when it's deleted. */
  newest?: () => Promise<string | null>;
  close: () => void;
};
/** Somebody else was first: `base` is what both began with. */
type Clash = { base: string; theirs?: string | null; failed?: string };

const valid = (text: string) => {
  try {
    return !!parseDocument(text);
  } catch {
    return false;
  }
};
const shown = (v: string | undefined) => (v === undefined ? <i>no such field</i> : v === "" ? <i>empty</i> : readable(v));

/** One document as JSON, sent exactly as it's typed. */
export function DocumentEditor({ title, text, save, newest, close }: Props) {
  const first = text ?? "{\n  \n}";
  const [typed, type] = useState(first);
  const [id, name] = useState("");
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  const [clash, meet] = useState<Clash>();
  const area = useRef<HTMLTextAreaElement>(null);
  const said = useId();
  const changed = typed !== first || !!id;
  useLeaveGuard(changed);
  // Only when it opens: the list it stands beside may be read again meanwhile.
  const new_ = !text;
  useEffect(() => {
    area.current?.focus();
    if (new_) area.current?.setSelectionRange(4, 4);
  }, [new_]);
  const leave = async () => {
    if (!busy && (!changed || (await confirmAction("Leave it as it was? What you typed here isn't saved.", { action: "Leave", keep: "Keep typing", danger: false })))) close();
  };
  const theirs = clash?.theirs;
  const right = useMemo(() => valid(typed), [typed]);
  const differs = useMemo(() => (theirs && right ? changesOf(clash!.base, typed, theirs) : []), [theirs, right, clash, typed]);
  const look = async (base: string) => {
    try {
      const now = await newest!();
      meet({ base, theirs: now === null ? null : formatJson(now) });
    } catch (e) {
      meet({ base, failed: why(e) });
    }
  };
  const send = async () => {
    if (busy) return;
    work(true);
    say("");
    try {
      const doc = parseDocument(typed);
      const not = idProblem(id.trim());
      if (not) throw new Error("An id can't be only dots.");
      await save(id.trim(), doc);
    } catch (e) {
      if (e instanceof Changed && newest) await look(theirs ?? clash?.base ?? first);
      else say(why(e));
      work(false);
    }
  };
  return (
    <Beside title={title} close={() => void leave()}>
      <div className="se-edit">
        {!text && (
          <label>
            Id
            <input className="ls-text" placeholder="Made for you when empty" spellCheck={false} autoComplete="off" value={id} onChange={(e) => name(e.target.value)} />
          </label>
        )}
        {clash && (
          <div className="se-clash" role="alert">
            {clash.failed ? (
              <p>
                Somebody changed it since you opened it. What you typed is still here. How it is now couldn&apos;t be read: {clash.failed}{" "}
                <button type="button" className="se-again" disabled={busy} onClick={() => (work(true), void look(clash.base).finally(() => work(false)))}>
                  Try again
                </button>
              </p>
            ) : theirs === null ? (
              <p>Somebody deleted it since you opened it. What you typed is still here, and saving makes it again.</p>
            ) : (
              <>
                <p>
                  {!right
                    ? "Somebody changed it since you opened it. What they changed shows once this is valid JSON again."
                    : !differs.length
                      ? "Somebody changed it since you opened it. All of it is in yours now."
                      : differs.every((d) => d.both)
                        ? "Both of you changed this. Saving puts yours in."
                        : "Somebody changed this since you opened it. What you typed is still here."}
                </p>
                <ul>
                  {differs.map((d) => (
                    <li key={d.name}>
                      <b>{d.name}</b>
                      <span title={d.theirs}>{shown(d.theirs)}</span>
                      {d.both && <small title={d.yours}>Yours: {shown(d.yours)}</small>}
                    </li>
                  ))}
                </ul>
                {differs.some((d) => !d.both) && (
                  <Button type="button" onClick={() => type(merged(clash.base, typed, theirs!))}>
                    Add {differs.filter((d) => !d.both).length === 1 ? "it" : "them"} to yours
                  </Button>
                )}
              </>
            )}
          </div>
        )}
        <textarea
          ref={area}
          aria-label="The document as JSON"
          aria-invalid={!!wrong}
          aria-describedby={wrong ? said : undefined}
          spellCheck={false}
          value={typed}
          onChange={(e) => (type(e.target.value), say(""))}
          onKeyDown={(e) => {
            if (e.key !== "Enter" || !(e.metaKey || e.ctrlKey)) return;
            e.preventDefault();
            void send();
          }}
        />
        {wrong && (
          <p id={said} role="alert">
            {wrong}
          </p>
        )}
        <Button data-main disabled={busy || (!!text && !changed)} onClick={() => void send()}>
          {busy ? "Saving it" : !text ? "Add document" : theirs === null ? "Make it again" : differs.some((d) => !d.both) ? "Save yours over it" : "Save"}
        </Button>
      </div>
    </Beside>
  );
}
