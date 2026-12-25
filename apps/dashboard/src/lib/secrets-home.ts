/**
 * The part of roll secrets' client Home carries: the environments that were deleted, with recovering one. A bundle keeps a module whole, so this is its own file:
 * `secrets-api.ts`, the rest of the client, loads with the secrets pages. Same call layer
 * (secrets-call.ts), same answers.
 */

import type { DeletedProject, Recovered, RecoveredEnvironment } from "@roll/secrets/types";
import { req } from "./secrets-call";

const enc = encodeURIComponent;

/** Deleted environments (and projects) in their recovery window that the caller may recover, soonest purged first. */
export const deletedProjects = () => req<DeletedProject[]>("GET", "/v1/secrets/deleted");
/** Brings a deleted project back within its window, with its canvas and people: 409 `name_taken` when its owner has another one of that name now, 410 once it was purged. A server with `/v1/workspace/deleted` has a way for every project (`workspaceApi.restore`). */
export const recoverProject = (project: string) => req<Recovered>("POST", `/v1/secrets/projects/${enc(project)}/recover`);
/** Brings a deleted environment back within its window (`admin` there): 404 once it was purged. */
export const recoverEnvironment = (project: string, env: string) => req<RecoveredEnvironment>("POST", `/v1/secrets/projects/${enc(project)}/environments/${enc(env)}/recover`);
