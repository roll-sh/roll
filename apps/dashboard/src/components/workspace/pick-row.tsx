import { ArrowLeft, ArrowUpRight, Check, ChevronRight, LoaderCircle, Lock, Search, X } from "lucide-react";
import { useEffect, useRef, type ReactNode, type Ref } from "react";
import { Link } from "@/components/link";
import { Skeleton } from "../loading";

/**
 * What every "add something" list and step on the canvas is made of (Add, a card's "+", Add a
 * repository, New service, an MCP server): one header, one search field, one row, one footer, so
 * they read as one thing. The popup they open in is `make-dialog.tsx`.
 */

/**
 * Where the keyboard goes when a step opens: a field that takes it keeps it, else the step's own box
 * (the button that opened the step went with the last one). Escape and Tab then start in the step.
 */
export function useStepFocus(step: string) {
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const at = document.activeElement;
    if (!at || at === document.body || at.getAttribute("role") === "dialog") box.current?.focus({ preventScroll: true });
  }, [step]);
  return box;
}

/** A step's header: the way back when there is one, what it is, and close. */
export function MakeHead({ title, mark, sub, onBack, backLabel = "Back", onClose }: { title: ReactNode; mark?: ReactNode; sub?: ReactNode; onBack?: () => void; backLabel?: string; onClose?: () => void }) {
  return (
    <div className={`flex shrink-0 items-center gap-2.5 pr-2.5 pl-4 ${sub ? "pt-3.5 pb-2" : "min-h-13 py-2"}`}>
      {onBack && (
        <button type="button" onClick={onBack} aria-label={backLabel} title={backLabel} className="-ml-1.5 grid size-7 shrink-0 place-items-center rounded-md text-muted transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg">
          <ArrowLeft className="size-4" strokeWidth={1.5} />
        </button>
      )}
      {mark}
      <div className="min-w-0 flex-1 leading-tight">
        <h2 className="truncate text-[14.5px] font-semibold tracking-[-0.02em]">{title}</h2>
        {sub && <p className="mt-0.5 truncate text-[11.5px] text-muted">{sub}</p>}
      </div>
      {onClose && (
        <button type="button" onClick={onClose} aria-label="Close" className="grid size-7 shrink-0 place-items-center rounded-md text-subtle transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg">
          <X className="size-4" strokeWidth={1.5} />
        </button>
      )}
    </div>
  );
}

/** The search over a list; Enter takes its first row. */
export function SearchField({ value, onChange, onEnter, placeholder, label, ref }: { value: string; onChange: (v: string) => void; onEnter: () => void; placeholder: string; label: string; ref?: Ref<HTMLInputElement> }) {
  return (
    <div className="shrink-0 px-3 pb-2">
      <label className="flex h-9 items-center gap-2 rounded-lg border border-line-2 bg-canvas px-2.5 text-subtle transition-colors duration-150 focus-within:border-line-3">
        <Search className="size-3.5 shrink-0" strokeWidth={1.5} />
        <input
          ref={ref}
          value={value}
          onChange={(e) => onChange(e.target.value)}
          onKeyDown={(e) => {
            if (e.key !== "Enter") return;
            // Never submits a form the list sits in.
            e.preventDefault();
            onEnter();
          }}
          placeholder={placeholder}
          aria-label={label}
          spellCheck={false}
          autoComplete="off"
          className="min-w-0 flex-1 bg-transparent text-[13px] text-fg outline-none placeholder:text-subtle"
        />
      </label>
    </div>
  );
}

export const Group = ({ children }: { children: ReactNode }) => <div className="px-2 pt-3 pb-1 text-[11px] font-medium text-subtle first:pt-1">{children}</div>;

/** An icon on the raised tile the rows' marks share. */
export const Tile = ({ children }: { children: ReactNode }) => <span className="grid size-6 shrink-0 place-items-center rounded-md border border-line-2 bg-raised text-fg inset-shadow-highlight">{children}</span>;

/**
 * One thing to pick, on one line: its mark, its name, and one quiet note at the right (`note`, short
 * and always whole; or `sub`, a phrase that gives way to the name). `action` is what a click does,
 * said in the note's place under the pointer, not on every row at once.
 */
