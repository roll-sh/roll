import { useNavigate } from "@tanstack/react-router";
import { useEffect, useMemo, useState } from "react";
import { AppShell } from "../app-shell";
import { Connecting } from "../loading";
import { matches, type PreviewShow } from "@/lib/preview-filter";
import { previewsApi, type Preview } from "@/lib/previews-api";
import { useWorkspace } from "@/lib/workspace-store";
import { errorText } from "./previews-common";
import { FILTER_FROM, ListFilter, PreviewRow } from "./preview-rows";

/** The previews of the signed-in person's own changes, in every project they're on, newest first
 * (`GET /v1/previews?by=me`): a project's Previews tab's rows and filter, each with its project.
 * A row opens the preview in its project's tab. */
export function YourPreviews() {
  const navigate = useNavigate();
  const ws = useWorkspace();
  const [list, setList] = useState<Preview[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [text, setText] = useState("");
  const [show, setShow] = useState<PreviewShow>("all");
  const names = useMemo(() => new Map(ws.projects.map((p) => [p.id, p.name])), [ws.projects]);

  useEffect(() => {
    let live = true;
    previewsApi.list({ by: "me" }).then(
      (l) => live && setList(l),
      (e) => live && setError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, []);

  // Filtered only once there are enough to need it, as a project's tab does.
  const shown = list && list.length >= FILTER_FROM ? list.filter((p) => matches(p, text, show)) : list;
  return (
    <AppShell crumb="Your previews" full>
      <h1 className="text-2xl font-semibold tracking-[-0.04em]">Your previews</h1>
      <p className="mt-1 text-[13px] text-muted">The previews of your changes, in every project you're on.</p>
      {error && <p className="mt-4 rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-[12px] text-danger">Previews didn't load: {error}</p>}
      {list && list.length >= FILTER_FROM && <ListFilter list={list} text={text} show={show} onText={setText} onShow={setShow} />}
      {list && shown && list.length > 0 && (shown.length ? (
        <ul className="mt-3 overflow-hidden rounded-xl border border-line-2 bg-panel inset-shadow-highlight" aria-label="Your previews">
          {shown.map((p) => (
            <PreviewRow
              key={p.id}
              preview={p}
              open={false}
              project={names.get(p.project) ?? p.project}
              onOpen={() => void navigate({ href: `/dashboard/projects/${encodeURIComponent(p.project)}/previews?preview=${encodeURIComponent(p.id)}` })}
            />
          ))}
        </ul>
      ) : (
        <p className="mt-4 text-[12.5px] text-subtle">
          No preview matches.{" "}
          <button
            onClick={() => {
              setText("");
              setShow("all");
            }}
            className="text-accent hover:underline"
          >
            Show all {list.length}
          </button>
        </p>
      ))}
      {list && list.length === 0 && <p className="mt-6 text-[13px] text-muted">No previews of your changes yet.</p>}
      {!list && !error && (
        <div className="mt-6 text-[12.5px] text-subtle">
          <Connecting shape="lines" rows={2} label="Loading…" />
        </div>
      )}
    </AppShell>
  );
}
