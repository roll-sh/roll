import { useMemo, useState } from "react";
import { appsApi, type ProfileFrame, type Profiles as Read } from "@/lib/apps-api";
import { showNotice } from "@/lib/notice";
import { Choice, Pick } from "../settings";
import { Heard, Say } from "../states";
import type { Desk } from "./desk";
import { bytes, flameOf, frameName, hottest, share, time, type Bar } from "./figures";
import { Answer, TurnOn } from "./figures-parts";
import { useProfiles, type Figures } from "./figures-read";
import { titleOf } from "./model";

/** Which part of the code takes the time or the memory, as its instances measured it. */
export function Profiles({ desk, figures }: { desk: Desk; figures: Figures }) {
  const { app, rights, asked, go } = desk;
  const on = !!figures.run?.profiling;
  const type = asked.metric === "heap" ? "heap" : "cpu";
  const heard = useProfiles(on ? figures.at : null, type, figures.short, asked.item);
  const turn = async (profiling: boolean, say: string, undo = true) => {
    const done = await app.act("measure", "Couldn't change it", () => appsApi.update(app.id, { run: { profiling } }));
    if (done) showNotice({ text: say, action: undo ? { label: "Undo", run: () => void turn(!profiling, "It's as it was", false) } : undefined });
  };
  if (!on)
    return (
      <TurnOn title="Which part of the code takes the time" may={rights.service} busy={app.acting === "measure"} on={() => void turn(true, "On. It measures from the next deploy")} whose="somebody who can change the app in every environment">
        A few times a second it looks at what the code is doing, in Node.js and Python apps. It says which functions take the CPU and which hold the memory. It starts with the next deploy.
      </TurnOn>
    );
  const deploys = app.deploys.value ?? [];
  return (
    <Heard of={heard} what="its profiles">
      {(read) => (
        <>
          <div className="an-tools">
            <Choice label="What it shows" value={type} options={[["cpu", "CPU"], ["heap", "Memory"]] as const} onChange={(v) => go({ metric: v === "cpu" ? null : v }, true)} />
            {read.deployments.length > 1 && (
              <Pick label="Deployment" value={asked.item ?? ""} options={[["", "Every deployment"], ...read.deployments.map((d) => [d.deployment, deploys.find((x) => x.id === d.deployment) ? titleOf(deploys.find((x) => x.id === d.deployment)!, deploys).title : "An older deployment"] as const)]} onChange={(item) => go({ item: item || null }, true)} />
            )}
            {rights.service && (
              <button type="button" className="an-link" disabled={!!app.acting} onClick={() => void turn(false, "Off, from the next deploy")}>
                Turn it off
              </button>
            )}
          </div>
          {read.flamegraph.total ? <Flame key={type + (asked.item ?? "")} read={read} /> : <Say title="Nothing measured yet">Its instances send a profile about once a minute while they run, from the first deploy after it was turned on.</Say>}
        </>
      )}
    </Heard>
  );
}

const ROW = 22;
function Flame({ read }: { read: Read }) {
  const all = useMemo(() => flameOf(read.flamegraph), [read]);
  const top = useMemo(() => hottest(read.flamegraph, 5), [read]);
  const [path, zoom] = useState("0");
  const [shown, show] = useState<Bar>();
  const total = read.flamegraph.total;
  const in_ = all.find((b) => b.path === path) ?? all[0];
  const said = (v: number) => (read.unit === "bytes" ? bytes(v) : time(v / 1e6));
  const depth = Math.max(...all.map((b) => b.depth)) + 1;
  const [first] = top;
  const about = shown ?? in_;
  const named = frameName(about.frame.name);
  // What's zoomed in on is as wide as all of it; what it was called from stays over it, and the rest is out of sight.
  const near = (b: Bar) => b.path.startsWith(path) || path.startsWith(b.path + ".");
  return (
    <>
      {first && <Answer said={{ title: `${frameName(first.name).name} ${read.unit === "bytes" ? "holds" : "takes"} the most`, text: `${share(first.self, total)} of the ${read.unit === "bytes" ? "memory" : "CPU time"} by itself${frameName(first.name).at ? `, at ${frameName(first.name).at}` : ""}.` }} />}
      <p className="an-frame" aria-live="polite">
        <strong>{about.path === "0" ? "Everything" : named.name}</strong>
        {named.at && <code>{named.at}</code>}
        <span>
          {share(about.frame.total, total)}, {said(about.frame.total)}
          {about.frame.self > 0 && about.path !== "0" && `. By itself ${share(about.frame.self, total)}`}
        </span>
        {path !== "0" && (
          <button type="button" className="an-link" onClick={() => zoom("0")}>
            Show all of it
          </button>
        )}
      </p>
      <div className="an-flame" style={{ height: depth * ROW }} onPointerLeave={() => show(undefined)}>
        {all.filter(near).map((b) => {
          const over = path.startsWith(b.path + ".");
          return (
            <button
              key={b.path}
              type="button"
              aria-label={`${frameName(b.frame.name).name}, ${share(b.frame.total, total)}`}
              data-heat={heat(b.frame, total)}
              data-on={b.path === path || undefined}
              style={{ top: b.depth * ROW, left: `${over ? 0 : ((b.x - in_.x) / in_.width) * 100}%`, width: `${over ? 100 : (b.width / in_.width) * 100}%` }}
              onPointerEnter={() => show(b)}
              onFocus={() => show(b)}
              onBlur={() => show(undefined)}
              onClick={() => zoom(b.path)}
            >
              {b.path === "0" ? "Everything" : frameName(b.frame.name).name}
            </button>
          );
        })}
      </div>
      <p className="ap-none">
        From {read.profiles} {read.profiles === 1 ? "profile" : "profiles"}. A wide one takes more. Press one to look inside it.
      </p>
    </>
  );
}
/** How much of it is its own work, in four steps. */
const heat = (f: ProfileFrame, total: number) => Math.min(3, Math.floor((f.self / total) * 25));
