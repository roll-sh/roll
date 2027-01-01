import { Check, Copy } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { copyPlain } from "@/lib/clipboard";
import { FOCUS } from "../nav-panels";

export const DOCS_ACTION = `inline-flex h-8 items-center gap-1.5 rounded-md border border-line px-2.5 text-[12.5px] text-muted transition-colors duration-150 hover:border-line-2 hover:text-fg ${FOCUS}`;

/** Copies a text, asked for when it's pressed, and says so for a moment. */
export function CopyButton({ text, label, done }: { text: () => string | Promise<string>; label: string; done: string }) {
  const [state, setState] = useState<"" | "done" | "failed">("");
  const back = useRef<ReturnType<typeof setTimeout>>(undefined);
  useEffect(() => () => clearTimeout(back.current), []);
  const say = (s: "done" | "failed") => {
    setState(s);
    clearTimeout(back.current);
    back.current = setTimeout(() => setState(""), 2000);
  };
  const Icon = state === "done" ? Check : Copy;
  return (
    <button
      type="button"
      className={DOCS_ACTION}
      onClick={() =>
        void Promise.resolve()
          .then(text)
          .then((t) => copyPlain(t))
          .then(() => say("done"), () => say("failed"))
      }
    >
      <Icon className={`size-3.5 ${state === "done" ? "text-ok" : ""}`} strokeWidth={1.5} />
      <span aria-live="polite">{state === "done" ? done : state === "failed" ? "Couldn't copy" : label}</span>
    </button>
  );
}
