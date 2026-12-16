/**
 * The part of the previews client the account page carries: a person's own previews mail settings
 * (about notes, and about their pushes' failed previews).
 * A bundle keeps a module whole, so this is its own file: `previews-api.ts` loads with the
 * previews pages, and `previewsApi` holds these calls too.
 */

import type { NoteMail } from "./previews-api";
import { call } from "./roll-api";

/** A person's own previews mail: `note_mail`, what of the mail about notes reaches them; `preview_mail`, mail when a preview of their push fails or a note is assigned to them (on unless they turn it off). */
export type MyMail = { note_mail: NoteMail; preview_mail: boolean };

export const myMail = () => call<MyMail>("GET", "/v1/previews/mail/me");
export const setMyMail = (change: Partial<MyMail>) => call<MyMail>("PUT", "/v1/previews/mail/me", change);
