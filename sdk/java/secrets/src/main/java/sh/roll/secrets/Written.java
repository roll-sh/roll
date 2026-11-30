package sh.roll.secrets;

import java.util.List;
import java.util.Map;

/**
 * What {@link RollSecrets#set} answers: the change ({@code null} when the same value was there
 * already), the key's record now (never its value) and any warnings.
 */
public record Written(Change change, Secret secret, List<String> warnings) {
    public Written {
        warnings = List.copyOf(warnings);
    }

    static Written of(Map<String, Object> o) {
        return new Written(Change.of(o, "change"), Secret.of(o, "secret"), Json.strings(o, "warnings"));
    }
}
