package sh.roll.secrets;

import java.util.List;
import java.util.Map;

/**
 * A key's record after a write, never its value: its version, comment, tags and the value's
 * fingerprint ({@code fp}). Times are Unix milliseconds; {@code expiresAt} is null when it doesn't
 * expire.
 */
public record Secret(String id, String key, String path, String type, long version, String comment, List<String> tags,
                     String fp, long updatedAt, String updatedBy, Long expiresAt) {
    public Secret {
        tags = List.copyOf(tags);
    }

    /** The record in an answer's {@code field}, or null when there's none. */
    static Secret of(Map<String, Object> o, String field) {
        Map<String, Object> s = Json.obj(o, field);
        if (s == null) {
            return null;
        }
        return new Secret(Json.str(s, "id"), Json.str(s, "key"), Json.str(s, "path"), Json.str(s, "type"), Json.num(s, "version"),
                Json.str(s, "comment"), Json.strings(s, "tags"), Json.str(s, "fp"), Json.num(s, "updated_at"),
                Json.str(s, "updated_by"), Json.optNum(s, "expires_at"));
    }
}
