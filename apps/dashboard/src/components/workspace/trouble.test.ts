import { expect, it } from "vitest";
import { ApiError, Unreachable } from "@/lib/roll-api";
import { inWords } from "@/lib/error-text";
import { trouble } from "./trouble";

const or = "roll couldn't make it just now.";
it.each([
  // The server's own sentence, as one.
  [new ApiError("no free hostname for this environment", 409), { says: "No free hostname for this environment." }],
  [new ApiError("source.image: ghcr.io isn't a public registry", 400), { says: "ghcr.io isn't a public registry." }],
  [new ApiError("Revealing secrets in production needs another person's approval first: ask for it (POST /v1/secrets/projects/shop/environments/production/reveal-requests)", 403, "reveal_approval_required"), { says: "Revealing secrets in production needs another person's approval first: ask for it (POST /v1/secrets/projects/shop/environments/production/reveal-requests)." }],
  [new Error("Not confirmed: nothing changed."), { says: "You didn't confirm it's you, so nothing changed." }],
  [new Unreachable(), { says: new Unreachable().message }],
  // What tells a person nothing.
  [new ApiError("not_found", 404), { says: or, exact: "404 not_found" }],
  [new ApiError("no route for GET /v1/apps/services/svc_1", 404), { says: or, exact: "404 no route for GET /v1/apps/services/svc_1" }],
  [new ApiError("502 Bad Gateway", 502), { says: or, exact: "502 Bad Gateway" }],
  [new ApiError("internal error (ref k3v9)", 500), { says: or, exact: "500 internal error (ref k3v9)" }],
  [new ApiError("<html><body>nginx</body></html>", 400), { says: or, exact: "400 <html><body>nginx</body></html>" }],
  [new TypeError("Cannot read properties of undefined"), { says: or }],
  [new ApiError("forbidden", 403, "forbidden"), { says: "Your role here doesn't allow that.", exact: "403 forbidden" }],
  // No sign-in out of an address, folded or not.
  [new Error("roll couldn't get it.", { cause: "fetching https://ana:hunter2@git.example.com/a/b: HTTP 404" }), { says: "roll couldn't get it.", exact: "fetching https://git.example.com/a/b: HTTP 404" }],
])("says %s as a sentence", (e, says) => expect(trouble(e, or)).toEqual(says));

// A note has no fold: it says it in words, and keeps the number roll finds it by.
it.each([
  ["internal error (ref k3v9x2mm)", "something went wrong on roll's side (ref k3v9x2mm)"],
  ["not_found", "roll couldn't find it"],
  ["another one has that name", "another one has that name"],
])("says %s in a note", (text, says) => expect(inWords(text)).toBe(says));
