import { useSyncExternalStore } from "react";
import { drawnSignedIn } from "./public-pages";
import { hintIn } from "./signed-in-hint";

const noop = () => () => {};

/**
 * Whether this browser says it's signed in (lib/signed-in-hint.ts), for what a public page offers:
 * the request's hint on the server and while hydrating, then the cookie. It asks the API nothing.
 */
export const useSignedInHere = () => useSyncExternalStore(noop, () => hintIn(document.cookie), drawnSignedIn);
