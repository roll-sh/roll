package sh.roll.secrets;

import java.util.Map;

/**
 * A linked key with what it links: the provider's resource {@code kind} ({@code postgres},
 * {@code github}…) and the resource ({@code ref}). Names only, never a value.
 */
public record Linked(String name, String kind, String ref) {
    static Linked of(Map<String, Object> o) {
        return new Linked(Json.str(o, "name"), Json.str(o, "kind"), Json.str(o, "ref"));
    }
}
