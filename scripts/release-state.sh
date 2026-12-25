#!/usr/bin/env bash
# The one live check of .github/workflows/release.yml. Every job runs it immediately before it changes public state.
# Usage: scripts/release-state.sh VERSION [COMMIT [--all-crates]]
# Stop unless Ari started this run and this attempt, and VERSION may still be published, from COMMIT if given.
# --all-crates also stops if a crate is not public.
# Print three fields: true if VERSION can become latest, else false; the commit of its public crates, or -;
# and the names of its missing crates.
set -euo pipefail
export LC_ALL=C

die() { printf '::error::%s\n' "$*" >&2; exit 1; }
[[ $GITHUB_ACTOR == arimxyer && $GITHUB_TRIGGERING_ACTOR == arimxyer ]] || die 'Only arimxyer can release.'
[[ $GITHUB_REF == refs/heads/main ]] || die 'Start releases from main.'
number='(0|[1-9][0-9]*)'
[[ $1 =~ ^$number\.$number\.$number$ ]] || die 'VERSION must be a stable version, for example 2.1.0.'
version=$1 commit=${2:-}
sha='^[0-9a-f]{40}$'
[[ $# == 1 || $commit =~ $sha ]] || die "Not a release commit: '$commit'. Re-run all jobs."
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT

# Save a document as $tmp/body. Only HTTP 404 means absent. Any other error stops the release.
fetch() {
    local status
    status=$(curl --silent --show-error --user-agent https://github.com/reyamira/terminal-engine --retry 3 \
        --max-time 60 --output "$tmp/body" --write-out '%{http_code}' "$1") || die "Cannot reach $1"
    case $status in 200) ;; 404) return 1 ;; *) die "$1 returned HTTP $status" ;; esac
}

# Print the commit of a branch or tag on GitHub, and nothing if it does not exist.
remote_commit() { git ls-remote origin "$1" "$1^{}" | tail -n 1 | cut -f 1; }

# Each public crate names its commit. crates.io never accepts other contents, so this commit is final.
public='' missing=''
while read -r crate; do
    fetch "https://crates.io/api/v1/crates/$crate/$version" || { missing+=" $crate"; continue; }
    case $(jq -r '.version | "\(.crate) \(.num) \(.yanked)"' "$tmp/body") in
        "$crate $version false") ;;
        "$crate $version true") die "$crate $version is yanked. Release a newer version." ;;
        *) die "crates.io gave a wrong answer for $crate $version. Re-run failed jobs." ;;
    esac
    fetch "https://static.crates.io/crates/$crate/$crate-$version.crate" || die "Cannot download $crate $version."
    source=$(tar -xzOf "$tmp/body" "$crate-$version/.cargo_vcs_info.json" |
        jq -r '.git | select(.dirty | not) | .sha1') || source=''
    [[ $source =~ $sha ]] || die "$crate $version does not name a clean commit."
    [[ $source == "${commit:-${public:-$source}}" && $source == "${public:-$source}" ]] ||
        die "$crate $version is public from another commit, $source."
    public=$source
done < "$(dirname -- "${BASH_SOURCE[0]}")/release-crates.txt"

[[ ${3:-} != --all-crates || -z $missing ]] ||
    die "crates.io does not show all crates of $version yet:$missing. Wait a few minutes, then re-run failed jobs."
tagged=$(remote_commit "refs/tags/v$version")
[[ -z $tagged || $tagged == "${commit:-$public}" ]] || die "Tag v$version already exists at another commit, $tagged."

tags=$(git ls-remote origin 'refs/tags/v*' | sed 's|.*refs/tags/v||' | grep -xE "$number\.$number\.$number") ||
    die 'GitHub shows no release tags.'
fetch 'https://registry.npmjs.org/-/package/@reyamira%2fterminal-engine/dist-tags' || die 'npm has no dist-tags.'
npm=$(jq -r .latest "$tmp/body")
[[ $npm =~ ^$number\.$number\.$number$ ]] || die "npm latest is not a stable version: '$npm'."
newest=$(printf '%s\n' "$tags" "$npm" | sort -V | tail -n 1)
latest=false
if [[ $(printf '%s\n' "$newest" "$version" | sort -V | tail -n 1) == "$version" ]]; then latest=true; fi

if [[ -z $public ]]; then
    [[ $latest == true && $version != "$newest" ]] || die "$version is not newer than $newest."
    # A newer run of this version can have replaced the commit.
    [[ -z $commit || $(remote_commit "refs/heads/release/v$version") == "$commit" ]] ||
        die "Branch release/v$version does not have this release commit. Continue the newest run, or re-run all jobs."
fi
echo "$latest ${public:--}$missing"
