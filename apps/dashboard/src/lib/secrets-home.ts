/**
 * The part of roll secrets' client Home carries: findings across projects and recently deleted
 * projects, with recovering one. A bundle keeps a module whole, so this is its own file:
 * `secrets-api.ts`, the rest of the client, loads with the secrets pages. Same call layer
 * (secrets-call.ts), same answers.
 */

import type { DeletedProject, ProjectFindings, Recovered, RecoveredEnvironment } from "@roll/secrets/types";
import { req } from "./secrets-call";

const enc = encodeURIComponent;

/** Every project's findings the caller may read, projects with none left out. */
export const allFindings = () => req<ProjectFindings[]>("GET", "/v1/secrets/findings");
/** Deleted projects in their recovery window that the caller may recover, soonest purged first. */
export const deletedProjects = () => req<DeletedProject[]>("GET", "/v1/secrets/deleted");
/** Brings a deleted project back (its workspace project and canvas too): 410 `gone` once its window ended, 409 `name_taken` if another project has its name now. */
export const recoverProject = (project: string) => req<Recovered>("POST", `/v1/secrets/projects/${enc(project)}/recover`);
/** Brings a deleted environment back within its window (`admin` there): 404 once it was purged. */
export const recoverEnvironment = (project: string, env: string) => req<RecoveredEnvironment>("POST", `/v1/secrets/projects/${enc(project)}/environments/${enc(env)}/recover`);
