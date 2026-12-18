/** What a failure says, for a note: an Error's message, or the thing itself as text. */
export const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));
