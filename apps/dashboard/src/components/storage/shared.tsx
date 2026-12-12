import { Globe } from "lucide-react";
import { useCallback, useEffect, useState, type ReactNode } from "react";
import { Link } from "@/components/link";
import { storageApi, type Bucket, type StorageInfo } from "@/lib/storage-api";
import { errorMessage, getScope, StorageError, subscribe } from "@/lib/storage-session";
import { POLL_MS } from "../redis/shared";
import { adminsOnlyText, btn, primary } from "../ui";

export { Field, Segmented, useAction, type Run } from "../redis/shared";

/**
 * Poll the control plane: storage info and every bucket, as whoever the dashboard acts as (it starts
 * over when that changes). `offline`: rolld didn't answer; `denied`: it answered with an error (an
 * IAM user without permission to list buckets, say), and the buckets read as none.
 */
export function useStorage() {
  const [info, setInfo] = useState<StorageInfo | null>(null);
  const [buckets, setBuckets] = useState<Bucket[] | null>(null);
  const [offline, setOffline] = useState(false);
  const [denied, setDenied] = useState<string | null>(null);
  // A signed-in person who isn't roll's admin (the gate's operator_only), not an IAM policy's deny.
  const [admins, setAdmins] = useState(false);
  const [scope, setScope] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    const [i, b] = await Promise.allSettled([storageApi.info(), storageApi.buckets()]);
    const failed = [i, b].filter((r): r is PromiseRejectedResult => r.status === "rejected");
    if (failed.some((r) => !(r.reason instanceof StorageError))) {
      setOffline(true);
      return;
    }
    setOffline(false);
    if (i.status === "fulfilled") setInfo(i.value);
    setBuckets(b.status === "fulfilled" ? b.value : []);
    setDenied(failed.length ? errorMessage(failed[0].reason) : null);
    setAdmins(failed.some((r) => r.reason instanceof StorageError && (r.reason.code === "operator_only" || adminsOnlyText(r.reason.message))));
  }, []);

  useEffect(() => {
    const update = () => setScope(getScope());
    update();
    return subscribe(update);
  }, []);

  useEffect(() => {
    if (scope === null) return;
    let alive = true;
    let timer: ReturnType<typeof setTimeout>;
    setBuckets(null);
    let sleeping = false;
    const loop = async () => {
      sleeping = false;
      // A hidden tab reads nothing; shown again, it reads at once.
      if (document.visibilityState === "hidden") {
        if (alive) {
          sleeping = true;
          timer = setTimeout(loop, POLL_MS * 2);
        }
        return;
      }
      await refresh();
      if (alive) {
        sleeping = true;
        timer = setTimeout(loop, POLL_MS * 2);
      }
    };
    loop();
    const back = () => {
      // Only a loop that's waiting: one mid-read goes on as it is.
      if (document.visibilityState !== "visible" || !sleeping) return;
      clearTimeout(timer);
      void loop();
    };
    document.addEventListener("visibilitychange", back);
    return () => {
      alive = false;
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", back);
    };
  }, [refresh, scope]);

  return { info, buckets, offline, denied, admins, refresh };
}

/** Tabs kept in the URL hash, like the Redis pages. */
export function useHashTab<T extends string>(tabs: readonly T[], initial: T) {
  const [tab, setTabRaw] = useState<T>(initial);
  useEffect(() => {
    const h = window.location.hash.slice(1) as T;
    if (tabs.includes(h)) setTabRaw(h);
  }, [tabs]);
  const setTab = (t: T) => {
    setTabRaw(t);
    window.history.replaceState(null, "", t === initial ? window.location.pathname : `#${t}`);
  };
  return [tab, setTab] as const;
}

