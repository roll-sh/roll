import { useEffect, useRef, useState } from "react";
import { copyPlain } from "@/lib/clipboard";
import type { SetupLine } from "./nav";

/** Copies one of the Developers menu's lines, the one for the visitor's own system (`osMark`), and says so for a while. */
export function useCopyLine(line: SetupLine) {
  const [copied, setCopied] = useState(false);
  const back = useRef<ReturnType<typeof setTimeout>>(undefined);
  useEffect(() => () => clearTimeout(back.current), []);
  const copy = () => {
    const text = line.win && document.documentElement.dataset.os === "win" ? line.win : line.text;
    void copyPlain(text).then(() => {
      setCopied(true);
      clearTimeout(back.current);
      back.current = setTimeout(() => setCopied(false), 2400);
    }, () => {});
  };
  return { copied, copy };
}
