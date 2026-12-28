# Use roll's sandboxes

A sandbox is a Linux machine of its own on roll: run commands on it, install what you like, break
it, delete it. Use one instead of the user's computer for a long build, a big test run, a heavy
install, or code you don't trust. Quick reads, edits, formatting and a single small test stay
where you are.

It costs money while it's awake, so leave none behind: **delete every sandbox you made as soon as
its work is done.** One you forget goes to sleep by itself and is deleted after 3 days, but that's
the safety net, not the plan. If it has work that isn't pushed by then, it stays and the user is told,
so push what's worth keeping.

## Pick the kind

| The work | Use |
| --- | --- |
| One command on the folder you're in | `roll sandbox run`: it makes a sandbox, runs, brings results back, deletes it |
| Several commands in one sitting | `--temporary` (or `temporary` in the tool): deleted after 30 idle minutes |
| A task you'll come back to, later or tomorrow | one sandbox, used for the whole task, deleted at the end. Idle, it sleeps and keeps what's installed |
| Something the user asked to keep | `--keep` (or `keep` in the tool). Never on your own idea |

Use one sandbox for one task, not one for each command. Before making one, look for yours:
`roll sandbox ls`, or `agents_list_sandboxes`. Don't use or delete one you didn't make unless the
user says so.

## From a terminal

```sh
# Once. The exit code is the command's.
roll sandbox run --get dist -- npm run build
roll sandbox run --env NPM_TOKEN --timeout 20m -- 'npm ci && npm test'

# Again and again on the same one: what's installed stays.
roll sandbox create checkout-tests --temporary
roll sandbox run --in checkout-tests -- 'npm ci && npm test'
roll sandbox exec checkout-tests -- 'tail -50 ~/app/test.log'
roll sandbox rm checkout-tests
```

- `run` sends the folder without `.git`, `.env` files and what `.gitignore` or `.rollignore` leaves
  out. Bring back only what you need with `--get`: a report, a `dist`, not `node_modules`.
- Pass a secret by name (`--env NPM_TOKEN`), so its value is never on a command line.
- `roll sandbox sizes` has the sizes and prices. Start with the default.
- If `roll` doesn't know `sandbox`, update it: `curl -fsSL https://roll.sh/install.sh | sh`.

## With tools

1. `agents_list_sandboxes`: the sizes, prices, and the sandboxes there are.
2. `agents_create_sandbox` with a size and a name that says what it's for, and
   `temporary: true` unless you'll come back to it later.
3. `agents_run_sandbox_command`. A command that takes longer than the call goes on: follow it with
   `agents_read_sandbox_run`. Never start it a second time to see how it's going.
4. `agents_delete_sandbox` when you're done, whether or not it worked.

Get code there by cloning it on the sandbox. If the user's changes aren't pushed, use
`roll sandbox run`, which sends the folder as it is.

## When a command fails

- **137**: it was killed, most often out of memory. Use a larger size, or fewer jobs at once.
- **124**: it ran past its time limit. Give it a longer one only if it was getting somewhere.
- **"Update it"**: the sandbox is older than its commands. `roll sandbox update <name>` or
  `agents_update_sandbox` keeps its files and ends what runs on it. Do that to your own, and ask
  about one that isn't yours.
- **Still waking up**: ask again in a moment. It goes on starting by itself.
- After `roll sandbox run` fails, the sandbox is kept asleep for an hour. Look inside with
  `roll sandbox exec <name> -- <command>`, then delete it.
- A test that fails there may fail without your change too. Compare before you blame it.

## Before you finish

- Push or bring back everything worth keeping: deleting a sandbox deletes its files.
- Delete your sandboxes, then check with `roll sandbox ls` or `agents_list_sandboxes`.
- If you leave one on purpose, tell the user its name, why, and how to delete it.
