import { useEffect, useId, useRef, useState, type DragEvent } from "react";
import { ChevronDown, FolderUp } from "lucide-react";
import { droppedFolder, pickedFolder } from "@/lib/folder-rules";
import { noticeFailed } from "@/lib/notice";
import { formatBytes } from "@/lib/roll-api";
import { AskAdmins } from "../people";
import { Button } from "../states";
import type { Desk } from "./desk";
import { envOf, filesOf, folderOf, going, listed, unlikely, type Folder } from "./folder-files";
import { FolderList } from "./folder-list";
import { stoppedOf } from "./stopped";
import { envName } from "./words";

/** Files come from somebody's computer, and nowhere else: a function's are written on the page.
 *  They run with every value, so in Production it takes what running a command there does. */
export const takesFolder = ({ app, rights }: Desk) => {
  const source = app.service.value?.source;
  return source?.kind === "upload" && !source.function && rights.run;
};
/** How much of it is sent, where a button says it. */
export const sending = ({ sent }: Desk) => (sent !== undefined && sent < 1 ? `Sending, ${Math.floor(sent * 100)}%` : "One moment…");

/** Something that takes a dropped folder. */
export function useDrop({ takeFolder, app }: Desk) {
  const [over, set] = useState(false);
  const files = (e: DragEvent) => !app.acting && e.dataTransfer.types.includes("Files");
  return {
    over,
    area: {
      onDragOver: (e: DragEvent) => {
        if (!files(e)) return;
        e.preventDefault();
        e.stopPropagation();
        set(true);
      },
      onDragLeave: (e: DragEvent<HTMLElement>) => {
        // Safari never says where the pointer went.
        const { left, right, top, bottom } = e.currentTarget.getBoundingClientRect();
        if (e.clientX <= left || e.clientX >= right || e.clientY <= top || e.clientY >= bottom) set(false);
      },
      onDrop: (e: DragEvent) => {
        if (!files(e)) return;
        e.preventDefault();
        e.stopPropagation();
        set(false);
        takeFolder(droppedFolder(e.dataTransfer.items).then(folderOf));
      },
    },
  };
}

/** Takes a folder, then says what of it goes, then sends it. `wide`: along the top of a list, whose whole page takes the drop. */
export function FolderIn({ desk, wide, held, gone }: { desk: Desk; wide?: boolean; /** One is being held over that page. */ held?: boolean; /** Called when it's on its way. */ gone?: () => void }) {
  const { app, folder, takeFolder } = desk;
  const input = useRef<HTMLInputElement>(null);
  const { over, area } = useDrop(desk);
  const start = useRef<HTMLButtonElement>(null);
  /** Whoever took it back with the keyboard goes on from here. */
  const back = useRef(false);
  useEffect(() => {
    if (folder || !back.current) return;
    back.current = false;
    start.current?.focus({ preventScroll: true });
  }, [folder]);
  const cancel = () => {
    back.current = true;
    takeFolder();
  };
  if (folder && folder !== "reading") return <Goes desk={desk} wide={wide} gone={gone} cancel={cancel} />;
  return (
    <>
      <button ref={start} type="button" className="ap-folder" data-wide={wide || undefined} data-over={over || held || undefined} disabled={!!folder} onClick={() => input.current!.click()} {...(!wide && area)}>
        <FolderUp />
        <span className={folder ? "shimmer" : undefined}>
          {folder ? (
            "Looking through it…"
          ) : held ? (
            `Drop it to see what goes to ${envName(app.name)}`
          ) : (
            <>
              <span className="ap-mouse">
                Drop the app's folder or <u>choose it</u>
              </span>
              <span className="ap-touch">Choose the app's folder</span>
            </>
          )}
        </span>
      </button>
      <input
        ref={input}
        type="file"
        hidden
        aria-label="The app's folder"
        {...{ webkitdirectory: "" }}
        onChange={(e) => {
          const all = [...(e.target.files ?? [])];
          // The same one again counts too.
          e.target.value = "";
          if (all.length) takeFolder(folderOf(pickedFolder(all)));
        }}
      />
    </>
  );
}

