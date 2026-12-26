import { TEAM_MAIL } from "./team-mail";

/**
 * The company behind roll, as UK law has it shown on a company's websites and letters
 * (SI 2015/17, regulations 24 and 25; SI 2002/2013, regulation 6). The mails' copy is `COMPANY` in
 * `crates/roll-accounts/src/mail.rs`: change both together.
 */
export const COMPANY = {
  name: "Mindroot Ltd",
  number: "16543299",
  registeredIn: "England and Wales",
  office: "71-75 Shelton Street, London, England, WC2H 9JQ",
  /** The Information Commissioner's register of fee payers. */
  ico: "ZB958997",
  /** Shown once there is one: a company registered for VAT has to give its number. */
  vat: null as string | null,
  email: TEAM_MAIL,
};

/** The one line that says it all: the footer's. */
export const COMPANY_LINE = `${COMPANY.name}, registered in ${COMPANY.registeredIn}, company number ${COMPANY.number}. Registered office: ${COMPANY.office}.`;

/** The legal pages, in the order they're listed. */
export const LEGAL = [
  { slug: "terms", title: "Terms of service", short: "Terms", body: "What you and roll agree to when you use it." },
  { slug: "privacy", title: "Privacy policy", short: "Privacy", body: "What roll keeps about you, why, for how long, and your rights. Cookies too." },
  { slug: "data-processing", title: "Data processing terms", short: "Data processing", body: "For the personal data you keep in roll about other people, and who else handles it." },
] as const;

export type LegalSlug = (typeof LEGAL)[number]["slug"];

export const legalHref = (slug: LegalSlug) => `/legal/${slug}`;

/** The page at `/legal` (no slug) or `/legal/<slug>`: its slug, title and description; none if there's no such page. */
export function legalPage(slug?: string): { slug?: LegalSlug; title: string; description: string } | undefined {
  if (!slug) return { title: "Company", description: "The company behind roll, how to reach it, and how to report something or complain." };
  const doc = LEGAL.find((l) => l.slug === slug);
  return doc && { slug: doc.slug, title: doc.title, description: doc.body };
}
