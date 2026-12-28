/**
 * A machine's role, colour, tags and lifetime as you set them (docs/code/agents.md, "Roles"): one
 * small section of its settings sheet, and the same fields in the new-sandbox popup. Each change
 * goes to the relay at once (`PATCH …/machines/{machine}`); the record it sends back is the truth.
 */

import { Check, ChevronRight, Plus, X } from "lucide-react";
import { useState, type CSSProperties, type KeyboardEvent } from "react";
import { MACHINE_COLORS, type Machine, type MachineColor, type MachineLifetime, type MachineRole, type MachineStyle } from "@/lib/agents-api";
import { checkTags, DEFAULT_LIFETIME, IDLE_CHOICES, isPreset, lifetimeLabel, MAX_ROLE, MAX_TAG, parseRole, PRESET_ROLES, ROLE_LABEL, ROLE_MEANS, roleLabel, WHEN_IDLE } from "@/lib/machine-roles";
import { useGatewayManage } from "./gateway/manage";
import { useGatewayPlan } from "./gateway/shared";
import { tint } from "./identity";
import { field } from "./settings-ui";
import { Select, Switch } from "./ui";

const NONE = "";
/** A colour's name as people read it ("Violet"). */
const colorName = (c: MachineColor) => c[0].toUpperCase() + c.slice(1);
const CUSTOM = "\u0000custom";

/** The role: none, a preset, or words of your own. */
export function RolePicker({ value, onChange, label = "Role" }: { value: MachineRole | undefined; onChange: (r: MachineRole | null) => void; label?: string }) {
  const custom = !!value && !isPreset(value);
  const [typing, setTyping] = useState(false);
  const [text, setText] = useState(custom ? value : "");
  const [error, setError] = useState<string | null>(null);
  const save = () => {
    const r = parseRole(text);
    if ("error" in r) return setError(r.error);
    setError(null);
    setTyping(false);
    onChange(r.role);
  };
  const options = [
    { value: NONE, label: "No role" },
    ...PRESET_ROLES.map((r) => ({ value: r, label: ROLE_LABEL[r] })),
    ...(custom ? [{ value: value!, label: value! }] : []),
    { value: CUSTOM, label: "Your own…" },
  ];
  return (
    <div className="flex min-w-0 flex-col gap-1.5">
      <div className="flex min-w-0 items-center gap-2">
        <Select
          label={label}
          className="w-48"
          value={typing ? CUSTOM : (value ?? NONE)}
          options={options}
          onChange={(v) => {
            if (v === CUSTOM) {
              setTyping(true);
              setText(custom ? value! : "");
              return;
            }
            setTyping(false);
            onChange(v === NONE ? null : v);
          }}
        />
        {typing && (
          <>
            <input
              autoFocus
              aria-label="Your own role"
              value={text}
              maxLength={MAX_ROLE}
              placeholder="Releases, GPU, Staging…"
              onChange={(e) => setText(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") save();
                if (e.key === "Escape") {
                  e.stopPropagation();
                  setTyping(false);
                }
              }}
              className={`${field} w-40`}
            />
            <button type="button" aria-label="Set the role" onClick={save} className="grid size-8 shrink-0 place-items-center rounded-lg border border-line-2 text-muted transition-colors hover:text-fg">
              <Check className="size-3.5" />
            </button>
          </>
        )}
      </div>
      {error && <p className="text-[12px] text-danger">{error}</p>}
    </div>
  );
}

/** Its colour: Auto (made from the machine) and the ten bot colours (`--bot-*`). */
export function MachineColorPicker({ value, auto, onChange }: { value: MachineColor | undefined; /** Unknown before it exists (it's made from the id). */ auto?: MachineColor; onChange: (c: MachineColor | undefined) => void }) {
  const swatch = (c: MachineColor | undefined, title: string) => {
    const on = value === c;
    return (
      <button
        key={c ?? "auto"}
        type="button"
        role="radio"
        aria-checked={on}
        aria-label={title}
        title={title}
        data-color={c ?? "auto"}
        onClick={() => onChange(c)}
        style={c ?? auto ? tint(`bot:${(c ?? auto)!}`) : ({ "--tint": "var(--line-3)", "--tint-ink": "var(--fg)" } as unknown as CSSProperties)}
        className={`relative grid size-6 place-items-center rounded-full transition-[box-shadow,scale] duration-150 ease-out active:scale-[0.94] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent/70 ${
          on ? "shadow-[0_0_0_2px_var(--sheet),0_0_0_3.5px_var(--tint)]" : "hover:shadow-[0_0_0_2px_var(--sheet),0_0_0_3px_var(--line-3)]"
        }`}
      >
        <span className={`size-4.5 rounded-full ${c ? "bg-(--tint)" : "border-[1.5px] border-dashed border-(--tint) bg-(--tint)/25"}`} />
        {on && <Check className="absolute size-3 stroke-[2.5] text-(--tint-ink)" aria-hidden />}
      </button>
    );
  };
  return (
    <div role="radiogroup" aria-label="Colour" className="flex flex-wrap items-center gap-1.5">
      {swatch(undefined, auto ? `Auto (${colorName(auto)})` : "Auto")}
      <span aria-hidden className="mx-0.5 h-4 w-px bg-line-2" />
      {MACHINE_COLORS.map((c) => swatch(c, colorName(c)))}
    </div>
  );
}

