import { ImageUp, Trash2 } from "lucide-react";
import { useRef, useState } from "react";
import { monogram, seedColor } from "@/lib/agents-identity";
import { shrink } from "@/lib/shrink-picture";
import { ICON_IMAGE_MAX, type WorkspaceIcon, type WorkspaceProject } from "@/lib/workspace-api";
import { ColorPicker } from "../agents/identity";
import { ProjectIcon } from "./project-icon";
const EMOJI = ["🚀", "🛒", "📦", "🧾", "📊", "🧠", "🎮", "🎧", "📮", "🔐", "🌍", "⚡️", "🧪", "🛰️", "🌱", "🐙"];

/** Pick how a project looks: letters, an emoji or a picture, and its colour. */
export function IconEditor({
  project,
  value,
  onChange,
}: {
  project: Pick<WorkspaceProject, "id" | "name">;
  value: WorkspaceIcon | null;
  onChange: (icon: WorkspaceIcon | null) => void;
}) {
  const file = useRef<HTMLInputElement>(null);
  const [error, setError] = useState<string | null>(null);
  const kind = value?.kind ?? "monogram";
  const color = value?.color;
  const set = (next: WorkspaceIcon) => {
    setError(null);
    onChange(next);
  };
  const tab = (k: WorkspaceIcon["kind"], label: string) => (
    <button
      type="button"
      onClick={() =>
        k === "image" ? file.current?.click() : set(k === "emoji" ? { kind: "emoji", emoji: value?.kind === "emoji" ? value.emoji : "🚀", color } : { kind: "monogram", color })
      }
      className={`h-7 rounded-md px-2.5 text-[12px] transition-colors ${kind === k ? "bg-raised text-fg shadow-[0_0_0_1px_var(--line-2)] inset-shadow-highlight" : "text-muted hover:text-fg"}`}
    >
      {label}
    </button>
  );

  return (
    <div className="flex gap-4">
      <ProjectIcon project={{ ...project, icon: value }} className="size-16 text-[28px]" />
      <div className="min-w-0 flex-1 space-y-2.5">
        <div className="flex items-center gap-1 rounded-lg border border-line-2 bg-canvas p-0.5 w-fit">
          {tab("monogram", "Letters")}
          {tab("emoji", "Emoji")}
          {tab("image", "Picture")}
        </div>
        {kind === "monogram" && (
          <input
            aria-label="Letters"
            placeholder={monogram(project.name)}
            maxLength={3}
            value={value?.kind === "monogram" ? (value.text ?? "") : ""}
            // The box shows capitals, like the letters made from the name: save what it shows.
            onChange={(e) => set({ kind: "monogram", text: e.target.value.trim().toUpperCase() || undefined, color })}
            className="h-8 w-20 rounded-lg border border-line-2 bg-canvas px-2.5 text-center font-mono text-[12.5px] uppercase outline-none focus:border-accent/60"
          />
        )}
        {kind === "emoji" && (
          <div className="flex flex-wrap gap-1">
            {EMOJI.map((e) => (
              <button
                key={e}
                type="button"
                onClick={() => set({ kind: "emoji", emoji: e, color })}
                className={`grid size-7 place-items-center rounded-md text-[15px] transition-colors hover:bg-fg/[0.06] ${value?.kind === "emoji" && value.emoji === e ? "bg-fg/[0.08] shadow-[0_0_0_1px_var(--line-3)]" : ""}`}
              >
                {e}
              </button>
            ))}
            <input
              aria-label="Any emoji"
              placeholder="any"
              value={value?.kind === "emoji" && !EMOJI.includes(value.emoji) ? value.emoji : ""}
              onChange={(e) => e.target.value.trim() && set({ kind: "emoji", emoji: Array.from(e.target.value.trim()).slice(0, 2).join(""), color })}
              className="h-7 w-14 rounded-md border border-line-2 bg-canvas text-center text-[13px] outline-none focus:border-accent/60"
            />
          </div>
        )}
        {kind === "image" && value?.kind === "image" && (
          <div className="flex gap-2">
            <button type="button" onClick={() => file.current?.click()} className="flex h-7 items-center gap-1.5 rounded-md border border-line-2 bg-raised px-2 text-[12px] text-muted inset-shadow-highlight hover:text-fg">
              <ImageUp className="size-3.5" /> Replace
            </button>
            <button type="button" onClick={() => set({ kind: "monogram", color })} className="flex h-7 items-center gap-1.5 rounded-md px-2 text-[12px] text-muted hover:text-fg">
              <Trash2 className="size-3.5" /> Remove
            </button>
          </div>
        )}
        {kind !== "image" && <ColorPicker value={color} auto={seedColor(project.id || project.name)} onChange={(c) => set({ ...(value ?? { kind: "monogram" }), color: c } as WorkspaceIcon)} />}
        {error && <p className="text-[11.5px] text-danger">{error}</p>}
        <input
          ref={file}
          type="file"
          accept="image/png,image/jpeg,image/webp"
          className="hidden"
          onChange={async (e) => {
            const f = e.target.files?.[0];
            e.target.value = "";
            if (!f) return;
            try {
              set({ kind: "image", url: await shrink(f, 256, ICON_IMAGE_MAX) });
            } catch (err) {
              setError(err instanceof Error ? err.message : String(err));
            }
          }}
        />
      </div>
    </div>
  );
}
