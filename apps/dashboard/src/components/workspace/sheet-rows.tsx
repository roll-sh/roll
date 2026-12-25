import type { ReactNode } from "react";

export const Label = ({ children }: { children: ReactNode }) => (
  <div className="mt-7 mb-2.5 flex items-baseline justify-between gap-3 text-[14px] font-semibold tracking-[-0.02em] text-fg first:mt-0 [&_button]:text-[12.5px] [&_button]:font-normal [&_button]:tracking-normal [&>span]:text-[12.5px] [&>span]:tracking-normal [&>span]:text-subtle">{children}</div>
);

export function Rows({ rows }: { rows: [string, ReactNode][] }) {
  return (
    <div className="rounded-xl border border-line-2 bg-raised inset-shadow-highlight">
      {rows.map(([k, v]) => (
        <div key={k} className="flex items-center gap-3 border-t border-line px-3.5 py-2 first:border-t-0">
          <span className="w-24 shrink-0 text-[12.5px] text-muted">{k}</span>
          <span className="min-w-0 flex-1 truncate font-mono text-[12.5px]">{v}</span>
        </div>
      ))}
    </div>
  );
}
