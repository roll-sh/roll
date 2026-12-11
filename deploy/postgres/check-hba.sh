#!/bin/sh
# check-hba.sh <file>...: fails unless every line of each HBA file is an allowed one. Nothing in a
# compute is trusted, and nothing comes from another file:
# - a record's method (its last field without `=`) is peer, scram-sha-256 or reject;
# - its type is local or host*; `include`, `include_if_exists`, `include_dir` and `@file` fail;
# - quotes are removed before the method is read (a quoted "trust" is trust), a comment ends at an
#   unquoted `#`, and a line ending in `\` goes on on the next.
status=0
for f in "$@"; do
  awk -v file="$f" '
    function fail(why) { printf "%s:%d: %s\n", file, start, why > "/dev/stderr"; bad = 1 }
    {
      if (pending == "") { start = FNR; line = $0 } else { line = pending " " $0 }
      out = ""; quoted = 0
      for (i = 1; i <= length(line); i++) {
        c = substr(line, i, 1)
        if (c == "\"") { quoted = !quoted; continue }
        if (c == "#" && !quoted) break
        out = out c
      }
      if (out ~ /\\[ \t]*$/) { sub(/\\[ \t]*$/, "", out); pending = out; next }
      pending = ""
      sub(/^[ \t]+/, "", out); sub(/[ \t]+$/, "", out)
      if (out == "") next
      n = split(out, t, /[ \t]+/)
      if (t[1] ~ /^include/) { fail("an include: " t[1]); next }
      if (t[1] != "local" && t[1] !~ /^host(ssl|nossl|gssenc|nogssenc)?$/) { fail("not a record: " t[1]); next }
      if (n < (t[1] == "local" ? 4 : 5)) { fail("too few fields"); next }
      method = ""
      for (i = 1; i <= n; i++) {
        if (substr(t[i], 1, 1) == "@") fail("a file reference: " t[i])
        if (index(t[i], "=") == 0) method = t[i]
      }
      if (method != "peer" && method != "scram-sha-256" && method != "reject") fail("method " method " (only peer, scram-sha-256, reject)")
    }
    END { if (pending != "") fail("a continuation at the end"); exit bad }
  ' "$f" || status=1
done
exit "$status"