/** Tags: words to filter the canvas by. Enter or a comma adds one; × takes it off. */
export function TagsField({ value, onChange }: { value: readonly string[]; onChange: (tags: string[]) => void }) {
  const [text, setText] = useState("");
  const [error, setError] = useState<string | null>(null);
  const add = () => {
    if (!text.trim()) return;
    const r = checkTags([...value, ...text.split(",")]);
    if ("error" in r) return setError(r.error);
    setError(null);
    setText("");
    onChange(r.tags);
  };
  const keys = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Enter" || e.key === ",") {
      e.preventDefault();
      add();
    } else if (e.key === "Backspace" && !text && value.length) onChange(value.slice(0, -1));
  };
  return (
    <div className="flex min-w-0 flex-col gap-1.5">
      <div className="flex min-w-0 flex-wrap items-center gap-1.5" data-tags>
        {value.map((t) => (
          <span key={t} className="inline-flex h-6 items-center gap-1 rounded-md border border-line-2 bg-panel-2 pr-0.5 pl-2 text-[12px] text-muted">
            {t}
            <button type="button" aria-label={`Remove the tag ${t}`} onClick={() => onChange(value.filter((x) => x !== t))} className="grid size-4.5 place-items-center rounded text-subtle transition-colors hover:bg-fg/[0.06] hover:text-fg">
              <X className="size-3" />
            </button>
          </span>
        ))}
        <span className="inline-flex items-center gap-1">
          <input aria-label="Add a tag" value={text} maxLength={MAX_TAG} placeholder={value.length ? "Add…" : "eu, gpu, team-a…"} onChange={(e) => setText(e.target.value)} onKeyDown={keys} onBlur={add} className={`${field} h-6 w-36 px-2 text-[12px]`} />
          {text.trim() && (
            <button type="button" aria-label="Add the tag" onMouseDown={(e) => e.preventDefault()} onClick={add} className="grid size-6 place-items-center rounded-md text-subtle hover:text-fg">
              <Plus className="size-3.5" />
            </button>
          )}
        </span>
      </div>
      {error && <p className="text-[12px] text-danger">{error}</p>}
    </div>
  );
}

const AT = "at";
const IDLE = "idle";
const toLocal = (ms: number) => {
  const d = new Date(ms - new Date(ms).getTimezoneOffset() * 60_000);
  return d.toISOString().slice(0, 16);
};

/** Temporary: off, or a lifetime ("delete after 30 idle minutes" for a sandbox, "N hours after last used", or "at <date>"). */
export function LifetimePicker({ value, onChange, sandbox, start = DEFAULT_LIFETIME }: { value: MachineLifetime | null; onChange: (l: MachineLifetime | null) => void; sandbox: boolean; /** What turning it on sets. */ start?: MachineLifetime }) {
  const on = !!value;
  const choice = !value ? null : "at" in value ? AT : "idle_minutes" in value ? IDLE : String(value.idle_hours);
  const hours = value && "idle_hours" in value && !(IDLE_CHOICES as readonly number[]).includes(value.idle_hours) ? [value.idle_hours] : [];
  const idle = value && "idle_minutes" in value ? value : WHEN_IDLE;
  const options = [
    ...(sandbox ? [{ value: IDLE, label: lifetimeLabel(idle) }] : []),
    ...[...IDLE_CHOICES, ...hours].map((h) => ({ value: String(h), label: lifetimeLabel({ idle_hours: h }) })),
    { value: AT, label: "Delete on a date…" },
  ];
  return (
    <div className="flex min-w-0 flex-col gap-2">
      <label className="flex items-center gap-2 text-[12.5px] text-muted">
        <Switch size="sm" checked={on} onCheckedChange={(c) => onChange(c ? start : null)} aria-label="Temporary" />
        Temporary
      </label>
      {value && (
        <div className="flex min-w-0 flex-wrap items-center gap-2">
          <Select
            label="Lifetime"
            className="w-64"
            value={choice}
            options={options}
            onChange={(v) => onChange(v === IDLE ? idle : v === AT ? { at: Date.now() + 7 * 86_400_000 } : { idle_hours: Number(v) })}
          />
          {"at" in value && (
            <input
              type="datetime-local"
              aria-label="Delete at"
              value={toLocal(value.at)}
              min={toLocal(Date.now() + 60_000)}
              onChange={(e) => {
                const at = new Date(e.target.value).getTime();
                if (Number.isFinite(at) && at > Date.now()) onChange({ at });
              }}
              className={`${field} w-52`}
            />
          )}
        </div>
      )}
      {value && (
        <p className="max-w-[56ch] text-[12px] leading-snug text-subtle">
          {sandbox ? "Then it's deleted, unless it has work that isn't pushed" : "Then it's unlinked from roll; nothing on its disk is touched"}. {choice === IDLE ? "A running command, an agent at work or an open terminal keeps it" : "You're told before"}, and Keep takes the lifetime off. While it hosts the gateway or runs threads, it waits and asks.
        </p>
      )}
    </div>
  );
}

