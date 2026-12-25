import { useCallback, useEffect, useRef, useState, type RefObject } from "react";
import { PeopleScope } from "@/components/secrets/people";
import { useDraft } from "@/lib/drafts";
import { keyTaken } from "@/lib/opened";
import { SECRET_KEY } from "@/lib/secrets-api";
import { usePageAddress } from "../address";
import type { PageProps } from "../page";
import type { Project } from "./data";
import { List } from "./list";
import { Add, draftOf } from "./add";
import { askId, AskView } from "./asks";
import { First } from "./first";
import { FolderPanel } from "./folder";
import { Everywhere } from "./everywhere";
import { One } from "./one";
import { Side } from "./side";
import { isWay, WayIn } from "./ways-in";

export function Overview({ of, whole = of, project, can, find }: Omit<PageProps, "card"> & { of: Project; /** What leaked is replaced in all of it, also while one preview is looked at. */ whole?: Project; find: RefObject<HTMLInputElement | null> }) {
  const { asked, go } = usePageAddress();
  /** The environment whose value is being typed. */
  const [edit, setEdit] = useState<string>();
  /** A pasted .env, with what else is typed in Add. */
  const [text, setText] = useDraft(draftOf(project.id, of) + "text", () => "");
  const pick = useCallback(
    (id: string, env?: string) => {
      setEdit(env);
      go({ item: !env && asked.item === id ? null : id, add: null, ask: null, folder: null, everywhere: null }, !!asked.item);
    },
    [asked.item, go],
  );
  const close = useCallback(() => {
    setEdit(undefined);
    go({ item: null, add: null, folder: null, ask: null, from: null, everywhere: null }, true);
  }, [go]);
  const s = of.secrets.find((s) => s.id === asked.item);
  const a = of.asks.value?.find((a) => askId(a) === asked.ask);
  const folder = !asked.add && can.manage && !of.reads && asked.folder ? ["/", ...of.folders].find((f) => f === (asked.folder === "/" ? "/" : "/" + asked.folder)) : undefined;
  const wide = can.anywhere.change && asked.everywhere && SECRET_KEY.test(asked.everywhere) ? asked.everywhere : undefined;
  const beside = asked.add && can.anywhere.change ? "add" : wide || s || a || folder ? "item" : "rest";
  /** The list's own: what's picked, or what's being typed over it. */
  const escape = useRef<(() => void) | null>(null);

  // Escape lets go of what's picked, then closes what's beside the list, and only then the page.
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      // A tick box is a field to everybody else, but it keeps no key for itself.
      const box = (e.target as HTMLElement | null)?.matches?.(".sk-tick");
      if (e.key !== "Escape" || (keyTaken(e) && !(box && !e.defaultPrevented && escape.current))) return;
      if (!escape.current && beside === "rest") return;
      e.preventDefault();
      (escape.current ?? close)();
    };
    window.addEventListener("keydown", key, true);
    return () => window.removeEventListener("keydown", key, true);
  }, [beside, close]);

  const add = isWay(asked.add, can) ? <WayIn key={asked.add} way={asked.add} of={of} whole={whole} project={project} can={can} close={close} /> : <Add key={asked.folder} of={of} project={project} can={can} text={text} setText={setText} close={close} />;
  // Nothing here yet, and that's known: a folder that couldn't be read isn't an empty one.
  if (!of.secrets.length && !of.folders.length)
    return (
      <div className="sk-overview sk-empty" data-beside="rest">
        {beside === "add" && (text || asked.add === "one" || isWay(asked.add, can)) ? (
          add
        ) : (
          <First
            of={of}
            project={project}
            can={can}
            take={(pasted) => {
              setText(pasted);
              go({ add: "paste" }, true);
            }}
            one={() => go({ add: "one" }, true)}
          />
        )}
      </div>
    );
  return (
    <PeopleScope project={project.id}>
      <div className="sk-overview" data-beside={beside}>
        <List room={{ of, project, can }} find={find} pick={pick} escape={escape} />
        <aside className="sk-side" aria-label={s ? s.key : "Beside the list"}>
          {beside === "add" ? (
            add
          ) : wide ? (
            <Everywhere key={wide} name={wide} of={whole} project={project} back={s && (() => go({ everywhere: null }, true))} close={close} />
          ) : s ? (
            <One key={s.id} of={of.within?.(s.path) ?? of} project={project} can={can} s={s} editing={edit} edit={setEdit} close={close} />
          ) : a ? (
            <AskView key={asked.ask} of={of} project={project} can={can} a={a} close={close} />
          ) : folder ? (
            <FolderPanel key={folder} of={of} project={project} path={folder} close={close} />
          ) : (
            <Side of={of} project={project} can={can} pick={pick} />
          )}
        </aside>
      </div>
    </PeopleScope>
  );
}
