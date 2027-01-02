# project-inventory

Lists the top-level entries of a folder whose name or `origin` remote contains one of the given terms, with size, file count, newest modification time, git branch, uncommitted entries, unpushed commits and a stale flag.

    project-inventory <root> <host-root> <stale-days> <term>...

`host-root` is the path the folder has on its own machine, so linked worktrees whose `.git` file names a host path resolve when the folder is mounted elsewhere.

An entry is stale when nothing in it changed for `stale-days` and, for a git checkout, it has an upstream, no uncommitted entries and no unpushed commits. Output is tab-separated on stdout. Standard library only; any unreadable entry aborts the run.
