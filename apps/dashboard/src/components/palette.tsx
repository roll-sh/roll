import { HorizonMark } from "@roll/brand";
import { ArrowUp, X } from "lucide-react";
import { useCallback, useEffect, useRef, useState, type RefObject } from "react";
import type { ResourceKind } from "@/lib/workspace-api";
import { useWorkspace } from "@/lib/workspace-store";
import { askButton, askInput, askLine, goOnly, goOrAsk, goToOne } from "./ask-line";
import { sheetCode, ShellDialogSheet as DialogSheet } from "./lazy-dialogs";
import { onDemand, useWarm } from "./on-demand";

/** What was typed before ⌘K's own code was here, and whether Enter was pressed after it. */
export type Typed = { text: string; enter: boolean };

/** ⌘K's contents (bots, places, asking roll): loaded once the page is idle, as ⌘ goes down, or when it opens; not with every dashboard page. */
const PaletteAsk = onDemand(() => import("./palette-ask").then((m) => m.PaletteAsk));
const PALETTE = [PaletteAsk];
const codeHere = () => PaletteAsk.here() && sheetCode.here();
const load = () => Promise.all([PaletteAsk.load(), sheetCode.load()]);
const place = "fixed inset-0 z-[125] flex items-start justify-center overflow-y-auto px-4 pt-[18vh]";

let show: ((from?: HTMLElement, kind?: ResourceKind) => void) | undefined;
/** Opens ⌘K from a button, which has the focus again after it. With `kind` it lists every one of that kind. */
export const openPalette = (from?: HTMLElement, kind?: ResourceKind) => show?.(from, kind);

/** Mounted once, by the app shell. */
export function PaletteHost() {
  const [open, setOpen] = useState(false);
  const [kind, setKind] = useState<ResourceKind>();
  // Its code isn't here: a field of the shell's own stands in its place, and hands over what it was given.
  // The dialog opens once all of it is here: one still waiting for its contents would take the caret out of the field.
  const [early, setEarly] = useState<false | "waits" | "failed" | "over">(false);
  const typed = useRef<Typed>({ text: "", enter: false });
  // What opened it, so closing it gives focus back there (its field takes focus before Base UI
  // notes what had it, which then lands on the page's body).
  const opener = useRef<HTMLElement | null>(null);
  const close = useCallback(() => (setOpen(false), setEarly(false)), []);
  const get = useCallback(() => {
    setEarly("waits");
    load().then(
      () => setEarly((e) => e && "over"),
      () => setEarly((e) => e && "failed"),
    );
  }, []);
  const start = useCallback((from?: HTMLElement, kind?: ResourceKind) => {
    const el = from ?? document.activeElement;
    opener.current = el instanceof HTMLElement && el !== document.body ? el : null;
    typed.current = { text: "", enter: false };
    if (!codeHere()) get();
    setKind(kind);
    setOpen(true);
  }, [get]);
  // Two frames later its dialog is drawn, over where the early field stands.
  const here = useCallback(() => void requestAnimationFrame(() => requestAnimationFrame(() => setEarly(false))), []);
  useWarm(PALETTE, true);
  useEffect(() => {
    show = start;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Meta" || e.key === "Control") return codeHere() || void load().catch(() => {});
      // The agents take ⌘K for their own palette while they're showing (they call preventDefault).
      if (!(e.metaKey || e.ctrlKey) || e.key.toLowerCase() !== "k" || e.defaultPrevented) return;
      e.preventDefault();
      if (open) close();
      else start();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, close, start]);
  return (
    <>
      {early && <EarlyField kind={kind} typed={typed} onClose={close} back={opener} again={early === "failed" ? get : undefined} />}
      {/* A dialog like the others (agents/ui/dialog.tsx): focus stays inside and goes back after,
          Escape and a press outside close it. */}
      <DialogSheet
        open={open && (!early || early === "over")}
        onClose={close}
        label={kind ? goToOne(kind).name : "Ask roll"}
        finalFocus={() => (opener.current?.isConnected ? opener.current : null)}
        viewportClassName={place}
        className="relative w-full max-w-xl"
        // Over the early field, it's there without arriving.
        style={early ? { transition: "none" } : undefined}
      >
        <button onClick={close} aria-label="Close" className="absolute -top-9 right-0 text-subtle hover:text-fg">
          <X className="size-5" />
        </button>
        <PaletteAsk kind={kind} onClose={close} typed={typed} onHere={here} />
      </DialogSheet>
    </>
  );
}

function EarlyField({ kind, typed, onClose, back, again }: { kind?: ResourceKind; typed: RefObject<Typed>; onClose: () => void; back: RefObject<HTMLElement | null>; /** It couldn't be loaded: asks for it once more. */ again?: () => void }) {
  // The same words as the panel's that takes over (palette-ask.tsx).
  const only = useWorkspace().off?.has("repo");
  const says = kind ? goToOne(kind) : only ? goOnly : goOrAsk;
  const shut = () => {
    onClose();
    if (back.current?.isConnected) back.current.focus({ preventScroll: true });
  };
  return (
    <div className={place} onPointerDown={(e) => e.target === e.currentTarget && shut()}>
      <div className="w-full max-w-xl">
        <form
          className={askLine}
          onSubmit={(e) => {
            e.preventDefault();
            typed.current.enter = true;
            again?.();
          }}
        >
          <HorizonMark state="idle" size={28} interactive={false} />
          <input
            autoFocus
            aria-label={says.name}
            aria-busy={!again}
            autoComplete="off"
            placeholder={says.hint}
            onChange={(e) => (typed.current = { text: e.target.value, enter: false })}
            onKeyDown={(e) => {
              if (e.key !== "Escape") return;
              e.preventDefault();
              e.stopPropagation();
              shut();
            }}
            className={askInput}
          />
          <span aria-hidden className={`${askButton} opacity-25`}>
            <ArrowUp className="size-4" strokeWidth={2.5} />
          </span>
        </form>
        {again && (
          <p role="alert" className="mt-3 px-3 text-[12.5px] text-danger">
            The rest of this couldn’t be loaded. Enter tries again.
          </p>
        )}
      </div>
    </div>
  );
}
