import { useCallback, useEffect, useState } from "react";
import { ChevronRight } from "lucide-react";
import { TraceWaterfall } from "@/components/apps/metrics";
import { appsApi, formatMs, type ErrorGroup, type TraceSummary } from "@/lib/apps-api";
import { noticeFailed, showNotice } from "@/lib/notice";
import { Button, Failed, Say, Wait } from "../states";
import type { Desk } from "./desk";
import { titleOf } from "./model";
import { At } from "./parts";
import { ago, stamp } from "./words";

type State = NonNullable<ErrorGroup["state"]>;
/** The errors of the last day, the same ones together, and the requests that took longest. */
export function Errors({ desk }: { desk: Desk }) {
  const { app, go, rights } = desk;
  const { id, name } = app;
  const [groups, setGroups] = useState<ErrorGroup[]>();
  const [slow, setSlow] = useState<TraceSummary[]>();
  const [error, setError] = useState<Error>();
  const [open, setOpen] = useState<string>();
  const [rest, setRest] = useState(false);
  const traced = !!app.env.value?.traces;

  const read = useCallback(async () => {
    setError(undefined);
    // Its lines are what it printed: they stay in this place, and are asked for when it's opened.
    await Promise.all([
      appsApi.errors(id, name).then(({ groups }) => setGroups(groups), setError),
      traced && appsApi.traces(id, name).then(({ traces }) => setSlow([...traces].sort((a, b) => b.ms - a.ms).slice(0, 12)), () => {}),
    ]);
  }, [id, name, traced]);
  useEffect(() => {
    void read();
    const every = setInterval(() => void read(), 30_000);
    return () => clearInterval(every);
  }, [read]);

  const mark = async (g: ErrorGroup, state: State) => {
    const was = g.state ?? "open";
    const put = (s: State) => setGroups((all) => all?.map((x) => (x.fingerprint === g.fingerprint ? { ...x, state: s } : x)));
    put(state);
    try {
      await appsApi.setErrorState(id, name, g.fingerprint, state);
      if (state !== "open") showNotice({ text: state === "resolved" ? "Done. You hear about it if it comes back." : "Muted. You don't hear about it again.", action: { label: "Undo", run: () => void mark({ ...g, state }, was) } });
    } catch (e) {
      put(was);
      noticeFailed("Couldn't change it", e);
    }
  };

  if (!groups) return error ? <Failed what="its errors" error={error} again={read} /> : <Wait />;
  const now = groups.filter((g) => (g.state ?? "open") === "open");
  const done = groups.filter((g) => (g.state ?? "open") !== "open");
  const deploys = app.deploys.value ?? [];
  const row = (g: ErrorGroup) => {
    const first = deploys.find((d) => d.id === g.first_deployment);
    return (
      <li key={g.fingerprint} data-open={open === g.fingerprint || undefined}>
        <button type="button" className="ap-error" aria-expanded={open === g.fingerprint} onClick={() => setOpen(open === g.fingerprint ? undefined : g.fingerprint)}>
          <ChevronRight />
          <strong>{g.title}</strong>
          <span>{g.count === 1 ? "once" : `${g.count.toLocaleString("en-US")} times`}</span>
          <At ms={g.last_seen}>{ago(g.last_seen)}</At>
        </button>
        {open === g.fingerprint && (
          <div className="ap-sample">
            <p className="ap-line">
              <span>
                Since {stamp(g.first_seen)}
                {first && `, when “${titleOf(first, deploys).title}” was live`}
              </span>
              {g.instances > 1 && <span>on {g.instances} instances</span>}
            </p>
            <pre>{g.sample}</pre>
            <div className="ap-line">
              <Button onClick={() => go({ show: null, item: "all", end: String(g.last_seen + 1000) })}>The lines around it</Button>
              {rights.deploy &&
                ((g.state ?? "open") === "open" ? (
                  <>
                    <Button onClick={() => void mark(g, "resolved")}>It's fixed</Button>
                    <Button onClick={() => void mark(g, "muted")}>Mute it</Button>
                  </>
                ) : (
                  <Button onClick={() => void mark(g, "open")}>Open it again</Button>
                ))}
            </div>
          </div>
        )}
      </li>
    );
  };
  return (
    <div className="ap-list ap-errors">
      {now.length ? <ul>{now.map(row)}</ul> : <Say title="No errors in the last day">What it prints as an error is put together here, the same ones as one.</Say>}
      {done.length > 0 && (
        <>
          <button type="button" className="ap-more" aria-expanded={rest} onClick={() => setRest(!rest)}>
            {rest ? "Hide the fixed and muted" : `${done.length} fixed or muted`}
          </button>
          {rest && <ul>{done.map(row)}</ul>}
        </>
      )}
      {!!slow?.length && (
        <>
          <h2>The slowest requests of the last hour</h2>
          <ul>
            {slow.map((t) => (
              <li key={t.trace} data-open={open === t.trace || undefined}>
                <button type="button" className="ap-error" aria-expanded={open === t.trace} onClick={() => setOpen(open === t.trace ? undefined : t.trace)}>
                  <ChevronRight />
                  <strong>{t.name}</strong>
                  <span>{formatMs(t.ms)}</span>
                  <At ms={t.start_ms}>{ago(t.start_ms)}</At>
                </button>
                {open === t.trace && (
                  <div className="ap-sample">
                    <TraceWaterfall service={id} env={name} trace={t.trace} />
                  </div>
                )}
              </li>
            ))}
          </ul>
        </>
      )}
    </div>
  );
}
