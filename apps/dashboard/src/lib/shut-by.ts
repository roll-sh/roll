import { useRef } from "react";

/**
 * For a button whose menu isn't rendered with it. A press on the button while its menu is open closes the menu,
 * and the click that ends the same press would open it again.
 */
export function useShutBy() {
  const shut = useRef<{ button: Element; at: number }>(undefined);
  return {
    /** The menu of this button closed, by this event. Whether that was a press on the button. */
    closed(e: Event | undefined, button: Element | undefined) {
      const { clientX: x, clientY: y } = (e ?? {}) as Partial<PointerEvent>;
      const r = button?.getBoundingClientRect();
      const on = r && x !== undefined && y !== undefined && x >= r.left && x <= r.right && y >= r.top && y <= r.bottom;
      shut.current = on ? { button: button!, at: performance.now() } : undefined;
      // A menu that covers the button takes that click too: the next press is a new one.
      if (on) window.addEventListener("pointerdown", () => (shut.current = undefined), { once: true, capture: true });
      return !!on;
    },
    /** This button's click only ends the press that closed its menu. */
    by(button: Element) {
      const was = shut.current;
      shut.current = undefined;
      return was?.button === button && performance.now() - was.at < 1500;
    },
  };
}
