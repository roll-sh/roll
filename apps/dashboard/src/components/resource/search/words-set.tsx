import { useMemo, useState, type FormEvent } from "react";
import { Copy, Ellipsis, Pencil, Plus, Search as Find, Trash2, Undo2, X } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "@/components/agents/ui/menu";
import { confirmAction } from "@/components/confirm-dialog";
import { formatCount } from "@/lib/format-count";
import { copyOrSay } from "@/lib/notice";
import { esRaw, indexPath } from "@/lib/search-api";
import { linesToRules, ruleProblem, rulesToLines, synonymSetBody, type SynonymRule, type SynonymsUpdate } from "@/lib/search-relevance";
import { Beside } from "../beside";
import { PlaceTools } from "../named";
import { Pick } from "../settings";
import { Button } from "../states";
import { engine, indexesPath, pathOf, useIndexes, useMade, useSearch, why } from "./data";
import { give } from "./give";
import { gathered, inOrder, theOne } from "./indexes";
import { useOnce } from "./once";
import { givingOf, inFields } from "./searches";
import { listed, nameProblem, readersOf, readsOf, sides, type FlatSettings, type Reads } from "./words";

/** Drawn at once. The rest are found by typing. */
const DRAWN = 300;
const lines = (n: number) => `${formatCount(n)} ${n === 1 ? "line" : "lines"}`;
/** The first line that can't be saved, and why. */
function wrongIn(text: string) {
  const all = text.split(/\r?\n/);
  const at = all.findIndex((l) => l.trim() && !l.trim().startsWith("#") && ruleProblem(l));
  return at < 0 ? "" : `Line ${at + 1}: ${ruleProblem(all[at])!}`;
}
const HOW = "Commas between words that mean the same: tee, t-shirt. With an arrow only the first becomes the second: tv => television.";

