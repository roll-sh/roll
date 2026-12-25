import { useNavigate } from "@tanstack/react-router";
import { useEffect, useMemo, useState } from "react";
import { AppShell } from "../app-shell";
import { Link } from "../link";
import { Connecting } from "../loading";
import { matches, type PreviewShow } from "@/lib/preview-filter";
import { previewsApi, type Preview } from "@/lib/previews-api";
import { useWorkspace } from "@/lib/workspace-store";
import { errorText } from "./previews-common";
import { FILTER_FROM, ListFilter, PreviewCard, previewGrid } from "./preview-rows";

/** What each of the page's two views says: the previews of your own changes, or those with
 * something waiting on you. */
const VIEWS = {
  yours: {
    label: "Your changes",
    about: "The previews of your changes, in every project you're on.",
    none: "No previews of your changes yet.",
  },
  waiting: {
    label: "Waiting on you",
    about: "Previews where a sign-off or a review is asked of you, a note is assigned to you or one mentions you, in every project you're on.",
    none: "Nothing waits on you.",
  },
} as const;

const pageTab = (on: boolean) =>
  `relative flex h-10 shrink-0 items-center gap-1.5 px-3 text-[13.5px] whitespace-nowrap transition-colors after:absolute after:inset-x-3 after:bottom-0 after:h-0.5 after:rounded-full ${
    on ? "font-medium text-fg after:bg-fg" : "text-muted after:bg-transparent hover:text-fg"
  }`;

/** The previews of the signed-in person's own changes (`GET /v1/previews?by=me`), or, with
 * `waiting`, those with something waiting on them (`?for=me`: a review asked of them, notes
 * assigned to them or that mention them, each row tagged with which), in every project they're on,
 * newest first: a project's Previews tab's rows and filter, each with its project. A row opens the
 * preview in its project's tab, on the project's notes when a note is what waits. */
export function YourPreviews({ waiting = false }: { waiting?: boolean }) {
  const navigate = useNavigate();
  const ws = useWorkspace();
  const [list, setList] = useState<Preview[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [text, setText] = useState("");
  const [show, setShow] = useState<PreviewShow>("all");
  const names = useMemo(() => new Map(ws.projects.map((p) => [p.id, p.name])), [ws.projects]);
  const view = VIEWS[waiting ? "waiting" : "yours"];

  useEffect(() => {
    let live = true;
    setList(null);
    setError(null);
    previewsApi.list(waiting ? { for: "me" } : { by: "me" }).then(
      (l) => live && setList(l),
      (e) => live && setError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [waiting]);

  const tab = (href: string, on: boolean, label: string) => (
    <Link
      href={href}
      aria-current={on ? "page" : undefined}
      className={pageTab(on)}
    >
      {label}
    </Link>
  );
  // Filtered only once there are enough to need it, as a project's tab does.
  const shown = list && list.length >= FILTER_FROM ? list.filter((p) => matches(p, text, show)) : list;
  return (
    <AppShell crumb="Your previews" full>
      <h1 className="text-[26px] leading-[1.15] font-semibold tracking-[-0.045em]">Your previews</h1>
      <p className="mt-1.5 text-[13.5px] text-muted">{view.about}</p>
      <nav className="mt-6 flex gap-0.5 border-b border-line-2" aria-label="Which previews">
        {tab("/dashboard/previews", !waiting, VIEWS.yours.label)}
        {tab("/dashboard/previews?view=waiting", waiting, VIEWS.waiting.label)}
      </nav>
      {error && <p className="mt-4 rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-[13px] text-danger">Previews didn't load: {error}</p>}
      {list && list.length >= FILTER_FROM && <ListFilter list={list} text={text} show={show} onText={setText} onShow={setShow} />}
      {list && shown && list.length > 0 && (shown.length ? (
        <ul className={previewGrid} aria-label={waiting ? "Waiting on you" : "Your previews"}>
          {shown.map((p) => {
            // A note is what waits: the project's notes beside the preview.
            const notes = (p.waiting?.assigned ?? 0) + (p.waiting?.mentions ?? 0) > 0 ? "&view=notes" : "";
            return (
              <PreviewCard
                key={p.id}
                preview={p}
                open={false}
                project={names.get(p.project) ?? p.project}
                onOpen={() => void navigate({ href: `/dashboard/projects/${encodeURIComponent(p.project)}/previews?preview=${encodeURIComponent(p.id)}${notes}` })}
              />
            );
          })}
        </ul>
      ) : (
        <p className="mt-4 text-[13px] text-subtle">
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
      {list && list.length === 0 && <p className="mt-6 text-[13px] text-muted">{view.none}</p>}
      {!list && !error && (
        <div className="mt-6 text-[13px] text-subtle">
          <Connecting shape="lines" rows={2} label="Loading…" />
        </div>
      )}
    </AppShell>
  );
}
