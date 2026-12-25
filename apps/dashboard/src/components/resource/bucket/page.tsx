import { useMemo, type ReactNode } from "react";
import { Database, GitBranch } from "lucide-react";
import { useNavigate } from "@tanstack/react-router";
import { useKept } from "@/components/agents/ui/kept";
import { useRunsRoll } from "@/lib/runs-roll";
import { usePageAddress } from "../address";
import { ResourcePage } from "../head";
import type { Action, KindPage, PageProps } from "../page";
import { useOpenCard } from "../open";
import { Heard, Lost } from "../states";
import { Acting } from "./acting";
import { NewBranch } from "./branches";
import { Connect } from "./connect";
import { BucketHere, bucketAhead, lookOf, useBucket, useIsBranch, type Here } from "./data";
import { DamagedBeside } from "./damaged";
import { Files } from "./files";
import { Folder, useFolderStep } from "./folder";
import { useDesk } from "./desk";
import { KeyDesk } from "./keys";
import { Overview } from "./overview";
import { Settings } from "./settings";
import "../postgres/postgres.css";
import "./bucket.css";

function Page({ card }: PageProps) {
  const address = usePageAddress();
  const { asked } = address;
  const main = useBucket(card.ref);
  const is = useIsBranch(main.value, asked.branch);
  const branch = is ? asked.branch : undefined;
  const open = useBucket(branch ?? card.ref);
  const folder = useFolderStep(address);
  const [m, b] = [main.value, open.value];
  const again = useMemo(() => async () => void (await Promise.all([main.again(), open.again()])), [main.again, open.again]);
  // Until it's known what it is, the bucket isn't shown in its place.
  const looking = !!asked.branch && is === undefined;
  const here = useMemo(() => (m && b && !looking ? { main: m, bucket: b, again } : null), [m, b, looking, again]);
  return (
    <BucketHere value={here}>
      <Folder value={folder}>
        <KeyDesk key={card.ref} bucket={branch ?? card.ref} known={!!b}>
          <Places open={open} here={here} lost={is === false && asked.branch !== m?.name} />
        </KeyDesk>
      </Folder>
    </BucketHere>
  );
}

function Places({ open, here, lost }: { open: ReturnType<typeof useBucket>; here: Here | null; lost: boolean }) {
  const { asked, go } = usePageAddress();
  const { branching, setBranching } = useDesk();
  const naming = useKept(branching);
  const navigate = useNavigate();
  const runs = useRunsRoll();
  // It has every file of the bucket, so it's for who may open them.
  const mayBranch = !!useOpenCard().can.contents;
  const actions = useMemo<Action[]>(
    () => [
      ...(here && mayBranch ? [{ id: "branch", name: "New branch", icon: GitBranch, letter: "b", needs: "change", run: () => setBranching(true) } as const] : []),
      ...(runs ? [{ id: "all", name: "All of storage", icon: Database, also: "buckets size cost growth", run: () => void navigate({ to: "/dashboard/storage/-/all", search: {} }) }] : []),
    ],
    [here, mayBranch, setBranching, runs, navigate],
  );
  const b = open.value;
  const over = (place: ReactNode) => (
    <Heard of={open} what="this bucket">
      {() => here && place}
    </Heard>
  );
  return (
    <>
      <ResourcePage
        name={here?.main.name}
        where={b && (b.public_url ?? b.url).replace(/^https?:\/\//, "").replace(/\/$/, "")}
        state={b && lookOf(b).says}
        tone={b && lookOf(b).tone}
        onState={() => go({ place: "settings" })}
        actions={actions}
        main={here && <Connect />}
        beside={here && asked.damaged && <DamagedBeside bucket={here.bucket.name} close={() => go({ damaged: null })} />}
        notice={
          <>
            <Acting />
            {lost && here && <Lost clear={() => go({ branch: null }, true)}>{`This bucket has no such branch. This is ${here.main.name}.`}</Lost>}
          </>
        }
        places={{ overview: over(<Overview />), files: over(<Files />), settings: over(<Settings />) }}
      />
      {here && naming.value && <NewBranch key={naming.key} open={naming.open} close={() => setBranching(false)} gone={naming.onExited} />}
    </>
  );
}

export default { Page, before: bucketAhead } satisfies KindPage;
