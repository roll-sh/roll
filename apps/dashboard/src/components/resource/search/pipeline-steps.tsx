import { useId, useMemo, useState } from "react";
import { ArrowDown, ArrowUp, ChevronRight, Plus, X } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { Switch } from "@/components/agents/ui/switch";
import { optionText, optionValue, PROCESSOR_FORMS, type OptionSpec, type Processor, type SimStep } from "@/lib/search-pipelines";
import { NamedList } from "../nosql/named-list";
import { Folded, Pick } from "../settings";
import { begins, DID, inUse, labelOf, readAs, saidOf, saysOf, stepName, STEPS, TYPES, written } from "./pipelines";

type Steps = {
  list: readonly Processor[];
  change: (list: Processor[]) => void;
  types: readonly string[];
  /** What each did to the document that was tried. */
  did?: readonly SimStep[];
  /** Where these stand in the pipeline: "" or "0.on_failure.". */
  at?: string;
  /** Only to look at. */
  still?: boolean;
  label: string;
  depth?: number;
};

/** What's done to a document, one after the other. One of them is open at a time. */
export function StepList({ list, change, types, did, at = "", still, label, depth = 0 }: Steps) {
  const [open, show] = useState<number>();
  // What's typed in a form is its own, so another step in the same row gets a new one.
  const [turn, next] = useState(0);
  const move = (i: number, by: number) => {
    const to = [...list];
    [to[i], to[i + by]] = [to[i + by]!, to[i]!];
    change(to);
    show(i + by);
    next(turn + 1);
  };
  return (
    <>
      {!!list.length && (
        <ol className="se-steps" aria-label={label}>
          {list.map((p, i) => {
            const path = at + i;
            const was = did?.filter((s) => s.path === path).at(-1);
            const says = saysOf(p);
            return (
              <li key={i} data-open={open === i || undefined}>
                <button type="button" aria-expanded={open === i} onClick={() => show(open === i ? undefined : i)}>
                  <i>{i + 1}</i>
                  <span title={`${p.type}${says ? `: ${says}` : ""}`}>
                    <strong>{stepName(p.type)}</strong>
                    {says && <code>{says}</code>}
                    {p.if && <small title={p.if}>only if {p.if}</small>}
                  </span>
                  {was && (
                    <em data-did={was.status} title={was.error}>
                      {DID[was.status]}
                    </em>
                  )}
                  <ChevronRight />
                </button>
                {open === i && (
                  <div>
                    {was?.error && <p role="alert">{was.error.replace(/^./, (l) => l.toUpperCase())}</p>}
                    {still ? (
                      <StepSaid of={p} types={types} did={did} at={path} />
                    ) : (
                      <StepForm key={`${turn} ${p.type}`} of={p} change={(to) => change(list.map((x, n) => (n === i ? to : x)))} types={types} did={did} at={path} depth={depth} />
                    )}
                    {!still && (
                      <footer>
                        <button type="button" className="rp-place" disabled={!i} onClick={() => move(i, -1)}>
                          <ArrowUp />
                          Earlier
                        </button>
                        <button type="button" className="rp-place" disabled={i === list.length - 1} onClick={() => move(i, 1)}>
                          <ArrowDown />
                          Later
                        </button>
                        <button
                          type="button"
                          className="rp-place"
                          onClick={() => {
                            change(list.filter((_, n) => n !== i));
                            show(undefined);
                            next(turn + 1);
                          }}
                        >
                          <X />
                          Take it out
                        </button>
                      </footer>
                    )}
                  </div>
                )}
              </li>
            );
          })}
        </ol>
      )}
      {!still && (
        <AddStep
          types={types}
          first={!list.length}
          pick={(type) => {
            change([...list, begins(type)]);
            show(list.length);
            next(turn + 1);
          }}
        />
      )}
    </>
  );
}

const byName = (all: readonly string[], term: string) => {
  const has = term.trim().toLowerCase();
  return has ? all.filter((t) => [t, ...(STEPS[t] ?? [])].some((s) => s.toLowerCase().includes(has))) : all;
};

function AddStep({ types, first, pick }: { types: readonly string[]; first: boolean; pick: (type: string) => void }) {
  const [open, show] = useState(false);
  const all = useMemo(() => inUse(types), [types]);
  return (
    <Popover open={open} onOpenChange={show}>
      <PopoverTrigger className="rp-place se-addstep">
        <Plus />
        {first ? "Add a step" : "Add another step"}
      </PopoverTrigger>
      <PopoverPopup align="start" className="ns-pick se-steppick">
        <NamedList
          small
          items={all}
          id={(t) => t}
          named={byName}
          pick={(t) => (show(false), pick(t))}
          label="Steps"
          finds="Find a step"
          none="No step does that"
          measure={() => 1}
          row={(t) => (
            <>
              <span>
                {stepName(t)}
                {STEPS[t] && <small>{STEPS[t][1]}</small>}
              </span>
              {STEPS[t] && <code>{t}</code>}
            </>
          )}
        />
      </PopoverPopup>
    </Popover>
  );
}

/** A step nobody can change here: what it was told, as words to read and copy. */
function StepSaid({ of: p, types, did, at }: { of: Processor; types: readonly string[]; did?: readonly SimStep[]; at: string }) {
  const said = saidOf(p);
  return (
    <>
      {said.length ? (
        <dl>
          {said.map(({ name, says, plain }) => (
            <div key={name}>
              <dt>{name}</dt>
              <dd data-plain={plain}>{says}</dd>
            </div>
          ))}
        </dl>
      ) : (
        !p.onFailure?.length && <p>There&apos;s nothing to set in it.</p>
      )}
      {!!p.onFailure?.length && (
        <div>
          <span>When it fails, it does this instead</span>
          <StepList label="When it fails" list={p.onFailure} change={() => {}} types={types} did={did} at={`${at}.on_failure.`} still />
        </div>
      )}
    </>
  );
}

