import type { ReactNode } from "react";

export const Label = ({ children }: { children: ReactNode }) => (
  <div className="mt-4 mb-1.5 flex justify-between text-[11px] font-medium text-subtle first:mt-0">{children}</div>
);

export function Rows({ rows }: { rows: [string, ReactNode][] }) {
  return (
    <div className="rounded-lg border border-line-2 bg-raised inset-shadow-highlight">
      {rows.map(([k, v]) => (
        <div key={k} className="flex items-center gap-3 border-t border-line px-2.5 py-1.5 first:border-t-0">
          <span className="w-24 shrink-0 font-mono text-[11px] text-muted">{k}</span>
          <span className="min-w-0 flex-1 truncate font-mono text-[11px]">{v}</span>
        </div>
      ))}
    </div>
  );
}
