import { useEffect, useRef, useState } from "react";

/**
 * For a menu or a popover that's only mounted to be opened (its code comes with the first press): it's closed for
 * the first frame, so it comes in as any other does, and `onClose`, which takes it away, waits until it has gone.
 */
export function useOpening(onClose: () => void) {
  const [open, onOpenChange] = useState(false);
  const opened = useRef(false);
  useEffect(() => {
    opened.current = true;
    onOpenChange(true);
  }, []);
  return { open, onOpenChange, onOpenChangeComplete: (o: boolean) => void (!o && opened.current && onClose()) };
}
