package sh.roll.secrets;

import java.util.Map;

/**
 * Where a key's record comes from: {@code kind} {@code own} (set in the folder itself),
 * {@code base} (the environment's base, {@code environment}) or {@code import} (an imported
 * folder: {@code environment} and {@code path}, and {@code project} when another project shares
 * it). Fields that don't apply are null.
 */
public record Source(String kind, String environment, String path, String project) {
    /** The source an answer names, or null when it names none. */
    static Source of(Map<String, Object> o) {
        return o == null ? null : new Source(Json.str(o, "kind"), Json.str(o, "environment"), Json.str(o, "path"), Json.str(o, "project"));
    }
}
