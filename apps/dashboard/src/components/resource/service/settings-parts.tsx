import { useEffect, useId, useRef, useState, type ComponentProps, type ReactNode } from "react";
import { Switch } from "@/components/agents/ui/switch";
import { useCopied } from "../top-row";
import { AddButton, AddLine, Amount, Choice, Line, Lines, Pick, Refused, Setting, TextField } from "../settings";
import { refusal, type Refusal } from "../doing";
import { heard } from "./settings-save";
import { refusalOf } from "./words";

/** What every setting says. Without the right to change it, it's what it is and no more. */
type Said = { name: string; hint?: ReactNode; may: boolean };

/** Why a control's change wasn't taken, said under it for as long as it's there. */
function useRefused() {
  const [no, say] = useState<Refusal>();
  const here = useRef(false);
  useEffect(() => {
    here.current = true;
    return () => void (here.current = false);
  }, []);
  const asks =
    <A extends unknown[]>(run: (...a: A) => void) =>
    (...a: A) => {
      say(undefined);
      heard((it) => {
        if (here.current) say(it);
        return here.current;
      }, () => run(...a));
    };
  return { asks, no: no && <Refused {...no} again={() => (say(undefined), no.again())} /> };
}

/** Something that takes a while and can be refused: the button waits, and what went wrong is said under it. */
export function useWait() {
  const [busy, set] = useState(false);
  const [no, say] = useState<Refusal>();
  const run = async (doing: () => Promise<unknown>) => {
    set(true);
    say(undefined);
    try {
      await doing();
    } catch (e) {
      say(refusal(e, refusalOf(e).replace(/([^.!?])$/, "$1."), () => void run(doing)));
    }
    set(false);
  };
  return { busy, no, run };
}

export const Is = ({ children, code }: { children: ReactNode; code?: boolean }) => (
  <span className="ap-is" data-code={code || undefined}>
    {children}
  </span>
);

export function Copied({ text }: { text: string }) {
  const [copied, copy] = useCopied();
  return (
    <button type="button" className="ls-copy" title="Copy" aria-label={copied ? "Copied" : "Copy " + text} onClick={() => copy(text)}>
      {copied ? "Copied" : text}
    </button>
  );
}

/** One that has to be asked for by itself, and didn't come. */
export const Unread = ({ name, again }: { name: ReactNode; again: () => void }) => (
  <Setting
    name={name}
    hint="This couldn't be read."
    control={
      <button type="button" className="ls-button" onClick={() => again()}>
        Try again
      </button>
    }
  />
);

type TextProps = Said & { value: string | undefined; /** What it is without one. */ none: string; save: (v: string | null) => void; wrong?: (v: string) => string | undefined; words?: boolean };
export function Text({ name, hint, may, value = "", none, save, wrong, words }: TextProps) {
  const { asks, no } = useRefused();
  return (
    <Setting
      name={name}
      hint={hint}
      control={may ? <TextField name={name} value={value} placeholder={none} words={words} wrong={(v) => (v ? wrong?.(v) : undefined)} save={asks((v) => save(v || null))} /> : <Is code={!!value && !words}>{value || none}</Is>}
    >
      {no}
    </Setting>
  );
}

export function Toggle({ name, hint, may, on, set }: Said & { on: boolean; set: (on: boolean) => void }) {
  const { asks, no } = useRefused();
  return (
    <Setting name={name} hint={hint} control={may ? <Switch size="sm" checked={on} onCheckedChange={asks((on: boolean) => set(on))} aria-label={name} /> : <Is>{on ? "On" : "Off"}</Is>}>
      {no}
    </Setting>
  );
}

type OneOfProps<T extends string | number> = Said & { value: T; options: readonly (readonly [T, string])[]; set: (v: T) => void; children?: ReactNode };
/** All in sight, for two or three that are short. */
export function Either<T extends string>({ name, hint, may, value, options, set, children }: OneOfProps<T>) {
  const { asks, no } = useRefused();
  return (
    <Setting name={name} hint={hint} control={may ? <Choice label={name} value={value} options={options} onChange={asks(set)} /> : <Is>{options.find(([v]) => v === value)?.[1]}</Is>}>
      {no ? <>{no}{children}</> : children}
    </Setting>
  );
}
export function OneOf<T extends string | number>({ name, hint, may, value, options, set, children }: OneOfProps<T>) {
  const { asks, no } = useRefused();
  // Set elsewhere to something this list doesn't have.
  const all = options.some(([v]) => v === value) ? options : [...options, [value, String(value)] as const];
  return (
    <Setting name={name} hint={hint} control={may ? <Pick label={name} value={value} options={all} onChange={asks(set)} /> : <Is>{all.find(([v]) => v === value)![1]}</Is>}>
      {no ? <>{no}{children}</> : children}
    </Setting>
  );
}

