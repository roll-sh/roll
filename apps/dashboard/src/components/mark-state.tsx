import { HorizonMark, RollLogo, type MarkState } from "@roll/brand";
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ComponentProps, type ReactNode } from "react";

interface MarkActions {
  setState: (state: MarkState) => void;
  /** Play a sequence of states, e.g. deploying → success → idle. Cancels any running sequence. */
  play: (steps: [MarkState, number][], then?: MarkState) => void;
  /** Something is loading (a page, its data): the marks think while any hold is open and nothing
   *  else is playing. Returns the release. */
  hold: () => () => void;
}

// Two contexts: what the marks show, and the stable ways to change it. Starting or ending a load
// (`useMarkBusy`) or playing a sequence never re-renders the components that only do that, and a
// state change re-renders only what shows it (`MarkLogo`, `MarkHorizon`), not the shell around it.
const StateCtx = createContext<MarkState | null>(null);
const ActionsCtx = createContext<MarkActions | null>(null);

/** One shared logo state, so a deploy, an AI question or a page loading anywhere animates every mark. */
export function MarkStateProvider({ children }: { children: ReactNode }) {
  const [raw, setRaw] = useState<MarkState>("idle");
  const [holds, setHolds] = useState(0);
  const timers = useRef<ReturnType<typeof setTimeout>[]>([]);

  const cancel = useCallback(() => {
    timers.current.forEach(clearTimeout);
    timers.current = [];
  }, []);

  const setState = useCallback(
    (s: MarkState) => {
      cancel();
      setRaw(s);
    },
    [cancel],
  );

  const play = useCallback(
    (steps: [MarkState, number][], then: MarkState = "idle") => {
      cancel();
      let at = 0;
      for (const [s, ms] of steps) {
        timers.current.push(setTimeout(() => setRaw(s), at));
        at += ms;
      }
      timers.current.push(setTimeout(() => setRaw(then), at));
    },
    [cancel],
  );

  const hold = useCallback(() => {
    setHolds((n) => n + 1);
    let released = false;
    return () => {
      if (released) return;
      released = true;
      setHolds((n) => n - 1);
    };
  }, []);

  useEffect(() => cancel, [cancel]);

  // A deploy or an answer playing wins over loading; loading only fills the idle mark.
  const state: MarkState = raw === "idle" && holds > 0 ? "thinking" : raw;
  const actions = useMemo(() => ({ setState, play, hold }), [setState, play, hold]);
  return (
    <ActionsCtx.Provider value={actions}>
      <StateCtx.Provider value={state}>{children}</StateCtx.Provider>
    </ActionsCtx.Provider>
  );
}

export function useMarkState() {
  const state = useContext(StateCtx);
  const actions = useContext(ActionsCtx);
  if (!actions || state === null) throw new Error("useMarkState must be used inside <MarkStateProvider>");
  return useMemo(() => ({ state, ...actions }), [state, actions]);
}

/** Only the ways to change the marks (`setState`, `play`, `hold`): a component that drives them but
 *  doesn't show them never re-renders when they change. */
export function useMarkActions() {
  const actions = useContext(ActionsCtx);
  if (!actions) throw new Error("useMarkActions must be used inside <MarkStateProvider>");
  return actions;
}

/** The shared state for a mark that only shows it (idle outside a provider, as in tests). */
export function useMarkStateValue() {
  return useContext(StateCtx) ?? "idle";
}

/** The logo in the shared state: the one component a state change re-renders where it sits. */
export function MarkLogo(props: Omit<ComponentProps<typeof RollLogo>, "state">) {
  return <RollLogo {...props} state={useMarkStateValue()} />;
}

/** The Horizon mark in the shared state (see `MarkLogo`). */
export function MarkHorizon(props: Omit<ComponentProps<typeof HorizonMark>, "state">) {
  return <HorizonMark {...props} state={useMarkStateValue()} />;
}

/**
 * The marks think while `active` stays true for longer than `after` ms (so a fast load never makes
 * the logo twitch). A no-op outside a provider.
 */
export function useMarkBusy(active: boolean, after = 200) {
  const hold = useContext(ActionsCtx)?.hold;
  useEffect(() => {
    if (!active || !hold) return;
    let release: (() => void) | undefined;
    const t = setTimeout(() => (release = hold()), after);
    return () => {
      clearTimeout(t);
      release?.();
    };
  }, [active, after, hold]);
}
