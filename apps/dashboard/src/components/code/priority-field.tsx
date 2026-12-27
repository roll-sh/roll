import { useState } from "react";
import { Select } from "../agents/ui/select";
import { PRIORITIES, PriorityIcon, priorityName } from "./work-marks";

/** An issue's priority where it's shown, a picker for its writers. */
export function PriorityField({ priority, canEdit, onSave }: { priority: number; canEdit: boolean; onSave: (priority: number) => Promise<unknown> }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  if (!canEdit)
    return (
      <span className="flex items-center gap-2 text-[13px]">
        <PriorityIcon priority={priority} /> {priorityName(priority)}
      </span>
    );
  const save = async (p: number) => {
    setBusy(true);
    setError(null);
    try {
      await onSave(p);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <>
      <PrioritySelect value={priority} onChange={(p) => void save(p)} disabled={busy} className="-ml-1.5 h-8 gap-2 text-[13px] text-fg" />
      {error && <p className="mt-1 text-[12px] text-danger">{error}</p>}
    </>
  );
}

export function PrioritySelect({ value, onChange, disabled, className }: { value: number; onChange: (priority: number) => void; disabled?: boolean; className?: string }) {
  return (
    <Select
      label="Priority"
      variant="ghost"
      value={String(value)}
      onChange={(v) => onChange(Number(v))}
      disabled={disabled}
      icon={<PriorityIcon priority={value} />}
      className={className}
      options={PRIORITIES.map((label, p) => ({ value: String(p), label, icon: <PriorityIcon priority={p} /> }))}
    />
  );
}
