import { createBrowserHistory } from "@tanstack/react-router";

/** The router and the agents shortcuts share one browser history. The shortcuts
 * subscribe when their chunk loads, so public pages can skip the agents code. */
export const browserHistory = import.meta.env.SSR ? undefined : createBrowserHistory();
