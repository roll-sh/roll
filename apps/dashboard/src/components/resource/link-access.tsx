import { useId, useState, type KeyboardEvent } from "react";
import { ChevronDown } from "lucide-react";
import { Menu, MenuPopup, MenuRadioGroup, MenuRadioItem, MenuTrigger } from "@/components/agents/ui/menu";
import { ShellDialog as Dialog } from "@/components/lazy-dialogs";
import { appsApi, isPending, type EnvironmentSummary, type Link } from "@/lib/apps-api";
import type { FileAccess } from "@/lib/linkable";
import { noticeFailed, showNotice } from "@/lib/notice";
import { useProjectCan } from "@/lib/project-can";
import { toDo } from "@/lib/reauth";
import { canDo, type WorkspaceProject } from "@/lib/workspace-api";
import { manages } from "@/lib/workspace-members";
import { Admins } from "./people";
import "./link-access.css";

/** What's picked, and what a link that's there does. */
const WAYS = [
  ["read", "Read files", "Reads files"],
  ["write", "Read, add and delete files", "Reads, adds and deletes files"],
] as const;
type Named = { id: string; name: string };

/** Which of the two this person may give an app in this bucket. The server decides again. */
export function useMayGive(project: WorkspaceProject, bucket: string): Record<FileAccess, boolean> {
  const { said } = useProjectCan(project);
  const may = (right: "reveal" | "admin") => (said ? canDo(said, `bucket:${bucket}`, undefined, right) === "yes" : manages(project.role));
  const read = may("reveal");
  return { read, write: read && may("admin") };
}

const Whose = ({ project, id, who = "an app" }: { project: WorkspaceProject; id?: string; who?: string }) => (
  <span id={id}>
    Only an admin of {project.name || "this roll"} can let {who} add and delete files. <Admins project={project} />
  </span>
);

/** Asked as an app is connected to a bucket: reading is picked, and more is an admin's to give. */
export function AccessPick({ value, set, may, project, who }: { value: FileAccess; set: (to: FileAccess) => void; /** {@link useMayGive} `.write`. */ may: boolean; project: WorkspaceProject; /** Whom it's given to, where that's no app: "a secret". */ who?: string }) {
  const why = useId();
  const arrows = (e: KeyboardEvent<HTMLElement>) => {
    if (!["ArrowRight", "ArrowDown", "ArrowLeft", "ArrowUp"].includes(e.key)) return;
    e.preventDefault();
    // What it's in has arrows of its own.
    e.stopPropagation();
    if (!may) return;
    const to = value === "read" ? "write" : "read";
    set(to);
    e.currentTarget.querySelector<HTMLElement>(`[value=${to}]`)?.focus();
  };
  return (
    <div className="la-pick">
      <div role="radiogroup" aria-label={who ? "It may" : "What the app may do"} onKeyDown={arrows}>
        {WAYS.map(([way, name]) => (
          <button key={way} type="button" role="radio" value={way} aria-checked={way === value} tabIndex={way === value ? 0 : -1} disabled={way === "write" && !may} aria-describedby={way === "write" && !may ? why : undefined} onClick={() => set(way)}>
            {name}
          </button>
        ))}
      </div>
      {!may && (
        <p>
          <Whose project={project} id={why} who={who} />
        </p>
      )}
    </div>
  );
}

/** A deploy is under way in it. It may have read its variables already, so it isn't the next one. */
const starting = (e: EnvironmentSummary) => !!e.latest && isPending(e.latest.status);

/** Another key for a link that's there. What it's called in the app stays, so that's read first. What became of the old one is in the answer. */
async function give(app: Named, bucket: string, access: FileAccess) {
  const now = (await appsApi.links(app.id)).find((l) => l.kind === "bucket" && l.ref === bucket);
  if (!now) throw new Error(`${app.name} isn't connected to ${bucket} any more`);
  // Said again of one that only reads, it tries again to end a key that couldn't be ended.
  if (now.access === access && !now.old_key_works) return now;
  return appsApi.link(app.id, "bucket", bucket, now.prefix, undefined, access);
}

/** What became of an app that only reads now. `retry` tries again to end a key that couldn't be ended. */
function sayReads(app: Named, bucket: string, link: Link, retry: () => void, { cut, again, deploys }: { cut?: boolean; again?: boolean; deploys?: boolean }) {
  const now = `${app.name} only reads files in ${bucket}`;
  if (link.old_key_works) showNotice({ text: `${app.name}'s old key may still add and delete files in ${bucket}: it couldn't be ended. roll keeps trying`, error: true, action: { label: "Try now", run: retry } });
  // Also where nobody was asked: what runs may have read its variables again since.
  else showNotice({ text: deploys ? `${now}. It's being deployed` : cut || link.cut_off?.length ? `${now}. It's without the bucket until ${again ? "you deploy it again, once the deploy that's under way is done" : "its next deploy"}` : now });
}

