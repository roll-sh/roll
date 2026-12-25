import { useId, useRef, useState } from "react";
import { Check, ChevronDown, Copy } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import type { NewDeploy, Service } from "@/lib/apps-api";
import { PRODUCTION } from "@/lib/apps-services";
import { useCopied } from "../top-row";
import { Button } from "../states";
import type { Desk } from "./desk";
import { FolderIn, sending, takesFolder } from "./folder";
import { AskAdmins } from "../people";
import { comingOf } from "./model";
import { stoppedOf } from "./stopped";
import { envName, newestOf } from "./words";

/** A command somebody takes to their own terminal. */
export function Command({ children }: { children: string }) {
  const [copied, copy] = useCopied();
  return (
    <button type="button" className="ap-command" aria-label={copied ? "Copied" : "Copy " + children} data-copied={copied || undefined} onClick={() => copy(children)}>
      <code>{children}</code>
      {copied ? <Check /> : <Copy />}
    </button>
  );
}
export const upCommand = (s: Service, env: string) => `roll up -s ${s.name}${env === PRODUCTION ? "" : " -e " + env}`;

/** The page's own button: what's newest goes live. What it takes is said before it's pressed. */
export function DeployButton({ desk, children = "Deploy" }: { desk: Desk; children?: string }) {
  const { app, rights, act, visit } = desk;
  const { value: service } = app.service;
  const { value: env } = app.env;
  const [open, setOpen] = useState(false);
  const form = useRef<HTMLFormElement>(null);
  /** Opened with Enter, it isn't answered by the same key. */
  const question = useRef<HTMLDivElement>(null);
  if (!service || !env || !rights.deploy) return null;
  const may = !env.frozen || rights.past;
  const upload = service.source.kind === "upload";
  const written = service.source.kind === "upload" && !!service.source.function;
  const image = service.source.kind === "image";
  const next = comingOf(app.pending.value?.code);
  const deploy = async () => {
    const said = new FormData(form.current ?? undefined);
    const text = (name: string) => ((said.get(name) as string | null) ?? "").trim() || undefined;
    const body: NewDeploy = { [image ? "image" : "revision"]: text("which"), message: text("message"), no_cache: !!said.get("fresh") || undefined, no_traffic: !!said.get("first") || undefined };
    setOpen(false);
    await act.deploy(JSON.parse(JSON.stringify(body)), !!env.frozen);
  };
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger render={<Button data-main="" disabled={!!app.acting} />}>{app.acting === "deploy" ? sending(desk) : app.acting === "again" ? "One moment…" : children}</PopoverTrigger>
      <PopoverPopup align="end" sideOffset={7} className="ap-ask" ref={question} initialFocus={question}>
        <span>To {envName(app.name)}</span>
        {env.frozen && <p className="ap-stopped">{stoppedOf(env.frozen)}</p>}
        {upload ? (
          <>
            {written ? (
              <>
                <strong>Its code is written here</strong>
                {rights.values && (
                  <Button
                    data-main=""
                    onClick={() => {
                      setOpen(false);
                      visit("code");
                    }}
                  >
                    Open its code
                  </Button>
                )}
              </>
            ) : !takesFolder(desk) ? (
              <p>
                Only admins can send files to {envName(app.name)}. <AskAdmins environment={{ name: app.name }} />
              </p>
            ) : (
              <>
                {!desk.folder && <strong>New files come from your computer</strong>}
                <FolderIn desk={desk} gone={() => setOpen(false)} />
                {!desk.folder && (
                  <>
                    <p>Or run this in it.</p>
                    <Command>{upCommand(service, app.name)}</Command>
                  </>
                )}
              </>
            )}
            {env.active && may && !desk.folder && (
              <>
                <p>{next ? `Or deploy ${next.name} with today's variables and settings. It's ${next.is}.` : "Or start what's live again, with today's variables and settings."}</p>
                <Button
                  onClick={() => {
                    setOpen(false);
                    void act.again(!!env.frozen);
                  }}
                >
                  {env.frozen ? "Deploy it again anyway" : "Deploy it again"}
                </Button>
              </>
            )}
          </>
        ) : (
          <form
            ref={form}
            onSubmit={(e) => {
              e.preventDefault();
              void deploy();
            }}
          >
            <strong>{newestOf(service, env.branch)}</strong>
            {!!env.approvals && <p>{env.approvals === 1 ? "Somebody else says yes before it goes live." : `${env.approvals} others say yes before it goes live.`}</p>}
            {may ? (
              <>
                <More image={image} built={!image} which={rights.run} />
                <Button data-main="" type="submit">
                  {env.frozen ? "Deploy anyway" : "Deploy"}
                </Button>
              </>
            ) : (
              <p>
                An admin can still deploy. <AskAdmins environment={{ name: app.name }} />
              </p>
            )}
          </form>
        )}
      </PopoverPopup>
    </Popover>
  );
}

function More({ image, built, which }: { image: boolean; built: boolean; /** Something else than its newest. */ which: boolean }) {
  const [open, setOpen] = useState(false);
  const id = useId();
  return (
    <div className="ap-options">
      <button type="button" aria-expanded={open} aria-controls={id} onClick={() => setOpen(!open)}>
        Options
        <ChevronDown />
      </button>
      {open && (
        <div id={id}>
          {which && <input name="which" aria-label={image ? "Another image or tag" : "A commit, a branch or a tag"} placeholder={image ? "Another image or tag" : "A commit, a branch or a tag"} autoComplete="off" spellCheck={false} autoFocus />}
          <input name="message" aria-label="What changed" placeholder="What changed" autoComplete="off" />
          <label className="ap-check">
            <input type="checkbox" name="first" />
            Only try it: it gets its own address first
          </label>
          {built && (
            <label className="ap-check">
              <input type="checkbox" name="fresh" />
              Build without the cache
            </label>
          )}
        </div>
      )}
    </div>
  );
}
