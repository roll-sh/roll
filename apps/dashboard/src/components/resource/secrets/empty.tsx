import type { ReactNode } from "react";

/** A place with nothing in it yet, in the middle of the page: what would be here, and the button that starts it. */
export const Empty = ({ says, more, children }: { says: string; more?: ReactNode; children?: ReactNode }) => (
  <div className="sk-none sk-middle">
    <div>
      {says}
      {more && <small>{more}</small>}
      {children}
    </div>
  </div>
);
