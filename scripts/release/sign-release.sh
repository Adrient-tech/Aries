#!/usr/bin/env bash
# Signs a release for the Aries updater, or signs one data file.
#
# Release:
#   scripts/release/sign-release.sh release --version 0.2.0 --out DIR \
#       --base-url https://example.test/aries/update/0.2.0 \
#       [--expires-days 90] [--note "text"]... \
#       --asset x86_64-unknown-linux-gnu=path/to/aries.tar.gz [--asset ...]
#   Writes DIR/manifest.json and DIR/manifest.json.sig. Each archive gets its
#   own ed25519 signature inside the manifest. Upload the archives so that
#   <base-url>/<file name> works.
#
# One data file (revocation list or Certificate Transparency log list):
#   scripts/release/sign-release.sh crlset FILE      writes FILE.sig
#   scripts/release/sign-release.sh ctlogs FILE      writes FILE.sig
#
# The key is read from $ARIES_RELEASE_KEY or ~/.config/aries-release/update-private.pem
# (made by gen-update-key.sh). Needs openssl 3 and jq.
set -euo pipefail

key="${ARIES_RELEASE_KEY:-${HOME}/.config/aries-release/update-private.pem}"
command -v openssl >/dev/null || { echo "openssl is required" >&2; exit 1; }
command -v jq >/dev/null || { echo "jq is required" >&2; exit 1; }
[ -f "$key" ] || { echo "no signing key at ${key}; run scripts/release/gen-update-key.sh" >&2; exit 1; }

# sign_stdin: reads the message from stdin, prints base64 of the signature.
sign_message() {
  local tmp
  tmp="$(mktemp)"
  cat > "$tmp"
  openssl pkeyutl -sign -inkey "$key" -rawin -in "$tmp" | base64 -w0
  rm -f "$tmp"
}

# sign_with_context CONTEXT FILE: the signed bytes are CONTEXT, a newline, FILE.
sign_with_context() {
  { printf '%s\n' "$1"; cat "$2"; } | sign_message
}

mode="${1:-}"; shift || true
case "$mode" in
  crlset|ctlogs)
    file="${1:?file to sign}"
    ctx="aries-crlset-v1"; [ "$mode" = ctlogs ] && ctx="aries-ctlogs-v1"
    sign_with_context "$ctx" "$file" > "${file}.sig"
    echo "wrote ${file}.sig"
    ;;
  release)
    version=""; out=""; base=""; days=90; notes=(); assets=()
    while [ $# -gt 0 ]; do
      case "$1" in
        --version) version="$2"; shift 2 ;;
        --out) out="$2"; shift 2 ;;
        --base-url) base="${2%/}"; shift 2 ;;
        --expires-days) days="$2"; shift 2 ;;
        --note) notes+=("$2"); shift 2 ;;
        --asset) assets+=("$2"); shift 2 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
      esac
    done
    [ -n "$version" ] && [ -n "$out" ] && [ -n "$base" ] && [ "${#assets[@]}" -gt 0 ] \
      || { echo "need --version, --out, --base-url and at least one --asset" >&2; exit 2; }
    case "$base" in https://*) ;; *) echo "--base-url must be https" >&2; exit 2 ;; esac
    mkdir -p "$out"
    expires=$(( $(date +%s) + days * 86400 ))
    manifest="$(jq -n --arg v "$version" --argjson e "$expires" '{version:$v, expires:$e, notes:[], assets:{}}')"
    for n in "${notes[@]+"${notes[@]}"}"; do
      manifest="$(jq --arg n "$n" '.notes += [$n]' <<<"$manifest")"
    done
    for a in "${assets[@]}"; do
      target="${a%%=*}"; path="${a#*=}"
      [ -f "$path" ] || { echo "missing archive: $path" >&2; exit 1; }
      sha="$(sha256sum "$path" | cut -d' ' -f1)"
      size="$(stat -c %s "$path")"
      sig="$(printf 'aries-update-package-v1\n%s\n%s\n%s\n%s' "$target" "$version" "$sha" "$size" | sign_message)"
      manifest="$(jq --arg t "$target" --arg u "${base}/$(basename "$path")" --arg s "$sha" \
        --argjson z "$size" --arg g "$sig" \
        '.assets[$t] = {url:$u, sha256:$s, size:$z, signature:$g}' <<<"$manifest")"
    done
    printf '%s\n' "$manifest" > "${out}/manifest.json"
    sign_with_context "aries-update-manifest-v1" "${out}/manifest.json" > "${out}/manifest.json.sig"
    echo "wrote ${out}/manifest.json and manifest.json.sig (expires in ${days} days)"
    ;;
  *)
    sed -n '2,20p' "$0"; exit 2 ;;
esac
