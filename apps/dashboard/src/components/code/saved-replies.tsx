import { MessageSquareText, X } from "lucide-react";
import { useEffect, useState } from "react";
import { Connecting } from "@/components/loading";
import { Dropdown } from "@/components/repo/dropdown";
import { codeApi, type SavedReply } from "@/lib/code-api";
import { noticeFailed } from "@/lib/notice";

/** A comment box's saved replies (GitHub's): the person's own canned comments, picked into the
 *  box; what's written saved as a new one; one deleted. Read when the menu opens. */
export function SavedReplies({ body, onPick }: { body: string; onPick: (text: string) => void }) {
  return (
    <Dropdown
      align="end"
      panelClassName="w-72 !p-1.5"
      className="inline-flex size-6 items-center justify-center rounded-md text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg"
      label={
        <>
          <MessageSquareText className="size-3.5" strokeWidth={1.5} />
          <span className="sr-only">Saved replies</span>
        </>
      }
    >
      {(close, open) => open && <Menu body={body} onPick={(t) => (close(), onPick(t))} />}
    </Dropdown>
  );
}

function Menu({ body, onPick }: { body: string; onPick: (text: string) => void }) {
  const [list, setList] = useState<SavedReply[] | null>(null);
  const [naming, setNaming] = useState(false);
  const [title, setTitle] = useState("");
  useEffect(() => {
    let live = true;
    codeApi.savedReplies().then(
      (l) => live && setList(l),
      () => live && setList([]),
    );
    return () => {
      live = false;
    };
  }, []);
  const save = async () => {
    try {
      const made = await codeApi.saveReply(title.trim(), body);
      setList((l) => [...(l ?? []), made].sort((a, b) => a.title.localeCompare(b.title)));
      setNaming(false);
      setTitle("");
    } catch (e) {
      noticeFailed("The reply wasn't saved", e);
    }
  };
  const remove = async (r: SavedReply) => {
    try {
      await codeApi.deleteSavedReply(r.id);
      setList((l) => (l ?? []).filter((x) => x.id !== r.id));
    } catch (e) {
      noticeFailed("The reply wasn't deleted", e);
    }
  };
  const row = "flex w-full min-w-0 items-center gap-2 rounded-md px-2 py-1.5 text-left text-[13px] transition-colors hover:bg-fg/[0.06]";
  return (
    <div role="menu" aria-label="Saved replies" className="space-y-0.5">
      <p className="px-2 pt-0.5 pb-1 text-[12px] font-medium text-muted">Saved replies</p>
      {list === null ? (
        <div className="px-2 py-1.5">
          <Connecting shape="lines" rows={2} label="Reading saved replies…" />
        </div>
      ) : list.length === 0 ? (
        <p className="px-2 py-1.5 text-[12.5px] text-subtle">None yet: write a comment, then save it here.</p>
      ) : (
        list.map((r) => (
          <div key={r.id} className="group flex items-center">
            <button type="button" role="menuitem" onClick={() => onPick(r.body)} className={`${row} flex-col !items-start gap-0`}>
              <span className="w-full truncate text-fg">{r.title}</span>
              <span className="w-full truncate text-[12px] text-subtle">{r.body}</span>
            </button>
            <button type="button" aria-label={`Delete ${r.title}`} onClick={() => void remove(r)} className="ml-0.5 grid size-6 shrink-0 place-items-center rounded-md text-subtle opacity-0 transition-opacity group-hover:opacity-100 hover:bg-fg/[0.06] hover:text-fg focus-visible:opacity-100">
              <X className="size-3.5" strokeWidth={1.5} />
            </button>
          </div>
        ))
      )}
      <div className="mt-1 border-t border-line pt-1">
        {naming ? (
          <form
            className="flex items-center gap-1.5 px-1 py-1"
            onSubmit={(e) => {
              e.preventDefault();
              if (title.trim()) void save();
            }}
          >
            <input autoFocus value={title} onChange={(e) => setTitle(e.target.value)} maxLength={100} placeholder="A title to find it by" aria-label="Saved reply title" className="h-7 min-w-0 flex-1 rounded-md border border-line bg-panel px-2 text-[12.5px] outline-none focus:border-line-2" />
            <button type="submit" disabled={!title.trim()} className="min-h-6 rounded-md px-2 text-[12.5px] text-fg transition-colors hover:bg-fg/[0.06] disabled:opacity-40">
              Save
            </button>
          </form>
        ) : (
          <button type="button" disabled={!body.trim()} onClick={() => setNaming(true)} className={`${row} text-muted disabled:opacity-40`}>
            Save what's written as a reply
          </button>
        )}
      </div>
    </div>
  );
}
