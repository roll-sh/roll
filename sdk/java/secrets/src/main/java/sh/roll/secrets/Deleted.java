package sh.roll.secrets;

/**
 * What {@link RollSecrets#delete} answers: {@code deleted} is false (and {@code change} null) when
 * the folder had no such key.
 */
public record Deleted(boolean deleted, Change change) { }