/** One list of words that mean the same. */
export function SynonymList({ name, gone }: { name: string; gone: () => void }) {
  const { cluster: c, can } = useSearch();
  const at = `${pathOf(c.id)}/synonyms/${encodeURIComponent(name)}`;
  const read = async () => (await engine<{ synonyms_set: SynonymRule[] }>("GET", `${at}?size=10000`)).synonyms_set;
  const [all, set, waiting] = useOnce(at, read);
  const readers = () => engine<FlatSettings>("GET", `${indexesPath(c.id)}/*/settings?flat_settings=true`).then(readsOf, () => undefined);
  const [reads, setReads] = useOnce<Reads[] | undefined>(at + " reads", readers);
  const [term, look] = useState("");
  const [text, write] = useState<string>();
  const [editing, edit] = useState("");
  const [busy, work] = useState("");
  const [wrong, say] = useState<{ at: string; why: string }>();
  const [said, tell] = useState<{ text: string; undo?: SynonymRule }>();
  const shown = useMemo(() => {
    const has = term.trim().toLowerCase();
    return (all ?? []).filter((r) => r.synonyms.toLowerCase().includes(has));
  }, [all, term]);
  if (!all) return <div className="se-words-wait">{waiting}</div>;

  const by = readersOf(reads, name);
  /** What saving did, from the server's own answer: it says which indexes took it over. */
  const took = (u: SynonymsUpdate) => {
    const now = u.reload_analyzers_details?.reload_details?.map((d) => d.index) ?? [];
    return now.length ? `Searches in ${listed(now)} follow it now.` : "No index reads this list yet, so no search follows it.";
  };
  const run = async (what: string, act: () => Promise<void>) => {
    work(what);
    say(undefined);
    try {
      await act();
      return true;
    } catch (e) {
      say({ at: what, why: why(e) });
      return false;
    } finally {
      work("");
    }
  };
  const put = (id: string, synonyms: string) => engine<SynonymsUpdate>("PUT", `${at}/${encodeURIComponent(id)}`, { synonyms });
  const save = (id: string, synonyms: string) =>
    run(id || "new", async () => {
      const problem = ruleProblem(synonyms);
      if (problem) throw new Error(problem);
      const u = await put(id || `roll-${Date.now().toString(36)}`, synonyms.trim());
      set(await read());
      tell({ text: `Saved. ${took(u)}` });
    });
  const takeOut = (r: SynonymRule) =>
    run(r.id, async () => {
      const u = await engine<SynonymsUpdate>("DELETE", `${at}/${encodeURIComponent(r.id)}`);
      set(all.filter((o) => o.id !== r.id));
      tell({ text: `Took out ${r.synonyms}. ${took(u)}`, undo: r });
    });
  const saveText = () =>
    run("text", async () => {
      const problem = wrongIn(text!);
      if (problem) throw new Error(problem);
      // Somebody else may have added one since it was opened.
      const now = await read();
      const next = linesToRules(text!, now);
      const left = now.filter((r) => !next.some((n) => n.id === r.id));
      if (left.length && !(await confirmAction(`Take ${left.length === 1 ? `"${left[0].synonyms}"` : lines(left.length)} out of ${name}? ${left.length === 1 ? "It isn't" : "They aren't"} in what you wrote. That can't be undone here.`, { action: "Save it", danger: true }))) return;
      const u = await engine<SynonymsUpdate>("PUT", at, synonymSetBody(next));
      set(await read());
      write(undefined);
      tell({ text: `Saved. ${took(u)}` });
    });
  const remove = () =>
    run("delete", async () => {
      if (!(await confirmAction(`Delete ${name}? Its ${lines(all.length)} go with it, and that can't be undone.`, { action: "Delete", danger: true }))) return;
      try {
        await engine("DELETE", at);
      } catch (e) {
        const used = /used in the following indices: (.+)$/.exec(why(e));
        throw used ? new Error(`${used[1]} ${used[1].includes(",") ? "read" : "reads"} this list, so it stays. Take it out of the index's settings first.`) : e;
      }
      gone();
    });
  const elsewhere = wrong && (wrong.at === "delete" || (wrong.at !== "new" && wrong.at !== "text" && wrong.at !== editing));
  return (
    <>
      <PlaceTools>
        <Menu>
          <MenuTrigger className="rp-place rp-more" aria-label="More" title="More">
            <Ellipsis />
          </MenuTrigger>
          <MenuPopup align="end">
            {can.change && text === undefined && (
              <MenuItem onClick={() => (tell(undefined), write(rulesToLines(all)))}>
                <Pencil />
                Edit it as text
              </MenuItem>
            )}
            <MenuItem onClick={() => void copyOrSay(rulesToLines(all))}>
              <Copy />
              Copy all of it
            </MenuItem>
            {can.change && (
              <MenuItem variant="destructive" disabled={!!busy} onClick={() => void remove()}>
                <Trash2 />
                Delete the list
              </MenuItem>
            )}
          </MenuPopup>
        </Menu>
      </PlaceTools>
      <div className="ns-rowsof">
        <div className="se-models se-words">
          <div>
            {reads && <Readers name={name} by={by} given={async (says) => (tell({ text: says }), setReads(await readers()))} />}
            {elsewhere && <p role="alert">{wrong.why}</p>}
            {said && (
              <p role="status" className="se-words-said">
                {said.text}
                {said.undo && (
                  <button disabled={!!busy} onClick={() => void run("undo", async () => (await put(said.undo!.id, said.undo!.synonyms), set(await read()), tell({ text: "It's back." })))}>
                    <Undo2 />
                    Undo
                  </button>
                )}
              </p>
            )}
            {text !== undefined ? (
              <form
                className="se-words-text"
                onSubmit={(e) => {
                  e.preventDefault();
                  void saveText();
                }}
              >
                <textarea autoFocus className="ls-text" aria-label={`${name}, a line for each`} rows={Math.min(24, Math.max(8, text.split("\n").length + 1))} spellCheck={false} value={text} onChange={(e) => (write(e.target.value), say(undefined))} />
                <p>{HOW}</p>
                {wrong?.at === "text" && <p role="alert">{wrong.why}</p>}
                <div>
                  <Button type="submit" data-main disabled={!!busy}>
                    {busy === "text" ? "Saving" : "Save"}
                  </Button>
                  <Button type="button" onClick={() => (write(undefined), say(undefined))}>
                    Cancel
                  </Button>
                </div>
              </form>
            ) : (
              <section>
                {can.change && <Add busy={busy === "new"} save={(t) => save("", t)} wrong={wrong?.at === "new" ? wrong.why : ""} clear={() => say(undefined)} />}
                {all.length > 12 && (
                  <label className="se-words-find">
                    <Find />
                    <input aria-label={`Find in ${name}`} placeholder={`Find in ${lines(all.length)}`} value={term} onChange={(e) => look(e.target.value)} />
                  </label>
                )}
                <ul className="se-same">
                  {shown.slice(0, DRAWN).map((r) =>
                    editing === r.id ? (
                      <li key={r.id}>
                        <Edit
                          text={r.synonyms}
                          busy={busy === r.id}
                          wrong={wrong?.at === r.id ? wrong.why : ""}
                          close={() => (edit(""), say(undefined))}
                          save={async (t) => {
                            if (await save(r.id, t)) edit("");
                          }}
                        />
                      </li>
                    ) : (
                      <li key={r.id}>
                        {can.change ? (
                          <button title="Change it" onClick={() => (say(undefined), edit(r.id))}>
                            <Said text={r.synonyms} />
                          </button>
                        ) : (
                          <div>
                            <Said text={r.synonyms} />
                          </div>
                        )}
                        {can.change && (
                          <button className="ls-remove" aria-label={`Take out ${r.synonyms}`} title="Take it out" disabled={!!busy} onClick={() => void takeOut(r)}>
                            <X />
                          </button>
                        )}
                      </li>
                    ),
                  )}
                </ul>
                {!shown.length && <p data-none="">{all.length ? "None of them has that." : "Nothing is in it yet."}</p>}
                {shown.length > DRAWN && <p data-none="">{`The first ${DRAWN} of ${formatCount(shown.length)}. Type above to find one.`}</p>}
              </section>
            )}
          </div>
        </div>
      </div>
    </>
  );
}

