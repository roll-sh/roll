import { useState } from "react";
import { appsApi, refused, type Source, type Transfer, type TransferAccepted } from "@/lib/apps-api";
import { useKnown } from "@/lib/known";
import { toDo } from "@/lib/reauth";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { loadWorkspace, useWorkspace } from "@/lib/workspace-store";
import { confirmAction } from "../../confirm-dialog";
import type { Address } from "../../resource/address";
import { Line, Lines, Setting } from "../../resource/settings";
import { Unread } from "../../resource/service/settings-parts";
import { envName, sentence, stamp } from "../../resource/service/words";
import { Asks, Tells, useWho, type Of } from "./parts";
import { few } from "./words";

const pathOf = (project: string) => `/v1/apps/projects/${encodeURIComponent(project)}/transfers`;
/** The apps somebody else offers to this project, and those just taken, whose news stays until it's read. */
export function useOffers(project: WorkspaceProject, on: boolean) {
  const all = useKnown<Transfer[]>(on ? pathOf(project.id) : null, { every: 60_000 });
  const [taken, set] = useState<readonly Taken[]>([]);
  // Whoever may not read them has none to take.
  const failed = !!all.error && !all.value && ![403, 404].includes((all.error as Error & { status?: number }).status ?? 0);
  return { failed, waiting: (all.value ?? []).filter((t) => t.state === "pending" && t.to_project === project.id), again: all.again, taken, took: (t: Taken) => set((was) => [...was, t]), read: (id: string) => set((was) => was.filter((t) => t.id !== id)) };
}
type Taken = TransferAccepted & { name: string };
type Props = Of & { address: Address; offers: ReturnType<typeof useOffers> };

/** Somebody else's app waits for a yes. */
export function Offers({ project, kept, address, offers }: Props) {
  return (
    <>
      {offers.taken.map((t) => (
        <Took key={t.id} project={project} taken={t} open={() => (offers.read(t.id), address.open("service:" + t.id))} done={() => offers.read(t.id)} />
      ))}
      {offers.waiting.map((t) => (
        <Offer key={t.id} project={project} offer={t} offers={offers} kept={kept} />
      ))}
      {offers.failed && <Unread name="Apps others offer" again={() => void offers.again()} />}
    </>
  );
}

/** What it runs, as whoever takes it should know. */
function runs(s: Source): string {
  if (s.kind === "image") return `The image ${s.image}.`;
  if (s.kind === "git") return `The code in ${s.url.replace(/^https?:\/\//, "")}.`;
  if (s.kind === "repo") return "The version that's built. Its code stays with them, so you send your own with roll up.";
  return "The files they uploaded.";
}

function Offer({ project, offer, offers, kept }: Pick<Props, "project" | "offers" | "kept"> & { offer: Transfer }) {
  const [open, setOpen] = useState(false);
  const { projects } = useWorkspace();
  const who = useWho(project);
  const from = projects.find((p) => p.id === offer.from_project);
  const by = offer.by && sentence(who(offer.by));
  const named = by && !by.startsWith("Somebody");
  const name = offer.service_name;
  const { source, environments } = offer.offered ?? {};
  const starts = few((environments?.length ? environments : ["production"]).map(envName));
  return (
    <Setting
      name={name}
      hint={`${named ? by : "Somebody"} offers it from ${from ? from.name : `the project ${offer.from_project}`}. You can take it until ${stamp(offer.expires_at)}.${from || named ? "" : " roll can't tell you whose project that is, so make sure you know them."}`}
      control={
        !open && (
          <>
            <button type="button" className="ls-button" onClick={() => setOpen(true)}>
              Take it…
            </button>
            <button
              type="button"
              className="ls-button"
              data-quiet
              onClick={async () => {
                if (await confirmAction(`Say no to ${name}? It stays with them, and they can offer it again.`, { action: "Say no", danger: false })) void kept.save(() => toDo(`Say no to ${name}`, () => appsApi.cancelTransfer(offer.id)).then(offers.again), { say: `${name} stays with them` });
              }}
            >
              No thanks
            </button>
          </>
        )
      }
    >
      {open && (
        <Asks
          label={`Take ${name}`}
          verb="Take it"
          close={() => setOpen(false)}
          rows={[
            ["What it runs", source && <>{runs(source)} <b>You didn't write it, so take it only from somebody you trust.</b></>],
            ["You get", "Its variables with their values, its past deploys, the files on its disk and its logs."],
            ["Stays with them", "The databases it used, their Secrets and their logins. You connect it to yours."],
            ["When you take it", `It's stopped. Nothing of it runs until you start it in ${starts}.`],
            ["Once you start it", `It gets ${project.name}'s Secrets for that environment, reaches what else is here, and counts for your bill.`],
          ]}
          run={async () => {
            try {
              const took = await toDo(`Take ${name}`, () => appsApi.acceptTransfer(offer.id));
              offers.took({ ...took, name });
            } catch (e) {
              // Taken back, run out or taken by somebody else since.
              if (refused(e, "stale")) void offers.again();
              throw e;
            }
            await Promise.all([offers.again(), loadWorkspace()]);
          }}
        />
      )}
    </Setting>
  );
}

function Took({ project, taken, open, done }: { project: WorkspaceProject; taken: Taken; open: () => void; done: () => void }) {
  const { name, paused, dropped, left_out, domains, source } = taken;
  const behind = [...dropped, ...left_out];
  return (
    <Setting
      name={`${name} is ${project.name}'s now`}
      hint={`It's stopped${paused.length ? ` in ${few(paused.map(envName))}` : ""}. Start it once you know what it runs.`}
      control={
        <>
          <button type="button" className="ls-button" onClick={open}>
            Open it
          </button>
          <button type="button" className="ls-button" data-quiet onClick={done}>
            Done
          </button>
        </>
      }
    >
      <Tells rows={[["Its code", source.kind === "repo" && "It stayed with them. Send your own with roll up."], ["Its domains", domains.length > 0 && `${few(domains)} ${domains.length === 1 ? "answers" : "answer"} again once you've shown ${domains.length === 1 ? "it's" : "they're"} yours, on its page.`]]} />
      {behind.length > 0 && (
        <Lines>
          {behind.map((b) => (
            <Line key={b}>
              <span className="ps-behind">Stayed behind: {b}</span>
            </Line>
          ))}
        </Lines>
      )}
    </Setting>
  );
}
