import { useState } from "react";
import { Bookmark, Pencil, Trash2 } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { confirmAction } from "@/components/confirm-dialog";
import { useKnown } from "@/lib/known";
import { searchApi, type SavedSearch, type SavedSearchSummary } from "@/lib/search-api";
import { edited, MODES, toSpec, type DiscoverState } from "@/lib/search-discover";
import { Button } from "../states";
import { pathOf, usePeople, useSearch, why } from "./data";

const language = Object.fromEntries(Object.values(MODES).flat().map((m) => [m.value, m.label]));

/** Searches somebody gave a name, for everybody here. The list has their names; what one looks for is read when it's opened. */
export function Saved({ state, opened, open, keep }: { state: DiscoverState; opened?: SavedSearch; open: (s: SavedSearch) => void; /** It was saved, or the open one was renamed or deleted. */ keep: (s?: SavedSearch) => void }) {
  const { cluster: c, can } = useSearch();
  const [shown, show] = useState(false);
  const changed = !!opened && edited(state, opened.search);
  return (
    <Popover open={shown} onOpenChange={show}>
      <PopoverTrigger className="rp-place se-saved" data-named={!!opened || undefined} title={opened ? `${opened.name}${changed ? ", changed since it was saved" : ""}` : "Saved searches"}>
        <Bookmark />
        <span>{opened?.name ?? "Saved"}</span>
        {changed && <i aria-label="Changed since it was saved" />}
      </PopoverTrigger>
      <PopoverPopup align="end" className="se-saves">
        <List key={c.id} state={state} opened={opened} changed={changed} can={can.change} open={(s) => (open(s), show(false))} keep={keep} />
      </PopoverPopup>
    </Popover>
  );
}

function List({ state, opened, changed, can, open, keep }: { state: DiscoverState; opened?: SavedSearch; changed: boolean; can: boolean; open: (s: SavedSearch) => void; keep: (s?: SavedSearch) => void }) {
  const { cluster: c } = useSearch();
  const { value, error, again } = useKnown<{ saved_searches: SavedSearchSummary[] }>(`${pathOf(c.id)}/saved-searches`);
  const people = usePeople();
  const [name, type] = useState("");
  const [renames, rename] = useState<{ id: string; to: string }>();
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  const run = async (act: () => Promise<void>) => {
    work(true);
    say("");
    try {
      await act();
      await again();
    } catch (e) {
      say(why(e));
    }
    work(false);
  };
  const all = value?.saved_searches;
  return (
    <div>
      {!all && !error && <p aria-busy="true">Looking</p>}
      {!!error && !all && (
        <p role="alert">
          {why(error)} <button onClick={() => void again()}>Try again</button>
        </p>
      )}
      {all && !all.length && <p>{can ? "Give this search a name, and everybody here finds it again." : "Nobody saved a search yet."}</p>}
      {!!all?.length && (
        <ul>
          {all.map((s) => (
            <li key={s.id} aria-current={s.id === opened?.id || undefined}>
              {renames?.id === s.id ? (
                <form
                  onSubmit={(e) => {
                    e.preventDefault();
                    void run(async () => {
                      const now = await searchApi.updateSavedSearch(c.id, s.id, { name: renames.to.trim() });
                      if (s.id === opened?.id) keep(now);
                      rename(undefined);
                    });
                  }}
                >
                  <input className="ls-text" autoFocus aria-label={`New name for ${s.name}`} value={renames.to} maxLength={128} onChange={(e) => rename({ id: s.id, to: e.target.value })} onKeyDown={(e) => e.key === "Escape" && (e.stopPropagation(), rename(undefined))} />
                  <Button type="submit" disabled={busy || !renames.to.trim()}>Rename</Button>
                </form>
              ) : (
                <>
                  <button disabled={busy} onClick={() => void run(async () => open(await searchApi.savedSearch(c.id, s.id)))}>
                    <span>{s.name}</span>
                    <small>{[s.view, language[s.mode], people(s.updated_by ?? s.made_by)].filter(Boolean).join(" · ")}</small>
                  </button>
                  {can && (
                    <>
                      <button className="rp-place rp-more" title="Rename" aria-label={`Rename ${s.name}`} onClick={() => rename({ id: s.id, to: s.name })}>
                        <Pencil />
                      </button>
                      <button
                        className="rp-place rp-more"
                        title="Delete"
                        aria-label={`Delete ${s.name}`}
                        onClick={async () => {
                          if (!(await confirmAction(`Delete the search ${s.name}? It's gone for everybody here. The documents stay.`, { action: "Delete", danger: true }))) return;
                          void run(async () => {
                            await searchApi.deleteSavedSearch(c.id, s.id);
                            if (s.id === opened?.id) keep(undefined);
                          });
                        }}
                      >
                        <Trash2 />
                      </button>
                    </>
                  )}
                </>
              )}
            </li>
          ))}
        </ul>
      )}
      {can && state.view && (
        <footer>
          {opened && changed && (
            <Button disabled={busy} onClick={() => void run(async () => keep(await searchApi.updateSavedSearch(c.id, opened.id, { search: toSpec(state) })))}>
              {`Save the change to ${opened.name}`}
            </Button>
          )}
          <form
            onSubmit={(e) => {
              e.preventDefault();
              if (name.trim())
                void run(async () => {
                  keep(await searchApi.saveSearch(c.id, name.trim(), toSpec(state)));
                  type("");
                });
            }}
          >
            <input className="ls-text" aria-label="Name for this search" placeholder={opened ? "Save it as another" : "Save this search as"} value={name} maxLength={128} onChange={(e) => type(e.target.value)} />
            <Button type="submit" data-main disabled={busy || !name.trim()}>Save</Button>
          </form>
        </footer>
      )}
      {wrong && <p role="alert">{wrong}</p>}
    </div>
  );
}
