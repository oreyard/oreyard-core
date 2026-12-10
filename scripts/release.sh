#!/bin/sh
# Prepare a release: one commit and a tag, the same way every time.
#
#   scripts/release.sh 0.1.0
#
# It sets the version in Cargo.toml, moves the changelog's [Unreleased] entries under the new
# version with today's date, commits "Release 0.1.0" and tags v0.1.0. Nothing is pushed: look
# it over, then push the branch and the tag. Pushing the tag starts
# .github/workflows/release.yml, which builds and publishes it.
set -eu
cd "$(dirname "$0")/.."

die() { echo "release: $*" >&2; exit 1; }

version=${1:-}
echo "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$' \
    || die "give a version like 0.1.0 or 0.2.0-beta.1"
tag="v$version"

[ "$(git branch --show-current)" = main ] || die "releases are made from main"
[ -z "$(git status --porcelain)" ] || die "commit or stash your changes first"
git rev-parse -q --verify "refs/tags/$tag" >/dev/null && die "$tag already exists"
[ -n "$(scripts/changelog-section.sh Unreleased)" ] \
    || die "CHANGELOG.md has nothing under [Unreleased]"

# 1. The version in Cargo.toml (the first `version =` is the workspace's), and in Cargo.lock.
sed -i "0,/^version = \".*\"/s//version = \"$version\"/" Cargo.toml
cargo check --quiet

# 2. The changelog: a heading for the new version under [Unreleased].
sed -i "s/^## \[Unreleased\]$/&\n\n## [$version] - $(date +%Y-%m-%d)/" CHANGELOG.md

# 3. Commit and tag.
git add Cargo.toml Cargo.lock CHANGELOG.md
git commit -q -m "Release $version"
git tag -a "$tag" -m "Oreyard $version"

echo "Made the release commit and tag $tag:"
git show --stat --format='  %h %s' HEAD
echo
echo "Check it, then publish with:"
echo "  git push origin main $tag"
