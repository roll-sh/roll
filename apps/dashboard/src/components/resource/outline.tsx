import { useEffect, useState } from "react";
import { usePageAddress } from "./address";
import { useOpenCard } from "./open";
import type { CardKind } from "./page";

/** Their overview is a list; everyone else's is a chart with its figures. */
const lists: readonly CardKind[] = ["secrets", "repo"];

/** How many are on the screen: the page's own takes over from the frame's without coming in again. */
let standing = 0;

/** The shape of what comes in an opened card's place, quiet and still. */
export function Outline() {
  const [stood] = useState(() => standing > 0);
  useEffect(() => {
    standing++;
    return () => void setTimeout(() => standing--, 200);
  }, []);
  const { card } = useOpenCard();
  const { asked } = usePageAddress();
  const rows = !!asked.place || lists.includes(card.kind);
  return (
    <div className="rp-outline" data-rows={rows || undefined} data-stood={stood || undefined} role="status" aria-label="Loading">
      <p>
        <i />
        <i />
      </p>
      <div>
        {Array.from({ length: rows ? 11 : 5 }, (_, i) => (
          <i key={i} />
        ))}
      </div>
      {!rows && <hr />}
    </div>
  );
}
