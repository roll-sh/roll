/** The tab is on screen: a poll that runs on an interval reads only then (a hidden tab costs nothing). */
export const shown = () => typeof document === "undefined" || document.visibilityState !== "hidden";
