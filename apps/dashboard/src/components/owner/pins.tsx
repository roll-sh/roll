import { BookMarked, GitMerge, Users } from "lucide-react";
import { useCallback, useRef, useState } from "react";
import { VisibilityBadge } from "@/components/code/shared";
import { ACTION_GO, ACTION_QUIET } from "@/components/header-actions";
import { tip } from "@/components/hover";
import { LanguageDot, RepoLink } from "@/components/owner/profile-activity";
import { Sparkline } from "@/components/repo/meta";
import { StarMark } from "@/components/repo/star";
import { useDismiss } from "@/components/menu-keys";
import { codeApi, type Repo } from "@/lib/code-api";
import { mainLanguage } from "@/lib/owner-page";
import { plural } from "@/lib/profile";

const H2 = "text-[14.5px] font-semibold tracking-[-0.02em]";
const QUIET = "inline-flex min-h-6 items-center text-[12.5px] text-muted outline-none transition-colors duration-150 hover:text-fg focus-visible:text-fg focus-visible:underline";
const said = (e: unknown) => (e instanceof Error && e.message ? e.message : "That didn't work. Try again.");

/** A month of landings as a line, where its card has room; each day answers the pointer with its count. */
function DailySpark({ values }: { values: number[] }) {
  const width = 108;
  const step = width / (values.length - 1);
  return (
    <span className="relative ml-auto hidden shrink-0 text-fg @[350px]:block">
      <Sparkline values={values} width={width} height={24} />
      {values.map((v, i) => {
        const back = values.length - 1 - i;
        return (
          <i
            key={i}
            {...tip(plural(v, "landing"), back === 0 ? "today" : plural(back, "day ago", "days ago"))}
            className="absolute -top-1.5 -bottom-1.5 hover:after:absolute hover:after:inset-y-0 hover:after:left-1/2 hover:after:w-px hover:after:bg-line-2"
            style={{ left: i * step - step / 2, width: step }}
          />
        );
      })}
    </span>
  );
}

function Pin({ repo: r, owner }: { repo: Repo; owner: string }) {
  const daily = r.stats.merges_daily ?? [];
  const month = daily.reduce((s, n) => s + n, 0);
  const lang = mainLanguage(r);
  return (
    <li className="@container flex min-h-[132px] min-w-0 flex-col rounded-xl border border-line bg-panel px-5 pt-[18px] pb-4 transition-colors duration-150 hover:border-line-2">
      <p className="flex min-w-0 items-center gap-2.5">
        <BookMarked className="size-[15px] shrink-0 text-subtle" strokeWidth={1.5} />
        <RepoLink full={r.full_name} block className="text-[15px] leading-6 font-semibold tracking-[-0.02em]">
          {r.owner.toLowerCase() !== owner.toLowerCase() && <span className="font-normal text-muted">{r.owner}/</span>}
          {r.name}
        </RepoLink>
        <VisibilityBadge visibility={r.visibility} />
      </p>
      <p className="mt-1.5 line-clamp-2 text-[13px] text-muted">{r.description || <span className="text-subtle">No description</span>}</p>
      <div className="mt-auto flex items-center gap-4 pt-3.5 text-[12.5px] text-muted">
        {lang && <LanguageDot name={lang} />}
        {!!r.stars_count && (
          <span className="flex shrink-0 items-center gap-1.5" {...tip(plural(r.stars_count, "star"))}>
            <StarMark on={false} />
            <span className="font-mono tabular-nums">{r.stars_count.toLocaleString("en-US")}</span>
          </span>
        )}
        <span className="flex shrink-0 items-center gap-1.5" {...tip(plural(month, "landing"), "in the last 30 days")}>
          <GitMerge className="size-[15px]" strokeWidth={1.5} />
          <span className="font-mono tabular-nums">{month.toLocaleString("en-US")}</span>
        </span>
        <span className="flex shrink-0 items-center gap-1.5" {...tip(plural(r.stats.contributors, "contributor"))}>
          <Users className="size-[15px]" strokeWidth={1.5} />
          <span className="font-mono tabular-nums">{r.stats.contributors}</span>
        </span>
        {daily.length > 1 && <DailySpark values={daily} />}
      </div>
    </li>
  );
}

const MAX_PINS = 6;

/**
 * Its owner's choice of what's pinned: up to six repositories, in the order ticked. A person picks
 * among their own and the ones they contributed to (`contributed`); an organisation among its own.
 */
