#!/bin/sh
# Captain puts this first on the PATH of an agent's run, in front of GitHub's program gh.
# It refuses what an agent must never do: merging a pull request or a branch, and moving or deleting
# a branch through GitHub's API in a way that drops commits. Everything else goes to the real gh unchanged.
here=$(cd "$(dirname "$0")" && pwd -P)

refuse() {
  echo "Captain refused this: $1" >&2
  echo "Agents never do this. Hand the issue over with finish_issue: the reviewer's computer or a person merges." >&2
  exit 1
}

# Whether a file that holds a request asks GitHub to merge.
MERGES='mergePullRequest|enablePullRequestAutoMerge|enqueuePullRequest|mergeBranch'
asks_to_merge() {
  [ -f "$1" ] && grep -Eq "$MERGES" "$1" 2>/dev/null
}

command="" sub="" before="" method="" fields="" target="" merge="" force=""
for arg in "$@"; do
  value=""
  case $before in
    -R | --repo | --hostname | -H | --header | -q | --jq | -t | --template | --cache | -p | --preview) value=plain ;;
    -X | --method) value=plain method=$arg ;;
    -f | -F | --field | --raw-field) value=field ;;
    --input) value=plain; asks_to_merge "$arg" && merge=yes ;;
  esac
  before=$arg
  case $arg in
    -X?*) method=${arg#-X} ;;
    --method=*) method=${arg#--method=} ;;
    --input=*) fields=yes; asks_to_merge "${arg#--input=}" && merge=yes ;;
    -f | -F | --field | --raw-field | --input) fields=yes ;;
    -f?* | -F?* | --field=* | --raw-field=*) fields=yes value=field ;;
  esac
  if [ "$value" = field ]; then
    case $arg in
      *mergePullRequest* | *enablePullRequestAutoMerge* | *enqueuePullRequest* | *mergeBranch*) merge=yes ;;
      *force=true*) force=yes ;;
      *=@*) asks_to_merge "${arg#*=@}" && merge=yes ;;
    esac
  fi
  [ -z "$value" ] || continue
  case $arg in
    -*) continue ;;
  esac
  if [ -z "$command" ]; then
    command=$arg
  elif [ -z "$sub" ]; then
    sub=$arg
  fi
  [ "$command" != api ] || [ "$arg" = api ] || [ -n "$target" ] || target=${arg%%\?*}
done

case "$command $sub" in
  "pr merge") refuse "it merges a pull request." ;;
esac
if [ "$command" = api ]; then
  [ -n "$method" ] || { [ -n "$fields" ] && method=POST || method=GET; }
  method=$(printf %s "$method" | tr '[:lower:]' '[:upper:]')
  [ -z "$merge" ] || refuse "it asks GitHub to merge."
  case $method:$target in
    GET:*) ;;
    *:*/pulls/*/merge | *:*/merges) refuse "it asks GitHub to merge." ;;
    DELETE:*/git/refs/heads/*) refuse "it deletes a branch on GitHub." ;;
    *:*/git/refs/heads/*) [ -z "$force" ] || refuse "it moves a branch on GitHub by force, which drops commits." ;;
  esac
fi

old=$IFS
IFS=:
for folder in $PATH; do
  IFS=$old
  [ -n "$folder" ] && [ -f "$folder/gh" ] && [ -x "$folder/gh" ] || continue
  [ "$(cd "$folder" 2>/dev/null && pwd -P)" != "$here" ] || continue
  exec "$folder/gh" "$@"
done
IFS=$old
echo "gh: GitHub's program is not installed on this computer" >&2
exit 127
