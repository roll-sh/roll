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
 * Not started as root (a sandbox on roll's machines from before they started this image as root:
 * uid 1000, with no capability, the home disk where the container's HOME says), nothing can drop to
 * `roll`, so the program keeps the container's HOME: /root isn't that user's, and the daemon
 * couldn't start there.
 *
 * Where the env comes in a file instead (Fargate: `fetch` writes `/roll/env`, `export K='v'`
 * lines), ROLL_AGENT_ENV_FILE names it: it's read (a regular file, never through a symlink, at
 * most 1 MiB), removed, and its variables go the same way as the container's. The memfd is
 * sealed (no write, grow, shrink or new seal) before anything reads it.
 *
 * The names are agent_proto::SANDBOX_ENV_INJECTION (agent-host's `user` tests read this file and
 * fail when the two lists differ) and agent_host::user's IDENTITY.
 */
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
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

/* `export K='v'` lines as `sh` writes and reads them (roll-fetch's env_file): a value is
 * single-quoted pieces, `\x` escapes and plain characters up to a newline outside quotes.
 * Appends `K=V` strings to `out` (room for `cap`); the count, or -1 when it isn't that. */
static long parse_env_file(const char *buf, size_t n, char **out, size_t cap) {
    size_t i = 0, k = 0;
    while (i < n) {
        while (i < n && (buf[i] == '\n' || buf[i] == ' ')) {
            i++;
        }
        if (i >= n) {
            break;
        }
        if (n - i >= 7 && strncmp(buf + i, "export ", 7) == 0) {
            i += 7;
        }
        size_t name = i;
        while (i < n && (buf[i] == '_' || (buf[i] >= 'A' && buf[i] <= 'Z') || (buf[i] >= 'a' && buf[i] <= 'z') || (buf[i] >= '0' && buf[i] <= '9'))) {
            i++;
        }
        if (i == name || i >= n || buf[i] != '=' || k >= cap) {
            return -1;
        }
        i++;
        char *entry = malloc((i - name) + (n - i) + 1);
        if (entry == NULL) {
            return -1;
        }
        size_t len = i - name;
        memcpy(entry, buf + name, len);
        while (i < n && buf[i] != '\n') {
            if (buf[i] == '\'') {
                i++;
                while (i < n && buf[i] != '\'') {
                    entry[len++] = buf[i++];
                }
                if (i >= n) {
                    return -1;
                }
                i++;
            } else if (buf[i] == '\\' && i + 1 < n) {
                entry[len++] = buf[i + 1];
                i += 2;
            } else {
                entry[len++] = buf[i++];
            }
        }
        entry[len] = '\0';
        out[k++] = entry;
    }
    return (long)k;
}

/* The env file ROLL_AGENT_ENV_FILE names, read and removed: its `K=V` entries in `out`. */
static long read_env_file(const char *path, char ***out) {
    int fd = open(path, O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK);
    struct stat st;
    if (fd < 0 || fstat(fd, &st) != 0 || !S_ISREG(st.st_mode) || st.st_size > (1 << 20)) {
        return -1;
    }
    char *buf = malloc((size_t)st.st_size + 1);
    size_t n = 0;
    while (buf != NULL && n < (size_t)st.st_size) {
        ssize_t r = read(fd, buf + n, (size_t)st.st_size - n);
        if (r <= 0) {
            break;
        }
        n += (size_t)r;
    }
    close(fd);
    if (buf == NULL || n != (size_t)st.st_size || unlink(path) != 0) {
        return -1;
    }
    /* At most one entry per two bytes ("K=" at least, then a newline). */
    *out = calloc(n / 2 + 1, sizeof **out);
    if (*out == NULL) {
        return -1;
    }
    return parse_env_file(buf, n, *out, n / 2 + 1);
}

int main(int argc, char **argv) {
    if (argc < 2 || argv[1][0] != '/') {
        fprintf(stderr, "roll-entry: name the program to start, by its absolute path\n");
        return 2;
    }
    int fd = memfd_create("roll-tenant-env", MFD_ALLOW_SEALING);
    if (fd < 0) {
        perror("roll-entry: memfd_create");
        return 1;
    }
    char **file = NULL;
    long from_file = 0;
    const char *file_path = getenv("ROLL_AGENT_ENV_FILE");
    if (file_path != NULL) {
        from_file = read_env_file(file_path, &file);
        if (from_file < 0) {
            fprintf(stderr, "roll-entry: %s isn't an env file it can read\n", file_path);
            return 1;
        }
    }
    size_t count = 0;
    for (char **e = environ; *e; e++) {
        count++;
    }
    /* Root's own, or the container's for any other user (above). */
    char *home = "HOME=/root";
    if (geteuid() != 0) {
        for (char **e = environ; *e; e++) {
            if (strncmp(*e, "HOME=/", 6) == 0) {
                home = *e;
            }
        }
    }
    /* The file's variables first, then the container's, one list. */
    char **all = calloc(count + (size_t)from_file + 1, sizeof *all);
    char **env = calloc(count + (size_t)from_file + 5, sizeof *env);
    if (all == NULL || env == NULL) {
        perror("roll-entry");
        return 1;
    }
    size_t m = 0;
    for (long f = 0; f < from_file; f++) {
        all[m++] = file[f];
    }
    for (char **e = environ; *e; e++) {
        all[m++] = *e;
    }
    size_t k = 0;
    for (char **e = all; *e; e++) {
        if (strchr(*e, '=') == NULL) {
            continue;
        }
        if (strncmp(*e, "ROLL_", 5) == 0) {
            if (strncmp(*e, "ROLL_AGENT_TENANT_FD=", 21) != 0 && strncmp(*e, "ROLL_AGENT_ENV_FILE=", 20) != 0) {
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
    /* Nothing changes it from here: what the daemon reads is what was written. */
    if (fcntl(fd, F_ADD_SEALS, F_SEAL_SEAL | F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_WRITE) != 0) {
        perror("roll-entry: sealing the env");
        return 1;
    }
    static char fd_var[64];
    snprintf(fd_var, sizeof fd_var, "ROLL_AGENT_TENANT_FD=%d", fd);
    env[k++] = "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
    env[k++] = "LANG=C.UTF-8";
    env[k++] = home;
    env[k++] = fd_var;
    env[k] = NULL;
    execve(argv[1], argv + 1, env);
    perror("roll-entry: starting the program");
    return 127;
}
