/* AGIW Dock Watch launcher. Gives the dock watcher and repo-sync one app identity, so a single
 * Full Disk Access grant on this .app covers what they read on /Volumes/FastSSD.
 * It spawns the job and waits (it does not exec), so the app stays the responsible process.
 * Usage: "AGIW Dock Watch" [dock|repo-sync]   (default: dock). Exit code = the job's. */
#include <libgen.h>
#include <limits.h>
#include <mach-o/dyld.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>

extern char **environ;

int main(int argc, char **argv) {
    const char *mode = argc > 1 ? argv[1] : "dock";
    char exe[PATH_MAX], real[PATH_MAX], script[PATH_MAX], sync[PATH_MAX];
    uint32_t size = sizeof exe;
    if (_NSGetExecutablePath(exe, &size) != 0 || !realpath(exe, real)) { fprintf(stderr, "dock-watch: no executable path\n"); return 70; }
    snprintf(script, sizeof script, "%s/../Resources/dock_watch.py", dirname(real));
    const char *home = getenv("HOME");
    if (!home) { fprintf(stderr, "dock-watch: HOME unset\n"); return 70; }
    snprintf(sync, sizeof sync, "%s/bin/agiw-repo-sync", home);

    char *dock_args[] = {"/usr/bin/python3", "-I", script, NULL};
    char *sync_args[] = {"/bin/zsh", sync, NULL};
    char **args;
    if (strcmp(mode, "dock") == 0) args = dock_args;
    else if (strcmp(mode, "repo-sync") == 0) args = sync_args;
    else { fprintf(stderr, "dock-watch: unknown mode %s (dock|repo-sync)\n", mode); return 64; }

    pid_t pid;
    int rc = posix_spawn(&pid, args[0], NULL, NULL, args, environ);
    if (rc != 0) { fprintf(stderr, "dock-watch: spawn %s failed: %s\n", args[0], strerror(rc)); return 71; }
    int status;
    while (waitpid(pid, &status, 0) < 0) {}
    return WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
}
