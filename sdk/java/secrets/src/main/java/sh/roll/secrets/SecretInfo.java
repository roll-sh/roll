package sh.roll.secrets;

import java.util.List;
import java.util.Map;

/**
 * One key's record as a folder sees it, never its value: where it's set ({@link Source}), its
 * version, comment and tags, and {@code linkKind}, the kind of the link its value comes from
 * ({@code postgres}, {@code github}…; null for a value stored in roll; never the rest of the
 * link). Times are Unix milliseconds; {@code expiresAt} is null when it doesn't expire.
 */
public record SecretInfo(String key, String path, String type, long version, String comment, List<String> tags, Source source,
                         long updatedAt, String updatedBy, Long expiresAt, String linkKind) {
    public SecretInfo {
        tags = List.copyOf(tags);
    }

    static SecretInfo of(Map<String, Object> o) {
        Map<String, Object> link = Json.obj(o, "link");
        return new SecretInfo(Json.str(o, "key"), Json.str(o, "path"), Json.str(o, "type"), Json.num(o, "version"), Json.str(o, "comment"),
                Json.strings(o, "tags"), Source.of(Json.obj(o, "source")), Json.num(o, "updated_at"), Json.str(o, "updated_by"),
                Json.optNum(o, "expires_at"), link == null ? null : Json.str(link, "kind"));
    }
}
