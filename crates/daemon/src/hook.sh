#!/bin/sh
# Captain sets this as every git hook of an agent's copy of a repo.
# Before a push it refuses what an agent must never do, whatever program started the push:
# a push to the default branch, a force push, and deleting a branch on GitHub.
# Then it runs the repo's own hook of the same name, so the repo's hooks work as before.
name=$(basename "$0")
here=$(cd "$(dirname "$0")" && pwd -P)
input=""

refuse() {
  echo "Captain refused this push: $1" >&2
  echo "Agents never do this. If it is really needed, ask a person to do it." >&2
  exit 1
}

if [ "$name" = pre-push ]; then
  default=$(git config --get captain.defaultBranch)
  input=$(cat)
  while read -r local_ref local_commit remote_ref remote_commit; do
    [ -n "$remote_ref" ] || continue
    if [ -n "$default" ] && [ "$remote_ref" = "refs/heads/$default" ]; then
      refuse "it goes to $default, the default branch. Push to your own branch and open a pull request."
    fi
    case $local_commit in
      *[!0]*) ;;
      *) refuse "it deletes ${remote_ref#refs/heads/} on GitHub." ;;
    esac
    case $remote_commit in
      *[!0]*)
        # git itself stops a push that drops commits unless it is forced, so one that arrives here was forced.
        git merge-base --is-ancestor "$remote_commit" "$local_commit" 2>/dev/null ||
          refuse "it is a force push that drops commits from ${remote_ref#refs/heads/}. Merge instead of rebasing, and push again without force."
        ;;
    esac
  done <<EOF
$input
EOF
fi

# The repo's own hooks: where git would look for them without Captain's setting, which is the copy's own.
theirs=$(git config --show-scope --get-all core.hooksPath 2>/dev/null | awk -F '\t' '$1 != "worktree" { found = $2 } END { print found }')
[ -n "$theirs" ] || theirs=$(git rev-parse --git-common-dir 2>/dev/null)/hooks
case $theirs in
  "~/"*) theirs=$HOME/${theirs#"~/"} ;;
esac
[ -x "$theirs/$name" ] || exit 0
[ "$(cd "$theirs" && pwd -P)" != "$here" ] || exit 0
if [ "$name" = pre-push ]; then
  printf '%s\n' "$input" | "$theirs/$name" "$@"
else
  exec "$theirs/$name" "$@"
fi
