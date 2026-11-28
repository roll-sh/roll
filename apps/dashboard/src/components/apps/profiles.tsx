import { useEffect, useState } from "react";
import { appsApi, formatMs, type ProfileFrame, type Profiles, type ProfileType } from "@/lib/apps-api";
import { formatBytes } from "@/lib/roll-api";
import { panel } from "../ui";

/** Frames drawn below the focused one, at most (a deeper stack reads in the pprof). */
const MAX_DEPTH = 28;
/** A frame narrower than this share of its row isn't drawn (its time is still its parent's). */
const MIN_SHARE = 0.004;

/** The frame a path of names from the root leads to (the root when it no longer exists). */
export function frameAt(root: ProfileFrame, path: string[]): { frame: ProfileFrame; path: string[] } {
  let frame = root;
  const kept: string[] = [];
  for (const name of path) {
    const next = frame.children.find((c) => c.name === name);
    if (!next) break;
    frame = next;
    kept.push(name);
  }
  return { frame, path: kept };
}

function amount(unit: Profiles["unit"], n: number) {
  return unit === "bytes" ? formatBytes(n) : formatMs(n / 1e6);
}

/** One frame and, under it, its callees, each as wide as its share. */
function Frame({ f, of, depth, unit, onFocus }: { f: ProfileFrame; of: number; depth: number; unit: Profiles["unit"]; onFocus: (name: string[]) => void }) {
  const share = of > 0 ? f.total / of : 0;
  const label = `${f.name} · ${amount(unit, f.total)} (${(share * 100).toFixed(1)}%), ${amount(unit, f.self)} its own`;
  return (
    <div className="min-w-0 transition-[width] duration-200 ease-out motion-reduce:transition-none" style={{ width: `${share * 100}%` }}>
      <button
        type="button"
        title={label}
        aria-label={label}
        onClick={() => onFocus([f.name])}
        className={`block h-5 w-full truncate rounded-[3px] border border-line px-1 text-left font-mono text-[10.5px] leading-[18px] text-muted hover:border-line-2 hover:text-fg ${f.name === "other" ? "bg-panel" : "bg-panel-2"}`}
      >
        {share > 0.03 ? f.name : ""}
      </button>
      {depth < MAX_DEPTH && f.children.length > 0 && (
        <div className="mt-px flex gap-px">
          {f.children
            .filter((c) => f.total > 0 && c.total / f.total >= MIN_SHARE)
            .map((c) => (
              <Frame key={c.name} f={c} of={f.total} depth={depth + 1} unit={unit} onFocus={(p) => onFocus([f.name, ...p])} />
            ))}
        </div>
      )}
    </div>
  );
}

/** The environment's profiles (`run.profiling`), merged as a flamegraph: CPU or heap, all
 *  deployments or one; a frame zooms in, its path zooms out. Shown once there's a profile. */
export function ProfilesPanel({ service, env, minutes }: { service: string; env: string; minutes: number }) {
  const [type, setType] = useState<ProfileType>("cpu");
  const [deployment, setDeployment] = useState("");
  const [data, setData] = useState<Profiles | null>(null);
  const [seen, setSeen] = useState(false);
  const [path, setPath] = useState<string[]>([]);
  const span = Math.min(Math.max(minutes, 5), 10_080);
  useEffect(() => {
    setSeen(false);
    setDeployment("");
    setPath([]);
  }, [service, env]);
  useEffect(() => {
    let alive = true;
    appsApi.profiles(service, env, type, span, deployment || undefined).then(
      (p) => {
        if (!alive) return;
        setData(p);
        if (p.profiles > 0 || p.deployments.length > 0) setSeen(true);
      },
      () => alive && setData(null),
    );
    return () => {
      alive = false;
    };
  }, [service, env, type, span, deployment]);
  if (!seen || !data) return null;
  const { frame, path: at } = frameAt(data.flamegraph, path);
  const crumbs = ["root", ...at];
  return (
    <section className={`${panel} overflow-hidden`} aria-label="Profiles">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-line px-4 py-2.5">
        <p className="text-[12px] text-muted">
          Profiles{" "}
          <span className="text-subtle">
            · {data.profiles} merged{data.cut ? " (the newest 600)" : ""}, {amount(data.unit, data.flamegraph.total)} {type === "cpu" ? "of CPU" : "in use on average"}
          </span>
        </p>
        <div className="flex items-center gap-2">
          <select value={type} onChange={(e) => (setType(e.target.value as ProfileType), setPath([]))} aria-label="Profile type" className="h-7 rounded-lg border border-line bg-panel px-2 font-mono text-[12px] outline-none">
            <option value="cpu">cpu</option>
            <option value="heap">heap</option>
          </select>
          <select value={deployment} onChange={(e) => (setDeployment(e.target.value), setPath([]))} aria-label="Deployment" className="h-7 max-w-[12rem] rounded-lg border border-line bg-panel px-2 font-mono text-[12px] outline-none">
            <option value="">every deployment</option>
            {data.deployments.map((d) => (
              <option key={d.deployment} value={d.deployment}>
                {d.deployment} · {d.profiles}
              </option>
            ))}
          </select>
        </div>
      </div>
      <div className="space-y-2 px-4 py-3">
        <nav aria-label="Zoom" className="flex flex-wrap items-center gap-1 font-mono text-[11px] text-subtle">
          {crumbs.map((c, i) => (
            <span key={`${i}-${c}`} className="flex items-center gap-1">
              {i > 0 && <span>›</span>}
              <button type="button" className={i === crumbs.length - 1 ? "text-fg" : "hover:text-fg"} onClick={() => setPath(at.slice(0, i))}>
                {c}
              </button>
            </span>
          ))}
        </nav>
        {frame.total === 0 ? (
          <p className="text-[12px] text-muted">No {type} samples here in this window.</p>
        ) : (
          <div className="flex gap-px">
            <Frame f={frame} of={frame.total} depth={0} unit={data.unit} onFocus={(p) => setPath([...at, ...p.slice(1)])} />
          </div>
        )}
      </div>
    </section>
  );
}
