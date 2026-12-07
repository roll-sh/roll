package sh.roll.secrets;

import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.stream.Collectors;

/**
 * An environment's values. Dynamic keys hold a short-lived credential that ends with its lease
 * ({@link #leases()}; {@link RollSecrets#renew} keeps it); linked keys come from a link to a
 * resource. Lists the answer didn't carry read as empty. It can't be changed, and
 * {@link #toString()} names keys, never values.
 */
public final class Values {
    private final Map<String, String> values;
    private final List<Problem> problems;
    private final List<String> leases;
    private final Map<String, Long> leaseEnds;
    private final List<String> dynamic;
    private final List<String> linked;
    private final List<Linked> links;
    private final List<String> plain;
    private final List<String> withheld;
    private final List<String> sensitive;
    private final List<Followed> followed;
    private final String digest;

    private Values(Map<String, String> values, Values lists, Map<String, Object> o, String digest) {
        this.values = Collections.unmodifiableMap(new LinkedHashMap<>(values));
        if (lists != null) {
            this.problems = lists.problems;
            this.leases = lists.leases;
            this.leaseEnds = lists.leaseEnds;
            this.dynamic = lists.dynamic;
            this.linked = lists.linked;
            this.links = lists.links;
            this.plain = lists.plain;
            this.withheld = lists.withheld;
            this.sensitive = lists.sensitive;
            this.followed = lists.followed;
        } else {
            this.problems = Json.objects(o, "problems").stream().map(Problem::of).collect(Collectors.toUnmodifiableList());
            this.leases = List.copyOf(Json.strings(o, "leases"));
            Map<String, Long> ends = new LinkedHashMap<>();
            Map<String, Object> rawEnds = Json.obj(o, "lease_ends");
            if (rawEnds != null) {
                rawEnds.forEach((k, x) -> {
                    if (x instanceof Number n) {
                        ends.put(k, n.longValue());
                    }
                });
            }
            this.leaseEnds = Collections.unmodifiableMap(ends);
            this.dynamic = List.copyOf(Json.strings(o, "dynamic"));
            this.linked = List.copyOf(Json.strings(o, "linked"));
            this.links = Json.objects(o, "links").stream().map(Linked::of).collect(Collectors.toUnmodifiableList());
            this.plain = List.copyOf(Json.strings(o, "plain"));
            this.withheld = List.copyOf(Json.strings(o, "withheld"));
            this.sensitive = List.copyOf(Json.strings(o, "sensitive"));
            this.followed = Json.objects(o, "followed").stream().map(Followed::of).collect(Collectors.toUnmodifiableList());
        }
        this.digest = digest == null ? "" : digest;
    }

    /**
     * These values with {@code values} in place of their own, read against {@code digest}: a
     * delta's merge keeps the newest answer's lists (they're the whole folder's).
     */
    Values with(Map<String, String> values, String digest) {
        return new Values(values, this, null, digest);
    }

    /** An answer's values, or {@code plain} in place of its {@code values} (a sealed resolve's, opened). */
    static Values of(Map<String, Object> o, Map<String, Object> plain) {
        Map<String, Object> raw = plain != null ? plain : Json.obj(o, "values");
        Map<String, String> values = new LinkedHashMap<>();
        if (raw != null) {
            raw.forEach((k, v) -> {
                if (v instanceof String) {
                    values.put(k, (String) v);
                }
            });
        }
        return new Values(values, null, o, Json.str(o, "digest"));
    }

    /** Every key's value. */
    public Map<String, String> values() {
        return values;
    }

    /** One key's value, or null when there's none. */
    public String get(String key) {
        return values.get(key);
    }

    /** Keys that didn't resolve. */
    public List<Problem> problems() {
        return problems;
    }

    /** The leases of the dynamic credentials issued for this answer. */
    public List<String> leases() {
        return leases;
    }

    /**
     * When each of {@link #leases()} ends (Unix ms), as the lease list's {@code expires_at}; empty
     * from a server before it.
     */
    public Map<String, Long> leaseEnds() {
        return leaseEnds;
    }

    /** Keys that hold a dynamic credential. */
    public List<String> dynamic() {
        return dynamic;
    }

    /** Keys that come from a link to a resource. */
    public List<String> linked() {
        return linked;
    }

    /** Each linked key with the provider's resource kind and the resource (names only). */
    public List<Linked> links() {
        return links;
    }

    /**
     * Of {@link #linked()}, the keys whose link field isn't a credential (a host, a port): a log
     * may show them. Every other value is a secret.
     */
    public List<String> plain() {
        return plain;
    }

    /** Sensitive keys left out: only roll's runtimes and syncs read them. */
    public List<String> withheld() {
        return withheld;
    }

    /** Sensitive keys included (a runtime's read): never show them. */
    public List<String> sensitive() {
        return sensitive;
    }

    /**
     * Keys left out because they link a resource the environment's preview branched: roll
     * previews sets them from its branch.
     */
    public List<Followed> followed() {
        return followed;
    }

    /**
     * The folder's digest the values were read against, when the read asked for it (a cached or
     * delta read does); {@code ""} otherwise.
     */
    public String digest() {
        return digest;
    }

    @Override
    public String toString() {
        return "Values{keys=" + values.keySet() + ", problems=" + problems + ", leases=" + leases
                + ", dynamic=" + dynamic + ", linked=" + linked + "}";
    }
}
