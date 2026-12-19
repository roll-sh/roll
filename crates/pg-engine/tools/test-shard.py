#!/usr/bin/env python3
"""The tests of one shard of a test binary run as several processes (tools/verification-train.sh).

    <binary> --list | python3 -I tools/test-shard.py <binary's name> <i> <n> [<weights file>]

prints the names of shard <i> (1..<n>), one a line. Every process of the binary computes the same
split from the same list: the tests, heaviest first (tools/test-weights.tsv: "<binary>\t<test>\t
<seconds>", measured; a test without a line weighs the median of the binary's known ones, or 1),
each to the shard that is lightest so far (the lower-numbered one on a tie). Every listed test is
in exactly one shard, whatever the weights file says; an ignored test stays ignored where it is.
"""
import statistics
import sys


def split(tests, weights, n):
    known = [weights[t] for t in tests if t in weights]
    default = statistics.median(known) if known else 1.0
    shards = [[] for _ in range(n)]
    load = [0.0] * n
    for t in sorted(tests, key=lambda t: (-weights.get(t, default), t)):
        i = min(range(n), key=lambda i: (load[i], i))
        shards[i].append(t)
        load[i] += weights.get(t, default)
    return shards, load


def main():
    name, i, n = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
    weights = {}
    if len(sys.argv) > 4:
        try:
            for line in open(sys.argv[4]):
                f = line.rstrip('\n').split('\t')
                if len(f) == 3 and f[0] == name:
                    weights[f[1]] = float(f[2])
        except (OSError, ValueError):
            weights = {}
    tests = [l[:-len(': test')] for l in sys.stdin.read().splitlines() if l.endswith(': test')]
    shards, _ = split(tests, weights, n)
    print('\n'.join(sorted(shards[i - 1])))


if __name__ == '__main__':
    main()
