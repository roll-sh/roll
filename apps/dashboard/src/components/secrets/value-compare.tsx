import { Eye, EyeOff } from "lucide-react";
import { Fragment, useState } from "react";
import { diffLines, splitRows, type Side } from "@/lib/diff";
import type { Link } from "@/lib/secrets-api";
import { useSecrets } from "./secrets-page";
import { errorText, LinkChip, useMaskAgain } from "./ui";

/** One side: a value, or a link (no stored value), or neither (`empty` says why). */
export type Shown = { value: string | null; link: Link | null; empty: string };

/**
 * Two revealed values side by side, old then new. Multi-line values get a line diff; anything else
 * is shown whole. The caller holds the values only while they're shown (`useMaskAgain`).
 */
export function ValueCompare({ before, after, labels = ["before", "after"] }: { before: Shown; after: Shown; labels?: [string, string] }) {
  const same = before.value === after.value && JSON.stringify(before.link) === JSON.stringify(after.link);
  const lines = before.value !== null && after.value !== null && (before.value.includes("\n") || after.value.includes("\n"));
  return (
    <div className="fade-in mt-1.5 overflow-hidden rounded-lg border border-line-2 font-mono text-[11.5px]" data-revealed>
      <div className="grid grid-cols-2 border-b border-line-2 bg-panel-2/60 text-[10.5px] text-subtle">
        <span className="px-2 py-1">{labels[0]}</span>
        <span className="border-l border-line-2 px-2 py-1">{labels[1]}</span>
      </div>
      {lines ? (
        <div className="grid max-h-72 grid-cols-2 overflow-auto">
          {splitRows(diffLines(before.value ?? "", after.value ?? "")).map(([o, n], i) => (
            <Fragment key={i}>
              <DiffCell side={o} tone="del" />
              <DiffCell side={n} tone="add" border />
            </Fragment>
          ))}
        </div>
      ) : (
        <div className="grid grid-cols-2">
          <Whole shown={before} tone={same ? null : "del"} />
          <Whole shown={after} tone={same ? null : "add"} border />
        </div>
      )}
    </div>
  );
}

const TONE = { del: "bg-danger/[0.08] text-fg", add: "bg-ok/[0.08] text-fg" } as const;

function DiffCell({ side, tone, border = false }: { side: Side; tone: "del" | "add"; border?: boolean }) {
  const changed = side && side.kind === tone;
  return (
    <div className={`flex min-w-0 gap-2 px-2 py-px ${border ? "border-l border-line-2" : ""} ${changed ? TONE[tone] : side ? "text-muted" : "bg-fg/[0.02]"}`}>
      <span className="w-6 shrink-0 text-right text-faint tabular-nums select-none">{side ? (tone === "del" ? side.old : side.new) : ""}</span>
      <span className="min-w-0 break-all whitespace-pre-wrap">{side?.text ?? ""}</span>
    </div>
  );
}

function Whole({ shown, tone, border = false }: { shown: Shown; tone: "del" | "add" | null; border?: boolean }) {
  const { resourceName } = useSecrets();
  return (
    <div className={`min-w-0 px-2 py-1.5 ${border ? "border-l border-line-2" : ""} ${tone && shown.value !== null ? TONE[tone] : ""}`}>
      {shown.value !== null ? (
        <span className="block max-h-40 overflow-auto break-all whitespace-pre-wrap">{shown.value === "" ? <span className="text-subtle italic">empty</span> : shown.value}</span>
      ) : shown.link ? (
        <LinkChip link={shown.link} name={resourceName(shown.link)} />
      ) : (
        <span className="text-subtle italic">{shown.empty}</span>
      )}
    </div>
  );
}

/** Both sides of a `MaskedCompare` once revealed, and something to say about them (a weak value). */
export type Revealed = { before: Shown; after: Shown; note?: string };

/**
 * A value diff that starts masked: `load` reveals both sides (each read audited) when asked, and
 * they mask again like Reveal. For one row of a list a reviewer goes through.
 */
/** `held`: which sides have a value at all (an added key has none before it, a deleted one none after): an
 *  empty side reads "not set", never dots that look like a hidden value. */
export function MaskedCompare({ load, labels, held = [true, true] }: { load: () => Promise<Revealed>; labels: [string, string]; held?: [boolean, boolean] }) {
  const [shown, setShown] = useState<Revealed | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useMaskAgain(shown, () => setShown(null));
  const toggle = async () => {
    if (shown) return setShown(null);
    setBusy(true);
    setError(null);
    try {
      setShown(await load());
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  const eye = (
    <button
      type="button"
      onClick={toggle}
      disabled={busy}
      aria-expanded={!!shown}
      aria-label={shown ? "Hide the values" : "Reveal the values"}
      title={shown ? "Hide the values" : "Reveal both values (audited)"}
      className="ml-auto inline-flex items-center gap-1 rounded px-1 text-[10.5px] text-muted transition-colors hover:bg-fg/[0.05] hover:text-fg disabled:opacity-50"
    >
      {shown ? <EyeOff className="size-3.5" /> : <Eye className="size-3.5" />}
      <span className={shown ? "" : "hidden sm:inline"}>{busy ? "revealing…" : shown ? "hide" : "reveal"}</span>
    </button>
  );
  return (
    <div className="mt-1">
      {shown ? (
        <div className="relative">
          <ValueCompare before={shown.before} after={shown.after} labels={labels} />
          <span className="absolute top-1.5 right-1.5 flex">{eye}</span>
          {shown.note && (
            <p className="mt-1 text-[11px] text-danger" role="note">
              {shown.note}
            </p>
          )}
        </div>
      ) : (
        <div className="overflow-hidden rounded-lg border border-line-2 font-mono text-[11.5px]">
          <div className="grid grid-cols-2 text-[10.5px] text-subtle">
            <span className="truncate px-2 py-1">
              {labels[0]} {held[0] ? <span className="ml-1 hidden text-faint select-none sm:inline">••••••••</span> : <span className="ml-1 text-faint">not set</span>}
            </span>
            <span className="flex min-w-0 items-center border-l border-line-2 px-2 py-1">
              <span className="truncate">{labels[1]}</span>{" "}
              {held[1] ? <span className="ml-1 hidden text-faint select-none sm:inline">••••••••</span> : <span className="ml-1 text-faint">not set</span>}
              {eye}
            </span>
          </div>
        </div>
      )}
      {error && <p className="mt-1 text-[11px] text-danger">{error}</p>}
    </div>
  );
}
