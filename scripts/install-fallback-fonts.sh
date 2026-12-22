#!/usr/bin/env bash
# Installs fallback fonts for scripts that many systems lack (Indic, Southeast
# Asian, Arabic, Hebrew, Ethiopic, Georgian, Armenian, Tibetan, CJK, colour
# emoji) into Aries' own font directory. Aries finds them there without
# fontconfig or system packages (see engine/core/aries-system-fonts fallback.rs).
#
# Fonts: Google Noto (SIL Open Font License 1.1, https://openfontlicense.org).
# Sources are pinned to exact commits and checked against SHA-256 below; a
# download whose checksum differs is deleted and the script stops.
#
# Usage: scripts/install-fallback-fonts.sh [--no-cjk] [--no-emoji] [--dir DIR] [--list]
set -euo pipefail

dir="${ARIES_FONT_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/aries/fonts}"
want_cjk=1
want_emoji=1
list_only=0
while [ $# -gt 0 ]; do
  case "$1" in
    --no-cjk) want_cjk=0 ;;
    --no-emoji) want_emoji=0 ;;
    --dir) dir="$2"; shift ;;
    --list) list_only=1 ;;
    -h|--help) sed -n '2,12p' "$0"; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
  shift
done

NOTO=265bd13935d6ceead9fd47043e435612dccb7efa
CJK=f8d157532fbfaeda587e826d4cd5b21a49186f7c
EMOJI=99701e07d3d1fe1bdbcdb14964547f0fd592966f
NB="https://raw.githubusercontent.com/notofonts/notofonts.github.io/$NOTO/fonts"