export function PickRow({
  mark,
  title,
  tip,
  sub,
  note,
  action,
  locked,
  disabled,
  busy,
  done,
  href,
  onClick,
}: {
  mark: ReactNode;
  title: ReactNode;
  /** The row's tooltip: what the line has no room for, or why it can't be picked. */
  tip?: string;
  sub?: string;
  note?: ReactNode;
  action?: string;
  locked?: boolean;
  disabled?: boolean;
  busy?: boolean;
  done?: boolean;
  /** Another page instead of a step here. */
  href?: string;
  onClick?: () => void;
}) {
  const live = !disabled && !done && !busy;
  const swap = action && live;
  const body = (
    <>
      {mark}
      <span className={`flex items-center gap-1.5 text-[13px] ${sub ? "shrink-0" : "min-w-0 flex-1"} ${done || disabled ? "opacity-55" : ""}`}>
        <span className="truncate">{title}</span>
        {locked && <Lock className="size-3.5 shrink-0 text-subtle" strokeWidth={1.5} aria-label="private" />}
      </span>
      {sub && <span className="ml-auto min-w-0 truncate pl-3 text-right text-[11.5px] text-subtle">{sub}</span>}
      {done ? (
        <Check className="size-3.5 shrink-0 text-accent" aria-label="Added" />
      ) : busy ? (
        <LoaderCircle className="size-3.5 shrink-0 animate-spin text-accent motion-reduce:animate-none" />
      ) : (
        (note || swap) && (
          <span className="grid shrink-0 items-center justify-items-end text-[11.5px] text-subtle *:col-start-1 *:row-start-1">
            {note && <span className={swap ? "transition-opacity duration-150 group-hover/row:opacity-0 group-focus-visible/row:opacity-0" : ""}>{note}</span>}
            {swap && (
              <span aria-hidden className="font-medium text-fg opacity-0 transition-opacity duration-150 group-hover/row:opacity-100 group-focus-visible/row:opacity-100">
                {action}
              </span>
            )}
          </span>
        )
      )}
      {href && <ChevronRight className="size-3.5 shrink-0 text-subtle" strokeWidth={1.5} />}
    </>
  );
  const cls = "group/row flex h-9 w-full items-center gap-2.5 rounded-lg px-2 text-left transition-colors duration-100 hover:bg-fg/[0.05] focus-visible:bg-fg/[0.07] disabled:hover:bg-transparent";
  return href ? (
    <Link href={href} title={tip} className={cls}>
      {body}
    </Link>
  ) : (
    <button type="button" onClick={onClick} disabled={!live} title={tip} className={cls}>
      {body}
    </button>
  );
}

/** The rows' places while they're asked for: the same height, so nothing moves when they arrive. */
export function PickRowsLoading({ rows = 6 }: { rows?: number }) {
  const widths = [46, 34, 52, 29, 41, 37];
  return (
    <div aria-hidden className="skeleton-in">
      {Array.from({ length: rows }, (_, i) => (
        <div key={i} className="flex h-9 items-center gap-2.5 px-2">
          <Skeleton className="size-6 shrink-0 rounded-md" />
          <Skeleton className="h-2.5" style={{ width: `${widths[i % widths.length]}%` }} />
        </div>
      ))}
    </div>
  );
}

/** A list's foot: the other ways in, always in reach however long the list. */
export const PickFoot = ({ children }: { children: ReactNode }) => <div className="flex shrink-0 flex-wrap items-center gap-0.5 border-t border-line p-1.5">{children}</div>;

export function FootButton({ icon, label, children, end, onClick }: { icon: ReactNode; /** Its whole name, when the button's word is short. */ label?: string; children: ReactNode; /** At the foot's right. */ end?: boolean; onClick: () => void }) {
  return (
    <button type="button" onClick={onClick} aria-label={label} title={label} className={`flex h-8 items-center gap-1.5 rounded-lg px-2.5 text-[12.5px] text-muted transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg [&_svg]:size-3.5 [&_svg]:shrink-0 ${end ? "ml-auto" : ""}`}>
      {icon}
      {children}
    </button>
  );
}

/** The end of a list that has more elsewhere (repositories roll isn't given on GitHub). */
export function MoreElsewhere({ children, href, disabled, onClick }: { children: ReactNode; href?: string; disabled?: boolean; onClick?: () => void }) {
  const cls = "flex h-8 items-center gap-1 rounded-lg px-2 text-[12px] text-subtle transition-colors duration-150 hover:text-fg disabled:opacity-50";
  const body = (
    <>
      {children} <ArrowUpRight className="size-3.5" strokeWidth={1.5} />
    </>
  );
  return href ? (
    <a href={href} target="_blank" rel="noreferrer" className={cls}>
      {body}
    </a>
  ) : (
    <button type="button" onClick={onClick} disabled={disabled} className={cls}>
      {body}
    </button>
  );
}

/** A step's one primary button, in its footer. */
export function MakeButton({ busy, disabled, onClick, children }: { busy?: boolean; disabled?: boolean; onClick: () => void; children: ReactNode }) {
  return (
    <button
      type="button"
      onClick={onClick}
      disabled={disabled || busy}
      className="flex h-8 shrink-0 items-center gap-1.5 rounded-lg bg-fg px-3 text-[12.5px] font-medium text-bg transition-opacity duration-150 hover:opacity-90 disabled:opacity-50"
    >
      {busy && <LoaderCircle className="size-3.5 animate-spin motion-reduce:animate-none" />}
      {children}
    </button>
  );
}
