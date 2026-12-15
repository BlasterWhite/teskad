#!/usr/bin/env bash
# Writes the man page and the shell completions of a built teskad into
# <out-dir>/share, at the paths a Linux package installs them to:
#
#   share/man/man1/teskad.1.gz
#   share/bash-completion/completions/teskad
#   share/zsh/site-functions/_teskad
#   share/fish/vendor_completions.d/teskad.fish
#
#   packaging/linux/shell-files.sh <teskad-binary> <out-dir>
#
# The files come from the binary itself (`teskad completions <shell>` and
# `teskad completions --man`), so they match the options of the build they ship
# with. build.sh runs this on target/dist/teskad; the .deb and .rpm entries in
# crates/hangar-app/Cargo.toml take the files from there.
set -euo pipefail

if [ "$#" -ne 2 ]; then
  echo "usage: $0 <teskad-binary> <out-dir>" >&2
  exit 2
fi
teskad="$1"
share="$2/share"

mkdir -p "$share/man/man1" "$share/bash-completion/completions" \
  "$share/zsh/site-functions" "$share/fish/vendor_completions.d"

# -n: no name or date inside, so the same binary gives the same bytes.
"$teskad" completions --man | gzip -9n >"$share/man/man1/teskad.1.gz"
"$teskad" completions bash >"$share/bash-completion/completions/teskad"
"$teskad" completions zsh >"$share/zsh/site-functions/_teskad"
"$teskad" completions fish >"$share/fish/vendor_completions.d/teskad.fish"

# An empty file would install without a word of complaint.
find "$share" -type f -empty -print -exec false {} + >&2 || {
  echo "shell-files.sh: a file above came out empty" >&2
  exit 1
}
