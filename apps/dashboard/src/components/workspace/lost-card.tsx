import { useNavigate } from "@tanstack/react-router";
import { X } from "lucide-react";
import { useContext, useEffect, useState, type ReactNode } from "react";
import { useKnown } from "@/lib/known";
import { noticeFailed } from "@/lib/notice";
import { keyTaken } from "@/lib/opened";
import type { ResourceKind, WorkspaceEvent, WorkspaceProject } from "@/lib/workspace-api";
import { manages } from "@/lib/workspace-members";
import { freeSpot, resourceKey } from "@/lib/workspace-resources";
import { useWorkspace, workspace } from "@/lib/workspace-store";
import { cardHref, Here, type Address } from "../resource/address";
import { refusalOf } from "../resource/service/words";
import { useOpenCard } from "../resource/open";
import { Button, Say } from "../resource/states";
import { useMay } from "./may";
import { bringBack, taken } from "./settings/bring-back";
import { useGone, type Gone } from "./settings/gone";
import { settingsHref } from "./settings/open";
import { useWho } from "./settings/parts";
import { near } from "./settings/words";
import { eventsBefore } from "./team/news";

type Props = {
  /** The card the address asks for, as `service:svc_…`. */
  id: string;
  /** What it was called, where it was open a moment ago. */
  name?: string;
  project: WorkspaceProject;
  address: Address;
  /** It's been away long enough to say so. Until then this only asks. */
  up: boolean;
};
type Said = { text: string; act?: { name: string; run: () => Promise<unknown> } };

/** What became of a card that isn't on the canvas any more: who did it, and the way back where there is one. */
export function LostCard({ id, name, project, address, up }: Props) {
  const said = useSaid(id, name, project, address);
  const [busy, set] = useState(false);
  useEffect(() => {
    if (!up) return;
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || keyTaken(e)) return;
      e.preventDefault();
      address.close();
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, [up, address]);
  if (!up) return null;
  const { text, act } = said;
  return (
    <p className="rp-lost" role="status">
      <span>{text}</span>
      {act && (
        <Button
          disabled={busy}
          onClick={() => {
            set(true);
            void act.run().finally(() => set(false));
          }}
        >
          {busy ? "One moment…" : act.name}
        </Button>
      )}
      <button type="button" aria-label="Close" onClick={() => address.close()}>
        <X />
      </button>
    </p>
  );
}

/** The page of a search whose card is still here: for some days it can come back whole. */
export function GoneSearch({ off, fallback }: { /** Takes its card off. */ off?: ReactNode; /** Where nothing can bring it back. */ fallback: ReactNode }) {
  const { address } = useContext(Here)!;
  const { card, project, close } = useOpenCard();
  const gone = useGone(project);
  const back = useWayBack(project, address);
  const [busy, set] = useState(false);
  const it = gone.all.find((g) => g.key === card.key);
  if (!gone.known) return null;
  if (!it) return fallback;
  return (
    <Say
      title={`${it.name} was deleted`}
      action={
        manages(project.role) ? (
          <span className="rp-ways">
            <Button disabled={busy} onClick={() => (set(true), void back(it, it.name).finally(() => set(false)))}>
              {busy ? "One moment…" : "Bring it back"}
            </Button>
            {off}
          </span>
        ) : (
          <Button onClick={close}>Back</Button>
        )
      }
    >
      Deleted {near(it.at)}. It&apos;s gone for good {near(it.until)}.
    </Say>
  );
}

/** Brings something back, or says why not. Where its name is taken, that's settled in the project's settings. */
function useWayBack(project: WorkspaceProject, address: Address) {
  const navigate = useNavigate();
  return (it: Gone, name: string) =>
    bringBack(it, project, name, address).catch((e) => {
      noticeFailed(`Couldn't bring ${name} back`, new Error(taken(it, e) ? `Another search is called ${name} now, so it needs a new name` : refusalOf(e)));
      if (taken(it, e)) void navigate({ href: settingsHref(project.id, "deleted") });
    });
}

function useSaid(id: string, was: string | undefined, project: WorkspaceProject, address: Address): Said {
  const { projects, inventory } = useWorkspace();
  const navigate = useNavigate();
  const may = useMay(project);
  const who = useWho(project);
  const gone = useGone(project);
  const back = useWayBack(project, address);
  const events = useKnown<WorkspaceEvent[]>(`/v1/workspace/projects/${encodeURIComponent(project.id)}/events?last`, { read: () => eventsBefore(project.id, null).then((p) => p.events) });
  // What was heard before doesn't know of it.
  const { again } = gone, { again: listen } = events;
  // eslint-disable-next-line react-hooks/exhaustive-deps -- once for each card: `again` is a new one each time
  useEffect(() => void Promise.all([again(), listen()]), [id]);

  const it = gone.all.find((g) => g.key === id);
  const name = was ?? it?.name ?? inventory.get(id)?.name;
  // The same words when it was never there and when it isn't for this person.
  if (!name) return { text: "That isn't on this canvas, or you can't see it." };
  const by = (person: string) => who(person).replace(/^(you|an|the|somebody)\b/, (w) => w[0].toUpperCase() + w.slice(1));

  if (it) {
    return { text: `${it.by ? `${by(it.by)} deleted ${name}` : `${name} was deleted`} ${near(it.at)}. It's gone for good ${near(it.until)}.`, act: manages(project.role) ? { name: "Bring it back", run: () => back(it, name) } : undefined };
  }
  const last = events.value?.findLast((e) => e.kind === "resource.removed" && `${e.data.kind}:${e.data.ref}` === id);
  if (last?.data.reason === "deleted") return { text: `${name} was deleted.` };
  if (last?.data.reason === "moved") {
    const to = projects.find((p) => p.id !== project.id && p.resources.some((r) => resourceKey(r) === id));
    if (!to) return { text: `${name} was moved to another project.` };
    return { text: `${name} is in ${to.name} now.`, act: { name: "Open it there", run: () => navigate({ href: cardHref(to.id, id) }) } };
  }
  if (!last) return { text: `${name} isn't on this canvas any more.` };
  const [kind, ref] = [id.slice(0, id.indexOf(":")) as ResourceKind, id.slice(id.indexOf(":") + 1)];
  const at = freeSpot(project.resources);
  return {
    text: `${last.data.actor === "roll" ? `${name} was taken` : `${by(last.data.actor)} took ${name}`} off the canvas. It isn't deleted.`,
    act: may.arranges ? { name: "Put it back", run: () => workspace.place(project.id, kind, ref, at.x, at.y).catch((e) => noticeFailed(`Couldn't put ${name} back`, new Error(refusalOf(e)))) } : undefined,
  };
}