type CountProps = Said & { value: number | undefined; unit: string; /** What it says when it's empty. Without it, it can't be: emptied, it's what it was. */ none?: string; least?: number; most: number; /** False: nothing came of it, as somebody said no. */ set: (n: number | null, say?: string) => void | Promise<false | void> };
/** A number in its unit. Past what the server takes it's the nearest it does, and says so. */
export function Count({ name, hint, may, value, unit, none, least = 1, most, set }: CountProps) {
  const { asks, no } = useRefused();
  const [round, again] = useState(0);
  const save = async (n: number | null) => {
    if (n === null && none === undefined) return again((r) => r + 1);
    const near = n === null ? null : Math.min(most, Math.max(least, Math.round(n)));
    const past = near !== null && near !== Math.round(n!);
    if ((await set(near, past ? `${`${near} ${unit}`.trim()} is the ${near === most ? "most" : "least"} there is` : undefined)) === false) again((r) => r + 1);
  };
  return (
    <Setting name={name} hint={hint} control={may ? <Amount key={round} value={value ?? null} unit={unit} label={name} none={none ?? ""} onChange={asks((n: number | null) => void save(n))} /> : <Is>{value === undefined ? none : `${value} ${unit}`}</Is>}>
      {no}
    </Setting>
  );
}

type NamesProps = Said & { all: readonly string[]; add: string; example: string; most?: number; wrong?: (v: string) => string | undefined; set: (all: string[]) => void };
/** A list of paths, hosts or names: one is added where it will stand. */
export function Names({ name, hint, may, all, add, example, most = 100, wrong, set: put }: NamesProps) {
  const { asks, no } = useRefused();
  const set = asks(put);
  return (
    <Setting name={name} hint={hint} control={!may && !all.length && <Is>None</Is>}>
      {(may || all.length > 0) && (
        <>
          {all.length > 0 && (
            <Lines>
              {all.map((v) => (
                <Line key={v} remove={may ? () => set(all.filter((x) => x !== v)) : undefined} label={`Remove ${v}`}>
                  <code data-wide>{v}</code>
                  <span className="ls-gap" />
                </Line>
              ))}
            </Lines>
          )}
          {may && all.length < most && (
            <AddLine hint={example} check={(v) => (all.includes(v) ? "It's here already" : wrong?.(v))} add={(v) => set([...all, v])}>
              {add}
            </AddLine>
          )}
          {no}
        </>
      )}
    </Setting>
  );
}

type RulesProps = Said & { value: string; example: string; /** Reads what was typed, or throws what's wrong with it. */ save: (text: string) => void };
/** Several lines somebody types or pastes, kept when they say so. */
export function Rules({ name, hint, may, value, example, save }: RulesProps) {
  const [typed, set] = useState<string>();
  const [wrong, say] = useState<string>();
  const why = useId();
  const text = typed ?? value;
  const back = () => {
    set(undefined);
    say(undefined);
  };
  const done = () => {
    if (typed === undefined || typed.trim() === value) return back();
    try {
      save(typed.trim());
      back();
    } catch (e) {
      say(e instanceof Error ? e.message : String(e));
    }
  };
  return (
    <Setting name={name} hint={hint} control={!may && !value && <Is>None</Is>}>
      {may ? (
        <div className="ap-rules">
          <textarea
            value={text}
            onChange={(e) => {
              set(e.target.value);
              say(undefined);
            }}
            onKeyDown={(e) => {
              if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) done();
              if (e.key !== "Escape" || typed === undefined) return;
              e.preventDefault();
              e.stopPropagation();
              back();
            }}
            rows={Math.min(12, Math.max(2, text.split("\n").length))}
            placeholder={example}
            aria-label={name}
            aria-invalid={!!wrong || undefined}
            aria-describedby={wrong ? why : undefined}
            autoComplete="off"
            spellCheck={false}
          />
          {typed !== undefined && typed.trim() !== value && (
            <div>
              {wrong && <p id={why}>{wrong}</p>}
              <button type="button" className="ls-button" data-quiet onClick={back}>
                Cancel
              </button>
              <button type="button" className="ls-button" onClick={done}>
                Save
              </button>
            </div>
          )}
        </div>
      ) : (
        value && <pre className="ap-rules">{value}</pre>
      )}
    </Setting>
  );
}

