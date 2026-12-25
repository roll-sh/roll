import type { NosqlDb } from "@/lib/nosql-api";
import { usePageAddress } from "../address";
import { Again, Still } from "../doing";
import { PlaceTools } from "../named";
import { useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { Button, Say } from "../states";
import { BranchMenu } from "./branch-menu";
import { calledIn, resettable, useNosql, whyClosed } from "./data";

/** The way out of it: what stopped halfway is done again, or the branch goes. */
export function Reopen({ db: d }: { db: NosqlDb }) {
  const { root, doing, reset, remove } = useNosql();
  const { can } = useOpenCard();
  const { go } = usePageAddress();
  const now = doing[d.id];
  if (!can.manage) return <p>Only admins can. <AskAdmins /></p>;
  return (
    <>
      {now?.says && <p role="status"><Still {...now} /></p>}
      {now?.failed && (
        <p role="alert" data-bad="">
          {now.failed} <Again of={now} />
        </p>
      )}
      <div className="ns-doing">
        {resettable(d) && (
          <Button data-main disabled={!!now?.says} onClick={() => void reset(d)}>
            Reset
          </Button>
        )}
        {/* The database itself goes where its name is typed first. */}
        <Button disabled={!!now?.says} onClick={() => (d.id === root.id ? go({ place: "settings", item: "delete" }) : void remove(d))}>
          Delete
        </Button>
      </div>
    </>
  );
}

/** Instead of a place that would have to open it. */
export function Closed() {
  const { db, all } = useNosql();
  return (
    <div className="ns-place">
      {all.length > 1 && <PlaceTools of={<BranchMenu />} />}
      <Say title={`Nobody can open ${calledIn(all, db)}`} action={<Reopen db={db} />}>
        {whyClosed(db)}
      </Say>
    </div>
  );
}
