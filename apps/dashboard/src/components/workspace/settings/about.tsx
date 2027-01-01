import { useEffect, useRef, useState } from "react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { appsApi } from "@/lib/apps-api";
import { toDo } from "@/lib/reauth";
import { DESCRIPTION_MAX, PROJECT_NAME, type WorkspaceIcon, type WorkspaceProject } from "@/lib/workspace-api";
import { useWorkspace, workspace } from "@/lib/workspace-store";
import { Refused, Setting } from "../../resource/settings";
import { hearing } from "../../resource/service/settings-save";
import { Text, useWait } from "../../resource/service/settings-parts";
import { sentence } from "../../resource/service/words";
import { ProjectIcon } from "../project-icon";
import { IconEditor } from "../project-icon-editor";
import { eventsBefore } from "../team/news";
import { openTeam } from "../team/open";
import { closeSettings } from "./open";
import type { Address } from "../../resource/address";
import { Owner } from "./owner";
import { CopyText, useWho, type Of } from "./parts";

type Look = { name?: string; description?: string; icon?: WorkspaceIcon | null };

/** What it's called and how it looks, whose it is, and who's in it. */
export function About({ project, may, kept, address, apps, runs }: Of & { address: Address; /** Apps run on this rolld. */ apps: boolean; /** One does here. */ runs: boolean }) {
  // Shown while the server hasn't it yet.
  const [now, show] = useState<Look>({});
  const { name, description, icon } = { ...project, ...now };
  const change = (to: Look, say?: string) => {
    const was = Object.fromEntries(Object.keys(to).map((k) => [k, project[k as keyof Look]])) as Look;
    const go = async (look: Look) => {
      show(look);
      try {
        await toDo(`Change ${project.name}`, () => workspace.update(project.id, look));
      } finally {
        show({});
      }
    };
    void kept.save(() => go(to), { say, undo: () => go(was), refused: hearing() });
  };
  return (
    <>
      <Text
        name="Name"
        may={may}
        value={name}
        none="Its name"
        wrong={(v) => (PROJECT_NAME.test(v.toLowerCase()) ? undefined : "Small letters, numbers and dashes, up to 48")}
        save={(v) => v && change({ name: v.toLowerCase() }, `It's called ${v.toLowerCase()}`)}
      />
      <Setting name="Icon" control={may ? <Icon project={{ ...project, name, icon: icon ?? null }} save={(icon) => change({ icon })} /> : <span className="ps-icon"><ProjectIcon project={project} className="size-8" /></span>} />
      <Setting name="Description" hint={!may && (description || "None")}>
        {may && <Paragraph project={project} value={description} save={(description) => change({ description })} />}
      </Setting>
      <Setting name="Id" hint={apps && "Whoever hands an app over to this project needs it."} control={<CopyText text={project.id} />} />
      <Owner project={project} may={may} />
      <Setting
        name="People"
        hint={may ? "Who's in, what they may do, invites, and sharing it with an organisation." : "Who's in, and what they may do."}
        control={
          <button type="button" className="ls-button" onClick={(e) => openTeam({ what: "people" }, e.currentTarget)}>
            Show
          </button>
        }
      />
      <Setting
        name="Everything that happened here"
        control={
          <button
            type="button"
            className="ls-button"
            onClick={() => {
              // It stands beside the canvas.
              closeSettings(address);
              openTeam({ what: "happened", all: true });
            }}
          >
            Show
          </button>
        }
      />
      {runs && (
        <Setting
          name="What was wrong"
          hint="With its apps, in the last 30 days, and who took care of it."
          control={
            <button
              type="button"
              className="ls-button"
              onClick={() => {
                closeSettings(address);
                openTeam({ what: "happened", all: true, wrongs: true });
              }}
            >
              Show
            </button>
          }
        />
      )}
      {runs && <AsFile project={project} />}
    </>
  );
}