export function TabNav<T extends string>({
  tabs,
  tab,
  onChange,
  label,
  counts = {},
  links = [],
}: {
  tabs: readonly { value: T; label: string }[];
  tab: T;
  onChange: (t: T) => void;
  label: string;
  counts?: Partial<Record<T, number>>;
  /** Other pages, after the tabs and styled like them. */
  links?: readonly { href: string; label: string }[];
}) {
  return (
    <nav className="mt-6 flex gap-1 overflow-x-auto scroll-fade-x border-b border-line" aria-label={label}>
      {tabs.map((t) => (
        <button
          key={t.value}
          onClick={() => onChange(t.value)}
          aria-current={t.value === tab ? "page" : undefined}
          className={`-mb-px shrink-0 border-b px-3 py-2 text-[13px] transition ${
            t.value === tab ? "border-fg text-fg" : "border-transparent text-muted hover:text-fg"
          }`}
        >
          {t.label}
          {!!counts[t.value] && <span className="ml-1.5 font-mono text-[11px] text-subtle">{counts[t.value]}</span>}
        </button>
      ))}
      {links.length > 0 && <span className="mx-1 my-2 w-px shrink-0 bg-line" aria-hidden />}
      {links.map((l) => (
        <Link key={l.href} href={l.href} className="-mb-px shrink-0 border-b border-transparent px-3 py-2 text-[13px] text-muted transition hover:text-fg">
          {l.label}
        </Link>
      ))}
    </nav>
  );
}

export function PublicBadge() {
  return (
    <span
      className="inline-flex items-center gap-1 rounded-md border border-line px-1.5 py-px text-[10px] text-muted"
      title="Objects can be read without credentials"
    >
      <Globe className="size-3.5" /> public
    </span>
  );
}


/** A labelled checkbox with a one-line explanation. */
export function Check({
  checked,
  onChange,
  label,
  hint,
  disabled,
}: {
  checked: boolean;
  onChange: (v: boolean) => void;
  label: string;
  hint?: string;
  disabled?: boolean;
}) {
  return (
    <label className={`flex items-start gap-2 text-[13px] ${disabled ? "opacity-60" : "cursor-pointer"}`}>
      <input
        type="checkbox"
        checked={checked}
        disabled={disabled}
        onChange={(e) => onChange(e.target.checked)}
        className="mt-0.5 accent-accent"
      />
      <span className="min-w-0">
        <span className="block">{label}</span>
        {hint && <span className="block text-[12px] text-subtle">{hint}</span>}
      </span>
    </label>
  );
}

/** A small toggle chip (event types, methods). */
export function Chip({ on, onClick, children, title }: { on: boolean; onClick: () => void; children: ReactNode; title?: string }) {
  return (
    <button
      type="button"
      aria-pressed={on}
      title={title}
      onClick={onClick}
      className={`rounded-md border px-2 py-1 font-mono text-[11px] transition ${
        on ? "border-line-2 bg-panel-2 text-fg" : "border-line text-subtle hover:text-fg"
      }`}
    >
      {children}
    </button>
  );
}

/** Two-step confirmation for a small, reversible-ish action inside a row. */
export function InlineConfirm({
  label,
  busy,
  onConfirm,
  onCancel,
  danger = true,
}: {
  label: string;
  busy: boolean;
  onConfirm: () => void;
  onCancel: () => void;
  danger?: boolean;
}) {
  return (
    <span className="flex shrink-0 gap-1.5">
      <button
        type="button"
        disabled={busy}
        onClick={onConfirm}
        className={
          danger
            ? "inline-flex items-center gap-1.5 rounded-lg bg-danger-fill px-2.5 py-1.5 text-[12px] font-medium text-white transition hover:opacity-85 disabled:opacity-40"
            : primary
        }
      >
        {busy ? <span className="shimmer">Working…</span> : label}
      </button>
      <button type="button" onClick={onCancel} className={btn}>
        Cancel
      </button>
    </span>
  );
}

/** Thin progress bar (uploads). */
export function Progress({ value }: { value: number }) {
  return (
    <div className="h-1 overflow-hidden rounded-full bg-line">
      <div
        className="h-full rounded-full bg-accent transition-[width] duration-200 ease-out motion-reduce:transition-none"
        style={{ width: `${Math.min(100, Math.max(0, value * 100))}%` }}
      />
    </div>
  );
}
