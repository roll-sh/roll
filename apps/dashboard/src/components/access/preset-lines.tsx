import type { Preset } from "@/lib/access-api";

/** What a preset does, what it asks before, and what it can't: a line each. */
export function PresetLines({ preset: p }: { preset: Preset }) {
  return (
    <span className="mt-1 block space-y-1 text-[12px] leading-snug text-muted">
      <span className="block">{p.description}</span>
      {p.asks && (
        <span className="block">
          <span className="text-fg">Asks you first:</span> {p.asks}
        </span>
      )}
      {p.never_asks && (
        <span className="block">
          <span className="text-fg">Never asks you first,</span> {p.never_asks}
        </span>
      )}
      {p.cannot && (
        <span className="block">
          <span className="text-fg">Can&apos;t</span> {p.cannot}
        </span>
      )}
    </span>
  );
}
