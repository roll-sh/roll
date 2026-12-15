import { FilePlus, Pencil, Trash2, Upload } from "lucide-react";
import { Link } from "@/components/link";
import { canChange, useViewer } from "@/lib/viewer";
import { editHref } from "./paths";

type Mode = "edit" | "new" | "delete" | "upload";
const COPY: Record<Mode, [label: string, word: string]> = {
  edit: ["Edit this file", "Edit"],
  delete: ["Delete this file", "Delete"],
  new: ["Add a file here", "Add file"],
  upload: ["Upload files here", "Upload"],
};

/** Edit or delete this file (`path`), or add or upload files to this folder, for whoever can change the repo. */
export function EditLink({ repo, rev, path, mode = "edit", className }: { repo: string; rev: string; path: string; mode?: Mode; className: string }) {
  const viewer = useViewer();
  if (!canChange(viewer, { owner: repo.split("/")[0] })) return null;
  const [label, word] = COPY[mode];
  const Icon = mode === "new" ? FilePlus : mode === "upload" ? Upload : mode === "delete" ? Trash2 : Pencil;
  return (
    <Link href={editHref(repo, rev, path, mode)} aria-label={label} title={label} className={className}>
      <Icon className="size-3.5" strokeWidth={1.5} />
      <span className="max-sm:hidden">{word}</span>
    </Link>
  );
}
