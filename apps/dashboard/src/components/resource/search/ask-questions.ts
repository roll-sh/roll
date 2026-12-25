import type { SourceFields } from "@/lib/search-chat";

/** Stands where the thing somebody asks about goes. */
export const GAP = "…";

/** What a field with such a name can answer, the most telling first. A field nobody reads aloud has none. */
const ABOUT: readonly (readonly [RegExp, readonly string[]])[] = [
  [/^(material|materials|fabric|composition)$/, ["What is … made of?"]],
  [/^(ingredient|ingredients|allergens)$/, ["What is in …?"]],
  [/^(care|care_instructions|maintenance)$/, ["How do I look after …?"]],
  [/^(return|returns|return_policy|refund|refunds)$/, ["How do I send … back?"]],
  [/^(shipping|delivery)$/, ["How is … delivered?"]],
  [/^(warranty|guarantee)$/, ["What does the warranty of … cover?"]],
  [/^(requirements|prerequisites)$/, ["What do I need for …?"]],
  [/^(author|authors|writer|byline)$/, ["Who wrote about …?"]],
  [/^(solution|resolution|fix|workaround)$/, ["How was … solved?"]],
  [/^(cause|causes|root_cause)$/, ["What causes …?"]],
  [/^(symptom|symptoms)$/, ["What does it mean when …?"]],
  [/^(review|reviews|feedback|comment|comments)$/, ["What do people say about …?"]],
  [/^(answer|answers|question|questions|steps|instructions|how_to)$/, ["How do I …?", "What happens if …?", "Where do I find …?"]],
  [/^(body|content|article|text|passage)$/, ["What is …?", "How do I …?", "What happens if …?"]],
  [/^(description|details|features|overview|about)$/, ["Which one is good for …?", "What is … for?", "Is there one with …?"]],
  [/^(summary|abstract|synopsis|plot)$/, ["What is … about?", "Which one is about …?"]],
];

/** Questions an index can answer, from the names of the fields the model reads. Fewer than three say little, so none then. */
export function startsOf({ title, text }: SourceFields): string[] {
  const names = [title, ...text].flatMap((f) => (f ? [f.split(".").at(-1)!.replace(/([a-z])([A-Z])/g, "$1_$2").toLowerCase()] : []));
  const has = ABOUT.filter(([is]) => names.some((n) => is.test(n))).map(([, asks]) => asks);
  // One of each field first, then the second ones: four on one subject would hide what else is in it.
  const all = [0, 1, 2].flatMap((i) => has.flatMap((asks) => asks[i] ?? []));
  const said = [...new Set(all)];
  return said.length < 3 ? [] : said.slice(0, 4);
}
