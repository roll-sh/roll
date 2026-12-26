# The verification train's two tiers (user, 2026-12-18), in one place. Sourced by
# tools/batch-train.sh (the gate) and tools/full-suite.sh (the full suite); the stages are
# tools/verification-train.sh's (TRAIN_STAGES), and every one of them is in a tier.
#
#   gate   what a batch of candidates passes to land: one build of the engine (verify, with the
#          lib's unit tests), clippy, every crate test binary (golden among them) and the full
#          regression suite
#   full   the rest, off the landing path, on origin's head after landings: every crate test
#          binary again with debug assertions and overflow checks (verify-checked), the crash
#          and power cut stages, isolation and pg_dump_tap
TIER_GATE=build,clippy,tests,regress
TIER_FULL=build,checked,crash,power,iso,dump
