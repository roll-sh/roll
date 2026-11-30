package sh.roll.secrets;

import java.util.Map;

/**
 * A key left out because it links a resource the environment's preview branched: the provider's
 * {@code kind}, the {@code parent} resource and the link's {@code field}. roll previews sets it
 * from its branch.
 */
public record Followed(String name, String kind, String parent, String field) {
    static Followed of(Map<String, Object> o) {
        return new Followed(Json.str(o, "name"), Json.str(o, "kind"), Json.str(o, "parent"), Json.str(o, "field"));
    }
}