export const DAYS = [["mon", "Monday"], ["tue", "Tuesday"], ["wed", "Wednesday"], ["thu", "Thursday"], ["fri", "Friday"], ["sat", "Saturday"], ["sun", "Sunday"]] as const;
export type Day = (typeof DAYS)[number][0];
/** Hours of every week, as the server has them: `fri 19:00`. */
export type Hours = { from: string; to: string };
/** "Mon 08:00 to Fri 18:00". */
export const sayHours = ({ from, to }: Hours) => [from, to].map((t) => t[0].toUpperCase() + t.slice(1)).join(" to ");
type FormProps = {
  children: ReactNode;
  /** What it says of one of its fields. Answers with what's wrong, or nothing when it's taken. One that throws was refused, and says why. */
  save: (said: (field: string) => string) => string | undefined | void | Promise<string | undefined | void>;
  /** `saved`: it was taken, not cancelled. */
  close: (saved?: boolean) => void;
  verb?: string;
  /** What to know before it's pressed. */
  under?: ReactNode;
};
/** A few fields where the answer will stand. Escape closes it and nothing under it. */
export function InPlace({ children, save, close, verb = "Add", under }: FormProps) {
  const [wrong, say] = useState<string>();
  const [busy, setBusy] = useState(false);
  return (
    <form
      className="ls-typing ap-form"
      noValidate
      onChange={() => say(undefined)}
      onSubmit={async (e) => {
        e.preventDefault();
        if (busy) return;
        const not = unfit(e.currentTarget);
        if (not) return say(not);
        const form = new FormData(e.currentTarget);
        setBusy(true);
        try {
          const no = await save((field) => String(form.get(field) ?? "").trim());
          if (!no) return close(true);
          say(no);
        } catch (e) {
          say(refusalOf(e));
        } finally {
          setBusy(false);
        }
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        close();
      }}
    >
      {children}
      <div>
        {/* Not disabled: a refusal would leave the keyboard on the page's body. */}
        <button type="submit" className="ls-button" aria-busy={busy}>
          {busy ? "One moment…" : verb}
        </button>
        <button className="ls-button" data-quiet type="button" onClick={() => close()}>
          Cancel
        </button>
      </div>
      {wrong && <p role="alert">{wrong}</p>}
      {under && <small>{under}</small>}
    </form>
  );
}
/** What's wrong with what was typed, in the form's own words: the browser's stand in a bubble of its own. That field has the keyboard then. */
function unfit(form: HTMLFormElement): string | undefined {
  const field = [...form.elements].find((f): f is HTMLInputElement => f instanceof HTMLInputElement && f.type !== "hidden" && !f.validity.valid);
  if (!field) return;
  field.focus();
  return field.validity.valueMissing ? `“${field.getAttribute("aria-label") ?? field.placeholder}” can't be empty` : field.title || field.validationMessage;
}
type FieldProps = Omit<ComponentProps<"input">, "name"> & { name: string; /** What it asks for. */ says: string; wide?: boolean };
export const Field = ({ says, wide, ...rest }: FieldProps) => <input placeholder={says} aria-label={says} data-wide={wide || undefined} autoComplete="off" spellCheck={false} {...rest} />;
const METHODS = ["GET", "POST", "PUT", "PATCH", "DELETE"];
/** Which requests to a route are meant: "" is all of them. */
export const Method = ({ value, onChange }: { value: string; onChange: (method: string) => void }) => (
  <Pick label="Which requests" value={value} options={[["", "Any request"], ...[...METHODS, ...(value && !METHODS.includes(value) ? [value] : [])].map((m) => [m, m] as const)] as const} onChange={onChange} />
);
/** For a form with more than its placeholders can say: what each one is stands beside it. */
export const Ask = ({ children, what }: { children: ReactNode; what: string }) => (
  <label className="ap-named">
    <span>{what}</span>
    {children}
  </label>
);
/** The button that opens it. */
export function AddForm({ label, leads, ...form }: Omit<FormProps, "close"> & { label: string; /** What's added has the keyboard then, for its next step. */ leads?: boolean }) {
  const [open, setOpen] = useState<boolean>();
  return open ? (
    <InPlace {...form} close={(saved) => setOpen(saved && leads ? undefined : false)} />
  ) : (
    <AddButton autoFocus={open === false} onClick={() => setOpen(true)}>
      {label}
    </AddButton>
  );
}

type AddHoursProps = { children: string; /** What they are before somebody picks. */ first?: readonly [Day, string, Day, string]; /** What there are so many of in them. */ count?: string; add: (hours: Hours, timezone: string, count: number) => void };
/** Picks them, in the time zone of whoever does. */
export function AddHours({ children, first = ["mon", "08:00", "fri", "18:00"], count, add }: AddHoursProps) {
  const [[from, to], days] = useState<readonly [Day, Day]>([first[0], first[2]]);
  const timezone = Intl.DateTimeFormat().resolvedOptions().timeZone;
  return (
    <AddForm
      label={children}
      under={`Every week, in ${timezone}.`}
      save={(said) => {
        const hours = { from: `${from} ${said("from")}`, to: `${to} ${said("to")}` };
        if (hours.from === hours.to) return "It ends when it begins";
        add(hours, timezone, Number(said("n")));
      }}
    >
      <Pick label="From" value={from} options={DAYS} onChange={(d) => days([d, to])} />
      <Field name="from" says="From, at" type="time" defaultValue={first[1]} required />
      <span>to</span>
      <Pick label="To" value={to} options={DAYS} onChange={(d) => days([from, d])} />
      <Field name="to" says="To, at" type="time" defaultValue={first[3]} required />
      {count && (
        <>
          <span>at least</span>
          <Field name="n" says={"How many " + count} type="number" min={1} max={100} defaultValue={2} required />
        </>
      )}
    </AddForm>
  );
}
