import { useId, useState, type FormEvent, type ReactNode } from "react";
import { ArrowLeft, ChevronRight } from "lucide-react";
import { useWorkspace } from "@/lib/workspace-store";
import { usePageAddress } from "../address";
import type { PageProps } from "../page";
import { Panel } from "../values";
import { useFolder, type Project } from "./data";
import { Decoy } from "./in-decoy";
import { FromResource } from "./in-link";
import { AskOutside } from "./in-ask";
import { FromFolder } from "./in-folder";

/** The other ways a secret comes in, as the address has them in `add`. */
const ways = {
  link: { name: "From a database or another service", of: FromResource },
  ask: { name: "Ask somebody for it", of: AskOutside },
  folder: { name: "From another project or folder", of: FromFolder },
  decoy: { name: "A decoy", of: Decoy },
} as const;
type Way = keyof typeof ways;
/** A decoy is an admin's, and so is a link: it hands out what the database's own page keeps for its admins. */
const may = (way: Way, can: PageProps["can"]) => can.manage || (way !== "decoy" && way !== "link");
export const isWay = (add: string | undefined, can: PageProps["can"]): add is Way => !!add && Object.hasOwn(ways, add) && may(add as Way, can);

export type In = Pick<PageProps, "project" | "can"> & { of: Project; /** With every environment, also while one preview is looked at. */ whole: Project; /** The folder it was opened in, `/` for none. */ path: string; back: () => void; close: () => void };

/** One of them, in the place of the form it was chosen in. */
export function WayIn({ way, ...at }: Omit<In, "back" | "path"> & { way: Way }) {
  const { asked, go } = usePageAddress();
  const { name, of: One } = ways[way];
  const back = () => go({ add: "one", from: null }, true);
  const path = at.of.folders.find((f) => f === "/" + asked.folder) ?? "/";
  useFolder(at.of, path);
  return (
    <Panel
      title={
        <button type="button" className="sk-up" title="Back" onClick={back}>
          <ArrowLeft />
          {name}
        </button>
      }
      close={at.close}
    >
      <One {...at} path={path} back={back} />
    </Panel>
  );
}

/** Under the form for one that's typed, while nothing is. */
export function OtherWays({ can }: Pick<PageProps, "can">) {
  const { go } = usePageAddress();
  const { projects } = useWorkspace();
  const offered = (Object.keys(ways) as Way[]).filter((w) => may(w, can));
  return (
    <div className="sk-ways sk-other">
      {offered.map((w) => (
        <div key={w}>
          <button type="button" onClick={() => go({ add: w, from: null })}>
            {w === "folder" && projects.length < 2 ? "From another folder" : ways[w].name}
            <ChevronRight />
          </button>
        </div>
      ))}
    </div>
  );
}

/** A form beside the list: Escape goes back, and one press does it once. */
export function InForm({ back, save, inside, children }: { back: () => void; /** Under a row that's open, not a column of its own. */ inside?: boolean; save: () => Promise<unknown> | undefined; children: (busy: boolean) => ReactNode }) {
  const [busy, setBusy] = useState(false);
  return (
    <form
      className={inside ? "sk-add sk-inside" : "sk-scroll sk-add"}
      onKeyDown={(e) => {
        if (e.key !== "Escape" || e.defaultPrevented) return;
        e.preventDefault();
        back();
      }}
      onSubmit={async (e: FormEvent) => {
        e.preventDefault();
        if (busy) return;
        setBusy(true);
        await save();
        setBusy(false);
      }}
    >
      {children(busy)}
    </form>
  );
}
export function Labelled({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="sk-field">
      <span>{label}</span>
      {children}
    </div>
  );
}
export function Text({ label, value, set, placeholder, hint, wrong, auto, lines, words, options }: { label: string; value: string; set: (v: string) => void; placeholder?: string; hint?: ReactNode; wrong?: string; auto?: boolean; lines?: boolean; /** Said to somebody, so it isn't code. */ words?: boolean; options?: readonly string[] }) {
  const id = useId();
  const more = wrong ?? hint;
  const props = { id, value, autoFocus: auto, placeholder, spellCheck: !!words, autoCapitalize: "off", autoComplete: "off", "aria-invalid": !!wrong || undefined, "aria-describedby": more ? id + "-more" : undefined, "data-words": words || undefined };
  return (
    <div className="sk-field">
      <span>
        <label htmlFor={id}>{label}</label>
      </span>
      <span className="sk-typed">{lines ? <textarea {...props} rows={3} onChange={(e) => set(e.target.value)} /> : <input {...props} list={options ? id + "-list" : undefined} onChange={(e) => set(e.target.value)} />}</span>
      {options && (
        <datalist id={id + "-list"}>
          {options.map((o) => (
            <option key={o} value={o} />
          ))}
        </datalist>
      )}
      {more && (
        <small id={id + "-more"} data-bad={wrong ? "" : undefined}>
          {more}
        </small>
      )}
    </div>
  );
}
