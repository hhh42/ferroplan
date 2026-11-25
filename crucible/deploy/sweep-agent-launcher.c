// The LaunchAgent's executable: run sweep-agent.sh under bash and stay its
// parent until it exits.
//
// WHY A COMPILED LAUNCHER. macOS privacy (TCC) blocks a LaunchAgent from the
// USB volume the repo lives on: on 2026-11-17 every restart after a reboot
// died at once with "Operation not permitted" writing the sweep log, and the
// agent gave up. TCC charges a launchd job's file access to the job's own
// executable, and the plist's executable was /bin/bash -- granting it Full
// Disk Access would grant every bash script on the box. This binary is the
// one thing to add under System Settings > Privacy & Security > Full Disk
// Access. It must FORK, not exec: after an exec the job's code is bash again
// and the grant no longer applies; the children of a granted process inherit
// it.
//
// BUILD + INSTALL (re-grant after a rebuild; an ad-hoc signature is per build):
//     cc -O2 -o ~/.crucible/bin/sweep-agent deploy/sweep-agent-launcher.c
//     codesign -f -s - -i com.ferroplan.sweep-agent ~/.crucible/bin/sweep-agent
//
// Usage: sweep-agent <script> -- runs /bin/bash <script>, forwards SIGTERM and
// SIGINT (launchd's stop) to it, and exits with its status.

#include <errno.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <sys/wait.h>

extern char **environ;

static volatile pid_t child = 0;

static void forward(int sig) {
    if (child > 0) kill(child, sig);
}

int main(int argc, char **argv) {
    if (argc != 2) {
        fprintf(stderr, "usage: %s <script>\n", argv[0]);
        return 64;
    }
    signal(SIGTERM, forward);
    signal(SIGINT, forward);

    char *args[] = {"/bin/bash", argv[1], NULL};
    pid_t pid;
    int err = posix_spawn(&pid, "/bin/bash", NULL, NULL, args, environ);
    if (err) {
        perror("sweep-agent: posix_spawn /bin/bash");
        return 71;
    }
    child = pid;

    int status;
    while (waitpid(pid, &status, 0) < 0) {
        // EINTR from a forwarded signal: keep waiting for the real exit.
        if (errno != EINTR) {
            perror("sweep-agent: waitpid");
            return 71;
        }
    }
    if (WIFEXITED(status)) return WEXITSTATUS(status);
    return 128 + WTERMSIG(status);
}
