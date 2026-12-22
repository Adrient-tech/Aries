#!/usr/bin/env bash
# Installs what the Aries build needs: system packages (apt, dnf, pacman or
# zypper) and rustup with the toolchain pinned in rust-toolchain.
#
# It asks for administrator rights once, and only when a package is missing.
# Run with --dry-run to see every step first.
set -euo pipefail

# shellcheck source=lib/common.sh
. "$(dirname -- "${BASH_SOURCE[0]}")/lib/common.sh"
# shellcheck source=lib/packages.sh
. "$(dirname -- "${BASH_SOURCE[0]}")/lib/packages.sh"

usage() {
    cat <<'EOF'
Usage: scripts/install_deps.sh [flags]

Installs the system packages and the Rust toolchain that building Aries needs.
Skip the packages with --no-deps and the toolchain with --no-rust.

EOF
    usage_common
}

aries_parse_args "$@"
detect_pm

# ----------------------------------------------------------- system packages

install_system_packages() {
    step "System packages ($PM, distribution: $DISTRO_NAME)"

    local row want=() seen=' ' pkg
    # Dry run: no queries at all, list every package the table would install.
    while IFS= read -r row; do
        [ -n "$row" ] || continue
        parse_row "$row"
        level_wanted "$ROW_LEVEL" || continue
        [ "$ROW_PKG" != - ] || continue
        case "$seen" in *" $ROW_PKG "*) continue ;; esac
        if [ "$DRY_RUN" != 1 ]; then
            if [ "$ROW_CHECK" != none ] && check_ok "$ROW_CHECK"; then continue; fi
            if pkg_installed "$ROW_PKG"; then continue; fi
        fi
        seen="$seen$ROW_PKG "
        want+=("$ROW_PKG:$ROW_LEVEL")
    done <<<"$PKG_TABLE"

    if [ "${#want[@]}" = 0 ]; then
        note "every needed package is already installed"
        return 0
    fi

    # Split into packages the repositories offer and the ones they do not.
    # Query first (no root needed); apt refreshes its package list once below
    # and the lookup is repeated.
    local offered=() missing_req=() missing_opt=() entry level
    resolve_offers() {
        offered=()
        missing_req=()
        missing_opt=()
        for entry in "${want[@]}"; do
            pkg=${entry%%:*}
            level=${entry#*:}
            if [ "$DRY_RUN" = 1 ] || pkg_available "$pkg"; then
                offered+=("$pkg")
            elif [ "$level" = req ]; then
                missing_req+=("$pkg")
            else
                missing_opt+=("$pkg")
            fi
        done
    }
    resolve_offers

    if [ "${#offered[@]}" -eq 0 ] && { [ "$PM" != apt ] || [ "${#missing_req[@]}" -eq 0 ]; }; then
        if [ "${#missing_req[@]}" -gt 0 ]; then
            die "required packages not offered by your repositories: ${missing_req[*]}. Enable the missing repository (for example CRB or EPEL on RHEL-like systems) or install the libraries another way, then run again."
        fi
        if [ "${#missing_opt[@]}" -gt 0 ]; then
            warn "optional packages not offered by your repositories (skipped): ${missing_opt[*]}"
        fi
        return 0
    fi

    say "    Packages to install: ${offered[*]:-none}"
    if [ "$(id -u)" != 0 ]; then
        say "    Installing system packages needs administrator rights. The script will call"
        say "    sudo once (package install only); nothing else runs as root."
        if ! command -v sudo >/dev/null 2>&1 && [ "$DRY_RUN" != 1 ]; then
            say "    sudo is not installed. Run these as root, then run this script with --no-deps:"
            print_install_command "${offered[@]}"
            die "cannot install system packages without root"
        fi
        confirm "Install these packages now?" || die "stopped by you. Install them by hand with: $(print_install_command "${offered[@]}") then run again with --no-deps"
        if [ "$DRY_RUN" != 1 ]; then sudo -v; fi
    fi

    if [ "$PM" = apt ]; then
        # Fresh machines often have an empty package list.
        as_root apt-get update
        resolve_offers
    fi

    if [ "${#missing_req[@]}" -gt 0 ]; then
        die "required packages not offered by your repositories: ${missing_req[*]}. Enable the missing repository (for example universe on Ubuntu, CRB or EPEL on RHEL-like systems) or install the libraries another way, then run again."
    fi
    if [ "${#missing_opt[@]}" -gt 0 ]; then
        warn "optional packages not offered by your repositories (skipped): ${missing_opt[*]}"
    fi

    if [ "${#offered[@]}" -gt 0 ]; then
        case "$PM" in
            apt) as_root env DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "${offered[@]}" ;;
            dnf) as_root dnf install -y "${offered[@]}" ;;
            pacman) as_root pacman -S --needed --noconfirm "${offered[@]}" ;;
            zypper) as_root zypper --non-interactive install --no-recommends "${offered[@]}" ;;
        esac
    fi
}

print_install_command() {
    case "$PM" in
        apt) printf 'sudo apt-get install -y --no-install-recommends %s\n' "$*" ;;
        dnf) printf 'sudo dnf install -y %s\n' "$*" ;;
        pacman) printf 'sudo pacman -S --needed %s\n' "$*" ;;
        zypper) printf 'sudo zypper install --no-recommends %s\n' "$*" ;;
    esac
}

# --------------------------------------------------------------------- rust

install_rust() {
    step "Rust toolchain"
    local tc cargo_home=${CARGO_HOME:-$HOME/.cargo}
    tc=$(toolchain_version)
    note "pinned toolchain: $tc (from rust-toolchain)"
    use_cargo_env

    if ! command -v rustup >/dev/null 2>&1; then
        note "rustup is not installed. It installs under $cargo_home and ~/.rustup, no root needed."
        confirm "Download and run the rustup installer from https://sh.rustup.rs?" || die "rustup is needed to get the pinned toolchain. Install it from https://rustup.rs and run again, or pass --no-rust if you manage Rust yourself."
        if [ "$DRY_RUN" = 1 ]; then
            note "[dry-run] would download https://sh.rustup.rs to a temporary file"
            note "[dry-run] would run: sh <installer> -y --default-toolchain none --profile minimal --no-modify-path"
        else
            local tmp
            tmp=$(mktemp "${TMPDIR:-/tmp}/rustup-init.XXXXXX")
            # shellcheck disable=SC2064
            trap "rm -f '$tmp'" EXIT
            curl --proto '=https' --tlsv1.2 -fsSL --retry 3 https://sh.rustup.rs -o "$tmp"
            sh "$tmp" -y --default-toolchain none --profile minimal --no-modify-path
            rm -f "$tmp"
            trap - EXIT
            use_cargo_env
        fi
    else
        note "rustup found: $(command -v rustup)"
    fi

    # Installing an installed toolchain only reports "up to date".
    run rustup toolchain install "$tc" --profile minimal
    note "Aries scripts add $cargo_home/bin to PATH themselves (through .aries-env)."
    note "To use cargo in your own shell: . \"$cargo_home/env\""
}

# --------------------------------------------------------------------- main

if [ "$INSTALL_DEPS" = 1 ]; then
    install_system_packages
else
    step "System packages: skipped (--no-deps)"
fi

if [ "$INSTALL_RUST" = 1 ]; then
    install_rust
else
    step "Rust toolchain: skipped (--no-rust)"
fi

step "Dependencies done"
