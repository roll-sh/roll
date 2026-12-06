/**
 * The part of the previews client the account page carries: a person's own note-mail setting.
 * A bundle keeps a module whole, so this is its own file: `previews-api.ts` loads with the
 * previews pages, and `previewsApi` holds these calls too.
 */

import type { NoteMail } from "./previews-api";
import { call } from "./roll-api";

export const myMail = () => call<{ note_mail: NoteMail }>("GET", "/v1/previews/mail/me");
export const setMyMail = (note_mail: NoteMail) => call<{ note_mail: NoteMail }>("PUT", "/v1/previews/mail/me", { note_mail });