/** Choosing the Gateway role on a machine the gateway isn't on offers to move it here. */
function GatewayOffer({ machine }: { machine: Machine }) {
  const g = useGatewayPlan();
  const m = useGatewayManage();
  if (!g.plan || g.plan.host === machine.id) return null;
  const busy = m.state.phase === "busy";
  return (
    <p className="mt-2 flex flex-wrap items-center gap-2 text-[12px] text-subtle" data-gateway-offer>
      The model gateway runs on another machine.
      <button type="button" disabled={busy} onClick={() => m.move(machine.id)} className="font-medium text-accent underline-offset-2 hover:underline disabled:opacity-50">
        Move it here
      </button>
    </p>
  );
}

/** The sheet's section: role (and what it does), colour, tags, Temporary. */
export function MachineRoleRows({ machine, auto, style }: { machine: Machine; auto: MachineColor; style: (s: MachineStyle) => Promise<void> }) {
  const role = machine.appearance.role;
  const lifetime = machine.temporary?.lifetime ?? null;
  return (
    <div className="space-y-3" data-machine-role>
      <div>
        <RolePicker value={role} onChange={(r) => void style({ role: r })} />
        {role && isPreset(role) && <p className="mt-1.5 text-[12px] text-subtle">{ROLE_MEANS[role]}</p>}
        {role === "gateway" && <GatewayOffer machine={machine} />}
      </div>
      <MachineColorPicker value={machine.appearance.color} auto={auto} onChange={(c) => void style({ color: c ?? null })} />
      <TagsField value={machine.appearance.tags ?? []} onChange={(tags) => void style({ tags })} />
      <LifetimePicker value={lifetime} sandbox={!!machine.sandbox} onChange={(l) => void style({ temporary: l })} />
    </div>
  );
}

/** What the new-sandbox popup asks besides its size: a role, a colour, Temporary (all optional). */
export interface SandboxLook {
  role: MachineRole | null;
  color: MachineColor | null;
  temporary: MachineLifetime | null;
}

export const NO_LOOK: SandboxLook = { role: null, color: null, temporary: null };

/** The body fields of `POST …/sandboxes` for a look (left out when unset). */
export const lookBody = (l: SandboxLook) => ({ ...(l.role && { role: l.role }), ...(l.color && { color: l.color }), ...(l.temporary && { temporary: l.temporary }) });

/** What's set, in a line ("Development · Temporary"), for the closed disclosure. */
function lookWords(l: SandboxLook): string {
  const words = [l.role ? roleLabel(l.role) : null, l.color ? colorName(l.color) : null, l.temporary ? "Temporary" : null].filter(Boolean);
  return words.length ? words.join(" · ") : "None";
}

/**
 * The popup's fields, folded under one quiet line until opened: a role, a colour, then Temporary.
 * Picking the Temporary role turns it on.
 */
export function SandboxLookFields({ value, onChange }: { value: SandboxLook; onChange: (l: SandboxLook) => void }) {
  const [open, setOpen] = useState(false);
  if (!open)
    return (
      <button type="button" onClick={() => setOpen(true)} aria-expanded={false} className="flex items-center gap-1.5 self-start rounded-md text-[12px] text-subtle transition-colors hover:text-fg" data-sandbox-look>
        <ChevronRight className="size-3.5" aria-hidden />
        Role, colour, temporary
        <span className="text-faint">{lookWords(value)}</span>
      </button>
    );
  return (
    <fieldset className="flex flex-col gap-2.5 rounded-xl border border-line px-3 py-2.5" data-sandbox-look>
      <legend className="sr-only">Role, colour and lifetime</legend>
      <RolePicker value={value.role ?? undefined} onChange={(role) => onChange({ ...value, role, temporary: role === "temporary" && !value.temporary ? WHEN_IDLE : value.temporary })} />
      <MachineColorPicker value={value.color ?? undefined} onChange={(c) => onChange({ ...value, color: c ?? null })} />
      <LifetimePicker value={value.temporary} sandbox start={WHEN_IDLE} onChange={(temporary) => onChange({ ...value, temporary })} />
    </fieldset>
  );
}
