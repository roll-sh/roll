/**
 * The key typed is `letter`: by what it types, or, where the layout types no Latin letter (Cyrillic,
 * Greek), by where it sits (`code`). Not by place on a Latin layout: Dvorak's F types `u`.
 */
export function isLetter(e: Pick<KeyboardEvent, "key" | "code">, letter: string): boolean {
  const k = e.key.toLowerCase();
  return k === letter || (!/^[a-z]$/.test(k) && e.code === `Key${letter.toUpperCase()}`);
}
