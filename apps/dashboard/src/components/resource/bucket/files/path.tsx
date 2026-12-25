import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { Check, ChevronRight, Ellipsis, Folder, Lock, PenLine } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuTrigger } from "@/components/agents/ui/menu";
import { nameOf, trail, within } from "../folder";
import { useListing, type Shelf } from "./shelf";
import { inside } from "./tree";

/** What's typed or pasted, as a path in this bucket: a file's address or an `s3://` one works too. */
export function clean(text: string, bucket: string, bases: readonly string[]) {
  let t = text.trim();
  for (const base of [`s3://${bucket}/`, ...bases.map((b) => b.replace(/\/*$/, "/"))]) if (t.startsWith(base)) t = t.slice(base.length);
  if (/^https?:/.test(text.trim())) {
    t = t.replace(/[?#].*$/, "");
    try {
      t = decodeURI(t);
    } catch {
      // It's a name with a % of its own.
    }
  }
  return t.replace(/^\/+/, "");
}

type Props = { shelf: Shelf; bucket: string; folder: string; trashed: boolean; /** This person sees private names too. */ all: boolean; go: (folder: string) => void; /** Goes where a typed path leads; says whether there's something. */ visit: (text: string) => Promise<boolean> };
/** Where one is. Every part leads there, the arrow before it to the folders beside it, and the whole of it can be typed. */
export function Path({ shelf, bucket, folder, trashed, all, go, visit }: Props) {
  const [typing, setTyping] = useState(false);
  const [wrong, setWrong] = useState(false);
  const row = useRef<HTMLDivElement>(null);
  // From the field the keys go on at where one is now.
  const typed = useRef(false);
  useEffect(() => {
    if (typed.current && !typing) row.current?.querySelector<HTMLElement>("[aria-current]")?.focus({ preventScroll: true });
    typed.current = typing;
  }, [typing]);
  // Where it doesn't fit, the bucket and the last two stay, and the ones between them go in a menu.
  useLayoutEffect(() => {
    const el = row.current;
    if (!el) return;
    const fit = () => {
      el.dataset.measure = "";
      delete el.dataset.folded;
      const folded = el.scrollWidth > el.clientWidth;
      delete el.dataset.measure;
      if (folded) el.dataset.folded = "";
    };
    fit();
    const size = new ResizeObserver(fit);
    size.observe(el.parentElement!);
    return () => size.disconnect();
  }, [folder, typing, trashed]);

  if (typing)
    return (
      <span className="bx-typing">
      <input
        className="bx-typed"
        autoFocus
        defaultValue={folder}
        placeholder="folder/file"
        aria-label="Path"
        aria-invalid={wrong}
        aria-describedby={wrong ? "bx-nowhere" : undefined}
        spellCheck={false}
        onFocus={(e) => e.currentTarget.select()}
        onBlur={() => setTyping(false)}
        onChange={() => setWrong(false)}
        onKeyDown={(e) => {
          if (e.key === "Escape") {
            e.preventDefault();
            e.stopPropagation();
            setTyping(false);
          } else if (e.key === "Enter") void visit(e.currentTarget.value).then((is) => (is ? setTyping(false) : setWrong(true)));
        }}
      />
      {wrong && (
        <small id="bx-nowhere" role="alert">
          {all ? "Nothing is there" : "Nothing you can see is there"}
        </small>
      )}
      </span>
    );
  const parts = trashed ? [] : trail(folder);
  return (
    <nav className="bx-path" aria-label="Folder" onDoubleClick={(e) => e.target === e.currentTarget && setTyping(true)}>
      <div ref={row}>
        <button onClick={() => go("")} data-folder="" aria-current={!parts.length && !trashed ? "page" : undefined}>
          {bucket}
        </button>
        {parts.length > 2 && (
          <span className="bx-between">
            <ChevronRight className="bx-still" />
            <Menu>
              <MenuTrigger aria-label="The folders between">
                <Ellipsis />
              </MenuTrigger>
              <MenuPopup className="min-w-44">
                {parts.slice(0, -2).map((p) => (
                  <MenuItem key={p} onClick={() => go(p)}>
                    <Folder />
                    {nameOf(p)}
                  </MenuItem>
                ))}
                <MenuSeparator />
                <MenuItem onClick={() => setTyping(true)}>
                  <PenLine />
                  Type a path
                </MenuItem>
              </MenuPopup>
            </Menu>
          </span>
        )}
        {parts.map((p, i) => (
          <span key={p} data-mid={i < parts.length - 2 || undefined}>
            <Next shelf={shelf} of={within(p)} now={p} go={go} name={nameOf(within(p)) || bucket} />
            <button onClick={() => go(p)} data-folder={p} title={nameOf(p)} aria-current={p === folder ? "page" : undefined}>
              {nameOf(p)}
            </button>
          </span>
        ))}
        {trashed ? (
          <span>
            <ChevronRight className="bx-still" />
            <button aria-current="page">Trash</button>
          </span>
        ) : (
          <Next shelf={shelf} of={folder} go={go} name={nameOf(folder) || bucket} bare />
        )}
      </div>
      {!trashed && (
        <button className="bx-type" aria-label="Type a path" title="Type a path" onClick={() => setTyping(true)}>
          <PenLine />
        </button>
      )}
    </nav>
  );
}

/** The folders in one of them. `bare`: nothing where there are none. */
function Next({ shelf, of, now, go, name, bare }: { shelf: Shelf; of: string; now?: string; go: (folder: string) => void; name: string; bare?: boolean }) {
  const [open, set] = useState(false);
  const list = useListing(shelf, bare || open ? inside(of) : null);
  const folders = list.items.filter((i) => i.dir);
  if (bare && !folders.length) return null;
  return (
    <Menu open={open} onOpenChange={set}>
      <MenuTrigger className="bx-next" aria-label={"Folders in " + name}>
        <ChevronRight />
      </MenuTrigger>
      <MenuPopup className="min-w-52 max-h-[min(420px,var(--available-height))]">
        {folders.slice(0, 200).map((f) => (
          <MenuItem key={f.path} onClick={() => go(f.path)}>
            <Folder />
            {f.name}
            {!f.open && <Lock className="size-3!" />}
            {f.path === now && <Check className="ml-auto" />}
          </MenuItem>
        ))}
        {!folders.length && <p className="px-2 py-1.5 text-muted">{list.error ? "Couldn't read them" : list.asking ? "Reading" : "No folders"}</p>}
        {folders.length > 200 && <p className="px-2 py-1.5 text-muted">{(folders.length - 200).toLocaleString("en-US")} more in the list</p>}
      </MenuPopup>
    </Menu>
  );
}
