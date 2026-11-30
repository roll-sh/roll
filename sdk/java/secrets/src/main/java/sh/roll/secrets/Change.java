package sh.roll.secrets;

import java.util.Map;

/**
 * One change to an environment: its number in the project ({@code seq}), its folder, message,
 * who made it and when (Unix milliseconds), how many keys it touched and its kind ({@code write},
 * {@code rollback}, {@code promote}…).
 */
public record Change(long seq, String environment, String path, String message, String by, long at, int keys, String kind) {
    /** The change in an answer's {@code field}, or null when there's none. */
    static Change of(Map<String, Object> o, String field) {
        Map<String, Object> c = Json.obj(o, field);
        if (c == null) {
            return null;
        }
        return new Change(Json.num(c, "seq"), Json.str(c, "environment"), Json.str(c, "path"), Json.str(c, "message"),
                Json.str(c, "by"), Json.num(c, "at"), (int) Json.num(c, "keys"), Json.str(c, "kind"));
    }
}