# group sha256 file url
manifest="
scripts bdff3e5659d67e67def05b33f749683b9376ae819d65d3dd62ac4640b3aaef48 NotoSansArabic-Regular.ttf $NB/NotoSansArabic/hinted/ttf/NotoSansArabic-Regular.ttf
scripts 720df88c332417a235b4d6209d14ec2e2bf4bfe2a954b7453d869ea593bfce1e NotoSansArmenian-Regular.ttf $NB/NotoSansArmenian/hinted/ttf/NotoSansArmenian-Regular.ttf
scripts b55c62ee531e3214da6c0701daecea89a52ba42db7d8206b92e6b51f397a3193 NotoSansBengali-Regular.ttf $NB/NotoSansBengali/hinted/ttf/NotoSansBengali-Regular.ttf
scripts 4e3c66638958c3e2ab5d37f47a8deb89fffeb7be9985c665a519bbc7ba762313 NotoSansDevanagari-Regular.ttf $NB/NotoSansDevanagari/hinted/ttf/NotoSansDevanagari-Regular.ttf
scripts f6f7fc379db9438959a2b0527e7a2cf36ea9c84626d56ec444fff37fc24c3c10 NotoSansEthiopic-Regular.ttf $NB/NotoSansEthiopic/hinted/ttf/NotoSansEthiopic-Regular.ttf
scripts d3e33254b09e7bb2c5cf0f17e554b80462056c5a107097f258d495168c3a9346 NotoSansGeorgian-Regular.ttf $NB/NotoSansGeorgian/hinted/ttf/NotoSansGeorgian-Regular.ttf
scripts 9b5a7aaeeb649a2e75a49d8b006a1f87db1b61c0df3b001609f4e0725d88dbf6 NotoSansGujarati-Regular.ttf $NB/NotoSansGujarati/hinted/ttf/NotoSansGujarati-Regular.ttf
scripts 658d0207da305a1411c539a8b0bbeda64d4146e54fb4827facddb890b6b90d74 NotoSansGurmukhi-Regular.ttf $NB/NotoSansGurmukhi/hinted/ttf/NotoSansGurmukhi-Regular.ttf
scripts cdefaf8efd47045f6820928eba84db5bed7557539328952b5f828315485e02ee NotoSansHebrew-Regular.ttf $NB/NotoSansHebrew/hinted/ttf/NotoSansHebrew-Regular.ttf
scripts 9ad74dc64838c6855b96f671fc08e425a58921b9d0c71712ea79c328a27e6e38 NotoSansKannada-Regular.ttf $NB/NotoSansKannada/hinted/ttf/NotoSansKannada-Regular.ttf
scripts e66675f2082788f0511a714bef5a1748928294b38c8e286a96ea73a864b5e605 NotoSansKhmer-Regular.ttf $NB/NotoSansKhmer/hinted/ttf/NotoSansKhmer-Regular.ttf
scripts 0a86e5e1ccfe34ca78c43fac6829dc751b42bcc469272a9a55325aae587bfbe7 NotoSansLao-Regular.ttf $NB/NotoSansLao/hinted/ttf/NotoSansLao-Regular.ttf
scripts c08de7fa8d032a5d6a4d120fb82c78cec60b362a4e73fa26360d89759ff2a7f9 NotoSansMalayalam-Regular.ttf $NB/NotoSansMalayalam/hinted/ttf/NotoSansMalayalam-Regular.ttf
scripts fafce4db400bc0b214907ccdbfb0ad2f18a57bfefd08c8a571830b84088cf2fc NotoSansMyanmar-Regular.ttf $NB/NotoSansMyanmar/hinted/ttf/NotoSansMyanmar-Regular.ttf
scripts a16645d056017927406546aa78e4ce15e782fd8783467267b75450453d007415 NotoSansOriya-Regular.ttf $NB/NotoSansOriya/hinted/ttf/NotoSansOriya-Regular.ttf
scripts 9e32612d47004552f3125e78648a9e2e7899a216ccd3cefbb93a9b5f4c809feb NotoSansSinhala-Regular.ttf $NB/NotoSansSinhala/hinted/ttf/NotoSansSinhala-Regular.ttf
scripts 3c0a186feb3c63c7f6d63e1511dcdc144e745ae09b98e217c83f3e317974f6f9 NotoSansTamil-Regular.ttf $NB/NotoSansTamil/hinted/ttf/NotoSansTamil-Regular.ttf
scripts b274780b69d1d23fe84b55e809a152cb2ac5306d33864b1f87622f6971871aae NotoSansTelugu-Regular.ttf $NB/NotoSansTelugu/hinted/ttf/NotoSansTelugu-Regular.ttf
scripts 61cf814eec46b294d6ea4401ac295d0cecd5207bd2331dcc5a15e7301d30ee44 NotoSansThai-Regular.ttf $NB/NotoSansThai/hinted/ttf/NotoSansThai-Regular.ttf
scripts ee97bf3dc56e813651db734c9f35f8f1d41e7e31acf5f7d893e64ad22b292446 NotoSerifTibetan-Regular.ttf $NB/NotoSerifTibetan/hinted/ttf/NotoSerifTibetan-Regular.ttf
cjk b76b0433203017ca80401b2ee0dd69350349871c4b19d504c34dbdd80541690a NotoSansCJK-Regular.ttc https://raw.githubusercontent.com/notofonts/noto-cjk/$CJK/Sans/OTC/NotoSansCJK-Regular.ttc
emoji 15671215ab769fdc7162a045d56fd7d7e477c51b04e6b3c761d914d8fdd6cc44 NotoColorEmoji.ttf https://raw.githubusercontent.com/googlefonts/noto-emoji/$EMOJI/2D/fonts/NotoColorEmoji.ttf
"

check() { # file sha
  [ -f "$1" ] && [ "$(sha256sum "$1" | cut -d' ' -f1)" = "$2" ]
}

[ "$list_only" = 1 ] || mkdir -p "$dir"
while read -r group sha file url; do
  [ -n "$group" ] || continue
  [ "$group" = cjk ] && [ "$want_cjk" = 0 ] && continue
  [ "$group" = emoji ] && [ "$want_emoji" = 0 ] && continue
  if [ "$list_only" = 1 ]; then echo "$file  $url"; continue; fi
  if check "$dir/$file" "$sha"; then
    echo "ok        $file"
    continue
  fi
  tmp="$(mktemp "$dir/.download.XXXXXX")"
  curl --fail --silent --show-error --location --proto '=https' --tlsv1.2 -o "$tmp" "$url"
  if ! check "$tmp" "$sha"; then
    rm -f "$tmp"
    echo "checksum mismatch: $file" >&2
    exit 1
  fi
  chmod 644 "$tmp"
  mv "$tmp" "$dir/$file"
  echo "installed $file"
done <<< "$manifest"
[ "$list_only" = 1 ] || echo "Fonts are in $dir. Restart Aries to use them."
