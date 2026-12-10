#!/usr/bin/env bash
# Checks whether our patches carry over to another upstream version, before switching to it.
#
#   ./check-upstream.sh looking-glass B8          # or any tag/branch/commit of gnif/LookingGlass
#   ./check-upstream.sh freerdp 3.34.0            # FreeRDP/FreeRDP
#   ./check-upstream.sh looking-glass             # no version: list the newer upstream release tags
#
# Replays patches/<project>/*.patch (made against the submodule looking-glass, or patches/freerdp/BASE) onto the new version with
# git's 3-way merge and prints per patch: "ok" (carries over as is), "upstream" (upstream already has it:
# drop the patch), or "CONFLICT <files>" (needs porting by hand). The result is left in a scratch clone
# (printed at the end) to resolve and re-export from. Nothing in the working trees is touched.
set -euo pipefail
here=$(dirname "$(readlink -f "$0")")
project=${1:?project: looking-glass or freerdp}
case $project in
    looking-glass) url=https://github.com/gnif/LookingGlass.git ;;
    freerdp) url=https://github.com/FreeRDP/FreeRDP.git ;;
    *) echo "unknown project: $project" >&2; exit 2 ;;
esac
patches=("$here/patches/$project"/0*.patch)
# the upstream version the patches are made against: Looking Glass' submodule, FreeRDP's patches/freerdp/BASE
if [ "$project" = looking-glass ]; then base=$(git -C "$here/looking-glass" describe --tags --always); else base=$(cat "$here/patches/$project/BASE"); fi
repo=${XDG_CACHE_HOME:-$HOME/.cache}/winapps-shareframe/check-$project
[ -d "$repo" ] || git clone -q --filter=blob:none --no-checkout "$url" "$repo"
git -C "$repo" fetch -q --tags origin

if [ -z "${2:-}" ]; then
    echo "Our base: $base. Upstream releases:"
    git -C "$repo" tag -l --sort=-creatordate | head -10
    exit 0
fi
new=$2
cd "$repo"
git rebase --abort &>/dev/null || true
git checkout -q -f --detach "$base"
git branch -qD ours &>/dev/null || true
git checkout -q -b ours
for p in "${patches[@]}"; do
    git apply --index "$p"
    git commit -qm "$(basename "$p" .patch)"
done

echo "Our ${#patches[@]} patches ($base) onto $new:"
git checkout -q --detach "$new"
for c in $(git rev-list --reverse "$base..ours"); do
    name=$(git log -1 --format=%s "$c")
    if git cherry-pick --allow-empty -n "$c" &>/dev/null; then
        if git diff --cached --quiet; then echo "  upstream  $name"; else echo "  ok        $name"; fi
    else
        echo "  CONFLICT  $name: $(git diff --name-only --diff-filter=U | tr '\n' ' ')"
        # keep going on our side of each conflict, so later patches are judged against something sensible
        git checkout -q --theirs -- . 2>/dev/null || true
        git add -A
    fi
    git commit -q --allow-empty -m "$name" --no-verify
done
echo "Result (conflicts taken from our side, check them): $repo, detached HEAD"