function PinEditor({ owner, repos, contributed, pins, onSaved }: { owner: string; repos: Repo[]; contributed: Repo[]; pins: Repo[]; onSaved: (pins: Repo[]) => void }) {
  const [open, setOpen] = useState(false);
  const [picked, setPicked] = useState<string[]>([]);
  const [q, setQ] = useState("");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const close = useCallback(() => setOpen(false), []);
  useDismiss(open, close, root, trigger);
  const own = (r: Repo) => r.owner.toLowerCase() === owner.toLowerCase();
  const once = (list: Repo[]) => list.filter((r, i) => list.findIndex((x) => x.id === r.id) === i);
  const word = q.trim().toLowerCase();
  const match = (r: Repo) => !word || r.full_name.toLowerCase().includes(word);
  // What's pinned comes first in its group, so unticking is never a search away.
  const groups = [
    { title: "Yours", items: once([...pins.filter(own), ...repos]) },
    // Someone else's repository is pinned only when it's public: a profile is for everyone.
    { title: "Contributed to", items: once([...pins.filter((p) => !own(p)), ...contributed.filter((r) => r.visibility === "public")]) },
  ].filter((g) => g.items.length > 0);
  const count = groups.reduce((n, g) => n + g.items.length, 0);
  const start = () => {
    setPicked(pins.map((p) => p.full_name));
    setError("");
    setQ("");
    setOpen(!open);
  };
  const save = async () => {
    setSaving(true);
    setError("");
    try {
      onSaved((await codeApi.setPins(owner, picked)).pins);
      close();
    } catch (e) {
      setError(said(e));
    } finally {
      setSaving(false);
    }
  };
  return (
    <div ref={root} className="relative">
      <button ref={trigger} type="button" aria-expanded={open} onClick={start} className={QUIET}>
        Customise pins
      </button>
      {open && (
        <div className="pop pop-in absolute top-[calc(100%+8px)] right-0 z-30 w-80 max-w-[calc(100vw-2rem)] origin-top-right rounded-xl p-3 motion-reduce:animate-none">
          <p className="px-1.5 text-[12.5px] text-muted">
            Up to {MAX_PINS} repositories{groups.length > 1 ? ", yours or ones you contributed to" : ""}, in the order you tick them.{" "}
            <span className="font-mono tabular-nums">{picked.length}</span> picked.
          </p>
          {count > 8 && (
            <input
              type="search"
              value={q}
              onChange={(e) => setQ(e.target.value)}
              placeholder="Filter repositories"
              aria-label="Filter repositories"
              className="mt-2 h-8 w-full rounded-md border border-line bg-transparent px-2.5 text-[13px] outline-none placeholder:text-subtle focus:border-line-2"
            />
          )}
          <div className="mt-2 max-h-64 overflow-y-auto overscroll-contain">
            {groups.map((g) => {
              const items = g.items.filter(match);
              if (items.length === 0) return null;
              return (
                <div key={g.title}>
                  {groups.length > 1 && <p className="px-1.5 pt-2 pb-1 text-[11.5px] text-subtle">{g.title}</p>}
                  <ul>
                    {items.map((r) => {
                      const on = picked.includes(r.full_name);
                      return (
                        <li key={r.id}>
                          <label className="flex cursor-pointer items-center gap-2.5 rounded-md px-1.5 py-1.5 text-[13px] transition-colors duration-150 hover:bg-fg/[0.06] has-disabled:cursor-default has-disabled:opacity-50">
                            <input
                              type="checkbox"
                              checked={on}
                              disabled={!on && picked.length >= MAX_PINS}
                              onChange={() => setPicked(on ? picked.filter((p) => p !== r.full_name) : [...picked, r.full_name])}
                              className="size-3.5 accent-accent"
                            />
                            <span className="truncate">{own(r) ? r.name : r.full_name}</span>
                            {r.visibility !== "public" && <span className="ml-auto shrink-0 text-[11px] text-subtle">{r.visibility}</span>}
                          </label>
                        </li>
                      );
                    })}
                  </ul>
                </div>
              );
            })}
            {word && !groups.some((g) => g.items.some(match)) && <p className="px-1.5 py-3 text-[12.5px] text-subtle">Nothing matches.</p>}
          </div>
          {error && (
            <p role="alert" className="mt-2 px-1.5 text-[12.5px] text-danger">
              {error}
            </p>
          )}
          <div className="mt-3 flex justify-end gap-2">
            <button type="button" onClick={close} className={ACTION_QUIET}>
              Cancel
            </button>
            <button type="button" onClick={save} disabled={saving} className={`${ACTION_GO} disabled:opacity-60`}>
              {saving ? "Saving…" : "Save"}
            </button>
          </div>
        </div>
      )}
    </div>
  );
}


/**
 * An owner's pinned repositories as cards, two across; with none pinned, `fallback` under its own
 * title (the popular ones), or nothing. Who manages the owner can choose the pins: their own, and for
 * a person the ones they contributed to.
 */
export function Pinned({
  owner,
  repos,
  pins,
  onPins,
  manages,
  fallback,
  contributed = [],
}: {
  owner: string;
  /** The owner's own repos: what the editor offers. */
  repos: Repo[];
  pins: Repo[];
  onPins: (pins: Repo[]) => void;
  manages: boolean;
  fallback?: { title: string; repos: Repo[] };
  /** A person's: the repos of others they contributed to, which they can pin too. */
  contributed?: Repo[];
}) {
  const shown = pins.length ? pins : (fallback?.repos ?? []);
  if (shown.length === 0 && !manages) return null;
  return (
    <section>
      <div className="mb-3.5 flex items-baseline justify-between gap-4">
        <h2 className={H2}>{pins.length || !fallback ? "Pinned" : fallback.title}</h2>
        {manages && <PinEditor owner={owner} repos={repos} contributed={contributed} pins={pins} onSaved={onPins} />}
      </div>
      {shown.length === 0 ? (
        <p className="rounded-xl border border-dashed border-line px-6 py-8 text-center text-[13px] text-subtle">Pin the repositories people should see first.</p>
      ) : (
        <ul className="grid gap-3.5 md:grid-cols-2">
          {shown.map((r) => (
            <Pin key={r.id} repo={r} owner={owner} />
          ))}
        </ul>
      )}
    </section>
  );
}
