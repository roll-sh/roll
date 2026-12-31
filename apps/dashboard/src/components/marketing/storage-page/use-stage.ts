import { useDrawing } from "@roll/brand";
import { useRef, useState, type RefObject } from "react";
import type { Stage } from "./stage";

/** Runs a scene's canvas: what to ask it, and whether the browser wouldn't draw it. */
export function useStage<S extends Stage>(canvas: RefObject<HTMLCanvasElement | null>, make: (canvas: HTMLCanvasElement) => S, also?: (stage: S) => () => void): { stage: RefObject<S | null>; failed: boolean } {
  const stage = useRef<S>(null);
  const [failed, setFailed] = useState(false);
  useDrawing(
    () => {
      if (!canvas.current) return;
      const s = make(canvas.current);
      stage.current = s;
      const stop = s.start(() => setFailed(true));
      const end = also?.(s);
      return () => {
        stop();
        end?.();
        stage.current = null;
      };
    },
    [],
    () => setFailed(true),
  );
  return { stage, failed };
}
