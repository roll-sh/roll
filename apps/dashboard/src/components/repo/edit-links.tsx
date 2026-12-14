import { FilePlus, Pencil } from "lucide-react";
import { Link } from "@/components/link";
import { canChange, useViewer } from "@/lib/viewer";
import { editHref } from "./paths";

/** Edit this file (`path`) or add one to this folder (`created`), for whoever can change the repo. */
export function EditLink({ repo, rev, path, created = false, className }: { repo: string; rev: string; path: string; created?: boolean; className: string }) {
  const viewer = useViewer();
  if (!canChange(viewer, { owner: repo.split("/")[0] })) return null;
  const label = created ? "Add a file here" : "Edit this file";
  return (
    <Link href={editHref(repo, rev, path, created)} aria-label={label} title={label} className={className}>
      {created ? <FilePlus className="size-3.5" /> : <Pencil className="size-3.5" />}
      <span className="max-sm:hidden">{created ? "Add file" : "Edit"}</span>
    </Link>
  );
}
