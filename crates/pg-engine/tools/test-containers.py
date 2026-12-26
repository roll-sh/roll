"""No tool gives a container the host's processes or full privileges: tools/bench/eperf says what that did.

    python3 crates/pg-engine/tools/test-containers.py
"""
from pathlib import Path
import re
import unittest

TOOLS = Path(__file__).resolve().parent
# `--pid=host`, `--pid host`, `--pid "host"`, `["--pid", "host"]`, `--privileged`; compose's `pid: host`, `privileged: true`.
BANNED = re.compile(r'''--pid[=\s"',]+host\b|--privileged\b|^\s*pid:\s*["']?host\b|^\s*privileged:\s*["']?(true|yes|on)\b''', re.M)


def uses(text):
    """The banned uses in a file's text, not in its comments; a command goes on over `\\` at a line's end."""
    code = '\n'.join(line for line in text.splitlines() if not line.lstrip().startswith('#'))
    return [m.group(0).strip() for m in BANNED.finditer(re.sub(r'\\\n\s*', ' ', code))]


class ContainerTests(unittest.TestCase):
    def test_no_tool_takes_the_hosts_processes_or_privileges(self):
        found = {}
        for path in sorted(TOOLS.rglob('*')):
            if not path.is_file() or path == Path(__file__).resolve() or '__pycache__' in path.parts:
                continue
            hits = uses(path.read_bytes().decode(errors='replace'))
            if hits:
                found[str(path.relative_to(TOOLS))] = hits
        self.assertEqual(found, {})

    def test_the_check_sees_every_spelling(self):
        for text in ('docker run --pid=host x', 'docker run --pid host x', 'docker run --pid \\\n    host x',
                     "['docker', 'run', '--pid', 'host']", 'docker run -d --privileged x', 'docker run --privileged=true x',
                     'services:\n  a:\n    pid: "host"\n', '    privileged: true\n'):
            self.assertTrue(uses(text), text)
        for text in ('docker run --pid=container:srv x', 'docker run --network host x', '# never --pid=host or --privileged',
                     'unprivileged', 'pid=$(cat hostpid)'):
            self.assertEqual(uses(text), [], text)


if __name__ == '__main__':
    unittest.main()