function Goes({ desk, wide, gone, cancel }: { desk: Desk; wide?: boolean; gone?: () => void; cancel: () => void }) {
  const { app, rights, act, alsoSend, handEnv, visit } = desk;
  const folder = desk.folder as Exclude<Desk["folder"], "reading" | undefined>;
  const env = app.env.value;
  const form = useRef<HTMLFormElement>(null);
  const [open, setOpen] = useState(false);
  const id = useId();
  // Not its button: the Enter that chose the folder would send it.
  useEffect(() => form.current?.focus(), []);
  const { files, bytes, no } = going(folder);
  const may = !env?.frozen || rights.past;
  const busy = app.acting === "deploy";
  const to = wide ? ` to ${envName(app.name)}` : "";
  const dotenv = envOf(folder, app.name);
  const stays = [...new Set(folder.left.filter((l) => l !== dotenv).map((l) => l.path.split("/").at(-1)!))].sort();
  const bring = () =>
    dotenv!.env!()
      .then((f) => f.text())
      .then(
        (text) => {
          handEnv(text);
          visit("variables", { add: "paste", item: null });
          gone?.();
        },
        (e) => noticeFailed("Couldn't open " + dotenv!.path, e),
      );
  return (
    <form
      ref={form}
      tabIndex={-1}
      className="ap-sends"
      data-wide={wide || undefined}
      onKeyDown={(e) => {
        if (e.key !== "Escape" || busy) return;
        e.preventDefault();
        e.stopPropagation();
        cancel();
      }}
      onSubmit={(e) => {
        e.preventDefault();
        const said = (new FormData(e.currentTarget).get("message") as string).trim();
        // In the list it opens, so how it goes is there, and why when it can't.
        void act.folder(folder, said || `${folder.name}, ${filesOf(files.length)}`, !!env?.frozen).then((made) => made && wide && desk.asked.place === "deployments" && visit("deployments", { item: made.id }));
        gone?.();
      }}
    >
      <div>
        <strong>{folder.name}</strong>
        {no && <p>{no}</p>}
        {(files.length > 0 || folder.odd.length > 0) && (
          <button type="button" className="ap-count" aria-expanded={open} aria-controls={id} onClick={() => setOpen(!open)}>
            {filesOf(files.length)}, {formatBytes(bytes)}
            <ChevronDown />
          </button>
        )}
        {!no && app.service.value?.build.builder === "auto" && unlikely(files) && <p className="ap-unlikely">There's no package.json, Dockerfile, index.html or the like at the top of it, so roll most likely can't build it. Is it the right folder?</p>}
        {!no && dotenv && (
          <p>
            {dotenv.path} isn't sent.
            {rights.deploy && (
              <>
                {" "}
                <button type="button" onClick={() => void bring()}>
                  Add its values to Variables
                </button>
              </>
            )}
          </p>
        )}
        {!no && stays.length > 0 && <p>{`${listed(stays)} ${stays.length === 1 ? "isn't" : "aren't"} sent`}</p>}
        {wide && env?.frozen && <p className="ap-stopped">{stoppedOf(env.frozen)}</p>}
        {!no && !!env?.approvals && <p>{env.approvals === 1 ? "Somebody else says yes before it goes live." : `${env.approvals} others say yes before it goes live.`}</p>}
        {!may && (
          <p>
            An admin can still deploy. <AskAdmins environment={{ name: app.name }} />
          </p>
        )}
      </div>
      {open && (
        <div id={id}>
          <FolderList folder={folder} />
        </div>
      )}
      {folder.odd.length > 0 && <Odd folder={folder} send={busy ? undefined : alsoSend} />}
      {!no && may && <input name="message" aria-label="What changed" placeholder="What changed" autoComplete="off" disabled={busy} />}
      <footer>
        {!no && may && (
          <Button data-main="" type="submit" disabled={!!app.acting}>
            {busy ? sending(desk) : `Deploy${to}${env?.frozen ? " anyway" : ""}`}
          </Button>
        )}
        {!busy && <Button onClick={cancel}>Cancel</Button>}
      </footer>
    </form>
  );
}

/** What's named like a key, a login or a database stays, each until somebody says it goes. */
function Odd({ folder: { odd, also }, send }: { folder: Folder; send?: (path: string, goes: boolean) => void }) {
  const [all, setAll] = useState(false);
  const shown = all ? odd : odd.slice(0, 3);
  return (
    <div className="ap-odd">
      <p>{odd.length === 1 ? "This one stays with you. By its name it can hold a secret or stored data." : `These ${odd.length} stay with you. By their names they can hold secrets or stored data.`}</p>
      <ul>
        {shown.map((path) => {
          const goes = also.includes(path);
          return (
            <li key={path} data-goes={goes || undefined}>
              <code title={path}>{path}</code>
              {goes && <span>Goes</span>}
              <button type="button" disabled={!send} aria-label={goes ? `Leave ${path} out` : `Send ${path} anyway`} onClick={() => send!(path, !goes)}>
                {goes ? "Leave it out" : "Send it anyway"}
              </button>
            </li>
          );
        })}
      </ul>
      {odd.length > shown.length && (
        <button type="button" onClick={() => setAll(true)}>
          {odd.length - shown.length} more
        </button>
      )}
    </div>
  );
}
