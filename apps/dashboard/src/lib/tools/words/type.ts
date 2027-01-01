/** What a tool's page says under the tool. The page and its Markdown (`../text.ts`) are both made from it. */
export interface Table {
  caption: string;
  head: readonly string[];
  rows: readonly (readonly string[])[];
}
export interface Words {
  h1: string;
  lead: string;
  /** How to read what it shows. */
  read: { title: string; text: readonly string[]; table?: Table };
  mistakes: { title: string; list: readonly { title: string; text: string }[] };
  questions: readonly { q: string; a: string }[];
  /** Where its facts are from, all read on the same day. */
  sources: readonly { name: string; url: string }[];
  /** One line about roll, only where roll does the same job. */
  roll?: { text: string; href: string; link: string };
}
/** The day everybody else's facts were read. */
export const READ = "1 January 2027";