/** Undoes that an app was just let add and delete files: it only reads again and stays connected. Says so if what runs lost its key by that. */
export async function readAgain(app: Named, bucket: string): Promise<void> {
  try {
    const again = (await appsApi.service(app.id)).environments.some((e) => !e.ephemeral && starting(e));
    const link = await toDo(`Let ${app.name} only read files in ${bucket}`, () => give(app, bucket, "read"));
    sayReads(app, bucket, link, () => void readAgain(app, bucket), { cut: again, again });
  } catch (e) {
    noticeFailed(`Couldn't change what ${app.name} can do in ${bucket}`, e);
  }
}

/** Which of the two a link is, and where that's changed. `access` is left out by a server from before, where every link does both. */
export function AccessOf({ app, bucket, access, project, may, changed }: { app: Named; bucket: string; access?: string; project: WorkspaceProject; /** Whoever looks may change the app. */ may: boolean; changed: () => unknown }) {
  const gives = useMayGive(project, bucket);
  const { said } = useProjectCan(project);
  const [busy, setBusy] = useState(false);
  const [asks, ask] = useState(false);
  /** What of the app runs, looked up before the question. */
  const [runs, setRuns] = useState<EnvironmentSummary[]>([]);
  /** Until what's shown was read again. */
  const [did, setDid] = useState<{ was?: string; is: FileAccess }>();
  const is = did && did.was === access ? did.is : access === "read" ? "read" : "write";
  const again = runs.some(starting);
  const deploys = !again && runs.every((e) => !e.frozen && (said ? canDo(said, `service:${app.id}`, e.name, "deploy") === "yes" : manages(project.role)));
  /** More keeps what runs as it is until it's deployed. Less ends its key at once, which `cut` is said about. */
  const change = async (to: FileAccess, { then = [], cut, undo }: { then?: EnvironmentSummary[]; cut?: boolean; undo?: () => void } = {}) => {
    setBusy(true);
    try {
      const link = await toDo(to === "write" ? `Let ${app.name} add and delete files in ${bucket}` : `Let ${app.name} only read files in ${bucket}`, () => give(app, bucket, to));
      setDid({ was: access, is: to });
      if (to === "read") sayReads(app, bucket, link, () => void change("read"), { cut, again, deploys: then.length > 0 });
      else showNotice({ text: `${app.name} can add and delete files in ${bucket} from its next deploy`, action: undo && { label: "Undo", run: undo } });
    } catch (e) {
      noticeFailed(`Couldn't change what ${app.name} can do in ${bucket}`, e);
      then = [];
    }
    try {
      for (const e of then) await toDo(`Deploy ${app.name}`, () => appsApi.redeploy(app.id, e.name));
    } catch (e) {
      noticeFailed(`${app.name} only reads files now, but it isn't deployed and is without ${bucket} until it is`, e);
    }
    await changed();
    setBusy(false);
  };
  /** `before`: what ran as more was given. It has its old key still, so taking it back cuts nothing. */
  const pick = async (to: FileAccess, before?: EnvironmentSummary[]) => {
    setBusy(true);
    try {
      const running = (await appsApi.service(app.id)).environments.filter((e) => (e.active || starting(e)) && !e.ephemeral);
      if (to === "write") return await change(to, { undo: () => void pick("read", running) });
      if (running.every((e) => !starting(e) && before?.some((b) => b.active?.id === e.active?.id))) return await change(to);
      setRuns(running);
      ask(true);
    } catch (e) {
      noticeFailed(`Couldn't look up whether ${app.name} runs`, e);
    }
    setBusy(false);
  };
  const answer = (then: EnvironmentSummary[]) => {
    ask(false);
    void change("read", { then, cut: true });
  };
  const [, , says] = WAYS[is === "read" ? 0 : 1];
  if (!access || !may || !gives.read) return <span>{says}</span>;
  return (
    <>
      <Menu>
        <MenuTrigger className="la-of" disabled={busy} aria-label={`${app.name} in ${bucket}: ${says}`}>
          {says}
          <ChevronDown />
        </MenuTrigger>
        <MenuPopup align="end">
          <MenuRadioGroup value={is} onValueChange={(to: FileAccess) => to !== is && void pick(to)}>
            {WAYS.map(([way, name]) => (
              <MenuRadioItem key={way} value={way} closeOnClick disabled={way === "write" && is === "read" && !gives.write}>
                {name}
              </MenuRadioItem>
            ))}
          </MenuRadioGroup>
          {!gives.write && (
            <p className="la-why">
              <Whose project={project} />
            </p>
          )}
        </MenuPopup>
      </Menu>
      <Dialog
        open={asks}
        onClose={() => ask(false)}
        title={`Let ${app.name} only read files in ${bucket}?`}
        lead={`The running app loses the bucket until its next deploy.${again ? " One is under way and may still start with the old key: deploy again once it's done." : deploys ? "" : runs.some((e) => e.frozen) ? " Deploys are stopped now." : ` You can't deploy ${app.name}, so somebody who can has to.`}`}
        className="w-[min(440px,100%)]"
        over
        footer={
          <div className="la-ask">
            <button type="button" autoFocus onClick={() => ask(false)}>
              Cancel
            </button>
            <button type="button" onClick={() => answer([])}>
              Change
            </button>
            {deploys && (
              <button type="button" className="la-yes" onClick={() => answer(runs)}>
                Change and deploy
              </button>
            )}
          </div>
        }
      >
        {null}
      </Dialog>
    </>
  );
}
