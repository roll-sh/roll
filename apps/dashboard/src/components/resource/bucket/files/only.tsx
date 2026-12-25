import { ChevronDown } from "lucide-react";
import { Menu, MenuPopup, MenuRadioGroup, MenuRadioItem, MenuTrigger } from "@/components/agents/ui/menu";
import type { FileKind, FindOnly } from "@/lib/storage-api";

/** What people look for: "the big ones", "the pictures", "from last week". */
export type Only = { kind?: FileKind; size?: string; time?: string; /** Counted from when it was chosen, so a list stays the same one. */ at?: number };

const kinds: [FileKind, string][] = [
  ["picture", "Pictures"],
  ["video", "Videos"],
  ["sound", "Sounds"],
  ["document", "Documents"],
  ["data", "Data"],
  ["archive", "Archives"],
  ["other", "Others"],
];
// As sizes are shown: 1,024 to the next.
const sizes = { "Over 1 MB": 1024 ** 2, "Over 10 MB": 10 * 1024 ** 2, "Over 100 MB": 100 * 1024 ** 2, "Over 1 GB": 1024 ** 3 } as Record<string, number>;
const day = 86_400_000;
const times = { "Last 24 hours": day, "Last 7 days": 7 * day, "Last 30 days": 30 * day, "Last 12 months": 365 * day } as Record<string, number>;

/** `undefined`: everything. */
export function onlyOf({ kind, size, time, at }: Only): FindOnly | undefined {
  if (!kind && !size && !time) return undefined;
  return { kind, min_size: size ? sizes[size] : undefined, since: time ? at! - times[time] : undefined };
}

export function Chips({ only, set }: { only: Only; set: (only: Only) => void }) {
  return (
    <div className="bx-chips">
      <Chip label="Kind" any="Any kind" now={only.kind} of={kinds} pick={(kind) => set({ ...only, kind: kind as FileKind | undefined })} />
      <Chip label="Size" any="Any size" now={only.size} of={Object.keys(sizes).map((s) => [s, s])} pick={(size) => set({ ...only, size })} />
      <Chip label="Changed" any="Any time" now={only.time} of={Object.keys(times).map((t) => [t, t])} pick={(time) => set({ ...only, time, at: Date.now() })} />
    </div>
  );
}

function Chip({ label, any, now, of, pick }: { label: string; any: string; now?: string; of: [string, string][]; pick: (value: string | undefined) => void }) {
  return (
    <Menu>
      <MenuTrigger className="rp-place" aria-pressed={!!now} aria-label={now ? `${label}: ${of.find(([v]) => v === now)?.[1]}` : label}>
        {of.find(([v]) => v === now)?.[1] ?? label}
        <ChevronDown />
      </MenuTrigger>
      <MenuPopup align="end">
        <MenuRadioGroup value={now ?? ""} onValueChange={(v: string) => pick(v || undefined)}>
          <MenuRadioItem closeOnClick value="">{any}</MenuRadioItem>
          {of.map(([value, text]) => (
            <MenuRadioItem key={value} closeOnClick value={value}>
              {text}
            </MenuRadioItem>
          ))}
        </MenuRadioGroup>
      </MenuPopup>
    </Menu>
  );
}
