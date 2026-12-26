import type { ReactNode } from "react";
import { usePageAddress } from "../address";
import { PlaceTitle, PlaceTools } from "../named";

/** What a place has on the line with its name: its Find and its buttons. They wrap where there's no room. */
export const Firsts = ({ row, children }: { /** On a phone they stay in one row, which scrolls. */ row?: boolean; children: ReactNode }) => (
  <PlaceTools>
    <div className="sk-firsts" data-row={row || undefined}>{children}</div>
  </PlaceTools>
);

/** The name of a form. Pressing the place's own closes it all, `from` goes one step back. */
export function Title({ mark, from, back, children }: { mark?: ReactNode; from?: string; back?: () => void; children: ReactNode }) {
  const { go } = usePageAddress();
  return (
    <PlaceTitle back={() => go({ item: null }, true)} through={from && back ? [{ name: from, run: back }] : []}>
      {mark}
      {children}
    </PlaceTitle>
  );
}
