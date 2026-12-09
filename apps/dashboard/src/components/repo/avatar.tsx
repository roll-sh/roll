import { portraitDots } from "@/lib/portrait";

/**
 * An owner's picture: their dot portrait (lib/portrait.ts), the same for a name everywhere. A
 * person's is round, an organisation's a rounded square of fewer, bolder dots. `size` picks how many dots it has and how
 * big it is; with a `className` the class sizes it (a portrait that grows with the screen).
 */
export function Portrait({ name, size = 40, org = false, className }: { name: string; size?: number; org?: boolean; className?: string }) {
  const dots = portraitDots(name, size < 28 || (org && size < 72) ? 5 : size < 72 ? 7 : 9, !org);
  return (
    <span
      aria-hidden
      data-portrait
      className={`block shrink-0 overflow-hidden border border-line-2 bg-panel text-fg ${org ? "rounded-[24%]" : "rounded-full"} ${className ?? ""}`}
      style={className ? undefined : { width: size, height: size }}
    >
      <svg viewBox="0 0 1 1" className="block size-full" fill="currentColor">
        {dots.map((d, i) => (
          <circle key={i} cx={d.x.toFixed(4)} cy={d.y.toFixed(4)} r={d.r.toFixed(4)} opacity={d.opacity} />
        ))}
      </svg>
    </span>
  );
}
