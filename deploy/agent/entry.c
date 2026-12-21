/*
 * roll's sandbox entrypoint (deploy/agent/Dockerfile; docs/code/agents.md, "Two users").
 *
 * The container starts as root with its env, which is the tenant's: the owner's provider keys,
 * values copied from roll secrets, and whatever an older roll let in. A dynamically linked
 * program reads that env in its loader before any of its own code runs (LD_PRELOAD, GCONV_PATH,
 * GLIBC_TUNABLES, ...), so nothing dynamic may start as root with it. This is statically linked
 * against musl (no loader; musl reads none of those) and is the first thing the container runs:
 *
 *   - roll's own variables (ROLL_*) stay in the env of what it starts;
 *   - everything else but who and where the process is goes in a memfd (`NAME=value\0` each),
 *     named by ROLL_AGENT_TENANT_FD, which `roll agent up` gives only to what agents run;
 *   - names that make programs load code are dropped (said by name, never value);
 *   - the program it starts (argv[1], an absolute path) gets a fixed PATH, LANG and HOME.
 *
 * The names are agent_proto::SANDBOX_ENV_INJECTION (agent-host's `user` tests read this file and
 * fail when the two lists differ) and agent_host::user's IDENTITY.
 */
#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

extern char **environ;

/* A trailing '*' is a prefix. */
static const char *const INJECTION[] = {
    "LD_*", "DYLD_*", "GCONV_PATH", "GLIBC_TUNABLES", "LOCPATH", "NLSPATH", "HOSTALIASES", "MALLOC_*", "BASH_ENV", "ENV",
    "NODE_OPTIONS", "PERL5OPT", "RUBYOPT", "PYTHONSTARTUP", "JAVA_TOOL_OPTIONS", "_JAVA_OPTIONS",
    NULL,
};

static const char *const IDENTITY[] = {"HOME", "USER", "LOGNAME", "SHELL", "MAIL", "PWD", "OLDPWD", "SHLVL", "_", NULL};

static int named(const char *entry, const char *const *list) {
    size_t n = strcspn(entry, "=");
    for (; *list; list++) {
        size_t l = strlen(*list);
        if (l > 0 && (*list)[l - 1] == '*') {
            if (n >= l - 1 && strncmp(entry, *list, l - 1) == 0) {
                return 1;
            }
        } else if (n == l && strncmp(entry, *list, l) == 0) {
            return 1;
        }
    }
    return 0;
}

static int write_all(int fd, const char *p, size_t n) {
    while (n > 0) {
        ssize_t w = write(fd, p, n);
        if (w < 0) {
            return -1;
        }
        p += w;
        n -= (size_t)w;
    }
    return 0;
}

int main(int argc, char **argv) {
    if (argc < 2 || argv[1][0] != '/') {
        fprintf(stderr, "roll-entry: name the program to start, by its absolute path\n");
        return 2;
    }
    int fd = memfd_create("roll-tenant-env", 0);
    if (fd < 0) {
        perror("roll-entry: memfd_create");
        return 1;
    }
    size_t count = 0;
    for (char **e = environ; *e; e++) {
        count++;
    }
    char **env = calloc(count + 5, sizeof *env);
    if (env == NULL) {
        perror("roll-entry");
        return 1;
    }
    size_t k = 0;
    for (char **e = environ; *e; e++) {
        if (strchr(*e, '=') == NULL) {
            continue;
        }
        if (strncmp(*e, "ROLL_", 5) == 0) {
            if (strncmp(*e, "ROLL_AGENT_TENANT_FD=", 21) != 0) {
                env[k++] = *e;
            }
            continue;
        }
        if (named(*e, INJECTION)) {
            fprintf(stderr, "roll-entry: %.*s is left out of what agents run: it makes programs load code\n", (int)strcspn(*e, "="), *e);
            continue;
        }
        if (named(*e, IDENTITY)) {
            continue;
        }
        if (write_all(fd, *e, strlen(*e) + 1) != 0) {
            perror("roll-entry: handing the env over");
            return 1;
        }
    }
    static char fd_var[64];
    snprintf(fd_var, sizeof fd_var, "ROLL_AGENT_TENANT_FD=%d", fd);
    env[k++] = "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
    env[k++] = "LANG=C.UTF-8";
    env[k++] = "HOME=/root";
    env[k++] = fd_var;
    env[k] = NULL;
    execve(argv[1], argv + 1, env);
    perror("roll-entry: starting the program");
    return 127;
}