function StepForm({ of: p, change, types, did, at, depth }: { of: Processor; change: (p: Processor) => void; types: readonly string[]; did?: readonly SimStep[]; at: string; depth: number }) {
  const form = PROCESSOR_FORMS[p.type];
  const set = (key: string, v: unknown) => {
    const options = { ...p.options };
    if (v === undefined) delete options[key];
    else options[key] = v;
    change({ ...p, options });
  };
  const more = [p.ignoreFailure && "goes on when it fails", !!p.onFailure?.length && "does something else when it fails", p.tag && `tag ${p.tag}`].filter(Boolean).join(", ");
  return (
    <fieldset>
      {form ? form.map((o) => <Option key={o.key} type={p.type} spec={o} value={p.options[o.key]} change={(v) => set(o.key, v)} />) : <Others value={p.options} change={(options) => change({ ...p, options })} />}
      <label>
        <span>
          Only if <small>{p.type === "drop" ? "or every document is left out" : "for every document when empty"}</small>
        </span>
        <input className="ls-text" spellCheck={false} autoCapitalize="none" placeholder="ctx.status >= 500" value={p.if ?? ""} onChange={(e) => change({ ...p, if: e.target.value || undefined })} />
      </label>
      <Folded title="More" says={more}>
        <div className="se-stepmore">
          <label data-line="">
            Go on when it fails
            <Switch size="sm" checked={!!p.ignoreFailure} onCheckedChange={(on) => change({ ...p, ignoreFailure: on || undefined })} />
          </label>
          <label>
            A note, shown instead of what it does
            <input className="ls-text" data-words="" value={p.description ?? ""} onChange={(e) => change({ ...p, description: e.target.value || undefined })} />
          </label>
          <label>
            A tag, to find it in errors
            <input className="ls-text" spellCheck={false} autoCapitalize="none" value={p.tag ?? ""} onChange={(e) => change({ ...p, tag: e.target.value || undefined })} />
          </label>
          {depth < 2 && (
            <div>
              <span>When it fails, do this instead</span>
              <StepList label="When it fails" list={p.onFailure ?? []} change={(l) => change({ ...p, onFailure: l.length ? l : undefined })} types={types} did={did} at={`${at}.on_failure.`} depth={depth + 1} />
            </div>
          )}
        </div>
      </Folded>
    </fieldset>
  );
}

/** One thing a step needs to know. What's typed stays as it's typed. */
function Option({ type, spec: o, value, change }: { type: string; spec: OptionSpec; value: unknown; change: (v: unknown) => void }) {
  const [text, put] = useState(() => written(o, value));
  const label = labelOf(type, o);
  const type_ = (t: string) => (put(t), change(readAs(o, t)));
  if (o.kind === "bool")
    return (
      <label data-line="">
        {label}
        <Switch size="sm" checked={optionText(o, value) === true} onCheckedChange={(on) => change(optionValue(o, on))} />
      </label>
    );
  if (o.kind === "select")
    return (
      <div data-line="">
        {label}
        <Pick label={label} value={text} options={[...(text ? [] : [["", o.required ? "Choose it" : "Painless"] as const]), ...o.choices!.map((c) => [c, TYPES[c] ?? c.replace(/^./, (l) => l.toUpperCase())] as const)]} onChange={type_} />
      </div>
    );
  const shared = { className: "ls-text", spellCheck: false, autoCapitalize: "none", placeholder: o.key === "value" ? "A text, a number or {{another_field}}" : o.kind === "list" && o.key === "field" ? undefined : HINTS[o.placeholder ?? ""] ?? o.placeholder, value: text };
  return (
    <label>
      <span>
        {label}
        {!o.required && !["value", "copy_from", "replacement"].includes(o.key) && <small>{o.key === "target_field" ? (type === "date" ? "@timestamp when empty" : type === "geoip" ? "geoip when empty" : "the same field when empty") : " if you need it"}</small>}
      </span>
      {o.kind === "text" || (o.key === "value" && o.kind === "json") ? <input {...shared} onChange={(e) => type_(e.target.value)} /> : <textarea {...shared} rows={o.kind === "code" ? 5 : 2} onChange={(e) => type_(e.target.value)} />}
    </label>
  );
}
/** What the older form says that's said beside the field here. */
const HINTS: Record<string, string> = { "same field": "", "new name": "", "@timestamp": "", geoip: "", "* for every field": "a.b, or * for every one", "another pipeline": "" };

/** A step nobody made a form for: what the engine takes, as JSON. */
function Others({ value, change }: { value: Record<string, unknown>; change: (v: Record<string, unknown>) => void }) {
  const [text, put] = useState(() => JSON.stringify(value, null, 2));
  const [bad, say] = useState(false);
  const reason = useId();
  return (
    <label>
      What it needs to know, as JSON
      <textarea
        className="ls-text"
        rows={5}
        spellCheck={false}
        aria-invalid={bad}
        aria-describedby={bad ? reason : undefined}
        value={text}
        onChange={(e) => {
          put(e.target.value);
          try {
            const v: unknown = JSON.parse(e.target.value || "{}");
            const fine = !!v && typeof v === "object" && !Array.isArray(v);
            say(!fine);
            if (fine) change(v as Record<string, unknown>);
          } catch {
            say(true);
          }
        }}
      />
      {bad && (
        <small id={reason} role="alert">
          That isn&apos;t JSON yet, so the step still has what it had before.
        </small>
      )}
    </label>
  );
}