/** What means the same, side by side, or what becomes what. */
function Said({ text }: { text: string }) {
  const { from, to } = sides(text);
  const words = (all: string[]) =>
    all.map((w, i) => (
      <span key={i}>
        {i > 0 && <i>, </i>}
        {w}
      </span>
    ));
  return (
    <span>
      {words(from)}
      {to && (
        <>
          <i aria-label="becomes"> → </i>
          {words(to)}
        </>
      )}
    </span>
  );
}

function Add({ busy, save, wrong, clear }: { busy: boolean; save: (text: string) => Promise<boolean>; wrong: string; clear: () => void }) {
  const [text, type] = useState("");
  const send = async (e: FormEvent) => {
    e.preventDefault();
    if (!busy && text.trim() && (await save(text))) type("");
  };
  return (
    <form className="se-words-add" onSubmit={send}>
      <input className="ls-text" data-words="" aria-label="Words that mean the same" placeholder="tee, t-shirt" autoComplete="off" value={text} onChange={(e) => (type(e.target.value), clear())} />
      <Button type="submit" data-main={!!text.trim() || undefined} disabled={busy || !text.trim()}>
        <Plus />
        {busy ? "Adding" : "Add"}
      </Button>
      {wrong ? <p role="alert">{wrong}</p> : <p>{HOW}</p>}
    </form>
  );
}

function Edit({ text: was, busy, wrong, save, close }: { text: string; busy: boolean; wrong: string; save: (text: string) => Promise<void>; close: () => void }) {
  const [text, type] = useState(was);
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        if (busy) return;
        if (text.trim() === was) close();
        else void save(text);
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        close();
      }}
    >
      <input className="ls-text" data-words="" autoFocus aria-label="Words that mean the same" autoComplete="off" value={text} onChange={(e) => type(e.target.value)} />
      <Button type="submit" data-main disabled={busy || !text.trim()}>
        {busy ? "Saving" : "Save"}
      </Button>
      <Button type="button" onClick={close}>
        Cancel
      </Button>
      {wrong && <p role="alert">{wrong}</p>}
    </form>
  );
}

