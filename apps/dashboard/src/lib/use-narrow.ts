import { useEffect, useState } from "react";

/** A phone's width (under 640 px): the canvas is a list there, and a sheet covers the page. */
const NARROW = "(max-width: 639px)";

export function useNarrow() {
  const [narrow, setNarrow] = useState(false);
  useEffect(() => {
    const m = window.matchMedia(NARROW);
    setNarrow(m.matches);
    const on = () => setNarrow(m.matches);
    m.addEventListener("change", on);
    return () => m.removeEventListener("change", on);
  }, []);
  return narrow;
}
