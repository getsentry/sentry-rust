#!/bin/bash
set -euo pipefail

SCRIPT_DIR="$( cd "$( dirname "${BASH_SOURCE[0]}" )" && pwd )"
cd "$SCRIPT_DIR"/..

OLD_VERSION="${1}"
NEW_VERSION="${2}"

echo "Current version: ${OLD_VERSION}"
echo "Bumping version: ${NEW_VERSION}"

perl -pi -e "s/^version = \".*?\"/version = \"$NEW_VERSION\"/" sentry*/Cargo.toml
perl -pi -e "s/^(sentry.*)?version = \".*?\"/\$1version = \"$NEW_VERSION\"/" Cargo.toml sentry*/Cargo.toml

"$SCRIPT_DIR"/update-readme.sh "$NEW_VERSION"
cargo metadata --format-version 1 > /dev/null # update `Cargo.lock`
cargo metadata --format-version 1 --manifest-path sentry-gpui/Cargo.toml > /dev/null