/** Which indexes read it, and another one that's to. */
function Readers({ name, by, given }: { name: string; by: string[]; given: (says: string) => Promise<void> }) {
  const { cluster: c, can } = useSearch();
  const heard = useIndexes(c).value;
  const others = useMemo(() => inOrder(gathered(heard ?? []).filter((h) => !h.system && !h.stream && !by.includes(h.name) && !/-suggestions-\d{13}$/.test(h.name)), "size").map((h) => h.name), [heard, by.join()]);
  const [index, choose] = useState("");
  const [open, show] = useState(!by.length);
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  const to = index || (theOne(heard) && others.includes(theOne(heard)!) ? theOne(heard)! : (others[0] ?? ""));
  const made = useMade(c, open && can.change && to ? to : undefined);
  const plan = useMemo(() => (made.value ? givingOf(to, made.value, name) : undefined), [made.value, to, name]);
  const send = async () => {
    work(true);
    say("");
    try {
      // What was read when it was chosen may be from before somebody changed it.
      const now = givingOf(to, (await esRaw(c.id, "GET", indexPath(to))).text, name);
      if ("no" in now) throw new Error(now.no);
      await give(c.id, to, now);
      void made.again();
      show(false);
      choose("");
      await given(`${inFields(now.fields).replace(/^s/, "S")} of ${to} follow it now.`);
    } catch (e) {
      say(why(e));
    }
    work(false);
  };
  return (
    <div className="se-words-by">
      <p>
        {by.length ? (
          <>
            Read by searches in <b>{listed(by)}</b>.
          </>
        ) : (
          "No index reads this list yet, so no search follows it."
        )}{" "}
        {by.length > 0 && others.length > 0 && can.change && !open && <button onClick={() => show(true)}>Give it to another index</button>}
      </p>
      {open &&
        others.length > 0 &&
        can.change && (
          <>
            <div>
              <Pick label="Index" value={to} options={others.map((n) => [n, n] as const)} onChange={(n) => (choose(n), say(""))} />
              <Button data-main={!by.length || undefined} disabled={busy || !plan || "no" in plan} onClick={() => void send()}>
                {busy ? "Giving it" : `Give it to ${to}`}
              </Button>
            </div>
            {plan && !wrong && <p>{"no" in plan ? plan.no : `${inFields(plan.fields).replace(/^s/, "S")} follow it then. Your documents stay as they are, and nothing stops meanwhile.`}</p>}
          </>
        )}
      {(wrong || made.error) && <p role="alert">{wrong || why(made.error)}</p>}
    </div>
  );
}

/** A new list, with what's in it if that's known already. */
export function NewList({ taken, close, made }: { taken: readonly string[]; close: () => void; made: (name: string) => void }) {
  const { cluster: c } = useSearch();
  const first = theOne(useIndexes(c).value);
  const [name, call] = useState<string>();
  const [text, type] = useState("");
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  const is = name ?? (first && !nameProblem(first, taken) ? first : "");
  const send = async (e: FormEvent) => {
    e.preventDefault();
    if (busy) return;
    const problem = nameProblem(is, taken) ?? wrongIn(text);
    if (problem) return say(problem);
    work(true);
    try {
      await engine("PUT", `${pathOf(c.id)}/synonyms/${encodeURIComponent(is)}`, synonymSetBody(linesToRules(text, [])));
      made(is);
    } catch (e) {
      say(why(e));
      work(false);
    }
  };
  return (
    <Beside title="New list" close={close}>
      <form className="se-apps se-model" onSubmit={send} onChange={() => wrong && say("")}>
        <label>
          Name
          <input className="ls-text" autoFocus autoComplete="off" autoCapitalize="none" spellCheck={false} value={is} placeholder="products" onChange={(e) => call(e.target.value)} />
        </label>
        <label>
          Words that mean the same, a line for each
          <textarea className="ls-text" rows={7} spellCheck={false} value={text} placeholder={"tee, t-shirt\ntv => television"} onChange={(e) => type(e.target.value)} />
          <small>{HOW}</small>
        </label>
        {wrong && <p role="alert">{wrong}</p>}
        <div>
          <Button type="submit" data-main disabled={busy || !is}>
            {busy ? "Making it" : "Make it"}
          </Button>
        </div>
      </form>
    </Beside>
  );
}
