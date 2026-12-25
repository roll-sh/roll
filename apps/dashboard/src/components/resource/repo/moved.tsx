import type { ReactNode } from "react";
import { useRouter } from "@tanstack/react-router";
import type { Repo } from "@/lib/code-api";
import { useKnown } from "@/lib/known";
import { callQuiet } from "@/lib/roll-api";
import { useOpenCard } from "../open";
import { Button, Say } from "../states";
import { pathOf } from "./data";

/** Its card is here and the repository is another owner's. Where it went is only for who can open it there: its old name leads them to it. */
export function MovedRepo({ off }: { /** Takes its card off. */ off?: ReactNode }) {
  const { card, close } = useOpenCard();
  const router = useRouter();
  const there = useKnown<Repo>(`${pathOf(card.ref)}?moved`, { read: () => callQuiet(pathOf(card.ref)) }).value;
  return (
    <Say
      title={`${card.name} moved to another owner`}
      action={
        <span className="rp-ways">
          {there && there.full_name !== card.ref && (
            <Button data-main="" onClick={() => void router.navigate({ href: `/${there.full_name}` })}>
              Open it
            </Button>
          )}
          {off || <Button onClick={close}>Back</Button>}
        </span>
      }
    >
      It gets no secrets, previews or rules from this project any more.
    </Say>
  );
}
