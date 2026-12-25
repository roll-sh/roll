import type { ReactNode } from "react";
import { Panel } from "../ui";

/** A panel of settings (`../resource/settings`): they stand in lines across it, as on an opened card's own page. */
export function Group({ title, says, children }: { title: string; says?: string; children: ReactNode }) {
  return (
    <Panel title={title}>
      <div className="px-5 pb-1 text-[13.5px] leading-normal [container:ls/inline-size]">
        {says && <p className="pt-3 text-[13px] text-muted">{says}</p>}
        {children}
      </div>
    </Panel>
  );
}
