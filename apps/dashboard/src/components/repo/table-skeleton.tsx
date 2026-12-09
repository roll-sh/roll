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

/** A file's shape while it's read, in the files workspace: the change on top, the toolbar, then lines. */
export function FileSkeleton() {
  return (
    <div aria-hidden>
      <div className="h-11 border-b border-line" />
      <div className="h-11 border-b border-line" />
      <div className="space-y-3 px-6 py-5">
        {[38, 62, 54, 20, 70, 46, 58, 30, 44, 66, 24].map((w, i) => (
          <div key={i} className="h-3 rounded bg-fg/[0.06]" style={{ width: `${w}%` }} />
        ))}
      </div>
    </div>
  );
}

/** A folder's shape while it's read, in the files workspace: the change on top, then rows edge to edge. */
export function FolderSkeleton() {
  return (
    <div aria-hidden>
      <div className="h-11 border-b border-line" />
      {Array.from({ length: 8 }, (_, i) => (
        <div key={i} className="flex items-center gap-3 border-b border-line px-4 py-3 sm:px-5">
          <span className="size-4 rounded bg-fg/[0.06]" />
          <span className="h-3 rounded bg-fg/[0.06]" style={{ width: `${14 + ((i * 37) % 22)}%` }} />
        </div>
      ))}
    </div>
  );
}
