/** A table's shape while it loads; its own module, since routes' pending components stay in the entry every page loads. */
export function TableSkeleton({ rows = 6 }: { rows?: number }) {
  return (
    <div className="overflow-hidden rounded-xl border border-line bg-panel">
      <div className="h-10 border-b border-line bg-panel-2/40" />
      {Array.from({ length: rows }, (_, i) => (
        <div key={i} className="flex items-center gap-3 border-b border-line px-4 py-2.5 last:border-0">
          <span className="size-4 rounded bg-panel-2" />
          <span className="h-3 rounded bg-panel-2" style={{ width: `${18 + ((i * 37) % 30)}%` }} />
        </div>
      ))}
    </div>
  );
}
