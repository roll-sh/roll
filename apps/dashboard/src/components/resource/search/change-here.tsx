import { useEffect, useRef, type ReactNode } from "react";

/** Settings changed where they stand: the first field has the keyboard, and Escape closes these and not the page. */
export function ChangeHere({ close, children }: { close?: () => void; children: ReactNode }) {
  const at = useRef<HTMLDivElement>(null);
  const opened = !!close;
  useEffect(() => {
    if (opened) at.current?.querySelector<HTMLElement>("input, textarea, button")?.focus();
  }, [opened]);
  return (
    <div
      ref={at}
      className="se-change"
      onKeyDown={(e) => {
        // A list opened in here is drawn elsewhere, and takes its own.
        if (e.key !== "Escape" || e.defaultPrevented || !close || !at.current?.contains(e.target as Node)) return;
        e.preventDefault();
        close();
      }}
    >
      {children}
    </div>
  );
}
