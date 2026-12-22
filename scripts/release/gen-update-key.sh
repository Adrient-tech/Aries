#!/usr/bin/env bash
# Makes the ed25519 release signing key pair, outside the repository, and
# writes the PUBLIC key into the slot that is compiled into Aries.
#
#   scripts/release/gen-update-key.sh [--dir DIR] [--force]
#
# DIR defaults to ~/.config/aries-release/ and gets:
#   update-private.pem   the signing key (mode 600). Never commit or share it.
#   update-public.b64    the public key, base64 of the 32 raw bytes.
# The public key is also written to
#   engine/platform/aries-update/update_public_key.b64
# which is the slot the updater and the revocation-list check read at build
# time. Until this script has run, Aries builds refuse to install updates.
set -euo pipefail

dir="${HOME}/.config/aries-release"
force=0
while [ $# -gt 0 ]; do
  case "$1" in
    --dir) dir="$2"; shift 2 ;;
    --force) force=1; shift ;;
    -h|--help) sed -n '2,15p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
slot="${repo}/engine/platform/aries-update/update_public_key.b64"
command -v openssl >/dev/null || { echo "openssl is required" >&2; exit 1; }

case "$(cd "$dir" 2>/dev/null && pwd || echo "$dir")" in
  "$repo"|"$repo"/*) echo "refusing to put the private key inside the repository" >&2; exit 1 ;;
esac

if [ -e "${dir}/update-private.pem" ] && [ "$force" != 1 ]; then
  echo "A key already exists in ${dir}. Re-run with --force to replace it" >&2
  echo "(every installed Aries then stops accepting updates signed with the old key)." >&2
  exit 1
fi

umask 077
mkdir -p "$dir"
chmod 700 "$dir"
openssl genpkey -algorithm ed25519 -out "${dir}/update-private.pem"
chmod 600 "${dir}/update-private.pem"
# The last 32 bytes of the DER public key are the raw ed25519 key.
openssl pkey -in "${dir}/update-private.pem" -pubout -outform DER | tail -c 32 | base64 -w0 > "${dir}/update-public.b64"
printf '\n' >> "${dir}/update-public.b64"
tr -d '\n' < "${dir}/update-public.b64" > "$slot"
printf '\n' >> "$slot"
echo "Private key: ${dir}/update-private.pem (keep it offline and backed up)"
echo "Public key:  $(tr -d '\n' < "$slot")"
echo "Written to:  ${slot}"
echo "Rebuild Aries so the new public key is compiled in."
