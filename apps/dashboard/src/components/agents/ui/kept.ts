import { useCallback, useState } from "react";

/**
 * Keeps what a dialog shows while it plays its way out. `value` is what the caller would have
 * mounted it for (`null`, `undefined` or `false`: closed). Mount the dialog while `value` (the kept
 * one) is set, with `open` and `onExited`; `key` changes for each fresh opening, so its state starts
 * over (opened again while it's still leaving, it turns around as it is).
 */
export function useKept<T>(value: T | null | undefined | false): { open: boolean; value: T | null; key: number; onExited: () => void } {
  const open = value !== null && value !== undefined && value !== false;
  const [kept, setKept] = useState<{ value: T | null; key: number; open: boolean }>(() => ({ value: open ? value : null, key: 0, open }));
  if (open && (kept.value !== value || !kept.open)) setKept({ value, key: kept.value === null ? kept.key + 1 : kept.key, open: true });
  else if (!open && kept.open) setKept({ ...kept, open: false });
  const onExited = useCallback(() => setKept((k) => (k.open ? k : { ...k, value: null })), []);
  return { open, value: kept.value, key: kept.key, onExited };
}