/** Its picture, letters or emoji. What's picked is kept once this closes, so one look is one change. */
function Icon({ project, save }: { project: WorkspaceProject; save: (icon: WorkspaceIcon | null) => void }) {
  const [picked, pick] = useState<WorkspaceIcon | null>();
  const icon = picked === undefined ? project.icon : picked;
  const done = () => {
    if (picked !== undefined && JSON.stringify(picked) !== JSON.stringify(project.icon)) save(picked);
    pick(undefined);
  };
  const last = useRef(done);
  last.current = done;
  useEffect(() => () => last.current(), []);
  return (
    <Popover onOpenChange={(open) => !open && done()}>
      <PopoverTrigger className="ps-icon" aria-label="Change its icon" title="Change its icon">
        <ProjectIcon project={{ ...project, icon }} className="size-8" />
      </PopoverTrigger>
      <PopoverPopup align="end" className="w-[400px] p-4">
        <IconEditor project={project} value={icon} onChange={pick} />
      </PopoverPopup>
    </Popover>
  );
}

/** Somebody saved another text while this one was typed. Neither goes over the other before it's said which. */
function Theirs({ project, value, keep, take }: { project: WorkspaceProject; value: string; keep: () => void; take: () => void }) {
  const who = useWho(project);
  const [by, set] = useState<string>();
  useEffect(() => {
    let here = true;
    eventsBefore(project.id, null, 20).then(
      ({ events }) => here && set(events.filter((e) => e.kind === "project.updated" && e.data.description != null).at(-1)?.data.actor),
      () => {},
    );
    return () => void (here = false);
  }, [project.id, value]);
  return (
    <div className="ps-theirs" role="status">
      <p>
        {by ? sentence(who(by)) : "Somebody else"} {value ? "changed this while you were typing:" : "emptied this while you were typing."}
      </p>
      {value && <blockquote>{value}</blockquote>}
      <button type="button" className="ls-button" onClick={keep}>
        Keep yours
      </button>
      <button type="button" className="ls-button" data-quiet onClick={take}>
        {value ? "Take that one" : "Leave it empty"}
      </button>
    </div>
  );
}

/** A few sentences. Enter keeps them, or leaving it; Escape puts back what was there. */
function Paragraph({ project, value, save }: { project: WorkspaceProject; value: string; save: (v: string) => void }) {
  const [typed, set] = useState<string>();
  const from = useRef(value);
  if (typed === undefined) from.current = value;
  const theirs = typed !== undefined && from.current !== value && typed.trim() !== value;
  const keep = () => {
    const next = typed?.trim();
    set(undefined);
    if (next !== undefined && next !== value) save(next);
  };
  const done = () => theirs || keep();
  return (
    <>
      <textarea
        className="ps-text"
        aria-label="Description"
        placeholder="What it's for"
        maxLength={DESCRIPTION_MAX}
        rows={2}
        value={typed ?? value}
        onChange={(e) => set(e.target.value)}
        onBlur={done}
        onKeyDown={(e) => {
          if (e.key === "Enter" && !e.shiftKey) {
            e.preventDefault();
            e.currentTarget.blur();
          }
          if (e.key !== "Escape" || typed === undefined) return;
          e.preventDefault();
          e.stopPropagation();
          set(undefined);
        }}
      />
      {theirs && <Theirs project={project} value={value} keep={keep} take={() => set(undefined)} />}
    </>
  );
}

/** The kinds a file names; the rest it can only point at. */
const NAMED = ["postgres", "redis", "bucket", "stream", "nosql", "search"];
/** Its apps as a file somebody keeps with the code. */
function AsFile({ project }: { project: WorkspaceProject }) {
  const { inventory } = useWorkspace();
  const wait = useWait();
  const save = async () => {
    const names = Object.fromEntries([...inventory].flatMap(([key, v]) => (NAMED.includes(v.kind) ? [[key, v.name]] : [])));
    const { roll_toml } = await appsApi.exportProject(project.id, names);
    const a = document.createElement("a");
    a.href = URL.createObjectURL(new Blob([roll_toml], { type: "text/plain" }));
    a.download = "roll.toml";
    a.click();
    URL.revokeObjectURL(a.href);
  };
  return (
    <Setting
      name="roll.toml"
      hint={
        <>
          Its apps, their settings and what they use, in one file to keep with your code. <code>roll up --all</code> makes what's missing from it. Variables are in it by name, never with a value.
        </>
      }
      control={
        <button type="button" className="ls-button" disabled={wait.busy} onClick={() => void wait.run(save)}>
          {wait.busy ? "One moment…" : "Download"}
        </button>
      }
    >
      {wait.no && <Refused {...wait.no} />}
    </Setting>
  );
}

