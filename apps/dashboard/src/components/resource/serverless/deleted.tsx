import { useState, type ReactNode } from "react";
import { useKnown } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { call } from "@/lib/roll-api";
import type { ServerlessDb } from "@/lib/serverless-api";
import { serverlessPath, type ServerlessKind } from "@/lib/serverless-databases";
import { loadWorkspace } from "@/lib/workspace-store";
import { confirmAction } from "../../confirm-dialog";
import { useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { Button, Say } from "../states";
import { momentAt } from "../trace";

/** Deleted, and it can come back whole. `off`: takes its card away. */
export function Deleted({ kind, db, again, off }: { kind: ServerlessKind; db: ServerlessDb; again: () => Promise<unknown>; off?: ReactNode }) {
  const { can, close } = useOpenCard();
  const [busy, set] = useState(false);
  const back = () => {
    set(true);
    void call("POST", `${serverlessPath(kind, db.id)}/undelete`)
      .then(again, (e) => noticeFailed(`Couldn't bring ${db.name} back`, e))
      .finally(() => set(false));
  };
  const forGood = async () => {
    if (!(await confirmAction(`Delete ${db.name} for good? Its data and its history go now, and nobody can bring them back.`, { action: "Delete for good", danger: true, word: db.name }))) return;
    set(true);
    try {
      await toDo(`Delete ${db.name} for good`, () => call("DELETE", `${serverlessPath(kind, db.id)}/trash`));
      showNotice({ text: `${db.name} is gone for good` });
      close();
      await again();
    } catch (e) {
      noticeFailed(`${db.name} is still here`, e);
    }
    set(false);
  };
  return (
    <Say
      title={`${db.name} was deleted`}
      action={
        can.change ? (
          <span className="rp-ways">
            <Button data-main disabled={busy} onClick={back}>
              {busy ? "One moment…" : "Bring it back"}
            </Button>
            {can.manage && (
              <Button data-danger disabled={busy} onClick={() => void forGood()}>
                Delete for good
              </Button>
            )}
            {off}
          </span>
        ) : (
          <Button onClick={close}>Back</Button>
        )
      }
    >
      {`It comes back whole, with everything that signs in to it${db.purge_ms ? `, until ${momentAt(db.purge_ms / 1000)}` : ""}.`} {!can.change && <AskAdmins />}
    </Say>
  );
}

/** Its card is here and its product's list doesn't have it: deleted a moment ago, or for good. */
export function GoneServerless({ off, fallback }: { off?: ReactNode; /** Where nothing can bring it back. */ fallback: ReactNode }) {
  const { card } = useOpenCard();
  const kind = card.kind as ServerlessKind;
  const { value, error } = useKnown<ServerlessDb>(serverlessPath(kind, card.ref));
  if (!value) return error ? fallback : null;
  return value.deleted_ms === null ? fallback : <Deleted kind={kind} db={value} again={loadWorkspace} off={off} />;
}
