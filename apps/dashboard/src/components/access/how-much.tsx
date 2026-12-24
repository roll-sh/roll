import { Check, ChevronDown, Hand, Minus } from "lucide-react";
import type { ReactNode } from "react";
import { describeRule, type Catalog, type Preset, type Rule } from "@/lib/access-api";
import { plainRules, rulesIn, tabName } from "@/lib/consent";
import { useWorkspace } from "@/lib/workspace-store";
import { onDemand } from "../on-demand";

// The whole rules builder: for whoever opens it, not for everyone who connects an app.
const Builder = onDemand(() => import("./builder").then((m) => m.Builder));

/** How much someone gives: one of the tabs, maybe in one project, or rules of their own (`tab` null). */
export interface Choice {
  tab: Preset | null;
  project: string;
  custom: Rule[];
}
export const rulesOfChoice = (c: Choice): Rule[] => (c.tab ? rulesIn(c.tab, c.project) : c.custom);

/**
 * How much a connection or a token may do, the same everywhere: tabs, what the picked one means in
 * plain words, and where it holds. "Choose exactly" opens the whole builder in its place.
 */
export function HowMuch({
  label,
  tabs,
  catalog,
  value,
  onChange,
  exact,
  onExact,
  askOtherwise,
  when,
  more,
}: {
  /** What the tabs are, for a screen reader. */
  label: string;
  tabs: Preset[];
  catalog: Catalog;
  value: Choice;
  onChange: (c: Choice) => void;
  exact: boolean;
  onExact: (open: boolean) => void;
  askOtherwise: boolean;
  /** Beside where it works: when it ends. */
  when: ReactNode;
  /** Under the builder, once it's open. */
  more?: ReactNode;
}) {
  const ws = useWorkspace();
  const { tab, project, custom } = value;
  const rules = rulesOfChoice(value);
  const projectName = (id: string) => ws.projects.find((p) => p.id === id)?.name ?? id;
  return (
    <div>
      {/* Open, the builder has its own places to start from and its own "Where". */}
      {!exact && (
        <div role="radiogroup" aria-label={label} className="grid auto-cols-fr grid-flow-col gap-1 rounded-lg border border-line-2 bg-bg p-1">
          {tabs.map((p) => (
            <Tab
              key={p.id}
              on={tab?.id === p.id}
              onPick={() => onChange({ ...value, tab: p })}
            >
              {tabName(p)}
            </Tab>
          ))}
          {custom.length > 0 && (
            <Tab on={tab === null} onPick={() => onChange({ ...value, tab: null })}>
              Your own
            </Tab>
          )}
        </div>
      )}

      {exact ? (
        <div className="arrive space-y-4">
          <Builder catalog={catalog} rules={rules} askOtherwise={askOtherwise} onChange={(r) => onChange({ ...value, tab: null, custom: r })} />
          {more}
        </div>
      ) : (
        <div key={tab?.id ?? "custom"} className="arrive mt-3.5">
          {tab ? (
            <Plain rules={rules} askOtherwise={askOtherwise} />
          ) : rules.length === 0 ? (
            <p className="text-[12.5px] text-danger">Nothing is allowed yet.</p>
          ) : (
            <div className="space-y-1">
              {rules.map((r, i) => (
                <p key={i} className="text-[12.5px] text-muted">
                  {describeRule(r, projectName)}
                </p>
              ))}
            </div>
          )}
        </div>
      )}

      <div className={`mt-3.5 grid gap-2 ${tab && !exact ? "grid-cols-2" : ""}`}>
        {tab && !exact && (
          <Pick label="Where it works" value={project} onChange={(p) => onChange({ ...value, project: p })}>
            <option value="">{ws.projects.length ? "All my projects" : "Everything I have"}</option>
            {ws.projects.map((p) => (
              <option key={p.id} value={p.id}>
                Only {p.name}
              </option>
            ))}
          </Pick>
        )}
        {when}
      </div>
      <Fold open={exact} onToggle={() => onExact(!exact)}>
        {exact ? "Back to the short version" : "Choose exactly what it can do"}
      </Fold>
    </div>
  );
}

/** A line that opens more under it. */
export function Fold({ open, onToggle, children }: { open: boolean; onToggle: () => void; children: ReactNode }) {
  return (
    <button type="button" onClick={onToggle} aria-expanded={open} className="mt-2.5 flex items-center gap-1 text-[12px] text-muted transition-colors hover:text-fg">
      {children}
      <ChevronDown className={`size-3.5 transition-transform duration-150 ${open ? "rotate-180" : ""}`} />
    </button>
  );
}

function Tab({ on, onPick, children }: { on: boolean; onPick: () => void; children: ReactNode }) {
  return (
    <button
      type="button"
      role="radio"
      aria-checked={on}
      onClick={onPick}
      className={`h-8 truncate rounded-md px-1 text-[12.5px] font-medium transition-colors duration-150 ${on ? "bg-fg/[0.1] text-fg" : "text-muted hover:text-fg"}`}
    >
      {children}
    </button>
  );
}

const select = "h-9 w-full appearance-none rounded-lg border border-line-2 bg-bg pr-8 pl-3 text-[13px] outline-none transition-colors focus:border-accent/60";

/** A select as these screens have them. */
export function Pick({ label, value, onChange, children }: { label: string; value: string; onChange: (v: string) => void; children: ReactNode }) {
  return (
    <label className="relative block min-w-0">
      <span className="sr-only">{label}</span>
      <select value={value} onChange={(e) => onChange(e.target.value)} className={select}>
        {children}
      </select>
      <ChevronDown aria-hidden className="pointer-events-none absolute top-2.5 right-2.5 size-4 text-subtle" />
    </label>
  );
}

/** What the rules mean: what it does, what it asks about first, and what it can't do. */
function Plain({ rules, askOtherwise }: { rules: Rule[]; askOtherwise: boolean }) {
  const { can, asks, cant, only } = plainRules(rules, askOtherwise);
  const row = (key: string, icon: ReactNode, text: string, tone = "text-fg") => (
    <li key={key} className={`flex items-start gap-2.5 text-[13px] leading-[1.45] ${tone}`}>
      <span className="mt-[2px] shrink-0">{icon}</span>
      {text}
    </li>
  );
  return (
    <ul className="space-y-1.5">
      {can.map((c) => row(c, <Check className="size-3.5 text-ok" />, c))}
      {asks && row("asks", <Hand className="size-3.5 text-accent" />, asks)}
      {cant && row("cant", <Minus className="size-3.5 text-subtle" />, cant, "text-muted")}
      {only.map((o) => row(o, <Minus className="size-3.5 text-subtle" />, o, "text-muted"))}
    </ul>
  );
}
